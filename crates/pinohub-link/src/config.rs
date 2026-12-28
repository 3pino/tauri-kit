//! The server to use on a PC, and pinohub's files.
//!
//! The address is [`ENV_SERVER_URL`] when set (development), else what pinohub holds, read from its config file:
//! 1. `PINOHUB_CONFIG_DIR` (if set; must be an absolute path).
//! 2. Unified folder `~/.3pino-works/pinohub/` (or `$THREEPINO_WORKS_HOME/pinohub/`). Its `local/` is under `app/`
//!    once pinohub has moved it there.
//! 3. Legacy folder `<config dir>/pinohub/` (`$XDG_CONFIG_HOME` / `~/.config` on Linux,
//!    `%APPDATA%` on Windows, `~/Library/Application Support` on macOS).
//!
//! Inside a folder, `settings.jsonc` is checked before `config.json`. Readable without pinohub running.

use std::path::{Path, PathBuf};

/// The address a developer gives an app or a CLI in place of pinohub's (not shown on any screen).
pub const ENV_SERVER_URL: &str = "PINOHUB_SERVER_URL";

/// [`ENV_SERVER_URL`], when set: without a trailing slash, `http://` added when it has no scheme. A value that does
/// not work fails to connect; it does not fall back to pinohub's (which may be the server in real use).
pub fn override_url() -> Option<String> {
    normalize_override(&std::env::var(ENV_SERVER_URL).ok()?)
}

fn normalize_override(value: &str) -> Option<String> {
    let url = value.trim().trim_end_matches('/');
    if url.is_empty() {
        None
    } else if url.contains("://") {
        Some(url.to_string())
    } else {
        Some(format!("http://{url}"))
    }
}

/// The folder pinohub keeps its config in (new unified folder if populated, else legacy).
pub fn config_dir() -> Option<PathBuf> {
    let dirs = candidate_config_dirs();
    if dirs.is_empty() {
        return None;
    }
    for dir in &dirs {
        if has_config_file(dir) {
            return Some(dir.clone());
        }
    }
    // Preserve previous behavior when no file exists yet: return override if set, else legacy.
    dirs.last().cloned()
}

/// Candidate config folders in priority order (override only, or `[new, legacy]`).
pub(crate) fn candidate_config_dirs() -> Vec<PathBuf> {
    let override_val = std::env::var_os("PINOHUB_CONFIG_DIR");
    let unified = app_paths::WorksHome::resolve()
        .ok()
        .and_then(|home| home.app("pinohub").ok())
        .map(|app| app.root().to_path_buf());
    let legacy = dirs::config_dir().map(|d| d.join("pinohub"));
    candidate_dirs_from(override_val, unified, legacy)
}

fn candidate_dirs_from(
    override_val: Option<std::ffi::OsString>,
    unified: Option<PathBuf>,
    legacy: Option<PathBuf>,
) -> Vec<PathBuf> {
    if let Some(raw) = override_val {
        let dir = PathBuf::from(raw);
        return if dir.is_absolute() {
            vec![dir]
        } else {
            Vec::new()
        };
    }
    let mut out = Vec::new();
    if let Some(dir) = unified {
        out.push(dir);
    }
    if let Some(dir) = legacy {
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

fn has_config_file(dir: &Path) -> bool {
    dir.join("settings.jsonc").exists() || dir.join("config.json").exists()
}

fn normalize_http_url(value: Option<&serde_json::Value>) -> Option<String> {
    let url = value?.as_str()?.trim().trim_end_matches('/');
    (url.starts_with("http://") || url.starts_with("https://")).then(|| url.to_string())
}

enum ServerLookup {
    /// File existed and authoritatively defines (or breaks) `server_url`.
    Found(Option<String>),
    /// No file in this directory defines `server_url`; caller may check the next fallback.
    NotFound,
}

fn read_server_entry(dir: &Path) -> ServerLookup {
    let settings_path = dir.join("settings.jsonc");
    if settings_path.exists() {
        let Ok(bytes) = std::fs::read(&settings_path) else {
            return ServerLookup::Found(None);
        };
        let Ok(v) = app_paths::jsonc::parse_value(&bytes) else {
            return ServerLookup::Found(None);
        };
        let Some(obj) = v.as_object() else {
            return ServerLookup::Found(None);
        };
        if let Some(val) = obj.get("server_url") {
            return ServerLookup::Found(normalize_http_url(Some(val)));
        }
    }

    let config_path = dir.join("config.json");
    if config_path.exists() {
        let Ok(bytes) = std::fs::read(&config_path) else {
            return ServerLookup::Found(None);
        };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return ServerLookup::Found(None);
        };
        return ServerLookup::Found(normalize_http_url(v.get("server_url")));
    }

    ServerLookup::NotFound
}

/// The server's address in the config file of `dir` (`settings.jsonc` first, then `config.json`):
/// `http` or `https`, no trailing slash.
/// None when the file is missing, unreadable, of another shape or holds something else.
pub fn server_in(dir: &Path) -> Option<String> {
    match read_server_entry(dir) {
        ServerLookup::Found(url) => url,
        ServerLookup::NotFound => None,
    }
}

fn server_in_candidates(dirs: &[PathBuf]) -> Option<String> {
    for dir in dirs {
        match read_server_entry(dir) {
            ServerLookup::Found(url) => return url,
            ServerLookup::NotFound => continue,
        }
    }
    None
}

/// The server to use on this PC: [`ENV_SERVER_URL`], else the one pinohub holds (new unified folder first, then
/// legacy folder). On Android there is no file: ask the plugin (`server`).
pub fn server_url() -> Option<String> {
    override_url().or_else(file_server_url)
}

/// The address in pinohub's config file.
pub(crate) fn file_server_url() -> Option<String> {
    server_in_candidates(&candidate_config_dirs())
}

/// The version pinohub last started as (`started_version`: `local/device.json`, or the old `config.json`). It
/// writes it at each start of another version.
pub fn started_version() -> Option<String> {
    started_version_in(&candidate_config_dirs())
}

/// `local/device.json` of the folder `dir`, in `app/local/` once pinohub has moved it there.
fn device_json(dir: &Path) -> PathBuf {
    app_paths::AppPaths::from_root(dir)
        .map_or_else(|_| dir.join("local").join("device.json"), |app| app.device_json())
}

fn started_version_in(dirs: &[PathBuf]) -> Option<String> {
    dirs.iter()
        .flat_map(|dir| [device_json(dir), dir.join("config.json")])
        .find_map(|file| {
            let value: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
            let version = value.get("started_version")?.as_str()?;
            (!version.is_empty()).then(|| version.to_string())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("tauri-kit-pinohub-{name}-"))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn the_developers_address_is_taken_as_given() {
        assert_eq!(normalize_override(" http://dev:8100/ ").as_deref(), Some("http://dev:8100"));
        assert_eq!(normalize_override("https://dev.example").as_deref(), Some("https://dev.example"));
        assert_eq!(normalize_override("localhost:8100").as_deref(), Some("http://localhost:8100"));
        assert_eq!(normalize_override(""), None);
        assert_eq!(normalize_override("  "), None);
    }

    #[test]
    fn the_started_version_is_read_from_the_new_folder_then_the_old() {
        let unified = temp("started-new");
        let legacy = temp("started-old");
        let dirs = [unified.path().to_path_buf(), legacy.path().to_path_buf()];
        assert_eq!(started_version_in(&dirs), None);
        std::fs::write(legacy.path().join("config.json"), r#"{"started_version":"0.3.15"}"#).unwrap();
        assert_eq!(started_version_in(&dirs).as_deref(), Some("0.3.15"));
        std::fs::create_dir_all(unified.path().join("local")).unwrap();
        std::fs::write(unified.path().join("local/device.json"), "not json").unwrap();
        assert_eq!(started_version_in(&dirs).as_deref(), Some("0.3.15"));
        std::fs::write(unified.path().join("local/device.json"), r#"{"device_id":"x","started_version":"0.3.16"}"#).unwrap();
        assert_eq!(started_version_in(&dirs).as_deref(), Some("0.3.16"));
        // Moved into `app/`
        std::fs::create_dir(unified.path().join("app")).unwrap();
        std::fs::rename(unified.path().join("local"), unified.path().join("app/local")).unwrap();
        assert_eq!(started_version_in(&dirs).as_deref(), Some("0.3.16"));
    }

    #[test]
    fn reads_the_address_and_ignores_broken_or_missing_files() {
        let dir = temp("read");
        assert_eq!(server_in(dir.path()), None);
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"schema_version":1,"server_url":"http://100.1.2.3:8100/"}"#,
        )
        .unwrap();
        assert_eq!(server_in(dir.path()).as_deref(), Some("http://100.1.2.3:8100"));
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"schema_version":1,"server_url":null}"#,
        )
        .unwrap();
        assert_eq!(server_in(dir.path()), None);
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"schema_version":1,"server_url":"file:///etc"}"#,
        )
        .unwrap();
        assert_eq!(server_in(dir.path()), None);
        std::fs::write(dir.path().join("config.json"), "not json").unwrap();
        assert_eq!(server_in(dir.path()), None);
    }

    #[test]
    fn reads_settings_jsonc_before_config_json_and_falls_back_to_legacy() {
        let unified = temp("unified");
        let legacy = temp("legacy");
        let dirs = candidate_dirs_from(
            None,
            Some(unified.path().to_path_buf()),
            Some(legacy.path().to_path_buf()),
        );
        assert_eq!(dirs, vec![unified.path().to_path_buf(), legacy.path().to_path_buf()]);

        // Legacy only -> reads legacy config.json.
        std::fs::write(
            legacy.path().join("config.json"),
            r#"{"schema_version":1,"server_url":"http://legacy:8100/"}"#,
        )
        .unwrap();
        assert_eq!(server_in_candidates(&dirs).as_deref(), Some("http://legacy:8100"));

        // Unified settings.jsonc without server_url -> still falls back to legacy.
        std::fs::write(
            unified.path().join("settings.jsonc"),
            "// comment\n{ \"schemaVersion\": 1 }\n",
        )
        .unwrap();
        assert_eq!(server_in_candidates(&dirs).as_deref(), Some("http://legacy:8100"));

        // Unified settings.jsonc explicitly sets server_url: null -> stops fallback.
        std::fs::write(
            unified.path().join("settings.jsonc"),
            "// cleared\n{ \"server_url\": null }\n",
        )
        .unwrap();
        assert_eq!(server_in_candidates(&dirs), None);

        // Unified settings.jsonc sets a valid URL -> overrides legacy.
        std::fs::write(
            unified.path().join("settings.jsonc"),
            "// new\n{ \"server_url\": \"https://new.example:8100/\", }\n",
        )
        .unwrap();
        assert_eq!(
            server_in_candidates(&dirs).as_deref(),
            Some("https://new.example:8100")
        );

        // Broken unified settings.jsonc -> does not silently revert to legacy.
        std::fs::write(unified.path().join("settings.jsonc"), "{ broken").unwrap();
        assert_eq!(server_in_candidates(&dirs), None);

        // Relative override yields empty candidates (matches prior behavior).
        assert!(candidate_dirs_from(
            Some(std::ffi::OsString::from("relative/pinohub")),
            Some(unified.path().to_path_buf()),
            Some(legacy.path().to_path_buf()),
        )
        .is_empty());
    }
}
