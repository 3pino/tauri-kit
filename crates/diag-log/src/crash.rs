//! Rust panic recording into `<logs_dir>/crash.log` (capped at 64 KiB and 5 entries).
//!
//! Because panicking inside a panic hook aborts the process in Rust (even inside `catch_unwind`),
//! the recording path avoids panicking APIs, uses a bounded lock timeout, and guards against
//! re-entrancy with a thread-local flag. Any previously installed panic hook is always invoked
//! afterwards.

use crate::redact;
use crate::store::{
    acquire_lock_with_timeout, reject_secrets_path, reject_symlink, remove_regular_file,
    truncate_utf8_prefix,
    CRASH_LOG_FILE, DEFAULT_LOCK_TIMEOUT, MAX_REDACT_INPUT_BYTES,
};
use crate::time;
use crate::DiagError;
use std::backtrace::{Backtrace, BacktraceStatus};
use std::cell::Cell;
use std::io;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Condvar, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

/// Default maximum size of `crash.log` (64 KiB).
pub const DEFAULT_CRASH_MAX_BYTES: usize = 64 * 1024;
/// Default maximum number of crash entries retained in `crash.log`.
pub const DEFAULT_CRASH_MAX_ENTRIES: usize = 5;

const MAX_BACKTRACE_BYTES: usize = 16 * 1024;
// how long the `format_panic_info` functions wait for the symbols of a backtrace
const BACKTRACE_FORMAT_TIMEOUT: Duration = Duration::from_millis(500);
// How long a panic that ends the process waits for backtraces, on the thread that panicked (often the one that
// runs the app). The first symbol resolution in a process can take a few seconds on a slow or busy device.
const BACKTRACE_BEFORE_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
// The wait of such a panic after the previous hook. std's hook waits for the symbols itself, however long they
// take, so what can be left is the write.
const BACKTRACE_AFTER_PREVIOUS_HOOK_TIMEOUT: Duration = Duration::from_secs(2);
// adding a backtrace can wait longer for `crash.lock` than a caller's thread should
const BACKTRACE_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const ENTRY_HEADER_PREFIX: &str = "--- crash ";
const ENTRY_HEADER_SUFFIX: &str = " ---\n";
// in the entry until its backtrace is added, and left there if the process ends first
const PENDING_BACKTRACE_SECTION: &str = "backtrace: (not resolved)\n";

/// Backtraces captured by the panic hook and not yet added to `crash.log`.
static ADDING: Mutex<usize> = Mutex::new(0);
static ADDED: Condvar = Condvar::new();

thread_local! {
    // set while the hook records, and for the whole life of a thread that adds a backtrace (a panic there must
    // not start another such thread)
    static IN_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
}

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
    /// The installed hook writes the record first and adds the backtrace afterwards, see
    /// [`install_panic_hook`].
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
/// The backtrace is added to the entry once its symbols are resolved, which can take seconds the first time.
/// After a panic in a thread that goes on (a tokio task, a spawned thread), that thread does not wait: another
/// one adds it. A panic that ends the process waits for it, for up to 3 s before the previous hook and 2 s after
/// it: one on the thread that called this function or on `main`, with `panic = "abort"`, or one that cannot
/// unwind. So call this from the thread that runs the app, as a Tauri `setup` does.
///
/// These limits are not the longest a panic can take: std uses one lock to resolve symbols, to capture a
/// backtrace and in its panic hook, so a panic on any thread can wait until the symbols are resolved.
///
/// The entry keeps `backtrace: (not resolved)` if the process ends before the backtrace is added. That happens when
/// it exits or aborts right after without calling [`wait_for_backtraces`], and when a panic ends it that was not
/// seen as doing so: one that `resume_unwind` (as rayon uses) carries to the app thread, or one of std's aborting
/// panics other than a failure to unwind, such as a safety check in a debug build.
///
/// Do not call it in a DLL that other programs load: unloading it while a backtrace is still being added can
/// crash them.
///
/// Recording errors and re-entrant panics are silently ignored. Because Rust aborts if a panic
/// hook itself panics, all internal operations are non-panicking.
pub fn install_panic_hook(options: PanicHookOptions) {
    let prev = panic::take_hook();
    // on Android, Tauri runs the app on an unnamed thread and aborts when a panic unwinds it
    let app_thread = std::thread::current().id();
    panic::set_hook(Box::new(move |info| {
        let backtrace = record_panic_safely(&options, info);
        if ends_the_process(info, app_thread) {
            if let Some(backtrace) = backtrace {
                backtrace.add_on_its_own_thread();
            }
            wait_for_backtraces(BACKTRACE_BEFORE_EXIT_TIMEOUT);
            prev(info);
            // returns at once if the first wait saw them all added
            wait_for_backtraces(BACKTRACE_AFTER_PREVIOUS_HOOK_TIMEOUT);
        } else {
            prev(info);
            // only now: resolving the symbols holds a lock that std's panic hook waits for
            if let Some(backtrace) = backtrace {
                backtrace.add_on_its_own_thread();
            }
        }
    }));
}

/// Waits up to `timeout` for the backtraces that the panic hook is still adding to `crash.log`; `true` when none
/// is left. An app calls this before it exits, or the last ones may be missing.
pub fn wait_for_backtraces(timeout: Duration) -> bool {
    let adding = ADDING.lock().unwrap_or_else(PoisonError::into_inner);
    let (adding, _) = ADDED
        .wait_timeout_while(adding, timeout, |count| *count > 0)
        .unwrap_or_else(PoisonError::into_inner);
    *adding == 0
}

/// Whether the process goes away with this panic, so that nothing more happens once the hook returns.
fn ends_the_process(info: &PanicHookInfo<'_>, app_thread: ThreadId) -> bool {
    let thread = std::thread::current();
    cfg!(panic = "abort")
        // unwinding out of the thread that runs the app ends the process
        || thread.id() == app_thread
        || thread.name() == Some("main")
        // std runs the hook once more with one of these before it aborts, e.g. for a panic at an FFI boundary
        || panic_message(info).is_some_and(|message| {
            message.starts_with("panic in a function that cannot unwind")
                || message.starts_with("panic in a destructor during cleanup")
        })
}

fn panic_message<'a>(info: &'a PanicHookInfo<'_>) -> Option<&'a str> {
    let payload = info.payload();
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}

fn record_panic_safely(
    options: &PanicHookOptions,
    info: &PanicHookInfo<'_>,
) -> Option<LateBacktrace> {
    let entered = IN_PANIC_HOOK.with(|flag| {
        if flag.get() {
            false
        } else {
            flag.set(true);
            true
        }
    });
    if !entered {
        return None;
    }

    let backtrace = record_panic(options, info);

    IN_PANIC_HOOK.with(|flag| flag.set(false));
    backtrace
}

/// Writes the record of one panic, and returns the backtrace that is still to be added to it. The record goes to
/// disk first: resolving the symbols can take seconds, and the process may end meanwhile.
fn record_panic(options: &PanicHookOptions, info: &PanicHookInfo<'_>) -> Option<LateBacktrace> {
    let summary = format_panic_info_with_options(
        info,
        &options.app,
        &options.version,
        false,
        options.include_body,
    );
    if !(options.capture_backtrace && options.include_body) {
        let _ = record_crash(&options.logs_dir, &summary);
        return None;
    }
    let pending = write_entry(
        &options.logs_dir,
        &format!("{summary}{PENDING_BACKTRACE_SECTION}"),
        None,
        DEFAULT_CRASH_MAX_BYTES,
        DEFAULT_CRASH_MAX_ENTRIES,
        DEFAULT_LOCK_TIMEOUT,
    )
    .ok();
    Some(LateBacktrace {
        logs_dir: options.logs_dir.clone(),
        summary,
        pending,
        // Resolving the symbols is slow. Capturing is quick, unless other symbols are being resolved (std takes
        // one lock for both).
        backtrace: Backtrace::force_capture(),
    })
}

/// A backtrace captured in the panic hook, still to be resolved and added to the record.
struct LateBacktrace {
    logs_dir: PathBuf,
    summary: String,
    /// The entry as written without the backtrace; `None` if that write failed.
    pending: Option<String>,
    backtrace: Backtrace,
}

impl LateBacktrace {
    fn add_on_its_own_thread(self) {
        // counted before the thread runs, so that a waiter sees it
        let adding = Adding::start();
        // if the thread cannot start, the closure is dropped here and the record stays as it is
        let _ = std::thread::Builder::new()
            .name("diag-backtrace".to_owned())
            .spawn(move || {
                let _adding = adding;
                IN_PANIC_HOOK.with(|flag| flag.set(true));
                self.add();
            });
    }

    fn add(self) {
        let text = (self.backtrace.status() == BacktraceStatus::Captured)
            .then(|| clip_backtrace(self.backtrace.to_string(), MAX_BACKTRACE_BYTES));
        // rewrites the pending entry; if writing that one failed, this appends the record as a second chance
        let _ = write_entry(
            &self.logs_dir,
            &format!("{}{}", self.summary, backtrace_section(text.as_deref())),
            self.pending.as_deref(),
            DEFAULT_CRASH_MAX_BYTES,
            DEFAULT_CRASH_MAX_ENTRIES,
            BACKTRACE_LOCK_TIMEOUT,
        );
    }
}

/// Counts a backtrace in [`ADDING`] until it is dropped.
struct Adding;

impl Adding {
    fn start() -> Self {
        *ADDING.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for Adding {
    fn drop(&mut self) {
        let mut count = ADDING.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.saturating_sub(1);
        ADDED.notify_all();
    }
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

    let message = panic_message(info).unwrap_or("<non-string panic payload>");
    let payload = truncate_utf8_prefix(message, MAX_REDACT_INPUT_BYTES);

    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
        .unwrap_or_else(|| "<unknown>".to_owned());

    let mut out = format!(
        "app: {app} {version}\nthread: {thread}\nlocation: {location}\nmessage: {payload}\n"
    );

    if capture_backtrace {
        let backtrace = capture_backtrace_bounded(BACKTRACE_FORMAT_TIMEOUT, MAX_BACKTRACE_BYTES);
        out.push_str(&backtrace_section(backtrace.as_deref()));
    }

    redact::redact(&out)
}

fn backtrace_section(backtrace: Option<&str>) -> String {
    match backtrace {
        Some(text) => format!("backtrace:\n{}\n", text.trim_end_matches('\n')),
        None => "backtrace: (unavailable or timed out)\n".to_owned(),
    }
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
    Some(clip_backtrace(raw, max_bytes))
}

fn clip_backtrace(raw: String, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw;
    }
    let marker = "\n... (backtrace truncated)\n";
    let keep = max_bytes.saturating_sub(marker.len());
    let mut clipped = truncate_utf8_prefix(&raw, keep).to_owned();
    clipped.push_str(marker);
    clipped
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
    write_entry(
        logs_dir,
        entry,
        None,
        max_bytes,
        max_entries,
        DEFAULT_LOCK_TIMEOUT,
    )
    .map(drop)
}

/// Appends `entry`, or with `replacing` rewrites that entry in place under its header, and returns it as written.
/// Nothing is rewritten if it is gone meanwhile (cleared, or pushed out by newer entries), or if the longer one
/// would not fit beside the newer entries.
fn write_entry(
    logs_dir: &Path,
    entry: &str,
    replacing: Option<&str>,
    max_bytes: usize,
    max_entries: usize,
    lock_timeout: Duration,
) -> Result<String, DiagError> {
    reject_secrets_path(logs_dir, Some(logs_dir))?;
    let path = logs_dir.join(CRASH_LOG_FILE);
    if max_bytes == 0 || max_entries == 0 {
        reject_symlink(&path)?;
        return Ok(String::new());
    }

    let lock_path = logs_dir.join("crash.lock");
    let _lock = acquire_lock_with_timeout(&lock_path, lock_timeout)?;
    reject_symlink(&path)?;

    let mut entries = match read_crash_log_unlocked(logs_dir) {
        Ok(existing) => split_entries(&existing),
        Err(DiagError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => Vec::new(),
    };

    let header = match replacing.and_then(|old| old.split_inclusive('\n').next()) {
        Some(header) => header.to_owned(),
        None => format!(
            "{ENTRY_HEADER_PREFIX}{}{ENTRY_HEADER_SUFFIX}",
            time::log_timestamp()
        ),
    };
    let formatted = format_entry(&header, entry, max_bytes);
    match replacing {
        None => entries.push(formatted.clone()),
        Some(old) => {
            let Some(at) = entries.iter().rposition(|e| e == old) else {
                return Ok(formatted);
            };
            entries[at] = formatted.clone();
            // the caps below drop the oldest first: the longer entry must not push itself out
            if at + 1 < entries.len() && total_joined_len(&entries[at..]) > max_bytes {
                return Ok(formatted);
            }
        }
    }

    while entries.len() > max_entries {
        entries.remove(0);
    }

    while entries.len() > 1 && total_joined_len(&entries) > max_bytes {
        entries.remove(0);
    }

    let joined = join_entries(&entries);
    app_paths::fs::atomic_write(&path, joined.as_bytes())?;
    Ok(formatted)
}

/// `header` and the redacted `entry`, cut to `max_bytes` and ending in a newline.
fn format_entry(header: &str, entry: &str, max_bytes: usize) -> String {
    let bounded_entry = truncate_utf8_prefix(entry.trim_end(), max_bytes);
    // No CR, so that the entry reads back as it was written (`split_entries` drops one before a LF). Removed before
    // redaction, which then sees the text as it is stored.
    let redacted = redact::redact(&bounded_entry.replace('\r', ""));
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
    formatted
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
    remove_regular_file(&path)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn write(logs: &Path, entry: &str, replacing: Option<&str>) -> String {
        write_entry(
            logs,
            entry,
            replacing,
            DEFAULT_CRASH_MAX_BYTES,
            DEFAULT_CRASH_MAX_ENTRIES,
            DEFAULT_LOCK_TIMEOUT,
        )
        .unwrap()
    }

    #[test]
    fn an_entry_is_rewritten_in_place_under_its_header() {
        let tmp = tempfile::tempdir().unwrap();
        let first = write(tmp.path(), "message: one\r\ntwo", None);
        let newer = write(tmp.path(), "message: newer", None);
        let with_backtrace = "message: one\r\ntwo\nbacktrace:\n0: main";
        let rewritten = write(tmp.path(), with_backtrace, Some(&first));

        assert_eq!(rewritten.lines().next(), first.lines().next());
        let tail = "two\nbacktrace:\n0: main\n";
        assert!(rewritten.ends_with(tail), "{rewritten}");
        let log = read_crash_log(tmp.path()).unwrap();
        assert_eq!(log, join_entries(&[rewritten, newer]));
    }

    #[test]
    fn carriage_returns_are_dropped_so_that_the_entry_can_be_rewritten() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = "message: one\r\r\ntwo\rthree pass\rword=hunter2";
        let pending = write(tmp.path(), entry, None);
        assert!(
            !pending.contains('\r') && !pending.contains("hunter2"),
            "{pending}"
        );
        let with_backtrace = format!("{entry}\nbacktrace:\n0: main");
        let rewritten = write(tmp.path(), &with_backtrace, Some(&pending));

        assert_eq!(read_crash_log(tmp.path()).unwrap(), rewritten);
        assert!(
            rewritten.ends_with("\nbacktrace:\n0: main\n"),
            "{rewritten}"
        );
    }

    #[test]
    fn a_cleared_entry_stays_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let pending = write(tmp.path(), "message: gone", None);
        clear_crash_log(tmp.path()).unwrap();
        let late = "message: gone\nbacktrace:\n0: main";
        write(tmp.path(), late, Some(&pending));
        assert_eq!(read_crash_log(tmp.path()).unwrap(), "");
    }

    #[test]
    fn a_rewrite_that_would_push_the_entry_out_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let write = |entry: &str, replacing: Option<&str>| {
            write_entry(
                tmp.path(),
                entry,
                replacing,
                300,
                DEFAULT_CRASH_MAX_ENTRIES,
                DEFAULT_LOCK_TIMEOUT,
            )
            .unwrap()
        };
        let pending = write("message: old", None);
        let newer = write(&"x ".repeat(50), None);
        // fits on its own, but not beside `newer`
        write(&"y ".repeat(100), Some(&pending));
        let log = read_crash_log(tmp.path()).unwrap();
        assert_eq!(log, join_entries(&[pending, newer]));
    }
}
