//! What a restart brings back: written before the app quits to `<app>/local/update-restart.json`, read at the next
//! start.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Screen state older than this is not brought back.
pub const SCREEN_STATE_MAX_AGE_MS: u64 = 10 * 60 * 1000;

/// Android: how long after a `prepare` its update may still come.
const UPDATE_WITHIN_MS: u64 = 30 * 60 * 1000;

/// What one window or one Rust hook saves before the app quits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// What is on screen (the open page, tabs, …). Dropped when the app starts more than 10 minutes later
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// What must not be lost (unsent messages, unsaved edits). Kept until the app takes it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Value>,
}

impl Saved {
    fn is_empty(&self) -> bool {
        self.state.is_none() && self.keep.is_none()
    }

    fn overlay(&mut self, newer: Saved) {
        self.state = newer.state.or(self.state.take());
        self.keep = newer.keep.or(self.keep.take());
    }

    /// Drops what is the same as `taken`: it is restored, and not to be brought back again.
    fn forget(&mut self, taken: &Saved) {
        if self.state == taken.state {
            self.state = None;
        }
        if self.keep == taken.keep {
            self.keep = None;
        }
    }
}

/// A Windows virtual desktop, by the GUID the system gives it.
pub type DesktopId = [u8; 16];

/// How a window was when the app quit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Geometry {
    pub visible: bool,
    pub maximized: bool,
    pub minimized: bool,
    /// Inner size in physical pixels; absent when maximized, minimized or full screen
    pub size: Option<(u32, u32)>,
    /// Outer position in physical pixels; absent when maximized, minimized or full screen (Wayland ignores it)
    pub position: Option<(i32, i32)>,
    /// Windows: the virtual desktop a shown window was on; absent if the system could not tell
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopId>,
}

/// A window that was open when the app quit for this start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoredWindow {
    pub label: String,
    /// False: the window was hidden (the app was in the tray)
    pub visible: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Window {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    geometry: Option<Geometry>,
    #[serde(flatten)]
    saved: Saved,
}

/// The windows and names whose `keep` was given by a hook, with no update seen since. Where the app goes on running
/// after that (Android), it is out of date unless an update followed (see [`Store::expire_unless_updated`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Unconfirmed {
    #[serde(default)]
    windows: BTreeSet<String>,
    #[serde(default)]
    rust: BTreeSet<String>,
}

impl Unconfirmed {
    fn is_empty(&self) -> bool {
        self.windows.is_empty() && self.rust.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contents {
    saved_at_ms: u64,
    /// The version of the app that saved, where it goes on running after that (Android)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// The windows at quitting, until the next start is up
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<Vec<RestoredWindow>>,
    #[serde(default)]
    windows: BTreeMap<String, Window>,
    #[serde(default)]
    rust: BTreeMap<String, Saved>,
    #[serde(default, skip_serializing_if = "Unconfirmed::is_empty")]
    unconfirmed: Unconfirmed,
}

impl Contents {
    fn prune(&mut self) {
        self.windows
            .retain(|_, w| w.geometry.is_some() || !w.saved.is_empty());
        self.rust.retain(|_, s| !s.is_empty());
    }

    fn is_empty(&self) -> bool {
        self.launch.is_none() && self.windows.is_empty() && self.rust.is_empty()
    }
}

/// The restore file and what of it has not been taken yet.
pub struct Store {
    /// `None`: nothing is kept (no data folder)
    path: Option<PathBuf>,
    pending: Mutex<Pending>,
    launch: Option<Vec<RestoredWindow>>,
}

struct Pending {
    /// What was read at the start and has not been taken
    contents: Contents,
    /// The app is closing: what is taken now also stays for the next start
    closing: bool,
    /// What the file holds for the next start, once written: taking something no longer rewrites it
    written: Option<Contents>,
    /// The version of this start, which what is written from now on names (Android)
    version: Option<String>,
}

fn read(path: &Path) -> Contents {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!("update restart: cannot read the state to restore: {e}");
            }
            return Contents::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        eprintln!("update restart: the state to restore is not valid: {e}");
        Contents::default()
    })
}

impl Store {
    pub fn load(path: Option<PathBuf>, now_ms: u64) -> Self {
        let mut contents = path.as_deref().map(read).unwrap_or_default();
        if now_ms.saturating_sub(contents.saved_at_ms) > SCREEN_STATE_MAX_AGE_MS {
            contents.launch = None;
            for window in contents.windows.values_mut() {
                window.geometry = None;
                window.saved.state = None;
            }
            for saved in contents.rust.values_mut() {
                saved.state = None;
            }
        }
        contents.prune();
        Self {
            path,
            launch: contents.launch.clone(),
            pending: Mutex::new(Pending {
                contents,
                closing: false,
                written: None,
                version: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The windows that were open when the app quit, if this start brings them back.
    pub fn launch(&self) -> Option<&[RestoredWindow]> {
        self.launch.as_deref()
    }

    /// Whether this start brings the app back and it is not up yet.
    pub fn starting(&self) -> bool {
        self.lock().contents.launch.is_some()
    }

    /// The app is up: a later start does not come back from this quit.
    pub fn started(&self) {
        let mut pending = self.lock();
        if pending.contents.launch.take().is_some() {
            self.persist_taken(&mut pending);
        }
    }

    pub fn take_geometry(&self, label: &str) -> Option<Geometry> {
        let mut pending = self.lock();
        let geometry = pending.contents.windows.get_mut(label)?.geometry.take()?;
        self.persist_taken(&mut pending);
        Some(geometry)
    }

    /// A window that has not been made by now is no longer minimized or moved to its virtual desktop: it is opened by
    /// the user or to show something. Its size and position stay.
    pub fn expire_startup_only(&self) {
        let mut pending = self.lock();
        let mut changed = false;
        for window in pending.contents.windows.values_mut() {
            if let Some(geometry) = &mut window.geometry {
                changed |= std::mem::take(&mut geometry.minimized);
                changed |= geometry.desktop.take().is_some();
            }
        }
        if changed {
            self.persist_taken(&mut pending);
        }
    }

    /// From now on, until [`reopen`](Self::reopen), what is taken is also brought back by the next start: a window
    /// that loads while the app closes may take it after the save hooks were asked.
    pub fn start_closing(&self) {
        self.lock().closing = true;
    }

    /// The app goes on running.
    pub fn reopen(&self) {
        self.lock().closing = false;
    }

    /// Android, where the app goes on running after `prepare`: this start is of `version`. While that is the version
    /// which saved, no update has happened, and half an hour after the last write its `prepare` is taken for cancelled
    /// or failed: the app has gone on since, so what the hooks gave to keep is out of date and is dropped. What was
    /// still kept from before stays. With another version, or a file that names none, everything stays. To be called
    /// before anything is taken or written.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn expire_unless_updated(&self, version: &str, now_ms: u64) {
        let mut pending = self.lock();
        pending.version = Some(version.to_owned());
        let contents = &mut pending.contents;
        let same_version = contents.version.as_deref() == Some(version);
        if same_version && now_ms.saturating_sub(contents.saved_at_ms) <= UPDATE_WITHIN_MS {
            // The update may still come; a later start looks again
            return;
        }
        let unconfirmed = std::mem::take(&mut contents.unconfirmed);
        if unconfirmed.is_empty() {
            return;
        }
        if same_version {
            for label in &unconfirmed.windows {
                if let Some(window) = contents.windows.get_mut(label) {
                    window.saved.keep = None;
                }
            }
            for name in &unconfirmed.rust {
                if let Some(saved) = contents.rust.get_mut(name) {
                    saved.keep = None;
                }
            }
        }
        self.persist_taken(&mut pending);
    }

    pub fn take_window(&self, label: &str) -> Saved {
        let mut pending = self.lock();
        if pending.closing {
            let window = pending.contents.windows.get(label);
            return window.map(|w| w.saved.clone()).unwrap_or_default();
        }
        let saved = match pending.contents.windows.get_mut(label) {
            Some(window) => std::mem::take(&mut window.saved),
            None => return Saved::default(),
        };
        let written = pending.written.as_mut();
        if let Some(window) = written.and_then(|w| w.windows.get_mut(label)) {
            window.saved.forget(&saved);
        }
        self.persist_taken(&mut pending);
        saved
    }

    pub fn take_rust(&self, name: &str) -> Saved {
        let mut pending = self.lock();
        if pending.closing {
            return pending.contents.rust.get(name).cloned().unwrap_or_default();
        }
        let Some(saved) = pending.contents.rust.remove(name) else {
            return Saved::default();
        };
        let written = pending.written.as_mut();
        if let Some(kept) = written.and_then(|w| w.rust.get_mut(name)) {
            kept.forget(&saved);
        }
        self.persist_taken(&mut pending);
        saved
    }

    /// Writes what the next start brings back. `keep` values that were not taken since the last restart stay, and so
    /// does what an earlier write holds for a window or name that gives nothing now. `geometry` is `None` if the windows
    /// could not be read: the next start opens them as usual.
    pub fn write(
        &self,
        now_ms: u64,
        geometry: Option<BTreeMap<String, Geometry>>,
        windows: BTreeMap<String, Saved>,
        rust: BTreeMap<String, Saved>,
    ) -> io::Result<()> {
        if self.path.is_none() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no data folder"));
        }
        let mut pending = self.lock();
        let launch: Option<Vec<RestoredWindow>> = geometry.as_ref().map(|geometry| {
            geometry
                .iter()
                .map(|(label, g)| RestoredWindow {
                    label: label.clone(),
                    visible: g.visible,
                })
                .collect()
        });
        let mut contents = Contents {
            saved_at_ms: now_ms,
            version: pending.version.clone(),
            launch,
            ..Contents::default()
        };
        // What is carried over stays unconfirmed if it was
        for (label, window) in &pending.contents.windows {
            if window.saved.keep.is_some() {
                let entry = contents.windows.entry(label.clone()).or_default();
                entry.saved.keep = window.saved.keep.clone();
                if pending.contents.unconfirmed.windows.contains(label) {
                    contents.unconfirmed.windows.insert(label.clone());
                }
            }
        }
        for (name, saved) in &pending.contents.rust {
            if saved.keep.is_some() {
                contents.rust.entry(name.clone()).or_default().keep = saved.keep.clone();
                if pending.contents.unconfirmed.rust.contains(name) {
                    contents.unconfirmed.rust.insert(name.clone());
                }
            }
        }
        if let Some(last) = &pending.written {
            for (label, window) in &last.windows {
                if !windows.contains_key(label) && !window.saved.is_empty() {
                    contents.windows.entry(label.clone()).or_default().saved = window.saved.clone();
                    if last.unconfirmed.windows.contains(label) {
                        contents.unconfirmed.windows.insert(label.clone());
                    }
                }
            }
            for (name, saved) in &last.rust {
                if !rust.contains_key(name) {
                    contents.rust.insert(name.clone(), saved.clone());
                    if last.unconfirmed.rust.contains(name) {
                        contents.unconfirmed.rust.insert(name.clone());
                    }
                }
            }
        }
        for (label, geometry) in geometry.into_iter().flatten() {
            contents.windows.entry(label).or_default().geometry = Some(geometry);
        }
        for (label, saved) in windows {
            if saved.keep.is_some() {
                contents.unconfirmed.windows.insert(label.clone());
            }
            contents
                .windows
                .entry(label)
                .or_default()
                .saved
                .overlay(saved);
        }
        for (name, saved) in rust {
            if saved.keep.is_some() {
                contents.unconfirmed.rust.insert(name.clone());
            }
            contents.rust.entry(name).or_default().overlay(saved);
        }
        contents.prune();
        self.persist(&contents)?;
        pending.written = Some(contents);
        Ok(())
    }

    /// Writes what is left after something was taken: of what was read, or once written of that. While the app closes,
    /// what was written stays.
    fn persist_taken(&self, pending: &mut Pending) {
        pending.contents.prune();
        let left = match &mut pending.written {
            Some(_) if pending.closing => return,
            Some(written) => {
                written.prune();
                &*written
            }
            None => &pending.contents,
        };
        if let Err(e) = self.persist(left) {
            eprintln!("update restart: cannot update the state to restore: {e}");
        }
    }

    fn persist(&self, contents: &Contents) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if contents.is_empty() {
            return match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        app_paths::fs::atomic_write(path, &serde_json::to_vec(contents)?)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: u64 = 1_700_000_000_000;

    fn saved(state: Option<&str>, keep: Option<&str>) -> Saved {
        Saved {
            state: state.map(|s| json!(s)),
            keep: keep.map(|k| json!(k)),
        }
    }

    fn geometry(visible: bool) -> Geometry {
        Geometry {
            visible,
            size: Some((800, 600)),
            position: Some((10, 20)),
            ..Geometry::default()
        }
    }

    fn write_one(path: &Path, at: u64) {
        Store::load(Some(path.to_owned()), at)
            .write(
                at,
                Some(BTreeMap::from([("main".to_owned(), geometry(false))])),
                BTreeMap::from([("main".to_owned(), saved(Some("tab"), Some("draft")))]),
                BTreeMap::from([("tunnel".to_owned(), saved(Some("on"), None))]),
            )
            .unwrap();
    }

    #[test]
    fn the_next_start_takes_each_value_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local").join("update-restart.json");
        write_one(&path, NOW);

        let store = Store::load(Some(path.clone()), NOW + 1000);
        assert_eq!(
            store.launch(),
            Some(
                &[RestoredWindow {
                    label: "main".to_owned(),
                    visible: false
                }][..]
            )
        );
        assert!(store.starting());
        assert_eq!(store.take_geometry("main"), Some(geometry(false)));
        assert_eq!(store.take_geometry("main"), None);
        assert_eq!(store.take_window("main"), saved(Some("tab"), Some("draft")));
        assert_eq!(store.take_window("main"), Saved::default());
        assert_eq!(store.take_rust("tunnel"), saved(Some("on"), None));
        assert!(path.exists(), "the windows are not up yet");
        store.started();
        assert!(!path.exists(), "nothing left to restore");
        assert!(
            store.launch().is_some(),
            "this start still is the restored one"
        );
        assert!(!store.starting());
    }

    #[test]
    fn a_later_start_is_not_restored_but_keeps_what_must_not_be_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        write_one(&path, NOW);

        let store = Store::load(Some(path), NOW + SCREEN_STATE_MAX_AGE_MS + 1);
        assert_eq!(store.launch(), None);
        assert_eq!(store.take_geometry("main"), None);
        assert_eq!(store.take_window("main"), saved(None, Some("draft")));
        assert_eq!(store.take_rust("tunnel"), Saved::default());
    }

    #[test]
    fn a_window_that_is_not_made_in_time_is_no_longer_minimized_or_moved_to_its_desktop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let as_it_was = Geometry {
            minimized: true,
            desktop: Some([7; 16]),
            ..geometry(true)
        };
        Store::load(Some(path.clone()), NOW)
            .write(
                NOW,
                Some(BTreeMap::from([("main".to_owned(), as_it_was)])),
                BTreeMap::new(),
                BTreeMap::new(),
            )
            .unwrap();

        let store = Store::load(Some(path.clone()), NOW);
        assert_eq!(store.take_geometry("main"), Some(as_it_was));
        // Nothing was written yet of a start that does not take it
        Store::load(Some(path.clone()), NOW)
            .write(
                NOW,
                Some(BTreeMap::from([("main".to_owned(), as_it_was)])),
                BTreeMap::new(),
                BTreeMap::new(),
            )
            .unwrap();
        let store = Store::load(Some(path.clone()), NOW);
        store.expire_startup_only();
        // Also for a later start within 10 minutes
        let next = Store::load(Some(path), NOW);
        assert_eq!(next.take_geometry("main"), Some(geometry(true)));
        assert_eq!(store.take_geometry("main"), Some(geometry(true)));
    }

    #[test]
    fn what_was_not_taken_stays_through_another_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        write_one(&path, NOW);

        let store = Store::load(Some(path.clone()), NOW);
        store
            .write(NOW, Some(BTreeMap::new()), BTreeMap::new(), BTreeMap::new())
            .unwrap();
        let store = Store::load(Some(path.clone()), NOW);
        assert_eq!(store.launch(), Some(&[][..]), "no window was open");
        assert_eq!(store.take_window("main"), saved(None, Some("draft")));

        // The windows could not be read: nothing is said about them
        write_one(&path, NOW);
        let store = Store::load(Some(path.clone()), NOW);
        store
            .write(NOW, None, BTreeMap::new(), BTreeMap::new())
            .unwrap();
        let store = Store::load(Some(path.clone()), NOW);
        assert_eq!(store.launch(), None);
        assert_eq!(store.take_window("main"), saved(None, Some("draft")));

        // A newer value replaces it
        write_one(&path, NOW);
        let store = Store::load(Some(path.clone()), NOW);
        store
            .write(
                NOW,
                None,
                BTreeMap::from([("main".to_owned(), saved(None, Some("newer")))]),
                BTreeMap::new(),
            )
            .unwrap();
        let store = Store::load(Some(path), NOW);
        assert_eq!(store.take_window("main"), saved(None, Some("newer")));
    }

    #[test]
    fn what_is_taken_while_closing_is_brought_back_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        write_one(&path, NOW);
        let store = Store::load(Some(path.clone()), NOW);
        store.start_closing();
        // A window that loads now, after the save hooks were asked
        assert_eq!(store.take_window("main"), saved(Some("tab"), Some("draft")));
        assert_eq!(store.take_rust("tunnel"), saved(Some("on"), None));
        store
            .write(NOW, None, BTreeMap::new(), BTreeMap::new())
            .unwrap();
        let next = Store::load(Some(path.clone()), NOW);
        assert_eq!(next.take_window("main"), saved(None, Some("draft")));

        // Running again: taken once
        store.reopen();
        store.take_window("main");
        assert_eq!(store.take_window("main"), Saved::default());
    }

    #[test]
    fn a_later_write_keeps_what_is_not_given_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let store = Store::load(Some(path.clone()), NOW);
        let given = |value: &str| BTreeMap::from([("main".to_owned(), saved(None, Some(value)))]);
        store
            .write(NOW, None, given("draft"), given("queue"))
            .unwrap();
        // As `abort` does: a window that does not answer this time keeps what it gave
        store
            .write(NOW, None, BTreeMap::new(), BTreeMap::new())
            .unwrap();
        let next = Store::load(Some(path.clone()), NOW);
        assert_eq!(next.take_window("main"), saved(None, Some("draft")));
        assert_eq!(next.take_rust("main"), saved(None, Some("queue")));

        // One that answers replaces it, also with nothing
        store
            .write(
                NOW,
                None,
                BTreeMap::from([("main".to_owned(), Saved::default())]),
                given("newer"),
            )
            .unwrap();
        let next = Store::load(Some(path), NOW);
        assert_eq!(next.take_window("main"), Saved::default());
        assert_eq!(next.take_rust("main"), saved(None, Some("newer")));
    }

    #[test]
    fn what_is_taken_after_a_prepare_that_left_the_app_running_is_not_brought_back_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let given = |value: &str| BTreeMap::from([("main".to_owned(), saved(None, Some(value)))]);
        Store::load(Some(path.clone()), NOW)
            .write(NOW, None, given("draft"), given("queue"))
            .unwrap();

        // `prepare` before anything is taken (Android): the app goes on
        let store = Store::load(Some(path.clone()), NOW);
        store.start_closing();
        store
            .write(NOW, None, BTreeMap::new(), BTreeMap::new())
            .unwrap();
        store.reopen();
        assert_eq!(store.take_window("main"), saved(None, Some("draft")));
        assert_eq!(store.take_rust("main"), saved(None, Some("queue")));
        let next = Store::load(Some(path.clone()), NOW);
        assert_eq!(next.take_window("main"), Saved::default());
        assert_eq!(next.take_rust("main"), Saved::default());

        // A newer value that the prepare was given is another one, and stays
        Store::load(Some(path.clone()), NOW)
            .write(NOW, None, given("draft"), BTreeMap::new())
            .unwrap();
        let store = Store::load(Some(path.clone()), NOW);
        store.start_closing();
        store
            .write(NOW, None, given("newer"), BTreeMap::new())
            .unwrap();
        store.reopen();
        assert_eq!(store.take_window("main"), saved(None, Some("draft")));
        let next = Store::load(Some(path), NOW);
        assert_eq!(next.take_window("main"), saved(None, Some("newer")));
    }

    #[test]
    fn what_a_prepare_was_given_is_out_of_date_unless_the_app_was_updated() {
        const BEFORE: u64 = NOW - 24 * 60 * 60 * 1000;
        const DAYS_LATER: u64 = NOW + 30 * 24 * 60 * 60 * 1000;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        let given = |label: &str, value: &str| {
            BTreeMap::from([(label.to_owned(), saved(None, Some(value)))])
        };
        // Kept since an earlier update: a window that has not been opened
        let store = Store::load(Some(path.clone()), BEFORE);
        store.expire_unless_updated("1.0.0-beta.9", BEFORE);
        store
            .write(BEFORE, None, given("sub", "older"), BTreeMap::new())
            .unwrap();
        // Updated, then a `prepare`
        let store = Store::load(Some(path.clone()), NOW);
        store.expire_unless_updated("1.0.0-beta.10", NOW);
        store
            .write(NOW, None, given("main", "draft"), given("queue", "unsent"))
            .unwrap();
        let file = fs::read(&path).unwrap();

        let start = |version: &str, now: u64| {
            fs::write(&path, &file).unwrap();
            let store = Store::load(Some(path.clone()), now);
            store.expire_unless_updated(version, now);
            [
                store.take_window("main").keep,
                store.take_rust("queue").keep,
                store.take_window("sub").keep,
            ]
        };
        let all = [
            Some(json!("draft")),
            Some(json!("unsent")),
            Some(json!("older")),
        ];
        // Not updated: the update may still come for half an hour, after that it was cancelled
        let within = NOW + UPDATE_WITHIN_MS;
        assert_eq!(start("1.0.0-beta.10", within), all);
        assert_eq!(
            start("1.0.0-beta.10", within + 1),
            [None, None, Some(json!("older"))]
        );
        // Updated: however late
        assert_eq!(start("1.0.0-beta.11", DAYS_LATER), all);
    }

    #[test]
    fn a_file_that_names_no_version_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        // As the desktop app of an earlier version wrote it
        let written = r#"{"savedAtMs":1,"windows":{"main":{"keep":"draft"}},"rust":{"queue":{"keep":"unsent"}}}"#;
        fs::write(&path, written).unwrap();
        let store = Store::load(Some(path), NOW);
        store.expire_unless_updated("1.0.0", NOW);
        assert_eq!(store.take_window("main").keep, Some(json!("draft")));
        assert_eq!(store.take_rust("queue").keep, Some(json!("unsent")));
    }

    #[test]
    fn without_a_data_folder_nothing_is_written() {
        let store = Store::load(None, NOW);
        let written = store.write(NOW, None, BTreeMap::new(), BTreeMap::new());
        assert!(written.is_err());
    }

    #[test]
    fn taking_after_writing_does_not_overwrite_what_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        write_one(&path, NOW);
        let store = Store::load(Some(path.clone()), NOW);
        store.start_closing();
        store
            .write(
                NOW,
                None,
                BTreeMap::from([("main".to_owned(), saved(Some("later"), None))]),
                BTreeMap::new(),
            )
            .unwrap();
        // A window that loads while the app closes
        assert_eq!(store.take_window("main"), saved(Some("tab"), Some("draft")));
        let next = Store::load(Some(path), NOW);
        assert_eq!(
            next.take_window("main"),
            saved(Some("later"), Some("draft"))
        );
    }

    #[test]
    fn a_broken_file_restores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update-restart.json");
        fs::write(&path, "{").unwrap();
        let store = Store::load(Some(path), NOW);
        assert_eq!(store.launch(), None);
        assert_eq!(store.take_window("main"), Saved::default());
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("local").join("update-restart.json");
        write_one(&path, NOW);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }
}
