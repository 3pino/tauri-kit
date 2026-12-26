//! From what is known of pinohub to [`Server::phase`], in one place for a PC and Android. The order: missing,
//! old, stopped, unset, then pinohub's own connection.

use crate::{version, Phase, Server, INTERFACE_VERSION};

/// The phase of a pinohub that runs and is new enough.
pub(crate) fn answered(url: &str, state: &str) -> Phase {
    if url.is_empty() {
        Phase::Unset
    } else if state == "connected" {
        Phase::Connected
    } else {
        Phase::Connecting
    }
}

/// Android: [s] as the Kotlin side answered (`installed`, `denied`, `v`, `url`, `state`, `version`, ...).
pub fn android(mut s: Server) -> Server {
    s.phase = if !s.installed {
        Phase::Missing
    } else if version::is_old(&s.version) {
        // Before `denied`: an old pinohub may not know a newer app
        Phase::Old
    } else if s.denied {
        Phase::Denied
    } else if s.v == 0 {
        // Installed, but its provider gave no answer
        Phase::Stopped
    } else if !s.url.is_empty() && s.state == "off" && matches!(s.tailnet.as_str(), "" | "off") {
        // While its tailnet starts, pinohub is not stopped (an older one does not say: it looks stopped)
        Phase::Stopped
    } else {
        answered(&s.url, &s.state)
    };
    if s.server_peer.is_empty() {
        s.server_peer = "unknown".into();
    }
    s
}

/// What a PC can know of pinohub.
#[derive(Debug, Clone, Default)]
pub struct Pc {
    /// What pinohub said on the connection for running apps; None: it cannot be connected to (it does not run, or
    /// is older than that connection).
    pub handoff: Option<Server>,
    /// pinohub's program or package is there.
    pub installed: bool,
    /// The installed package's version (asked when pinohub does not answer, or has no [`Pc::started_version`]).
    pub installed_version: Option<String>,
    /// The version pinohub last started as (its `local/device.json`).
    pub started_version: Option<String>,
    /// The address in pinohub's settings file.
    pub config_url: Option<String>,
}

pub fn pc(facts: Pc) -> Server {
    let Pc {
        handoff,
        installed,
        installed_version,
        started_version,
        config_url,
    } = facts;
    if let Some(mut s) = handoff {
        // Running: the version it started as, not the installed one (an update takes effect at the next start).
        // A pinohub from before it recorded one (0.3.9 and older) is told by its package. Neither: not turned away.
        s.version = started_version.or(installed_version).unwrap_or_default();
        s.installed = true;
        s.phase = if version::is_old(&s.version) {
            Phase::Old
        } else {
            answered(&s.url, &s.state)
        };
        return s;
    }
    let version = installed_version.or(started_version).unwrap_or_default();
    let phase = if !installed {
        Phase::Missing
    } else if version::is_old(&version) {
        Phase::Old
    } else {
        Phase::Stopped
    };
    Server {
        phase,
        installed,
        v: if installed { INTERFACE_VERSION } else { 0 },
        url: config_url.unwrap_or_default(),
        version,
        ..Server::absent()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kotlin(url: &str, state: &str, version: &str) -> Server {
        Server {
            installed: true,
            v: 1,
            url: url.into(),
            state: state.into(),
            version: version.into(),
            ..Server::absent()
        }
    }

    #[test]
    fn android_is_judged_in_order() {
        assert_eq!(android(Server::absent()).phase, Phase::Missing);
        assert_eq!(android(kotlin("http://s:8100", "connected", "0.3.15")).phase, Phase::Old);
        assert_eq!(android(kotlin("", "off", "0.3.15-beta.2")).phase, Phase::Old);
        assert_eq!(android(kotlin("http://s:8100", "off", "0.3.16")).phase, Phase::Stopped);
        assert_eq!(android(kotlin("", "off", "0.3.16")).phase, Phase::Unset);
        assert_eq!(android(kotlin("http://s:8100", "connecting", "0.3.16")).phase, Phase::Connecting);
        assert_eq!(android(kotlin("http://s:8100", "connected", "0.3.16-beta.11")).phase, Phase::Connected);
        // A version that cannot be read does not lock the user out
        assert_eq!(android(kotlin("http://s:8100", "connected", "")).phase, Phase::Connected);
        let starting = Server { tailnet: "starting".into(), ..kotlin("http://s:8100", "off", "0.3.17") };
        assert_eq!(android(starting).phase, Phase::Connecting);
        let off = Server { tailnet: "off".into(), ..kotlin("http://s:8100", "off", "0.3.17") };
        assert_eq!(android(off).phase, Phase::Stopped);
    }

    #[test]
    fn android_tells_a_refusal_and_no_answer_apart_from_no_server() {
        let denied = Server { denied: true, v: 0, ..kotlin("", "off", "0.3.16") };
        assert_eq!(android(denied).phase, Phase::Denied);
        let old_and_denied = Server { denied: true, v: 0, ..kotlin("", "off", "0.3.1") };
        assert_eq!(android(old_and_denied).phase, Phase::Old);
        let silent = Server { v: 0, ..kotlin("", "off", "0.3.16") };
        assert_eq!(android(silent).phase, Phase::Stopped);
    }

    fn ready(url: &str, state: &str) -> Server {
        kotlin(url, state, "")
    }

    #[test]
    fn a_running_pinohub_on_a_pc() {
        let run = |url, state, started: Option<&str>| {
            pc(Pc {
                handoff: Some(ready(url, state)),
                started_version: started.map(Into::into),
                // Newer than what runs: it was updated and not yet restarted
                installed_version: Some("0.3.17".into()),
                ..Pc::default()
            })
        };
        assert_eq!(run("http://s:8100", "connected", Some("0.3.16")).phase, Phase::Connected);
        assert_eq!(run("http://s:8100", "connecting", Some("0.3.16-beta.1")).phase, Phase::Connecting);
        assert_eq!(run("", "off", Some("0.3.16")).phase, Phase::Unset);
        assert_eq!(run("http://s:8100", "connected", Some("0.3.15")).phase, Phase::Old);
        // It records none (0.3.9 and older), or its file cannot be read: the package says
        let package = |version: Option<&str>| {
            pc(Pc {
                handoff: Some(ready("http://s:8100", "connected")),
                installed_version: version.map(Into::into),
                ..Pc::default()
            })
        };
        assert_eq!(package(Some("0.3.9")).phase, Phase::Old);
        assert_eq!(package(Some("0.3.16")).phase, Phase::Connected);
        // Neither: it is not turned away
        assert_eq!(package(None).phase, Phase::Connected);
        assert!(package(None).installed);
    }

    #[test]
    fn a_pinohub_that_does_not_run_on_a_pc() {
        let stopped = |installed: bool, package: Option<&str>, started: Option<&str>| {
            pc(Pc {
                handoff: None,
                installed,
                installed_version: package.map(Into::into),
                started_version: started.map(Into::into),
                config_url: Some("http://s:8100".into()),
            })
        };
        assert_eq!(stopped(false, None, None).phase, Phase::Missing);
        assert_eq!(stopped(true, Some("0.3.16"), Some("0.3.16")).phase, Phase::Stopped);
        // Installed and never started: not old
        assert_eq!(stopped(true, Some("0.3.17"), None).phase, Phase::Stopped);
        // Updated and not yet started: what would start is new enough
        assert_eq!(stopped(true, Some("0.3.16"), Some("0.3.15")).phase, Phase::Stopped);
        assert_eq!(stopped(true, Some("0.3.15"), None).phase, Phase::Old);
        assert_eq!(stopped(true, None, Some("0.3.15")).phase, Phase::Old);
        assert_eq!(stopped(true, None, None).phase, Phase::Stopped);
        let s = stopped(true, Some("0.3.16"), None);
        assert_eq!((s.url.as_str(), s.state.as_str()), ("http://s:8100", "off"));
    }
}
