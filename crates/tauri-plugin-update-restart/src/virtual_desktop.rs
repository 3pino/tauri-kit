//! Windows: bringing a restored window back to the virtual desktop it was on. Windows opens the windows of a new process
//! on the desktop in front, so without this an app that restarted for an update moves to where the user is.
//!
//! The user must stay where they are and keep typing where they were. Showing or focusing a window that is on another
//! desktop takes the user there, and apps show and focus their window as they start. So the window is moved after that,
//! kept out of sight until then, and the focus it may have taken is given on.

use std::time::{Duration, Instant};

use crate::restore::DesktopId;

/// The window being brought back, as the system sees it.
pub(crate) trait Window {
    /// The desktop it is on; `None` if it cannot be told (a window that has not been shown has none yet)
    fn desktop(&self) -> Option<DesktopId>;
    fn visible(&self) -> bool;
    fn move_to(&self, desktop: DesktopId) -> Result<(), String>;
    /// Gives the focus to another window if this one still has it after leaving the desktop in front
    fn give_up_focus(&self);
}

pub(crate) struct Times {
    /// How long the app and the window may take to be up
    pub up_within: Duration,
    /// How long after that the start may still show or focus the window
    pub settle: Duration,
    pub poll: Duration,
}

pub(crate) const TIMES: Times = Times {
    up_within: Duration::from_secs(10),
    settle: Duration::from_millis(500),
    poll: Duration::from_millis(50),
};

/// Moves `window` to `desktop` once the app is up (`app_up`), the window is shown, and the start has had its time with
/// it. Nothing is done if the window is there already. Fails, and the window stays where it is, if it is not shown in
/// time or cannot be moved (the desktop is gone).
pub(crate) fn bring_back(
    window: &impl Window,
    desktop: DesktopId,
    app_up: impl Fn() -> bool,
    times: &Times,
) -> Result<(), String> {
    // The user has not left that desktop
    if window.desktop() == Some(desktop) {
        return Ok(());
    }
    // Also not moved while hidden: the system takes the move, but showing it later takes the user along
    let until = Instant::now() + times.up_within;
    while !(app_up() && window.visible()) {
        if Instant::now() >= until {
            return Err("it was not shown in time".to_owned());
        }
        std::thread::sleep(times.poll);
    }
    std::thread::sleep(times.settle);
    if window.desktop() == Some(desktop) {
        return Ok(());
    }
    window.move_to(desktop)?;
    window.give_up_focus();
    Ok(())
}

#[cfg(windows)]
pub(crate) use system::{Cloak, Hwnd, desktop_of};

#[cfg(windows)]
mod system {
    use std::ffi::c_void;

    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAK, DWMWA_CLOAKED, DwmGetWindowAttribute, DwmSetWindowAttribute,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetForegroundWindow, GetShellWindow, GetWindowLongW, IsIconic,
        IsWindowVisible, SetForegroundWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    use windows::core::{BOOL, GUID};

    use crate::restore::DesktopId;

    /// A window of this app. A number, so that it can be given to another thread.
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Hwnd(pub(crate) isize);

    impl Hwnd {
        fn raw(self) -> HWND {
            HWND(self.0 as *mut c_void)
        }
    }

    /// Runs `ask` with the shell's virtual desktop manager. Not for the main thread: the call leaves the process.
    fn with_manager<T>(
        ask: impl FnOnce(&IVirtualDesktopManager) -> windows::core::Result<T>,
    ) -> windows::core::Result<T> {
        // SAFETY: paired below. A thread that already has another kind of apartment is used as it is
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // SAFETY: COM is initialized; the manager is released before it is uninitialized
        let answer = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }
            .and_then(|manager| ask(&manager));
        if initialized.is_ok() {
            // SAFETY: this thread initialized it above
            unsafe { CoUninitialize() };
        }
        answer
    }

    /// The desktop `window` is on; `None` if the system cannot tell (hidden, shown on every desktop).
    pub(crate) fn desktop_of(window: Hwnd) -> Option<DesktopId> {
        // SAFETY: a handle of this process; a stale one makes the call fail
        let id =
            with_manager(|manager| unsafe { manager.GetWindowDesktopId(window.raw()) }).ok()?;
        (id != GUID::zeroed()).then(|| id.to_u128().to_be_bytes())
    }

    fn set_cloak(window: Hwnd, on: bool) {
        let on = BOOL::from(on);
        // SAFETY: the value is a BOOL of the given size. A failure leaves the window as it is
        let _ = unsafe {
            DwmSetWindowAttribute(
                window.raw(),
                DWMWA_CLOAK,
                (&raw const on).cast(),
                size_of::<BOOL>() as u32,
            )
        };
    }

    /// Keeps a window out of sight (it still counts as shown) until dropped.
    pub(crate) struct Cloak(Hwnd);

    impl Cloak {
        pub(crate) fn new(window: Hwnd) -> Self {
            set_cloak(window, true);
            Self(window)
        }
    }

    impl Drop for Cloak {
        fn drop(&mut self) {
            set_cloak(self.0, false);
        }
    }

    fn cloaked(window: HWND) -> bool {
        let mut cloaked = 0u32;
        // SAFETY: the value is a DWORD of the given size
        let asked = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
        };
        asked.is_ok() && cloaked != 0
    }

    /// Whether the focus can go to `window`: one the user sees on the desktop in front, not a tool window or overlay.
    fn takes_focus(window: HWND) -> bool {
        // SAFETY: queries of a window handle, which fail for one that is gone
        unsafe {
            let extended = GetWindowLongW(window, GWL_EXSTYLE) as u32;
            IsWindowVisible(window).as_bool()
                && IsWindowEnabled(window).as_bool()
                && !IsIconic(window).as_bool()
                && extended & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
                && !cloaked(window)
        }
    }

    /// The front one of the windows the focus can go to, `but` aside.
    fn front_window(but: HWND) -> Option<HWND> {
        struct Search {
            but: HWND,
            found: Option<HWND>,
        }
        unsafe extern "system" fn next(window: HWND, search: LPARAM) -> BOOL {
            // SAFETY: `search` is the pointer passed to EnumWindows below, which outlives the calls
            let search = unsafe { &mut *(search.0 as *mut Search) };
            if window != search.but && takes_focus(window) {
                search.found = Some(window);
                return false.into();
            }
            true.into()
        }
        let mut search = Search { but, found: None };
        // SAFETY: `search` outlives the call. It goes from the front to the back, and stopping is reported as an error
        let _ = unsafe { EnumWindows(Some(next), LPARAM((&raw mut search) as isize)) };
        search.found
    }

    impl super::Window for Hwnd {
        fn desktop(&self) -> Option<DesktopId> {
            desktop_of(*self)
        }

        fn visible(&self) -> bool {
            // SAFETY: a query of a window handle
            unsafe { IsWindowVisible(self.raw()) }.as_bool()
        }

        fn move_to(&self, desktop: DesktopId) -> Result<(), String> {
            let desktop = GUID::from_u128(u128::from_be_bytes(desktop));
            // SAFETY: a window of this process (the system refuses others), and a GUID that outlives the call
            with_manager(|manager| unsafe { manager.MoveWindowToDesktop(self.raw(), &desktop) })
                .map_err(|e| e.to_string())
        }

        fn give_up_focus(&self) {
            let window = self.raw();
            // SAFETY: queries and a focus change; the latter is allowed to the process that has the focus
            unsafe {
                let here = with_manager(|manager| manager.IsWindowOnCurrentVirtualDesktop(window));
                if GetForegroundWindow() != window || !here.is_ok_and(|here| !here.as_bool()) {
                    return;
                }
                let next = front_window(window).unwrap_or_else(|| GetShellWindow());
                let _ = SetForegroundWindow(next);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    const HERE: DesktopId = [1; 16];
    const THERE: DesktopId = [2; 16];

    const QUICK: Times = Times {
        up_within: Duration::from_millis(200),
        settle: Duration::ZERO,
        poll: Duration::from_millis(1),
    };

    struct Fake {
        on: Cell<Option<DesktopId>>,
        /// Asked this many times before it is shown
        hidden_for: Cell<u32>,
        gone: bool,
        done: RefCell<Vec<&'static str>>,
    }

    fn window(on: Option<DesktopId>) -> Fake {
        Fake {
            on: Cell::new(on),
            hidden_for: Cell::new(0),
            gone: false,
            done: RefCell::default(),
        }
    }

    impl Window for Fake {
        fn desktop(&self) -> Option<DesktopId> {
            self.on.get()
        }

        fn visible(&self) -> bool {
            let left = self.hidden_for.get();
            self.hidden_for.set(left.saturating_sub(1));
            if left == 1 {
                // Shown on the desktop in front
                self.on.set(Some(HERE));
            }
            left == 0
        }

        fn move_to(&self, desktop: DesktopId) -> Result<(), String> {
            if self.gone {
                return Err("no such desktop".to_owned());
            }
            self.done.borrow_mut().push("moved");
            self.on.set(Some(desktop));
            Ok(())
        }

        fn give_up_focus(&self) {
            self.done.borrow_mut().push("gave up the focus");
        }
    }

    #[test]
    fn a_window_on_another_desktop_is_moved_back_and_gives_up_the_focus() {
        let window = window(Some(HERE));
        bring_back(&window, THERE, || true, &QUICK).unwrap();
        assert_eq!(window.on.get(), Some(THERE));
        assert_eq!(*window.done.borrow(), ["moved", "gave up the focus"]);
    }

    #[test]
    fn a_window_where_it_was_is_left_alone_at_once() {
        let window = window(Some(HERE));
        // Without waiting for the app
        bring_back(&window, HERE, || false, &QUICK).unwrap();
        assert!(window.done.borrow().is_empty());
    }

    #[test]
    fn it_is_moved_only_once_the_app_is_up_and_the_window_shown() {
        let window = window(None);
        window.hidden_for.set(3);
        let asked = Cell::new(0);
        let app_up = || {
            asked.set(asked.get() + 1);
            asked.get() > 2
        };
        bring_back(&window, THERE, app_up, &QUICK).unwrap();
        assert!(asked.get() > 2);
        assert_eq!(window.hidden_for.get(), 0);
        assert_eq!(window.on.get(), Some(THERE));
    }

    #[test]
    fn a_window_that_is_not_shown_in_time_stays() {
        let window = window(Some(HERE));
        assert!(bring_back(&window, THERE, || false, &QUICK).is_err());
        assert!(window.done.borrow().is_empty());
    }

    #[test]
    fn a_window_whose_desktop_is_gone_stays_and_keeps_the_focus() {
        let window = Fake {
            gone: true,
            ..window(Some(HERE))
        };
        assert!(bring_back(&window, THERE, || true, &QUICK).is_err());
        assert_eq!(window.on.get(), Some(HERE));
        assert!(window.done.borrow().is_empty());
    }
}
