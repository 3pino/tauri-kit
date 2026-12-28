//! The end of the Windows session, with its messages sent to the windows of the thread that watches for it.

#![cfg(windows)]

use std::process::Command;
use std::sync::{Arc, Mutex};

use tauri_kit::session_end;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION};

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the list that `tell` passed
    unsafe { &mut *(list.0 as *mut Vec<HWND>) }.push(window);
    true.into()
}

/// Sends the message to every top-level window of this thread, as Windows does at the end of a session; their answers
fn tell(message: u32, wparam: usize) -> Vec<isize> {
    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: the list outlives the call; the windows are this thread's, which calls their procedures
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(collect), LPARAM(&mut windows as *mut Vec<HWND> as isize));
        windows
            .into_iter()
            .map(|window| SendMessageW(window, message, Some(WPARAM(wparam)), Some(LPARAM(0))).0)
            .collect()
    }
}

fn program() -> Command {
    let mut command = Command::new("cmd");
    command.args(["/d", "/c", "exit 0"]);
    command
}

/// Run as a child of the test below
#[test]
fn prints_the_error_mode() {
    // SAFETY: no arguments
    println!("error-mode={}", unsafe { GetErrorMode() });
}

#[test]
fn no_process_starts_once_the_session_ends() {
    // What the test runner was started with does not show what `watch` sets
    // SAFETY: the mode is a set of bits
    unsafe { SetErrorMode(THREAD_ERROR_MODE(0)) };
    let heard = Arc::new(Mutex::new(Vec::new()));
    let hears = heard.clone();
    session_end::watch(move |ending| hears.lock().unwrap().push(ending));
    assert!(!session_end::ending());
    assert!(session_end::status(&mut program()).unwrap().success());

    // A child inherits the error mode: Windows shows no dialog for one that cannot start
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "prints_the_error_mode", "--nocapture"]);
    let said = String::from_utf8_lossy(&session_end::output(&mut child).unwrap().stdout).into_owned();
    let mode: u32 = said.split("error-mode=").nth(1).unwrap().split_whitespace().next().unwrap().parse().unwrap();
    assert_ne!(mode & SEM_FAILCRITICALERRORS.0, 0, "{said}");

    // Asked: the app agrees at once, and starts nothing
    let answers = tell(WM_QUERYENDSESSION, 0);
    assert!(!answers.is_empty() && answers.iter().all(|&answer| answer != 0), "{answers:?}");
    assert!(session_end::ending());
    assert!(session_end::check().is_err());
    assert!(session_end::spawn(&mut program()).is_err());
    assert!(session_end::output(&mut program()).is_err());
    assert!(session_end::status(&mut program()).is_err());

    // Cancelled: as before
    tell(WM_ENDSESSION, 0);
    assert!(!session_end::ending());
    assert!(session_end::status(&mut program()).unwrap().success());

    // It ends
    tell(WM_QUERYENDSESSION, 0);
    tell(WM_ENDSESSION, 1);
    assert!(session_end::ending());
    assert!(session_end::spawn(&mut program()).is_err());
    assert_eq!(*heard.lock().unwrap(), [true, false, true]);
}
