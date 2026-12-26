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

/// The answer to a request of `set_hooks`. `keep_failed` names what must not be lost and could not be saved: the app
/// then does not close.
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
            Err(format!("cannot save what must not be lost: {what}"))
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
