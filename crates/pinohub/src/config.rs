//! pinohub's config file on a PC: `<config dir>/pinohub/config.json`,
//! `{"schema_version":1,"server_url":"http://…"}`. The config dir is `$XDG_CONFIG_HOME` (or `~/.config`)
//! on Linux, `%APPDATA%` on Windows, `~/Library/Application Support` on macOS;
//! `PINOHUB_CONFIG_DIR` (an absolute path) replaces `<config dir>/pinohub`.
//! Readable without pinohub running.

use std::path::{Path, PathBuf};

/// The folder pinohub keeps its config in.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PINOHUB_CONFIG_DIR").map(PathBuf::from) {
        return dir.is_absolute().then_some(dir);
    }
    dirs::config_dir().map(|d| d.join("pinohub"))
}

/// The server's address in the config file of `dir`: `http` or `https`, no trailing slash.
/// None when the file is missing, unreadable, of another shape or holds something else.
pub fn server_in(dir: &Path) -> Option<String> {
    let bytes = std::fs::read(dir.join("config.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let url = v.get("server_url")?.as_str()?.trim().trim_end_matches('/');
    (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
}

/// The server pinohub holds on this PC. On Android there is no file: ask the plugin (`server`).
pub fn server_url() -> Option<String> {
    server_in(&config_dir()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tauri-kit-pinohub-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_the_address_and_ignores_broken_or_missing_files() {
        let dir = temp("read");
        assert_eq!(server_in(&dir), None);
        std::fs::write(dir.join("config.json"), r#"{"schema_version":1,"server_url":"http://100.1.2.3:8100/"}"#).unwrap();
        assert_eq!(server_in(&dir).as_deref(), Some("http://100.1.2.3:8100"));
        std::fs::write(dir.join("config.json"), r#"{"schema_version":1,"server_url":null}"#).unwrap();
        assert_eq!(server_in(&dir), None);
        std::fs::write(dir.join("config.json"), r#"{"schema_version":1,"server_url":"file:///etc"}"#).unwrap();
        assert_eq!(server_in(&dir), None);
        std::fs::write(dir.join("config.json"), "not json").unwrap();
        assert_eq!(server_in(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
