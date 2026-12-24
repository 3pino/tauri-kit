//! Desktop config file watcher with parent-directory watching, debouncing, and self-write skip.
//!
//! Watching the parent directory with `RecursiveMode::NonRecursive` ensures editors that save via
//! temp-file + rename (replacing the inode) keep delivering events.
//!
//! On syntax or read errors, the previous valid value is preserved and `on_error` is called.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};

/// Default debounce window for coalescing rapid saves (within the planned 150–300 ms range).
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(200);

/// Tauri event emitted when an external valid change is loaded by [`watch_jsonc_file`].
pub const EVENT_CONFIG_CHANGED: &str = "works-config-changed";

/// Tauri event emitted when reading or parsing fails in [`watch_jsonc_file`].
pub const EVENT_CONFIG_ERROR: &str = "works-config-error";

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
    /// Target path has no parent directory or file name.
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
    Stop,
}

/// Watches a single config file by watching its parent directory.
///
/// Dropping this handle stops the watcher and joins its debounce thread.
pub struct ConfigWatcher {
    last_bytes: Arc<Mutex<Option<Vec<u8>>>>,
    watcher: Option<RecommendedWatcher>,
    stop_tx: mpsc::Sender<Signal>,
    worker: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `target` with `debounce`.
    ///
    /// - `initial_bytes` seeds self-write / duplicate-event deduplication (pass the bytes already
    ///   loaded at startup, or `None` if the file did not exist yet).
    /// - `on_change` runs on the watcher thread when the file contents change externally.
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
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| WatchError::InvalidPath(target.clone()))?
            .to_path_buf();
        let file_name = target
            .file_name()
            .ok_or_else(|| WatchError::InvalidPath(target.clone()))?
            .to_os_string();

        let (tx, rx) = mpsc::channel::<Signal>();
        let notify_tx = tx.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                if !matches!(event.kind, EventKind::Access(_))
                    && event
                        .paths
                        .iter()
                        .any(|p| p.file_name() == Some(file_name.as_os_str()))
                {
                    let _ = notify_tx.send(Signal::Changed);
                }
            }
        })?;
        watcher.watch(&parent, RecursiveMode::NonRecursive)?;

        let last_bytes = Arc::new(Mutex::new(initial_bytes));
        let worker_bytes = Arc::clone(&last_bytes);
        let worker = thread::spawn(move || {
            run_debounce_loop(&target, debounce, &rx, &worker_bytes, &on_change, &on_error);
        });

        Ok(Self {
            last_bytes,
            watcher: Some(watcher),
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
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(Signal::Stop);
        drop(self.watcher.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run_debounce_loop<F, E>(
    target: &Path,
    debounce: Duration,
    rx: &mpsc::Receiver<Signal>,
    last_bytes: &Mutex<Option<Vec<u8>>>,
    on_change: &F,
    on_error: &E,
) where
    F: Fn(&[u8]),
    E: Fn(String),
{
    loop {
        match rx.recv() {
            Ok(Signal::Changed) => {
                // Coalesce bursts of events within `debounce`.
                loop {
                    match rx.recv_timeout(debounce) {
                        Ok(Signal::Changed) => continue,
                        Ok(Signal::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
                match std::fs::read(target) {
                    Ok(bytes) => {
                        let mut guard = last_bytes.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.as_deref() == Some(bytes.as_slice()) {
                            continue;
                        }
                        *guard = Some(bytes.clone());
                        drop(guard);
                        on_change(&bytes);
                    }
                    Err(err) => {
                        on_error(err.to_string());
                    }
                }
            }
            Ok(Signal::Stop) | Err(mpsc::RecvError) => return,
        }
    }
}

/// Watches a JSONC file and emits [`EVENT_CONFIG_CHANGED`] or [`EVENT_CONFIG_ERROR`] to Tauri.
///
/// Invalid edits emit [`EVENT_CONFIG_ERROR`] without replacing `last_valid` (or changing any state
/// in the webview). Duplicate events matching the initial content or [`ConfigWatcher::record_self_write`]
/// are ignored.
pub fn watch_jsonc_file<R, T>(
    app: AppHandle<R>,
    path: PathBuf,
    debounce: Duration,
) -> Result<ConfigWatcher, WatchError>
where
    R: Runtime,
    T: DeserializeOwned + Serialize + Clone + Send + 'static,
{
    let initial_bytes = std::fs::read(&path).ok();
    let path_str = path.display().to_string();
    let change_app = app.clone();
    let change_path = path_str.clone();
    let parse_err_app = app.clone();
    let parse_err_path = path_str.clone();
    let error_app = app;
    let error_path = path_str;
    let revision = std::sync::atomic::AtomicU64::new(0);

    ConfigWatcher::start(
        path,
        debounce,
        initial_bytes,
        move |bytes| match app_paths::jsonc::parse::<T>(bytes) {
            Ok(value) => {
                let next_rev = revision.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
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
            Some(br#"{"count": 1}"#.to_vec()),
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
