//! The desktop half: the endpoint, saving and quitting, restoring the windows, and on Linux installing and restarting.

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde::Serialize;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Runtime, Window};

use crate::hooks::{Hook, HookPhase, Owner, SAVE_TIMEOUT, SaveError, save_and_interrupt};
use crate::protocol::Status;
use crate::restore::{Geometry, Saved};
use crate::server::{self, App};
use crate::state::{Shared, UpdateRestart, lock, now_ms};
use crate::work::{Phase, Purpose, Refusal, Snapshot, Works};

/// How long the event loop has to quit or restart before the process is made to. With saving and interrupting, this
/// stays within the time that `client::exit` waits (asserted there)
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(5);
/// How long `status` waits for the event loop to tell whether a window is shown
const VISIBILITY_TIMEOUT: Duration = Duration::from_secs(1);
/// How long after the app is up a window that is not made yet is still to be minimized as it was
const MINIMIZE_FOR: Duration = Duration::from_secs(10);
/// How often a replaced executable is looked for
#[cfg(target_os = "linux")]
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// How long until dpkg is asked again about a package that is not set up
#[cfg(target_os = "linux")]
const RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// The outcome of `prepare`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum PrepareOutcome {
    /// Saved and interrupted: the installer may run now
    Ready,
    /// Work that was not confirmed is in progress: ask the user, then prepare again with `status.mark`
    Confirm { status: Status },
    /// The app is already quitting or restarting
    Busy,
}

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
    /// The windows that were visible at `prepare`, shown again when the app saves once more
    visible_at_prepare: Mutex<Vec<String>>,
    #[cfg(target_os = "linux")]
    watch: Option<Mutex<crate::replaced::Watch>>,
    #[cfg(target_os = "linux")]
    self_restart: Mutex<crate::replaced::SelfRestart>,
}

impl Desktop {
    pub(crate) fn new() -> Self {
        Self {
            server: Mutex::default(),
            visible_at_prepare: Mutex::default(),
            #[cfg(target_os = "linux")]
            watch: crate::replaced::Watch::of_current_exe().map(Mutex::new),
            #[cfg(target_os = "linux")]
            self_restart: Mutex::default(),
        }
    }
}

fn geometry_of_windows<R: Runtime>(app: &AppHandle<R>) -> BTreeMap<String, Geometry> {
    app.webview_windows()
        .into_iter()
        .map(|(label, window)| {
            let visible = window.is_visible().unwrap_or(true);
            let maximized = window.is_maximized().unwrap_or(false);
            let minimized = window.is_minimized().unwrap_or(false);
            let plain = !maximized && !minimized;
            let size = plain.then(|| window.inner_size().ok()).flatten();
            let position = plain.then(|| window.outer_position().ok()).flatten();
            let geometry = Geometry {
                visible,
                maximized,
                minimized,
                size: size.map(|s| (s.width, s.height)),
                position: position.map(|p| (p.x, p.y)),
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

/// A hook that runs on a thread of its own.
fn blocking<T: Send + 'static>(
    run: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Hook<T> {
    Box::pin(async move {
        match tokio::task::spawn_blocking(run).await {
            Ok(result) => result,
            Err(e) => Err(e.to_string()),
        }
    })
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
    /// later is opened by the user or to show something, so it is not minimized.
    pub(crate) fn stop_minimizing_later(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(MINIMIZE_FOR).await;
            self.store.stop_minimizing();
        });
    }

    /// Whether a window is shown. True if the event loop does not answer in a moment: a frozen app keeps its window on
    /// screen.
    fn window_visible(&self) -> bool {
        let (answer, answered) = mpsc::channel();
        let app = self.app.clone();
        // Runs at once if this is the main thread
        let _ = self.app.run_on_main_thread(move || {
            let windows = app.webview_windows();
            let visible = windows.values().any(|w| w.is_visible().unwrap_or(false));
            let _ = answer.send(visible);
        });
        answered.recv_timeout(VISIBILITY_TIMEOUT).unwrap_or(true)
    }

    fn status_now(&self) -> Status {
        let mut status = Status {
            app_id: self.app_id.clone(),
            version: self.app.package_info().version.to_string(),
            pid: std::process::id(),
            exe: self.exe.clone(),
            window_visible: self.window_visible(),
            work: Vec::new(),
            mark: String::new(),
            replaced: self.executable_replaced(),
            closing: self.works.phase() != Phase::Running,
        };
        self.works.snapshot().apply(&mut status);
        status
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

    fn save_hooks_now(&self) -> Vec<(Owner, Hook<Saved>)> {
        let mut hooks = self.hooks.hooks(HookPhase::Save);
        for (name, hook) in lock(&self.save_hooks).iter() {
            let (app, hook) = (self.app.clone(), hook.clone());
            hooks.push((Owner::Rust(name.clone()), blocking(move || hook(&app))));
        }
        hooks
    }

    fn interrupt_hooks_now(&self) -> Vec<(Owner, Hook<()>)> {
        let mut hooks: Vec<(Owner, Hook<()>)> = Vec::new();
        for (owner, answer) in self.hooks.hooks(HookPhase::Interrupt) {
            hooks.push((owner, Box::pin(async move { answer.await.map(|_| ()) })));
        }
        for (i, hook) in lock(&self.interrupt_hooks).iter().enumerate() {
            let (app, hook) = (self.app.clone(), hook.clone());
            hooks.push((Owner::Rust(i.to_string()), blocking(move || hook(&app))));
        }
        hooks
    }

    /// Saves and interrupts, before closing for `purpose`.
    async fn save(&self, purpose: Purpose) -> Result<(), SaveError> {
        // Saving again after `prepare`: the installer hid them
        self.show_windows_hidden_since_prepare();
        // What a window takes from now on stays for the next start too
        self.store.start_closing();
        let app = self.app.clone();
        let windows = tokio::task::spawn_blocking(move || geometry_of_windows(&app));
        let geometry = match tokio::time::timeout(SAVE_TIMEOUT, windows).await {
            Ok(Ok(geometry)) => Some(geometry),
            _ => {
                self.log.warn("cannot read the windows");
                None
            }
        };
        if purpose == Purpose::Prepare {
            *lock(&self.desktop.visible_at_prepare) = geometry
                .iter()
                .flatten()
                .filter(|(_, g)| g.visible)
                .map(|(label, _)| label.clone())
                .collect();
        }
        let saving = self.save_hooks_now();
        let interrupting = self.interrupt_hooks_now();
        let saved = save_and_interrupt(
            &self.store,
            now_ms(),
            geometry,
            saving,
            interrupting,
            &self.log,
        )
        .await;
        self.hooks.forget_waiting();
        saved
    }

    /// Saves and interrupts, then quits or restarts (`prepare` stays). On a task of its own, so that it goes on when
    /// the one who waits for it goes away. If what must not be lost cannot be saved, the app goes on running.
    fn close(self: Arc<Self>, purpose: Purpose) -> JoinHandle<Result<(), SaveError>> {
        tauri::async_runtime::spawn(async move {
            if let Err(e) = self.save(purpose).await {
                self.log.warn(&e.to_string());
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
                self.log.warn(&e.to_string());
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

    /// The installer hides the windows before it starts.
    fn show_windows_hidden_since_prepare(&self) {
        let hidden = std::mem::take(&mut *lock(&self.desktop.visible_at_prepare));
        for label in hidden {
            if let Some(window) = self.app.get_webview_window(&label) {
                let _ = window.show();
            }
        }
    }

    /// Puts a new window as it was when the app quit for this start.
    pub(crate) fn restore_window(&self, window: &Window<R>) {
        let starting = self.store.starting();
        let Some(geometry) = self.store.take_geometry(window.label()) else {
            return;
        };
        if let Err(e) = apply_geometry(window, geometry, starting) {
            let label = window.label();
            self.log
                .warn(&format!("cannot restore the window {label}: {e}"));
        }
    }

    /// Restarts by itself once the executable is replaced, its package is set up and nothing is in progress (installed
    /// by hand, or by Pinohub while work was going on).
    #[cfg(target_os = "linux")]
    fn watch_replacement(self: Arc<Self>) {
        if self.desktop.watch.is_none() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let mut wait = WATCH_INTERVAL;
            loop {
                tokio::time::sleep(std::mem::replace(&mut wait, WATCH_INTERVAL)).await;
                let exe = self.desktop.watch.as_ref().and_then(|watch| {
                    let mut watch = lock(watch);
                    let settled = watch.settled(std::time::Instant::now());
                    settled.then(|| watch.path().to_owned())
                });
                let Some(exe) = exe else {
                    continue;
                };
                if !self.may_restart() {
                    continue;
                }
                // Not while dpkg works on the package, nor after it failed
                let configured = tokio::task::spawn_blocking(move || crate::deb::configured(&exe));
                if !configured.await.unwrap_or(false) {
                    wait = RECHECK_INTERVAL;
                    continue;
                }
                // A hold or work may have started meanwhile
                if self.may_restart() && self.works.close(Purpose::Restart, None).is_ok() {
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
            && self.works.phase() == Phase::Running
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

    fn geometry(visible: bool, minimized: bool) -> Geometry {
        Geometry {
            visible,
            minimized,
            maximized: false,
            size: Some((800, 600)),
            position: Some((10, 20)),
        }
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
