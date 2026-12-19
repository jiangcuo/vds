//! vds-connect: opens a `.vds` connection file and runs FreeRDP (or Windows `mstsc.exe`) on it.
//!
//! Usage:
//! - `vds-connect <file.vds>` (registered as the handler of `.vds` files; accepts `file://` URIs).
//! - `vds-connect` (or `vds-connect --config`): creates `~/.vds-connect/config.toml` if missing
//!   and opens it in the system text editor. On macOS, Finder opens `.vds` files via an Apple
//!   Event after launch (see `macos`); launching the app directly opens `config.toml`.
//!
//! The `.vds` file holds `key=value` lines:
//!
//! ```text
//! transport=websocket        ; or tcp
//! url=wss://pve:8006/...     ; websocket only
//! address=10.0.0.5           ; tcp only
//! port=3389                  ; tcp only
//! username=...
//! password=...
//! ws_fingerprint=...         ; websocket only: SHA-256 of the WebSocket server certificate
//! rdp_fingerprint=...        ; SHA-256 of the RDP server certificate
//! delete-this-file=1         ; optional: remove the .vds file right after reading it
//! ```
//!
//! Configuration: `~/.vds-connect/config.toml`. Environment variables `FREERDP_PATH` and
//! `FREERDP_ARGS` override the corresponding settings in `config.toml`.
//!
//! The log goes to a file (see `init_logging`); run from a terminal, it also goes there, together
//! with FreeRDP's own output.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod finder;
mod launcher;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod mstsc;
mod tunnel;

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{bail, Context as _, Result};
use tracing_subscriber::fmt::writer::MakeWriterExt as _;

/// A parsed `.vds` file.
pub struct Connection {
    pub transport: Transport,
    pub username: String,
    pub password: String,
    /// SHA-256 of the RDP server certificate, as hex; checked by FreeRDP.
    pub rdp_fingerprint: Option<String>,
    /// Remove the `.vds` file right after reading it (`delete-this-file=1`).
    pub delete_this_file: bool,
}

pub enum Transport {
    /// RDP client connects to the RDP server directly.
    Tcp { address: String, port: u16 },
    /// RDP client connects to a local tunnel relaying raw RDP over this WebSocket.
    WebSocket {
        url: String,
        /// SHA-256 of the WebSocket server certificate, as hex (required for wss://).
        ws_fingerprint: Option<String>,
    },
}

fn main() {
    let console = std::io::stderr().is_terminal();
    let log = init_logging(console);

    let arg = std::env::args_os().nth(1);
    if matches!(arg.as_deref().and_then(|s| s.to_str()), Some("--config" | "--settings")) {
        open_config_and_exit();
    }

    let path = arg.map(file_path);
    #[cfg(target_os = "macos")]
    if path.is_none() {
        macos::run(log, console);
    }

    let Some(path) = path else {
        open_config_and_exit();
    };

    match connect(&path, log, console) {
        // The tunnel threads end with the process.
        Ok(code) => std::process::exit(code),
        Err(error) => {
            tracing::error!("{error:#}");
            std::process::exit(1);
        }
    }
}

fn open_config_and_exit() -> ! {
    match config::open_in_editor() {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            tracing::error!("{error:#}");
            std::process::exit(1);
        }
    }
}

/// Connects to what the `.vds` file at `path` names and returns the RDP client's exit code.
fn connect(path: &Path, log: Option<File>, console: bool) -> Result<i32> {
    let text = fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let connection = parse(&text)?;
    if connection.delete_this_file {
        match fs::remove_file(path) {
            Ok(()) => tracing::info!(path = %path.display(), "deleted .vds file"),
            Err(error) => tracing::warn!(path = %path.display(), %error, "cannot delete .vds file"),
        }
    }
    let cfg = config::Config::load()?;

    let use_mstsc = match cfg.client {
        config::Client::Freerdp => false,
        config::Client::Mstsc => {
            #[cfg(windows)]
            {
                true
            }
            #[cfg(not(windows))]
            {
                tracing::warn!("client = \"mstsc\" is only supported on Windows; using FreeRDP");
                false
            }
        }
    };

    // Locate FreeRDP before opening the tunnel so a missing binary does not consume a one-time
    // WebSocket ticket.
    let freerdp = if use_mstsc {
        None
    } else {
        let path = finder::find(cfg.freerdp.path.as_deref())?;
        tracing::info!(freerdp = %path.display(), "found FreeRDP");
        Some(path)
    };

    let (host, port) = match &connection.transport {
        Transport::Tcp { address, port } => (address.clone(), *port),
        Transport::WebSocket { url, ws_fingerprint } => {
            let port = tunnel::start(url, ws_fingerprint.as_deref())?;
            ("127.0.0.1".to_owned(), port)
        }
    };

    #[cfg(windows)]
    if use_mstsc {
        return mstsc::run(&host, port, &connection, &cfg.mstsc);
    }

    let freerdp = freerdp.context("FreeRDP path missing")?;
    launcher::run(
        &freerdp,
        &host,
        port,
        &connection,
        cfg.freerdp.args.as_deref(),
        log,
        console,
    )
}

/// The path of a command line argument: the argument itself, or the path of a `file://` URI
/// (percent-decoded, host part dropped).
fn file_path(arg: OsString) -> PathBuf {
    let Some(rest) = arg.to_str().and_then(|arg| arg.strip_prefix("file://")) else {
        return PathBuf::from(arg);
    };
    let path = &rest[rest.find('/').unwrap_or(rest.len())..];

    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let hex = tail.get(..2).and_then(|hex| std::str::from_utf8(hex).ok());
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(decoded) if byte == b'%' => {
                bytes.push(decoded);
                rest = &tail[2..];
            }
            _ => {
                bytes.push(byte);
                rest = tail;
            }
        }
    }

    #[cfg(unix)]
    let path = PathBuf::from(<OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes));
    #[cfg(not(unix))]
    let path = PathBuf::from(String::from_utf8_lossy(&bytes).trim_start_matches('/').to_owned());
    path
}

fn parse(text: &str) -> Result<Connection> {
    let mut fields = HashMap::new();

    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';', '[']) {
            continue;
        }

        // The line may hold a password: report its number only.
        let (key, value) = line
            .split_once('=')
            .with_context(|| format!("line {} is not `key=value`", index + 1))?;
        fields.insert(key.trim().to_ascii_lowercase(), value.trim().to_owned());
    }

    let mut take = |key: &str| fields.remove(key).filter(|value| !value.is_empty());

    let transport = match take("transport").as_deref() {
        Some("tcp") => Transport::Tcp {
            address: take("address").context("missing `address`")?,
            port: take("port")
                .context("missing `port`")?
                .parse()
                .context("invalid `port`")?,
        },
        Some("websocket") => Transport::WebSocket {
            url: take("url").context("missing `url`")?,
            ws_fingerprint: take("ws_fingerprint"),
        },
        Some(other) => bail!("unknown transport `{other}` (expected `tcp` or `websocket`)"),
        None => bail!("missing `transport`"),
    };

    Ok(Connection {
        transport,
        username: take("username").context("missing `username`")?,
        password: take("password").context("missing `password`")?,
        rdp_fingerprint: take("rdp_fingerprint"),
        delete_this_file: take("delete-this-file").as_deref() == Some("1"),
    })
}

/// Hex fingerprint with any `:` separators removed, lowercase.
pub fn normalize_fingerprint(fingerprint: &str) -> String {
    fingerprint.chars().filter(|c| *c != ':').collect::<String>().to_ascii_lowercase()
}

/// Logs to `%LOCALAPPDATA%\vds-connect\vds-connect.log` on Windows,
/// `~/Library/Logs/vds-connect/vds-connect.log` on macOS and the temporary directory elsewhere, and to stderr as well when `console`. Returns another handle to the log
/// file for FreeRDP's output.
fn init_logging(console: bool) -> Option<File> {
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("vds-connect");
    #[cfg(target_os = "macos")]
    let dir = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Logs"))
        .unwrap_or_else(std::env::temp_dir)
        .join("vds-connect");
    #[cfg(not(any(windows, target_os = "macos")))]
    let dir = std::env::temp_dir();

    let file = fs::create_dir_all(&dir).ok().and_then(|()| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("vds-connect.log"))
            .ok()
    });
    let child_output = file.as_ref().and_then(|file| file.try_clone().ok());

    let subscriber = tracing_subscriber::fmt().with_ansi(false);
    match (file, console) {
        (Some(file), true) => subscriber.with_writer(Mutex::new(file).and(std::io::stderr)).init(),
        (Some(file), false) => subscriber.with_writer(Mutex::new(file)).init(),
        (None, true) => subscriber.with_writer(std::io::stderr).init(),
        (None, false) => {}
    }

    child_output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_delete_this_file_flag() {
        let base = "transport=tcp\naddress=127.0.0.1\nport=3389\nusername=u\npassword=p\n";
        assert!(!parse(base).unwrap().delete_this_file);
        assert!(parse(&format!("{base}delete-this-file=1\n")).unwrap().delete_this_file);
        assert!(!parse(&format!("{base}delete-this-file=0\n")).unwrap().delete_this_file);
        assert!(!parse(&format!("{base}delete=1\n")).unwrap().delete_this_file);
    }
}
