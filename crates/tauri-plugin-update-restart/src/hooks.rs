//! The hooks run before the app closes: save, then interrupt, each with a time limit, so that a hook that hangs or
//! fails does not keep the app from closing. Except the save of a window that holds what must not be lost: without it,
//! the app does not close.
//!
//! The WebView of a window in the background may not run. So such a window says beforehand what it holds (its
//! snapshot), and that is saved if it does not say in time that it got the request.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::logging::Log;
use crate::restore::{Geometry, Saved, Store};

/// How long saving may take before the app goes on without it.
pub const SAVE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long interrupting may take before the app goes on without it.
pub const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a window that said what it holds gets to say that it got a request, before it is taken to be not running.
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(2);

pub type Hook<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

/// Where a saved value comes from and goes back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    Window(String),
    Rust(String),
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Window(label) => write!(f, "of the window {label}"),
            Self::Rust(name) => write!(f, "{name}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HookPhase {
    Save,
    Interrupt,
}

/// Sent to a window that registered hooks; it answers with `finish_hook`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct HookRequest {
    pub id: u64,
    pub phase: HookPhase,
}

/// Sends a request to a window; false if it cannot be sent.
pub type Sender = Arc<dyn Fn(HookRequest) -> bool + Send + Sync>;

struct Registration {
    save: bool,
    interrupt: bool,
    send: Sender,
}

type Answer = Result<Saved, String>;

/// A request not answered yet.
struct Waiting {
    window: String,
    done: oneshot::Sender<Answer>,
    /// The window said that it got the request: it runs, so its answer is waited for
    received: bool,
}

#[derive(Default)]
struct Inner {
    windows: BTreeMap<String, Registration>,
    /// The windows that hold what must not be lost (`keep`)
    keeping: BTreeSet<String>,
    /// What the windows in the background hold, as they last said it
    snapshots: BTreeMap<String, Saved>,
    waiting: HashMap<u64, Waiting>,
    latest: u64,
}

impl Inner {
    fn waiting_for(&mut self, label: &str, id: u64) -> Option<&mut Waiting> {
        self.waiting.get_mut(&id).filter(|w| w.window == label)
    }

    /// Stops waiting for the request `id` of a window that has not got it but has a snapshot, which is returned.
    fn stand_in(&mut self, id: u64) -> Option<Saved> {
        let waiting = self.waiting.get(&id).filter(|w| !w.received)?;
        let saved = self.snapshots.get(&waiting.window)?.clone();
        self.waiting.remove(&id);
        Some(saved)
    }
}

/// The hooks of the windows (JavaScript).
#[derive(Default)]
pub struct WindowHooks {
    inner: Arc<Mutex<Inner>>,
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

impl WindowHooks {
    /// Replaces the hooks of the window `label`.
    pub fn register(&self, label: &str, save: bool, interrupt: bool, send: Sender) {
        let mut inner = lock(&self.inner);
        inner.windows.insert(
            label.to_owned(),
            Registration {
                save,
                interrupt,
                send,
            },
        );
    }

    /// Whether the window `label` holds what must not be lost: then the app does not close without its save.
    pub fn set_keep(&self, label: &str, keep: bool) {
        let mut inner = lock(&self.inner);
        if keep {
            inner.keeping.insert(label.to_owned());
        } else {
            inner.keeping.remove(label);
        }
    }

    pub fn keeps(&self, label: &str) -> bool {
        lock(&self.inner).keeping.contains(label)
    }

    /// What the window `label` holds while it is in the background, saved in its place if it cannot answer. `None`
    /// withdraws it: the window is in front again, or what it holds is changing.
    pub fn set_snapshot(&self, label: &str, saved: Option<Saved>) {
        let mut inner = lock(&self.inner);
        match saved {
            Some(saved) => inner.snapshots.insert(label.to_owned(), saved),
            None => inner.snapshots.remove(label),
        };
    }

    /// The window `label` got the request `id`.
    pub fn received(&self, label: &str, id: u64) {
        if let Some(waiting) = lock(&self.inner).waiting_for(label, id) {
            waiting.received = true;
        }
    }

    /// Forgets the hooks of a window (closed or reloaded), and stops waiting for its answers. What it held is gone
    /// with it.
    pub fn clear(&self, label: &str) {
        let mut inner = lock(&self.inner);
        inner.windows.remove(label);
        inner.keeping.remove(label);
        inner.snapshots.remove(label);
        inner.waiting.retain(|_, w| w.window != label);
    }

    /// The answer of a window. False if no such request waits for this window.
    pub fn finish(&self, label: &str, id: u64, answer: Answer) -> bool {
        let mut inner = lock(&self.inner);
        if inner.waiting_for(label, id).is_none() {
            return false;
        }
        let Some(waiting) = inner.waiting.remove(&id) else {
            return false;
        };
        let _ = waiting.done.send(answer);
        true
    }

    /// A hook per window that has one for `phase`; it asks the window when it first runs.
    pub fn hooks(&self, phase: HookPhase, log: &Log) -> Vec<(Owner, Hook<Saved>)> {
        let inner = lock(&self.inner);
        inner
            .windows
            .iter()
            .filter(|(_, r)| match phase {
                HookPhase::Save => r.save,
                HookPhase::Interrupt => r.interrupt,
            })
            .map(|(label, registration)| {
                let hook = ask(
                    self.inner.clone(),
                    label.clone(),
                    registration.send.clone(),
                    phase,
                    log.clone(),
                );
                (Owner::Window(label.clone()), hook)
            })
            .collect()
    }

    /// Stops waiting for the requests that were not answered in time.
    pub fn forget_waiting(&self) {
        lock(&self.inner).waiting.clear();
    }
}

fn ask(
    inner: Arc<Mutex<Inner>>,
    label: String,
    send: Sender,
    phase: HookPhase,
    log: Log,
) -> Hook<Saved> {
    Box::pin(async move {
        let (done, mut answer) = oneshot::channel();
        let id = {
            let mut inner = lock(&inner);
            inner.latest += 1;
            let id = inner.latest;
            let waiting = Waiting {
                window: label.clone(),
                done,
                received: false,
            };
            inner.waiting.insert(id, waiting);
            id
        };
        if !send(HookRequest { id, phase }) {
            lock(&inner).waiting.remove(&id);
            return Err("the window cannot be asked".to_owned());
        }
        let closed = |_| "the window closed or reloaded".to_owned();
        if let Ok(answered) = tokio::time::timeout(RECEIVE_TIMEOUT, &mut answer).await {
            return answered.map_err(closed)?;
        }
        // Read now and not as the request was sent: a window that runs withdraws it before what it holds changes
        let stand_in = lock(&inner).stand_in(id);
        if let Some(saved) = stand_in {
            log.warn(&match phase {
                HookPhase::Save => format!(
                    "the window {label} does not answer: what it held in the background is saved"
                ),
                HookPhase::Interrupt => {
                    format!("the window {label} does not answer: it is not interrupted")
                }
            });
            return Ok(saved);
        }
        answer.await.map_err(closed)?
    })
}

/// What must not be lost (`keep`) could not be saved, so the app did not go on closing. Its message is for the app's
/// screen; its source says why.
#[derive(Debug)]
pub struct SaveError(io::Error);

impl SaveError {
    pub(crate) fn new(error: io::Error) -> Self {
        Self(error)
    }

    /// For the log.
    pub(crate) fn detail(&self) -> String {
        format!("cannot save what must not be lost: {}", self.0)
    }
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("入力中の内容を保存できません")
    }
}

impl std::error::Error for SaveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Saves, writes what the next start brings back, then interrupts. If what must not be lost cannot be saved, this fails
/// and nothing is interrupted: the save of an owner that `keeps` such content failed or did not finish in time, or the
/// file cannot be written.
pub async fn save_and_interrupt(
    store: &Store,
    now_ms: u64,
    geometry: Option<BTreeMap<String, Geometry>>,
    save: Vec<(Owner, Hook<Saved>)>,
    interrupt: Vec<(Owner, Hook<()>)>,
    keeps: impl Fn(&Owner) -> bool,
    log: &Log,
) -> Result<(), SaveError> {
    let mut windows = BTreeMap::new();
    let mut rust = BTreeMap::new();
    for (owner, saved) in run("save", save, SAVE_TIMEOUT, log).await {
        let saved = match saved {
            Ok(saved) => saved,
            Err(why) => {
                // Asked after the hooks ran: a window that closed meanwhile holds nothing any more
                if keeps(&owner) {
                    let why = format!("the save hook {owner} {why}");
                    return Err(SaveError(io::Error::other(why)));
                }
                continue;
            }
        };
        match owner {
            Owner::Window(label) => windows.insert(label, saved),
            Owner::Rust(name) => rust.insert(name, saved),
        };
    }
    let must_write = windows
        .values()
        .chain(rust.values())
        .any(|s| s.keep.is_some());
    if let Err(e) = store.write(now_ms, geometry, windows, rust) {
        if must_write {
            return Err(SaveError(e));
        }
        log.warn(&format!("cannot save the state to restore: {e}"));
    }
    run("interrupt", interrupt, INTERRUPT_TIMEOUT, log).await;
    Ok(())
}

/// Runs the hooks at the same time and returns what each returned, or why it did not (it failed, or did not finish
/// within `limit`).
async fn run<T: Send + 'static>(
    phase: &'static str,
    hooks: Vec<(Owner, Hook<T>)>,
    limit: Duration,
    log: &Log,
) -> Vec<(Owner, Result<T, String>)> {
    let mut running = JoinSet::new();
    for (owner, hook) in hooks {
        running.spawn(async move { (owner, tokio::time::timeout(limit, hook).await) });
    }
    let mut done = Vec::new();
    while let Some(joined) = running.join_next().await {
        let (owner, result) = match joined {
            Ok(joined) => joined,
            Err(e) => {
                log.warn(&format!("a {phase} hook failed: {e}"));
                continue;
            }
        };
        let result = match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(format!("failed: {e}")),
            Err(_) => Err(format!("did not finish in {limit:?}")),
        };
        if let Err(why) = &result {
            log.warn(&format!("the {phase} hook {owner} {why}"));
        }
        done.push((owner, result));
    }
    done
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;

    use super::*;

    fn panics() -> Result<Saved, String> {
        panic!("a broken hook")
    }

    fn state(value: &str) -> Saved {
        Saved {
            state: Some(json!(value)),
            keep: None,
        }
    }

    fn keep(value: &str) -> Saved {
        Saved {
            state: None,
            keep: Some(json!(value)),
        }
    }

    fn hook<T>(
        name: &str,
        run: impl Future<Output = Result<T, String>> + Send + 'static,
    ) -> (Owner, Hook<T>) {
        (Owner::Rust(name.to_owned()), Box::pin(run))
    }

    #[tokio::test(start_paused = true)]
    async fn a_hook_that_hangs_or_fails_does_not_block_closing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let store = Store::load(Some(path.clone()), 0);
        let interrupted = Arc::new(AtomicBool::new(false));
        let flag = interrupted.clone();
        let started = tokio::time::Instant::now();

        save_and_interrupt(
            &store,
            0,
            None,
            vec![
                hook("hangs", std::future::pending()),
                hook("fails", async { Err("no".to_owned()) }),
                hook("panics", async { panics() }),
                hook("works", async { Ok(state("kept")) }),
            ],
            vec![
                hook("hangs", std::future::pending()),
                hook("works", async move {
                    flag.store(true, Ordering::SeqCst);
                    Ok(())
                }),
            ],
            |_| false,
            &Log::default(),
        )
        .await
        .unwrap();

        let elapsed = started.elapsed();
        let limit = SAVE_TIMEOUT + INTERRUPT_TIMEOUT;
        assert!(elapsed >= limit && elapsed < limit + Duration::from_secs(1));
        assert!(interrupted.load(Ordering::SeqCst));
        let restored = Store::load(Some(path), 0);
        assert_eq!(restored.take_rust("works"), state("kept"));
        assert_eq!(restored.take_rust("fails"), Saved::default());
    }

    #[tokio::test]
    async fn what_must_not_be_lost_and_cannot_be_written_stops_closing() {
        // A file where the folder goes: nothing can be written there
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let store = Store::load(Some(file.join("update-restart.json")), 0);
        let interrupted = Arc::new(AtomicBool::new(false));
        let close = |saved: Saved| {
            let flag = interrupted.clone();
            let store = &store;
            async move {
                save_and_interrupt(
                    store,
                    0,
                    None,
                    vec![hook("page", async move { Ok(saved) })],
                    vec![hook("call", async move {
                        flag.store(true, Ordering::SeqCst);
                        Ok(())
                    })],
                    |_| false,
                    &Log::default(),
                )
                .await
            }
        };

        let error = close(keep("draft")).await.unwrap_err();
        // What the app's screen shows
        assert_eq!(error.to_string(), "入力中の内容を保存できません");
        assert!(!interrupted.load(Ordering::SeqCst), "nothing is done");
        // Losing only what is on screen does not keep the app from closing
        assert!(close(state("tabs")).await.is_ok());
        assert!(interrupted.load(Ordering::SeqCst));
    }

    /// A window that answers every request with `answer`, from its own task.
    fn window(hooks: &Arc<WindowHooks>, label: &'static str, answer: &'static str) -> Sender {
        let hooks = hooks.clone();
        Arc::new(move |request: HookRequest| {
            let hooks = hooks.clone();
            tokio::spawn(async move {
                assert!(!hooks.finish("another", request.id, Ok(state("wrong"))));
                assert!(hooks.finish(label, request.id, Ok(state(answer))));
            });
            true
        })
    }

    #[tokio::test]
    async fn windows_answer_the_hooks_they_registered() {
        let hooks = Arc::new(WindowHooks::default());
        hooks.register("main", true, false, window(&hooks, "main", "tabs"));
        hooks.register("gone", true, true, Arc::new(|_: HookRequest| false));

        assert!(
            hooks
                .hooks(HookPhase::Interrupt, &Log::default())
                .iter()
                .all(|(owner, _)| *owner == Owner::Window("gone".into()))
        );
        let done = run(
            "save",
            hooks.hooks(HookPhase::Save, &Log::default()),
            Duration::from_secs(60),
            &Log::default(),
        )
        .await;
        let answered = |label: &str| Owner::Window(label.into());
        assert!(done.contains(&(answered("main"), Ok(state("tabs")))));
        let why = Err("failed: the window cannot be asked".to_owned());
        assert!(done.contains(&(answered("gone"), why)));

        hooks.clear("main");
        hooks.clear("gone");
        assert!(hooks.hooks(HookPhase::Save, &Log::default()).is_empty());
    }

    #[tokio::test]
    async fn a_window_that_closes_is_not_waited_for() {
        let hooks = Arc::new(WindowHooks::default());
        let closing = hooks.clone();
        hooks.register(
            "main",
            true,
            false,
            Arc::new(move |_: HookRequest| {
                let closing = closing.clone();
                tokio::spawn(async move { closing.clear("main") });
                true
            }),
        );
        let done = run(
            "save",
            hooks.hooks(HookPhase::Save, &Log::default()),
            Duration::from_secs(60),
            &Log::default(),
        )
        .await;
        let why = Err("failed: the window closed or reloaded".to_owned());
        assert_eq!(done, [(Owner::Window("main".into()), why)]);
    }

    #[tokio::test(start_paused = true)]
    async fn what_a_window_in_the_background_held_is_saved_when_it_does_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let store = Store::load(Some(path.clone()), 0);
        let hooks = Arc::new(WindowHooks::default());
        let close = || {
            let (store, hooks) = (&store, hooks.clone());
            async move {
                let started = tokio::time::Instant::now();
                let closed = save_and_interrupt(
                    store,
                    0,
                    None,
                    hooks.hooks(HookPhase::Save, &Log::default()),
                    hooks
                        .hooks(HookPhase::Interrupt, &Log::default())
                        .into_iter()
                        .map(|(owner, answer)| {
                            let done: Hook<()> = Box::pin(async move { answer.await.map(|_| ()) });
                            (owner, done)
                        })
                        .collect(),
                    |owner| matches!(owner, Owner::Window(label) if hooks.keeps(label)),
                    &Log::default(),
                )
                .await;
                (closed, started.elapsed())
            }
        };
        hooks.register("main", true, true, Arc::new(|_: HookRequest| true));
        hooks.set_keep("main", true);

        // Without a snapshot, or once it is withdrawn: the window has to answer
        hooks.set_snapshot("main", Some(keep("old")));
        hooks.set_snapshot("main", None);
        let (closed, _) = close().await;
        let error = closed.unwrap_err();
        assert!(
            error
                .detail()
                .contains("of the window main did not finish in 5s"),
            "{}",
            error.detail()
        );

        // With one: it is saved, without the long waits for the save and the interrupt
        hooks.set_snapshot("main", Some(keep("draft")));
        let (closed, elapsed) = close().await;
        closed.unwrap();
        assert!(elapsed < RECEIVE_TIMEOUT * 3, "{elapsed:?}");
        let restored = Store::load(Some(path), 0);
        assert_eq!(restored.take_window("main"), keep("draft"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_that_got_the_request_is_waited_for_despite_its_snapshot() {
        let hooks = Arc::new(WindowHooks::default());
        let answering = hooks.clone();
        hooks.register(
            "main",
            true,
            false,
            Arc::new(move |request: HookRequest| {
                let answering = answering.clone();
                tokio::spawn(async move {
                    answering.received("another", request.id);
                    answering.received("main", request.id);
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    assert!(answering.finish("main", request.id, Ok(keep("new"))));
                });
                true
            }),
        );
        hooks.set_snapshot("main", Some(keep("old")));
        let done = run(
            "save",
            hooks.hooks(HookPhase::Save, &Log::default()),
            SAVE_TIMEOUT,
            &Log::default(),
        )
        .await;
        assert_eq!(done, [(Owner::Window("main".into()), Ok(keep("new")))]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_window_that_keeps_something_and_does_not_save_it_stops_closing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let store = Store::load(Some(path.clone()), 0);
        let hooks = Arc::new(WindowHooks::default());
        let interrupted = Arc::new(AtomicBool::new(false));
        let close = || {
            let (store, hooks, flag) = (&store, hooks.clone(), interrupted.clone());
            async move {
                save_and_interrupt(
                    store,
                    0,
                    None,
                    hooks.hooks(HookPhase::Save, &Log::default()),
                    vec![hook("call", async move {
                        flag.store(true, Ordering::SeqCst);
                        Ok(())
                    })],
                    |owner| matches!(owner, Owner::Window(label) if hooks.keeps(label)),
                    &Log::default(),
                )
                .await
            }
        };

        // It does not answer in time
        hooks.set_keep("main", true);
        hooks.register("main", true, false, Arc::new(|_: HookRequest| true));
        assert!(close().await.is_err());
        assert!(!interrupted.load(Ordering::SeqCst), "nothing is done");
        assert!(!path.exists(), "nothing is written");

        // It answers that it cannot save it
        let failing = hooks.clone();
        hooks.register(
            "main",
            true,
            false,
            Arc::new(move |request: HookRequest| {
                let failing = failing.clone();
                tokio::spawn(async move {
                    failing.finish("main", request.id, Err("cannot save draft".to_owned()))
                });
                true
            }),
        );
        assert!(close().await.is_err());
        assert!(!interrupted.load(Ordering::SeqCst));

        // It closes during the save: what it held is gone with it
        let closing = hooks.clone();
        hooks.register(
            "main",
            true,
            false,
            Arc::new(move |_: HookRequest| {
                let closing = closing.clone();
                tokio::spawn(async move { closing.clear("main") });
                true
            }),
        );
        assert!(close().await.is_ok());

        // Nothing to keep: a window that hangs does not keep the app from closing
        hooks.register("main", true, false, Arc::new(|_: HookRequest| true));
        interrupted.store(false, Ordering::SeqCst);
        assert!(close().await.is_ok());
        assert!(interrupted.load(Ordering::SeqCst));
    }
}
