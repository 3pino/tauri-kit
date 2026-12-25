//! The plugin in a Tauri app (the mock runtime, without a display), asked over the real endpoint. The manifest that the
//! executable needs on Windows comes from `build.rs`.
#![cfg(any(windows, target_os = "linux"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use tauri::{WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_update_restart::{PrepareOutcome, Saved, UpdateRestartExt, WorkKind, client};

const APP_ID: &str = "kit-update-test";

#[test]
fn an_app_answers_saves_and_goes_on() {
    // Nothing of the user's is read or written. Set before any other thread of this test binary starts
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

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().identifier = "works.3pino.tauri-kit.update-restart-test".into();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_update_restart::init(APP_ID))
        .build(context)
        .expect("app");
    WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
        .build()
        .expect("window");

    let update = app.update_restart();
    update.on_save("page", |_| {
        Ok(Saved {
            state: Some(json!("settings")),
            keep: None,
        })
    });
    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = interrupted.clone();
    update.on_interrupt(move |_| {
        flag.store(true, Ordering::SeqCst);
        Ok(())
    });
    let call = update.begin(WorkKind::Call);
    let file = home
        .path()
        .join(APP_ID)
        .join("local")
        .join("update-restart.json");

    tauri::async_runtime::block_on(async {
        let status = client::status(APP_ID).await.expect("status");
        assert_eq!(status.app_id, APP_ID);
        assert_eq!(status.pid, std::process::id());
        assert!(status.window_visible);
        assert_eq!(status.work.len(), 1);
        assert_eq!(status.work[0].kind, "call");
        let asked = client::exit(APP_ID, None).await;
        assert!(matches!(asked, Ok(client::Exit::Confirm(_))), "{asked:?}");

        let asked = update.prepare(None).await;
        assert!(matches!(asked, PrepareOutcome::Confirm { .. }), "{asked:?}");
        assert!(!file.exists(), "nothing is done without a confirmation");
        assert_eq!(
            update.prepare(Some(&status.mark)).await,
            PrepareOutcome::Ready
        );
        assert!(interrupted.load(Ordering::SeqCst));
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(written.contains("settings"), "{written}");

        // Waiting for the installer: nothing else closes the app
        let refused = client::exit(APP_ID, Some(&status.mark)).await;
        assert!(
            matches!(&refused, Err(client::Error::Refused { code, .. }) if code == "busy"),
            "{refused:?}"
        );

        update.abort();
        assert!(!file.exists());
        let status = client::status(APP_ID).await.expect("status");
        assert!(!status.closing);
    });
    drop(call);
}
