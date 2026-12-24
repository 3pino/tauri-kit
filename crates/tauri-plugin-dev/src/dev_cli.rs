//! The app side of developer CLI (`screenshot`, `mobile`, `dom`, `eval`). The local IPC server
//! is `dev_ipc`.
//!
//! It listens for as long as the desktop app runs, to this user only. The four operations can
//! only be requested over local IPC.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use dev_ipc::{
    default_endpoint, new_secret, DevError, DevPayload, DevRequest, DevResponse, DevServer,
    DomMode, DomResult, Endpoint, HandlerFuture, MobileAction, MobileResult, DOM_TIMEOUT,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime, State, WebviewWindow};
use tokio::sync::oneshot;

use crate::{dev_eval, dev_screenshot};

/// Same values as in @3pino/app-kit-web/dev.
const DOM_EVENT: &str = "dev-cli:dom-request";
const MOBILE_EVENT: &str = "dev-cli:mobile-request";

/// A protocol error code and its message.
pub type Failure = (&'static str, String);

pub fn internal(message: impl ToString) -> Failure {
    ("internal_error", message.to_string())
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct PendingRequest {
    nonce: String,
    claimed: bool,
    tx: oneshot::Sender<Value>,
}

/// Requests waiting for the WebView's answer.
#[derive(Default)]
pub struct Pending(Mutex<HashMap<String, PendingRequest>>);

/// The secrets the WebView must send back with its answer.
pub struct Ticket {
    pub id: String,
    pub nonce: String,
    pub answer: oneshot::Receiver<Value>,
}

impl Pending {
    pub fn register(&self) -> Result<Ticket, Failure> {
        let id = new_secret().map_err(internal)?;
        let nonce = new_secret().map_err(internal)?;
        let (tx, answer) = oneshot::channel();
        lock(&self.0).insert(
            id.clone(),
            PendingRequest {
                nonce: nonce.clone(),
                claimed: false,
                tx,
            },
        );
        Ok(Ticket { id, nonce, answer })
    }

    pub fn remove(&self, id: &str) {
        lock(&self.0).remove(id);
    }

    /// Checks admission once, immediately before the renderer starts handling the request.
    fn claim(&self, id: &str, nonce: &str) -> bool {
        let mut all = lock(&self.0);
        let Some(request) = all.get_mut(id) else {
            return false;
        };
        if request.claimed || request.nonce != nonce {
            return false;
        }
        request.claimed = true;
        true
    }

    /// Consumes the claimed request. False for an unknown ID or a wrong nonce.
    fn submit(&self, id: &str, nonce: &str, payload: Value) -> bool {
        let mut pending = lock(&self.0);
        if pending
            .get(id)
            .is_none_or(|request| !request.claimed || request.nonce != nonce)
        {
            return false;
        }
        pending
            .remove(id)
            .is_some_and(|request| request.tx.send(payload).is_ok())
    }
}

#[derive(Default)]
pub struct DevCliState {
    server: Mutex<Option<DevServer>>,
    pub pending: Pending,
}

/// What the WebView answers to a DOM request (@3pino/app-kit-web/dev).
#[derive(Debug, Deserialize)]
struct DomAnswer {
    ok: bool,
    result: Option<DomResult>,
    code: Option<String>,
}

fn dom_response(answer: Value) -> DevResponse {
    let Ok(answer) = serde_json::from_value::<DomAnswer>(answer) else {
        return DevResponse::err("internal_error", "the window's answer is not valid");
    };
    match answer.result {
        Some(result) if answer.ok => DevResponse::success(DevPayload::Dom(result)),
        _ => match answer.code.as_deref() {
            Some("invalid_selector") => {
                DevResponse::err("invalid_selector", "invalid CSS selector")
            }
            Some("no_match") => DevResponse::err("no_match", "no matching element"),
            _ => DevResponse::err("internal_error", "the DOM could not be read"),
        },
    }
}

/// What the WebView answers to a mobile request when the app does not support mobile mode.
#[derive(Debug, Deserialize)]
struct MobileErrorAnswer {
    ok: bool,
    code: Option<String>,
}

fn mobile_response(answer: Value) -> DevResponse {
    if let Ok(result) = serde_json::from_value::<MobileResult>(answer.clone()) {
        return DevResponse::success(DevPayload::Mobile(result));
    }
    match serde_json::from_value::<MobileErrorAnswer>(answer) {
        Ok(MobileErrorAnswer {
            ok: false,
            code: Some(code),
        }) if code == "unsupported" => DevResponse::err(
            "unsupported",
            "mobile layout is not supported by this app",
        ),
        _ => DevResponse::err("internal_error", "the window's answer is not valid"),
    }
}

/// An event to the WebView, with the secrets of its answer.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Event<T> {
    request_id: String,
    nonce: String,
    #[serde(flatten)]
    body: T,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DomQuery {
    selector: String,
    mode: DomMode,
    all: bool,
    max_depth: Option<usize>,
    max_bytes: usize,
    limit: usize,
}

#[derive(Clone, Serialize)]
struct MobileQuery {
    action: MobileAction,
}

pub fn main_window<R: Runtime>(app: &AppHandle<R>) -> Result<WebviewWindow<R>, Failure> {
    app.get_webview_window("main")
        .ok_or_else(|| internal("no main window"))
}

fn same_origin(actual: &tauri::Url, expected: &tauri::Url) -> bool {
    actual.scheme() == expected.scheme()
        && actual.host_str() == expected.host_str()
        && actual.port_or_known_default() == expected.port_or_known_default()
        && actual.username().is_empty()
        && actual.password().is_none()
}

fn app_origin<R: Runtime>(window: &WebviewWindow<R>) -> Result<tauri::Url, Failure> {
    let config = window.app_handle().config();
    let expected = if tauri::is_dev() {
        config.build.dev_url.as_ref()
    } else {
        None
    };
    let packaged = if cfg!(windows) {
        if config
            .app
            .windows
            .iter()
            .any(|w| w.label == "main" && w.use_https_scheme)
        {
            "https://tauri.localhost/"
        } else {
            "http://tauri.localhost/"
        }
    } else {
        "tauri://localhost/"
    };
    let expected = expected
        .cloned()
        .unwrap_or_else(|| tauri::Url::parse(packaged).expect("static app URL"));
    if window.label() == "main" && window.url().is_ok_and(|url| same_origin(&url, &expected)) {
        Ok(expected)
    } else {
        Err((
            "wrong_origin",
            "the main window is not displaying the app origin".to_owned(),
        ))
    }
}

/// Runs the origin check on the UI queue, not before enqueueing the operation.
pub async fn dispatch<R: Runtime, T: Send + 'static>(
    window: &WebviewWindow<R>,
    operation: impl FnOnce(WebviewWindow<R>, tauri::Url) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let (tx, rx) = oneshot::channel();
    let target = window.clone();
    window
        .run_on_main_thread(move || {
            if !tx.is_closed() {
                let result = app_origin(&target).and_then(|origin| operation(target, origin));
                let _ = tx.send(result);
            }
        })
        .map_err(internal)?;
    rx.await
        .map_err(|_| internal("the UI queue did not answer"))?
}

/// Sends a request to the WebView and waits for its answer.
async fn ask<R: Runtime, T: Serialize + Clone + Send + 'static>(
    app: &AppHandle<R>,
    name: &'static str,
    body: T,
) -> Result<Value, Failure> {
    let state = app.state::<DevCliState>();
    let ticket = state.pending.register()?;
    let id = ticket.id.clone();
    let event = Event {
        request_id: ticket.id,
        nonce: ticket.nonce,
        body,
    };
    let answer = ticket.answer;
    let result = async {
        let window = main_window(app)?;
        dispatch(&window, move |window, _| {
            window
                .emit_to(window.label(), name, event)
                .map_err(|_| internal("could not dispatch a request"))
        })
        .await?;
        match tokio::time::timeout(DOM_TIMEOUT, answer).await {
            Ok(Ok(answer)) => Ok(answer),
            _ => Err(("timeout", "the window did not answer".to_owned())),
        }
    }
    .await;
    state.pending.remove(&id);
    result
}

async fn handle<R: Runtime>(app: AppHandle<R>, request: DevRequest) -> DevResponse {
    let done = |result: Result<DevPayload, Failure>| match result {
        Ok(payload) => DevResponse::success(payload),
        Err((code, message)) => DevResponse::err(code, message),
    };
    match request {
        DevRequest::Dom {
            selector,
            mode,
            all,
            max_depth,
            max_bytes,
            limit,
        } => {
            let query = DomQuery {
                selector,
                mode,
                all,
                max_depth,
                max_bytes,
                limit,
            };
            match ask(&app, DOM_EVENT, query).await {
                Ok(answer) => dom_response(answer),
                Err((code, message)) => DevResponse::err(code, message),
            }
        }
        DevRequest::Screenshot => done(
            match main_window(&app) {
                Ok(window) => dev_screenshot::capture(&window).await,
                Err(e) => Err(e),
            }
            .map(DevPayload::Screenshot),
        ),
        DevRequest::Mobile { action } => {
            match ask(&app, MOBILE_EVENT, MobileQuery { action }).await {
                Ok(answer) => mobile_response(answer),
                Err((code, message)) => DevResponse::err(code, message),
            }
        }
        DevRequest::Eval { code, timeout_ms } => dev_eval::run(&app, &code, timeout_ms).await,
    }
}

impl DevCliState {
    /// Listens until `shutdown`.
    async fn listen<F>(&self, endpoint: Endpoint, handler: F) -> Result<(), DevError>
    where
        F: Fn(DevRequest) -> HandlerFuture + Send + Sync + 'static,
    {
        let server = DevServer::bind_at(endpoint, handler).await?;
        *lock(&self.server) = Some(server);
        Ok(())
    }

    /// Stops listening without waiting (the app exits).
    pub fn shutdown(&self) {
        drop(lock(&self.server).take());
    }
}

/// Returns whether the current Windows process token is elevated.
#[cfg(windows)]
fn is_process_elevated() -> Result<bool, windows::core::Error> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct TokenGuard(HANDLE);
    impl Drop for TokenGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an owned handle returned by `OpenProcessToken`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for this process; `token` and
    // `elevation` point to valid initialized stack storage of the declared sizes.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let _guard = TokenGuard(token);

        let mut elevation = TOKEN_ELEVATION::default();
        let mut return_length = 0u32;
        GetTokenInformation(
            token,
            TokenElevation,
            Some(std::ptr::from_mut(&mut elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut return_length,
        )?;
        Ok(elevation.TokenIsElevated != 0)
    }
}

/// Only listen when elevation is known to be false (fail closed when elevated or unknown).
#[cfg(windows)]
fn should_start_for_elevation(elevation: &Result<bool, impl std::fmt::Display>) -> bool {
    matches!(elevation, Ok(false))
}

/// Called from plugin `setup`: starts listening. A failure is only logged.
pub fn start<R: Runtime>(app: &AppHandle<R>, app_id: String) {
    #[cfg(windows)]
    {
        let elevation = is_process_elevated();
        if !should_start_for_elevation(&elevation) {
            match elevation {
                Ok(true) => eprintln!("dev cli: not started because the process is elevated"),
                Ok(false) => unreachable!(),
                Err(e) => eprintln!("dev cli: not started because elevation check failed: {e}"),
            }
            return;
        }
    }

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let handler_app = app.clone();
        let started = match default_endpoint(&app_id) {
            Ok(endpoint) => {
                app.state::<DevCliState>()
                    .listen(endpoint, move |request| {
                        Box::pin(handle(handler_app.clone(), request))
                    })
                    .await
            }
            Err(e) => Err(e),
        };
        if let Err(e) = started {
            eprintln!("dev cli: failed to start: {e}");
        }
    });
}

/// The last admission check from the renderer before it touches the app DOM or runs user code.
pub fn claim_request<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, DevCliState>,
    request_id: String,
    nonce: String,
) -> bool {
    app_origin(&window).is_ok() && state.pending.claim(&request_id, &nonce)
}

/// The WebView's answer. It must carry the one-time ID and nonce of a claimed request.
pub fn submit_result(
    state: State<'_, DevCliState>,
    request_id: String,
    nonce: String,
    payload: Value,
) -> Result<(), String> {
    if state.pending.submit(&request_id, &nonce, payload) {
        Ok(())
    } else {
        Err("no such request".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dev_ipc::request_at;

    use super::*;

    #[tokio::test]
    async fn listens_from_start_to_exit_and_a_second_start_only_fails() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let endpoint = Endpoint::from_path(dir.path().join("app").join("d.sock"));
        #[cfg(windows)]
        let endpoint = {
            let _ = &dir;
            Endpoint::from_pipe_name(format!(
                r"\\.\pipe\3pino-works-app-test-{}",
                new_secret().unwrap()
            ))
        };
        let handler = |_: DevRequest| -> HandlerFuture {
            Box::pin(async {
                DevResponse::success(DevPayload::Mobile(MobileResult {
                    forced: false,
                    is_mobile: false,
                }))
            })
        };
        let request = DevRequest::Mobile {
            action: MobileAction::Status,
        };
        let timeout = Duration::from_secs(10);

        let first = DevCliState::default();
        first.listen(endpoint.clone(), handler).await.unwrap();
        assert!(request_at(&endpoint, &request, timeout).await.is_ok());

        // A second instance of the app
        let second = DevCliState::default();
        assert!(second.listen(endpoint.clone(), handler).await.is_err());
        second.shutdown();
        assert!(request_at(&endpoint, &request, timeout).await.is_ok());

        first.shutdown();
        // Windows releases the pipe when the accept task ends
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(matches!(
            request_at(&endpoint, &request, timeout).await,
            Err(DevError::AppNotRunning)
        ));
    }

    #[test]
    fn an_answer_needs_the_id_and_the_nonce_and_counts_once() {
        let pending = Pending::default();
        let mut ticket = pending.register().unwrap();
        assert_ne!(ticket.id, ticket.nonce);
        assert!(!pending.submit("unknown", &ticket.nonce, Value::Null));
        assert!(!pending.submit(&ticket.id, "wrong", Value::Null));
        assert!(ticket.answer.try_recv().is_err());
        assert!(!pending.submit(&ticket.id, &ticket.nonce, Value::Null));
        assert!(!pending.claim(&ticket.id, "wrong"));
        assert!(pending.claim(&ticket.id, &ticket.nonce));
        assert!(!pending.claim(&ticket.id, &ticket.nonce));
        assert!(pending.submit(&ticket.id, &ticket.nonce, serde_json::json!(1)));
        assert_eq!(ticket.answer.try_recv().unwrap(), 1);
        assert!(!pending.submit(&ticket.id, &ticket.nonce, Value::Null));
    }

    #[test]
    fn only_the_exact_app_origin_is_allowed() {
        let url = |text| tauri::Url::parse(text).unwrap();
        let dev = url("http://localhost:5173/");
        assert!(same_origin(&url("http://localhost:5173/index.html"), &dev));
        for other in [
            "http://localhost:5174/",
            "https://localhost:5173/",
            "http://localhost.example:5173/",
            "about:blank",
        ] {
            assert!(!same_origin(&url(other), &dev));
        }
        assert!(same_origin(
            &url("tauri://localhost/index.html"),
            &url("tauri://localhost/")
        ));
        assert!(!same_origin(
            &url("http://tauri.localhost/"),
            &url("tauri://localhost/")
        ));
    }

    #[test]
    fn converts_the_dom_answer() {
        let answer = serde_json::json!({"ok": true, "result": {
            "total": 3, "returned": 1, "truncated": false, "truncated_bytes": false,
            "truncated_depth": false, "matches": [{"present": true, "value": "<p></p>"}]
        }});
        let mut answer = answer;
        answer["result"]["selector"] = serde_json::json!("dummy secret selector");
        let result = dom_response(answer);
        let json = serde_json::to_string(&result).unwrap();
        assert!(!json.contains("dummy secret"));
        assert!(!json.contains("selector"));
        let failed = dom_response(
            serde_json::json!({"ok": false, "code": "no_match", "message": "dummy secret"}),
        );
        assert_eq!(failed.code.as_deref(), Some("no_match"));
        assert!(!serde_json::to_string(&failed)
            .unwrap()
            .contains("dummy secret"));
    }

    #[test]
    fn converts_the_mobile_answer() {
        let ok = mobile_response(serde_json::json!({"forced": true, "is_mobile": true}));
        assert!(ok.ok);
        assert_eq!(
            ok.into_result().unwrap(),
            DevPayload::Mobile(MobileResult {
                forced: true,
                is_mobile: true,
            })
        );
        let unsupported = mobile_response(
            serde_json::json!({"ok": false, "code": "unsupported", "message": "dummy secret"}),
        );
        assert!(!unsupported.ok);
        assert_eq!(unsupported.code.as_deref(), Some("unsupported"));
        assert!(!serde_json::to_string(&unsupported)
            .unwrap()
            .contains("dummy secret"));
        let bad = mobile_response(serde_json::json!({"ok": false, "code": "other"}));
        assert_eq!(bad.code.as_deref(), Some("internal_error"));
    }

    #[cfg(windows)]
    #[test]
    fn elevation_gate_fails_closed() {
        assert!(should_start_for_elevation(&Ok::<bool, &str>(false)));
        assert!(!should_start_for_elevation(&Ok::<bool, &str>(true)));
        assert!(!should_start_for_elevation(&Err::<bool, &str>("denied")));
    }

    #[cfg(windows)]
    #[test]
    fn reads_current_process_elevation() {
        assert!(is_process_elevated().is_ok());
    }
}
