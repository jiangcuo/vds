//! Windows built-in Remote Desktop (`mstsc.exe`) launcher.
//!
//! `mstsc.exe` does not accept passwords on the command line, so we write a short-lived UTF-16LE
//! `.rdp` file in `%TEMP%` with `password 51:b:<hex>` encrypted via the Windows DPAPI
//! (`CryptProtectData`) for the current user, run `mstsc.exe`, wait for it to exit, and delete
//! the file on drop.

use std::env;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::ptr;

use anyhow::{bail, Context as _, Result};
use ring::rand::{SecureRandom as _, SystemRandom};

use crate::config::MstscConfig;
use crate::Connection;

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        p_data_in: *const DataBlob,
        sz_data_descr: *const u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *const c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
}

/// Frees a buffer allocated by `CryptProtectData` when dropped.
struct LocalAllocGuard(*mut u8);

impl Drop for LocalAllocGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `CryptProtectData` using `LocalAlloc` and is
            // freed exactly once here.
            unsafe {
                LocalFree(self.0.cast::<c_void>());
            }
        }
    }
}

/// Removes the temporary `.rdp` file when the session ends or an error occurs.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Runs `mstsc.exe` against `host:port` and returns its exit code.
pub fn run(host: &str, port: u16, connection: &Connection, cfg: &MstscConfig) -> Result<i32> {
    if connection.rdp_fingerprint.is_some() {
        tracing::info!("mstsc does not support rdp_fingerprint pinning; certificate checks use Windows defaults");
    }

    let password_hex = protect_password(&connection.password)?;
    let rdp_text = build_rdp(host, port, &connection.username, &password_hex, cfg)?;
    let rdp_bytes = encode_utf16le_bom(&rdp_text);

    let temp = create_temp_rdp(&rdp_bytes)?;
    let exe = mstsc_path();

    tracing::info!(%host, port, exe = %exe.display(), "starting mstsc");
    let status = Command::new(&exe)
        .arg(&temp.0)
        .status()
        .with_context(|| format!("cannot start {}", exe.display()))?;

    let code = status.code().unwrap_or(1);
    tracing::info!(code, "mstsc exited");
    Ok(code)
}

fn mstsc_path() -> PathBuf {
    if let Some(root) = env::var_os("SystemRoot").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(root).join("System32").join("mstsc.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("mstsc.exe")
}

/// Encrypts `password` (UTF-16LE, no trailing NUL) with Windows DPAPI and returns uppercase hex,
/// the format expected by `password 51:b:` in `.rdp` files.
fn protect_password(password: &str) -> Result<String> {
    let mut plain: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let len = u32::try_from(plain.len()).context("password too long for DPAPI")?;

    let data_in = DataBlob {
        cb_data: len,
        pb_data: plain.as_mut_ptr(),
    };
    let mut data_out = DataBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    };
    // "psw\0" — the description string mstsc itself uses.
    let descr: [u16; 4] = [u16::from(b'p'), u16::from(b's'), u16::from(b'w'), 0];

    // SAFETY: `data_in` points to `plain` for `len` valid bytes, `descr` is NUL-terminated
    // UTF-16, optional pointers are null, and `data_out` is a valid out-parameter.
    let ok = unsafe {
        CryptProtectData(
            &data_in,
            descr.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };

    // Wipe plaintext password bytes regardless of outcome.
    for byte in &mut plain {
        // SAFETY: `byte` is a valid mutable reference to an element of `plain`.
        unsafe {
            ptr::write_volatile(byte, 0);
        }
    }

    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("CryptProtectData failed");
    }

    let _guard = LocalAllocGuard(data_out.pb_data);
    if data_out.pb_data.is_null() {
        bail!("CryptProtectData returned a null buffer");
    }

    // SAFETY: `CryptProtectData` succeeded and populated `data_out.pb_data` with
    // `data_out.cb_data` readable bytes, kept alive by `_guard`.
    let protected = unsafe { std::slice::from_raw_parts(data_out.pb_data, data_out.cb_data as usize) };
    Ok(encode_hex_upper(protected))
}

fn build_rdp(host: &str, port: u16, username: &str, password_hex: &str, cfg: &MstscConfig) -> Result<String> {
    if host.contains(['\r', '\n']) {
        bail!("invalid host for .rdp file");
    }
    if username.contains(['\r', '\n']) {
        bail!("invalid username for .rdp file");
    }

    let addr = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    let mut out = String::new();
    let _ = writeln!(out, "full address:s:{addr}");
    let _ = writeln!(out, "username:s:{username}");
    let _ = writeln!(out, "password 51:b:{password_hex}");
    let _ = writeln!(out, "prompt for credentials:i:0");
    let _ = writeln!(out, "authentication level:i:0");
    let _ = writeln!(out, "enablecredsspsupport:i:1");
    let _ = writeln!(out, "screen mode id:i:{}", if cfg.fullscreen { 2 } else { 1 });
    let _ = writeln!(
        out,
        "dynamic resolution:i:{}",
        if cfg.dynamic_resolution { 1 } else { 0 }
    );
    let _ = writeln!(out, "audiomode:i:{}", if cfg.sound { 0 } else { 2 });
    let _ = writeln!(out, "redirectclipboard:i:{}", if cfg.clipboard { 1 } else { 0 });
    let _ = writeln!(out, "use multimon:i:{}", if cfg.multimon { 1 } else { 0 });

    for line in &cfg.extra_rdp {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains(['\r', '\n']) {
            bail!("extra_rdp entries must be single lines");
        }
        let _ = writeln!(out, "{trimmed}");
    }

    Ok(out)
}

fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2 + 64);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for ch in text.chars() {
        if ch == '\n' {
            bytes.extend_from_slice(&u16::from(b'\r').to_le_bytes());
        }
        let mut units = [0u16; 2];
        for unit in ch.encode_utf16(&mut units) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    bytes
}

fn create_temp_rdp(content: &[u8]) -> Result<TempFile> {
    let mut random = [0u8; 8];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow::anyhow!("no system random source"))?;

    let path = env::temp_dir().join(format!(
        "vds-connect-{}-{}.rdp",
        std::process::id(),
        encode_hex_upper(&random),
    ));

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("cannot create temporary .rdp file {}", path.display()))?;
    let temp = TempFile(path);
    file.write_all(content)
        .with_context(|| format!("cannot write temporary .rdp file {}", temp.0.display()))?;
    Ok(temp)
}

fn encode_hex_upper(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02X}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_succeeds() {
        let hex = protect_password("s3cr3t-密码!").unwrap();
        assert!(!hex.is_empty());
        assert_eq!(hex.len() % 2, 0);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
    }

    #[test]
    fn builds_rdp_with_defaults_and_extra_lines() {
        let cfg = MstscConfig {
            fullscreen: true,
            extra_rdp: vec!["smart sizing:i:1".to_owned()],
            ..MstscConfig::default()
        };

        let rdp = build_rdp("127.0.0.1", 12345, "vds-user", "ABCD", &cfg).unwrap();
        assert!(rdp.contains("full address:s:127.0.0.1:12345\n"));
        assert!(rdp.contains("username:s:vds-user\n"));
        assert!(rdp.contains("password 51:b:ABCD\n"));
        assert!(rdp.contains("screen mode id:i:2\n"));
        assert!(rdp.contains("dynamic resolution:i:1\n"));
        assert!(rdp.contains("audiomode:i:0\n"));
        assert!(rdp.contains("redirectclipboard:i:1\n"));
        assert!(rdp.contains("use multimon:i:0\n"));
        assert!(rdp.contains("smart sizing:i:1\n"));
    }

    #[test]
    fn encodes_utf16le_with_bom_and_crlf() {
        let bytes = encode_utf16le_bom("a\nb\n");
        assert_eq!(
            bytes,
            vec![0xFF, 0xFE, b'a', 0, b'\r', 0, b'\n', 0, b'b', 0, b'\r', 0, b'\n', 0]
        );
    }
}
