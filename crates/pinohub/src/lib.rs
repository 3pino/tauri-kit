//! The link between an app and pinohub (3pino Works): pinohub keeps the address of 3pino Works
//! Server and hands the apps their messages. The app has no server settings of its own.
//!
//! - **The server** (`plugin:pinohub|server`): the address, the login on it and the connection state.
//!   Android asks pinohub's content provider (Kotlin, see `android/`); a PC reads pinohub's config file
//!   ([`config`]). An app's code does not care which: it gets a [`Server`].
//! - **Messages** (Android): pinohub's broadcast reaches the library's `PushReceiver`, which calls the
//!   app's `PinohubHandler` (named in the manifest). See the README. On a PC, a running app connects to
//!   pinohub with [`handoff::connect`] (a local socket or pipe), which also sends the app's `up`.
//! - `plugin:pinohub|open` opens pinohub (or its download page); `plugin:pinohub|setup` `{ server }`
//!   hands pinohub an address the app used to keep (pinohub asks the user before using it). Android only.
//!
//! Usage in an app: `.plugin(tauri_plugin_pinohub::init())` and the permission `pinohub:default`.
//! A PC app that only needs the address (no webview command) can call [`config::server_url`] directly.

pub mod config;
#[cfg(any(windows, target_os = "linux"))]
pub mod handoff;

use serde::{Deserialize, Serialize};
use tauri::{
    plugin::{Builder, TauriPlugin},
    AppHandle, Runtime,
};

/// The version of the interface this plugin speaks (pinohub's `Link.VERSION`).
pub const INTERFACE_VERSION: u32 = 1;

/// What pinohub says about the server. The same fields as the Kotlin side (`Server`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    /// pinohub is there (Android: the genuine app is installed; a PC: its config file was read).
    pub installed: bool,
    /// pinohub refused the question (the app is not one of the 3pino Works apps it knows).
    #[serde(default)]
    pub denied: bool,
    /// The interface version pinohub speaks (0: unknown).
    #[serde(default)]
    pub v: u32,
    /// `http://host:8100`; empty when no server is set.
    #[serde(default)]
    pub url: String,
    /// Who we are on the server (empty until connected).
    #[serde(default)]
    pub login: String,
    /// `connected`, `connecting`, `off`; `unknown` when pinohub does not tell (a PC).
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub error: String,
}

impl Server {
    /// pinohub is not there.
    pub fn absent() -> Self {
        Self { installed: false, denied: false, v: 0, url: String::new(), login: String::new(), state: "off".into(), error: String::new() }
    }

    /// What a PC knows from the config file alone.
    pub fn from_config(url: Option<String>) -> Self {
        match url {
            Some(url) => Self { installed: true, v: INTERFACE_VERSION, url, state: "unknown".into(), ..Self::absent() },
            None => Self::absent(),
        }
    }
}

#[derive(Serialize)]
struct SetupArgs {
    server: String,
}

#[cfg(target_os = "android")]
mod platform {
    use super::{Server, SetupArgs};
    use tauri::{plugin::PluginHandle, AppHandle, Manager, Runtime};

    pub struct Android<R: Runtime>(pub PluginHandle<R>);

    pub fn server<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
        app.state::<Android<R>>().0.run_mobile_plugin("server", ()).map_err(|e| e.to_string())
    }

    pub fn open<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
        app.state::<Android<R>>().0.run_mobile_plugin("open", ()).map_err(|e| e.to_string())
    }

    pub fn setup<R: Runtime>(app: &AppHandle<R>, server: String) -> Result<(), String> {
        app.state::<Android<R>>().0.run_mobile_plugin("setup", SetupArgs { server }).map_err(|e| e.to_string())
    }
}

#[cfg(not(target_os = "android"))]
mod platform {
    use super::{Server, SetupArgs};
    use tauri::{AppHandle, Runtime};

    pub fn server<R: Runtime>(_app: &AppHandle<R>) -> Result<Server, String> {
        Ok(Server::from_config(crate::config::server_url()))
    }

    pub fn open<R: Runtime>(_app: &AppHandle<R>) -> Result<(), String> {
        Err("opening pinohub is Android only".into())
    }

    pub fn setup<R: Runtime>(_app: &AppHandle<R>, server: String) -> Result<(), String> {
        let _ = SetupArgs { server };
        Err("handing an address to pinohub is Android only".into())
    }
}

/// Returns the server information from pinohub (Android: content provider via Kotlin;
/// PC: pinohub's config file). Usable from Rust commands and plugins such as `tauri-plugin-diag`.
pub fn get_server<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
    platform::server(app)
}

#[tauri::command]
async fn server<R: Runtime>(app: AppHandle<R>) -> Result<Server, String> {
    platform::server(&app)
}

#[tauri::command]
async fn open<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    platform::open(&app)
}

#[tauri::command]
async fn setup<R: Runtime>(app: AppHandle<R>, server: String) -> Result<(), String> {
    platform::setup(&app, server)
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::<R>::new("pinohub")
        .invoke_handler(tauri::generate_handler![server, open, setup])
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                use tauri::Manager;
                let handle = api.register_android_plugin("dev.threepino.pinohub", "PinohubPlugin")?;
                app.manage(platform::Android(handle));
            }
            #[cfg(not(target_os = "android"))]
            let _ = (app, api);
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pc_without_a_config_has_no_pinohub() {
        assert_eq!(Server::from_config(None), Server::absent());
        assert!(!Server::absent().installed);
    }

    #[test]
    fn a_pc_with_a_config_knows_only_the_address() {
        let s = Server::from_config(Some("http://100.64.0.1:8100".into()));
        assert!(s.installed);
        assert_eq!(s.url, "http://100.64.0.1:8100");
        assert_eq!(s.state, "unknown");
        assert_eq!(s.v, INTERFACE_VERSION);
    }

    #[test]
    fn the_android_answer_deserializes() {
        let s: Server = serde_json::from_str(
            r#"{"installed":true,"v":1,"url":"http://s:8100","login":"a@github","state":"connected","error":""}"#,
        )
        .unwrap();
        assert!(s.installed && !s.denied);
        assert_eq!(s.login, "a@github");
        // pinohub missing: the Kotlin side sends only what it knows
        let s: Server = serde_json::from_str(r#"{"installed":false}"#).unwrap();
        assert_eq!(s.url, "");
    }
}
