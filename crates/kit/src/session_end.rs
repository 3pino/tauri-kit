//! The end of the Windows session (sign-out, shutdown, restart).
//!
//! A process started while the session ends does not initialize (0xc0000142): Windows shows a dialog for it, and the
//! sign-out waits until the dialog is closed. An app that starts processes on its own (watchers, restarts, periodic
//! checks, work at exit) registers [`BuilderExt::with_session_end`](crate::BuilderExt::with_session_end) and starts
//! them with [`spawn`], [`output`], [`status`] or after [`check`]. When the sign-out is cancelled, [`ending`] turns
//! false again and processes start as before. Elsewhere than Windows nothing ends, and these only start the process.
//!
//! What would need another process at exit is done with the OS's API, or left to the next start.
//!
//! A process that was started just before the sign-out began is covered by the error mode, which [`watch`] sets and
//! children inherit: Windows reports the failure to the parent and shows no dialog. A program that the user starts
//! through the app and that is to show Windows' dialogs as usual is started with [`CREATE_DEFAULT_ERROR_MODE`].

use std::io;
use std::process::{Child, Command, ExitStatus, Output};

#[cfg(all(windows, feature = "session-end-test"))]
#[path = "session_end_test.rs"]
pub mod test;

/// Process creation flag: the child gets the system's error mode, not the app's.
pub const CREATE_DEFAULT_ERROR_MODE: u32 = 0x0400_0000;

/// What [`check`] says while the session ends.
const ENDING: &str = "the Windows session is ending: no process is started";

/// Whether the session is ending: no new process may be started. An app without [`watch`] (a command line program,
/// a program without a window) may ask too.
pub fn ending() -> bool {
    #[cfg(windows)]
    {
        windows_session::ending()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// An error while the session is ending. Call it right before a process is started (for a command of another type
/// than [`Command`], `tokio::process::Command` among them).
pub fn check() -> io::Result<()> {
    if ending() {
        Err(io::Error::other(ENDING))
    } else {
        Ok(())
    }
}

/// [`Command::spawn`], unless the session is ending.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    check()?;
    command.spawn()
}

/// [`Command::output`], unless the session is ending.
pub fn output(command: &mut Command) -> io::Result<Output> {
    check()?;
    command.output()
}

/// [`Command::status`], unless the session is ending.
pub fn status(command: &mut Command) -> io::Result<ExitStatus> {
    check()?;
    command.status()
}

/// Begins to watch for the end of the session, and sets the error mode that children inherit.
///
/// Call it on the thread that runs the message loop. Apps use
/// [`BuilderExt::with_session_end`](crate::BuilderExt::with_session_end). No-op elsewhere than Windows.
pub fn watch() {
    #[cfg(windows)]
    windows_session::watch();
}

#[cfg(windows)]
mod windows_session {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Once;

    use windows::core::w;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Diagnostics::Debug::{
        GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetSystemMetrics, RegisterClassW, SM_SHUTTINGDOWN,
        WINDOW_STYLE, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_EX_TOOLWINDOW,
    };

    /// Windows asked this app whether the session may end, or told it that it ends.
    static TOLD: AtomicBool = AtomicBool::new(false);

    pub fn ending() -> bool {
        // Windows sets the metric before it asks any app, and may end other processes first (children of this app
        // among them). It clears it when the sign-out is cancelled, also for the apps that it did not come to ask
        // SAFETY: no pointers
        TOLD.load(Ordering::SeqCst) || unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0
    }

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            // TRUE: the app never holds the session up
            WM_QUERYENDSESSION => {
                TOLD.store(true, Ordering::SeqCst);
                LRESULT(1)
            }
            // FALSE in `wparam`: the session goes on
            WM_ENDSESSION => {
                TOLD.store(wparam.0 != 0, Ordering::SeqCst);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    pub fn watch() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            // SAFETY: the mode is a set of bits; the ones that are set stay
            unsafe {
                SetErrorMode(THREAD_ERROR_MODE(GetErrorMode()) | SEM_FAILCRITICALERRORS);
            }
            // A top-level window that is never shown: a message-only one is not told of the session's end
            // SAFETY: the class and the window live as long as the process
            let made = unsafe {
                GetModuleHandleW(None).and_then(|module| {
                    let instance = HINSTANCE(module.0);
                    let name = w!("tauri-kit session end");
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(procedure),
                        hInstance: instance,
                        lpszClassName: name,
                        ..Default::default()
                    });
                    CreateWindowExW(
                        WS_EX_TOOLWINDOW,
                        name,
                        name,
                        WINDOW_STYLE::default(),
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(instance),
                        None,
                    )
                })
            };
            if let Err(e) = made {
                eprintln!("session end: cannot watch for it: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_starts_while_the_session_goes_on() {
        let out = output(Command::new("cargo").arg("--version")).unwrap();
        assert!(out.status.success());
    }
}
