//! Quits a desktop app for an update and brings it back as it was: a confirmation only when work is in progress, saving
//! and interrupting before quitting, restoring afterwards. Pinohub asks running apps with [`client`]; the app's own
//! update button uses the commands.
//!
//! On Android nothing quits the app: it saves and interrupts, and the install replaces it. Pinohub asks through the
//! content provider of the Android library (`android/`), whose Kotlin also answers the webview's `status` and
//! `prepare`.
//!
//! ```ignore
//! // after the single-instance and window-state plugins
//! let builder = builder.plugin(tauri_plugin_update_restart::init("disnans"));
//! ```
//!
//! Add `update-restart:default` to `src-tauri/capabilities/*.json`.

// Other targets keep the Rust API without the endpoint and restarting
#![cfg_attr(
    not(any(windows, target_os = "linux")),
    allow(dead_code, unused_imports)
)]

#[cfg(any(target_os = "android", all(test, target_os = "linux")))]
mod android;
#[cfg(any(windows, target_os = "linux"))]
pub mod client;
mod commands;
#[cfg(target_os = "linux")]
mod deb;
#[cfg(any(windows, target_os = "linux"))]
mod desktop;
mod hooks;
mod logging;
mod protocol;
#[cfg(target_os = "linux")]
mod replaced;
mod restore;
#[cfg(any(windows, target_os = "linux"))]
mod server;
mod state;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod virtual_desktop;
mod work;

use std::sync::Arc;

use tauri::plugin::{Builder, TauriPlugin};
use tauri::webview::PageLoadEvent;
use tauri::{Manager, RunEvent, Runtime, WindowEvent};

#[cfg(not(target_os = "android"))]
use logging::Log;

#[cfg(any(windows, target_os = "linux"))]
pub use desktop::{InstallOutcome, RestartOutcome};
#[cfg(any(windows, target_os = "linux"))]
pub use hooks::SaveError;
#[cfg(any(windows, target_os = "linux"))]
pub use protocol::PrepareOutcome;
pub use protocol::{Status, Work, WorkKind};
pub use restore::{RestoredWindow, Saved};
pub use state::{RestartHold, UpdateRestart, UpdateRestartExt, WorkGuard};

use state::Shared;

/// The plugin of the app `app_id` (lowercase, as in its data folder `~/.3pino-works/<app_id>`). Register it after the
/// single-instance and window-state plugins.
pub fn init<R: Runtime>(app_id: impl Into<String>) -> TauriPlugin<R> {
    let app_id = app_id.into();
    let builder = Builder::<R>::new("update-restart");
    #[cfg(any(windows, target_os = "linux"))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        commands::set_work,
        commands::set_keep,
        commands::set_hooks,
        commands::set_snapshot,
        commands::ack_hook,
        commands::finish_hook,
        commands::desktop::status,
        commands::desktop::prepare,
        commands::desktop::abort,
        commands::desktop::restart,
        commands::desktop::download_deb,
        commands::desktop::install_deb,
    ]);
    #[cfg(not(any(windows, target_os = "linux")))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        commands::set_work,
        commands::set_keep,
        commands::set_hooks,
        commands::set_snapshot,
        commands::ack_hook,
        commands::finish_hook,
    ]);
    #[cfg(any(windows, target_os = "linux", target_os = "android"))]
    let builder = builder.on_window_ready(|window| {
        if let Some(update) = window.try_state::<UpdateRestart<R>>() {
            update.0.restore_window(&window);
        }
    });
    builder
        .setup(move |app, _api| {
            #[cfg(not(target_os = "android"))]
            let (restore_file, log) = (state::restore_file(&app_id), Log::of_app(&app_id));
            #[cfg(target_os = "android")]
            let (restore_file, log) = android::register(&_api, &app_id)?;
            let shared = Arc::new(Shared::new(app.clone(), app_id, restore_file, log));
            app.manage(UpdateRestart(shared.clone()));
            #[cfg(any(windows, target_os = "linux"))]
            shared.start();
            #[cfg(target_os = "android")]
            android::attach(shared);
            Ok(())
        })
        .on_page_load(|webview, payload| {
            let Some(update) = webview.try_state::<UpdateRestart<R>>() else {
                return;
            };
            // The new page registers its own work and hooks
            if payload.event() == PageLoadEvent::Started {
                update.0.forget_window(webview.label());
            }
            #[cfg(windows)]
            if payload.event() == PageLoadEvent::Finished {
                update.0.page_loaded(webview.label());
            }
        })
        .on_event(|app, event| {
            let Some(update) = app.try_state::<UpdateRestart<R>>() else {
                return;
            };
            match event {
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::Destroyed,
                    ..
                } => {
                    update.0.forget_window(label);
                    #[cfg(any(windows, target_os = "linux"))]
                    update.0.window_destroyed(label);
                }
                #[cfg(target_os = "linux")]
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::Focused(focused),
                    ..
                } => update.0.window_changed(label, *focused),
                #[cfg(target_os = "linux")]
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::Moved(_),
                    ..
                } => update.0.window_changed(label, false),
                #[cfg(target_os = "linux")]
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::Resized(size),
                    ..
                } => {
                    update.0.window_changed(label, false);
                    update.0.window_resized(label, *size);
                }
                RunEvent::Ready => {
                    update.0.store.started();
                    #[cfg(any(windows, target_os = "linux"))]
                    update.0.clone().expire_startup_only_later();
                }
                #[cfg(any(windows, target_os = "linux"))]
                RunEvent::Exit => update.0.stop(),
                _ => {}
            }
        })
        .build()
}
