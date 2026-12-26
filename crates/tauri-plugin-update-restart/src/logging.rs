//! The plugin's warnings. A Windows app has nowhere to print to, so they also go to the app's log
//! (`<app>/logs/app.log`, which `tauri-plugin-diag` puts into reports).

use std::path::PathBuf;
use std::time::Duration;

/// How long to wait for another writer of the log: short, so that closing stays in time
const LOCK_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Default)]
pub struct Log(Option<diag_log::SingleProcessLog>);

impl Log {
    /// The log of the desktop app `app_id`. Without a data folder, warnings are only printed.
    #[cfg(not(target_os = "android"))]
    pub fn of_app(app_id: &str) -> Self {
        diag_log::desktop_logs_dir(app_id)
            .ok()
            .map_or_else(Self::default, Self::in_dir)
    }

    /// The log in the folder `dir` (`<app>/logs`).
    pub fn in_dir(dir: PathBuf) -> Self {
        Self(Some(
            diag_log::SingleProcessLog::new(dir).with_lock_timeout(LOCK_TIMEOUT),
        ))
    }

    pub fn warn(&self, message: &str) {
        eprintln!("update restart: {message}");
        if let Some(log) = &self.0 {
            // Nothing else to do if this fails too (a full disk)
            let _ = log.warn("update-restart", message);
        }
    }
}
