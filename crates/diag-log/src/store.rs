//! Rotating log storage for single-process and multi-process 3pino Works apps.

use crate::redact::{self, is_secrets_path};
use crate::time::{self, parse_log_line_timestamp};
use crate::DiagError;
use app_paths::AppPaths;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Active log file name for single-process apps.
pub const APP_LOG_FILE: &str = "app.log";
/// Rotated backup log file name for single-process apps.
pub const APP_LOG_PREV_FILE: &str = "app.1.log";
/// Advisory lock file name for single-process apps.
pub const APP_LOG_LOCK_FILE: &str = "app.lock";
/// Crash/panic log file name.
pub const CRASH_LOG_FILE: &str = "crash.log";
/// Cutoff timestamp marker created when clearing multi-process logs.
pub const CLEARED_MARKER_FILE: &str = ".cleared";

/// Default size limit for each single-process log file (512 KiB; ~1 MiB with `.1.log`).
pub const DEFAULT_APP_LOG_MAX_BYTES: u64 = 512 * 1024;
/// Default maximum character length of a single log line (excluding `\n`).
pub const DEFAULT_MAX_LINE_CHARS: usize = 2000;
/// Maximum bytes passed into secret redaction per log line before truncating.
pub const MAX_REDACT_INPUT_BYTES: usize = 16 * 1024;
/// Default per-file limit for multi-process logs (256 KiB).
pub const DEFAULT_MULTI_FILE_MAX_BYTES: u64 = 256 * 1024;
/// Default total directory limit for multi-process logs (2 MiB).
pub const DEFAULT_MULTI_TOTAL_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Default maximum file count for multi-process logs.
pub const DEFAULT_MULTI_MAX_FILES: usize = 40;
/// Default excerpt cap when reading logs into a report (512 KiB).
pub const DEFAULT_LOG_EXCERPT_BYTES: usize = 512 * 1024;
/// Default deadline when acquiring advisory log locks so frozen peers cannot hang callers.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_millis(200);

const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(5);

static MULTI_INSTANCE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Severity level for diagnostic log entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    /// Converts a numeric level (`0` = Info, `1` = Warn, `2` = Error).
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Warn,
            2 => Self::Error,
            _ => Self::Info,
        }
    }

    /// Single-character tag written to log lines (`I`, `W`, `E`).
    pub fn tag(self) -> char {
        match self {
            Self::Info => 'I',
            Self::Warn => 'W',
            Self::Error => 'E',
        }
    }
}

/// Sanitizes a log scope tag (strips whitespace, control characters, and brackets).
pub fn sanitize_scope(scope: &str) -> String {
    let mut out = String::with_capacity(scope.len().min(64));
    for ch in scope.chars().take(64) {
        if ch.is_control() || ch.is_whitespace() || ch == '[' || ch == ']' {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "app".to_owned()
    } else {
        out
    }
}

fn sanitize_process_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(48));
    for ch in name.chars().take(48) {
        if ch.is_control() || ch.is_whitespace() || ch == '[' || ch == ']' || ch == ':' {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "proc".to_owned()
    } else {
        out
    }
}

fn current_process_name() -> String {
    let raw = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    sanitize_process_name(&raw)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn current_thread_id() -> u64 {
    // Safety: SYS_gettid takes no arguments and always returns the calling thread's ID.
    unsafe { libc::syscall(libc::SYS_gettid) as u64 }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn current_thread_id() -> u64 {
    let mut tid = 0u64;
    // Safety: passing null queries the calling thread's numeric ID.
    unsafe {
        libc::pthread_threadid_np(0, &mut tid);
    }
    tid
}

#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))
))]
fn current_thread_id() -> u64 {
    // Safety: pthread_self has no preconditions.
    unsafe { libc::pthread_self() as usize as u64 }
}

#[cfg(windows)]
fn current_thread_id() -> u64 {
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    // Safety: GetCurrentThreadId has no preconditions.
    u64::from(unsafe { GetCurrentThreadId() })
}

#[cfg(not(any(unix, windows)))]
fn current_thread_id() -> u64 {
    0
}

/// Replaces newlines and control characters with spaces and caps character count at `max_chars`.
pub fn sanitize_text(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_chars));
    for ch in text.chars().take(max_chars) {
        if ch == '\n' || ch == '\r' || ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Formats a single diagnostic log line with the current local ISO 8601 timestamp:
/// `2026-12-25T08:50:27.123+09:00 I [scope] message\n`.
///
/// Secrets and home-directory paths are redacted before collapsing newlines and truncating.
pub fn format_log_line(level: Level, scope: &str, message: &str) -> String {
    format_log_line_at(&time::log_timestamp(), level, scope, message)
}

/// Formats a single diagnostic log line with an explicit timestamp string.
///
/// Secrets and home-directory paths are redacted before collapsing newlines and truncating.
pub fn format_log_line_at(timestamp: &str, level: Level, scope: &str, message: &str) -> String {
    let clean_scope = sanitize_scope(scope);
    let prefix = format!("{timestamp} {} [{clean_scope}] ", level.tag());
    format_prefixed_line(&prefix, message)
}

fn format_multi_log_line(
    level: Level,
    scope: &str,
    proc_name: &str,
    pid: u32,
    tid: u64,
    message: &str,
) -> String {
    let clean_scope = sanitize_scope(scope);
    let prefix = format!(
        "{} {} [{clean_scope}] [{proc_name}:{pid}:{tid}] ",
        time::log_timestamp(),
        level.tag()
    );
    format_prefixed_line(&prefix, message)
}

fn format_prefixed_line(prefix: &str, message: &str) -> String {
    // Cap raw input at 16 KiB before redacting so adversarial single lines stay fast,
    // while still redacting before collapsing newlines and truncating to `DEFAULT_MAX_LINE_CHARS`.
    let bounded = truncate_utf8_prefix(message, MAX_REDACT_INPUT_BYTES);
    let redacted = redact::redact(bounded);
    let prefix_chars = prefix.chars().count();
    let msg_budget = DEFAULT_MAX_LINE_CHARS.saturating_sub(prefix_chars);
    let clean_msg = sanitize_text(&redacted, msg_budget);
    format!("{prefix}{clean_msg}\n")
}

/// Rejects `path` if it lies inside a `secrets/` directory.
pub(crate) fn reject_secrets_path(path: &Path, known_logs_dir: Option<&Path>) -> Result<(), DiagError> {
    if is_secrets_path(path, known_logs_dir) {
        return Err(DiagError::SecretsPathForbidden(path.to_path_buf()));
    }
    Ok(())
}

const REPLACED_RETRIES: u32 = 20;
const REPLACED_READ_WAIT: Duration = Duration::from_millis(200);

/// Windows refuses to open a file that is just being deleted or replaced by another handle (`Access is denied`),
/// for example while another thread rotates the log. The state ends as soon as that handle closes, so the call
/// is made again for a short while; a lasting permission error is still returned.
pub(crate) fn retry_while_replaced<T>(call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_up_to(REPLACED_RETRIES, call)
}

/// [`retry_while_replaced`] for reading a log, which gives up only when the quick retries are used up and
/// [`REPLACED_READ_WAIT`] has passed: on a busy device, closing or removing a file can take longer than the quick
/// retries, and one refused call can itself take longer than that wait. A reader that gives up shows no log.
/// Writers keep the quick retries, because one may be on a thread that handles key presses.
fn retry_reading<T>(call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let started = Instant::now();
    let mut tries = 0;
    retry_denied(call, || {
        tries += 1;
        tries <= REPLACED_RETRIES || started.elapsed() < REPLACED_READ_WAIT
    })
}

fn retry_up_to<T>(retries: u32, call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut tries = 0;
    retry_denied(call, || {
        tries += 1;
        tries <= retries
    })
}

/// Makes `call` again while Windows answers `Access is denied` and `again` asks for it.
fn retry_denied<T>(
    mut call: impl FnMut() -> io::Result<T>,
    mut again: impl FnMut() -> bool,
) -> io::Result<T> {
    loop {
        match call() {
            Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && again() => {
                std::thread::sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
}

/// Rejects `path` if it is a symbolic link.
pub(crate) fn reject_symlink(path: &Path) -> Result<(), DiagError> {
    reject_symlink_retrying(path, REPLACED_RETRIES)
}

fn reject_symlink_retrying(path: &Path, retries: u32) -> Result<(), DiagError> {
    check_symlink(path, retry_up_to(retries, || fs::symlink_metadata(path)))
}

fn check_symlink(path: &Path, metadata: io::Result<fs::Metadata>) -> Result<(), DiagError> {
    match metadata {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(DiagError::SymlinkForbidden(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DiagError::Io(e)),
    }
}

/// Acquires an exclusive advisory file lock, polling `try_lock` until `timeout` expires.
///
/// The lock is released automatically when the returned [`File`] is dropped.
pub(crate) fn acquire_lock_with_timeout(path: &Path, timeout: Duration) -> Result<File, DiagError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            app_paths::fs::ensure_dir(parent)?;
        }
    }
    reject_symlink(path)?;

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        opts.share_mode(FILE_SHARE_ALL);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }

    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(DiagError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "diagnostic log lock timed out",
                    )));
                }
                std::thread::sleep(LOCK_POLL_INTERVAL);
            }
            Err(TryLockError::Error(e)) => return Err(DiagError::Io(e)),
        }
    }
}

/// Lines in a row that may wait for their open before a writer stops waiting.
const DENIED_OPENS_BEFORE_NOT_WAITING: u32 = 3;

/// Counts a writer's opens in a row that ended in `PermissionDenied`.
///
/// A folder where no file can be created answers that for every line, so after
/// [`DENIED_OPENS_BEFORE_NOT_WAITING`] of them each call makes one attempt without waiting; a successful open
/// restores the retries for a file that is being rotated. A shorter refusal (a scanner holding the file for a
/// moment) is still waited out, line by line.
#[derive(Debug, Default)]
struct DeniedOpens(AtomicU32);

impl DeniedOpens {
    fn retries(&self) -> u32 {
        if self.0.load(Ordering::Relaxed) < DENIED_OPENS_BEFORE_NOT_WAITING {
            REPLACED_RETRIES
        } else {
            0
        }
    }

    fn record<T>(&self, result: &Result<T, DiagError>) {
        if matches!(result, Err(DiagError::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied) {
            // stays far from overflowing: nothing distinguishes counts past the limit
            if self.retries() > 0 {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            self.0.store(0, Ordering::Relaxed);
        }
    }
}

/// Opens a log file for appending; `denied` belongs to the writer.
fn open_append(path: &Path, denied: &DeniedOpens) -> Result<File, DiagError> {
    let result = open_append_retrying(path, denied.retries());
    denied.record(&result);
    result
}

fn open_append_retrying(path: &Path, retries: u32) -> Result<File, DiagError> {
    reject_symlink_retrying(path, retries)?;
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        opts.share_mode(FILE_SHARE_ALL);
    }
    Ok(retry_up_to(retries, || opts.open(path))?)
}

fn open_read(path: &Path) -> Result<File, DiagError> {
    check_symlink(path, retry_reading(|| fs::symlink_metadata(path)))?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        opts.share_mode(FILE_SHARE_ALL);
    }
    Ok(retry_reading(|| opts.open(path))?)
}

/// Truncates `text` from the start (keeping the newest tail) so it fits within `max_bytes`
/// without splitting a UTF-8 character, preferring to cut on a line boundary.
///
/// If a cut splits a single line longer than `max_bytes` with no newline inside the kept
/// window, the partial line fragment is dropped so key-less secret tails cannot remain.
pub(crate) fn truncate_keep_tail(text: &str, max_bytes: usize, marker: &str) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }
    if max_bytes <= marker.len() {
        return (truncate_utf8_prefix(marker, max_bytes).to_owned(), true);
    }
    let budget = max_bytes - marker.len();
    let mut start = text.len() - budget;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let tail = &text[start..];
    let aligned = if start > 0 && text.as_bytes().get(start - 1) != Some(&b'\n') {
        match tail.find('\n') {
            Some(nl) if nl + 1 < tail.len() => &tail[nl + 1..],
            _ => "",
        }
    } else {
        tail
    };
    let mut out = String::with_capacity(marker.len() + aligned.len());
    out.push_str(marker);
    out.push_str(aligned);
    (out, true)
}

/// Truncates `text` from the end so it fits within `max_bytes` without splitting UTF-8.
pub(crate) fn truncate_utf8_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Reads the trailing portion of a log file (up to `max_bytes`), refusing symlinks and `secrets/`.
///
/// When truncation lands inside a line and no newline follows inside the read window, the
/// partial leading fragment is discarded instead of returning a key-less value tail.
pub fn read_file_tail(path: &Path, max_bytes: usize) -> Result<String, DiagError> {
    read_file_tail_checked(path, None, max_bytes)
}

pub(crate) fn read_file_tail_checked(
    path: &Path,
    known_logs_dir: Option<&Path>,
    max_bytes: usize,
) -> Result<String, DiagError> {
    reject_secrets_path(path, known_logs_dir)?;
    let mut file = match open_read(path) {
        Ok(f) => f,
        Err(DiagError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len == 0 || max_bytes == 0 {
        return Ok(String::new());
    }
    let truncated = len > max_bytes as u64;
    let marker = "... (truncated)\n";
    let read_cap = if truncated {
        max_bytes.saturating_sub(marker.len())
    } else {
        max_bytes
    };
    if read_cap == 0 {
        return Ok(truncate_utf8_prefix(marker, max_bytes).to_owned());
    }
    let start_pos = len.saturating_sub(read_cap as u64);
    let to_read = (len - start_pos).min(read_cap as u64) as usize;
    file.seek(SeekFrom::Start(start_pos))?;
    let mut buf = Vec::with_capacity(to_read);
    file.take(to_read as u64).read_to_end(&mut buf)?;

    // Skip any leading UTF-8 continuation bytes after seeking mid-file.
    let mut offset = 0usize;
    if truncated {
        while offset < buf.len() && (buf[offset] & 0b1100_0000) == 0b1000_0000 {
            offset += 1;
        }
    }
    let raw = String::from_utf8_lossy(&buf[offset..]);
    if !truncated {
        return Ok(raw.into_owned());
    }
    // Drop any partial leading line so a truncated secret's value is never kept without its key.
    let aligned = match raw.find('\n') {
        Some(nl) if nl + 1 < raw.len() => &raw[nl + 1..],
        _ => "",
    };
    let mut out = String::with_capacity(marker.len() + aligned.len());
    out.push_str(marker);
    out.push_str(aligned);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Single-process log (`app.log` + `app.1.log` + `app.lock`)
// ---------------------------------------------------------------------------

/// Rotating single-process diagnostic log stored under `<logs_dir>/app.log` and `app.1.log`.
///
/// Operations acquire an OS advisory lock (`app.lock`) with a bounded timeout
/// ([`DEFAULT_LOCK_TIMEOUT`]) so concurrent callers never race on rotation or block forever.
#[derive(Debug, Clone)]
pub struct SingleProcessLog {
    dir: PathBuf,
    max_file_bytes: u64,
    lock_timeout: Duration,
    open_denied: Arc<DeniedOpens>,
}

impl SingleProcessLog {
    /// Creates a logger pointing at `dir` with the default 512 KiB per-file limit.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_limit(dir, DEFAULT_APP_LOG_MAX_BYTES)
    }

    /// Creates a logger pointing at `dir` with a custom per-file byte limit.
    pub fn with_limit(dir: impl Into<PathBuf>, max_file_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            max_file_bytes: max_file_bytes.max(1),
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            open_denied: Arc::default(),
        }
    }

    /// Overrides the advisory lock timeout (default: [`DEFAULT_LOCK_TIMEOUT`]).
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// Creates a logger using `paths.logs_dir()`.
    pub fn from_app_paths(paths: &AppPaths) -> Self {
        Self::new(paths.logs_dir())
    }

    /// The log directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Active log file path (`<dir>/app.log`).
    pub fn current_path(&self) -> PathBuf {
        self.dir.join(APP_LOG_FILE)
    }

    /// Rotated backup log file path (`<dir>/app.1.log`).
    pub fn previous_path(&self) -> PathBuf {
        self.dir.join(APP_LOG_PREV_FILE)
    }

    /// Lock file path (`<dir>/app.lock`).
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(APP_LOG_LOCK_FILE)
    }

    /// Appends a formatted, redacted line to `app.log`, rotating to `app.1.log` when full.
    pub fn append(&self, level: Level, scope: &str, message: &str) -> Result<(), DiagError> {
        let line = format_log_line(level, scope, message);
        self.append_raw(&line)
    }

    /// Appends an `Info` log line.
    pub fn info(&self, scope: &str, message: &str) -> Result<(), DiagError> {
        self.append(Level::Info, scope, message)
    }

    /// Appends a `Warn` log line.
    pub fn warn(&self, scope: &str, message: &str) -> Result<(), DiagError> {
        self.append(Level::Warn, scope, message)
    }

    /// Appends an `Error` log line.
    pub fn error(&self, scope: &str, message: &str) -> Result<(), DiagError> {
        self.append(Level::Error, scope, message)
    }

    fn append_raw(&self, line: &str) -> Result<(), DiagError> {
        reject_secrets_path(&self.dir, Some(&self.dir))?;
        let current = self.current_path();
        let previous = self.previous_path();
        let _lock = acquire_lock_with_timeout(&self.lock_path(), self.lock_timeout)?;
        // under the lock: without it, another writer may be removing the backup at this moment
        let retries = self.open_denied.retries();
        reject_symlink_retrying(&current, retries)?;
        reject_symlink_retrying(&previous, retries)?;
        let current_len = fs::metadata(&current).map(|m| m.len()).unwrap_or(0);
        if current_len > 0 && current_len.saturating_add(line.len() as u64) > self.max_file_bytes {
            let _ = fs::remove_file(&previous);
            // Ignore rename failures (e.g. Windows readers without delete share) so logging continues.
            let _ = fs::rename(&current, &previous);
        }
        let mut file = open_append(&current, &self.open_denied)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }

    /// Reads logs oldest-first (`app.1.log` then `app.log`), keeping up to `max_bytes`
    /// of the most recent content.
    pub fn read(&self, max_bytes: usize) -> Result<String, DiagError> {
        reject_secrets_path(&self.dir, Some(&self.dir))?;
        if !self.dir.exists() || max_bytes == 0 {
            return Ok(String::new());
        }
        let _lock = acquire_lock_with_timeout(&self.lock_path(), self.lock_timeout)?;
        let mut combined = String::new();
        for path in [self.previous_path(), self.current_path()] {
            // rejects a symbolic link too
            let mut file = match open_read(&path) {
                Ok(f) => f,
                Err(DiagError::Io(e)) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)?;
            combined.push_str(&String::from_utf8_lossy(&buf));
        }
        let (out, _) = truncate_keep_tail(&combined, max_bytes, "... (truncated)\n");
        Ok(out)
    }

    /// Deletes `app.log` and `app.1.log` under the advisory lock.
    pub fn clear(&self) -> Result<(), DiagError> {
        reject_secrets_path(&self.dir, Some(&self.dir))?;
        if !self.dir.exists() {
            return Ok(());
        }
        let _lock = acquire_lock_with_timeout(&self.lock_path(), self.lock_timeout)?;
        for path in [self.current_path(), self.previous_path()] {
            remove_regular_file(&path)?;
        }
        Ok(())
    }
}

pub(crate) fn remove_regular_file(path: &Path) -> Result<(), DiagError> {
    // a reader without the lock may have the file open while it is being deleted
    match retry_while_replaced(|| fs::symlink_metadata(path)) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(DiagError::SymlinkForbidden(path.to_path_buf()))
        }
        Ok(meta) if meta.is_file() => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(DiagError::Io(e)),
        },
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DiagError::Io(e)),
    }
}

// ---------------------------------------------------------------------------
// Multi-process log (`p-<start_ms>-<pid>[-<seq>].log` + `.1.log` + `.cleared`)
// ---------------------------------------------------------------------------

/// Limits for [`MultiProcessLog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiProcessConfig {
    /// Maximum size of a single per-process log file before rotating to `.1.log`.
    pub max_file_bytes: u64,
    /// Maximum combined size of all `p-*.log` files in the directory.
    pub max_total_bytes: u64,
    /// Maximum number of `p-*.log` files retained in the directory.
    pub max_files: usize,
}

impl Default for MultiProcessConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MULTI_FILE_MAX_BYTES,
            max_total_bytes: DEFAULT_MULTI_TOTAL_MAX_BYTES,
            max_files: DEFAULT_MULTI_MAX_FILES,
        }
    }
}

struct MultiWriterInner {
    dir: PathBuf,
    current: PathBuf,
    previous: PathBuf,
    config: MultiProcessConfig,
    file: Option<File>,
    written: u64,
    pruned: bool,
    open_denied: DeniedOpens,
}

/// Multi-process diagnostic log writer (for apps such as Kakiume where several host
/// processes log into the same `logs/` directory without contending on a shared lock).
///
/// Each instance writes to `p-<start_ms>-<pid>[-<seq>].log`, rotates to `.1.log`, and
/// automatically attaches `[<process>:<pid>:<tid>]` after `[<scope>]`.
/// Use [`read_multi_dir`] to merge all process files chronologically and
/// [`clear_multi_dir`] to record a `.cleared` cutoff timestamp.
pub struct MultiProcessLog {
    dir: PathBuf,
    current: PathBuf,
    previous: PathBuf,
    proc_name: String,
    pid: u32,
    inner: Mutex<MultiWriterInner>,
}

impl MultiProcessLog {
    /// Creates a multi-process writer in `dir` with default limits (256 KiB / 2 MiB / 40 files).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_config(dir, MultiProcessConfig::default())
    }

    /// Creates a multi-process writer using `paths.logs_dir()`.
    pub fn from_app_paths(paths: &AppPaths) -> Self {
        Self::new(paths.logs_dir())
    }

    /// Creates a multi-process writer with custom limits.
    pub fn with_config(dir: impl Into<PathBuf>, config: MultiProcessConfig) -> Self {
        let dir = dir.into();
        let start_ms = time::unix_millis();
        let pid = std::process::id();
        let seq = MULTI_INSTANCE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = if seq == 0 {
            format!("p-{start_ms}-{pid}")
        } else {
            format!("p-{start_ms}-{pid}-{seq}")
        };
        let current = dir.join(format!("{stem}.log"));
        let previous = dir.join(format!("{stem}.1.log"));
        let inner = MultiWriterInner {
            dir: dir.clone(),
            current: current.clone(),
            previous: previous.clone(),
            config: MultiProcessConfig {
                max_file_bytes: config.max_file_bytes.max(1),
                ..config
            },
            file: None,
            written: 0,
            pruned: false,
            open_denied: DeniedOpens::default(),
        };
        Self {
            dir,
            current,
            previous,
            proc_name: current_process_name(),
            pid,
            inner: Mutex::new(inner),
        }
    }

    /// The log directory path.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Active per-process log file path.
    pub fn current_path(&self) -> &Path {
        &self.current
    }

    /// Rotated backup file path for this writer.
    pub fn previous_path(&self) -> &Path {
        &self.previous
    }

    /// Sanitized process name automatically attached to every line.
    pub fn process_name(&self) -> &str {
        &self.proc_name
    }

    /// Process ID automatically attached to every line.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Appends a formatted, redacted line tagged with `[<process>:<pid>:<tid>]`.
    pub fn append(&self, level: Level, scope: &str, message: &str) -> Result<(), DiagError> {
        let line = format_multi_log_line(
            level,
            scope,
            &self.proc_name,
            self.pid,
            current_thread_id(),
            message,
        );
        self.append_raw(&line)
    }

    /// Appends an `Info` log line.
    pub fn info(&self, scope: &str, message: &str) -> Result<(), DiagError> {
        self.append(Level::Info, scope, message)
    }

    /// Appends a `Warn` log line.
    pub fn warn(&self, scope: &str, message: &str) -> Result<(), DiagError> {
        self.append(Level::Warn, scope, message)
    }

    /// Appends an `Error` log line.
    pub fn error(&self, scope: &str, message: &str) -> Result<(), DiagError> {
        self.append(Level::Error, scope, message)
    }

    /// Drops the cached file handle (for example after [`clear_multi_dir`]).
    pub fn reset_handle(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.file = None;
            guard.written = 0;
        }
    }

    /// The `secrets/` check resolves the directory, so it runs only where a path is used (open and rotation),
    /// not for every line: an open handle keeps writing to the file that passed the check, even if the
    /// directory is later replaced by a symlink.
    fn append_raw(&self, line: &str) -> Result<(), DiagError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.file.is_none() {
            // before anything is created or removed in the directory
            reject_secrets_path(&self.dir, Some(&self.dir))?;
            if !guard.pruned {
                guard.pruned = true;
                let _ = app_paths::fs::ensure_dir(&guard.dir);
                let _ = prune_multi_dir(&guard.dir, guard.config, Some(&guard.current));
            }
            app_paths::fs::ensure_dir(&guard.dir)?;
            let file = open_append(&guard.current, &guard.open_denied)?;
            guard.written = file.metadata().map(|m| m.len()).unwrap_or(0);
            guard.file = Some(file);
        }
        if guard.written > 0
            && guard.written.saturating_add(line.len() as u64) > guard.config.max_file_bytes
        {
            guard.file = None;
            reject_secrets_path(&self.dir, Some(&self.dir))?;
            reject_symlink(&guard.previous)?;
            reject_symlink(&guard.current)?;
            let _ = fs::remove_file(&guard.previous);
            // Ignore rename failures (e.g. Windows readers without delete share) so logging continues.
            let rotated = fs::rename(&guard.current, &guard.previous).is_ok();
            let file = open_append(&guard.current, &guard.open_denied)?;
            guard.written = if rotated {
                0
            } else {
                file.metadata().map(|m| m.len()).unwrap_or(guard.written)
            };
            guard.file = Some(file);
        }
        if let Some(file) = guard.file.as_mut() {
            file.write_all(line.as_bytes())?;
            guard.written = guard.written.saturating_add(line.len() as u64);
        }
        Ok(())
    }
}

fn is_multi_log_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("p-") && n.ends_with(".log"))
}

#[cfg(unix)]
fn parse_multi_log_pid(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    let body = name
        .strip_prefix("p-")?
        .strip_suffix(".1.log")
        .or_else(|| name.strip_prefix("p-")?.strip_suffix(".log"))?;
    let mut parts = body.split('-');
    let _start_ms = parts.next()?;
    let pid = parts.next()?;
    pid.parse().ok()
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    // Safety: signal 0 only checks whether the target process exists.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM))
}

#[cfg(unix)]
fn remove_if_unheld(path: &Path) {
    let is_rotated = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".1.log"));
    let alive = parse_multi_log_pid(path).is_some_and(process_alive);
    if is_rotated || !alive {
        let _ = fs::remove_file(path);
    }
}

#[cfg(unix)]
fn clear_multi_file(path: &Path) {
    let is_rotated = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".1.log"));
    let alive = parse_multi_log_pid(path).is_some_and(process_alive);
    if is_rotated || !alive {
        let _ = fs::remove_file(path);
    } else if let Ok(file) = OpenOptions::new().write(true).open(path) {
        // Preserve inode so live writers opened with O_APPEND keep appending visibly.
        let _ = file.set_len(0);
    }
}

#[cfg(windows)]
fn remove_if_unheld(path: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    if OpenOptions::new().write(true).share_mode(0).open(path).is_ok() {
        let _ = fs::remove_file(path);
    }
}

#[cfg(windows)]
fn clear_multi_file(path: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
    if OpenOptions::new().write(true).share_mode(0).open(path).is_ok() {
        let _ = fs::remove_file(path);
    } else if let Ok(file) = OpenOptions::new()
        .write(true)
        .share_mode(FILE_SHARE_ALL)
        .open(path)
    {
        let _ = file.set_len(0);
    }
}

#[cfg(not(any(unix, windows)))]
fn remove_if_unheld(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(not(any(unix, windows)))]
fn clear_multi_file(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Removes oldest `p-*.log` files exceeding `config.max_files` or `config.max_total_bytes`.
pub fn prune_multi_dir(
    dir: &Path,
    config: MultiProcessConfig,
    keep: Option<&Path>,
) -> Result<usize, DiagError> {
    reject_secrets_path(dir, Some(dir))?;
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(DiagError::Io(e)),
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_multi_log_file(p))
        .filter_map(|p| {
            let meta = fs::symlink_metadata(&p).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            Some((meta.modified().unwrap_or(UNIX_EPOCH), meta.len(), p))
        })
        .collect();
    files.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut kept = 0usize;
    let mut total = 0u64;
    let mut removed = 0usize;
    for (_, len, path) in files {
        if keep.is_some_and(|k| k == path) {
            kept += 1;
            total = total.saturating_add(len);
            continue;
        }
        if kept < config.max_files && total.saturating_add(len) <= config.max_total_bytes {
            kept += 1;
            total = total.saturating_add(len);
        } else {
            remove_if_unheld(&path);
            if !path.exists() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Reads all `p-*.log` files in `dir`, filters out lines at or before `.cleared`,
/// merges them chronologically (oldest first, stable for identical timestamps), and keeps
/// up to `max_bytes` of the newest lines.
pub fn read_multi_dir(dir: &Path, max_bytes: usize) -> Result<String, DiagError> {
    reject_secrets_path(dir, Some(dir))?;
    if !dir.exists() || max_bytes == 0 {
        return Ok(String::new());
    }

    let cutoff_ms = fs::read_to_string(dir.join(CLEARED_MARKER_FILE))
        .ok()
        .and_then(|s| time::parse_timestamp_prefix(s.trim()).map(|(ms, _)| ms));

    let entries = fs::read_dir(dir)?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_multi_log_file(p))
        .collect();
    paths.sort();

    let mut lines: Vec<(i64, String)> = Vec::new();
    let mut buf = Vec::new();
    for path in paths {
        let Ok(file) = open_read(&path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        loop {
            buf.clear();
            let Ok(n) = reader.read_until(b'\n', &mut buf) else {
                break;
            };
            if n == 0 {
                break;
            }
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            let line = String::from_utf8_lossy(&buf).into_owned();
            let Some((ts_ms, _)) = parse_log_line_timestamp(&line) else {
                continue;
            };
            if let Some(cutoff) = cutoff_ms {
                if ts_ms <= cutoff {
                    continue;
                }
            }
            lines.push((ts_ms, line));
        }
    }

    // Stable sort by timestamp only so lines emitted in the same millisecond keep their order.
    lines.sort_by_key(|(ts, _)| *ts);

    let mut used = 0usize;
    let mut start = lines.len();
    let reserve_marker = "... (omitted 999999 lines)\n".len();
    for (idx, (_, line)) in lines.iter().enumerate().rev() {
        let next = used + line.len() + 1;
        let limit = if idx > 0 {
            max_bytes.saturating_sub(reserve_marker)
        } else {
            max_bytes
        };
        if next > limit {
            break;
        }
        used = next;
        start = idx;
    }

    let mut out =
        String::with_capacity(used.saturating_add(if start > 0 { reserve_marker } else { 0 }));
    if start > 0 {
        let marker = format!("... (omitted {start} lines)\n");
        if marker.len() <= max_bytes {
            out.push_str(&marker);
        }
    }
    for (_, line) in &lines[start..] {
        if out.len() + line.len() + 1 > max_bytes {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// Clears all `p-*.log` files and `crash.log` in `dir` and writes a `.cleared` cutoff timestamp so
/// still-running processes cannot re-expose lines written before the clear.
pub fn clear_multi_dir(dir: &Path) -> Result<(), DiagError> {
    reject_secrets_path(dir, Some(dir))?;
    app_paths::fs::ensure_dir(dir)?;
    let stamp = format!("{}\n", time::log_timestamp());
    app_paths::fs::atomic_write(&dir.join(CLEARED_MARKER_FILE), stamp.as_bytes())?;
    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if is_multi_log_file(&path) && reject_symlink(&path).is_ok() {
            clear_multi_file(&path);
        }
    }
    crate::crash::clear_crash_log(dir)
}

/// Clears single-process logs (`app.log`, `app.1.log`), `crash.log`, and any multi-process
/// logs (`p-*.log`) inside `dir`.
pub fn clear_logs_dir(dir: &Path) -> Result<(), DiagError> {
    reject_secrets_path(dir, Some(dir))?;
    if !dir.exists() {
        return Ok(());
    }
    let has_multi = fs::read_dir(dir)?
        .flatten()
        .any(|e| is_multi_log_file(&e.path()));
    SingleProcessLog::new(dir).clear()?;
    if has_multi {
        clear_multi_dir(dir)?;
    } else {
        crate::crash::clear_crash_log(dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied_call(retries: u32) -> u32 {
        let mut calls = 0;
        let _ = retry_up_to(retries, || -> io::Result<()> {
            calls += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        });
        calls
    }

    #[test]
    fn retries_only_on_windows_and_only_as_often_as_asked() {
        assert_eq!(denied_call(0), 1);
        let expected = if cfg!(windows) { REPLACED_RETRIES + 1 } else { 1 };
        assert_eq!(denied_call(REPLACED_RETRIES), expected);
    }

    #[test]
    fn a_reader_waits_out_a_longer_refusal_on_windows() {
        // longer than the quick retries of a writer
        let until = Instant::now() + Duration::from_millis(100);
        let result = retry_reading(|| {
            if Instant::now() < until {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        });
        assert_eq!(result.is_ok(), cfg!(windows));
    }

    #[test]
    fn a_reader_tries_again_after_one_call_longer_than_its_wait_on_windows() {
        let mut calls = 0;
        let result = retry_reading(|| {
            calls += 1;
            if calls > 1 {
                return Ok(());
            }
            std::thread::sleep(REPLACED_READ_WAIT + Duration::from_millis(50));
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(result.is_ok(), cfg!(windows));
    }

    /// A read-only file stands in for a folder where no log file can be created.
    #[test]
    #[allow(clippy::permissions_set_readonly_false)]
    fn waiting_stops_after_several_denied_opens_until_an_open_succeeds() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.log");
        fs::write(&path, b"").unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms.clone()).unwrap();
        let denied = DeniedOpens::default();
        // root may write to a read-only file
        if open_append(&path, &denied).is_err() {
            assert_eq!(denied.retries(), REPLACED_RETRIES);
            for _ in 1..DENIED_OPENS_BEFORE_NOT_WAITING {
                assert!(open_append(&path, &denied).is_err());
            }
            assert_eq!(denied.retries(), 0);
            assert!(open_append(&path, &denied).is_err());
            assert_eq!(denied.retries(), 0);
        }
        perms.set_readonly(false);
        fs::set_permissions(&path, perms).unwrap();
        open_append(&path, &denied).unwrap();
        assert_eq!(denied.retries(), REPLACED_RETRIES);
    }
}
