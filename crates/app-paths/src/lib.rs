//! Unified data folder layout for 3pino Works apps (independent of Tauri).
//!
//! - Desktop (Linux / Windows / macOS): `~/.3pino-works/<app>/` (or `$THREEPINO_WORKS_HOME/<app>/`)
//! - Shared across apps: `<root>/shared/themes/`
//! - Android: `<filesDir>/3pino-works/<app>/` (caller injects `filesDir`)
//!
//! Subdirectories under `<app>/`:
//! - `settings.jsonc`: user-editable settings (UTF-8 / LF, comments allowed)
//! - `secrets/`: credentials and keys (`0700` dir / `0600` files on Unix; inherits user ACL on Windows)
//! - `local/`: device-local state (`device.json`, `window-state.json`, `state.json`, migration files)
//! - `cache/`: rebuildable cache
//! - `logs/`: diagnostic logs
//! - `models/`: large model binaries (e.g. GGUF)
//! - `tools/`: large external tools (e.g. adb, ffmpeg)

pub mod fs;
pub mod jsonc;
pub mod migrate;

use std::fmt;
use std::path::{Path, PathBuf};

/// Environment variable overriding the desktop works root directory (must be an absolute path).
pub const HOME_ENV: &str = "THREEPINO_WORKS_HOME";

/// Root directory name under the user's home directory on desktop OSes.
pub const ROOT_DIR_NAME: &str = ".3pino-works";

/// Root directory name under an Android app's `filesDir`.
pub const ANDROID_ROOT_DIR_NAME: &str = "3pino-works";

/// Errors returned while resolving 3pino Works paths.
#[derive(Debug)]
pub enum PathError {
    /// `THREEPINO_WORKS_HOME` is set to an empty or non-absolute path.
    InvalidHomeEnv(String),
    /// The platform home directory environment variable is missing or not absolute.
    MissingHome(&'static str),
    /// A caller-supplied root or `filesDir` is not an absolute path.
    RelativePath(PathBuf),
    /// An app id is empty, too long, or contains disallowed characters.
    InvalidAppId(String),
    /// [`WorksHome::resolve`] was called on Android instead of [`WorksHome::from_android_files_dir`].
    AndroidRootRequired,
    /// An underlying filesystem error.
    Io(std::io::Error),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHomeEnv(val) => {
                write!(f, "{HOME_ENV} must be a non-empty absolute path (got {val:?})")
            }
            Self::MissingHome(var) => {
                write!(f, "could not resolve home directory: {var} is missing or not absolute")
            }
            Self::RelativePath(path) => {
                write!(f, "path must be absolute: {}", path.display())
            }
            Self::InvalidAppId(id) => {
                write!(f, "invalid app id: {id:?}")
            }
            Self::AndroidRootRequired => {
                write!(f, "on Android, pass filesDir to WorksHome::from_android_files_dir")
            }
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for PathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for PathError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Validates a 3pino Works app id (`works/apps.json`): 1..=32 ASCII lowercase letters, digits, or `-`.
pub fn is_valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The resolved root of the unified 3pino Works data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorksHome {
    root: PathBuf,
}

impl WorksHome {
    /// Resolves the desktop root using `THREEPINO_WORKS_HOME` if set, otherwise
    /// `$HOME/.3pino-works` (Unix) or `%USERPROFILE%\.3pino-works` (Windows).
    ///
    /// On Android this returns [`PathError::AndroidRootRequired`]; use
    /// [`Self::from_android_files_dir`] instead.
    pub fn resolve() -> Result<Self, PathError> {
        #[cfg(target_os = "android")]
        {
            Err(PathError::AndroidRootRequired)
        }
        #[cfg(not(target_os = "android"))]
        {
            let override_val = std::env::var_os(HOME_ENV);
            #[cfg(windows)]
            let (home_var, home_val) = ("USERPROFILE", std::env::var_os("USERPROFILE"));
            #[cfg(not(windows))]
            let (home_var, home_val) = ("HOME", std::env::var_os("HOME"));
            Self::resolve_from(override_val, home_var, home_val)
        }
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    fn resolve_from(
        override_val: Option<std::ffi::OsString>,
        home_var: &'static str,
        home_val: Option<std::ffi::OsString>,
    ) -> Result<Self, PathError> {
        if let Some(raw) = override_val {
            let path = PathBuf::from(&raw);
            if raw.is_empty() || !path.is_absolute() {
                return Err(PathError::InvalidHomeEnv(raw.to_string_lossy().into_owned()));
            }
            return Ok(Self { root: path });
        }
        let Some(raw_home) = home_val else {
            return Err(PathError::MissingHome(home_var));
        };
        let home = PathBuf::from(&raw_home);
        if raw_home.is_empty() || !home.is_absolute() {
            return Err(PathError::MissingHome(home_var));
        }
        Ok(Self {
            root: home.join(ROOT_DIR_NAME),
        })
    }

    /// Creates a [`WorksHome`] rooted at an explicit absolute directory (for tests or overrides).
    pub fn from_root(root: impl Into<PathBuf>) -> Result<Self, PathError> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(PathError::RelativePath(root));
        }
        Ok(Self { root })
    }

    /// Creates a [`WorksHome`] under an Android app's `filesDir`: `<filesDir>/3pino-works`.
    pub fn from_android_files_dir(files_dir: impl Into<PathBuf>) -> Result<Self, PathError> {
        let files_dir = files_dir.into();
        if !files_dir.is_absolute() {
            return Err(PathError::RelativePath(files_dir));
        }
        Ok(Self {
            root: files_dir.join(ANDROID_ROOT_DIR_NAME),
        })
    }

    /// The root directory (`~/.3pino-works` or `<filesDir>/3pino-works`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Cross-app shared directory (`<root>/shared`).
    pub fn shared(&self) -> PathBuf {
        self.root.join("shared")
    }

    /// Cross-app shared themes directory (`<root>/shared/themes`).
    pub fn shared_themes(&self) -> PathBuf {
        self.shared().join("themes")
    }

    /// Paths for a specific app (`<root>/<app_id>`).
    pub fn app(&self, app_id: &str) -> Result<AppPaths, PathError> {
        if !is_valid_app_id(app_id) {
            return Err(PathError::InvalidAppId(app_id.to_owned()));
        }
        Ok(AppPaths {
            root: self.root.join(app_id),
        })
    }
}

/// Standard paths under a single app's unified data directory (`<root>/<app_id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    /// Wraps an already-resolved absolute app directory (useful in tests).
    pub fn from_root(root: impl Into<PathBuf>) -> Result<Self, PathError> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(PathError::RelativePath(root));
        }
        Ok(Self { root })
    }

    /// The app root directory (`<root>/<app_id>`).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// User-editable settings file (`<app>/settings.jsonc`).
    pub fn settings_jsonc(&self) -> PathBuf {
        self.root.join("settings.jsonc")
    }

    /// Secrets directory (`<app>/secrets`).
    pub fn secrets_dir(&self) -> PathBuf {
        self.root.join("secrets")
    }

    /// Device-local directory (`<app>/local`).
    pub fn local_dir(&self) -> PathBuf {
        self.root.join("local")
    }

    /// Rebuildable cache directory (`<app>/cache`).
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Logs directory (`<app>/logs`).
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Large model binaries directory (`<app>/models`).
    pub fn models_dir(&self) -> PathBuf {
        self.root.join("models")
    }

    /// Large external tools directory (`<app>/tools`).
    pub fn tools_dir(&self) -> PathBuf {
        self.root.join("tools")
    }

    /// Device identity and per-device flags (`<app>/local/device.json`).
    pub fn device_json(&self) -> PathBuf {
        self.local_dir().join("device.json")
    }

    /// Desktop window state (`<app>/local/window-state.json`).
    pub fn window_state_json(&self) -> PathBuf {
        self.local_dir().join("window-state.json")
    }

    /// Local UI/runtime state (`<app>/local/state.json`).
    pub fn state_json(&self) -> PathBuf {
        self.local_dir().join("state.json")
    }

    /// Migration lock file (`<app>/local/migration.lock`).
    pub fn migration_lock(&self) -> PathBuf {
        self.local_dir().join("migration.lock")
    }

    /// Migration completion record (`<app>/local/migration-state.json`).
    pub fn migration_state_json(&self) -> PathBuf {
        self.local_dir().join("migration-state.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn abs(suffix: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\{suffix}"))
        } else {
            PathBuf::from(format!("/{suffix}"))
        }
    }

    #[test]
    fn validates_app_ids() {
        for ok in ["pinohub", "disnans", "fixplor", "kakiume", "offsave", "widfull", "my-app-2"] {
            assert!(is_valid_app_id(ok), "{ok} should be valid");
        }
        for bad in ["", "Pinohub", "../etc", "a/b", "a\\b", "with space", "a_b"] {
            assert!(!is_valid_app_id(bad), "{bad} should be invalid");
        }
        assert!(!is_valid_app_id(&"a".repeat(33)));
    }

    #[test]
    fn resolves_override_and_default_home() {
        let override_path = abs("custom-works");
        let home_path = abs("home-user");

        let from_override = WorksHome::resolve_from(
            Some(override_path.clone().into_os_string()),
            "HOME",
            Some(home_path.clone().into_os_string()),
        )
        .unwrap();
        assert_eq!(from_override.root(), override_path.as_path());

        let from_home =
            WorksHome::resolve_from(None, "HOME", Some(home_path.clone().into_os_string())).unwrap();
        assert_eq!(from_home.root(), home_path.join(ROOT_DIR_NAME).as_path());
        assert_eq!(from_home.shared_themes(), home_path.join(ROOT_DIR_NAME).join("shared").join("themes"));
    }

    #[test]
    fn rejects_relative_or_empty_override_and_missing_home() {
        assert!(matches!(
            WorksHome::resolve_from(Some(OsString::from("")), "HOME", Some(abs("u").into_os_string())),
            Err(PathError::InvalidHomeEnv(_))
        ));
        assert!(matches!(
            WorksHome::resolve_from(Some(OsString::from("relative/dir")), "HOME", Some(abs("u").into_os_string())),
            Err(PathError::InvalidHomeEnv(_))
        ));
        assert!(matches!(
            WorksHome::resolve_from(None, "HOME", None),
            Err(PathError::MissingHome("HOME"))
        ));
        assert!(matches!(
            WorksHome::resolve_from(None, "HOME", Some(OsString::from("relative"))),
            Err(PathError::MissingHome("HOME"))
        ));
    }

    #[test]
    fn builds_android_and_app_paths() {
        let files_dir = abs("data/user/0/dev.widfull.app/files");
        let home = WorksHome::from_android_files_dir(&files_dir).unwrap();
        assert_eq!(home.root(), files_dir.join(ANDROID_ROOT_DIR_NAME).as_path());

        let app = home.app("widfull").unwrap();
        assert_eq!(app.settings_jsonc(), home.root().join("widfull").join("settings.jsonc"));
        assert_eq!(app.secrets_dir(), home.root().join("widfull").join("secrets"));
        assert_eq!(app.local_dir(), home.root().join("widfull").join("local"));
        assert_eq!(app.cache_dir(), home.root().join("widfull").join("cache"));
        assert_eq!(app.logs_dir(), home.root().join("widfull").join("logs"));
        assert_eq!(app.models_dir(), home.root().join("widfull").join("models"));
        assert_eq!(app.tools_dir(), home.root().join("widfull").join("tools"));
        assert_eq!(app.device_json(), app.local_dir().join("device.json"));
        assert_eq!(app.window_state_json(), app.local_dir().join("window-state.json"));
        assert_eq!(app.state_json(), app.local_dir().join("state.json"));
        assert_eq!(app.migration_lock(), app.local_dir().join("migration.lock"));
        assert_eq!(app.migration_state_json(), app.local_dir().join("migration-state.json"));
        assert!(matches!(home.app("../bad"), Err(PathError::InvalidAppId(_))));
        assert!(matches!(WorksHome::from_root("relative"), Err(PathError::RelativePath(_))));
        assert!(matches!(WorksHome::from_android_files_dir("relative"), Err(PathError::RelativePath(_))));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn resolve_reads_process_env_var() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev = std::env::var_os(HOME_ENV);
        let expected = abs("threepino-env-test");
        std::env::set_var(HOME_ENV, &expected);
        let resolved = WorksHome::resolve().unwrap();
        match prev {
            Some(v) => std::env::set_var(HOME_ENV, v),
            None => std::env::remove_var(HOME_ENV),
        }
        assert_eq!(resolved.root(), expected.as_path());
    }
}
