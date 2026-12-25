//! `abort` when what must not be lost can no longer be saved (the mock runtime, without a display): after `prepare` the
//! installer has taken away the tray and single instance, so the app restarts anyway. The manifest that the executable
//! needs on Windows comes from `build.rs`.
#![cfg(any(windows, target_os = "linux"))]

use std::time::Duration;

use serde_json::json;
use tauri_plugin_update_restart::{PrepareOutcome, Saved, UpdateRestartExt};

const APP_ID: &str = "kit-abort-test";
/// Set in this process, so that a test binary that the app restarts does not run the test again
const RUNNING: &str = "KIT_ABORT_TEST_RUNNING";

#[test]
fn an_app_that_cannot_save_after_prepare_still_restarts() {
    assert!(std::env::var_os(RUNNING).is_none(), "the app restarted");
    // Nothing of the user's is read or written. Set before any other thread of this test binary starts
    std::env::set_var(RUNNING, "1");
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("THREEPINO_WORKS_HOME", home.path());
    #[cfg(unix)]
    let _runtime = {
        use std::os::unix::fs::PermissionsExt;
        let runtime = tempfile::tempdir().unwrap();
        std::fs::set_permissions(runtime.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", runtime.path());
        runtime
    };

    // The mock runtime can neither quit nor restart: asking it to panics, on the task that asks
    let (asked, mut restarting) = tokio::sync::mpsc::unbounded_channel();
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info
            .location()
            .is_some_and(|at| at.file().ends_with("mock_runtime.rs"))
        {
            let _ = asked.send(());
        } else {
            report(info);
        }
    }));

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().identifier = "works.3pino.tauri-kit.update-restart-abort-test".into();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_update_restart::init(APP_ID))
        .build(context)
        .expect("app");
    let update = app.update_restart();
    update.on_save("page", |_| {
        Ok(Saved {
            state: None,
            keep: Some(json!("draft")),
        })
    });
    let file = home
        .path()
        .join(APP_ID)
        .join("local")
        .join("update-restart.json");

    tauri::async_runtime::block_on(async {
        let prepared = update.prepare(None).await.unwrap();
        assert_eq!(prepared, PrepareOutcome::Ready);

        // A folder is where the file goes: nothing can be written there any more
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(&file).unwrap();
        update.abort();
        tokio::time::timeout(Duration::from_secs(60), restarting.recv())
            .await
            .expect("asked to restart");
    });
}
