//! The work in progress, and whether a request may close the app.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use crate::protocol::{Status, Work, WorkKind};

/// What the app is closing for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Quit (the installer runs next)
    Exit,
    /// Start again (the executable is replaced)
    Restart,
    /// Save and interrupt, then stay running until the updater's installer quits the app
    Prepare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Running,
    Closing(Purpose),
    /// `prepare` is done: the installer quits the app, or `abort` restarts it
    Prepared,
}

/// The work in progress at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// One entry per kind, in the order of [`WorkKind`]
    pub kinds: Vec<WorkKind>,
    /// Confirms interrupting this work and nothing that starts later
    pub mark: String,
}

impl Snapshot {
    pub fn apply(&self, status: &mut Status) {
        status.work = self.kinds.iter().map(|&kind| Work::from(kind)).collect();
        status.mark = self.mark.clone();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Work is in progress that the request did not confirm
    Confirm(Snapshot),
    /// The app is already closing for this purpose
    Closing(Purpose),
    /// `prepare` is done: the app waits for its installer
    Prepared,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Guard(u64),
    Window(String),
}

#[derive(Debug)]
struct Inner {
    /// Distinguishes this process in marks
    instance: String,
    /// The number of the work started last
    latest: u64,
    /// (who, what) -> the number it started with
    active: BTreeMap<(Source, WorkKind), u64>,
    phase: Phase,
}

#[derive(Debug)]
pub struct Works {
    inner: Mutex<Inner>,
}

impl Works {
    /// `instance` must differ between runs of the app and must not contain `:`.
    pub fn new(instance: impl Into<String>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                instance: instance.into(),
                latest: 0,
                active: BTreeMap::new(),
                phase: Phase::Running,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers work that runs until [`finish`](Self::finish) gets the returned number.
    pub fn start(&self, kind: WorkKind) -> u64 {
        let mut inner = self.lock();
        inner.latest += 1;
        let number = inner.latest;
        inner.active.insert((Source::Guard(number), kind), number);
        number
    }

    pub fn finish(&self, number: u64, kind: WorkKind) {
        self.lock().active.remove(&(Source::Guard(number), kind));
    }

    /// Turns a kind of work of a window on or off. Turning on what is on changes nothing.
    pub fn set_window(&self, label: &str, kind: WorkKind, active: bool) {
        let mut inner = self.lock();
        let key = (Source::Window(label.to_owned()), kind);
        if !active {
            inner.active.remove(&key);
        } else if !inner.active.contains_key(&key) {
            inner.latest += 1;
            let number = inner.latest;
            inner.active.insert(key, number);
        }
    }

    /// Forgets the work of a window (closed or reloaded).
    pub fn clear_window(&self, label: &str) {
        self.lock()
            .active
            .retain(|(source, _), _| !matches!(source, Source::Window(w) if w == label));
    }

    pub fn snapshot(&self) -> Snapshot {
        snapshot(&self.lock())
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase
    }

    /// Whether `confirmed` covers all work in progress; if not, the work in progress.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn check(&self, confirmed: Option<&str>) -> Result<(), Snapshot> {
        let inner = self.lock();
        if covers(&inner, confirmed) {
            Ok(())
        } else {
            Err(snapshot(&inner))
        }
    }

    /// Starts closing for `purpose`, unless work that `confirmed` does not cover is in progress. Checked and started
    /// at once, so that no work starts in between.
    pub fn close(&self, purpose: Purpose, confirmed: Option<&str>) -> Result<(), Refusal> {
        let mut inner = self.lock();
        match (inner.phase, purpose) {
            (Phase::Running, _) => {}
            // The installer did not start: prepare again, or restart to bring the app back
            (Phase::Prepared, Purpose::Prepare | Purpose::Restart) => {}
            (Phase::Prepared, Purpose::Exit) => return Err(Refusal::Prepared),
            (Phase::Closing(closing), _) => return Err(Refusal::Closing(closing)),
        }
        if !covers(&inner, confirmed) {
            return Err(Refusal::Confirm(snapshot(&inner)));
        }
        inner.phase = Phase::Closing(purpose);
        Ok(())
    }

    /// Goes on running: the one who asked to close for `purpose` went away before it began.
    pub fn cancel(&self, purpose: Purpose) {
        let mut inner = self.lock();
        if inner.phase == Phase::Closing(purpose) {
            inner.phase = Phase::Running;
        }
    }

    /// `prepare` has saved and interrupted.
    pub fn prepared(&self) {
        let mut inner = self.lock();
        if inner.phase == Phase::Closing(Purpose::Prepare) {
            inner.phase = Phase::Prepared;
        }
    }

    /// Starts restarting after `prepare`, without asking about work: the installer did not start and has hidden the
    /// windows. False if not prepared.
    pub fn abort(&self) -> bool {
        let mut inner = self.lock();
        let prepared = inner.phase == Phase::Prepared;
        if prepared {
            inner.phase = Phase::Closing(Purpose::Restart);
        }
        prepared
    }
}

fn covers(inner: &Inner, confirmed: Option<&str>) -> bool {
    if inner.active.is_empty() {
        return true;
    }
    let Some((instance, latest)) = confirmed.and_then(|mark| mark.split_once(':')) else {
        return false;
    };
    let Ok(latest) = latest.parse::<u64>() else {
        return false;
    };
    instance == inner.instance && inner.active.values().all(|&number| number <= latest)
}

fn snapshot(inner: &Inner) -> Snapshot {
    let mut kinds: Vec<WorkKind> = inner.active.keys().map(|(_, kind)| *kind).collect();
    kinds.sort_unstable();
    kinds.dedup();
    Snapshot {
        kinds,
        mark: format!("{}:{}", inner.instance, inner.latest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_in_progress_needs_a_confirmation_of_that_work() {
        let works = Works::new("a");
        assert_eq!(works.check(None), Ok(()));

        let call = works.start(WorkKind::Call);
        let seen = works.check(None).unwrap_err();
        assert_eq!(seen.kinds, [WorkKind::Call]);
        assert_eq!(works.check(Some(&seen.mark)), Ok(()));
        assert!(works.check(Some("b:1")).is_err(), "another run of the app");
        assert!(works.check(Some("1")).is_err());

        // Work that started during the confirmation is not covered
        works.set_window("main", WorkKind::Send, true);
        let now = works.check(Some(&seen.mark)).unwrap_err();
        assert_eq!(now.kinds, [WorkKind::Call, WorkKind::Send]);
        assert_eq!(works.check(Some(&now.mark)), Ok(()));

        // Nothing in progress: no confirmation needed
        works.finish(call, WorkKind::Call);
        works.set_window("main", WorkKind::Send, false);
        assert_eq!(works.check(None), Ok(()));
    }

    #[test]
    fn another_call_after_the_confirmed_one_needs_a_new_confirmation() {
        let works = Works::new("a");
        works.set_window("main", WorkKind::Call, true);
        let seen = works.check(None).unwrap_err();
        // Still the same call
        works.set_window("main", WorkKind::Call, true);
        assert_eq!(works.check(Some(&seen.mark)), Ok(()));
        works.set_window("main", WorkKind::Call, false);
        works.set_window("main", WorkKind::Call, true);
        assert!(works.check(Some(&seen.mark)).is_err());
    }

    #[test]
    fn a_closed_window_takes_its_work_with_it() {
        let works = Works::new("a");
        works.set_window("main", WorkKind::Unsaved, true);
        works.set_window("other", WorkKind::Files, true);
        let guard = works.start(WorkKind::Transfer);
        works.clear_window("main");
        assert_eq!(
            works.snapshot().kinds,
            [WorkKind::Transfer, WorkKind::Files]
        );
        works.clear_window("other");
        works.finish(guard, WorkKind::Transfer);
        assert!(works.snapshot().kinds.is_empty());
    }

    #[test]
    fn closing_is_taken_once() {
        let works = Works::new("a");
        works.start(WorkKind::Call);
        let Err(Refusal::Confirm(seen)) = works.close(Purpose::Exit, None) else {
            panic!("work in progress");
        };
        assert_eq!(works.phase(), Phase::Running);
        assert_eq!(works.close(Purpose::Exit, Some(&seen.mark)), Ok(()));
        assert_eq!(
            works.close(Purpose::Restart, Some(&seen.mark)),
            Err(Refusal::Closing(Purpose::Exit))
        );
    }

    #[test]
    fn a_prepared_app_prepares_again_or_restarts() {
        let works = Works::new("a");
        assert!(!works.abort());
        assert_eq!(works.close(Purpose::Prepare, None), Ok(()));
        works.prepared();
        assert_eq!(works.phase(), Phase::Prepared);
        assert_eq!(works.close(Purpose::Exit, None), Err(Refusal::Prepared));

        // Asked again about work that started since
        works.start(WorkKind::Call);
        let Err(Refusal::Confirm(seen)) = works.close(Purpose::Prepare, None) else {
            panic!("work in progress");
        };
        assert_eq!(works.close(Purpose::Prepare, Some(&seen.mark)), Ok(()));
        works.prepared();

        // Restarting after a failed install does not ask
        assert!(works.abort());
        assert_eq!(works.phase(), Phase::Closing(Purpose::Restart));
        assert!(!works.abort());
    }
}
