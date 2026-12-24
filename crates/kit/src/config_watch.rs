//! Desktop config file watcher with parent-directory watching, debouncing, and self-write skip.
//!
//! - Watches the parent directory with `RecursiveMode::NonRecursive` so editors saving via
//!   temp-file + rename keep delivering events.
//! - If the target is a symlink, watches both the symlink's parent and the resolved target's parent.
//! - On `notify` errors or rescan flags, re-registers watches and re-reads the file.
//! - Windows limitation: re-watching after a watched directory disappears only triggers when
//!   reading the target file fails and the directory no longer exists. Moving the directory to
//!   the Recycle Bin (which is a rename) or deleting a directory without a failing read will not
//!   trigger re-watching.
//! - Call [`ConfigWatcher::update_jsonc_field`] for app writes so concurrent external edits that
//!   arrived within the debounce window are delivered before the write completes.
//! - On syntax or read errors, the previous valid value is preserved and `on_error` is called.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use app_paths::jsonc::JsoncError;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Runtime};

/// Default debounce window for coalescing rapid saves (within the planned 150–300 ms range).
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(200);

/// Tauri event emitted when an external valid change is loaded by [`watch_jsonc_file`].
pub const EVENT_CONFIG_CHANGED: &str = "works-config-changed";

/// Tauri event emitted when reading or parsing fails in [`watch_jsonc_file`].
pub const EVENT_CONFIG_ERROR: &str = "works-config-error";

/// Monotonic process-wide revision so recreating a watcher never resets revisions below what
/// the webview has already seen.
static NEXT_CONFIG_REVISION: AtomicU64 = AtomicU64::new(1);

/// Payload emitted with [`EVENT_CONFIG_CHANGED`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigChangedEvent<T> {
    pub path: String,
    pub value: T,
    pub revision: u64,
}

/// Payload emitted with [`EVENT_CONFIG_ERROR`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigErrorEvent {
    pub path: String,
    pub message: String,
}

/// Errors returned when starting a [`ConfigWatcher`].
#[derive(Debug)]
pub enum WatchError {
    /// Target path has no parent directory or file name, or hits a symlink loop.
    InvalidPath(PathBuf),
    /// Underlying `notify` watcher error.
    Notify(notify::Error),
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(p) => write!(f, "invalid watch path: {}", p.display()),
            Self::Notify(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Notify(e) => Some(e),
            Self::InvalidPath(_) => None,
        }
    }
}

impl From<notify::Error> for WatchError {
    fn from(err: notify::Error) -> Self {
        Self::Notify(err)
    }
}

enum Signal {
    Changed,
    Rescan,
    Stop,
}

type ChangeCallback = Arc<Mutex<dyn Fn(&[u8]) + Send + 'static>>;

fn watch_entry(path: &Path) -> Result<(PathBuf, OsString), WatchError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| WatchError::InvalidPath(path.to_path_buf()))?
        .to_path_buf();
    let file_name = path
        .file_name()
        .ok_or_else(|| WatchError::InvalidPath(path.to_path_buf()))?
        .to_os_string();
    Ok((parent, file_name))
}

/// Watches a single config file by watching its parent directory (and symlink target parent if linked).
///
/// Dropping this handle stops the watcher and joins its debounce thread.
pub struct ConfigWatcher {
    target: PathBuf,
    last_bytes: Arc<Mutex<Option<Vec<u8>>>>,
    write_lock: Mutex<()>,
    on_change: ChangeCallback,
    watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
    stop_tx: mpsc::Sender<Signal>,
    worker: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `target` with `debounce`.
    ///
    /// - `initial_bytes`: pass already-loaded bytes if available. When `None`, the watcher starts
    ///   first and then reads `target` so edits occurring right before startup are not missed.
    /// - `on_change` runs when the file contents change externally (also called after
    ///   [`Self::update_jsonc_field`] writes if an external change arrived inside the debounce window).
    ///   Do not call [`Self::update_jsonc_field`] from inside `on_change` (it holds the watcher lock
    ///   and will deadlock).
    /// - `on_error` runs when reading the file fails.
    pub fn start<F, E>(
        target: impl Into<PathBuf>,
        debounce: Duration,
        initial_bytes: Option<Vec<u8>>,
        on_change: F,
        on_error: E,
    ) -> Result<Self, WatchError>
    where
        F: Fn(&[u8]) + Send + 'static,
        E: Fn(String) + Send + 'static,
    {
        let target = target.into();
        let primary = watch_entry(&target)?;
        let mut entries = vec![primary];

        let resolved = app_paths::fs::resolve_symlink_target(&target)
            .map_err(|_| WatchError::InvalidPath(target.clone()))?;
        if resolved != target {
            let resolved_entry = watch_entry(&resolved)?;
            if !entries.contains(&resolved_entry) {
                entries.push(resolved_entry);
            }
        }

        let mut watch_dirs = Vec::<PathBuf>::new();
        for (dir, _) in &entries {
            if !dir.exists() {
                let _ = app_paths::fs::ensure_dir(dir);
            }
            if !watch_dirs.contains(dir) {
                watch_dirs.push(dir.clone());
            }
        }

        let (tx, rx) = mpsc::channel::<Signal>();
        let notify_tx = tx.clone();
        let match_entries = entries.clone();
        let match_dirs = watch_dirs.clone();
        let mut raw_watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            match res {
                Ok(event) => {
                    if event.need_rescan() {
                        let _ = notify_tx.send(Signal::Rescan);
                        return;
                    }
                    if matches!(
                        event.kind,
                        EventKind::Remove(_)
                            | EventKind::Modify(notify::event::ModifyKind::Name(_))
                            | EventKind::Create(_)
                    ) && event.paths.iter().any(|p| match_dirs.iter().any(|d| d == p))
                    {
                        let _ = notify_tx.send(Signal::Rescan);
                        return;
                    }
                    if !matches!(event.kind, EventKind::Access(_))
                        && event.paths.iter().any(|p| {
                            let name = p.file_name();
                            let parent = p.parent();
                            match_entries
                                .iter()
                                .any(|(d, f)| name == Some(f.as_os_str()) && parent == Some(d.as_path()))
                        })
                    {
                        let _ = notify_tx.send(Signal::Changed);
                    }
                }
                Err(_) => {
                    let _ = notify_tx.send(Signal::Rescan);
                }
            }
        })?;
        for dir in &watch_dirs {
            raw_watcher.watch(dir, RecursiveMode::NonRecursive)?;
        }

        // Seed initial state *after* watches are active so edits between read and watch start are caught.
        let seed = initial_bytes.or_else(|| std::fs::read(&target).ok());
        let last_bytes = Arc::new(Mutex::new(seed));
        let on_change: ChangeCallback = Arc::new(Mutex::new(on_change));
        let watcher = Arc::new(Mutex::new(Some(raw_watcher)));

        let worker_target = target.clone();
        let worker_bytes = Arc::clone(&last_bytes);
        let worker_on_change = Arc::clone(&on_change);
        let worker_watcher = Arc::clone(&watcher);
        let worker = thread::spawn(move || {
            run_debounce_loop(
                &worker_target,
                &watch_dirs,
                debounce,
                &rx,
                &worker_bytes,
                &worker_watcher,
                &worker_on_change,
                &on_error,
            );
        });

        Ok(Self {
            target,
            last_bytes,
            write_lock: Mutex::new(()),
            on_change,
            watcher,
            stop_tx: tx,
            worker: Some(worker),
        })
    }

    /// Records bytes written by the app itself so the resulting OS event is skipped.
    ///
    /// Call this immediately *before* writing the file so fast OS notifications cannot race ahead.
    pub fn record_self_write(&self, bytes: impl Into<Vec<u8>>) {
        let mut guard = self.last_bytes.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(bytes.into());
    }

    /// Updates a single top-level JSONC field through this watcher.
    ///
    /// - If the file does not exist yet (`NotFound`), it is created with `field`.
    /// - If the file is 0 bytes or whitespace-only, returns [`JsoncError::Syntax`] without writing.
    /// - Re-reads immediately before rename to minimize races with external editors.
    /// - If the file on disk changed externally before this write (even within the debounce window),
    ///   `on_change` is called with the **written** bytes (containing both the user's edit and
    ///   `field`) so the UI never reverts the newly written field.
    /// - Writes atomically (preserving symlinks) and skips writing when the value is unchanged.
    /// - **Deadlock warning:** do not call `update_jsonc_field` from inside the watcher's
    ///   `on_change` callback.
    pub fn update_jsonc_field(&self, field: &str, value: &Value) -> Result<String, JsoncError> {
        let _write_guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut external_changed = false;
        for _ in 0..3 {
            let current = match std::fs::read(&self.target) {
                Ok(b) => Some(b),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            let saw_external = {
                let guard = self.last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                current.is_some() && guard.as_deref() != current.as_deref()
            };
            external_changed |= saw_external;

            let text = match current.as_deref() {
                Some(b) => std::str::from_utf8(b).map_err(|_| JsoncError::InvalidUtf8)?,
                None => "{}\n",
            };
            let updated = app_paths::jsonc::set_field(text, field, value)?;
            if updated == text {
                if let Some(bytes) = current {
                    if external_changed {
                        {
                            let mut guard =
                                self.last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                            *guard = Some(bytes.clone());
                        }
                        let cb = self.on_change.lock().unwrap_or_else(|e| e.into_inner());
                        cb(&bytes);
                    }
                    return Ok(updated);
                }
            }

            let prev_last = {
                let mut guard = self.last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                guard.replace(updated.as_bytes().to_vec())
            };
            match app_paths::fs::atomic_write_if_unchanged(
                &self.target,
                current.as_deref(),
                updated.as_bytes(),
            ) {
                Ok(app_paths::fs::WriteIfUnchanged::Written) => {
                    if external_changed {
                        let cb = self.on_change.lock().unwrap_or_else(|e| e.into_inner());
                        cb(updated.as_bytes());
                    }
                    return Ok(updated);
                }
                Ok(app_paths::fs::WriteIfUnchanged::Changed) => {
                    let mut guard = self.last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = prev_last;
                    continue;
                }
                Err(err) => {
                    let mut guard = self.last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = prev_last;
                    return Err(err.into());
                }
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "file kept changing concurrently while updating",
        )
        .into())
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(Signal::Stop);
        let taken = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(taken);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_debounce_loop<E>(
    target: &Path,
    watch_dirs: &[PathBuf],
    debounce: Duration,
    rx: &mpsc::Receiver<Signal>,
    last_bytes: &Mutex<Option<Vec<u8>>>,
    watcher: &Mutex<Option<RecommendedWatcher>>,
    on_change: &ChangeCallback,
    on_error: &E,
) where
    E: Fn(String),
{
    let mut pending_rewatch = false;
    loop {
        let (mut need_rescan, from_retry) = if pending_rewatch {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Signal::Changed) => (false, false),
                Ok(Signal::Rescan) => (true, false),
                Ok(Signal::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => (true, true),
            }
        } else {
            match rx.recv() {
                Ok(Signal::Changed) => (false, false),
                Ok(Signal::Rescan) => (true, false),
                Ok(Signal::Stop) | Err(mpsc::RecvError) => return,
            }
        };
        if !from_retry {
            // Coalesce bursts of events within `debounce`.
            loop {
                match rx.recv_timeout(debounce) {
                    Ok(Signal::Changed) => continue,
                    Ok(Signal::Rescan) => {
                        need_rescan = true;
                        continue;
                    }
                    Ok(Signal::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
        }
        if need_rescan {
            let mut all_ok = true;
            let mut guard = watcher.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = guard.as_mut() {
                for dir in watch_dirs {
                    if dir.is_dir() {
                        let _ = w.unwatch(dir);
                        if w.watch(dir, RecursiveMode::NonRecursive).is_err() {
                            all_ok = false;
                        }
                    } else {
                        all_ok = false;
                    }
                }
            }
            pending_rewatch = !all_ok;
            if from_retry && pending_rewatch {
                continue;
            }
        }
        match std::fs::read(target) {
            Ok(bytes) => {
                let changed = {
                    let mut guard = last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.as_deref() == Some(bytes.as_slice()) {
                        false
                    } else {
                        *guard = Some(bytes.clone());
                        true
                    }
                };
                if changed {
                    let cb = on_change.lock().unwrap_or_else(|e| e.into_inner());
                    cb(&bytes);
                }
            }
            Err(err) => {
                // On Windows, notify drops a deleted directory's watch silently without sending Rescan.
                // This recovery does not trigger for directory renames (e.g. moving to the Recycle Bin)
                // or deletions that never produce a failing read of the target file.
                if watch_dirs.iter().any(|d| !d.is_dir()) {
                    pending_rewatch = true;
                }
                on_error(err.to_string());
            }
        }
    }
}

/// Watches a JSONC file and emits [`EVENT_CONFIG_CHANGED`] or [`EVENT_CONFIG_ERROR`] to Tauri.
///
/// Starts watching before reading the initial file contents so startup edits are not missed.
/// Invalid edits emit [`EVENT_CONFIG_ERROR`] without replacing the webview's previous valid value.
/// Revisions increase monotonically across the process even if the watcher is recreated.
pub fn watch_jsonc_file<R, T>(
    app: AppHandle<R>,
    path: PathBuf,
    debounce: Duration,
) -> Result<ConfigWatcher, WatchError>
where
    R: Runtime,
    T: DeserializeOwned + Serialize + Clone + Send + 'static,
{
    let path_str = path.display().to_string();
    let change_app = app.clone();
    let change_path = path_str.clone();
    let parse_err_app = app.clone();
    let parse_err_path = path_str.clone();
    let error_app = app;
    let error_path = path_str;

    ConfigWatcher::start(
        path,
        debounce,
        None,
        move |bytes| match app_paths::jsonc::parse::<T>(bytes) {
            Ok(value) => {
                let next_rev = NEXT_CONFIG_REVISION.fetch_add(1, Ordering::Relaxed);
                let _ = change_app.emit(
                    EVENT_CONFIG_CHANGED,
                    ConfigChangedEvent {
                        path: change_path.clone(),
                        value,
                        revision: next_rev,
                    },
                );
            }
            Err(err) => {
                let _ = parse_err_app.emit(
                    EVENT_CONFIG_ERROR,
                    ConfigErrorEvent {
                        path: parse_err_path.clone(),
                        message: err.to_string(),
                    },
                );
            }
        },
        move |message| {
            let _ = error_app.emit(
                EVENT_CONFIG_ERROR,
                ConfigErrorEvent {
                    path: error_path.clone(),
                    message,
                },
            );
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::mpsc::channel;

    #[test]
    fn watches_rename_saves_skips_self_writes_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.jsonc");
        std::fs::write(&target, br#"{"count": 1}"#).unwrap();

        let (changed_tx, changed_rx) = channel::<Vec<u8>>();
        let (err_tx, err_rx) = channel::<String>();
        let watcher = ConfigWatcher::start(
            &target,
            Duration::from_millis(80),
            None,
            move |bytes| {
                let _ = changed_tx.send(bytes.to_vec());
            },
            move |msg| {
                let _ = err_tx.send(msg);
            },
        )
        .unwrap();

        // Self-write via atomic rename must be skipped.
        watcher.record_self_write(br#"{"count": 2}"#);
        app_paths::fs::atomic_write(&target, br#"{"count": 2}"#).unwrap();
        assert!(changed_rx.recv_timeout(Duration::from_millis(350)).is_err());

        // External atomic rename save (different content) must fire.
        app_paths::fs::atomic_write(&target, br#"{"count": 3}"#).unwrap();
        let got = changed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(got, br#"{"count": 3}"#);

        // Removing the file triggers on_error (caller keeps previous valid state).
        std::fs::remove_file(&target).unwrap();
        let err = err_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!err.is_empty());
    }

    #[test]
    fn update_jsonc_field_notifies_pending_external_edit_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.jsonc");
        std::fs::write(&target, "{\n  \"a\": 1,\n  \"b\": 1\n}\n").unwrap();

        let (changed_tx, changed_rx) = channel::<Vec<u8>>();
        let watcher = ConfigWatcher::start(
            &target,
            Duration::from_secs(5),
            None,
            move |bytes| {
                let _ = changed_tx.send(bytes.to_vec());
            },
            |_| {},
        )
        .unwrap();

        // User edits `a` externally; watcher debounce has NOT elapsed yet.
        app_paths::fs::atomic_write(&target, b"{\n  \"a\": 99,\n  \"b\": 1\n}\n").unwrap();
        // App immediately updates `b` through the watcher.
        let updated = watcher.update_jsonc_field("b", &json!(2)).unwrap();
        let parsed = app_paths::jsonc::parse_value(updated.as_bytes()).unwrap();
        assert_eq!(parsed["a"], json!(99));
        assert_eq!(parsed["b"], json!(2));

        // The user's edit must be emitted with the written content (both a:99 and b:2).
        let seen = changed_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let seen_parsed = app_paths::jsonc::parse_value(&seen).unwrap();
        assert_eq!(seen_parsed["a"], json!(99));
        assert_eq!(seen_parsed["b"], json!(2));

        // 0-byte file mid-save must return an error without overwriting.
        std::fs::write(&target, b"").unwrap();
        assert!(matches!(
            watcher.update_jsonc_field("b", &json!(3)),
            Err(JsoncError::Syntax(_))
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"");

        // Missing file is created.
        std::fs::remove_file(&target).unwrap();
        let created = watcher.update_jsonc_field("fresh", &json!(true)).unwrap();
        assert_eq!(
            app_paths::jsonc::parse_value(created.as_bytes()).unwrap()["fresh"],
            json!(true)
        );
    }

    #[test]
    fn recreates_watch_after_watched_directory_is_removed_and_recreated() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("cfg");
        std::fs::create_dir_all(&sub).unwrap();
        let target = sub.join("settings.jsonc");
        std::fs::write(&target, br#"{"v": 1}"#).unwrap();

        let (changed_tx, changed_rx) = channel::<Vec<u8>>();
        let _watcher = ConfigWatcher::start(
            &target,
            Duration::from_millis(80),
            None,
            move |bytes| {
                let _ = changed_tx.send(bytes.to_vec());
            },
            |_| {},
        )
        .unwrap();

        std::fs::remove_dir_all(&sub).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        std::fs::create_dir_all(&sub).unwrap();
        app_paths::fs::atomic_write(&target, br#"{"v": 2}"#).unwrap();

        let got = changed_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        assert_eq!(got, br#"{"v": 2}"#);

        // A subsequent edit must be delivered via the re-registered watch (not just the retry read).
        app_paths::fs::atomic_write(&target, br#"{"v": 3}"#).unwrap();
        let got2 = changed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(got2, br#"{"v": 3}"#);
    }

    #[cfg(unix)]
    #[test]
    fn watches_symlink_target_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        let app_dir = dir.path().join("app");
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::create_dir_all(&app_dir).unwrap();

        let real = dotfiles.join("settings.jsonc");
        std::fs::write(&real, br#"{"v": 1}"#).unwrap();
        let link = app_dir.join("settings.jsonc");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let (changed_tx, changed_rx) = channel::<Vec<u8>>();
        let _watcher = ConfigWatcher::start(
            &link,
            Duration::from_millis(80),
            None,
            move |bytes| {
                let _ = changed_tx.send(bytes.to_vec());
            },
            |_| {},
        )
        .unwrap();

        // Editing the dotfiles target file directly must deliver an event.
        app_paths::fs::atomic_write(&real, br#"{"v": 2}"#).unwrap();
        let got = changed_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(got, br#"{"v": 2}"#);
    }

    #[test]
    fn invalid_path_returns_error() {
        let err = ConfigWatcher::start(
            PathBuf::from("settings.jsonc"),
            DEFAULT_DEBOUNCE,
            None,
            |_| {},
            |_| {},
        );
        assert!(matches!(err, Err(WatchError::InvalidPath(_))));
    }
}
