//! The plugin's state, and the Rust API of the app (the same on every target).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Manager, Runtime};

use crate::hooks::WindowHooks;
use crate::logging::Log;
use crate::protocol::WorkKind;
use crate::restore::{RestoredWindow, Saved, Store};
use crate::work::Works;

type SaveHook<R> = Arc<dyn Fn(&AppHandle<R>) -> Result<Saved, String> + Send + Sync>;
type InterruptHook<R> = Arc<dyn Fn(&AppHandle<R>) -> Result<(), String> + Send + Sync>;

pub(crate) struct Shared<R: Runtime> {
    pub(crate) app: AppHandle<R>,
    pub(crate) app_id: String,
    /// The executable the process was started from
    pub(crate) exe: PathBuf,
    pub(crate) works: Arc<Works>,
    pub(crate) store: Store,
    pub(crate) log: Log,
    pub(crate) hooks: WindowHooks,
    pub(crate) save_hooks: Mutex<BTreeMap<String, SaveHook<R>>>,
    pub(crate) interrupt_hooks: Mutex<Vec<InterruptHook<R>>>,
    /// Restarting by itself waits while this is not 0
    pub(crate) holds: Arc<AtomicUsize>,
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) desktop: crate::desktop::Desktop,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn since_epoch() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub(crate) fn now_ms() -> u64 {
    u64::try_from(since_epoch().as_millis()).unwrap_or(u64::MAX)
}

/// `<app>/local/update-restart.json`; `None` (nothing is restored) without a data folder or on Android.
fn restore_file(app_id: &str) -> Option<PathBuf> {
    if cfg!(target_os = "android") {
        return None;
    }
    match app_paths::WorksHome::resolve().and_then(|home| home.app(app_id)) {
        Ok(paths) => Some(paths.local_dir().join("update-restart.json")),
        Err(e) => {
            eprintln!("update restart: nothing is restored: {e}");
            None
        }
    }
}

impl<R: Runtime> Shared<R> {
    pub(crate) fn new(app: AppHandle<R>, app_id: String) -> Self {
        let store = Store::load(restore_file(&app_id), now_ms());
        let instance = format!("{:x}-{:x}", std::process::id(), since_epoch().as_nanos());
        Self {
            app,
            log: Log::of_app(&app_id),
            app_id,
            exe: std::env::current_exe().unwrap_or_default(),
            works: Arc::new(Works::new(instance)),
            store,
            hooks: WindowHooks::default(),
            save_hooks: Mutex::default(),
            interrupt_hooks: Mutex::default(),
            holds: Arc::default(),
            #[cfg(any(windows, target_os = "linux"))]
            desktop: crate::desktop::Desktop::new(),
        }
    }

    /// Forgets what a window registered (it closed or reloaded).
    pub(crate) fn forget_window(&self, label: &str) {
        self.works.clear_window(label);
        self.hooks.clear(label);
    }
}

/// The plugin in a running app: `app.update_restart()`.
pub struct UpdateRestart<R: Runtime>(pub(crate) Arc<Shared<R>>);

impl<R: Runtime> Clone for UpdateRestart<R> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

pub trait UpdateRestartExt<R: Runtime> {
    /// Panics if the plugin is not registered.
    fn update_restart(&self) -> UpdateRestart<R>;
}

impl<R: Runtime, T: Manager<R>> UpdateRestartExt<R> for T {
    fn update_restart(&self) -> UpdateRestart<R> {
        self.state::<UpdateRestart<R>>().inner().clone()
    }
}

/// Work in progress until dropped.
#[must_use = "the work ends when this is dropped"]
pub struct WorkGuard {
    works: Arc<Works>,
    number: u64,
    kind: WorkKind,
}

impl Drop for WorkGuard {
    fn drop(&mut self) {
        self.works.finish(self.number, self.kind);
    }
}

/// The app does not restart by itself while this lives.
#[must_use = "restarting is held until this is dropped"]
pub struct RestartHold(Arc<AtomicUsize>);

impl RestartHold {
    pub(crate) fn new(holds: Arc<AtomicUsize>) -> Self {
        holds.fetch_add(1, Ordering::SeqCst);
        Self(holds)
    }
}

impl Drop for RestartHold {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl<R: Runtime> UpdateRestart<R> {
    /// Registers work that quitting would interrupt, until the guard is dropped.
    pub fn begin(&self, kind: WorkKind) -> WorkGuard {
        let works = self.0.works.clone();
        let number = works.start(kind);
        WorkGuard {
            works,
            number,
            kind,
        }
    }

    /// Saves before the app quits, on a thread of its own (5 seconds at most). What it returns under `name` comes back
    /// from [`take`](Self::take) after the restart.
    pub fn on_save(
        &self,
        name: impl Into<String>,
        hook: impl Fn(&AppHandle<R>) -> Result<Saved, String> + Send + Sync + 'static,
    ) {
        lock(&self.0.save_hooks).insert(name.into(), Arc::new(hook));
    }

    /// Interrupts work before the app quits, after saving: ends calls, cancels copies and removes their temporary files.
    /// Runs on a thread of its own (10 seconds at most).
    pub fn on_interrupt(
        &self,
        hook: impl Fn(&AppHandle<R>) -> Result<(), String> + Send + Sync + 'static,
    ) {
        lock(&self.0.interrupt_hooks).push(Arc::new(hook));
    }

    /// What `on_save(name)` returned before the restart. Each value comes back once.
    pub fn take(&self, name: &str) -> Saved {
        self.0.store.take_rust(name)
    }

    /// The windows that were open when the app quit, if this start brings them back: then do not show a window that was
    /// hidden, or open what the command line names.
    pub fn restored(&self) -> Option<Vec<RestoredWindow>> {
        self.0.store.launch().map(<[_]>::to_vec)
    }

    /// Linux: keeps the app from restarting by itself after its executable is replaced, while the guard lives (an app
    /// that installs packages takes it until everything is done).
    pub fn hold_restart(&self) -> RestartHold {
        RestartHold::new(self.0.holds.clone())
    }
}
