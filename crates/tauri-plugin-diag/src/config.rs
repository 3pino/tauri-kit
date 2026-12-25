//! Configuration and app-specific extension callbacks for `tauri-plugin-diag`.

use diag_log::{ExtraLog, Level, ReportSection};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Runtime};

/// Runtime context passed to `tauri-plugin-diag` callbacks so apps can access
/// `AppHandle` (e.g. `tauri_plugin_pinohub::get_server(ctx.app())`) and the resolved `logs_dir`.
pub struct DiagHookContext<'a, R: Runtime> {
    pub app: &'a AppHandle<R>,
    pub logs_dir: Option<&'a Path>,
}

/// Callback supplying the server base URL (e.g. from `tauri-plugin-pinohub::get_server`).
pub type ServerUrlFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync>;

/// Callback supplying an optional proxy URL (e.g. `socks5h://127.0.0.1:1080` for Pinohub).
pub type ProxyUrlFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync>;

/// Callback supplying app-specific lines for the `===== context =====` section.
pub type ContextFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync>;

/// Callback supplying additional log sources (e.g. Pinohub `core.log` / `display.log`).
///
/// Paths returned here must be trusted app paths; never forward paths from WebView JS.
pub type ExtraLogsFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) -> Vec<ExtraLog> + Send + Sync>;

/// Callback supplying additional named report sections.
pub type ExtraSectionsFn<R> =
    Arc<dyn Fn(&DiagHookContext<'_, R>) -> Vec<ReportSection> + Send + Sync>;

/// Callback supplying additional crash entries (e.g. Go `crash_reports/`).
pub type CrashExtraFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) -> Vec<String> + Send + Sync>;

/// Callback supplying an optional non-sensitive `device` label for `===== app =====` and upload.
pub type DeviceLabelFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync>;

/// Callback supplying an optional non-sensitive `summary` for `===== app =====` and upload.
pub type SummaryFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>, &str) -> String + Send + Sync>;

/// Callback invoked before writing a log line from WebView or Rust.
///
/// Returning `None` drops the entry. Returning `Some((scope, message))` writes the
/// transformed values (for strict allowlist apps such as Fixplor).
pub type WriteFilterFn = Arc<dyn Fn(Level, &str, &str) -> Option<(String, String)> + Send + Sync>;

/// Callback invoked when the user clears diagnostic logs, allowing apps to clear extra logs.
pub type ClearExtraFn<R> = Arc<dyn Fn(&DiagHookContext<'_, R>) + Send + Sync>;

/// Callback used to reveal a saved report file on desktop.
pub type OpenSavedFn = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// Rate limiting, deduplication, and suppression backoff parameters for log writes.
#[derive(Debug, Clone, Copy)]
pub struct RateLimitConfig {
    /// Minimum interval between identical `(level, scope, message)` lines. A line that keeps
    /// repeating is written at `summary_backoff` intervals with the number skipped, until it has
    /// been absent for 5 minutes.
    pub dedup_window: Duration,
    /// Number of distinct recent lines remembered for deduplication (prevents A/B loops).
    pub recent_keys: usize,
    /// Sliding/tumbling window duration for `max_lines_per_window`.
    pub window: Duration,
    /// Maximum lines actually written to disk per `window`.
    pub max_lines_per_window: usize,
    /// Intervals between writes of a repeating line, and between suppression summary lines during
    /// sustained storms (e.g. 10s, 1m, 10m).
    pub summary_backoff: [Duration; 3],
    /// Maximum queued log entries before new entries are dropped without blocking.
    pub queue_capacity: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            dedup_window: Duration::from_secs(10),
            recent_keys: 32,
            window: Duration::from_secs(10),
            max_lines_per_window: 60,
            summary_backoff: [
                Duration::from_secs(10),
                Duration::from_secs(60),
                Duration::from_secs(600),
            ],
            queue_capacity: 512,
        }
    }
}

/// Configuration passed to [`crate::init`].
pub struct DiagConfig<R: Runtime = tauri::Wry> {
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
    /// Strip message, file paths, and stack traces from panic, Android crash, and exit-reason
    /// descriptions (for strict privacy apps such as Fixplor).
    pub strip_crash_body: bool,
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
    pub server_url: Option<ServerUrlFn<R>>,
    /// Optional proxy URL resolver (e.g. `socks5h://127.0.0.1:<port>` for Pinohub).
    pub proxy_url: Option<ProxyUrlFn<R>>,
    /// App-specific context section provider.
    pub context: Option<ContextFn<R>>,
    /// Additional trusted log files or inline logs.
    pub extra_logs: Option<ExtraLogsFn<R>>,
    /// Additional named report sections.
    pub extra_sections: Option<ExtraSectionsFn<R>>,
    /// Additional crash records (e.g. Go crash dumps).
    pub crash_extra: Option<CrashExtraFn<R>>,
    /// Optional non-sensitive device label printed in `===== app =====` and sent to `/api/reports`.
    pub device_label: Option<DeviceLabelFn<R>>,
    /// Optional non-sensitive summary builder printed in `===== app =====` and sent to `/api/reports`.
    pub summary_fn: Option<SummaryFn<R>>,
    /// Optional write filter/allowlist applied before persisting entries.
    pub write_filter: Option<WriteFilterFn>,
    /// Optional hook to clear app-managed extra log files.
    pub clear_extra: Option<ClearExtraFn<R>>,
    /// Optional hook to reveal a saved report file in the desktop file manager.
    pub open_saved: Option<OpenSavedFn>,
}

impl<R: Runtime> Clone for DiagConfig<R> {
    fn clone(&self) -> Self {
        Self {
            app_id: self.app_id.clone(),
            app_name: self.app_name.clone(),
            version: self.version.clone(),
            multi_process: self.multi_process,
            logs_dir_override: self.logs_dir_override.clone(),
            home_override: self.home_override.clone(),
            install_panic_hook: self.install_panic_hook,
            install_android_crash_handler: self.install_android_crash_handler,
            strip_crash_body: self.strip_crash_body,
            android_process_tag: self.android_process_tag.clone(),
            android_notification_channels: self.android_notification_channels.clone(),
            max_report_bytes: self.max_report_bytes,
            log_excerpt_bytes: self.log_excerpt_bytes,
            rate_limit: self.rate_limit,
            server_url: self.server_url.clone(),
            proxy_url: self.proxy_url.clone(),
            context: self.context.clone(),
            extra_logs: self.extra_logs.clone(),
            extra_sections: self.extra_sections.clone(),
            crash_extra: self.crash_extra.clone(),
            device_label: self.device_label.clone(),
            summary_fn: self.summary_fn.clone(),
            write_filter: self.write_filter.clone(),
            clear_extra: self.clear_extra.clone(),
            open_saved: self.open_saved.clone(),
        }
    }
}

impl<R: Runtime> DiagConfig<R> {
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
            strip_crash_body: false,
            android_process_tag: None,
            android_notification_channels: Vec::new(),
            max_report_bytes: diag_log::CLIPBOARD_SAFE_REPORT_BYTES,
            log_excerpt_bytes: 256 * 1024,
            rate_limit: RateLimitConfig::default(),
            server_url: None,
            proxy_url: None,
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

    /// Strips message bodies, source file locations, and stack traces from panic, Android crash,
    /// and exit-reason descriptions (for apps such as Fixplor).
    pub fn strip_crash_body(mut self, enabled: bool) -> Self {
        self.strip_crash_body = enabled;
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
        F: Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync + 'static,
    {
        self.server_url = Some(Arc::new(f));
        self
    }

    pub fn proxy<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync + 'static,
    {
        self.proxy_url = Some(Arc::new(f));
        self
    }

    pub fn context<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync + 'static,
    {
        self.context = Some(Arc::new(f));
        self
    }

    pub fn extra_logs<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>) -> Vec<ExtraLog> + Send + Sync + 'static,
    {
        self.extra_logs = Some(Arc::new(f));
        self
    }

    pub fn extra_sections<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>) -> Vec<ReportSection> + Send + Sync + 'static,
    {
        self.extra_sections = Some(Arc::new(f));
        self
    }

    pub fn crash_extra<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>) -> Vec<String> + Send + Sync + 'static,
    {
        self.crash_extra = Some(Arc::new(f));
        self
    }

    pub fn device_label<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>) -> Option<String> + Send + Sync + 'static,
    {
        self.device_label = Some(Arc::new(f));
        self
    }

    pub fn summary<F>(mut self, f: F) -> Self
    where
        F: Fn(&DiagHookContext<'_, R>, &str) -> String + Send + Sync + 'static,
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
        F: Fn(&DiagHookContext<'_, R>) + Send + Sync + 'static,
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
