//! A self-made updater for Android (the official updater plugin does not support Android).
//! Commands are not handled in Rust; they go straight to the Kotlin plugin (this does nothing on desktop).
//!
//! Usage in an app:
//! - Set `plugins.apk-updater.repo` in `tauri.conf.json` to the GitHub repository that hosts the releases
//!   (for example `3pino/offsave`). Downloading an APK and checking the latest release are allowed
//!   for this repository only.
//! - Register it with `.plugin(tauri_plugin_apk_updater::init())` and add the permission `apk-updater:default`.

use serde::Deserialize;
use tauri::{
    plugin::{Builder, TauriPlugin},
    Runtime,
};

/// `plugins.apk-updater` in `tauri.conf.json`
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// `owner/name` (a GitHub repository)
    pub repo: String,
}

/// Whether `repo` has the form `owner/name`. The same rule as the Kotlin side (`UrlRules`).
pub fn is_valid_repo(repo: &str) -> bool {
    let part = |s: &str| !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && s != "." && s != "..";
    match repo.split_once('/') {
        Some((owner, name)) => part(owner) && part(name),
        None => false,
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R, Config> {
    Builder::<R, Config>::new("apk-updater")
        .setup(|_app, api| {
            let repo = &api.config().repo;
            if !is_valid_repo(repo) {
                return Err(format!("plugins.apk-updater.repo in tauri.conf.json must look like `owner/name`: {repo}").into());
            }
            #[cfg(target_os = "android")]
            api.register_android_plugin("dev.threepino.apkupdater", "ApkUpdaterPlugin")?;
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_slash_name_is_a_repo() {
        assert!(is_valid_repo("3pino/offsave"));
        assert!(is_valid_repo("a-b_c/d.e"));
    }

    #[test]
    fn anything_else_is_not() {
        assert!(!is_valid_repo(""));
        assert!(!is_valid_repo("offsave"));
        assert!(!is_valid_repo("/offsave"));
        assert!(!is_valid_repo("3pino/"));
        assert!(!is_valid_repo("3pino/offsave/extra"));
        assert!(!is_valid_repo("3pino/../x"));
        assert!(!is_valid_repo("../offsave"));
        assert!(!is_valid_repo("3pino/off save"));
        assert!(!is_valid_repo("3pino/offsave@evil"));
    }

    #[test]
    fn config_reads_repo() {
        let c: Config = serde_json::from_str(r#"{"repo":"3pino/offsave"}"#).unwrap();
        assert_eq!(c.repo, "3pino/offsave");
        assert!(serde_json::from_str::<Config>("null").is_err());
    }
}
