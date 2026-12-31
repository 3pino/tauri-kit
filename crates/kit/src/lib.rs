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
//!     .with_window_drag_fix()                                   // Windows only: own title bars stay draggable
//!     .with_session_end()                                       // Windows only: no process starts during a sign-out
//!     .invoke_handler(tauri::generate_handler![tauri_kit::commands::open_devtools])
//! ```
//!
//! What stays in the app: the plugin dependencies that have permissions (`tauri-plugin-updater`,
//! `tauri-plugin-process`, `tauri-plugin-apk-updater`). `tauri-build` finds a plugin's permissions only
//! through a direct dependency, so the app keeps them in its own `Cargo.toml` (and the config under
//! `plugins.updater` in `tauri.conf.json`).

pub use app_paths;
#[cfg(windows)]
mod alt_menu;
#[cfg(desktop)]
pub mod config_watch;
pub mod launcher_badge;
pub mod platform;
pub mod session_end;
#[cfg(any(windows, test))]
mod shell_notify;
#[cfg(windows)]
mod window_drag;
#[cfg(desktop)]
mod window_keep;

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
    ///
    /// On Windows, this and its variants also keep Alt and F10 alone from entering the window menu, which left
    /// the page white when a window was brought to the front; see `alt_menu.rs`.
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
    ///
    /// On Windows, the app also tells the shell to read icons again when it first starts as a new version, so
    /// that the taskbar and shortcuts do not keep the old icon; see `shell_notify.rs`.
    fn with_updater(self) -> Self;

    /// Assigns `window.<global_name>` to `info` before the page loads. See [`platform`]
    fn with_platform(self, global_name: &str, info: &impl Serialize) -> Self;

    /// Desktop: the main window (label `main`) comes back with the size, position and maximized state it
    /// last had. They are written once the window stops changing, when it is asked to close and when the app
    /// ends (see `window_keep.rs`). Other windows (an app that opens more of them) start as they are made.
    /// No-op on Android. See [`window_state`]
    fn with_window_state(self) -> Self;

    /// Desktop: like [`with_window_state`](Self::with_window_state), but saves to an explicit
    /// absolute path (e.g. `app_paths.window_state_json()`) instead of
    /// `app_config_dir()/.window-state.json`. Ensures `path.parent()` exists first.
    ///
    /// Note: `tauri-plugin-window-state` may still create an empty `app_config_dir()`. No-op on Android.
    fn with_window_state_at(self, path: impl Into<PathBuf>) -> Self;

    /// Windows: a quick click or tap on a drag region (`data-tauri-drag-region`, `startDragging`) no longer
    /// stops later drags of that window ([tauri-apps/tao#1470](https://github.com/tauri-apps/tao/issues/1470), in
    /// tao 0.37.3 and later, 0.38 included). No-op elsewhere. For every Tauri 2 app that draws its own title bar,
    /// until a tao with the fix ([tauri-apps/tao#1472](https://github.com/tauri-apps/tao/pull/1472)) is used; see
    /// `window_drag.rs`.
    fn with_window_drag_fix(self) -> Self;

    /// Windows: watches for the end of the session (sign-out, shutdown, restart), after which the helpers of
    /// [`session_end`] start no process, and sets the error mode that children inherit (see
    /// [`session_end::watch`]). No-op elsewhere. For an app that starts processes on its own.
    fn with_session_end(self) -> Self;
}

impl<R: Runtime> BuilderExt<R> for tauri::Builder<R> {
    fn with_single_instance_args<F>(self, on_second_launch: F) -> Self
    where
        F: Fn(&AppHandle<R>, Vec<String>) + Send + Sync + 'static,
    {
        #[cfg(desktop)]
        {
            let builder = self.plugin(tauri_plugin_single_instance::init(move |app, args, _cwd| {
                on_second_launch(app, args)
            }));
            // Bringing a window to the front is what presses Alt (tao)
            #[cfg(windows)]
            let builder = builder.plugin(alt_menu::plugin());
            builder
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
            let builder = self
                .plugin(tauri_plugin_updater::Builder::new().build())
                .plugin(tauri_plugin_process::init());
            #[cfg(windows)]
            let builder = builder.plugin(shell_notify::plugin());
            builder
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
            self.plugin(window_state::plugin()).plugin(window_keep::plugin())
        }
        #[cfg(not(desktop))]
        {
            self
        }
    }

    fn with_window_state_at(self, path: impl Into<PathBuf>) -> Self {
        #[cfg(desktop)]
        {
            self.plugin(window_state::plugin_at(path.into())).plugin(window_keep::plugin())
        }
        #[cfg(not(desktop))]
        {
            let _ = path;
            self
        }
    }

    fn with_window_drag_fix(self) -> Self {
        #[cfg(windows)]
        {
            self.plugin(window_drag::plugin())
        }
        #[cfg(not(windows))]
        {
            self
        }
    }

    fn with_session_end(self) -> Self {
        #[cfg(windows)]
        {
            self.plugin(
                tauri::plugin::Builder::<R>::new("session-end")
                    // On the main thread, which runs the message loop
                    .setup(|_app, _api| {
                        session_end::watch();
                        Ok(())
                    })
                    .build(),
            )
        }
        #[cfg(not(windows))]
        {
            self
        }
    }
}

/// The window state that comes back at the next start (desktop only).
#[cfg(desktop)]
pub mod window_state {
    use std::path::PathBuf;

    use tauri::{plugin::TauriPlugin, Runtime};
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
    /// Existing apps keep the exact same storage path when upgrading `tauri-kit`. On its own it writes only when
    /// the app ends; [`BuilderExt::with_window_state`](super::BuilderExt::with_window_state) also writes while
    /// the app runs.
    pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
        Builder::new().with_state_flags(FLAGS).with_filter(tracked).build()
    }

    fn prepare_state_path(path: &std::path::Path) -> String {
        assert!(
            path.is_absolute(),
            "window-state path must be absolute: {}",
            path.display()
        );
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = app_paths::fs::ensure_dir(parent);
        }
        path.to_str()
            .expect("window-state path must be valid UTF-8")
            .to_owned()
    }

    /// Window-state plugin storing state at an explicit absolute path (e.g. `<app>/local/window-state.json`).
    ///
    /// Ensures `path.parent()` exists before delegating to `tauri-plugin-window-state`'s
    /// `with_filename`. Note: `tauri-plugin-window-state` may still create an empty `app_config_dir()`. Like
    /// [`plugin`], it writes only when the app ends without
    /// [`BuilderExt::with_window_state_at`](super::BuilderExt::with_window_state_at).
    pub fn plugin_at<R: Runtime>(path: PathBuf) -> TauriPlugin<R> {
        let filename = prepare_state_path(&path);
        Builder::new()
            .with_state_flags(FLAGS)
            .with_filter(tracked)
            .with_filename(filename)
            .build()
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
        fn plugin_at_creates_parent_dir_for_absolute_path() {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("local").join("window-state.json");
            let prepared = prepare_state_path(&target);
            assert_eq!(prepared, target.to_str().unwrap());
            assert!(target.parent().unwrap().is_dir());
        }
    }
}
