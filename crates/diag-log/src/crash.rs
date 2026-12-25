//! Rust panic recording into `<logs_dir>/crash.log` (capped at 64 KiB and 5 entries).
//!
//! Because panicking inside a panic hook aborts the process in Rust (even inside `catch_unwind`),
//! the recording path avoids panicking APIs, uses a bounded lock timeout, and guards against
//! re-entrancy with a thread-local flag. Any previously installed panic hook is always invoked
//! afterwards.

use crate::redact;
use crate::store::{
    acquire_lock_with_timeout, reject_secrets_path, reject_symlink, truncate_utf8_prefix,
    CRASH_LOG_FILE, DEFAULT_LOCK_TIMEOUT, MAX_REDACT_INPUT_BYTES,
};
use crate::time;
use crate::DiagError;
use std::backtrace::{Backtrace, BacktraceStatus};
use std::cell::Cell;
use std::fs;
use std::io;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// Default maximum size of `crash.log` (64 KiB).
pub const DEFAULT_CRASH_MAX_BYTES: usize = 64 * 1024;
/// Default maximum number of crash entries retained in `crash.log`.
pub const DEFAULT_CRASH_MAX_ENTRIES: usize = 5;

const MAX_BACKTRACE_BYTES: usize = 16 * 1024;
const BACKTRACE_FORMAT_TIMEOUT: Duration = Duration::from_millis(500);
const ENTRY_HEADER_PREFIX: &str = "--- crash ";
const ENTRY_HEADER_SUFFIX: &str = " ---\n";

/// Configuration for [`install_panic_hook`].
#[derive(Debug, Clone)]
pub struct PanicHookOptions {
    /// Directory where `crash.log` is written (`AppPaths::logs_dir()`).
    pub logs_dir: PathBuf,
    /// App identifier (e.g. `"pinohub"`).
    pub app: String,
    /// App version string (e.g. `"0.3.16-beta.5"`).
    pub version: String,
    /// Whether to attach a forced backtrace (even in release builds without `RUST_BACKTRACE`).
    /// Symbolication runs on a helper thread with a 500 ms wait limit; if it times out, `diag-log`
    /// stops waiting, though Rust's standard panic handler may still wait on its internal lock.
    pub capture_backtrace: bool,
    /// When `false`, omits panic message, source file location, and backtrace so apps with
    /// strict privacy rules (such as Fixplor) never persist file paths or error text.
    pub include_body: bool,
}

impl PanicHookOptions {
    /// Creates options with `capture_backtrace = true` and `include_body = true`.
    pub fn new(
        logs_dir: impl Into<PathBuf>,
        app: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        Self {
            logs_dir: logs_dir.into(),
            app: app.into(),
            version: version.into(),
            capture_backtrace: true,
            include_body: true,
        }
    }

    /// Sets whether panic location, message, and backtrace are recorded.
    pub fn with_include_body(mut self, include: bool) -> Self {
        self.include_body = include;
        if !include {
            self.capture_backtrace = false;
        }
        self
    }
}

/// Installs a panic hook that appends a redacted entry to `<logs_dir>/crash.log`
/// and then calls the previously installed panic hook.
///
/// Recording errors and re-entrant panics are silently ignored. Because Rust aborts if a panic
/// hook itself panics, all internal operations are non-panicking and bounded in time.
pub fn install_panic_hook(options: PanicHookOptions) {
    let prev = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        record_panic_safely(&options, info);
        prev(info);
    }));
}

fn record_panic_safely(options: &PanicHookOptions, info: &PanicHookInfo<'_>) {
    thread_local! {
        static IN_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
    }
    let entered = IN_PANIC_HOOK.with(|flag| {
        if flag.get() {
            false
        } else {
            flag.set(true);
            true
        }
    });
    if !entered {
        return;
    }

    let formatted = format_panic_info_with_options(
        info,
        &options.app,
        &options.version,
        options.capture_backtrace,
        options.include_body,
    );
    let _ = record_crash(&options.logs_dir, &formatted);

    IN_PANIC_HOOK.with(|flag| flag.set(false));
}

/// Formats a [`PanicHookInfo`] into a redacted crash entry string.
///
/// When `capture_backtrace` is true, [`Backtrace::force_capture`] is used so stack traces are
/// preserved in release builds without `RUST_BACKTRACE`. Symbol formatting runs on a helper
/// thread with a wait limit ([`BACKTRACE_FORMAT_TIMEOUT`]); if it times out, this function stops
/// waiting, though the standard panic handler may still wait on std's internal backtrace lock.
pub fn format_panic_info(
    info: &PanicHookInfo<'_>,
    app: &str,
    version: &str,
    capture_backtrace: bool,
) -> String {
    format_panic_info_with_options(info, app, version, capture_backtrace, true)
}

/// Formats a [`PanicHookInfo`] with optional stripping of location, message, and backtrace.
///
/// When `include_body` is `false`, only app metadata and thread name are kept so file paths
/// and panic text are never persisted.
pub fn format_panic_info_with_options(
    info: &PanicHookInfo<'_>,
    app: &str,
    version: &str,
    capture_backtrace: bool,
    include_body: bool,
) -> String {
    let thread = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_owned();

    if !include_body {
        return redact::redact(&format!(
            "app: {app} {version}\nthread: {thread}\nbody: (omitted)\n"
        ));
    }

    let payload_raw = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_owned()
    };
    let payload = truncate_utf8_prefix(&payload_raw, MAX_REDACT_INPUT_BYTES);

    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
        .unwrap_or_else(|| "<unknown>".to_owned());

    let mut out = format!(
        "app: {app} {version}\nthread: {thread}\nlocation: {location}\nmessage: {payload}\n"
    );

    if capture_backtrace {
        match capture_backtrace_bounded(BACKTRACE_FORMAT_TIMEOUT, MAX_BACKTRACE_BYTES) {
            Some(bt_text) => {
                out.push_str("backtrace:\n");
                out.push_str(&bt_text);
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            None => {
                out.push_str("backtrace: (unavailable or timed out)\n");
            }
        }
    }

    redact::redact(&out)
}

fn capture_backtrace_bounded(timeout: Duration, max_bytes: usize) -> Option<String> {
    let bt = Backtrace::force_capture();
    if bt.status() != BacktraceStatus::Captured {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    let spawn = std::thread::Builder::new()
        .name("diag-backtrace".to_owned())
        .spawn(move || {
            let formatted = bt.to_string();
            let _ = tx.send(formatted);
        });
    if spawn.is_err() {
        return None;
    }
    let raw = rx.recv_timeout(timeout).ok()?;
    if raw.len() <= max_bytes {
        return Some(raw);
    }
    let marker = "\n... (backtrace truncated)\n";
    let keep = max_bytes.saturating_sub(marker.len());
    let mut clipped = truncate_utf8_prefix(&raw, keep).to_owned();
    clipped.push_str(marker);
    Some(clipped)
}

/// Appends a crash entry to `<logs_dir>/crash.log`, keeping at most 5 entries and 64 KiB.
///
/// The entry is redacted before writing.
pub fn record_crash(logs_dir: &Path, entry: &str) -> Result<(), DiagError> {
    record_crash_with_limits(
        logs_dir,
        entry,
        DEFAULT_CRASH_MAX_BYTES,
        DEFAULT_CRASH_MAX_ENTRIES,
    )
}

/// Same as [`record_crash`], with custom byte and entry-count limits.
pub fn record_crash_with_limits(
    logs_dir: &Path,
    entry: &str,
    max_bytes: usize,
    max_entries: usize,
) -> Result<(), DiagError> {
    reject_secrets_path(logs_dir, Some(logs_dir))?;
    let path = logs_dir.join(CRASH_LOG_FILE);
    if max_bytes == 0 || max_entries == 0 {
        return reject_symlink(&path);
    }

    let lock_path = logs_dir.join("crash.lock");
    let _lock = acquire_lock_with_timeout(&lock_path, DEFAULT_LOCK_TIMEOUT)?;
    reject_symlink(&path)?;

    let mut entries = match read_crash_log_unlocked(logs_dir) {
        Ok(existing) => split_entries(&existing),
        Err(DiagError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => Vec::new(),
    };

    let header = format!(
        "{ENTRY_HEADER_PREFIX}{}{ENTRY_HEADER_SUFFIX}",
        time::log_timestamp()
    );
    let bounded_entry = truncate_utf8_prefix(entry.trim_end(), max_bytes);
    let redacted = redact::redact(bounded_entry);
    let mut formatted = format!("{header}{redacted}\n");
    if formatted.len() > max_bytes {
        formatted = truncate_utf8_prefix(&formatted, max_bytes).to_owned();
        if !formatted.ends_with('\n') && formatted.len() == max_bytes && max_bytes > 0 {
            let mut end = max_bytes.saturating_sub(1);
            while end > 0 && !formatted.is_char_boundary(end) {
                end -= 1;
            }
            formatted.truncate(end);
            formatted.push('\n');
        }
    }
    entries.push(formatted);

    while entries.len() > max_entries {
        entries.remove(0);
    }

    while entries.len() > 1 && total_joined_len(&entries) > max_bytes {
        entries.remove(0);
    }

    let joined = join_entries(&entries);
    app_paths::fs::atomic_write(&path, joined.as_bytes())?;
    Ok(())
}

/// Reads `<logs_dir>/crash.log` (empty string if missing).
pub fn read_crash_log(logs_dir: &Path) -> Result<String, DiagError> {
    reject_secrets_path(logs_dir, Some(logs_dir))?;
    if !logs_dir.exists() {
        return Ok(String::new());
    }
    read_crash_log_unlocked(logs_dir)
}

fn read_crash_log_unlocked(logs_dir: &Path) -> Result<String, DiagError> {
    let path = logs_dir.join(CRASH_LOG_FILE);
    crate::store::read_file_tail_checked(&path, Some(logs_dir), DEFAULT_CRASH_MAX_BYTES)
}

/// Deletes `<logs_dir>/crash.log` if it exists (refusing symlinks and `secrets/`).
///
/// Acquires `crash.lock` with a bounded timeout so concurrent panic writes cannot resurrect
/// deleted entries.
pub fn clear_crash_log(logs_dir: &Path) -> Result<(), DiagError> {
    reject_secrets_path(logs_dir, Some(logs_dir))?;
    if !logs_dir.exists() {
        return Ok(());
    }
    let path = logs_dir.join(CRASH_LOG_FILE);
    let lock_path = logs_dir.join("crash.lock");
    let _lock = acquire_lock_with_timeout(&lock_path, DEFAULT_LOCK_TIMEOUT)?;
    reject_symlink(&path)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(DiagError::SymlinkForbidden(path)),
        Ok(meta) if meta.is_file() => match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(DiagError::Io(e)),
        },
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DiagError::Io(e)),
    }
}

fn split_entries(content: &str) -> Vec<String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let mut current = String::new();
    for line in content.lines() {
        if line.starts_with(ENTRY_HEADER_PREFIX) && line.ends_with(" ---") && !current.is_empty() {
            entries.push(ensure_trailing_newline(&current));
            current.clear();
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        entries.push(ensure_trailing_newline(&current));
    }
    entries
}

fn ensure_trailing_newline(s: &str) -> String {
    let t = s.trim_end_matches('\n');
    format!("{t}\n")
}

fn total_joined_len(entries: &[String]) -> usize {
    if entries.is_empty() {
        return 0;
    }
    entries.iter().map(String::len).sum::<usize>() + entries.len().saturating_sub(1)
}

fn join_entries(entries: &[String]) -> String {
    entries.join("\n")
}
