//! The desktop half: the endpoint, saving and quitting, restoring the windows, and on Linux installing and restarting.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde::Serialize;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Runtime, Window};

use crate::hooks::{SAVE_TIMEOUT, SaveError};
use crate::protocol::{PrepareOutcome, Status};
use crate::restore::{DesktopId, Geometry};
use crate::server::{self, App};
use crate::state::{Shared, UpdateRestart, lock};
#[cfg(windows)]
use crate::virtual_desktop;
use crate::work::{Purpose, Refusal, Snapshot, Works};

/// How long the event loop has to quit or restart before the process is made to. With saving and interrupting, this
/// stays within the time that `client::exit` waits (asserted there)
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(5);
/// How long `status` waits for the event loop to tell whether a window is shown
const VISIBILITY_TIMEOUT: Duration = Duration::from_secs(1);
/// Windows: how long saving waits for the virtual desktops of the windows. Explorer answers in milliseconds; while it
/// is stuck it does not answer at all, and nothing tells that
pub(crate) const DESKTOP_TIMEOUT: Duration = Duration::from_secs(1);
/// How long after the app is up a window that is not made yet is still to be minimized and on its virtual desktop as
/// it was
const STARTUP_FOR: Duration = Duration::from_secs(10);
/// How often a replaced executable is looked for
#[cfg(target_os = "linux")]
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// How long until dpkg is asked again about a package that is not set up
#[cfg(target_os = "linux")]
const RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// The outcome of `restart`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum RestartOutcome {
    Restarting,
    /// Linux, after an install: work that was not confirmed is in progress, and the app restarts by itself once it ends
    Deferred {
        status: Status,
    },
    /// Work that was not confirmed is in progress: ask the user, then restart with `status.mark`
    Confirm {
        status: Status,
    },
    /// The app is already quitting
    Busy,
}

/// The outcome of `install_deb`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum InstallOutcome {
    Installed,
    /// The password prompt was dismissed: nothing changed
    Cancelled,
    /// Work that was not confirmed is in progress: ask the user, then install again with `status.mark`
    Confirm {
        status: Status,
    },
}

pub(crate) struct Desktop {
    server: Mutex<Option<dev_ipc::local::Server>>,
    /// The windows that were visible at `prepare`, shown again when the app saves once more, each with its virtual
    /// desktop then (Windows)
    visible_at_prepare: Mutex<BTreeMap<String, Option<DesktopId>>>,
    /// The window that had the focus when the app started: it gets it back from a window moved to another desktop
    #[cfg(windows)]
    in_front: virtual_desktop::Hwnd,
    /// The windows whose page has finished loading
    #[cfg(windows)]
    loaded: Mutex<BTreeSet<String>>,
    #[cfg(target_os = "linux")]
    watch: Option<Mutex<crate::replaced::Watch>>,
    #[cfg(target_os = "linux")]
    self_restart: Mutex<crate::replaced::SelfRestart>,
    /// Told when a window gets the focus: a restart that waits for it goes on
    #[cfg(target_os = "linux")]
    focused: tokio::sync::Notify,
    #[cfg(target_os = "linux")]
    places: Mutex<Places>,
}

/// Linux: what is known of the windows' sizes and positions. Until a window is first shown, tao reports what it was made
/// with.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Places {
    /// The windows that have been on screen
    shown: BTreeSet<String>,
    /// What the restore gave each window
    restored: BTreeMap<String, Geometry>,
    /// The restored windows that are to be moved again once they have their size
    unplaced: Unplaced,
}

/// Linux (X11): a shown window that is moved and then resized ends up elsewhere, as the window manager places it once
/// it takes the new size. So a restored window is moved once more when it reports that size, and only then: what the
/// user does with it afterwards stays. Under Wayland, where an app cannot place its windows, moving does nothing.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct Unplaced(BTreeMap<String, Place>);

/// The size a window is to have, and where it then goes
#[cfg(any(target_os = "linux", test))]
struct Place {
    size: (u32, u32),
    position: (i32, i32),
}

#[cfg(any(target_os = "linux", test))]
impl Unplaced {
    /// `current`: the size the window has before the restore gives it `geometry`. One that has it already is not
    /// resized, so the move of the restore holds.
    fn note(&mut self, label: &str, current: Option<(u32, u32)>, geometry: Geometry) {
        match (geometry.size, geometry.position) {
            (Some(size), Some(position)) if current != Some(size) => {
                self.0.insert(label.to_owned(), Place { size, position });
            }
            _ => {
                self.0.remove(label);
            }
        }
    }

    /// Where to move the window that now has `size`, if this is when.
    fn resized(&mut self, label: &str, size: (u32, u32)) -> Option<(i32, i32)> {
        if self.0.get(label)?.size != size {
            return None;
        }
        self.0.remove(label).map(|place| place.position)
    }
}

impl Desktop {
    pub(crate) fn new() -> Self {
        Self {
            server: Mutex::default(),
            visible_at_prepare: Mutex::default(),
            #[cfg(windows)]
            in_front: virtual_desktop::in_front(),
            #[cfg(windows)]
            loaded: Mutex::default(),
            #[cfg(target_os = "linux")]
            watch: crate::replaced::Watch::of_current_exe().map(Mutex::new),
            #[cfg(target_os = "linux")]
            self_restart: Mutex::default(),
            #[cfg(target_os = "linux")]
            focused: tokio::sync::Notify::new(),
            #[cfg(target_os = "linux")]
            places: Mutex::default(),
        }
    }
}

/// The geometry to save of a window, `read` from it. One that has not been shown keeps what the restore gave it, or
/// nothing: what is read is not its own.
#[cfg(target_os = "linux")]
fn known(read: Geometry, shown: bool, restored: Option<Geometry>) -> Geometry {
    if read.visible || shown {
        return read;
    }
    Geometry {
        visible: false,
        minimized: false,
        ..restored.unwrap_or_default()
    }
}

/// Whether a restart takes the focus from no other app, by the (shown, focused) windows there are: this app has it, or
/// shows no window. A minimized window counts as shown, as it is given the focus before it is minimized again.
#[cfg(target_os = "linux")]
fn takes_no_focus(windows: impl IntoIterator<Item = (bool, bool)>) -> bool {
    let mut shown = false;
    for (visible, focused) in windows {
        if focused {
            return true;
        }
        shown |= visible;
    }
    !shown
}

/// What the windows themselves tell: all but their virtual desktops.
fn geometry_of_windows<R: Runtime>(app: &AppHandle<R>) -> BTreeMap<String, Geometry> {
    app.webview_windows()
        .into_iter()
        .map(|(label, window)| {
            let visible = window.is_visible().unwrap_or(true);
            let maximized = window.is_maximized().unwrap_or(false);
            let minimized = window.is_minimized().unwrap_or(false);
            // A full screen's size is not the window's own, and the restored window is not full screen
            let fullscreen = window.is_fullscreen().unwrap_or(false);
            let plain = !maximized && !minimized && !fullscreen;
            let size = plain.then(|| window.inner_size().ok()).flatten();
            let position = plain.then(|| window.outer_position().ok()).flatten();
            let geometry = Geometry {
                visible,
                maximized,
                minimized,
                size: size.map(|s| (s.width, s.height)),
                position: position.map(|p| (p.x, p.y)),
                desktop: None,
            };
            (label, geometry)
        })
        .collect()
}

/// What brings a window back to how it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Move(i32, i32),
    Resize(u32, u32),
    Maximize,
    Show,
    Hide,
    Minimize,
}

/// `starting`: the window is made as the app starts, so it is also shown or hidden as it was; one opened later keeps
/// what the app asks for. Minimizing does not depend on it: a window that another thread makes is reported only once
/// the app is up.
fn steps(geometry: Geometry, starting: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    // Moved first: moving to a screen of another scale afterwards would change the size
    if let Some((x, y)) = geometry.position {
        steps.push(Step::Move(x, y));
    }
    if let Some((width, height)) = geometry.size {
        steps.push(Step::Resize(width, height));
    }
    if geometry.maximized {
        steps.push(Step::Maximize);
    }
    if starting {
        let shown = if geometry.visible {
            Step::Show
        } else {
            Step::Hide
        };
        steps.push(shown);
    }
    if geometry.visible && geometry.minimized {
        steps.push(Step::Minimize);
    }
    steps
}

fn apply_geometry<R: Runtime>(
    window: &Window<R>,
    geometry: Geometry,
    starting: bool,
) -> tauri::Result<()> {
    for step in steps(geometry, starting) {
        match step {
            Step::Move(x, y) => window.set_position(PhysicalPosition::new(x, y))?,
            Step::Resize(width, height) => window.set_size(PhysicalSize::new(width, height))?,
            Step::Maximize => window.maximize()?,
            Step::Show => window.show()?,
            Step::Hide => window.hide()?,
            Step::Minimize => window.minimize()?,
        }
    }
    Ok(())
}

impl<R: Runtime> Shared<R> {
    /// Listens for requests, and on Linux watches for a new executable.
    pub(crate) fn start(self: &Arc<Self>) {
        let runtime = tauri::async_runtime::handle();
        let _entered = runtime.inner().enter();
        let server = dev_ipc::local::endpoint(&self.app_id, server::CHANNEL)
            .and_then(|endpoint| server::bind(endpoint, self.clone()));
        match server {
            Ok(server) => *lock(&self.desktop.server) = Some(server),
            Err(e) => self.log.warn(&format!("cannot listen: {e}")),
        }
        #[cfg(target_os = "linux")]
        self.clone().watch_replacement();
    }

    pub(crate) fn stop(&self) {
        // Dropping it stops listening and removes the socket
        drop(lock(&self.desktop.server).take());
    }

    /// Called once the app is up: the windows of its start are made in a moment, also those of other threads. One made
    /// later is opened by the user or to show something, so it is not minimized or moved to another virtual desktop.
    pub(crate) fn expire_startup_only_later(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(STARTUP_FOR).await;
            self.store.expire_startup_only();
        });
    }

    /// What `read` says of the app, asked on the main thread; `None` if the event loop does not answer in a moment.
    fn ask_windows<T: Send + 'static>(
        &self,
        read: impl FnOnce(&AppHandle<R>) -> T + Send + 'static,
    ) -> Option<T> {
        let (answer, answered) = mpsc::channel();
        let app = self.app.clone();
        // Runs at once if this is the main thread
        let _ = self.app.run_on_main_thread(move || {
            let _ = answer.send(read(&app));
        });
        answered.recv_timeout(VISIBILITY_TIMEOUT).ok()
    }

    /// Whether a window is shown. True if the event loop does not answer in a moment: a frozen app keeps its window on
    /// screen.
    fn window_visible(&self) -> bool {
        self.ask_windows(|app| {
            let windows = app.webview_windows();
            windows.values().any(|w| w.is_visible().unwrap_or(false))
        })
        .unwrap_or(true)
    }

    /// Whether restarting by itself now moves the focus away from no other app. The window manager gives a new window
    /// the focus, and on Wayland an app cannot ask it not to.
    #[cfg(target_os = "linux")]
    fn restart_takes_no_focus(&self) -> bool {
        self.ask_windows(|app| {
            let windows = app.webview_windows();
            takes_no_focus(windows.values().map(|w| {
                let visible = w.is_visible().unwrap_or(true);
                (visible, w.is_focused().unwrap_or(false))
            }))
        })
        // A frozen app: not now
        .unwrap_or(false)
    }

    /// Notes what a window's events tell: that it has been on screen, and that it has the focus.
    #[cfg(target_os = "linux")]
    pub(crate) fn window_changed(&self, label: &str, focused: bool) {
        if focused {
            self.desktop.focused.notify_one();
        }
        if lock(&self.desktop.places).shown.contains(label) {
            return;
        }
        let window = self.app.get_webview_window(label);
        if window.is_some_and(|w| w.is_visible().unwrap_or(false)) {
            lock(&self.desktop.places).shown.insert(label.to_owned());
        }
    }

    /// Moves a restored window once more when it has the size the restore gave it.
    #[cfg(target_os = "linux")]
    pub(crate) fn window_resized(&self, label: &str, size: PhysicalSize<u32>) {
        let size = (size.width, size.height);
        let position = lock(&self.desktop.places).unplaced.resized(label, size);
        if let (Some((x, y)), Some(window)) = (position, self.app.get_webview_window(label)) {
            let _ = window.set_position(PhysicalPosition::new(x, y));
        }
    }

    /// Windows: the page of a window has finished loading.
    #[cfg(windows)]
    pub(crate) fn page_loaded(&self, label: &str) {
        lock(&self.desktop.loaded).insert(label.to_owned());
    }

    /// Forgets a window that is gone: one made later under its name is another.
    pub(crate) fn window_destroyed(&self, label: &str) {
        #[cfg(target_os = "linux")]
        {
            let mut places = lock(&self.desktop.places);
            places.shown.remove(label);
            places.restored.remove(label);
            places.unplaced.0.remove(label);
        }
        #[cfg(windows)]
        lock(&self.desktop.loaded).remove(label);
    }

    fn status_now(&self) -> Status {
        self.status_of(self.window_visible(), self.executable_replaced())
    }

    fn status_with(&self, snapshot: Snapshot) -> Status {
        let mut status = self.status_now();
        snapshot.apply(&mut status);
        status
    }

    fn executable_replaced(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.desktop
                .watch
                .as_ref()
                .is_some_and(|watch| lock(watch).replaced())
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Whether the app restarts by itself once its executable is replaced
    fn watches_executable(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.desktop.watch.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Saves and interrupts, before closing for `purpose`.
    async fn save(&self, purpose: Purpose) -> Result<(), SaveError> {
        // Saving again after `prepare`: the installer hid them
        let at_prepare = self.show_windows_hidden_since_prepare();
        // What a window takes from now on stays for the next start too
        self.store.start_closing();
        let app = self.app.clone();
        let windows = tokio::task::spawn_blocking(move || geometry_of_windows(&app));
        let mut geometry = match tokio::time::timeout(SAVE_TIMEOUT, windows).await {
            Ok(Ok(geometry)) => Some(geometry),
            _ => {
                self.log.warn("cannot read the windows");
                None
            }
        };
        #[cfg(windows)]
        if let Some(geometry) = &mut geometry {
            self.add_desktops(geometry).await;
        }
        // Restarting after `prepare`: shown again, the windows are on the desktop in front, not where they were
        if purpose == Purpose::Restart {
            for (label, window) in geometry.iter_mut().flatten() {
                if let Some(&desktop) = at_prepare.get(label) {
                    window.desktop = desktop;
                }
            }
        }
        #[cfg(target_os = "linux")]
        let geometry = geometry.map(|windows| {
            let places = lock(&self.desktop.places);
            let as_known = |(label, read): (String, Geometry)| {
                let shown = places.shown.contains(&label);
                let restored = places.restored.get(&label).copied();
                (label, known(read, shown, restored))
            };
            windows
                .into_iter()
                .map(as_known)
                .collect::<BTreeMap<_, _>>()
        });
        if purpose == Purpose::Prepare {
            *lock(&self.desktop.visible_at_prepare) = geometry
                .iter()
                .flatten()
                .filter(|(_, g)| g.visible)
                .map(|(label, g)| (label.clone(), g.desktop))
                .collect();
        }
        self.save_now(geometry).await
    }

    /// Windows: adds to `geometry` the virtual desktop of each shown window (a hidden one is on none). Asked apart from
    /// the rest, which is saved also while Explorer does not answer.
    #[cfg(windows)]
    async fn add_desktops(&self, geometry: &mut BTreeMap<String, Geometry>) {
        let shown: Vec<String> = geometry
            .iter()
            .filter(|(_, g)| g.visible)
            .map(|(label, _)| label.clone())
            .collect();
        let app = self.app.clone();
        let (answer, answered) = tokio::sync::oneshot::channel();
        // A thread of its own, not one of the runtime's: a call that never returns must not hold up its end
        std::thread::spawn(move || {
            let desktop_of_label = |label: String| {
                let handle = app.get_webview_window(&label)?.hwnd().ok()?;
                let desktop =
                    virtual_desktop::desktop_of(virtual_desktop::Hwnd(handle.0 as isize))?;
                Some((label, desktop))
            };
            let desktops: Vec<_> = shown.into_iter().filter_map(desktop_of_label).collect();
            let _ = answer.send(desktops);
        });
        let Ok(Ok(desktops)) = tokio::time::timeout(DESKTOP_TIMEOUT, answered).await else {
            self.log
                .warn("cannot read the virtual desktops of the windows");
            return;
        };
        for (label, desktop) in desktops {
            if let Some(window) = geometry.get_mut(&label) {
                window.desktop = Some(desktop);
            }
        }
    }

    /// Saves and interrupts, then quits or restarts (`prepare` stays). On a task of its own, so that it goes on when
    /// the one who waits for it goes away. If what must not be lost cannot be saved, the app goes on running.
    fn close(self: Arc<Self>, purpose: Purpose) -> JoinHandle<Result<(), SaveError>> {
        tauri::async_runtime::spawn(async move {
            if let Err(e) = self.save(purpose).await {
                self.log.warn(&e.detail());
                self.keep_running(purpose);
                return Err(e);
            }
            if purpose == Purpose::Prepare {
                self.works.prepared();
            } else {
                tauri::async_runtime::spawn(self.quit(purpose));
            }
            Ok(())
        })
    }

    /// Saves once more and restarts. Also when what must not be lost cannot be saved: after `prepare` the installer has
    /// hidden the windows and taken away the tray and single instance, and what `prepare` saved stays in the file.
    fn restart_after_abort(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            if let Err(e) = self.save(Purpose::Restart).await {
                self.log.warn(&e.detail());
            }
            self.quit(Purpose::Restart).await;
        });
    }

    /// What [`close`](Self::close) came to.
    async fn closed(
        &self,
        purpose: Purpose,
        task: JoinHandle<Result<(), SaveError>>,
    ) -> Result<(), SaveError> {
        task.await.unwrap_or_else(|e| {
            self.keep_running(purpose);
            Err(SaveError::new(io::Error::other(e)))
        })
    }

    /// Closing for `purpose` failed.
    fn keep_running(&self, purpose: Purpose) {
        self.store.reopen();
        lock(&self.desktop.visible_at_prepare).clear();
        #[cfg(target_os = "linux")]
        lock(&self.desktop.self_restart).not_saved(std::time::Instant::now());
        self.works.cancel(purpose);
    }

    /// Quits or restarts, and makes the process do so if the event loop does not.
    async fn quit(self: Arc<Self>, purpose: Purpose) {
        if purpose == Purpose::Restart {
            self.app.request_restart();
            tokio::time::sleep(EXIT_GRACE).await;
            tauri::process::restart(&self.app.env());
        }
        self.app.exit(0);
        tokio::time::sleep(EXIT_GRACE).await;
        std::process::exit(0);
    }

    /// The installer hides the windows before it starts. Returns what `prepare` noted of the windows shown here.
    fn show_windows_hidden_since_prepare(&self) -> BTreeMap<String, Option<DesktopId>> {
        let hidden = std::mem::take(&mut *lock(&self.desktop.visible_at_prepare));
        for label in hidden.keys() {
            if let Some(window) = self.app.get_webview_window(label) {
                let _ = window.show();
            }
        }
        hidden
    }

    /// Puts a new window as it was when the app quit for this start.
    pub(crate) fn restore_window(self: &Arc<Self>, window: &Window<R>) {
        let starting = self.store.starting();
        let Some(geometry) = self.store.take_geometry(window.label()) else {
            return;
        };
        #[cfg(target_os = "linux")]
        {
            let current = window.inner_size().ok().map(|s| (s.width, s.height));
            let mut places = lock(&self.desktop.places);
            places.restored.insert(window.label().to_owned(), geometry);
            places.unplaced.note(window.label(), current, geometry);
        }
        // Out of sight before anything shows it on the desktop in front
        #[cfg(windows)]
        let elsewhere = geometry.desktop.and_then(|desktop| {
            let handle = virtual_desktop::Hwnd(window.hwnd().ok()?.0 as isize);
            Some((handle, desktop, virtual_desktop::Cloak::new(handle)))
        });
        if let Err(e) = apply_geometry(window, geometry, starting) {
            let label = window.label();
            self.log
                .warn(&format!("cannot restore the window {label}: {e}"));
        }
        #[cfg(windows)]
        if let Some((handle, desktop, cloak)) = elsewhere {
            let label = window.label().to_owned();
            self.clone()
                .return_to_desktop(label, handle, desktop, cloak);
        }
    }

    /// Windows: puts a restored window back on the virtual desktop it was on, from a thread of its own, keeping it out
    /// of sight until then (see `virtual_desktop.rs`).
    #[cfg(windows)]
    fn return_to_desktop(
        self: Arc<Self>,
        label: String,
        window: virtual_desktop::Hwnd,
        desktop: DesktopId,
        cloak: virtual_desktop::Cloak,
    ) {
        std::thread::spawn(move || {
            let restored = virtual_desktop::Restored {
                window,
                before: self.desktop.in_front,
            };
            let (shared, name) = (self.clone(), label.clone());
            // The app may still show and focus its windows while it starts, and its page until it has loaded
            let ready =
                move || !shared.store.starting() && lock(&shared.desktop.loaded).contains(&name);
            let limits = &virtual_desktop::LIMITS;
            if let Err(e) = virtual_desktop::bring_back(cloak, restored, desktop, ready, limits) {
                self.log.warn(&format!(
                    "the window {label} is not put back on its virtual desktop: {e}"
                ));
            }
        });
    }

    /// Restarts by itself once the executable is replaced, its package is set up, nothing is in progress and no other
    /// app loses the focus by it (installed by hand, or by Pinohub while work was going on).
    #[cfg(target_os = "linux")]
    fn watch_replacement(self: Arc<Self>) {
        if self.desktop.watch.is_none() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let mut wait = WATCH_INTERVAL;
            loop {
                // Also at once when a window gets the focus, so that a restart that waited goes on as the user arrives
                let next = std::mem::replace(&mut wait, WATCH_INTERVAL);
                let _ = tokio::time::timeout(next, self.desktop.focused.notified()).await;
                let exe = self.desktop.watch.as_ref().and_then(|watch| {
                    let mut watch = lock(watch);
                    let settled = watch.settled(std::time::Instant::now());
                    settled.then(|| watch.path().to_owned())
                });
                let Some(exe) = exe else {
                    continue;
                };
                if !self.may_restart() || !self.restart_takes_no_focus() {
                    continue;
                }
                // Not while dpkg works on the package, nor after it failed
                let configured = tokio::task::spawn_blocking(move || crate::deb::configured(&exe));
                if !configured.await.unwrap_or(false) {
                    wait = RECHECK_INTERVAL;
                    continue;
                }
                // A hold or work may have started, or the focus left, meanwhile
                if self.may_restart()
                    && self.restart_takes_no_focus()
                    && self.works.close(Purpose::Restart, None).is_ok()
                {
                    // It logs why it could not, and tries again later
                    let _ = self.clone().close(Purpose::Restart).await;
                }
            }
        });
    }

    #[cfg(target_os = "linux")]
    fn may_restart(&self) -> bool {
        self.holds.load(std::sync::atomic::Ordering::SeqCst) == 0
            && lock(&self.desktop.self_restart).allowed(std::time::Instant::now())
            && self.works.phase() == crate::work::Phase::Running
            && self.works.check(None).is_ok()
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn install_deb(
        self: Arc<Self>,
        package: Arc<crate::deb::Package>,
        confirmed: Option<&str>,
    ) -> Result<InstallOutcome, String> {
        use crate::deb::Installed;

        // Work that started during the download is not confirmed yet
        if let Err(snapshot) = self.works.check(confirmed) {
            return Ok(InstallOutcome::Confirm {
                status: self.status_with(snapshot),
            });
        }
        let hold = crate::state::RestartHold::new(self.holds.clone());
        let task = tokio::task::spawn_blocking(move || crate::deb::install(&package.0));
        let installed = match task.await {
            Ok(installed) => installed,
            Err(e) => Err(e.to_string()),
        };
        // Before the hold ends
        if let Ok(outcome) = &installed {
            lock(&self.desktop.self_restart).installed(outcome, std::time::Instant::now());
        }
        drop(hold);
        match installed? {
            Installed::Done => Ok(InstallOutcome::Installed),
            Installed::Cancelled => Ok(InstallOutcome::Cancelled),
            Installed::Failed(message) => Err(message),
        }
    }
}

impl<R: Runtime> App for Shared<R> {
    fn works(&self) -> &Works {
        &self.works
    }

    fn replaced(&self) -> bool {
        self.executable_replaced()
    }

    fn status(&self) -> Status {
        self.status_now()
    }

    fn restart_asked(&self) {
        #[cfg(target_os = "linux")]
        lock(&self.desktop.self_restart).asked();
    }

    fn leave(self: Arc<Self>, purpose: Purpose) {
        self.close(purpose);
    }
}

impl<R: Runtime> UpdateRestart<R> {
    /// The state of this app. It asks the windows, so it may block for a moment.
    pub fn status(&self) -> Status {
        self.0.status_now()
    }

    /// Saves and interrupts, before the app installs its own update with an installer that quits it. Calling it again
    /// without [`abort`](Self::abort) asks and saves again. Fails, and the app goes on running, when what must not be
    /// lost cannot be saved.
    pub async fn prepare(&self, confirmed: Option<&str>) -> Result<PrepareOutcome, SaveError> {
        match self.0.works.close(Purpose::Prepare, confirmed) {
            Ok(()) => {
                let task = self.0.clone().close(Purpose::Prepare);
                self.0.closed(Purpose::Prepare, task).await?;
                Ok(PrepareOutcome::Ready)
            }
            Err(Refusal::Confirm(snapshot)) => Ok(PrepareOutcome::Confirm {
                status: self.0.status_with(snapshot),
            }),
            Err(Refusal::Closing(_) | Refusal::Prepared) => Ok(PrepareOutcome::Busy),
        }
    }

    /// Saves again and restarts, after [`prepare`](Self::prepare) when the installer did not start. Without asking
    /// about work: the installer has hidden the windows and taken away the tray and single instance, which a restart
    /// brings back. Restarts also when this save fails.
    pub fn abort(&self) {
        if self.0.works.abort() {
            self.0.clone().restart_after_abort();
        }
    }

    /// Saves and restarts. Fails, and the app goes on running, when what must not be lost cannot be saved.
    pub async fn restart(&self, confirmed: Option<&str>) -> Result<RestartOutcome, SaveError> {
        self.0.restart_asked();
        match self.0.works.close(Purpose::Restart, confirmed) {
            Ok(()) => {
                let task = self.0.clone().close(Purpose::Restart);
                self.0.closed(Purpose::Restart, task).await?;
                Ok(RestartOutcome::Restarting)
            }
            Err(Refusal::Closing(Purpose::Restart)) => Ok(RestartOutcome::Restarting),
            Err(Refusal::Confirm(snapshot)) => {
                let status = self.0.status_with(snapshot);
                if status.replaced && self.0.watches_executable() {
                    Ok(RestartOutcome::Deferred { status })
                } else {
                    Ok(RestartOutcome::Confirm { status })
                }
            }
            Err(Refusal::Closing(_) | Refusal::Prepared) => Ok(RestartOutcome::Busy),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn restarting_by_itself_takes_the_focus_from_no_other_app() {
        // No window, or all hidden: nothing gets the focus
        assert!(takes_no_focus([]));
        assert!(takes_no_focus([(false, false), (false, false)]));
        // The app has it
        assert!(takes_no_focus([(true, false), (true, true)]));
        // Shown (or minimized) while another app is used
        assert!(!takes_no_focus([(true, false)]));
        assert!(!takes_no_focus([(false, false), (true, false)]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_read_of_a_window_never_shown_is_not_saved() {
        // As tao reports a hidden window that has never been on screen
        let made = Geometry {
            size: Some((1200, 800)),
            position: Some((0, 0)),
            ..Geometry::default()
        };
        assert_eq!(known(made, false, None), Geometry::default());
        // What the restore gave it stays, hidden as it is now
        let restored = Geometry {
            visible: true,
            maximized: true,
            minimized: true,
            size: Some((640, 480)),
            position: Some((30, 40)),
            desktop: None,
        };
        let hidden = Geometry {
            visible: false,
            minimized: false,
            ..restored
        };
        assert_eq!(known(made, false, Some(restored)), hidden);
        // Shown before it was hidden, or shown now: its own
        assert_eq!(known(made, true, Some(restored)), made);
        let visible = Geometry {
            visible: true,
            ..made
        };
        assert_eq!(known(visible, false, Some(restored)), visible);
    }

    fn geometry(visible: bool, minimized: bool) -> Geometry {
        Geometry {
            visible,
            minimized,
            size: Some((800, 600)),
            position: Some((10, 20)),
            ..Geometry::default()
        }
    }

    #[test]
    fn a_resized_window_is_moved_once_more_when_it_has_its_size_and_never_again() {
        let mut unplaced = Unplaced::default();
        unplaced.note("main", Some((1100, 720)), geometry(true, false));
        // Reports from before the resize
        assert_eq!(unplaced.resized("main", (1100, 720)), None);
        assert_eq!(unplaced.resized("other", (800, 600)), None);
        assert_eq!(unplaced.resized("main", (800, 600)), Some((10, 20)));
        // The user resizes it, and back
        assert_eq!(unplaced.resized("main", (800, 600)), None);
        // Not resized by the restore: its move holds
        unplaced.note("main", Some((800, 600)), geometry(true, false));
        assert_eq!(unplaced.resized("main", (800, 600)), None);
        // Nothing to place
        unplaced.note("main", Some((1100, 720)), Geometry::default());
        assert!(unplaced.0.is_empty());
    }

    #[test]
    fn a_window_is_moved_before_it_is_sized_and_minimized_also_when_made_late() {
        let placed = [Step::Move(10, 20), Step::Resize(800, 600)];
        let with = |rest: &[Step]| [&placed[..], rest].concat();
        assert_eq!(steps(geometry(true, false), true), with(&[Step::Show]));
        assert_eq!(
            steps(geometry(true, true), true),
            with(&[Step::Show, Step::Minimize])
        );
        assert_eq!(steps(geometry(false, true), true), with(&[Step::Hide]));
        // Made after the app is up: shown or hidden as the app asks
        assert_eq!(steps(geometry(true, true), false), with(&[Step::Minimize]));
        assert_eq!(steps(geometry(false, false), false), with(&[]));
        let maximized = Geometry {
            visible: true,
            maximized: true,
            ..Geometry::default()
        };
        assert_eq!(steps(maximized, false), [Step::Maximize]);
    }
}
