//! An app that starts again after an update (the mock runtime, without a display): its windows take the places they
//! had, one that is not made soon is no longer minimized, and a later start does not come back from the same quit. The
//! manifest that the executable needs on Windows comes from `build.rs`.
#![cfg(any(windows, target_os = "linux"))]

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_update_restart::{RestoredWindow, UpdateRestartExt};

const APP_ID: &str = "kit-restore-test";

#[test]
fn an_app_that_starts_again_gets_its_windows_back_once() {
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

    // As the app that quit a moment ago wrote it
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let saved = json!({
        "savedAtMs": u64::try_from(now.as_millis()).unwrap(),
        "launch": [
            { "label": "main", "visible": true },
            { "label": "tool", "visible": false },
            { "label": "later", "visible": true }
        ],
        "windows": {
            "main": {
                "geometry": {
                    "visible": true, "maximized": false, "minimized": true, "size": null, "position": null
                },
                "keep": "draft"
            },
            "tool": {
                "geometry": {
                    "visible": false, "maximized": false, "minimized": false, "size": [800, 600],
                    "position": [10, 20]
                }
            },
            "later": {
                "geometry": {
                    "visible": true, "maximized": false, "minimized": true, "size": [640, 480],
                    "position": [30, 40]
                }
            }
        }
    });
    let file = home
        .path()
        .join(APP_ID)
        .join("local")
        .join("update-restart.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, saved.to_string()).unwrap();
    let read = || -> Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().identifier = "works.3pino.tauri-kit.update-restart-restore-test".into();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_update_restart::init(APP_ID))
        .build(context)
        .expect("app");
    let window = |label: &str, visible| RestoredWindow {
        label: label.to_owned(),
        visible,
    };
    let restored = [
        window("main", true),
        window("tool", false),
        window("later", true),
    ];
    assert_eq!(app.update_restart().restored().unwrap(), restored);
    for label in ["main", "tool"] {
        WebviewWindowBuilder::new(&app, label, WebviewUrl::default())
            .build()
            .expect("window");
    }
    // Each window took its place as it was made. The start is not over yet
    let left = read();
    assert!(left["windows"]["main"].get("geometry").is_none(), "{left}");
    assert!(left["windows"].get("tool").is_none(), "{left}");
    assert!(left.get("launch").is_some(), "{left}");
    assert_eq!(
        left["windows"]["later"]["geometry"]["minimized"], true,
        "{left}"
    );

    // Runs until the last window is destroyed: once the window that was never made is no longer to be minimized
    let handle = app.handle().clone();
    let saved_at = file.clone();
    let started = Instant::now();
    app.run(move |app, event| {
        if let RunEvent::Ready = event {
            let (app, file) = (app.clone(), saved_at.clone());
            std::thread::spawn(move || {
                let minimized = || {
                    let saved: Value =
                        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
                    saved["windows"]["later"]["geometry"]["minimized"] == true
                };
                while minimized() && started.elapsed() < Duration::from_secs(60) {
                    std::thread::sleep(Duration::from_millis(200));
                }
                for window in app.webview_windows().values() {
                    window.destroy().unwrap();
                }
            });
        }
    });
    // Not at once: the windows of the start are still made after the app is up
    assert!(started.elapsed() >= Duration::from_secs(9));
    let left = read();
    assert!(left.get("launch").is_none(), "{left}");
    assert_eq!(
        left["windows"]["later"]["geometry"],
        json!({
            "visible": true, "maximized": false, "minimized": false, "size": [640, 480], "position": [30, 40]
        }),
        "{left}"
    );
    assert_eq!(left["windows"]["main"]["keep"], "draft", "{left}");
    // This start still is the restored one
    assert_eq!(handle.update_restart().restored().unwrap(), restored);
}
