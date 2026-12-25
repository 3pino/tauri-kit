//! Platform-specific helpers for desktop downloads/reveal and Android Kotlin bridge.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidInitArgs {
    pub app_id: String,
    pub install_crash_handler: bool,
    pub strip_crash_body: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_tag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidInitResult {
    pub files_dir: Option<String>,
    pub logs_dir: Option<String>,
    pub app_version: Option<String>,
    pub os_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidDeviceStateArgs {
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidExitReasonsArgs {
    pub include_description: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidTextResult {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidNativeSection {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidNativeSectionsResult {
    pub sections: Vec<AndroidNativeSection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidShareArgs {
    pub text: String,
    pub filename: String,
    pub subject: String,
}

/// Saves `text` directly under `downloads_dir` using `filename` (`<app>-log-YYYYMMDD-HHMMSS.txt`).
///
/// If a file with the same name already exists, appends `-1`, `-2`, ... before `.txt`.
pub fn save_unique_file(downloads_dir: &Path, filename: &str, text: &str) -> Result<PathBuf, String> {
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    let safe_name = Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && !n.contains('/') && !n.contains('\\'))
        .unwrap_or("diagnostic-log.txt");

    fs::create_dir_all(downloads_dir)
        .map_err(|e| format!("failed to create downloads directory: {e}"))?;

    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (safe_name, String::new()),
    };

    for attempt in 0..1000u32 {
        let candidate_name = if attempt == 0 {
            safe_name.to_owned()
        } else {
            format!("{stem}-{attempt}{ext}")
        };
        let path = downloads_dir.join(&candidate_name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(text.as_bytes()) {
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(format!("failed to write report file: {e}"));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("failed to create report file: {e}")),
        }
    }

    Err("too many report files with the same timestamp".to_owned())
}

/// Returns a short OS label for `ReportMeta::os` on desktop platforms.
pub fn desktop_os_label() -> String {
    format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Opens the folder containing `path` (or selects `path` on Windows) without pulling extra plugins.
#[cfg(not(target_os = "android"))]
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn()
            .map_err(|e| format!("failed to open file manager: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let target = path.parent().unwrap_or(path);
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| format!("failed to open file manager: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = path;
        Err("opening saved file is unsupported on this platform".to_owned())
    }
}

#[cfg(target_os = "android")]
pub mod android {
    use super::{
        AndroidDeviceStateArgs, AndroidExitReasonsArgs, AndroidInitArgs, AndroidInitResult,
        AndroidNativeSection, AndroidNativeSectionsResult, AndroidShareArgs, AndroidTextResult,
    };
    use tauri::{plugin::PluginHandle, AppHandle, Manager, Runtime};

    pub struct AndroidHandle<R: Runtime>(pub PluginHandle<R>);

    pub fn init<R: Runtime>(
        app: &AppHandle<R>,
        args: AndroidInitArgs,
    ) -> Result<AndroidInitResult, String> {
        app.state::<AndroidHandle<R>>()
            .0
            .run_mobile_plugin("init", args)
            .map_err(|e| e.to_string())
    }

    pub fn device_state<R: Runtime>(
        app: &AppHandle<R>,
        channels: Vec<String>,
    ) -> Result<String, String> {
        let res: AndroidTextResult = app
            .state::<AndroidHandle<R>>()
            .0
            .run_mobile_plugin("deviceState", AndroidDeviceStateArgs { channels })
            .map_err(|e| e.to_string())?;
        Ok(res.text)
    }

    pub fn exit_reasons<R: Runtime>(
        app: &AppHandle<R>,
        include_description: bool,
    ) -> Result<String, String> {
        let res: AndroidTextResult = app
            .state::<AndroidHandle<R>>()
            .0
            .run_mobile_plugin(
                "exitReasons",
                AndroidExitReasonsArgs {
                    include_description,
                },
            )
            .map_err(|e| e.to_string())?;
        Ok(res.text)
    }

    pub fn native_sections<R: Runtime>(
        app: &AppHandle<R>,
    ) -> Result<Vec<AndroidNativeSection>, String> {
        let res: AndroidNativeSectionsResult = app
            .state::<AndroidHandle<R>>()
            .0
            .run_mobile_plugin("nativeSections", ())
            .map_err(|e| e.to_string())?;
        Ok(res.sections)
    }

    pub fn clear_native<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
        app.state::<AndroidHandle<R>>()
            .0
            .run_mobile_plugin("clearNative", ())
            .map_err(|e| e.to_string())
    }

    pub fn share<R: Runtime>(
        app: &AppHandle<R>,
        text: String,
        filename: String,
        subject: String,
    ) -> Result<(), String> {
        app.state::<AndroidHandle<R>>()
            .0
            .run_mobile_plugin(
                "share",
                AndroidShareArgs {
                    text,
                    filename,
                    subject,
                },
            )
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_unique_file_handles_collisions_and_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let p1 = save_unique_file(tmp.path(), "../evil/pinohub-log-20261225-090000.txt", "first")
            .unwrap();
        assert_eq!(p1.parent(), Some(tmp.path()));
        assert_eq!(
            p1.file_name().and_then(|n| n.to_str()),
            Some("pinohub-log-20261225-090000.txt")
        );
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), "first");

        let p2 = save_unique_file(tmp.path(), "pinohub-log-20261225-090000.txt", "second").unwrap();
        assert_eq!(
            p2.file_name().and_then(|n| n.to_str()),
            Some("pinohub-log-20261225-090000-1.txt")
        );
        assert_eq!(std::fs::read_to_string(&p2).unwrap(), "second");
    }
}
