//! The end of the Windows session, with its messages sent to the window that watches for it.

#![cfg(windows)]

use std::process::Command;

use tauri_kit::session_end::{self, test};
use windows::Win32::System::Diagnostics::Debug::{
    GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE,
};

fn program() -> Command {
    let mut command = Command::new("cmd");
    command.args(["/d", "/c", "exit 0"]);
    command
}

/// Run as a child of the test below
#[test]
#[ignore = "a child of the test below"]
fn prints_the_error_mode() {
    // SAFETY: no arguments
    println!("error-mode={}", unsafe { GetErrorMode() });
}

/// The only test of this program that is run: what is told of the session stays in the process.
#[test]
fn no_process_starts_once_the_session_ends() {
    // What the test runner was started with does not show what `watch` sets
    // SAFETY: the mode is a set of bits
    unsafe { SetErrorMode(THREAD_ERROR_MODE(0)) };
    session_end::watch();
    let started = test::Started::watch();
    assert!(!session_end::ending());
    let before = started.total();
    assert!(session_end::status(&mut program()).unwrap().success());
    assert!(started.total() > before, "the count sees a start");

    // A child inherits the error mode: Windows shows no dialog for one that cannot start
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args([
        "--exact",
        "prints_the_error_mode",
        "--ignored",
        "--nocapture",
    ]);
    let said =
        String::from_utf8_lossy(&session_end::output(&mut child).unwrap().stdout).into_owned();
    let mode: u32 = said
        .split("error-mode=")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(mode & SEM_FAILCRITICALERRORS.0, 0, "{said}");

    // Asked: the app agrees at once, and starts nothing
    let before = started.total();
    let answers = test::query();
    assert!(
        !answers.is_empty() && answers.iter().all(|&answer| answer != 0),
        "{answers:?}"
    );
    assert!(session_end::ending());
    assert!(session_end::check().is_err());
    assert!(session_end::spawn(&mut program()).is_err());
    assert!(session_end::output(&mut program()).is_err());
    assert!(session_end::status(&mut program()).is_err());
    assert_eq!(started.total(), before);

    // Cancelled: as before
    test::end(false);
    assert!(!session_end::ending());
    assert!(session_end::status(&mut program()).unwrap().success());

    // It ends
    test::query();
    test::end(true);
    let before = started.total();
    assert!(session_end::ending());
    assert!(session_end::spawn(&mut program()).is_err());
    assert_eq!(started.total(), before);
}
