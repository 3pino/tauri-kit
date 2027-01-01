//! Windows: bringing a restored window back to the virtual desktop it was on. Windows opens the windows of a new process
//! on the desktop in front, so without this an app that restarted for an update moves to where the user is.
//!
//! The user must stay where they are and keep typing where they were. Showing or focusing a window that is on another
//! desktop takes the user there, and apps show and focus their window as they start. So the window is moved once the
//! app is up and its page has loaded, is kept out of sight until then, and does not hold the focus meanwhile.
//!
//! The desktops are asked of Explorer, and a call to it does not return while it is stuck. Such calls are never made
//! where something waits for them without a limit, least of all what shows the window again.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::restore::DesktopId;

/// The window being brought back, as the system sees it.
pub(crate) trait Window {
    /// The desktop it is on; `None` if it cannot be told (a window that has not been shown has none yet). May not return
    fn desktop(&self) -> Option<DesktopId>;
    fn visible(&self) -> bool;
    /// May not return
    fn move_to(&self, desktop: DesktopId) -> Result<(), String>;
    /// If it has the focus, gives it to the window that was in front when the app started. Also ends the flashing of
    /// its taskbar button
    fn give_up_focus(&self);
}

/// The waits that nothing that happens can end.
pub(crate) struct Limits {
    /// Explorer answers in milliseconds. While it is stuck, a call to it does not return, and nothing tells that
    pub answer_within: Duration,
    /// Nothing tells either that a page will never finish loading, or that the app will never show the window
    pub ready_within: Duration,
    /// How often it is looked for what has happened (the system tells nothing when a window is shown)
    pub poll: Duration,
}

pub(crate) const LIMITS: Limits = Limits {
    answer_within: Duration::from_secs(2),
    ready_within: Duration::from_secs(10),
    poll: Duration::from_millis(50),
};

enum Told {
    /// Explorer has answered
    Answers,
    Done(Result<(), String>),
}

/// Moves `window` to `desktop` once it is shown and `ready` (the app is up and the page has loaded). Blocks, and drops
/// `unseen`, which keeps the window out of sight, as soon as the window may be seen: at once if it is on that desktop,
/// else when it has been moved. It fails, the window stays where it is and is seen there, if the desktop is gone, or if
/// Explorer or the window take longer than `limits`; it is then not moved later.
pub(crate) fn bring_back<W: Window + Send + 'static>(
    unseen: impl Sized,
    window: W,
    desktop: DesktopId,
    ready: impl Fn() -> bool + Send + 'static,
    limits: &Limits,
) -> Result<(), String> {
    let (tell, told) = mpsc::channel();
    let until = Instant::now() + limits.ready_within;
    let poll = limits.poll;
    // Explorer is called on a thread of its own: `unseen` is dropped whether or not the calls return
    std::thread::spawn(move || {
        let answered = || tell.send(Told::Answers).is_ok();
        let outcome = move_back(&window, desktop, answered, ready, until, poll);
        let _ = tell.send(Told::Done(outcome));
    });
    let mut heard = told.recv_timeout(limits.answer_within);
    let mut late = "Explorer did not answer";
    if matches!(heard, Ok(Told::Answers)) {
        late = "it was not moved in time";
        heard = told.recv_timeout(until.saturating_duration_since(Instant::now()));
    }
    drop(unseen);
    match heard {
        Ok(Told::Done(outcome)) => outcome,
        _ => Err(late.to_owned()),
    }
}

/// The calls of [`bring_back`]. `answered` is told after the first one; false if it is too late.
fn move_back(
    window: &impl Window,
    desktop: DesktopId,
    answered: impl FnOnce() -> bool,
    ready: impl Fn() -> bool,
    until: Instant,
    poll: Duration,
) -> Result<(), String> {
    let there = window.desktop() == Some(desktop);
    // The user has not left that desktop
    if !answered() || there {
        return Ok(());
    }
    // Also not moved while hidden: the system takes the move, but showing it later takes the user along
    wait(|| window.visible(), until, poll)?;
    // It may only now have been shown, on that desktop
    if window.desktop() == Some(desktop) {
        return Ok(());
    }
    wait(
        || {
            // What is typed must not go into a window that is out of sight
            window.give_up_focus();
            ready() && window.visible()
        },
        until,
        poll,
    )?;
    window.move_to(desktop)?;
    window.give_up_focus();
    Ok(())
}

fn wait(mut done: impl FnMut() -> bool, until: Instant, poll: Duration) -> Result<(), String> {
    loop {
        if Instant::now() >= until {
            return Err("it was not shown and loaded in time".to_owned());
        }
        if done() {
            return Ok(());
        }
        std::thread::sleep(poll);
    }
}

#[cfg(windows)]
pub(crate) use system::{Cloak, Hwnd, Restored, desktop_of, in_front};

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
        EnumWindows, FLASHW_STOP, FLASHWINFO, FlashWindowEx, GWL_EXSTYLE, GetForegroundWindow,
        GetShellWindow, GetWindowLongW, IsIconic, IsWindowVisible, SetForegroundWindow,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    use windows::core::{BOOL, GUID};

    use crate::restore::DesktopId;

    /// A window. A number, so that it can be given to another thread.
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Hwnd(pub(crate) isize);

    impl Hwnd {
        fn raw(self) -> HWND {
            HWND(self.0 as *mut c_void)
        }
    }

    /// The window that has the focus now (of any app).
    pub(crate) fn in_front() -> Hwnd {
        // SAFETY: a query without arguments
        Hwnd(unsafe { GetForegroundWindow() }.0 as isize)
    }

    /// Runs `ask` with the shell's virtual desktop manager. May not return (see the module), so not for the main thread.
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

    /// The desktop `window` is on; `None` if the system cannot tell (a hidden window). May not return.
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

    fn stop_flashing(window: HWND) {
        let info = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd: window,
            dwFlags: FLASHW_STOP,
            uCount: 0,
            dwTimeout: 0,
        };
        // SAFETY: a structure of the given size; a stale handle makes the call do nothing
        let _ = unsafe { FlashWindowEx(&info) };
    }

    fn extended_style(window: HWND) -> u32 {
        // SAFETY: a query of a window handle, which answers 0 for one that is gone
        unsafe { GetWindowLongW(window, GWL_EXSTYLE) as u32 }
    }

    /// Whether the focus can go to `window`: one the user sees on the desktop in front (those of other desktops are
    /// cloaked), not a tool window or overlay.
    fn takes_focus(window: HWND) -> bool {
        // SAFETY: queries of a window handle, which fail for one that is gone
        let usable = unsafe {
            IsWindowVisible(window).as_bool()
                && IsWindowEnabled(window).as_bool()
                && !IsIconic(window).as_bool()
        };
        usable
            && extended_style(window) & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
            && !cloaked(window)
    }

    /// The front one of the windows the focus can go to, `but` and those kept above the others aside.
    fn front_window(but: HWND) -> Option<HWND> {
        struct Search {
            but: HWND,
            found: Option<HWND>,
        }
        unsafe extern "system" fn next(window: HWND, search: LPARAM) -> BOOL {
            // SAFETY: `search` is the pointer passed to EnumWindows below, which outlives the calls
            let search = unsafe { &mut *(search.0 as *mut Search) };
            if window != search.but
                && extended_style(window) & WS_EX_TOPMOST.0 == 0
                && takes_focus(window)
            {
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

    /// A restored window, and the window that had the focus when the app started.
    pub(crate) struct Restored {
        pub(crate) window: Hwnd,
        pub(crate) before: Hwnd,
    }

    impl super::Window for Restored {
        fn desktop(&self) -> Option<DesktopId> {
            desktop_of(self.window)
        }

        fn visible(&self) -> bool {
            // SAFETY: a query of a window handle
            unsafe { IsWindowVisible(self.window.raw()) }.as_bool()
        }

        fn move_to(&self, desktop: DesktopId) -> Result<(), String> {
            let desktop = GUID::from_u128(u128::from_be_bytes(desktop));
            let window = self.window.raw();
            // SAFETY: a window of this process (the system refuses others), and a GUID that outlives the call
            with_manager(|manager| unsafe { manager.MoveWindowToDesktop(window, &desktop) })
                .map_err(|e| e.to_string())
        }

        fn give_up_focus(&self) {
            let (window, before) = (self.window.raw(), self.before.raw());
            // SAFETY: queries and a focus change; the latter is allowed to the process that has the focus
            unsafe {
                if GetForegroundWindow() == window {
                    // The desktop itself is a tool window, and can be what was in front
                    let shell = GetShellWindow();
                    let next = if before != window && (before == shell || takes_focus(before)) {
                        before
                    } else {
                        front_window(window).unwrap_or(shell)
                    };
                    let _ = SetForegroundWindow(next);
                }
            }
            // A restarted app is refused the focus at first, which makes its taskbar button flash, and takes it another
            // way; given back here, the button flashes on. It can only be ended while it flashes (a few seconds)
            stop_flashing(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    const HERE: DesktopId = [1; 16];
    const THERE: DesktopId = [2; 16];

    const QUICK: Limits = Limits {
        answer_within: Duration::from_millis(100),
        ready_within: Duration::from_millis(400),
        poll: Duration::from_millis(1),
    };

    #[derive(Default)]
    struct State {
        on: Option<DesktopId>,
        /// Asked this many times before it is shown
        hidden_for: u32,
        /// The desktop cannot be moved to
        gone: bool,
        /// How long the system takes to answer
        slow: Duration,
        focused: bool,
        done: Vec<&'static str>,
    }

    #[derive(Clone)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        fn state(&self) -> std::sync::MutexGuard<'_, State> {
            self.0.lock().unwrap()
        }

        fn done(&self) -> Vec<&'static str> {
            self.state().done.clone()
        }
    }

    /// A shown window with the focus, on the desktop `on`
    fn window(on: Option<DesktopId>) -> Fake {
        Fake(Arc::new(Mutex::new(State {
            on,
            focused: true,
            ..State::default()
        })))
    }

    impl Window for Fake {
        fn desktop(&self) -> Option<DesktopId> {
            let slow = self.state().slow;
            std::thread::sleep(slow);
            self.state().on
        }

        fn visible(&self) -> bool {
            let mut state = self.state();
            let left = state.hidden_for;
            state.hidden_for = left.saturating_sub(1);
            if left == 1 {
                // Shown on the desktop in front
                state.on = Some(HERE);
            }
            left == 0
        }

        fn move_to(&self, desktop: DesktopId) -> Result<(), String> {
            let mut state = self.state();
            if state.gone {
                return Err("no such desktop".to_owned());
            }
            state.done.push("moved");
            state.on = Some(desktop);
            Ok(())
        }

        fn give_up_focus(&self) {
            let mut state = self.state();
            if std::mem::take(&mut state.focused) {
                state.done.push("gave up the focus");
            }
        }
    }

    /// Notes on the window when it is let be seen
    struct Unseen(Fake);

    impl Drop for Unseen {
        fn drop(&mut self) {
            self.0.state().done.push("seen");
        }
    }

    fn run(
        window: &Fake,
        desktop: DesktopId,
        ready: impl Fn() -> bool + Send + 'static,
    ) -> Result<(), String> {
        bring_back(
            Unseen(window.clone()),
            window.clone(),
            desktop,
            ready,
            &QUICK,
        )
    }

    #[test]
    fn a_window_on_another_desktop_gives_up_the_focus_before_it_is_moved_back_and_seen() {
        let window = window(Some(HERE));
        let asked = Arc::new(AtomicU32::new(0));
        let ready = {
            let asked = asked.clone();
            move || asked.fetch_add(1, Ordering::SeqCst) >= 3
        };
        run(&window, THERE, ready).unwrap();
        assert!(asked.load(Ordering::SeqCst) > 3);
        assert_eq!(window.state().on, Some(THERE));
        assert_eq!(window.done(), ["gave up the focus", "moved", "seen"]);
    }

    #[test]
    fn a_window_where_it_was_is_seen_at_once_and_keeps_the_focus() {
        let window = window(Some(HERE));
        // Without waiting for the app
        run(&window, HERE, || false).unwrap();
        assert_eq!(window.done(), ["seen"]);
    }

    #[test]
    fn a_window_shown_late_on_its_desktop_stays_and_keeps_the_focus() {
        let window = window(None);
        window.state().hidden_for = 3;
        run(&window, HERE, || false).unwrap();
        assert_eq!(window.done(), ["seen"]);
    }

    #[test]
    fn it_is_moved_only_once_shown() {
        let window = window(None);
        window.state().hidden_for = 3;
        run(&window, THERE, || true).unwrap();
        assert_eq!(window.state().hidden_for, 0);
        assert_eq!(window.state().on, Some(THERE));
    }

    #[test]
    fn a_window_whose_page_does_not_load_is_seen_where_it_is() {
        let window = window(Some(HERE));
        assert!(run(&window, THERE, || false).is_err());
        assert_eq!(window.done(), ["gave up the focus", "seen"]);
    }

    #[test]
    fn a_window_whose_desktop_is_gone_stays() {
        let window = window(Some(HERE));
        window.state().gone = true;
        assert!(run(&window, THERE, || true).is_err());
        assert_eq!(window.state().on, Some(HERE));
        assert_eq!(window.done(), ["gave up the focus", "seen"]);
    }

    #[test]
    fn a_window_is_seen_while_the_system_does_not_answer_and_is_not_moved_later() {
        let window = window(Some(HERE));
        window.state().slow = Duration::from_millis(600);
        let ready = Arc::new(AtomicBool::new(false));
        let asked = ready.clone();
        let started = Instant::now();
        let outcome = run(&window, THERE, move || {
            asked.store(true, Ordering::SeqCst);
            true
        });
        assert!(outcome.is_err());
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(window.done(), ["seen"]);
        // The answer comes after all
        std::thread::sleep(Duration::from_millis(800));
        assert!(!ready.load(Ordering::SeqCst));
        assert_eq!(window.done(), ["seen"]);
    }
}
