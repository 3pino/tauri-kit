//! Commands with the shell's rights (the same as `adb shell`) through Shizuku on Android, and the app's
//! Android settings (battery optimization, notifications, accessibility and so on) checked and fixed with
//! them. Commands are not handled in Rust; they go straight to the Kotlin plugin (this does nothing on
//! desktop).
//!
//! Usage in an app: `.plugin(tauri_plugin_shizuku::init())` (Android only) and the permission
//! `shizuku:default`. The web side is `@3pino/app-kit-web/android`.
//!
//! The app's own Android plugins can use the Kotlin side too (`dev.threepino.shizuku.ShizukuShell` and
//! `SettingChecks`), with `implementation(project(":tauri-plugin-shizuku"))` in their build.gradle.kts.

use tauri::{
    plugin::{Builder, TauriPlugin},
    Runtime,
};

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::<R>::new("shizuku")
        .setup(|_app, api| {
            #[cfg(target_os = "android")]
            api.register_android_plugin("dev.threepino.shizuku", "ShizukuPlugin")?;
            #[cfg(not(target_os = "android"))]
            let _ = api;
            Ok(())
        })
        .build()
}
