//! Developer CLI `eval`: runs code with the WebView's own script execution (not the page's
//! `eval`, so the CSP stays as it is), awaits a Promise, and gets the result back through
//! `plugin:dev|submit_result`.

use std::time::Duration;

use dev_ipc::{DevPayload, DevResponse, EvalResult};
use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime, WebviewWindow};
use tokio::sync::oneshot;

use crate::dev_cli::{dispatch, internal, main_window, DevCliState, Failure};

/// What the wrapper returns at once when it parsed.
const SENTINEL: &str = "__3PINO_DEV_EVAL_STARTED__";
/// Cap of the serialized value, and of an exception's message and stack together.
const MAX_OUTPUT_CHARS: usize = 512 * 1024;
/// The serializers, shared with their node:test tests.
const FORMATTER: &str = include_str!("../js/devEvalFormat.js");
const ERROR_FORMATTER: &str = include_str!("../js/devEvalError.js");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// `async () => (code)`: the value of an expression.
    Expression,
    /// `async () => { code }`: statements with their own `return`.
    Block,
}

fn js_string(value: &str) -> String {
    Value::from(value).to_string()
}

fn build_eval_wrapper(
    code: &str,
    form: Form,
    request_id: &str,
    nonce: &str,
    origin: &tauri::Url,
) -> String {
    let (open, code, close) = match form {
        Form::Expression => ("(", code.trim_end().trim_end_matches(';'), ")"),
        Form::Block => ("{", code, "}"),
    };
    let formatter = FORMATTER.replacen("export function", "function", 1);
    let error_formatter = ERROR_FORMATTER.replacen("export function", "function", 1);
    let (request_id, nonce) = (js_string(request_id), js_string(nonce));
    let protocol = js_string(&format!("{}:", origin.scheme()));
    let hostname = js_string(origin.host_str().unwrap_or_default());
    let port = js_string(
        &origin
            .port()
            .map_or_else(String::new, |port| port.to_string()),
    );
    // The code is on its own lines, so that a trailing `//` comment does not eat the bracket
    format!(
        r#"(() => {{
if (location.protocol !== {protocol} || location.hostname !== {hostname} || location.port !== {port}) return '{SENTINEL}';
const __ids = {{ requestId: {request_id}, nonce: {nonce} }};
const __max = {MAX_OUTPUT_CHARS};
const __format = (
{formatter}
);
const __fail = (
{error_formatter}
);
const __internals = window.__TAURI_INTERNALS__;
const __invoke = __internals.invoke.bind(__internals);
(async () => {{
if (!await __invoke('plugin:dev|claim_request', __ids).catch(() => false)) return;
let __payload;
try {{
const __fn = async () => {open}
{code}
{close};
__payload = {{ ok: true, result: __format(await __fn(), __max) }};
}} catch (__err) {{
__payload = __fail(__err, __max);
}}
await __invoke('plugin:dev|submit_result', {{ ...__ids, payload: __payload }}).catch(() => {{}});
}})();
return '{SENTINEL}';
}})()"#
    )
}

/// What the wrapper submits.
#[derive(Deserialize)]
struct Answer {
    ok: bool,
    result: Option<EvalResult>,
    message: Option<String>,
    stack: Option<String>,
    #[serde(default)]
    truncated: bool,
}

fn to_response(answer: Value) -> DevResponse {
    match serde_json::from_value::<Answer>(answer) {
        Ok(Answer {
            ok: true,
            result: Some(result),
            ..
        }) => DevResponse::success(DevPayload::Eval(result)),
        Ok(answer) => DevResponse {
            error_truncated: answer.truncated,
            ..DevResponse::eval_error(answer.message.unwrap_or_default(), answer.stack)
        },
        Err(_) => DevResponse::err("internal_error", "the window's answer is not valid"),
    }
}

/// The WebView's message about a script that did not parse, within the output cap.
fn parse_error(mut message: String) -> DevResponse {
    let cut = message.char_indices().nth(MAX_OUTPUT_CHARS);
    if let Some((end, _)) = cut {
        message.truncate(end);
    }
    DevResponse {
        error_truncated: cut.is_some(),
        ..DevResponse::eval_error(message, None)
    }
}

/// Starts `script`. `Err` is a script that did not parse, so nothing of it ran.
type Started = oneshot::Sender<Result<(), String>>;

#[cfg(target_os = "linux")]
fn start(webview: tauri::webview::PlatformWebview, script: String, started: Started) {
    use webkit2gtk::WebViewExt;

    webview.inner().evaluate_javascript(
        &script,
        None,
        None,
        None::<&gdk::gio::Cancellable>,
        move |result| {
            let _ = started.send(result.map(|_| ()).map_err(|e| e.to_string()));
        },
    );
}

#[cfg(windows)]
fn start(webview: tauri::webview::PlatformWebview, script: String, started: Started) {
    use std::sync::{Arc, Mutex};
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_21;
    use webview2_com::{
        take_pwstr, ExecuteScriptCompletedHandler, ExecuteScriptWithResultCompletedHandler,
    };
    use windows::core::{Interface, HSTRING, PWSTR};

    use crate::dev_cli::lock;

    const SYNTAX: &str = "SyntaxError: the code could not be parsed";

    let started = Arc::new(Mutex::new(Some(started)));
    let report = |started: &Arc<Mutex<Option<Started>>>, result: Result<(), String>| {
        if let Some(tx) = lock(started).take() {
            let _ = tx.send(result);
        }
    };
    let expected = format!("\"{SENTINEL}\"");
    // SAFETY: COM calls on the UI thread (`with_webview`), with pointers to locals.
    let called = unsafe {
        webview.controller().CoreWebView2().and_then(|core| {
            let script = HSTRING::from(script);
            let done = started.clone();
            // The newer interface also tells the exception of a script that did not parse
            if let Ok(core) = core.cast::<ICoreWebView2_21>() {
                let handler = ExecuteScriptWithResultCompletedHandler::create(Box::new(
                    move |status, result| {
                        let outcome = status.and_then(|()| {
                            let Some(result) = result else {
                                return Ok(Err(SYNTAX.to_owned()));
                            };
                            let mut succeeded = windows::core::BOOL::default();
                            result.Succeeded(&mut succeeded)?;
                            if succeeded.as_bool() {
                                return Ok(Ok(()));
                            }
                            let exception = result.Exception()?;
                            let (mut name, mut message) = (PWSTR::null(), PWSTR::null());
                            exception.Name(&mut name)?;
                            exception.Message(&mut message)?;
                            let (name, message) = (take_pwstr(name), take_pwstr(message));
                            Ok(Err(format!("{name}: {message}")))
                        });
                        report(&done, outcome.unwrap_or_else(|e| Err(e.to_string())));
                        Ok(())
                    },
                ));
                core.ExecuteScriptWithResult(&script, &handler)
            } else {
                let handler =
                    ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
                        let outcome = match status {
                            Ok(()) if json == expected => Ok(()),
                            Ok(()) => Err(SYNTAX.to_owned()),
                            Err(e) => Err(e.to_string()),
                        };
                        report(&done, outcome);
                        Ok(())
                    }));
                core.ExecuteScript(&script, &handler)
            }
        })
    };
    if let Err(e) = called {
        report(&started, Err(e.to_string()));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn start(_webview: tauri::webview::PlatformWebview, _script: String, started: Started) {
    let _ = started.send(Err("unsupported platform".to_owned()));
}

async fn execute<R: Runtime>(
    window: &WebviewWindow<R>,
    code: String,
    form: Form,
    id: String,
    nonce: String,
) -> Result<Result<(), String>, Failure> {
    let (tx, rx) = oneshot::channel();
    dispatch(window, move |window, origin| {
        let script = build_eval_wrapper(&code, form, &id, &nonce, &origin);
        window
            .with_webview(move |webview| start(webview, script, tx))
            .map_err(|_| internal("could not dispatch JavaScript"))
    })
    .await?;
    rx.await.map_err(|_| internal("the webview did not answer"))
}

async fn attempt<R: Runtime>(
    app: &AppHandle<R>,
    code: &str,
    form: Form,
    id: &mut String,
) -> Option<DevResponse> {
    let state = app.state::<DevCliState>();
    let pending = &state.pending;
    let failed = |(code, message): Failure| Some(DevResponse::err(code, message));
    let ticket = match pending.register() {
        Ok(ticket) => ticket,
        Err(e) => return failed(e),
    };
    id.clone_from(&ticket.id);
    let window = match main_window(app) {
        Ok(window) => window,
        Err(e) => return failed(e),
    };
    match execute(
        &window,
        code.to_owned(),
        form,
        ticket.id,
        ticket.nonce,
    )
    .await
    {
        Ok(Ok(())) => Some(match ticket.answer.await {
            Ok(answer) => to_response(answer),
            Err(_) => DevResponse::err("internal_error", "the request was dropped"),
        }),
        // Did not parse: try the other form, then report the parser's message
        Ok(Err(_)) if form == Form::Expression => None,
        Ok(Err(message)) => Some(parse_error(message)),
        Err(e) => failed(e),
    }
}

pub async fn run<R: Runtime>(app: &AppHandle<R>, code: &str, timeout_ms: u64) -> DevResponse {
    let mut id = String::new();
    let response = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        match attempt(app, code, Form::Expression, &mut id).await {
            Some(response) => Some(response),
            None => {
                app.state::<DevCliState>().pending.remove(&id);
                attempt(app, code, Form::Block, &mut id).await
            }
        }
    })
    .await;
    app.state::<DevCliState>().pending.remove(&id);
    match response {
        Ok(Some(response)) => response,
        Ok(None) => DevResponse::err("internal_error", "no result"),
        Err(_) => DevResponse::err("timeout", "the code did not finish in time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> tauri::Url {
        tauri::Url::parse("tauri://localhost/").unwrap()
    }

    #[test]
    fn wraps_an_expression_or_statements_on_their_own_lines() {
        let expression =
            build_eval_wrapper("document.title; ", Form::Expression, "id", "n", &origin());
        assert!(expression.contains("const __fn = async () => (\ndocument.title\n);\n"));
        let comment = build_eval_wrapper("1 + 2 // sum", Form::Expression, "id", "n", &origin());
        assert!(comment.contains("(\n1 + 2 // sum\n);\n"));
        let block = build_eval_wrapper("const x = 1; return x;", Form::Block, "id", "n", &origin());
        assert!(block.contains("async () => {\nconst x = 1; return x;\n};\n"));
    }

    #[test]
    fn includes_the_shared_serializer_and_the_sentinel() {
        let script = build_eval_wrapper("1", Form::Expression, "id", "n", &origin());
        assert!(script.contains("function formatEvalValue(value, maxChars)"));
        assert!(script.contains("function formatEvalError(error, maxChars)"));
        assert!(!script.contains("export function"));
        assert!(script.contains(&format!("return '{SENTINEL}';")));
        assert!(!script.contains("new Function"));
    }

    #[test]
    fn the_id_and_nonce_cannot_break_out_of_their_strings() {
        let script = build_eval_wrapper("1", Form::Expression, "a\"};x()//", "b\n", &origin());
        assert!(script.contains(r#"requestId: "a\"};x()//", nonce: "b\n" };"#));
    }

    #[test]
    fn converts_answers() {
        let ok = to_response(serde_json::json!({"ok": true, "result": {
            "type": "number", "json_serializable": true, "value": 3,
            "display": "3", "truncated": false
        }}));
        let DevPayload::Eval(result) = ok.into_result().unwrap() else {
            panic!("not eval");
        };
        assert_eq!(result.value, 3);
        let thrown = to_response(serde_json::json!(
            {"ok": false, "message": "Error: x", "stack": "at y", "truncated": true}
        ));
        assert_eq!(thrown.code.as_deref(), Some("eval_error"));
        assert_eq!(thrown.message.as_deref(), Some("Error: x"));
        assert_eq!(thrown.stack.as_deref(), Some("at y"));
        assert!(thrown.error_truncated);
    }

    #[test]
    fn caps_the_message_of_a_parse_error() {
        let short = parse_error("SyntaxError: Unexpected token".to_owned());
        assert_eq!(
            short.message.as_deref(),
            Some("SyntaxError: Unexpected token")
        );
        assert!(!short.error_truncated);
        let long = parse_error("あ".repeat(MAX_OUTPUT_CHARS + 1));
        assert_eq!(long.message.unwrap().chars().count(), MAX_OUTPUT_CHARS);
        assert!(long.error_truncated);
    }
}
