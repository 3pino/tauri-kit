//! Shared diagnostic logging, secret redaction, report assembly, and panic recording
//! for 3pino Works apps (independent of Tauri).
//!
//! Logs live under `app-paths`'s `logs/` directory (`~/.3pino-works/<app>/logs/` on desktop,
//! `<filesDir>/3pino-works/<app>/logs/` on Android). Files inside `secrets/` are never read.

pub mod crash;
pub mod redact;
pub mod report;
pub mod store;
pub mod time;

pub use app_paths::{AppPaths, PathError, WorksHome};
pub use crash::{
    clear_crash_log, format_panic_info, format_panic_info_with_options, install_panic_hook,
    read_crash_log, record_crash, record_crash_with_limits, wait_for_backtraces, PanicHookOptions,
    DEFAULT_CRASH_MAX_BYTES, DEFAULT_CRASH_MAX_ENTRIES,
};
pub use redact::{current_home_dir, is_secrets_path, redact, redact_home, redact_with_home, REDACTED};
pub use report::{
    build_report, export_filename, BuiltReport, ExtraLog, LogSource, ReportInput, ReportMeta,
    ReportSection, ServerReportPayload, CLIPBOARD_SAFE_REPORT_BYTES, MAX_REPORT_BYTES,
    REPORT_SCHEMA_VERSION,
};
pub use store::{
    clear_logs_dir, clear_multi_dir, format_log_line, format_log_line_at, prune_multi_dir,
    read_file_tail, read_multi_dir, sanitize_scope, sanitize_text, Level, MultiProcessConfig,
    MultiProcessLog, SingleProcessLog, APP_LOG_FILE, APP_LOG_LOCK_FILE, APP_LOG_PREV_FILE,
    CLEARED_MARKER_FILE, CRASH_LOG_FILE, DEFAULT_APP_LOG_MAX_BYTES, DEFAULT_LOCK_TIMEOUT,
    DEFAULT_LOG_EXCERPT_BYTES, DEFAULT_MAX_LINE_CHARS, DEFAULT_MULTI_FILE_MAX_BYTES,
    DEFAULT_MULTI_MAX_FILES, DEFAULT_MULTI_TOTAL_MAX_BYTES, MAX_REDACT_INPUT_BYTES,
};

use std::fmt;
use std::io;
use std::path::PathBuf;

/// Errors returned by `diag-log` operations.
#[derive(Debug)]
pub enum DiagError {
    /// Underlying filesystem or lock I/O error.
    Io(io::Error),
    /// Error resolving unified `app-paths` directories.
    Path(PathError),
    /// Refused to read or write a path inside `secrets/`.
    SecretsPathForbidden(PathBuf),
    /// Refused to follow or operate on a symbolic link inside log storage.
    SymlinkForbidden(PathBuf),
}

impl fmt::Display for DiagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "diagnostic log I/O error: {e}"),
            Self::Path(e) => write!(f, "diagnostic log path error: {e}"),
            Self::SecretsPathForbidden(path) => {
                write!(f, "refusing to access secrets path: {}", path.display())
            }
            Self::SymlinkForbidden(path) => {
                write!(f, "refusing to follow symlink in logs: {}", path.display())
            }
        }
    }
}

impl std::error::Error for DiagError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Path(e) => Some(e),
            Self::SecretsPathForbidden(_) | Self::SymlinkForbidden(_) => None,
        }
    }
}

impl From<io::Error> for DiagError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<PathError> for DiagError {
    fn from(err: PathError) -> Self {
        Self::Path(err)
    }
}

/// Resolves the desktop `logs/` directory for `app_id` via `app-paths` (`~/.3pino-works/<app>/logs`).
///
/// On Android this returns [`DiagError::Path`] with [`PathError::AndroidRootRequired`];
/// use [`android_logs_dir`] instead.
pub fn desktop_logs_dir(app_id: &str) -> Result<PathBuf, DiagError> {
    Ok(WorksHome::resolve()?.app(app_id)?.logs_dir())
}

/// Resolves the Android `logs/` directory for `app_id` via `app-paths`
/// (`<filesDir>/3pino-works/<app>/logs`).
pub fn android_logs_dir(
    files_dir: impl Into<PathBuf>,
    app_id: &str,
) -> Result<PathBuf, DiagError> {
    Ok(WorksHome::from_android_files_dir(files_dir)?
        .app(app_id)?
        .logs_dir())
}
