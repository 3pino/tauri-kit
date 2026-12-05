//! The facts about the device (OS, desktop or Android), handed to the WebView.
//!
//! The value is assigned to a global (`window.<global_name>`) before the page loads (`js_init_script`).
//! `@3pino/app-kit-web/core/platform` reads it (`configurePlatform({ globalName })` tells it the name;
//! the default name is `__APP_PLATFORM__`). The facts come from `cfg!`, never from the user agent.
//! The shape is the web side's `InjectedPlatform`: `os`, `desktop`, `android`, `capabilities`.

use serde::Serialize;

/// The global name `@3pino/app-kit-web` reads when `configurePlatform` is not called
pub const DEFAULT_GLOBAL_NAME: &str = "__APP_PLATFORM__";

/// The facts about this build. Apps with more to say (a per-app policy) can use their own type that
/// serializes to the same fields plus extras; only `capabilities` is meant for app-specific data.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlatformInfo {
    /// "windows" | "linux" | "android" | "other"
    pub os: &'static str,
    pub desktop: bool,
    pub android: bool,
    /// Per-app policy (what the app may do on this device). `None` when the app has none
    pub capabilities: Option<serde_json::Value>,
}

impl PlatformInfo {
    /// The facts about this build, without any per-app policy
    pub fn detect() -> Self {
        Self::detect_with(None)
    }

    /// The facts about this build, with the app's own policy
    pub fn detect_with(capabilities: Option<serde_json::Value>) -> Self {
        let os = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "android") {
            "android"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else {
            "other"
        };
        Self {
            os,
            desktop: cfg!(desktop),
            android: cfg!(target_os = "android"),
            capabilities,
        }
    }
}

/// Whether `name` can be used as `window.<name>` (a plain JavaScript identifier)
pub fn is_valid_global_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// The line that runs before the main frame loads. A value that cannot be serialized becomes `null`
/// (the web side then guesses from the user agent).
///
/// # Panics
/// If `global_name` is not a plain identifier. The name is a constant in the app, so this is a bug there.
pub fn init_script(global_name: &str, info: &impl Serialize) -> String {
    assert!(
        is_valid_global_name(global_name),
        "invalid platform global name: {global_name:?}"
    );
    let json = serde_json::to_string(info).unwrap_or_else(|_| "null".to_owned());
    format!("window.{global_name} = {json};")
}

/// A plugin that only assigns the global (no commands, no permissions needed)
///
/// # Panics
/// If `global_name` is not a plain identifier (see [`init_script`]).
pub fn plugin<R: tauri::Runtime>(
    global_name: &str,
    info: &impl Serialize,
) -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::<R>::new("tauri-kit-platform")
        .js_init_script(init_script(global_name, info))
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_name_matches_the_build_target() {
        #[cfg(target_os = "windows")]
        assert_eq!(PlatformInfo::detect().os, "windows");
        #[cfg(target_os = "linux")]
        assert_eq!(PlatformInfo::detect().os, "linux");
        #[cfg(target_os = "android")]
        assert_eq!(PlatformInfo::detect().os, "android");
    }

    #[test]
    fn desktop_and_android_are_exclusive() {
        let i = PlatformInfo::detect();
        assert!(!(i.desktop && i.android), "{i:?}");
        if i.android {
            assert_eq!(i.os, "android");
        }
    }

    /// The shape the web side (`injectedPlatform`) reads
    #[test]
    fn script_assigns_the_global_the_app_kit_reads() {
        let script = init_script(DEFAULT_GLOBAL_NAME, &PlatformInfo::detect());
        let json = script
            .strip_prefix("window.__APP_PLATFORM__ = ")
            .and_then(|s| s.strip_suffix(';'))
            .expect("name and shape");
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert!(v["os"].is_string());
        assert!(v["desktop"].is_boolean());
        assert!(v["android"].is_boolean());
        assert!(v["capabilities"].is_null());
    }

    #[test]
    fn capabilities_are_passed_through() {
        let info = PlatformInfo::detect_with(Some(serde_json::json!({ "updater": "desktop" })));
        let script = init_script("__MYAPP_PLATFORM__", &info);
        assert!(script.starts_with("window.__MYAPP_PLATFORM__ = {"), "{script}");
        assert!(script.contains(r#""capabilities":{"updater":"desktop"}"#), "{script}");
    }

    /// An app's own type works too, as long as it serializes
    #[test]
    fn any_serializable_value_is_accepted() {
        #[derive(Serialize)]
        struct Mine {
            os: &'static str,
            surface: &'static str,
        }
        let script = init_script("__X", &Mine { os: "linux", surface: "tauri" });
        assert_eq!(script, r#"window.__X = {"os":"linux","surface":"tauri"};"#);
    }

    #[test]
    fn global_names_must_be_plain_identifiers() {
        for ok in ["__APP_PLATFORM__", "$x", "a1", "_"] {
            assert!(is_valid_global_name(ok), "{ok}");
        }
        for bad in ["", "1a", "a b", "a.b", "a;b", "a-b", "a=1;alert(1)//", "あ"] {
            assert!(!is_valid_global_name(bad), "{bad}");
        }
    }

    #[test]
    #[should_panic(expected = "invalid platform global name")]
    fn an_invalid_name_is_refused_before_it_reaches_a_script() {
        let _ = init_script("x; alert(1)", &PlatformInfo::detect());
    }
}
