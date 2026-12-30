//! Windows: tells the shell, once per installed version, to read icons again.
//!
//! Explorer keeps the icons of programs and shortcuts in a cache, so after an update the taskbar, the Start menu
//! and the desktop can keep showing the previous version's icon. The installer that Tauri builds does not tell
//! the shell (its NSIS template defines `UPDATEFILEASSOC` for this and never runs it), so the app does it when it
//! first starts as a new version; an update starts it right away.

use std::fs;
use std::path::Path;

/// In the app's local data folder: the version that last told the shell
const MARKER: &str = "shell-notified-version";

/// Calls `notify` unless `marker` already holds `version`, then writes it there. When the marker cannot be
/// written, the next start notifies again, which does no harm.
fn once_per_version(marker: &Path, version: &str, notify: impl FnOnce()) {
    if fs::read_to_string(marker).is_ok_and(|told| told == version) {
        return;
    }
    notify();
    if let Some(dir) = marker.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(marker, version);
}

/// `SHCNE_ASSOCCHANGED`: the notification after which the shell reads icons again (what installers send)
#[cfg(windows)]
fn icons_changed() {
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

    // SAFETY: both items are null for this event
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) }
}

#[cfg(windows)]
pub(crate) fn plugin<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    use tauri::Manager;

    tauri::plugin::Builder::<R>::new("shell-notify")
        .setup(|app, _api| {
            if let Ok(dir) = app.path().app_local_data_dir() {
                let version = app.package_info().version.to_string();
                // A file and a call into the shell must not delay the window
                std::thread::spawn(move || once_per_version(&dir.join(MARKER), &version, icons_changed));
            }
            Ok(())
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifies_once_for_each_version() {
        let dir = tempfile::tempdir().unwrap();
        // The folder does not exist yet at an app's first start
        let marker = dir.path().join("data").join(MARKER);
        let mut told = 0;
        once_per_version(&marker, "1.0.0", || told += 1);
        once_per_version(&marker, "1.0.0", || told += 1);
        assert_eq!(told, 1);
        once_per_version(&marker, "1.0.1", || told += 1);
        once_per_version(&marker, "1.0.1", || told += 1);
        assert_eq!(told, 2);
    }
}

/// Whether what `icons_changed` sends reaches a window that listens to the shell. That Explorer then draws the
/// new icon cannot be checked without looking at a desktop.
#[cfg(all(test, windows))]
mod delivery_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        SHChangeNotifyDeregister, SHChangeNotifyEntry, SHChangeNotifyRegister, SHCNE_ASSOCCHANGED,
        SHCNRF_NewDelivery, SHCNRF_ShellLevel,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW, RegisterClassW, MSG,
        PM_REMOVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WNDCLASSW,
    };

    use super::icons_changed;

    const CHANGED: u32 = WM_APP + 1;
    static DELIVERED: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn listener(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if message == CHANGED {
            DELIVERED.store(true, Ordering::SeqCst);
            return LRESULT(0);
        }
        // SAFETY: the arguments of this window procedure, passed on
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    #[test]
    fn the_shell_delivers_the_notification() {
        let class = w!("tauri-kit-shell-notify-test");
        // SAFETY: the class and the window live until the end of this test, on this thread, which pumps its messages
        unsafe {
            let instance = GetModuleHandleW(None).unwrap().into();
            let registered = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(listener),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            assert_ne!(registered, 0);
            // Never shown
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                class,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap();

            // An empty list is the desktop, the root of everything the shell shows
            let mut desktop = ITEMIDLIST::default();
            let entry = SHChangeNotifyEntry {
                pidl: &mut desktop,
                fRecursive: true.into(),
            };
            let id = SHChangeNotifyRegister(
                window,
                SHCNRF_ShellLevel | SHCNRF_NewDelivery,
                SHCNE_ASSOCCHANGED.0 as i32,
                CHANGED,
                1,
                &entry,
            );
            assert_ne!(id, 0, "no shell to register with");

            icons_changed();

            let end = Instant::now() + Duration::from_secs(30);
            let mut message = MSG::default();
            while !DELIVERED.load(Ordering::SeqCst) && Instant::now() < end {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(20));
            }

            let _ = SHChangeNotifyDeregister(id);
            let _ = DestroyWindow(window);
        }
        assert!(DELIVERED.load(Ordering::SeqCst), "the notification did not arrive");
    }
}
