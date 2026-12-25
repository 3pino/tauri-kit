//! The plugin in a Tauri app (the mock runtime, without a display), asked over the real endpoint. The manifest that the
//! executable needs on Windows comes from `build.rs`.
#![cfg(any(windows, target_os = "linux"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::json;
use tauri::{WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_update_restart::{PrepareOutcome, Saved, UpdateRestartExt, WorkKind, client};

const APP_ID: &str = "kit-update-test";
/// Set in this process, so that a test binary that the app restarts does not run the test again
const RUNNING: &str = "KIT_UPDATE_TEST_RUNNING";

#[test]
fn an_app_answers_saves_and_restarts_when_its_installer_does_not_start() {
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
    context.config_mut().identifier = "works.3pino.tauri-kit.update-restart-test".into();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_update_restart::init(APP_ID))
        .build(context)
        .expect("app");
    WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
        .build()
        .expect("window");

    let update = app.update_restart();
    let saves = Arc::new(AtomicUsize::new(0));
    let count = saves.clone();
    update.on_save("page", move |_| {
        let save = count.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Saved {
            state: Some(json!(format!("save {save}"))),
            keep: Some(json!("draft")),
        })
    });
    let interrupts = Arc::new(AtomicUsize::new(0));
    let count = interrupts.clone();
    update.on_interrupt(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    let call = update.begin(WorkKind::Call);
    let file = home
        .path()
        .join(APP_ID)
        .join("local")
        .join("update-restart.json");
    let written = || std::fs::read_to_string(&file).unwrap();

    tauri::async_runtime::block_on(async {
        let status = client::status(APP_ID).await.expect("status");
        assert_eq!(status.app_id, APP_ID);
        assert_eq!(status.pid, std::process::id());
        assert!(status.window_visible);
        assert_eq!(status.work.len(), 1);
        assert_eq!(status.work[0].kind, "call");
        let asked = client::exit(APP_ID, None).await;
        assert!(matches!(asked, Ok(client::Exit::Confirm(_))), "{asked:?}");

        let asked = update.prepare(None).await.unwrap();
        assert!(matches!(asked, PrepareOutcome::Confirm { .. }), "{asked:?}");
        assert!(!file.exists(), "nothing is done without a confirmation");

        // A folder is where the file goes: what must not be lost cannot be written, and the app goes on
        std::fs::create_dir_all(&file).unwrap();
        assert!(update.prepare(Some(&status.mark)).await.is_err());
        assert_eq!(interrupts.load(Ordering::SeqCst), 0);
        assert!(!client::status(APP_ID).await.expect("status").closing);
        std::fs::remove_dir(&file).unwrap();

        let prepared = update.prepare(Some(&status.mark)).await.unwrap();
        assert_eq!(prepared, PrepareOutcome::Ready);
        assert_eq!(interrupts.load(Ordering::SeqCst), 1);
        assert!(written().contains("save 2"), "{}", written());

        // Waiting for the installer: nothing else closes the app
        let refused = client::exit(APP_ID, Some(&status.mark)).await;
        assert!(
            matches!(&refused, Err(client::Error::Refused { code, .. }) if code == "busy"),
            "{refused:?}"
        );

        // Preparing again asks about new work and saves again
        let _transfer = update.begin(WorkKind::Transfer);
        let asked = update.prepare(Some(&status.mark)).await.unwrap();
        let PrepareOutcome::Confirm { status: now } = asked else {
            panic!("new work: {asked:?}");
        };
        let prepared = update.prepare(Some(&now.mark)).await.unwrap();
        assert_eq!(prepared, PrepareOutcome::Ready);
        assert!(written().contains("save 3"), "{}", written());

        // The installer did not start: the app saves once more and restarts, without asking
        update.abort();
        tokio::time::timeout(Duration::from_secs(60), restarting.recv())
            .await
            .expect("asked to restart");
        assert_eq!(interrupts.load(Ordering::SeqCst), 3);
        assert!(written().contains("save 4"), "{}", written());
        assert!(written().contains("draft"), "{}", written());
        assert!(client::status(APP_ID).await.expect("status").closing);
    });
    drop(call);
}
