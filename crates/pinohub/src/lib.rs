//! The link between an app and pinohub (3pino Works): pinohub keeps the address of 3pino Works
//! Server and hands the apps their messages. The app has no server settings of its own.
//!
//! - **The server** (`plugin:pinohub|server`): what stands between the app and the server ([`Phase`]: pinohub
//!   missing, too old, stopped, no server set, or pinohub's own connection), the address and the login, and
//!   pinohub's tailnet ([`Server`], the same on every OS). Android asks pinohub's content provider (Kotlin, see
//!   `android/`); a PC keeps a connection to the running pinohub and tells the screen each change
//!   ([`SERVER_EVENT`]).
//! - **Messages** (Android): pinohub's broadcast reaches the library's `PushReceiver`, which calls the
//!   app's `PinohubHandler` (named in the manifest). See the README. On a PC, an app that wants them connects
//!   with [`handoff::connect`] (a local socket or pipe), which also sends the app's `up`.
//! - `plugin:pinohub|open` opens pinohub (a PC: starts it), or its download page;
//!   `plugin:pinohub|setup` `{ server }` hands pinohub an address the app used to keep (pinohub asks the user
//!   before using it; Android only).
//! - The environment variable [`ENV_SERVER_URL`] (a PC, development) replaces pinohub's address.
//!
//! Usage in an app: `.plugin(tauri_plugin_pinohub::init())` and the permission `pinohub:default`.
//! A PC app that only needs the address (no webview command) can call [`config::server_url`] directly, and a
//! CLI without Tauri uses the `pinohub-link` crate.

#[cfg(any(windows, target_os = "linux"))]
pub mod handoff;

use serde::Serialize;
use tauri::{
    plugin::{Builder, TauriPlugin},
    AppHandle, Runtime,
};

/// pinohub's config file and the server's address on a PC.
pub use pinohub_link::config;
pub use pinohub_link::{Phase, Server, ENV_SERVER_URL, INTERFACE_VERSION, MIN_VERSION};

/// The event a PC's screen hears when what pinohub says changes; the payload is a [`Server`]. Android has none
/// (the screen asks again).
pub const SERVER_EVENT: &str = "pinohub://server";

#[derive(Serialize)]
struct SetupArgs {
    server: String,
}

#[cfg(target_os = "android")]
mod platform {
    use super::{Server, SetupArgs};
    use tauri::{plugin::PluginHandle, AppHandle, Manager, Runtime};

    pub struct Android<R: Runtime>(pub PluginHandle<R>);

    pub fn current<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
        let answered: Server = app
            .state::<Android<R>>()
            .0
            .run_mobile_plugin("server", ())
            .map_err(|e| e.to_string())?;
        Ok(pinohub_link::judge::android(answered))
    }

    pub async fn server<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
        current(app)
    }

    pub fn open<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
        app.state::<Android<R>>().0.run_mobile_plugin("open", ()).map_err(|e| e.to_string())
    }

    pub fn setup<R: Runtime>(app: &AppHandle<R>, server: String) -> Result<(), String> {
        app.state::<Android<R>>().0.run_mobile_plugin("setup", SetupArgs { server }).map_err(|e| e.to_string())
    }
}

#[cfg(any(windows, target_os = "linux"))]
mod platform {
    use super::{Server, SetupArgs, SERVER_EVENT};
    use pinohub_link::{override_url, pc};
    use std::sync::OnceLock;
    use std::time::Duration;
    use tauri::{AppHandle, Emitter, Manager, Runtime};
    use tokio::sync::watch;

    const RELEASES: &str = "https://github.com/3pino/pinohub/releases/latest";
    /// How long the first question waits for the connection to pinohub.
    const FIRST_ANSWER: Duration = Duration::from_millis(2500);

    /// What the connection to pinohub last said. Started at the first question.
    #[derive(Default)]
    pub struct Watching(OnceLock<watch::Receiver<Option<Server>>>);

    /// The name this app connects as: the second part of its identifier (`dev.disnans.app` -> `disnans`), which is
    /// its name on the server.
    pub(super) fn app_name(identifier: &str) -> String {
        let part = identifier.split('.').nth(1).unwrap_or(identifier);
        let name: String = part
            .chars()
            .map(|c| c.to_ascii_lowercase())
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(32)
            .collect();
        // pinohub refuses its own name
        if name.is_empty() || name == "pinohub" {
            "app".into()
        } else {
            name
        }
    }

    fn watching<R: Runtime>(app: &AppHandle<R>) -> Option<watch::Receiver<Option<Server>>> {
        let state = app.try_state::<Watching>()?;
        let rx = state.0.get_or_init(|| {
            let (tx, rx) = watch::channel(None);
            let app = app.clone();
            pc::watch(app_name(&app.config().identifier), move |server| {
                tx.send_replace(Some(server.clone()));
                let _ = app.emit(SERVER_EVENT, &server);
            });
            rx
        });
        Some(rx.clone())
    }

    /// Asks pinohub once, on a connection of its own.
    fn ask<R: Runtime>(app: &AppHandle<R>) -> Server {
        pc::status(&app_name(&app.config().identifier))
    }

    pub async fn server<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
        if let Some(url) = override_url() {
            return Ok(Server::overridden(url));
        }
        let told = match watching(app) {
            Some(mut rx) => tokio::time::timeout(FIRST_ANSWER, rx.wait_for(Option::is_some))
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|server| server.clone()),
            None => None,
        };
        if let Some(server) = told {
            return Ok(server);
        }
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || ask(&app))
            .await
            .map_err(|e| e.to_string())
    }

    /// Without waiting on the runtime: what the connection said, or one question (up to two seconds).
    pub fn current<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
        if let Some(url) = override_url() {
            return Ok(Server::overridden(url));
        }
        let told = app
            .try_state::<Watching>()
            .and_then(|state| state.0.get().and_then(|rx| rx.borrow().clone()));
        Ok(told.unwrap_or_else(|| ask(app)))
    }

    /// Starts pinohub (running already: its window opens); not installed: its download page.
    pub fn open<R: Runtime>(_app: &AppHandle<R>) -> Result<(), String> {
        if pc::installed().and_then(|i| i.program).is_some() {
            pc::launch().map_err(|e| e.to_string())
        } else {
            open::that_detached(RELEASES).map_err(|e| e.to_string())
        }
    }

    pub fn setup<R: Runtime>(_app: &AppHandle<R>, server: String) -> Result<(), String> {
        let _ = SetupArgs { server };
        Err("handing an address to pinohub is Android only".into())
    }
}

/// An OS pinohub has no app for: only its settings file, if there is one.
#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
mod platform {
    use super::{Phase, Server, SetupArgs};
    use tauri::{AppHandle, Runtime};

    pub fn current<R: Runtime>(_app: &AppHandle<R>) -> Result<Server, String> {
        Ok(match crate::config::server_url() {
            Some(url) => Server {
                phase: Phase::Connected,
                installed: true,
                url,
                state: "unknown".into(),
                ..Server::absent()
            },
            None => Server::absent(),
        })
    }

    pub async fn server<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
        current(app)
    }

    pub fn open<R: Runtime>(_app: &AppHandle<R>) -> Result<(), String> {
        Err("there is no pinohub for this OS".into())
    }

    pub fn setup<R: Runtime>(_app: &AppHandle<R>, server: String) -> Result<(), String> {
        let _ = SetupArgs { server };
        Err("there is no pinohub for this OS".into())
    }
}

/// Returns the server information from pinohub (Android: content provider via Kotlin; a PC: the connection to the
/// running pinohub). Usable from Rust commands and plugins such as `tauri-plugin-diag`; it may block briefly. The
/// address is filled on a PC also while pinohub does not run (from its config file).
pub fn get_server<R: Runtime>(app: &AppHandle<R>) -> Result<Server, String> {
    platform::current(app)
}

#[tauri::command]
async fn server<R: Runtime>(app: AppHandle<R>) -> Result<Server, String> {
    platform::server(&app).await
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
            #[cfg(any(windows, target_os = "linux"))]
            {
                use tauri::Manager;
                app.manage(platform::Watching::default());
                let _ = api;
            }
            #[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
            let _ = (app, api);
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_android_answer_deserializes_and_is_judged() {
        let answered: Server = serde_json::from_str(
            r#"{"installed":true,"v":1,"url":"http://s:8100","login":"a@github","state":"connected","error":"",
                "version":"0.3.16","tailnet":"running","serverPeer":"online","problem":""}"#,
        )
        .unwrap();
        let s = pinohub_link::judge::android(answered);
        assert_eq!((s.phase, s.tailnet.as_str(), s.server_peer.as_str()), (Phase::Connected, "running", "online"));
        assert!(s.installed && !s.denied);
        assert_eq!(s.login, "a@github");
        // pinohub missing: the Kotlin side sends only what it knows
        let s: Server = serde_json::from_str(r#"{"installed":false}"#).unwrap();
        let s = pinohub_link::judge::android(s);
        assert_eq!((s.phase, s.url.as_str(), s.server_peer.as_str()), (Phase::Missing, "", "unknown"));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn an_app_connects_as_its_name_on_the_server() {
        assert_eq!(platform::app_name("dev.disnans.app"), "disnans");
        assert_eq!(platform::app_name("dev.kakiume.tool"), "kakiume");
        assert_eq!(platform::app_name("dev.pinohub.app"), "app");
        assert_eq!(platform::app_name("Some_App"), "someapp");
        assert_eq!(platform::app_name("dev..app"), "app");
    }
}
