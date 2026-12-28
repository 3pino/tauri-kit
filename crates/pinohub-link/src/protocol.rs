//! The lines of pinohub's connection for running apps (a PC; pinohub's development/link.md, "PC"). One JSON object
//! a line.

use crate::{judge, Server};
use serde_json::{json, Value};

/// The version of the interface this library speaks (pinohub's `Link.VERSION`).
pub const INTERFACE_VERSION: u32 = 1;

/// The longest line either side sends.
pub const MAX_LINE: usize = 256 * 1024;

/// A message from the server, as pinohub hands it on.
#[derive(Debug, Clone, PartialEq)]
pub struct Push {
    pub v: u32,
    pub app: String,
    pub seq: i64,
    pub at: i64,
    pub data: Value,
}

#[derive(Debug, PartialEq)]
pub enum Line {
    /// `ready` or `server`.
    Server(Server),
    Push(Push),
    UpResult(u64, Result<(), String>),
}

/// [app] in the form pinohub takes from a program that connects (and the server knows it by): `a-z`, `0-9` and
/// `-`, up to 32. pinohub refuses any other form, and its own name; with nothing left, `app`.
pub fn client_name(app: &str) -> String {
    let name: String = app
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(32)
        .collect();
    if name.is_empty() || name == "pinohub" {
        "app".into()
    } else {
        name
    }
}

/// The first line: who connects ([app] is the app's name on the server, sent as [`client_name`]).
pub fn hello(app: &str) -> String {
    json!({"type": "hello", "app": client_name(app)}).to_string()
}

pub fn parse(v: &Value) -> Option<Line> {
    let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    match v.get("type")?.as_str()? {
        "ready" | "server" => {
            let (url, state, peer) = (str_of("url"), str_of("state"), str_of("server_peer"));
            Some(Line::Server(Server {
                phase: judge::answered(&url, &state),
                installed: true,
                v: v.get("v").and_then(Value::as_u64).unwrap_or(0) as u32,
                url,
                login: str_of("login"),
                state,
                tailnet: str_of("tailnet"),
                server_peer: if peer.is_empty() { "unknown".into() } else { peer },
                problem: str_of("problem"),
                device_id: str_of("device_id"),
                device_name: str_of("device_name"),
                ..Server::absent()
            }))
        }
        "push" => {
            let v_num = v.get("v").and_then(Value::as_u64).unwrap_or(0) as u32;
            if !(1..=INTERFACE_VERSION).contains(&v_num) {
                return None;
            }
            Some(Line::Push(Push {
                v: v_num,
                app: str_of("app"),
                seq: v.get("seq").and_then(Value::as_i64).unwrap_or(-1),
                at: v.get("at").and_then(Value::as_i64).unwrap_or(0),
                data: v.get("data").cloned().unwrap_or_else(|| json!({})),
            }))
        }
        "up_result" => {
            let id = v.get("id")?.as_u64()?;
            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let reason = str_of("reason");
            let refused = if reason.is_empty() { "refused".into() } else { reason };
            Some(Line::UpResult(id, if ok { Ok(()) } else { Err(refused) }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Phase;

    #[test]
    fn pinohubs_lines_are_read() {
        let s = json!({"type": "ready", "v": 1, "url": "http://s:8100", "state": "connected", "login": "a@github",
                       "tailnet": "running", "server_peer": "online", "problem": "管理者権限が必要",
                       "device_id": "pc-1", "device_name": "main-ubu24"});
        let Some(Line::Server(s)) = parse(&s) else { panic!() };
        assert_eq!((s.device_id.as_str(), s.device_name.as_str()), ("pc-1", "main-ubu24"));
        assert!(s.installed);
        assert_eq!(s.phase, Phase::Connected);
        assert_eq!((s.url.as_str(), s.state.as_str(), s.login.as_str()), ("http://s:8100", "connected", "a@github"));
        assert_eq!((s.tailnet.as_str(), s.server_peer.as_str(), s.problem.as_str()), ("running", "online", "管理者権限が必要"));

        let p = json!({"type": "push", "v": 1, "app": "offsave", "seq": 3, "at": 9, "data": {"n": 1}});
        assert_eq!(
            parse(&p),
            Some(Line::Push(Push { v: 1, app: "offsave".into(), seq: 3, at: 9, data: json!({"n": 1}) }))
        );
        // A newer interface than this library reads
        assert_eq!(parse(&json!({"type": "push", "v": 99, "app": "offsave"})), None);

        assert_eq!(parse(&json!({"type": "up_result", "id": 4, "ok": true, "reason": ""})), Some(Line::UpResult(4, Ok(()))));
        assert_eq!(
            parse(&json!({"type": "up_result", "id": 4, "ok": false, "reason": "server_old"})),
            Some(Line::UpResult(4, Err("server_old".into())))
        );
        assert_eq!(parse(&json!({"type": "what"})), None);
    }

    #[test]
    fn an_older_pinohub_leaves_the_new_items_unsaid() {
        // As pinohub v0.3.16 writes it
        let s = json!({"type": "ready", "v": 1, "url": "http://s:8100", "state": "connecting", "login": "", "proxy": null});
        let Some(Line::Server(s)) = parse(&s) else { panic!() };
        assert_eq!(s.phase, Phase::Connecting);
        assert_eq!((s.tailnet.as_str(), s.server_peer.as_str(), s.problem.as_str()), ("", "unknown", ""));
        assert_eq!((s.device_id.as_str(), s.device_name.as_str()), ("", ""));
    }

    #[test]
    fn the_first_line_names_the_app() {
        let said = |app| serde_json::from_str::<Value>(&hello(app)).unwrap();
        assert_eq!(said("disnans"), json!({"type": "hello", "app": "disnans"}));
        // pinohub would answer any other form with an error, and it would read as stopped
        assert_eq!(said("Disnans")["app"], "disnans");
        assert_eq!(client_name("off_save CLI"), "offsavecli");
        assert_eq!(client_name(&"a".repeat(40)).len(), 32);
        for refused in ["pinohub", "Pinohub", "", "_"] {
            assert_eq!(client_name(refused), "app", "{refused:?}");
        }
    }
}
