//! What a 3pino Works app or CLI reads of pinohub, without Tauri (pinohub's development/link.md). An app with a
//! screen uses `tauri-plugin-pinohub`, which is built on this crate.
//!
//! - [`config::server_url`]: the server to use on this PC ([`ENV_SERVER_URL`] when set, else what pinohub holds).
//! - `pc::status` (Linux and Windows): the same, with what stands in the way of using it ([`Server::phase`]):
//!   pinohub missing, too old or not running, or no server set. `pc::watch` tells each change.
//!
//! A CLI takes its `--server` first, then asks `pc::status` (which honours the environment variable):
//!
//! ```ignore
//! let url = match server_option {
//!     Some(url) => url,
//!     None => {
//!         let s = pinohub_link::pc::status("disnans");
//!         if s.phase.blocks() {
//!             return Err(s.phase); // missing, old, stopped, unset: say which
//!         }
//!         s.url
//!     }
//! };
//! ```

pub mod config;
pub mod judge;
#[cfg(any(windows, target_os = "linux"))]
pub mod pc;
pub mod protocol;
pub mod version;

use serde::{Deserialize, Serialize};

pub use config::{override_url, ENV_SERVER_URL};
pub use protocol::INTERFACE_VERSION;
pub use version::MIN_VERSION;

/// What stands between the app and the server, in the order it is judged. The app connects only when nothing does
/// ([`Phase::blocks`] is false); whether its own connection works is its to say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// pinohub is not installed (Android: the genuine one is not).
    #[default]
    Missing,
    /// pinohub is older than [`MIN_VERSION`].
    Old,
    /// pinohub is installed but does not run (Android: its service is stopped).
    Stopped,
    /// pinohub runs and has no server set.
    Unset,
    /// pinohub is not connected to the server (yet, or any more). The app may still reach it.
    Connecting,
    /// pinohub is connected to the server. Also when the address comes from [`ENV_SERVER_URL`].
    Connected,
    /// pinohub refused the question: the app is not one it knows (Android).
    Denied,
}

impl Phase {
    /// The app has no address to use: it shows the state instead of connecting.
    pub fn blocks(self) -> bool {
        !matches!(self, Phase::Connecting | Phase::Connected)
    }
}

/// What pinohub says about the server, the same on a PC and on Android. An older pinohub leaves `tailnet`,
/// `serverPeer` and `problem` unsaid (empty, `unknown`, empty).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Server {
    pub phase: Phase,
    /// pinohub is there (Android: the genuine app is installed; a PC: it is installed or running).
    pub installed: bool,
    /// pinohub refused the question (the app is not one of the 3pino Works apps it knows).
    pub denied: bool,
    /// The interface version pinohub speaks (0: it did not answer).
    pub v: u32,
    /// `http://host:8100`; empty when no server is set.
    pub url: String,
    /// Who we are on the server (empty until connected).
    pub login: String,
    /// pinohub's own connection to the server: `connected`, `connecting`, `off`; `unknown` for an address from
    /// [`ENV_SERVER_URL`].
    pub state: String,
    pub error: String,
    /// pinohub's version (empty: unknown).
    pub version: String,
    /// pinohub's tailnet: `off`, `starting`, `login`, `approval`, `running`, `os` (the OS's Tailscale does it);
    /// empty when it does not say.
    pub tailnet: String,
    /// The server's device on the tailnet: `online`, `offline`, `unknown`.
    pub server_peer: String,
    /// What is wrong with the route from this device (a PC: the administrator rights); empty when nothing is.
    pub problem: String,
    /// This device's id in pinohub (as the server knows it). Empty from an older pinohub, and while it does not
    /// answer.
    pub device_id: String,
    /// The name this device is shown by: its name on the tailnet, which pinohub knows. The apps do not name
    /// devices themselves. Empty as [`Server::device_id`].
    pub device_name: String,
    /// The address is from [`ENV_SERVER_URL`]: pinohub was not asked.
    pub overridden: bool,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            phase: Phase::Missing,
            installed: false,
            denied: false,
            v: 0,
            url: String::new(),
            login: String::new(),
            state: "off".into(),
            error: String::new(),
            version: String::new(),
            tailnet: String::new(),
            server_peer: "unknown".into(),
            problem: String::new(),
            device_id: String::new(),
            device_name: String::new(),
            overridden: false,
        }
    }
}

impl Server {
    /// pinohub is not there.
    pub fn absent() -> Self {
        Self::default()
    }

    /// The address the developer gave ([`ENV_SERVER_URL`]): nothing about pinohub is judged.
    pub fn overridden(url: String) -> Self {
        Self {
            phase: Phase::Connected,
            installed: true,
            url,
            state: "unknown".into(),
            overridden: true,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_reads_the_same_names_on_every_os() {
        let json = serde_json::to_value(Server::overridden("http://s:8100".into())).unwrap();
        assert_eq!(json["phase"], "connected");
        assert_eq!(json["serverPeer"], "unknown");
        assert_eq!(json["state"], "unknown");
        assert_eq!(json["overridden"], true);
        for name in ["installed", "denied", "v", "url", "login", "error", "version", "tailnet", "problem"] {
            assert!(json.get(name).is_some(), "{name}");
        }
    }

    #[test]
    fn only_a_usable_address_lets_the_app_connect() {
        for phase in [Phase::Missing, Phase::Old, Phase::Stopped, Phase::Unset, Phase::Denied] {
            assert!(phase.blocks(), "{phase:?}");
        }
        assert!(!Phase::Connecting.blocks());
        assert!(!Phase::Connected.blocks());
    }
}
