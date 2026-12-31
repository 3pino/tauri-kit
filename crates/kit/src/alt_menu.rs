//! Windows: Alt or F10 alone does not enter the keyboard mode of the window menu, which freezes a WebView2 page.
//!
//! The page is a window of another process (WebView2's browser process). When Alt is released there, Windows hands
//! `WM_SYSCOMMAND(SC_KEYMENU)` to the app's window with `SendMessage`, and the app's window enters the modal loop
//! of the menu. There is no menu bar, so nothing is drawn, but the UI thread of the browser process waits in that
//! `SendMessage` until the loop ends: the page does not load (the window stays white) or no longer answers.
//!
//! No key has to be pressed for this. When `SetForegroundWindow` is refused (an app started again after an update
//! while another one is in use, a second launch), tao's `set_focus` and its window creation press and release Alt
//! themselves with `SendInput`.
//!
//! A `WH_CBT` hook of the main thread refuses the command. It is installed before the first window is made, so it
//! also holds for input handled while a WebView is being made. Alt+Space (the window's system menu), Alt+F4 and
//! the app's own Alt shortcuts stay. 3pino's apps have no menu bar in their windows, which this would keep from
//! being opened with Alt.

use tauri::{plugin::TauriPlugin, Runtime};
use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{CallNextHookEx, SetWindowsHookExW, HCBT_SYSCOMMAND, SC_KEYMENU, WH_CBT},
};

pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    tauri::plugin::Builder::<R>::new("tauri-kit-alt-menu")
        // On the main thread, which makes the windows and runs their message loop
        .setup(|_app, _api| {
            install();
            Ok(())
        })
        .build()
}

/// Covers the windows of the calling thread, for as long as it runs
fn install() {
    // SAFETY: a hook of this thread only, with a procedure that lives as long as the program
    if let Err(e) = unsafe { SetWindowsHookExW(WH_CBT, Some(hook), None, GetCurrentThreadId()) } {
        eprintln!("tauri-kit: Alt cannot be kept from the window menu ({e})");
    }
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HCBT_SYSCOMMAND as i32 && asks_for_the_menu_alone(wparam, lparam) {
        // Not zero: the command is not carried out
        return LRESULT(1);
    }
    // SAFETY: passes on what the system called this with
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// `SC_KEYMENU` without a character: Alt or F10 alone. Alt+Space carries `' '`.
fn asks_for_the_menu_alone(wparam: WPARAM, lparam: LPARAM) -> bool {
    // The low four bits of the command are the system's own
    wparam.0 & 0xFFF0 == SC_KEYMENU as usize && lparam.0 == 0
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, thread, time::Duration};

    use tauri_runtime_wry::tao::{
        event_loop::{EventLoop, EventLoopBuilder},
        platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows},
        window::WindowBuilder,
    };
    use windows::Win32::{
        Foundation::HWND,
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::{
                SendMessageTimeoutW, SendMessageW, SetForegroundWindow, SMTO_NORMAL, WM_CANCELMODE,
                WM_ENTERMENULOOP, WM_SYSCOMMAND,
            },
        },
    };

    use super::*;

    thread_local! {
        static LOOPS: Cell<u32> = const { Cell::new(0) };
    }

    unsafe extern "system" fn count_loops(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_ENTERMENULOOP {
            LOOPS.set(LOOPS.get() + 1);
        }
        // SAFETY: passes on what the system called this with
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// Sends `SC_KEYMENU` with `character` and returns how many menu loops it entered. A loop is ended from
    /// another thread, as a click or a key would end it.
    fn key_menu(hwnd: HWND, character: isize) -> u32 {
        let before = LOOPS.get();
        let target = hwnd.0 as isize;
        let cancel = thread::spawn(move || {
            thread::sleep(Duration::from_secs(1));
            // SAFETY: sends to a window; a gone or busy window makes this fail
            unsafe {
                SendMessageTimeoutW(
                    HWND(target as *mut _),
                    WM_CANCELMODE,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    2000,
                    None,
                );
            }
        });
        // SAFETY: a window of this thread
        unsafe {
            SendMessageW(hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_KEYMENU as usize)), Some(LPARAM(character)));
        }
        let _ = cancel.join();
        LOOPS.get() - before
    }

    #[test]
    fn alt_alone_does_not_enter_the_menu_loop() {
        // A menu loop that does not end would hang the test
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(60));
            eprintln!("alt_menu: the test did not finish (is a menu loop running?)");
            std::process::exit(1);
        });
        let event_loop: EventLoop<()> = EventLoopBuilder::new().with_any_thread(true).build();
        let window = WindowBuilder::new().build(&event_loop).expect("window");
        let hwnd = HWND(window.hwnd() as *mut _);
        // SAFETY: a window of this thread
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetWindowSubclass(hwnd, Some(count_loops), 2, 0);
        }

        assert_eq!(key_menu(hwnd, 0), 1, "without the hook, Alt alone enters the menu loop");
        install();
        assert_eq!(key_menu(hwnd, 0), 0, "Alt alone entered the menu loop");
        assert_eq!(key_menu(hwnd, ' ' as isize), 1, "Alt+Space no longer opens the system menu");
    }
}
