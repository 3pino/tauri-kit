//! The main window is written while the app runs, with real windows and the plugin that restores it (the rules are
//! tested in `src/window_keep.rs`). The manifest that the executable needs comes from `build.rs`.
#![cfg(windows)]

use std::{
    io::Write,
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::Path,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tauri_kit::BuilderExt;

/// Longer than the window has to stay unchanged before it is written
const QUIET: Duration = Duration::from_secs(3);

#[test]
fn the_main_window_is_written_while_the_app_runs() {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(180));
        let _ = writeln!(std::io::stdout(), "window_keep: the app test did not finish");
        std::process::exit(1);
    });

    let dir = tempfile::tempdir().expect("folder");
    let file = dir.path().join("window-state.json");
    // As an earlier run left it
    std::fs::write(&file, json!({"main": entry(620, 460, 80, 60, false)}).to_string()).expect("file");

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().identifier = "works.3pino.tauri-kit.window-keep-test".into();
    let app = tauri::Builder::default()
        .any_thread()
        .with_window_state_at(&file)
        // As an app that stays in the tray
        .on_window_event(|window, event| {
            if let (WindowEvent::CloseRequested { api, .. }, "main") = (event, window.label()) {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(context)
        .expect("app");
    let window = |label: &str| WebviewWindowBuilder::new(&app, label, WebviewUrl::default()).build().expect("window");
    let (main, other) = (window("main"), window("other"));
    assert_eq!(main.inner_size().expect("size"), PhysicalSize::new(620, 460));
    assert_eq!(main.outer_position().expect("position"), PhysicalPosition::new(80, 60));

    let handle = app.app_handle().clone();
    let path = file.clone();
    let steps = std::thread::spawn(move || {
        let result = catch_unwind(AssertUnwindSafe(|| steps(&main, &other, &path)));
        handle.exit(0);
        if let Err(panic) = result {
            resume_unwind(panic);
        }
    });
    app.run_return(|_, _| {});
    steps.join().expect("steps");

    // The plugin wrote at exit what the minimized window reported (not maximized); the last write is the right one
    assert_eq!(main_entry(&file), entry(640, 480, 60, 40, true));
}

fn steps(main: &WebviewWindow, other: &WebviewWindow, file: &Path) {
    let usual = entry(640, 480, 60, 40, false);
    main.set_size(PhysicalSize::new(640, 480)).expect("size");
    main.set_position(PhysicalPosition::new(60, 40)).expect("position");
    becomes(file, &usual);

    other.set_size(PhysicalSize::new(320, 300)).expect("size");
    other.set_position(PhysicalPosition::new(200, 200)).expect("position");
    stays(file, &usual);

    main.maximize().expect("maximize");
    becomes(file, &entry(640, 480, 60, 40, true));
    main.unmaximize().expect("unmaximize");
    becomes(file, &usual);

    main.minimize().expect("minimize");
    stays(file, &usual);
    main.unminimize().expect("unminimize");
    stays(file, &usual);

    main.set_fullscreen(true).expect("full screen");
    stays(file, &usual);
    main.set_fullscreen(false).expect("leave full screen");
    stays(file, &usual);

    main.set_position(PhysicalPosition::new(-30000, -30000)).expect("off screen");
    stays(file, &usual);
    main.set_position(PhysicalPosition::new(60, 40)).expect("back");
    stays(file, &usual);

    // Closed to the tray right after a change: the window is hidden when the change settles
    main.set_size(PhysicalSize::new(700, 500)).expect("size");
    main.close().expect("close");
    let closed = entry(700, 500, 60, 40, false);
    becomes(file, &closed);
    main.set_position(PhysicalPosition::new(120, 90)).expect("moved while hidden");
    stays(file, &closed);

    main.show().expect("show");
    main.set_position(PhysicalPosition::new(60, 40)).expect("position");
    main.set_size(PhysicalSize::new(640, 480)).expect("size");
    becomes(file, &usual);

    main.maximize().expect("maximize");
    becomes(file, &entry(640, 480, 60, 40, true));
    main.minimize().expect("minimize");
    stays(file, &entry(640, 480, 60, 40, true));
}

fn entry(width: u32, height: u32, x: i32, y: i32, maximized: bool) -> Value {
    json!({
        "width": width, "height": height, "x": x, "y": y, "prev_x": x, "prev_y": y,
        "maximized": maximized, "visible": true, "decorated": true, "fullscreen": false
    })
}

fn main_entry(file: &Path) -> Value {
    let bytes = std::fs::read(file).unwrap_or_default();
    serde_json::from_slice::<Value>(&bytes).map_or(Value::Null, |mut all| all["main"].take())
}

fn becomes(file: &Path, expected: &Value) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while main_entry(file) != *expected && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(main_entry(file), *expected);
}

fn stays(file: &Path, expected: &Value) {
    std::thread::sleep(QUIET);
    assert_eq!(main_entry(file), *expected);
}
