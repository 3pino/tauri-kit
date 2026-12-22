//! PC: a running app connects to pinohub, gets its messages from the server, and sends its own (`up`)
//! on pinohub's connection. pinohub's side: `app/src-tauri/src/server/handoff.rs` and its development/link.md
//! ("起動しているアプリとの受け渡し（PC）").
//!
//! ```ignore
//! let link = tauri_plugin_pinohub::handoff::connect("offsave", |event| match event {
//!     Event::Push(p) => { /* p.data */ }
//!     Event::Server(s) => { /* s.state */ }
//!     Event::Gone => {}
//! });
//! link.up(&serde_json::json!({"type": "heartbeat"})).await?;
//! ```
//!
//! Connects again by itself (2 s, then longer up to a minute) while pinohub is not running.

use crate::{Server, INTERFACE_VERSION};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// The longest line either side sends.
pub const MAX_LINE: usize = 256 * 1024;
const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
const UP_TIMEOUT: Duration = Duration::from_secs(10);

/// A message from the server, as pinohub hands it on.
#[derive(Debug, Clone, PartialEq)]
pub struct Push {
    pub v: u32,
    pub app: String,
    pub seq: i64,
    pub at: i64,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Connected to pinohub (on every connection), or the server or the connection to it changed.
    Server(Server),
    Push(Push),
    /// pinohub went away (it is not running); trying again.
    Gone,
}

/// The connection to pinohub (cheap to clone).
#[derive(Clone)]
pub struct Handoff {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    out: Mutex<Option<mpsc::UnboundedSender<String>>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<(), String>>>>,
    next: AtomicU64,
}

/// Starts connecting to pinohub as [app] (its name on the server), in the background.
pub fn connect<F>(app: impl Into<String>, on_event: F) -> Handoff
where
    F: Fn(Event) + Send + Sync + 'static,
{
    let handoff = Handoff { shared: Arc::default() };
    let app = app.into();
    let shared = Arc::downgrade(&handoff.shared);
    tauri::async_runtime::spawn(async move {
        let mut backoff = MIN_BACKOFF;
        loop {
            let Some(s) = shared.upgrade() else { return };
            let connected = match imp::open().await {
                Ok(stream) => session(&s, &app, stream, &on_event).await,
                Err(_) => false,
            };
            drop(s);
            if connected {
                on_event(Event::Gone);
                backoff = MIN_BACKOFF;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });
    handoff
}

impl Handoff {
    /// Sends [data] (a JSON object) to this app's part of the server through pinohub. Err: why not
    /// (`not_running`: pinohub is not running; `timeout`; or pinohub's reason: `not_connected`,
    /// `server_old`, `bad_json`). Sent is not received: the server's answer, if any, is a [Push].
    pub async fn up(&self, data: &Value) -> Result<(), String> {
        let id = self.shared.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let out = self.shared.out.lock().map_err(|_| "not_running")?;
            let out = out.as_ref().ok_or("not_running")?;
            self.shared.pending.lock().map_err(|_| "not_running")?.insert(id, tx);
            let line = json!({"type": "up", "id": id, "data": data}).to_string();
            if out.send(line).is_err() {
                self.forget(id);
                return Err("not_running".into());
            }
        }
        match tokio::time::timeout(UP_TIMEOUT, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err("not_running".into()),
            Err(_) => {
                self.forget(id);
                Err("timeout".into())
            }
        }
    }

    /// Connected to pinohub now.
    pub fn is_connected(&self) -> bool {
        self.shared.out.lock().map(|o| o.is_some()).unwrap_or(false)
    }

    fn forget(&self, id: u64) {
        if let Ok(mut p) = self.shared.pending.lock() {
            p.remove(&id);
        }
    }
}

/// One connection, until it closes. Whether pinohub answered (a `ready`).
async fn session<S, F>(shared: &Shared, app: &str, stream: S, on_event: &F) -> bool
where
    S: AsyncRead + AsyncWrite + Send + 'static,
    F: Fn(Event),
{
    let (r, mut w) = tokio::io::split(stream);
    let mut r = BufReader::new(r);
    let hello = json!({"type": "hello", "app": app}).to_string();
    if w.write_all(format!("{hello}\n").as_bytes()).await.is_err() {
        return false;
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tauri::async_runtime::spawn(async move {
        while let Some(line) = rx.recv().await {
            if w.write_all(line.as_bytes()).await.is_err()
                || w.write_all(b"\n").await.is_err()
                || w.flush().await.is_err()
            {
                break;
            }
        }
    });
    let mut ready = false;
    let mut buf = Vec::new();
    while read_line(&mut r, &mut buf).await.is_some() {
        let Ok(v) = serde_json::from_slice::<Value>(&buf) else {
            continue;
        };
        match parse(&v) {
            Some(Line::Server(s)) => {
                if !ready {
                    ready = true;
                    if let Ok(mut o) = shared.out.lock() {
                        *o = Some(tx.clone());
                    }
                }
                on_event(Event::Server(s));
            }
            Some(Line::Push(p)) => {
                if p.app == app {
                    on_event(Event::Push(p));
                }
            }
            Some(Line::UpResult(id, answer)) => {
                let waiting = shared.pending.lock().ok().and_then(|mut p| p.remove(&id));
                if let Some(w) = waiting {
                    let _ = w.send(answer);
                }
            }
            None => {}
        }
    }
    if let Ok(mut o) = shared.out.lock() {
        *o = None;
    }
    // Whoever waits for an answer on this connection gets none
    if let Ok(mut p) = shared.pending.lock() {
        p.clear();
    }
    writer.abort();
    ready
}

#[derive(Debug, PartialEq)]
enum Line {
    Server(Server),
    Push(Push),
    UpResult(u64, Result<(), String>),
}

fn parse(v: &Value) -> Option<Line> {
    let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    match v.get("type")?.as_str()? {
        "ready" | "server" => Some(Line::Server(Server {
            installed: true,
            denied: false,
            v: v.get("v").and_then(Value::as_u64).unwrap_or(0) as u32,
            url: str_of("url"),
            login: str_of("login"),
            state: str_of("state"),
            error: String::new(),
        })),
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
            Some(Line::UpResult(id, if ok { Ok(()) } else { Err(if reason.is_empty() { "refused".into() } else { reason }) }))
        }
        _ => None,
    }
}

/// Reads one line (without the newline). None: the end, or a line too long.
async fn read_line<R: AsyncRead + Unpin>(r: &mut BufReader<R>, buf: &mut Vec<u8>) -> Option<()> {
    buf.clear();
    let n = (&mut *r).take(MAX_LINE as u64 + 1).read_until(b'\n', buf).await.ok()?;
    if n == 0 || buf.len() > MAX_LINE {
        return None;
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Some(())
}

#[cfg(unix)]
mod imp {
    use std::path::PathBuf;
    use tokio::net::UnixStream;

    /// `<runtime folder>/pinohub/link.sock` (`$XDG_RUNTIME_DIR`; without one, the config folder).
    pub fn socket_path() -> Option<PathBuf> {
        let base = dirs::runtime_dir().or_else(dirs::config_dir)?;
        Some(base.join("pinohub").join("link.sock"))
    }

    pub async fn open() -> std::io::Result<UnixStream> {
        let path = socket_path().ok_or_else(|| std::io::Error::other("no folder for the socket"))?;
        UnixStream::connect(path).await
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// The user's SID as text (`S-1-5-21-…`).
    fn user_sid() -> std::io::Result<String> {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut c_void, len, &mut len);
            CloseHandle(token);
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut text: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text as *mut c_void);
            Ok(sid)
        }
    }

    pub async fn open() -> std::io::Result<NamedPipeClient> {
        let name = format!(r"\\.\pipe\pinohub-link-{}", user_sid()?);
        ClientOptions::new().open(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinohubs_lines_are_read() {
        let s = json!({"type": "ready", "v": 1, "url": "http://s:8100", "state": "connected", "login": "a@github"});
        let Some(Line::Server(s)) = parse(&s) else { panic!() };
        assert!(s.installed);
        assert_eq!((s.url.as_str(), s.state.as_str(), s.login.as_str()), ("http://s:8100", "connected", "a@github"));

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

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn talks_to_a_pinohub() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let dir = std::env::temp_dir().join(format!("pinohub-handoff-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pinohub")).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let listener = tokio::net::UnixListener::bind(dir.join("pinohub/link.sock")).unwrap();

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let link = connect("offsave", move |e| {
            let _ = ev_tx.send(e);
        });

        // pinohub's side
        let (stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut r = tokio::io::BufReader::new(r).lines();
        let hello: Value = serde_json::from_str(&r.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(hello, json!({"type": "hello", "app": "offsave"}));
        w.write_all(b"{\"type\":\"ready\",\"v\":1,\"url\":\"http://s\",\"state\":\"connected\",\"login\":\"a\"}\n").await.unwrap();
        let Some(Event::Server(s)) = ev_rx.recv().await else { panic!() };
        assert_eq!(s.state, "connected");
        w.write_all(b"{\"type\":\"push\",\"v\":1,\"app\":\"offsave\",\"seq\":1,\"at\":2,\"data\":{\"n\":1}}\n").await.unwrap();
        let Some(Event::Push(p)) = ev_rx.recv().await else { panic!() };
        assert_eq!(p.data, json!({"n": 1}));

        // up: the answer is pinohub's up_result
        let up = tokio::spawn({
            let link = link.clone();
            async move { link.up(&json!({"type": "heartbeat"})).await }
        });
        let line: Value = serde_json::from_str(&r.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(line["type"], "up");
        assert_eq!(line["data"], json!({"type": "heartbeat"}));
        let answer = json!({"type": "up_result", "id": line["id"], "ok": false, "reason": "not_connected"});
        w.write_all(format!("{answer}\n").as_bytes()).await.unwrap();
        assert_eq!(up.await.unwrap(), Err("not_connected".into()));

        // pinohub goes away
        drop(w);
        drop(r);
        assert_eq!(ev_rx.recv().await, Some(Event::Gone));
        assert!(!link.is_connected());
        assert_eq!(link.up(&json!({})).await, Err("not_running".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
