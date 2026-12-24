//! Boilerplate that the 3pino Tauri apps share.
//!
//! ```ignore
//! use tauri_kit::BuilderExt;
//!
//! tauri::Builder::default()
//!     .with_single_instance()                                   // first: a second launch must not start up
//!     .with_platform("__MYAPP_PLATFORM__", &tauri_kit::platform::PlatformInfo::detect())
//!     .with_updater()                                           // desktop only; no-op on Android
//!     .with_window_state()                                      // desktop only: the main window keeps its size and place
//!     .invoke_handler(tauri::generate_handler![tauri_kit::commands::open_devtools])
//! ```
//!
//! What stays in the app: the plugin dependencies that have permissions (`tauri-plugin-updater`,
//! `tauri-plugin-process`, `tauri-plugin-apk-updater`). `tauri-build` finds a plugin's permissions only
//! through a direct dependency, so the app keeps them in its own `Cargo.toml` (and the config under
//! `plugins.updater` in `tauri.conf.json`).

pub use app_paths;
#[cfg(desktop)]
pub mod config_watch;
pub mod platform;

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Runtime};

/// Commands for `tauri::generate_handler!`. They live in a module because a `#[tauri::command]` in the
/// crate root cannot be `pub`.
pub mod commands {
    /// Opens the developer tools of the calling window (no-op on Android). Works in release builds too
    /// (the `devtools` feature, on by default). The web side calls `invoke('open_devtools')`.
    #[tauri::command]
    pub fn open_devtools(window: tauri::WebviewWindow) {
        #[cfg(all(desktop, feature = "devtools"))]
        window.open_devtools();
        #[cfg(not(all(desktop, feature = "devtools")))]
        let _ = window;
    }
}

/// Brings the main window (label `main`) to the front: shows it, un-minimizes it, focuses it.
/// No-op when there is no such window. Desktop only.
#[cfg(desktop)]
pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Registers the shared plugins on a [`tauri::Builder`]. Each method is a no-op where it does not apply.
pub trait BuilderExt<R: Runtime>: Sized {
    /// Desktop: a second launch does not start a new app; the existing main window comes to the front.
    /// Call this before every other plugin (otherwise the second process starts up anyway).
    fn with_single_instance(self) -> Self {
        #[cfg(desktop)]
        {
            self.with_single_instance_then(|app| show_main_window(app))
        }
        #[cfg(not(desktop))]
        {
            self
        }
    }

    /// Like [`with_single_instance`](Self::with_single_instance), with the app's own reaction to the
    /// second launch (instead of showing the main window). No-op on Android.
    fn with_single_instance_then<F>(self, on_second_launch: F) -> Self
    where
        F: Fn(&AppHandle<R>) + Send + Sync + 'static,
    {
        self.with_single_instance_args(move |app, _args| on_second_launch(app))
    }

    /// Like [`with_single_instance_then`](Self::with_single_instance_then), and the reaction also gets the
    /// command line of the second launch (`args[0]` is the program), e.g. to open the page it asks for.
    /// The callback runs while the second process waits; hand slow or blocking work to another thread.
    /// No-op on Android.
    fn with_single_instance_args<F>(self, on_second_launch: F) -> Self
    where
        F: Fn(&AppHandle<R>, Vec<String>) + Send + Sync + 'static;

    /// Desktop: the updater (checks `latest.json`, verifies the signature with the public key in
    /// `tauri.conf.json`) and the process plugin (relaunch after the swap). No-op on Android; there the
    /// app registers `tauri-plugin-apk-updater` itself.
    fn with_updater(self) -> Self;

    /// Assigns `window.<global_name>` to `info` before the page loads. See [`platform`]
    fn with_platform(self, global_name: &str, info: &impl Serialize) -> Self;

    /// Desktop: the main window (label `main`) comes back with the size, position and maximized state it
    /// had when the app last ended. Other windows (an app that opens more of them) start as they are made.
    /// No-op on Android. See [`window_state`]
    fn with_window_state(self) -> Self;

    /// Desktop: like [`with_window_state`](Self::with_window_state), but persists the state atomically
    /// at an explicit path (e.g. `app_paths.window_state_json()`) instead of `app_config_dir()/.window-state.json`.
    /// Creates missing parent directories on save and never creates `app_config_dir()`. No-op on Android.
    fn with_window_state_at(self, path: impl Into<PathBuf>) -> Self;
}

impl<R: Runtime> BuilderExt<R> for tauri::Builder<R> {
    fn with_single_instance_args<F>(self, on_second_launch: F) -> Self
    where
        F: Fn(&AppHandle<R>, Vec<String>) + Send + Sync + 'static,
    {
        #[cfg(desktop)]
        {
            self.plugin(tauri_plugin_single_instance::init(move |app, args, _cwd| {
                on_second_launch(app, args)
            }))
        }
        #[cfg(not(desktop))]
        {
            let _ = on_second_launch;
            self
        }
    }

    fn with_updater(self) -> Self {
        #[cfg(desktop)]
        {
            self.plugin(tauri_plugin_updater::Builder::new().build())
                .plugin(tauri_plugin_process::init())
        }
        #[cfg(not(desktop))]
        {
            self
        }
    }

    fn with_platform(self, global_name: &str, info: &impl Serialize) -> Self {
        self.plugin(platform::plugin(global_name, info))
    }

    fn with_window_state(self) -> Self {
        #[cfg(desktop)]
        {
            self.plugin(window_state::plugin())
        }
        #[cfg(not(desktop))]
        {
            self
        }
    }

    fn with_window_state_at(self, path: impl Into<PathBuf>) -> Self {
        #[cfg(desktop)]
        {
            self.plugin(window_state::plugin_at(path.into()))
        }
        #[cfg(not(desktop))]
        {
            let _ = path;
            self
        }
    }
}

/// The window state that comes back at the next start (desktop only).
#[cfg(desktop)]
pub mod window_state {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use serde::{Deserialize, Serialize};
    use tauri::{
        plugin::{Builder as PluginBuilder, TauriPlugin},
        Manager, Monitor, PhysicalPosition, PhysicalSize, RunEvent, Runtime, Window, WindowEvent,
    };
    use tauri_plugin_window_state::{Builder, StateFlags};

    /// The label of the window whose state is kept.
    pub const MAIN_WINDOW: &str = "main";

    /// What is kept: size, position and maximized. Not visibility (a tray app hides its window on purpose),
    /// decorations (an app with its own title bar sets them itself) or fullscreen.
    pub const FLAGS: StateFlags = StateFlags::SIZE.union(StateFlags::POSITION).union(StateFlags::MAXIMIZED);

    /// Only [`MAIN_WINDOW`] is kept: the windows an app opens while it runs have labels of their own
    /// (each would add an entry to the state file that no later window uses).
    pub fn tracked(label: &str) -> bool {
        label == MAIN_WINDOW
    }

    /// Default plugin using `tauri-plugin-window-state` (`<app_config_dir>/.window-state.json`).
    /// Existing apps keep the exact same storage path when upgrading `tauri-kit`.
    pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
        Builder::new().with_state_flags(FLAGS).with_filter(tracked).build()
    }

    /// JSON shape compatible with `tauri-plugin-window-state` so migrated files load unchanged.
    #[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct SavedWindowState {
        width: u32,
        height: u32,
        x: i32,
        y: i32,
        prev_x: i32,
        prev_y: i32,
        maximized: bool,
        #[serde(default = "default_true")]
        visible: bool,
        #[serde(default = "default_true")]
        decorated: bool,
        #[serde(default)]
        fullscreen: bool,
    }

    fn default_true() -> bool {
        true
    }

    struct StateCache(Arc<Mutex<HashMap<String, SavedWindowState>>>);
    struct Restoring(Mutex<()>);

    /// Window-state plugin storing atomically at an explicit path (e.g. `<app>/local/window-state.json`).
    ///
    /// Unlike `tauri-plugin-window-state::Builder::with_filename` (which creates `app_config_dir()`
    /// rather than `path.parent()` and writes non-atomically), this wrapper creates `path.parent()`
    /// and writes through `app_paths::fs::atomic_write`.
    pub fn plugin_at<R: Runtime>(path: PathBuf) -> TauriPlugin<R> {
        let save_path = path.clone();
        PluginBuilder::<R>::new("works-window-state")
            .setup(move |app, _api| {
                let cache = load_states(&path);
                app.manage(StateCache(Arc::new(Mutex::new(cache))));
                app.manage(Restoring(Mutex::new(())));
                Ok(())
            })
            .on_window_ready(move |window| {
                let label = window.label().to_owned();
                if !tracked(&label) {
                    return;
                }
                restore_main(&window, &label);
                let cache = Arc::clone(&window.state::<StateCache>().0);
                let win = window.clone();
                window.on_window_event(move |event| match event {
                    WindowEvent::CloseRequested { .. } => {
                        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(state) = guard.get_mut(&label) {
                            update_main(&win, state);
                        }
                    }
                    WindowEvent::Moved(pos)
                        if win.state::<Restoring>().0.try_lock().is_ok()
                            && !win.is_minimized().unwrap_or_default() =>
                    {
                        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(state) = guard.get_mut(&label) {
                            state.prev_x = state.x;
                            state.prev_y = state.y;
                            state.x = pos.x;
                            state.y = pos.y;
                        }
                    }
                    WindowEvent::Resized(size)
                        if win.state::<Restoring>().0.try_lock().is_ok() =>
                    {
                        let is_maximized = if cfg!(target_os = "macos")
                            && (!win.is_decorated().unwrap_or_default()
                                || !win.is_resizable().unwrap_or_default())
                        {
                            false
                        } else {
                            win.is_maximized().unwrap_or_default()
                        };
                        if !win.is_minimized().unwrap_or_default() && !is_maximized {
                            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(state) = guard.get_mut(&label) {
                                #[cfg(target_os = "macos")]
                                let size = restorable_size(&win).unwrap_or(*size);
                                #[cfg(not(target_os = "macos"))]
                                let size = *size;
                                if size.width > 0 && size.height > 0 {
                                    state.width = size.width;
                                    state.height = size.height;
                                }
                            }
                        }
                    }
                    _ => {}
                });
            })
            .on_event(move |app, event| {
                if let RunEvent::Exit = event {
                    let cache = app.state::<StateCache>();
                    let mut guard = cache.0.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                        let entry = guard.entry(MAIN_WINDOW.to_owned()).or_default();
                        update_main(&window.as_ref().window(), entry);
                    }
                    let _ = save_states(&save_path, &guard);
                }
            })
            .build()
    }

    fn load_states(path: &Path) -> HashMap<String, SavedWindowState> {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_states(path: &Path, states: &HashMap<String, SavedWindowState>) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(states)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        app_paths::fs::atomic_write(path, &bytes)
    }

    fn restore_main<R: Runtime>(window: &Window<R>, label: &str) {
        let restoring = window.state::<Restoring>();
        let _guard = restoring.0.lock().unwrap_or_else(|e| e.into_inner());
        let cache = window.state::<StateCache>();
        let mut states = cache.0.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(state) = states.get(label).filter(|s| s != &&SavedWindowState::default()) {
            let pos = if state.maximized {
                PhysicalPosition::new(state.prev_x, state.prev_y)
            } else {
                PhysicalPosition::new(state.x, state.y)
            };
            let size = PhysicalSize::new(state.width, state.height);
            if let Ok(monitors) = window.available_monitors() {
                if monitors.iter().any(|m| monitor_intersects(m, pos, size)) {
                    let _ = window.set_position(pos);
                }
            }
            if state.width > 0 && state.height > 0 {
                let _ = window.set_size(size);
            }
            if state.maximized {
                let _ = window.maximize();
            }
        } else {
            let mut state = SavedWindowState::default();
            if let Ok(size) = restorable_size(window) {
                state.width = size.width;
                state.height = size.height;
            }
            if let Ok(pos) = window.outer_position() {
                state.x = pos.x;
                state.y = pos.y;
            }
            if let Ok(max) = window.is_maximized() {
                state.maximized = max;
            }
            states.insert(label.to_owned(), state);
        }
    }

    fn update_main<R: Runtime>(window: &Window<R>, state: &mut SavedWindowState) {
        let is_maximized = window.is_maximized().unwrap_or_default();
        let is_minimized = window.is_minimized().unwrap_or_default();
        state.maximized = is_maximized;
        if !is_maximized && !is_minimized {
            if let Ok(size) = restorable_size(window) {
                if size.width > 0 && size.height > 0 {
                    state.width = size.width;
                    state.height = size.height;
                }
            }
            if let Ok(pos) = window.outer_position() {
                state.x = pos.x;
                state.y = pos.y;
            }
        }
    }

    fn restorable_size<R: Runtime>(window: &Window<R>) -> tauri::Result<PhysicalSize<u32>> {
        #[cfg(target_os = "macos")]
        {
            let outer = window.outer_size()?;
            let title_bar = window.inner_position()?.y - window.outer_position()?.y;
            Ok(PhysicalSize::new(
                outer.width,
                outer.height.saturating_sub(title_bar.max(0) as u32),
            ))
        }
        #[cfg(not(target_os = "macos"))]
        window.inner_size()
    }

    fn monitor_intersects(
        monitor: &Monitor,
        position: PhysicalPosition<i32>,
        size: PhysicalSize<u32>,
    ) -> bool {
        let PhysicalPosition { x, y } = *monitor.position();
        let PhysicalSize { width, height } = *monitor.size();
        let right = x + width as i32;
        let bottom = y + height as i32;
        [
            (position.x, position.y),
            (position.x + size.width as i32, position.y),
            (position.x, position.y + size.height as i32),
            (
                position.x + size.width as i32,
                position.y + size.height as i32,
            ),
        ]
        .into_iter()
        .any(|(cx, cy)| cx >= x && cx < right && cy >= y && cy < bottom)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_the_main_window_is_tracked() {
            assert!(tracked("main"));
            assert!(!tracked("win-lx3k9a-1"));
            assert!(!tracked(""));
        }

        #[test]
        fn size_position_and_maximized_are_kept_and_nothing_else() {
            assert!(FLAGS.contains(StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED));
            assert!(!FLAGS.intersects(StateFlags::VISIBLE | StateFlags::DECORATIONS | StateFlags::FULLSCREEN));
        }

        #[test]
        fn plugin_at_saves_atomically_and_loads_tauri_plugin_window_state_json() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("local").join("window-state.json");
            let mut map = HashMap::new();
            map.insert(
                MAIN_WINDOW.to_owned(),
                SavedWindowState {
                    width: 1200,
                    height: 800,
                    x: 40,
                    y: 60,
                    prev_x: 40,
                    prev_y: 60,
                    maximized: true,
                    visible: true,
                    decorated: true,
                    fullscreen: false,
                },
            );
            save_states(&path, &map).unwrap();
            assert!(path.exists());
            assert_eq!(load_states(&path), map);
        }
    }
}
