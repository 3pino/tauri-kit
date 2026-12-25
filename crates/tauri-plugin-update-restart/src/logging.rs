//! The plugin's warnings. A Windows app has nowhere to print to, so they also go to the app's log
//! (`<app>/logs/app.log`, which `tauri-plugin-diag` puts into reports).

use std::time::Duration;

/// How long to wait for another writer of the log: short, so that closing stays in time
const LOCK_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Default)]
pub struct Log(Option<diag_log::SingleProcessLog>);

impl Log {
    /// The log of the app `app_id`. Without a data folder, or on Android, warnings are only printed.
    pub fn of_app(app_id: &str) -> Self {
        Self(
            diag_log::desktop_logs_dir(app_id)
                .ok()
                .map(|dir| diag_log::SingleProcessLog::new(dir).with_lock_timeout(LOCK_TIMEOUT)),
        )
    }

    pub fn warn(&self, message: &str) {
        eprintln!("update restart: {message}");
        if let Some(log) = &self.0 {
            // Nothing else to do if this fails too (a full disk)
            let _ = log.warn("update-restart", message);
        }
    }
}
