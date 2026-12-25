//! Configuration and app-specific extension callbacks for `tauri-plugin-diag`.

use diag_log::{ExtraLog, Level, ReportSection};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Callback supplying the server base URL (e.g. from `tauri-plugin-pinohub`).
pub type ServerUrlFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Callback supplying app-specific lines for the `===== context =====` section.
pub type ContextFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Callback supplying additional log sources (e.g. Pinohub `core.log` / `display.log`).
///
/// Paths returned here must be trusted app paths; never forward paths from WebView JS.
pub type ExtraLogsFn = Arc<dyn Fn() -> Vec<ExtraLog> + Send + Sync>;

/// Callback supplying additional named report sections.
pub type ExtraSectionsFn = Arc<dyn Fn() -> Vec<ReportSection> + Send + Sync>;

/// Callback supplying additional crash entries (e.g. Go `crash_reports/`).
pub type CrashExtraFn = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Callback supplying an optional non-sensitive `device` label for server uploads.
pub type DeviceLabelFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Callback supplying an optional non-sensitive `summary` for server uploads.
pub type SummaryFn = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Callback invoked before writing a log line from WebView or Rust.
///
/// Returning `None` drops the entry. Returning `Some((scope, message))` writes the
/// transformed values (for strict allowlist apps such as Fixplor).
pub type WriteFilterFn = Arc<dyn Fn(Level, &str, &str) -> Option<(String, String)> + Send + Sync>;

/// Callback invoked when the user clears diagnostic logs, allowing apps to clear extra logs.
pub type ClearExtraFn = Arc<dyn Fn() + Send + Sync>;

/// Callback used to reveal a saved report file on desktop.
pub type OpenSavedFn = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// Rate limiting and deduplication parameters for log writes.
#[derive(Debug, Clone, Copy)]
pub struct RateLimitConfig {
    /// Identical `(level, scope, message)` lines within this window are collapsed.
    pub dedup_window: Duration,
    /// Sliding/tumbling window duration for `max_lines_per_window`.
    pub window: Duration,
    /// Maximum lines actually written to disk per `window`.
    pub max_lines_per_window: usize,
    /// Maximum queued log entries before new entries are dropped without blocking.
    pub queue_capacity: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            dedup_window: Duration::from_secs(2),
            window: Duration::from_secs(10),
            max_lines_per_window: 60,
            queue_capacity: 512,
        }
    }
}

/// Configuration passed to [`crate::init`].
#[derive(Clone)]
pub struct DiagConfig {
    /// 3pino Works app identifier (`[a-z][a-z0-9-]{0,31}`, e.g. `"pinohub"`).
    pub app_id: String,
    /// Official display name (e.g. `"Pinohub"`).
    pub app_name: String,
    /// App version string (e.g. `env!("CARGO_PKG_VERSION")`).
    pub version: String,
    /// Use multi-process log files (`p-<start_ms>-<pid>.log`) instead of `app.log`.
    pub multi_process: bool,
    /// Explicit logs directory override (e.g. `KAKIUME_DIAG_DIR`).
    pub logs_dir_override: Option<PathBuf>,
    /// Override home directory used during secret/home-path redaction.
    pub home_override: Option<String>,
    /// Install the `diag-log` Rust panic hook once per process.
    pub install_panic_hook: bool,
    /// Install the Android `UncaughtExceptionHandler` once per process.
    pub install_android_crash_handler: bool,
    /// Optional Android process tag (e.g. `"ui"` or `"core"`).
    pub android_process_tag: Option<String>,
    /// Notification channel IDs inspected in Android device state.
    pub android_notification_channels: Vec<String>,
    /// Optional override for the report size ceiling (clamped to `diag_log::MAX_REPORT_BYTES`).
    pub max_report_bytes: usize,
    /// Excerpt cap for the primary `===== log =====` section.
    pub log_excerpt_bytes: usize,
    /// Rate limit and queue settings for the background writer thread.
    pub rate_limit: RateLimitConfig,
    /// Server URL resolver. When `None`, server upload is disabled.
    pub server_url: Option<ServerUrlFn>,
    /// App-specific context section provider.
    pub context: Option<ContextFn>,
    /// Additional trusted log files or inline logs.
    pub extra_logs: Option<ExtraLogsFn>,
    /// Additional named report sections.
    pub extra_sections: Option<ExtraSectionsFn>,
    /// Additional crash records (e.g. Go crash dumps).
    pub crash_extra: Option<CrashExtraFn>,
    /// Optional non-sensitive device label sent to `/api/reports`.
    pub device_label: Option<DeviceLabelFn>,
    /// Optional non-sensitive summary builder sent to `/api/reports`.
    pub summary_fn: Option<SummaryFn>,
    /// Optional write filter/allowlist applied before persisting entries.
    pub write_filter: Option<WriteFilterFn>,
    /// Optional hook to clear app-managed extra log files.
    pub clear_extra: Option<ClearExtraFn>,
    /// Optional hook to reveal a saved report file in the desktop file manager.
    pub open_saved: Option<OpenSavedFn>,
}

impl DiagConfig {
    /// Creates a configuration with standard defaults (single-process, panic hook enabled,
    /// Android crash handler enabled, no server URL).
    pub fn new(
        app_id: impl Into<String>,
        app_name: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            app_name: app_name.into(),
            version: version.into(),
            multi_process: false,
            logs_dir_override: None,
            home_override: None,
            install_panic_hook: true,
            install_android_crash_handler: true,
            android_process_tag: None,
            android_notification_channels: Vec::new(),
            max_report_bytes: diag_log::MAX_REPORT_BYTES,
            log_excerpt_bytes: diag_log::DEFAULT_LOG_EXCERPT_BYTES,
            rate_limit: RateLimitConfig::default(),
            server_url: None,
            context: None,
            extra_logs: None,
            extra_sections: None,
            crash_extra: None,
            device_label: None,
            summary_fn: None,
            write_filter: None,
            clear_extra: None,
            open_saved: None,
        }
    }

    pub fn multi_process(mut self, enabled: bool) -> Self {
        self.multi_process = enabled;
        self
    }

    pub fn logs_dir_override(mut self, dir: PathBuf) -> Self {
        self.logs_dir_override = Some(dir);
        self
    }

    pub fn home_override(mut self, home: impl Into<String>) -> Self {
        self.home_override = Some(home.into());
        self
    }

    pub fn install_panic_hook(mut self, enabled: bool) -> Self {
        self.install_panic_hook = enabled;
        self
    }

    pub fn install_android_crash_handler(mut self, enabled: bool) -> Self {
        self.install_android_crash_handler = enabled;
        self
    }

    pub fn android_process_tag(mut self, tag: impl Into<String>) -> Self {
        self.android_process_tag = Some(tag.into());
        self
    }

    pub fn android_notification_channels(mut self, channels: Vec<String>) -> Self {
        self.android_notification_channels = channels;
        self
    }

    pub fn max_report_bytes(mut self, bytes: usize) -> Self {
        self.max_report_bytes = bytes.min(diag_log::MAX_REPORT_BYTES);
        self
    }

    pub fn log_excerpt_bytes(mut self, bytes: usize) -> Self {
        self.log_excerpt_bytes = bytes;
        self
    }

    pub fn rate_limit(mut self, rate_limit: RateLimitConfig) -> Self {
        self.rate_limit = rate_limit;
        self
    }

    pub fn server_url<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        self.server_url = Some(Arc::new(f));
        self
    }

    pub fn context<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        self.context = Some(Arc::new(f));
        self
    }

    pub fn extra_logs<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Vec<ExtraLog> + Send + Sync + 'static,
    {
        self.extra_logs = Some(Arc::new(f));
        self
    }

    pub fn extra_sections<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Vec<ReportSection> + Send + Sync + 'static,
    {
        self.extra_sections = Some(Arc::new(f));
        self
    }

    pub fn crash_extra<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Vec<String> + Send + Sync + 'static,
    {
        self.crash_extra = Some(Arc::new(f));
        self
    }

    pub fn device_label<F>(mut self, f: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        self.device_label = Some(Arc::new(f));
        self
    }

    pub fn summary<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> String + Send + Sync + 'static,
    {
        self.summary_fn = Some(Arc::new(f));
        self
    }

    pub fn write_filter<F>(mut self, f: F) -> Self
    where
        F: Fn(Level, &str, &str) -> Option<(String, String)> + Send + Sync + 'static,
    {
        self.write_filter = Some(Arc::new(f));
        self
    }

    pub fn clear_extra<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.clear_extra = Some(Arc::new(f));
        self
    }

    pub fn open_saved<F>(mut self, f: F) -> Self
    where
        F: Fn(&Path) -> Result<(), String> + Send + Sync + 'static,
    {
        self.open_saved = Some(Arc::new(f));
        self
    }
}
