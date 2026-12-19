//! Locates the FreeRDP client.
//!
//! Search order: `FREERDP_PATH` environment variable, then `[freerdp] path` from `config.toml`
//! (either the client itself or a directory holding it). Otherwise: on Windows the directory of
//! this executable; on macOS the `MacFreeRDP.app` bundled next to this executable
//! (`VDS Connect.app/Contents/MacOS`), `/opt/homebrew/bin` and `/usr/local/bin`; elsewhere
//! `/usr/local/bin` and `/usr/bin`; then `PATH`.

use std::env;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

/// Client names, preferred first.
const NAMES: &[&str] = &[
    "sdl-freerdp3",
    "sdl3-freerdp",
    "sdl-freerdp",
    "sdl2-freerdp",
    "xfreerdp3",
    "xfreerdp",
    "freerdp3-x11",
    "freerdp-x11",
    "wlfreerdp3",
    "wlfreerdp",
    "wfreerdp",
];

pub fn find(configured_path: Option<&str>) -> Result<PathBuf> {
    if let Some(path) = env::var_os("FREERDP_PATH").filter(|v| !v.is_empty()) {
        return resolve_explicit(&PathBuf::from(path), "FREERDP_PATH");
    }

    if let Some(path) = configured_path.filter(|v| !v.is_empty()) {
        return resolve_explicit(Path::new(path), "freerdp.path in config.toml");
    }

    default_dirs()
        .iter()
        .find_map(|dir| search(dir))
        .ok_or_else(|| anyhow::anyhow!("no FreeRDP client found; set FREERDP_PATH or freerdp.path in config.toml"))
}

fn resolve_explicit(path: &Path, source: &str) -> Result<PathBuf> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if let Some(client) = search(path) {
        return Ok(client);
    }
    bail!("no FreeRDP client at {source} ({})", path.display());
}

fn search(dir: &Path) -> Option<PathBuf> {
    NAMES
        .iter()
        .map(|name| dir.join(format!("{name}{}", env::consts::EXE_SUFFIX)))
        .find(|path| path.is_file())
}

fn default_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let exe_dir = env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));

    if cfg!(windows) {
        dirs.extend(exe_dir);
    } else if cfg!(target_os = "macos") {
        if let Some(dir) = exe_dir {
            dirs.push(dir.join("MacFreeRDP.app/Contents/MacOS"));
        }
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    } else {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
    }

    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path));
    }

    dirs
}
