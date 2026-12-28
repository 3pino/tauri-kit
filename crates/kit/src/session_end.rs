//! The end of the Windows session (sign-out, shutdown, restart).
//!
//! A process started while the session ends does not initialize (0xc0000142): Windows shows a dialog for it, and the
//! sign-out waits until the dialog is closed. An app that starts processes on its own (watchers, restarts, periodic
//! checks, work at exit) registers [`BuilderExt::with_session_end`](crate::BuilderExt::with_session_end) and starts
//! them with [`spawn`], [`output`], [`status`] or after [`check`]. When the sign-out is cancelled, processes start
//! again. Elsewhere than Windows nothing ends, and these only start the process.
//!
//! What cannot use another process at exit is done with the OS's API, or left to the next start.
//!
//! A process that was started just before the sign-out began is covered by the error mode, which [`watch`] sets and
//! children inherit: Windows reports the failure to the parent and shows no dialog. A program that the user starts
//! through the app and that is to show Windows' dialogs as usual is started with [`CREATE_DEFAULT_ERROR_MODE`].

use std::io;
use std::process::{Child, Command, ExitStatus, Output};

/// Process creation flag: the child gets the system's error mode, not the app's.
pub const CREATE_DEFAULT_ERROR_MODE: u32 = 0x0400_0000;

/// What [`check`] says while the session ends.
const ENDING: &str = "the Windows session is ending: no process is started";

/// Whether the session is ending: no new process may be started.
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

/// Begins to watch for the end of the session, and sets the error mode that children inherit. `changed` is told
/// `true` when Windows says that the session ends and `false` when it says that it goes on after all; it is called
/// on this thread, while Windows waits.
///
/// Call it once, on the thread that runs the message loop. Apps use
/// [`BuilderExt::with_session_end`](crate::BuilderExt::with_session_end). No-op elsewhere than Windows.
pub fn watch(changed: impl Fn(bool) + Send + Sync + 'static) {
    #[cfg(windows)]
    windows_session::watch(Box::new(changed));
    #[cfg(not(windows))]
    let _ = changed;
}

#[cfg(windows)]
mod windows_session {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    use windows::core::w;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Diagnostics::Debug::{
        GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetSystemMetrics, RegisterClassW, SM_SHUTTINGDOWN, WINDOW_STYLE,
        WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_EX_TOOLWINDOW,
    };

    /// Windows asked this app whether the session may end, or told it that it ends.
    static TOLD: AtomicBool = AtomicBool::new(false);
    /// Windows told this app that the session goes on: what it says of the session is not asked until it agrees.
    static CANCELLED: AtomicBool = AtomicBool::new(false);
    static CHANGED: OnceLock<Box<dyn Fn(bool) + Send + Sync>> = OnceLock::new();

    pub fn ending() -> bool {
        if TOLD.load(Ordering::SeqCst) {
            return true;
        }
        // Windows knows of a sign-out before this app is asked, and it may end other processes first (children of
        // this app among them)
        // SAFETY: no pointers
        if unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } == 0 {
            CANCELLED.store(false, Ordering::SeqCst);
            return false;
        }
        !CANCELLED.load(Ordering::SeqCst)
    }

    fn told(ending: bool) {
        CANCELLED.store(!ending, Ordering::SeqCst);
        if TOLD.swap(ending, Ordering::SeqCst) != ending {
            if let Some(changed) = CHANGED.get() {
                // A panic must not cross the window procedure
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| changed(ending)));
            }
        }
    }

    unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match message {
            // TRUE: the app never holds the session up
            WM_QUERYENDSESSION => {
                told(true);
                LRESULT(1)
            }
            // FALSE in `wparam`: the session goes on
            WM_ENDSESSION => {
                told(wparam.0 != 0);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    pub fn watch(changed: Box<dyn Fn(bool) + Send + Sync>) {
        if CHANGED.set(changed).is_err() {
            return;
        }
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
