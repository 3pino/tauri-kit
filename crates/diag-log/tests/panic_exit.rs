//! A panic that ends the process has its backtrace in `crash.log` before the process is gone. No test harness:
//! this program runs itself again as a child, which panics on its main thread.

use diag_log::{read_crash_log, PanicHookOptions};
use std::process::Command;

const CHILD: &str = "DIAG_PANIC_CHILD";
const LOGS: &str = "DIAG_PANIC_LOGS";

fn main() {
    match std::env::var(CHILD) {
        Ok(mode) => child(&mode),
        Err(_) => {
            check("main", 1);
            check("app thread", 1);
            // the panic and the one std raises because it cannot unwind: both get a backtrace
            check("ffi", 2);
            println!("test a_panic_that_ends_the_process_records_its_backtrace ... ok");
        }
    }
}

fn child(mode: &str) {
    let logs = std::env::var_os(LOGS).expect("logs dir");
    let options = PanicHookOptions::new(logs, "child", "0.0.0");
    let install = move || diag_log::install_panic_hook(options);
    // a panic that cannot unwind out of `extern "C"`: std runs the hook again and aborts
    extern "C" fn boundary() {
        panic!("ffi boom");
    }
    match mode {
        "main" => {
            install();
            panic!("main thread boom");
        }
        // as Tauri does on Android: the app is set up and runs on an unnamed thread, and aborts when a panic
        // unwinds it
        "app thread" => {
            let app = std::thread::spawn(move || {
                install();
                let _ = std::panic::catch_unwind(|| panic!("app thread boom"));
                std::process::abort();
            });
            let _ = app.join();
        }
        _ => {
            install();
            let thread = std::thread::spawn(|| {
                boundary();
            });
            let _ = thread.join();
        }
    }
}

fn check(mode: &str, entries: usize) {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let output = Command::new(std::env::current_exe().unwrap())
        .env(CHILD, mode)
        .env(LOGS, &logs)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let survived = output.status.success();
    assert!(!survived, "{mode}: the child survived\n{stderr}");
    let log = read_crash_log(&logs).unwrap();
    let context = format!("{mode}:\n{log}\n{stderr}");
    assert_eq!(log.matches("--- crash ").count(), entries, "{context}");
    // the line that starts the section: symbol names contain the word too
    assert_eq!(log.matches("\nbacktrace:\n").count(), entries, "{context}");
    let missing = log.contains("(unavailable") || log.contains("(not resolved)");
    assert!(!missing, "{context}");
}
