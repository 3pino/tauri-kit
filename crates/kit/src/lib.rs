//! Boilerplate that the 3pino Tauri apps share.
//!
//! ```ignore
//! use tauri_kit::BuilderExt;
//!
//! tauri::Builder::default()
//!     .with_single_instance()                                   // first: a second launch must not start up
//!     .with_platform("__MYAPP_PLATFORM__", &tauri_kit::platform::PlatformInfo::detect())
//!     .with_updater()                                           // desktop only; no-op on Android
//!     .invoke_handler(tauri::generate_handler![tauri_kit::commands::open_devtools])
//! ```
//!
//! What stays in the app: the plugin dependencies that have permissions (`tauri-plugin-updater`,
//! `tauri-plugin-process`, `tauri-plugin-apk-updater`). `tauri-build` finds a plugin's permissions only
//! through a direct dependency, so the app keeps them in its own `Cargo.toml` (and the config under
//! `plugins.updater` in `tauri.conf.json`).

pub mod platform;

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
}
