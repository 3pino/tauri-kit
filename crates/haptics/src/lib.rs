//! Short vibrations (touch feedback) on Android. Commands are not handled in Rust; they go straight to
//! the Kotlin plugin (this does nothing on desktop).
//!
//! Why native: the WebView's `navigator.vibrate` is refused while a finger is down (there is no user
//! activation), so a long-press cue cannot use it. The plugin also switches the WebView's own haptic
//! feedback (long press and so on) with the same decision.
//!
//! A vibration is allowed only when all of these hold (anything unknown counts as "no"):
//! the app's setting is on, the ringer is not silent, Do Not Disturb allows everything.
//! The device's own "touch vibration" setting is not read; the app's setting decides.
//!
//! Usage in an app: `.plugin(tauri_plugin_haptics::init())` (Android only) and the permission
//! `haptics:default`. The web side is `@3pino/app-kit-web/core/haptics`.
//!
//! Commands (`plugin:haptics|…`): `vibrate` `{ ms, enabled? }` and `set_enabled` `{ enabled }`.

use tauri::{
    plugin::{Builder, TauriPlugin},
    Runtime,
};

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::<R>::new("haptics")
        .setup(|_app, api| {
            #[cfg(target_os = "android")]
            api.register_android_plugin("dev.threepino.haptics", "HapticsPlugin")?;
            #[cfg(not(target_os = "android"))]
            let _ = api;
            Ok(())
        })
        .build()
}
