//! Runs FreeRDP and waits for it to exit.

use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result};

use crate::{normalize_fingerprint, Connection};

/// Returns FreeRDP's exit code.
pub fn run(
    freerdp: &Path,
    host: &str,
    port: u16,
    connection: &Connection,
    configured_args: Option<&str>,
    log: Option<File>,
    console: bool,
) -> Result<i32> {
    let host = if host.contains(':') { format!("[{host}]") } else { host.to_owned() };

    let mut command = Command::new(freerdp);
    command
        .arg(format!("/v:{host}:{port}"))
        .arg(format!("/u:{}", connection.username))
        .arg(format!("/p:{}", connection.password))
        .arg(match &connection.rdp_fingerprint {
            Some(fingerprint) => format!("/cert:fingerprint:sha256:{}", normalize_fingerprint(fingerprint)),
            None => "/cert:ignore".to_owned(),
        })
        .args(["/dynamic-resolution", "/sound", "/gfx:avc420"]);

    // Extra FreeRDP arguments (FREERDP_ARGS overrides config.toml); they come last so they
    // override the defaults above.
    let extra = std::env::var_os("FREERDP_ARGS")
        .filter(|v| !v.is_empty())
        .map(|v| ("FREERDP_ARGS", v.to_string_lossy().into_owned()))
        .or_else(|| {
            configured_args
                .filter(|s| !s.trim().is_empty())
                .map(|s| ("config.toml", s.to_owned()))
        });
    if let Some((source, raw)) = extra {
        let args = split_args(&raw);
        if !args.is_empty() {
            tracing::info!(source, count = args.len(), "adding extra FreeRDP arguments");
            command.args(args);
        }
    }

    // FreeRDP's own output goes to the terminal we run in, or else to our log.
    if console {
        // inherited
    } else if let Some(log) = log {
        if let Ok(stderr) = log.try_clone() {
            command.stdout(log).stderr(stderr);
        }
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        // No console window for console-subsystem clients such as sdl-freerdp.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    tracing::info!(%host, port, "starting FreeRDP");
    let status = command
        .status()
        .with_context(|| format!("cannot start {}", freerdp.display()))?;

    let code = status.code().unwrap_or(1);
    tracing::info!(code, "FreeRDP exited");

    Ok(code)
}

/// Splits an argument string by whitespace while respecting `'...'` and `"..."` quotes.
/// Backslashes are preserved (for Windows paths) except `\"` inside double quotes.
fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('"') => match ch {
                '"' => quote = None,
                '\\' if chars.peek() == Some(&'"') => {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                }
                other => current.push(other),
            },
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some(_) => {}
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                other => {
                    current.push(other);
                    in_token = true;
                }
            },
        }
    }

    if in_token {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_quoted_and_windows_path_args() {
        let args = split_args(r#"/f /t:"My VM" /drive:share,C:\Users\Alice '/kbd:0x409'"#);
        assert_eq!(
            args,
            vec!["/f", "/t:My VM", r"/drive:share,C:\Users\Alice", "/kbd:0x409"]
        );
    }
}
