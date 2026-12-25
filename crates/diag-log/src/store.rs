//! Rotating log storage for single-process and multi-process 3pino Works apps.

use crate::redact::is_secrets_path;
use crate::time::{self, parse_log_line_timestamp};
use crate::DiagError;
use app_paths::AppPaths;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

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
/// Default per-file limit for multi-process logs (256 KiB).
pub const DEFAULT_MULTI_FILE_MAX_BYTES: u64 = 256 * 1024;
/// Default total directory limit for multi-process logs (2 MiB).
pub const DEFAULT_MULTI_TOTAL_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Default maximum file count for multi-process logs.
pub const DEFAULT_MULTI_MAX_FILES: usize = 40;
/// Default excerpt cap when reading logs into a report (512 KiB).
pub const DEFAULT_LOG_EXCERPT_BYTES: usize = 512 * 1024;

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
    for ch in scope.chars() {
        if out.chars().count() >= 64 {
            break;
        }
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
pub fn format_log_line(level: Level, scope: &str, message: &str) -> String {
    format_log_line_at(&time::log_timestamp(), level, scope, message)
}

/// Formats a single diagnostic log line with an explicit timestamp string.
pub fn format_log_line_at(timestamp: &str, level: Level, scope: &str, message: &str) -> String {
    let clean_scope = sanitize_scope(scope);
    let prefix = format!("{timestamp} {} [{clean_scope}] ", level.tag());
    let prefix_chars = prefix.chars().count();
    let msg_budget = DEFAULT_MAX_LINE_CHARS.saturating_sub(prefix_chars);
    let clean_msg = sanitize_text(message, msg_budget);
    format!("{prefix}{clean_msg}\n")
}

/// Rejects `path` if it lies inside a `secrets/` directory.
pub(crate) fn reject_secrets_path(path: &Path, known_logs_dir: Option<&Path>) -> Result<(), DiagError> {
    if is_secrets_path(path, known_logs_dir) {
        return Err(DiagError::SecretsPathForbidden(path.to_path_buf()));
    }
    Ok(())
}

/// Rejects `path` if it is a symbolic link.
pub(crate) fn reject_symlink(path: &Path) -> Result<(), DiagError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(DiagError::SymlinkForbidden(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DiagError::Io(e)),
    }
}

fn open_append(path: &Path) -> Result<File, DiagError> {
    reject_symlink(path)?;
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
    Ok(opts.open(path)?)
}

fn open_read(path: &Path) -> Result<File, DiagError> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        opts.share_mode(FILE_SHARE_ALL);
    }
    Ok(opts.open(path)?)
}

/// Truncates `text` from the start (keeping the newest tail) so it fits within `max_bytes`
/// without splitting a UTF-8 character, preferring to cut on a line boundary.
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
            _ => tail,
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
    let aligned = match raw.find('\n') {
        Some(nl) if nl + 1 < raw.len() => &raw[nl + 1..],
        _ => raw.as_ref(),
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
/// Operations acquire an OS advisory lock (`app.lock`) via `app-paths` so concurrent
/// readers/writers/clears within the same or another instance never race on rotation.
#[derive(Debug, Clone)]
pub struct SingleProcessLog {
    dir: PathBuf,
    max_file_bytes: u64,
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
        }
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

    /// Appends a formatted line to `app.log`, rotating to `app.1.log` when full.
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
        reject_symlink(&current)?;
        reject_symlink(&previous)?;

        let _lock = app_paths::fs::FileLock::acquire(&self.lock_path())?;
        let current_len = fs::metadata(&current).map(|m| m.len()).unwrap_or(0);
        if current_len > 0 && current_len.saturating_add(line.len() as u64) > self.max_file_bytes {
            let _ = fs::remove_file(&previous);
            fs::rename(&current, &previous)?;
        }
        let mut file = open_append(&current)?;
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
        let _lock = app_paths::fs::FileLock::acquire(&self.lock_path())?;
        let mut combined = String::new();
        for path in [self.previous_path(), self.current_path()] {
            reject_symlink(&path)?;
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
        let _lock = app_paths::fs::FileLock::acquire(&self.lock_path())?;
        for path in [self.current_path(), self.previous_path()] {
            remove_regular_file(&path)?;
        }
        Ok(())
    }
}

fn remove_regular_file(path: &Path) -> Result<(), DiagError> {
    match fs::symlink_metadata(path) {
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
}

/// Multi-process diagnostic log writer (for apps such as Kakiume where several host
/// processes log into the same `logs/` directory without contending on a shared lock).
///
/// Each instance writes to `p-<start_ms>-<pid>[-<seq>].log` and rotates to `.1.log`.
/// Use [`read_multi_dir`] to merge all process files chronologically and
/// [`clear_multi_dir`] to record a `.cleared` cutoff timestamp.
pub struct MultiProcessLog {
    dir: PathBuf,
    current: PathBuf,
    previous: PathBuf,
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
        };
        Self {
            dir,
            current,
            previous,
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

    /// Appends a formatted line to this process's log file.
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

    /// Drops the cached file handle (for example after [`clear_multi_dir`]).
    pub fn reset_handle(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.file = None;
            guard.written = 0;
        }
    }

    fn append_raw(&self, line: &str) -> Result<(), DiagError> {
        reject_secrets_path(&self.dir, Some(&self.dir))?;
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.pruned {
            guard.pruned = true;
            let _ = app_paths::fs::ensure_dir(&guard.dir);
            let _ = prune_multi_dir(&guard.dir, guard.config, Some(&guard.current));
        }
        if guard.file.is_none() {
            app_paths::fs::ensure_dir(&guard.dir)?;
            let file = open_append(&guard.current)?;
            guard.written = file.metadata().map(|m| m.len()).unwrap_or(0);
            guard.file = Some(file);
        }
        if guard.written > 0
            && guard.written.saturating_add(line.len() as u64) > guard.config.max_file_bytes
        {
            guard.file = None;
            reject_symlink(&guard.previous)?;
            reject_symlink(&guard.current)?;
            let _ = fs::remove_file(&guard.previous);
            fs::rename(&guard.current, &guard.previous)?;
            guard.file = Some(open_append(&guard.current)?);
            guard.written = 0;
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
/// merges them chronologically (oldest first), and keeps up to `max_bytes` of the newest lines.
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
    for path in paths {
        let Ok(file) = open_read(&path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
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

    lines.sort();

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

    let mut out = String::with_capacity(used.saturating_add(if start > 0 { reserve_marker } else { 0 }));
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

/// Clears all `p-*.log` files in `dir` and writes a `.cleared` cutoff timestamp so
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
    Ok(())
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
    crate::crash::clear_crash_log(dir)?;
    if has_multi {
        clear_multi_dir(dir)?;
    }
    Ok(())
}
