//! Workaround for [tauri-apps/tao#1470](https://github.com/tauri-apps/tao/issues/1470): on Windows, a window can
//! no longer be dragged after a quick click or tap on its drag region.
//!
//! In tao 0.37.3 and later (0.38, which Tauri 2.13 uses, included), `start_dragging` (which
//! `data-tauri-drag-region` calls) sets a `dragging` flag when it posts `WM_NCLBUTTONDOWN`, drops further
//! requests while the flag is set, and clears it only on `WM_EXITSIZEMOVE`. When the button is already released
//! as the message is handled, Windows starts no move/size loop, so `WM_EXITSIZEMOVE` never comes and every later
//! drag is dropped.
//!
//! The move/size loop runs inside the window procedure of `WM_NCLBUTTONDOWN`. The subclass here sees that call
//! return, and when no loop has ended meanwhile, it sends `WM_EXITSIZEMOVE` itself, which makes tao clear the
//! flag. The drag itself is started by the same code as without it.
//!
//! Remove this module and `BuilderExt::with_window_drag_fix` once the apps use a tao with the fix
//! ([tauri-apps/tao#1472](https://github.com/tauri-apps/tao/pull/1472), not merged when this was written).
//! Remove its tests too: `tests/window_drag.rs`, their dev-dependencies and `rustc-link-arg-tests` in `build.rs`.

use std::cell::Cell;

use tauri::{plugin::TauriPlugin, Runtime};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            SendMessageW, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, WM_EXITSIZEMOVE, WM_NCDESTROY,
            WM_NCLBUTTONDOWN,
        },
    },
};

/// Tells this subclass apart from the others on a window (the function and the id together are unique)
const SUBCLASS_ID: usize = 1;

thread_local! {
    /// How many `WM_EXITSIZEMOVE` the subclassed windows of this thread have received
    static EXITS: Cell<u32> = const { Cell::new(0) };
}

/// Subclasses every window of the app
pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri::plugin::Builder::<R>::new("tauri-kit-window-drag")
        .on_window_ready(|window| {
            let target = window.clone();
            // A window can only be subclassed from its own thread (the main thread)
            let _ = window.run_on_main_thread(move || {
                if let Ok(hwnd) = target.hwnd() {
                    attach(HWND(hwnd.0));
                }
            });
        })
        .build()
}

/// `hwnd` must be a window of the calling thread
fn attach(hwnd: HWND) {
    // SAFETY: the subclass keeps no data, and removes itself when the window is destroyed
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0);
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: the system calls this with the arguments of a message for `hwnd`
    unsafe {
        match msg {
            WM_EXITSIZEMOVE => EXITS.set(EXITS.get().wrapping_add(1)),
            WM_NCLBUTTONDOWN if starts_move_or_resize(wparam) => {
                let before = EXITS.get();
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                if EXITS.get() == before {
                    // No loop ran, so none will end: tao would wait for it and drop every later drag
                    SendMessageW(hwnd, WM_EXITSIZEMOVE, None, None);
                }
                return result;
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// The hit tests that `drag_window` and `drag_resize_window` post: the caption, an edge or a corner
fn starts_move_or_resize(wparam: WPARAM) -> bool {
    let hit = wparam.0 as u32;
    hit == HTCAPTION || (HTLEFT..=HTBOTTOMRIGHT).contains(&hit)
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        sync::atomic::{AtomicBool, Ordering},
        sync::Arc,
        time::{Duration, Instant},
    };

    use tauri_runtime_wry::tao::{
        event_loop::{EventLoop, EventLoopBuilder},
        platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows},
        window::{Window, WindowBuilder},
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, PostMessageW, TranslateMessage, MSG, PM_REMOVE, WM_APP,
    };

    use super::*;

    /// Drags asked for while no button is pressed (a quick click: the request arrives after the release) must
    /// not stop later drags. Uses real windows of the tao that Tauri uses.
    #[test]
    fn a_drag_after_the_button_is_released_does_not_block_later_drags() {
        let _watchdog = Watchdog::start(Duration::from_secs(60));
        let event_loop: EventLoop<()> = EventLoopBuilder::new().with_any_thread(true).build();

        // Without the workaround, to see that this reproduces tao#1470 here
        let plain = window(&event_loop);
        report(if drag_twice(&plain) == 1 {
            "window_drag: without the workaround, tao drops the second drag (tauri-apps/tao#1470)"
        } else {
            "::warning::window_drag: tao no longer drops the second drag; remove tauri-kit's window_drag"
        });

        let fixed = window(&event_loop);
        attach(hwnd(&fixed));
        assert_eq!(drag_twice(&fixed), 2, "the second drag was dropped");

        // When a move/size loop ends inside `WM_NCLBUTTONDOWN`, no second `WM_EXITSIZEMOVE` is sent
        let looped = window(&event_loop);
        // Installed first, so that it runs after the workaround: ends the "loop" as Windows does
        // SAFETY: a window of this thread
        unsafe {
            let _ = SetWindowSubclass(hwnd(&looped), Some(end_loop_proc), SUBCLASS_ID, 0);
        }
        attach(hwnd(&looped));
        let before = EXITS.get();
        assert_eq!(drag_twice(&looped), 2);
        assert_eq!(EXITS.get() - before, 2, "one WM_EXITSIZEMOVE for each drag");
    }

    unsafe extern "system" fn end_loop_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        // SAFETY: the system calls this with the arguments of a message for `hwnd`
        unsafe {
            if msg == WM_NCLBUTTONDOWN {
                SendMessageW(hwnd, WM_EXITSIZEMOVE, None, None);
                return LRESULT(0);
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    fn window(event_loop: &EventLoop<()>) -> Window {
        WindowBuilder::new()
            .with_decorations(false)
            .build(event_loop)
            .expect("a window")
    }

    fn hwnd(window: &Window) -> HWND {
        HWND(window.hwnd() as _)
    }

    /// Asks for two drags and returns how many `WM_NCLBUTTONDOWN` tao posted for them
    fn drag_twice(window: &Window) -> usize {
        let target = hwnd(window);
        (0..2)
            .map(|_| {
                window.drag_window().expect("drag_window");
                dispatch_posted(target)
            })
            .sum()
    }

    /// Dispatches this thread's messages up to a marker posted now, and counts the `WM_NCLBUTTONDOWN` for
    /// `target` among them
    fn dispatch_posted(target: HWND) -> usize {
        const MARKER: u32 = WM_APP + 1;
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

    /// Writes to the CI log, which the test harness does not capture
    fn report(line: &str) {
        let _ = writeln!(std::io::stdout(), "{line}");
    }

    /// Ends the test process when a test hangs (a move loop that waits for a button release)
    struct Watchdog(Arc<AtomicBool>);

    impl Watchdog {
        fn start(limit: Duration) -> Self {
            let done = Arc::new(AtomicBool::new(false));
            let seen = done.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + limit;
                while Instant::now() < deadline {
                    if seen.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                report("window_drag: a test did not finish (is a move loop running?)");
                std::process::exit(1);
            });
            Self(done)
        }
    }

    impl Drop for Watchdog {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}
