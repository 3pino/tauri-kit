//! The desktop half: the endpoint, saving and quitting, restoring the windows, and on Linux installing and restarting.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Runtime, Window};

use crate::hooks::{Hook, HookPhase, Limits, Owner, SAVE_TIMEOUT, save_and_interrupt};
use crate::protocol::Status;
use crate::restore::{Geometry, Saved};
use crate::server::{self, App};
use crate::state::{Shared, UpdateRestart, lock, now_ms};
use crate::work::{Phase, Purpose, Refusal, Snapshot, Works};

/// How long the event loop has to quit or restart before the process is made to. With saving and interrupting, this
/// stays within the 30 seconds that `client::exit` waits
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// How often a replaced executable is looked for
#[cfg(target_os = "linux")]
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// How long after `install_deb` the app waits for `restart` before it may restart by itself
#[cfg(target_os = "linux")]
const INSTALL_HOLD: Duration = Duration::from_secs(5 * 60);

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
    /// The windows that were visible at `prepare`, shown again by `abort`
    visible_at_prepare: Mutex<Vec<String>>,
    #[cfg(target_os = "linux")]
    watch: Option<Mutex<crate::replaced::Watch>>,
    /// Set from `install_deb` until `restart`
    #[cfg(target_os = "linux")]
    installed: Mutex<Option<std::time::Instant>>,
}

impl Desktop {
    pub(crate) fn new() -> Self {
        Self {
            server: Mutex::default(),
            visible_at_prepare: Mutex::default(),
            #[cfg(target_os = "linux")]
            watch: crate::replaced::Watch::of_current_exe().map(Mutex::new),
            #[cfg(target_os = "linux")]
            installed: Mutex::default(),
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

/// `starting`: the window is made as the app starts, so it is also shown, hidden or minimized as it was. One opened
/// later keeps what the app asks for.
fn apply_geometry<R: Runtime>(
    window: &Window<R>,
    geometry: Geometry,
    starting: bool,
) -> tauri::Result<()> {
    if let Some((width, height)) = geometry.size {
        window.set_size(PhysicalSize::new(width, height))?;
    }
    if let Some((x, y)) = geometry.position {
        window.set_position(PhysicalPosition::new(x, y))?;
    }
    if geometry.maximized {
        window.maximize()?;
    }
    if !starting {
        return Ok(());
    }
    if !geometry.visible {
        return window.hide();
    }
    window.show()?;
    if geometry.minimized {
        window.minimize()?;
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
            Err(e) => eprintln!("update restart: cannot listen: {e}"),
        }
        #[cfg(target_os = "linux")]
        self.clone().watch_replacement();
    }

    pub(crate) fn stop(&self) {
        // Dropping it stops listening and removes the socket
        drop(lock(&self.desktop.server).take());
    }

    fn status_now(&self) -> Status {
        let window_visible = self
            .app
            .webview_windows()
            .values()
            .any(|w| w.is_visible().unwrap_or(false));
        let mut status = Status {
            app_id: self.app_id.clone(),
            version: self.app.package_info().version.to_string(),
            pid: std::process::id(),
            exe: self.exe.clone(),
            window_visible,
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

    /// Saves and interrupts, then quits or restarts (or, for `prepare`, stays).
    async fn close_now(self: Arc<Self>, purpose: Purpose) {
        // Restarting after `prepare` without `abort`
        self.show_windows_hidden_since_prepare();
        let app = self.app.clone();
        let windows = tokio::task::spawn_blocking(move || geometry_of_windows(&app));
        let geometry = match tokio::time::timeout(SAVE_TIMEOUT, windows).await {
            Ok(Ok(geometry)) => Some(geometry),
            _ => {
                eprintln!("update restart: cannot read the windows");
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
        let save = self.save_hooks_now();
        let interrupt = self.interrupt_hooks_now();
        save_and_interrupt(
            &self.store,
            now_ms(),
            geometry,
            save,
            interrupt,
            Limits::default(),
        )
        .await;
        self.hooks.forget_waiting();
        match purpose {
            Purpose::Prepare => self.works.prepared(),
            Purpose::Exit => {
                self.app.exit(0);
                // The event loop may be stuck
                tokio::time::sleep(EXIT_GRACE).await;
                std::process::exit(0);
            }
            Purpose::Restart => {
                self.app.request_restart();
                tokio::time::sleep(EXIT_GRACE).await;
                tauri::process::restart(&self.app.env());
            }
        }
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
            eprintln!(
                "update restart: cannot restore the window {}: {e}",
                window.label()
            );
        }
    }

    /// Restarts by itself once the executable is replaced and nothing is in progress (installed by hand, or by Pinohub
    /// while work was going on).
    #[cfg(target_os = "linux")]
    fn watch_replacement(self: Arc<Self>) {
        if self.desktop.watch.is_none() {
            return;
        }
        tauri::async_runtime::spawn(async move {
            let mut ticks = tokio::time::interval(WATCH_INTERVAL);
            loop {
                ticks.tick().await;
                let settled = self
                    .desktop
                    .watch
                    .as_ref()
                    .is_some_and(|watch| lock(watch).settled(std::time::Instant::now()));
                if settled
                    && !self.held()
                    && self.works.phase() == Phase::Running
                    && self.works.close(Purpose::Restart, None).is_ok()
                {
                    self.clone().close_now(Purpose::Restart).await;
                }
            }
        });
    }

    #[cfg(target_os = "linux")]
    fn held(&self) -> bool {
        self.holds.load(std::sync::atomic::Ordering::SeqCst) > 0
            || lock(&self.desktop.installed).is_some_and(|at| at.elapsed() < INSTALL_HOLD)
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
        if matches!(installed, Ok(Installed::Done)) {
            *lock(&self.desktop.installed) = Some(std::time::Instant::now());
        }
        drop(hold);
        Ok(match installed? {
            Installed::Done => InstallOutcome::Installed,
            Installed::Cancelled => InstallOutcome::Cancelled,
        })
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

    fn leave(self: Arc<Self>, purpose: Purpose) {
        tauri::async_runtime::spawn(self.close_now(purpose));
    }
}

impl<R: Runtime> UpdateRestart<R> {
    /// The state of this app. It asks the windows, so it may block.
    pub fn status(&self) -> Status {
        self.0.status_now()
    }

    /// Saves and interrupts, before the app installs its own update with an installer that quits it.
    pub async fn prepare(&self, confirmed: Option<&str>) -> PrepareOutcome {
        match self.0.works.close(Purpose::Prepare, confirmed) {
            Ok(()) => {
                self.0.clone().close_now(Purpose::Prepare).await;
                PrepareOutcome::Ready
            }
            Err(Refusal::Prepared) => PrepareOutcome::Ready,
            Err(Refusal::Confirm(snapshot)) => PrepareOutcome::Confirm {
                status: self.0.status_with(snapshot),
            },
            Err(Refusal::Closing(_)) => PrepareOutcome::Busy,
        }
    }

    /// Goes on running after [`prepare`](Self::prepare) when the installer did not start: the windows it hid are shown.
    pub fn abort(&self) {
        let shared = &self.0;
        if !shared.works.resume() {
            return;
        }
        if let Err(e) = shared.store.discard() {
            eprintln!("update restart: cannot drop the state to restore: {e}");
        }
        shared.show_windows_hidden_since_prepare();
    }

    /// Saves and restarts.
    pub async fn restart(&self, confirmed: Option<&str>) -> RestartOutcome {
        #[cfg(target_os = "linux")]
        {
            *lock(&self.0.desktop.installed) = None;
        }
        match self.0.works.close(Purpose::Restart, confirmed) {
            Ok(()) => {
                self.0.clone().leave(Purpose::Restart);
                RestartOutcome::Restarting
            }
            Err(Refusal::Closing(Purpose::Restart)) => RestartOutcome::Restarting,
            Err(Refusal::Confirm(snapshot)) => {
                let status = self.0.status_with(snapshot);
                if status.replaced && self.0.watches_executable() {
                    RestartOutcome::Deferred { status }
                } else {
                    RestartOutcome::Confirm { status }
                }
            }
            Err(Refusal::Closing(_) | Refusal::Prepared) => RestartOutcome::Busy,
        }
    }
}
