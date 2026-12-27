//! The app's settings in the shared storage, `.3pino-works/<app>/settings.jsonc`, on Android (this does
//! nothing on desktop). The app's own file stays the one in use; the two are brought to the same settings
//! when the app asks. The work is done in Kotlin, so that an app's service can ask without Tauri.
//!
//! Usage in an app: `.plugin(tauri_plugin_shared_settings::init())` (Android only). The app's Android
//! plugins call `dev.threepino.sharedsettings.SharedSettings.sync`, with
//! `implementation(project(":tauri-plugin-shared-settings"))` in their build.gradle.kts. The screen calls
//! `plugin:shared-settings|sync` (permission `shared-settings:default`).
//!
//! The app declares `MANAGE_EXTERNAL_STORAGE` itself; without it, and before Android 11, `sync` does
//! nothing.

use tauri::{
    plugin::{Builder, TauriPlugin},
    Runtime,
};

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::<R>::new("shared-settings")
        .setup(|_app, api| {
            #[cfg(target_os = "android")]
            api.register_android_plugin("dev.threepino.sharedsettings", "SharedSettingsPlugin")?;
            #[cfg(not(target_os = "android"))]
            let _ = api;
            Ok(())
        })
        .build()
}
