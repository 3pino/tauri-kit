//! Developer CLI plugin (`screenshot`, `mobile`, `dom`, `eval`) for desktop 3pino Works apps.
//!
//! Usage in an app:
//!
//! ```ignore
//! #[cfg(any(windows, target_os = "linux"))]
//! let builder = builder.plugin(tauri_plugin_dev::init("myapp"));
//! ```
//!
//! Add `dev:default` to `src-tauri/capabilities/*.json`, and start `startDevCliBridge` from
//! `@3pino/app-kit-web/dev` in the WebView. On non-desktop targets (Android, iOS, macOS), the
//! plugin is a no-op so it does not break cross-platform builds.

#[cfg(any(windows, target_os = "linux"))]
mod dev_cli;
#[cfg(any(windows, target_os = "linux"))]
mod dev_eval;
#[cfg(any(windows, target_os = "linux"))]
mod dev_screenshot;

#[cfg(any(windows, target_os = "linux"))]
pub use dev_cli::DevCliState;

#[cfg(any(windows, target_os = "linux"))]
#[tauri::command]
fn claim_request<R: tauri::Runtime>(
    window: tauri::WebviewWindow<R>,
    state: tauri::State<'_, DevCliState>,
    request_id: String,
    nonce: String,
) -> bool {
    dev_cli::claim_request(window, state, request_id, nonce)
}

#[cfg(any(windows, target_os = "linux"))]
#[tauri::command]
fn submit_result(
    state: tauri::State<'_, DevCliState>,
    request_id: String,
    nonce: String,
    payload: serde_json::Value,
) -> Result<(), String> {
    dev_cli::submit_result(state, request_id, nonce, payload)
}

#[cfg(any(windows, target_os = "linux"))]
pub fn init<R: tauri::Runtime>(app_id: impl Into<String>) -> tauri::plugin::TauriPlugin<R> {
    use tauri::Manager;

    let app_id = app_id.into();
    tauri::plugin::Builder::<R>::new("dev")
        .invoke_handler(tauri::generate_handler![claim_request, submit_result])
        .setup(move |app, _api| {
            app.manage(DevCliState::default());
            dev_cli::start(app, app_id.clone());
            Ok(())
        })
        .on_event(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(state) = app.try_state::<DevCliState>() {
                    state.shutdown();
                }
            }
        })
        .build()
}

#[cfg(not(any(windows, target_os = "linux")))]
#[tauri::command]
fn claim_request(_request_id: String, _nonce: String) -> bool {
    false
}

#[cfg(not(any(windows, target_os = "linux")))]
#[tauri::command]
fn submit_result(
    _request_id: String,
    _nonce: String,
    _payload: serde_json::Value,
) -> Result<(), String> {
    Err("not supported on this platform".to_owned())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn init<R: tauri::Runtime>(_app_id: impl Into<String>) -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::<R>::new("dev")
        .invoke_handler(tauri::generate_handler![claim_request, submit_result])
        .build()
}
