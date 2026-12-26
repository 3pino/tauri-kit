//! The commands of the webview (`plugin:update-restart|<name>`).

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::{Runtime, State, Webview};

use crate::hooks::HookRequest;
use crate::protocol::WorkKind;
use crate::restore::Saved;
use crate::state::UpdateRestart;

#[tauri::command]
pub(crate) fn set_work<R: Runtime>(
    webview: Webview<R>,
    update: State<'_, UpdateRestart<R>>,
    kind: WorkKind,
    active: bool,
) {
    update.0.works.set_window(webview.label(), kind, active);
}

/// Whether this webview holds what must not be lost (`keep`): while it does, the app does not close without the
/// answer of its save hook, however late.
#[tauri::command]
pub(crate) fn set_keep<R: Runtime>(
    webview: Webview<R>,
    update: State<'_, UpdateRestart<R>>,
    active: bool,
) {
    update.0.hooks.set_keep(webview.label(), active);
}

#[derive(Debug, Serialize)]
pub struct Restore {
    /// This start brings back the app that quit for an update
    restored: bool,
    state: Option<Value>,
    keep: Option<Value>,
}

/// Registers the save and interrupt hooks of this webview and returns what it saved before the restart, each value
/// once. `on_request` gets a request for each hook, answered with `finish_hook`: a save is answered after what this
/// returned has been applied, as the answer is what the next start brings back.
#[tauri::command]
pub(crate) fn set_hooks<R: Runtime>(
    webview: Webview<R>,
    update: State<'_, UpdateRestart<R>>,
    save: bool,
    interrupt: bool,
    on_request: Channel<HookRequest>,
) -> Restore {
    let send = Arc::new(move |request: HookRequest| on_request.send(request).is_ok());
    // Registered before taking: an app that closes from here on asks this webview to save, and what is taken while it
    // already closes stays for the next start
    update
        .0
        .hooks
        .register(webview.label(), save, interrupt, send);
    let Saved { state, keep } = update.0.store.take_window(webview.label());
    if keep.is_some() {
        // Before the webview says so itself
        update.0.hooks.set_keep(webview.label(), true);
    }
    Restore {
        restored: update.0.store.launch().is_some(),
        state,
        keep,
    }
}

/// What this webview holds while it is in the background, where it may not run: saved in its place if it does not say
/// that it got a save request (`ack_hook`). `None` withdraws it, as when the webview is in front again or what it holds
/// is changing.
#[tauri::command]
pub(crate) fn set_snapshot<R: Runtime>(
    webview: Webview<R>,
    update: State<'_, UpdateRestart<R>>,
    saved: Option<Saved>,
) {
    update.0.hooks.set_snapshot(webview.label(), saved);
}

/// The webview got the request `id` of `set_hooks`: its answer is waited for.
#[tauri::command]
pub(crate) fn ack_hook<R: Runtime>(
    webview: Webview<R>,
    update: State<'_, UpdateRestart<R>>,
    id: u64,
) {
    update.0.hooks.received(webview.label(), id);
}

/// The answer to a request of `set_hooks`. `keep_failed` names what must not be lost and could not be saved, with why:
/// the app then does not close.
#[tauri::command]
pub(crate) fn finish_hook<R: Runtime>(
    webview: Webview<R>,
    update: State<'_, UpdateRestart<R>>,
    id: u64,
    saved: Option<Saved>,
    error: Option<String>,
    keep_failed: Option<String>,
) -> Result<(), String> {
    let answer = match (keep_failed, error) {
        (Some(what), _) => {
            update.0.hooks.set_keep(webview.label(), true);
            Err(format!("cannot save {what}"))
        }
        (None, Some(error)) => Err(error),
        (None, None) => Ok(saved.unwrap_or_default()),
    };
    if update.0.hooks.finish(webview.label(), id, answer) {
        Ok(())
    } else {
        Err("no such request".to_owned())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;
    use tauri::ipc::InvokeResponseBody;
    use tauri::test::MockRuntime;
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

    use super::*;
    use crate::logging::Log;
    use crate::restore::Store;
    use crate::state::{Shared, now_ms};

    /// The commands as a webview calls them
    #[test]
    fn a_window_that_restored_or_cannot_save_what_it_keeps_keeps_the_app_open() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-restart.json");
        // As the version before left it
        let draft = Saved {
            state: None,
            keep: Some(json!("draft")),
        };
        let windows = BTreeMap::from([("main".to_owned(), draft)]);
        Store::load(Some(file.clone()), now_ms())
            .write(now_ms(), None, windows, BTreeMap::new())
            .unwrap();

        let app = tauri::test::mock_app();
        let shared = Arc::new(Shared::<MockRuntime>::new(
            app.handle().clone(),
            "kit-commands-test".to_owned(),
            Some(file),
            Log::default(),
        ));
        app.manage(UpdateRestart(shared.clone()));
        let window = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
            .build()
            .expect("window");
        let webview = || window.as_ref().clone();

        let (asked, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let on_request = Channel::new(move |body| {
            if let InvokeResponseBody::Json(json) = body {
                let request: Value = serde_json::from_str(&json).unwrap();
                let _ = asked.send(request["id"].as_u64().unwrap());
            }
            Ok(())
        });
        let restored = set_hooks(webview(), app.state(), true, false, on_request);
        assert_eq!(restored.keep, Some(json!("draft")));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            // No answer, after what was to keep was given back
            assert!(shared.save_now(None).await.is_err());
            requests.recv().await.expect("asked");

            // No answer, but it said what it holds before it stopped running
            let held = Saved {
                state: None,
                keep: Some(json!("draft")),
            };
            set_snapshot(webview(), app.state(), Some(held));
            assert!(shared.save_now(None).await.is_ok());
            requests.recv().await.expect("asked");

            // It runs (it says that it got the request), so it has to answer
            let (saved, ()) = tokio::join!(shared.save_now(None), async {
                let id = requests.recv().await.expect("asked");
                ack_hook(webview(), app.state(), id);
            });
            assert!(saved.is_err());
            set_snapshot(webview(), app.state(), None);

            // Nothing to keep any more: it closes without an answer
            set_keep(webview(), app.state(), false);
            assert!(shared.save_now(None).await.is_ok());
            requests.recv().await.expect("asked");

            // It answers that something could not be saved
            let (saved, answered) = tokio::join!(shared.save_now(None), async {
                let id = requests.recv().await.expect("asked");
                let failed = Some("draft".to_owned());
                finish_hook(webview(), app.state(), id, None, None, failed)
            });
            assert_eq!(answered, Ok(()));
            assert!(saved.is_err());
        });
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) mod desktop {
    use serde::Serialize;
    use tauri::ipc::Channel;
    use tauri::{AppHandle, ResourceId, Runtime, State, Webview};

    use crate::desktop::{InstallOutcome, RestartOutcome};
    use crate::protocol::{PrepareOutcome, Status};
    use crate::state::{UpdateRestart, UpdateRestartExt};

    /// The progress of `download_deb`, in the shape of the updater plugin's.
    #[derive(Debug, Clone, Serialize)]
    #[serde(tag = "event", content = "data")]
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub enum DownloadEvent {
        #[serde(rename_all = "camelCase")]
        Started {
            content_length: Option<u64>,
        },
        #[serde(rename_all = "camelCase")]
        Progress {
            chunk_length: usize,
        },
        Finished,
    }

    #[cfg(not(target_os = "linux"))]
    const LINUX_ONLY: &str = "installing a deb is for Linux";

    // These take the app and not the state: an argument must name the runtime
    #[tauri::command]
    pub(crate) async fn status<R: Runtime>(app: AppHandle<R>) -> Result<Status, String> {
        Ok(app.update_restart().status())
    }

    #[tauri::command]
    pub(crate) async fn prepare<R: Runtime>(
        app: AppHandle<R>,
        confirmed: Option<String>,
    ) -> Result<PrepareOutcome, String> {
        let update = app.update_restart();
        let outcome = update.prepare(confirmed.as_deref()).await;
        outcome.map_err(|e| e.to_string())
    }

    #[tauri::command]
    pub(crate) fn abort<R: Runtime>(app: AppHandle<R>) {
        app.update_restart().abort();
    }

    #[tauri::command]
    pub(crate) async fn restart<R: Runtime>(
        app: AppHandle<R>,
        confirmed: Option<String>,
    ) -> Result<RestartOutcome, String> {
        let update = app.update_restart();
        let outcome = update.restart(confirmed.as_deref()).await;
        outcome.map_err(|e| e.to_string())
    }

    /// Downloads and verifies the deb of the updater's `Update` `rid` (the webview's `check()`), for `install_deb`.
    #[tauri::command]
    pub(crate) async fn download_deb<R: Runtime>(
        webview: Webview<R>,
        rid: ResourceId,
        on_event: Channel<DownloadEvent>,
    ) -> Result<ResourceId, String> {
        #[cfg(target_os = "linux")]
        {
            use tauri::Manager;

            let update = webview
                .resources_table()
                .get::<tauri_plugin_updater::Update>(rid)
                .map_err(|e| e.to_string())?;
            let mut started = false;
            let bytes = update
                .download(
                    |chunk_length, content_length| {
                        if !started {
                            started = true;
                            let _ = on_event.send(DownloadEvent::Started { content_length });
                        }
                        let _ = on_event.send(DownloadEvent::Progress { chunk_length });
                    },
                    || {
                        let _ = on_event.send(DownloadEvent::Finished);
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
            crate::deb::check(&bytes)?;
            Ok(webview.resources_table().add(crate::deb::Package(bytes)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (webview, rid, on_event);
            Err(LINUX_ONLY.to_owned())
        }
    }

    #[tauri::command]
    pub(crate) async fn install_deb<R: Runtime>(
        webview: Webview<R>,
        update: State<'_, UpdateRestart<R>>,
        rid: ResourceId,
        confirmed: Option<String>,
    ) -> Result<InstallOutcome, String> {
        #[cfg(target_os = "linux")]
        {
            use tauri::Manager;

            let package = webview
                .resources_table()
                .get::<crate::deb::Package>(rid)
                .map_err(|e| e.to_string())?;
            update
                .0
                .clone()
                .install_deb(package, confirmed.as_deref())
                .await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (webview, update, rid, confirmed);
            Err(LINUX_ONLY.to_owned())
        }
    }
}
