//! The workaround for tauri-apps/tao#1470 through the public API, in a real Tauri app (the mechanism itself is
//! tested in `src/window_drag.rs`). The manifest that the executable needs comes from `build.rs`.
#![cfg(windows)]

use std::{
    io::Write,
    time::{Duration, Instant},
};

use tauri::{WebviewUrl, WebviewWindowBuilder};
use tauri_kit::BuilderExt;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, PostMessageW, TranslateMessage, MSG, PM_REMOVE, WM_APP, WM_NCLBUTTONDOWN,
    },
};

/// `startDragging` with no button pressed (a quick click: the request arrives after the release) must not stop
/// the next one
#[test]
fn a_drag_after_the_button_is_released_does_not_block_later_drags() {
    // A move loop that waits for a button release would hang the test
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(120));
        let _ = writeln!(std::io::stdout(), "window_drag: the app test did not finish");
        std::process::exit(1);
    });

    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().identifier = "works.3pino.tauri-kit.window-drag-test".into();
    let app = tauri::Builder::default()
        .any_thread()
        .with_window_drag_fix()
        .build(context)
        .expect("app");
    let window = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
        .decorations(false)
        .build()
        .expect("window");
    let hwnd = HWND(window.hwnd().expect("hwnd").0);

    for drag in 1..=2 {
        window.start_dragging().expect("start_dragging");
        assert_eq!(dispatch_posted(hwnd), 1, "drag {drag} was dropped");
    }
}

/// Dispatches this thread's messages up to a marker posted now, and counts the `WM_NCLBUTTONDOWN` for `target`
/// among them
fn dispatch_posted(target: HWND) -> usize {
    const MARKER: u32 = WM_APP + 0x1470;
    // SAFETY: posts to a window of this thread
    unsafe { PostMessageW(Some(target), MARKER, WPARAM(0), LPARAM(0)) }.expect("post");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut posted = 0;
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        // SAFETY: `msg` is filled by the call before it is read
        unsafe {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                std::thread::yield_now();
                continue;
            }
            if msg.hwnd == target && msg.message == MARKER {
                return posted;
            }
            if msg.hwnd == target && msg.message == WM_NCLBUTTONDOWN {
                posted += 1;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    panic!("the marker did not arrive");
}
