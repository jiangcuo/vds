//! User configuration (`~/.vds-connect/config.toml`).
//!
//! Environment variables (`FREERDP_PATH`, `FREERDP_ARGS`) override values loaded from the file.
//! Launching `vds-connect` without a `.vds` file creates a commented default `config.toml` if
//! missing and opens it in the system text editor.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Context as _, Result};

/// RDP client backend to launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Client {
    #[default]
    Freerdp,
    Mstsc,
}

/// Parsed configuration from `~/.vds-connect/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub client: Client,
    pub freerdp: FreerdpConfig,
    #[cfg(any(windows, test))]
    pub mstsc: MstscConfig,
}

/// `[freerdp]` settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FreerdpConfig {
    pub path: Option<String>,
    pub args: Option<String>,
}

/// `[mstsc]` settings (Windows only).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MstscConfig {
    pub fullscreen: bool,
    pub dynamic_resolution: bool,
    pub sound: bool,
    pub clipboard: bool,
    pub multimon: bool,
    pub extra_rdp: Vec<String>,
}

#[cfg(any(windows, test))]
impl Default for MstscConfig {
    fn default() -> Self {
        Self {
            fullscreen: false,
            dynamic_resolution: true,
            sound: true,
            clipboard: true,
            multimon: false,
            extra_rdp: Vec::new(),
        }
    }
}

const DEFAULT_TEMPLATE: &str = "\
# VDS Connect configuration
# Environment variables (FREERDP_PATH, FREERDP_ARGS) override values in this file.

# Windows only: \"freerdp\" (default) or \"mstsc\" (Windows built-in Remote Desktop).
# Ignored on Linux and macOS.
# client = \"freerdp\"

[freerdp]
# Path to a FreeRDP executable or a directory containing it.
# On Windows, use single quotes so backslashes do not need escaping:
# path = 'C:\\Program Files\\FreeRDP\\sdl-freerdp.exe'
# path = \"\"

# Extra arguments appended after the defaults (/dynamic-resolution /sound /gfx:avc420).
# args = \"/f +clipboard\"

[mstsc]
# Windows only (used when client = \"mstsc\").
# fullscreen = false
# dynamic_resolution = true
# sound = true
# clipboard = true
# multimon = false
#
# Extra lines appended verbatim to the temporary .rdp file:
# extra_rdp = [
#     \"smart sizing:i:1\",
# ]
";

impl Config {
    /// Loads `~/.vds-connect/config.toml`, returning defaults if the file does not exist.
    pub fn load() -> Result<Self> {
        let Some(path) = config_path() else {
            tracing::warn!("cannot determine home directory; using default configuration");
            return Ok(Self::default());
        };

        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        };

        tracing::info!(path = %path.display(), "loaded configuration");
        parse(&text).with_context(|| format!("invalid configuration in {}", path.display()))
    }
}

/// Returns `~/.vds-connect/config.toml`.
pub fn config_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".vds-connect").join("config.toml"))
}

/// Ensures `~/.vds-connect/config.toml` exists (writing the commented template if missing) and
/// opens it in the platform's text editor without waiting for the editor to exit.
pub fn open_in_editor() -> Result<()> {
    let path = config_path().context("cannot determine home directory for config.toml")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("cannot create config directory {}", dir.display()))?;
    }

    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            #[cfg(windows)]
            let content = DEFAULT_TEMPLATE.replace('\n', "\r\n");
            #[cfg(not(windows))]
            let content = DEFAULT_TEMPLATE;
            file.write_all(content.as_bytes())
                .with_context(|| format!("cannot write {}", path.display()))?;
            tracing::info!(path = %path.display(), "created default configuration");
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot create {}", path.display()));
        }
    }

    tracing::info!(path = %path.display(), "opening configuration in editor");
    spawn_editor(&path)
}

fn spawn_editor(path: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    {
        Command::new("notepad.exe")
            .arg(path)
            .spawn()
            .with_context(|| format!("cannot open {} with notepad.exe", path.display()))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-t")
            .arg(path)
            .spawn()
            .with_context(|| format!("cannot open {} with default text editor", path.display()))?;
        Ok(())
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(path)
            .spawn()
            .with_context(|| format!("cannot open {} with xdg-open", path.display()))?;
        Ok(())
    }
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (
            env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
        env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
    }

    #[cfg(not(windows))]
    {
        env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
    }
}

// ── Minimal TOML subset parser ───────────────────────────────────────────────

enum Value {
    Str(String),
    Bool(bool),
    StrArray(Vec<String>),
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let src = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        Self { src, pos: 0, line: 1 }
    }

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.bump();
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(' ' | '\t' | '\r' | '\n')) {
                self.bump();
            }
            if self.peek() == Some('#') {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn expect_line_end(&mut self) -> Result<()> {
        self.skip_inline_ws();
        if self.peek() == Some('#') {
            while let Some(ch) = self.bump() {
                if ch == '\n' {
                    return Ok(());
                }
            }
            return Ok(());
        }
        match self.peek() {
            None => Ok(()),
            Some('\n') => {
                self.bump();
                Ok(())
            }
            Some('\r') => {
                self.bump();
                if self.peek() == Some('\n') {
                    self.bump();
                }
                Ok(())
            }
            Some(other) => bail!("line {}: unexpected character `{other}`", self.line),
        }
    }

    fn parse_ident(&mut self) -> Result<String> {
        let start = self.pos;
        while matches!(self.peek(), Some('a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-')) {
            self.bump();
        }
        if self.pos == start {
            bail!("line {}: expected identifier", self.line);
        }
        Ok(self.src.get(start..self.pos).unwrap_or("").to_owned())
    }

    fn parse_string(&mut self) -> Result<String> {
        let start_line = self.line;
        match self.bump() {
            Some('\'') => {
                let mut out = String::new();
                while let Some(ch) = self.bump() {
                    if ch == '\'' {
                        return Ok(out);
                    }
                    if ch == '\n' || ch == '\r' {
                        bail!("line {start_line}: unterminated literal string");
                    }
                    out.push(ch);
                }
                bail!("line {start_line}: unterminated literal string");
            }
            Some('"') => {
                let mut out = String::new();
                while let Some(ch) = self.bump() {
                    match ch {
                        '"' => return Ok(out),
                        '\n' | '\r' => bail!("line {start_line}: unterminated string"),
                        '\\' => match self.bump() {
                            Some('"') => out.push('"'),
                            Some('\\') => out.push('\\'),
                            Some('n') => out.push('\n'),
                            Some('r') => out.push('\r'),
                            Some('t') => out.push('\t'),
                            Some('b') => out.push('\u{0008}'),
                            Some('f') => out.push('\u{000C}'),
                            Some('u') => out.push(self.parse_unicode_escape(4, start_line)?),
                            Some('U') => out.push(self.parse_unicode_escape(8, start_line)?),
                            Some(other) => {
                                bail!(
                                    "line {start_line}: invalid escape `\\{other}` (use single quotes '...' for Windows paths)"
                                );
                            }
                            None => bail!("line {start_line}: unterminated escape sequence"),
                        },
                        other => out.push(other),
                    }
                }
                bail!("line {start_line}: unterminated string");
            }
            _ => bail!("line {start_line}: expected string"),
        }
    }

    fn parse_unicode_escape(&mut self, digits: usize, line: usize) -> Result<char> {
        let mut hex = String::with_capacity(digits);
        for _ in 0..digits {
            let Some(ch) = self.bump() else {
                bail!("line {line}: truncated unicode escape");
            };
            hex.push(ch);
        }
        let code =
            u32::from_str_radix(&hex, 16).with_context(|| format!("line {line}: invalid unicode escape `\\u{hex}`"))?;
        char::from_u32(code).with_context(|| format!("line {line}: invalid unicode scalar value `{hex}`"))
    }

    fn parse_array(&mut self) -> Result<Vec<String>> {
        let start_line = self.line;
        // Consume '['.
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                Some(']') => {
                    self.bump();
                    return Ok(items);
                }
                Some('\'' | '"') => {
                    items.push(self.parse_string()?);
                    self.skip_ws_and_comments();
                    match self.peek() {
                        Some(',') => {
                            self.bump();
                        }
                        Some(']') => {
                            self.bump();
                            return Ok(items);
                        }
                        Some(other) => {
                            bail!("line {}: expected `,` or `]`, found `{other}`", self.line);
                        }
                        None => bail!("line {start_line}: unterminated array"),
                    }
                }
                Some(other) => {
                    bail!("line {}: expected string or `]` in array, found `{other}`", self.line);
                }
                None => bail!("line {start_line}: unterminated array"),
            }
        }
    }

    fn parse_value(&mut self) -> Result<Value> {
        match self.peek() {
            Some('\'' | '"') => Ok(Value::Str(self.parse_string()?)),
            Some('[') => Ok(Value::StrArray(self.parse_array()?)),
            Some('t' | 'f') => {
                let line = self.line;
                let word = self.parse_ident()?;
                match word.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    _ => bail!("line {line}: invalid value `{word}` (expected string, boolean, or array)"),
                }
            }
            Some(other) => bail!("line {}: unexpected value starting with `{other}`", self.line),
            None => bail!("line {}: missing value", self.line),
        }
    }
}

pub fn parse(text: &str) -> Result<Config> {
    let mut parser = Parser::new(text);
    let mut config = Config::default();
    let mut section: Option<String> = None;

    loop {
        parser.skip_ws_and_comments();
        let Some(ch) = parser.peek() else {
            break;
        };

        if ch == '[' {
            let line = parser.line;
            parser.bump();
            parser.skip_inline_ws();
            let name = parser.parse_ident()?;
            parser.skip_inline_ws();
            if parser.bump() != Some(']') {
                bail!("line {line}: expected `]` after section name");
            }
            parser.expect_line_end()?;
            section = Some(name.to_ascii_lowercase());
            continue;
        }

        let line = parser.line;
        let key = parser.parse_ident()?.to_ascii_lowercase();
        parser.skip_inline_ws();
        if parser.bump() != Some('=') {
            bail!("line {line}: expected `=` after `{key}`");
        }
        parser.skip_inline_ws();
        let value = parser.parse_value()?;
        parser.expect_line_end()?;

        apply(&mut config, section.as_deref(), &key, value, line)?;
    }

    Ok(config)
}

fn apply(config: &mut Config, section: Option<&str>, key: &str, value: Value, line: usize) -> Result<()> {
    match (section, key) {
        (None, "client") => {
            let value = expect_string(value, key, line)?;
            config.client = match value.to_ascii_lowercase().as_str() {
                "freerdp" | "" => Client::Freerdp,
                "mstsc" => Client::Mstsc,
                other => bail!("line {line}: unknown `client` `{other}` (expected `freerdp` or `mstsc`)"),
            };
        }
        (Some("freerdp"), "path") => {
            let value = expect_string(value, key, line)?;
            config.freerdp.path = (!value.is_empty()).then_some(value);
        }
        (Some("freerdp"), "args") => {
            let value = expect_string(value, key, line)?;
            config.freerdp.args = (!value.is_empty()).then_some(value);
        }
        (Some("mstsc"), "fullscreen") => {
            let v = expect_bool(value, key, line)?;
            #[cfg(any(windows, test))]
            {
                config.mstsc.fullscreen = v;
            }
            #[cfg(not(any(windows, test)))]
            let _ = v;
        }
        (Some("mstsc"), "dynamic_resolution") => {
            let v = expect_bool(value, key, line)?;
            #[cfg(any(windows, test))]
            {
                config.mstsc.dynamic_resolution = v;
            }
            #[cfg(not(any(windows, test)))]
            let _ = v;
        }
        (Some("mstsc"), "sound") => {
            let v = expect_bool(value, key, line)?;
            #[cfg(any(windows, test))]
            {
                config.mstsc.sound = v;
            }
            #[cfg(not(any(windows, test)))]
            let _ = v;
        }
        (Some("mstsc"), "clipboard") => {
            let v = expect_bool(value, key, line)?;
            #[cfg(any(windows, test))]
            {
                config.mstsc.clipboard = v;
            }
            #[cfg(not(any(windows, test)))]
            let _ = v;
        }
        (Some("mstsc"), "multimon") => {
            let v = expect_bool(value, key, line)?;
            #[cfg(any(windows, test))]
            {
                config.mstsc.multimon = v;
            }
            #[cfg(not(any(windows, test)))]
            let _ = v;
        }
        (Some("mstsc"), "extra_rdp") => {
            let v = expect_string_array(value, key, line)?;
            #[cfg(any(windows, test))]
            {
                config.mstsc.extra_rdp = v;
            }
            #[cfg(not(any(windows, test)))]
            let _ = v;
        }
        _ => {
            tracing::warn!(
                line,
                section = section.unwrap_or(""),
                key,
                "ignoring unknown configuration key"
            );
        }
    }
    Ok(())
}

fn expect_string(value: Value, key: &str, line: usize) -> Result<String> {
    match value {
        Value::Str(s) => Ok(s),
        _ => bail!("line {line}: `{key}` must be a string"),
    }
}

fn expect_bool(value: Value, key: &str, line: usize) -> Result<bool> {
    match value {
        Value::Bool(b) => Ok(b),
        _ => bail!("line {line}: `{key}` must be a boolean (`true` or `false`)"),
    }
}

fn expect_string_array(value: Value, key: &str, line: usize) -> Result<Vec<String>> {
    match value {
        Value::StrArray(a) => Ok(a),
        _ => bail!("line {line}: `{key}` must be an array of strings"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_template_as_default_config() {
        let cfg = parse(DEFAULT_TEMPLATE).unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn parses_full_config_with_bom_and_crlf() {
        let raw = "\u{FEFF}\
client = \"mstsc\" # use Windows built-in client\r\n\
\r\n\
[freerdp]\r\n\
path = 'C:\\Program Files\\FreeRDP\\sdl-freerdp.exe'\r\n\
args = \"/f +clipboard /t:\\\"My VM\\\"\" # inline comment\r\n\
\r\n\
[mstsc]\r\n\
fullscreen = true\r\n\
dynamic_resolution = false\r\n\
sound = false\r\n\
clipboard = false\r\n\
multimon = true\r\n\
extra_rdp = [\r\n\
    \"smart sizing:i:1\", # scale window\r\n\
    'desktopwidth:i:1920',\r\n\
]\r\n";
        let cfg = parse(raw).unwrap();
        assert_eq!(cfg.client, Client::Mstsc);
        assert_eq!(
            cfg.freerdp.path.as_deref(),
            Some(r"C:\Program Files\FreeRDP\sdl-freerdp.exe")
        );
        assert_eq!(cfg.freerdp.args.as_deref(), Some(r#"/f +clipboard /t:"My VM""#));
        assert!(cfg.mstsc.fullscreen);
        assert!(!cfg.mstsc.dynamic_resolution);
        assert!(!cfg.mstsc.sound);
        assert!(!cfg.mstsc.clipboard);
        assert!(cfg.mstsc.multimon);
        assert_eq!(cfg.mstsc.extra_rdp, vec!["smart sizing:i:1", "desktopwidth:i:1920"]);
    }

    #[test]
    fn rejects_invalid_client() {
        let err = parse("client = \"rdp\"\n").unwrap_err();
        assert!(err.to_string().contains("line 1"));
    }

    #[test]
    fn suggests_single_quotes_for_windows_path_escape_error() {
        let err = parse("[freerdp]\npath = \"C:\\Program Files\\freerdp.exe\"\n").unwrap_err();
        assert!(err.to_string().contains("single quotes"));
    }

    #[test]
    fn rejects_wrong_value_type() {
        let err = parse("[mstsc]\nfullscreen = \"true\"\n").unwrap_err();
        assert!(err.to_string().contains("boolean"));
    }

    #[test]
    fn ignores_unknown_keys() {
        let cfg = parse("[future]\nfoo = \"bar\"\n").unwrap();
        assert_eq!(cfg, Config::default());
    }
}
