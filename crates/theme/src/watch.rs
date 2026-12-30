//! Tells each change of what the app shows: a theme file saved, a theme chosen in another app, files that Pinohub
//! Sync brought.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::store::{Store, ThemeState};

/// Saves of editors and syncs come as several events.
const DEBOUNCE: Duration = Duration::from_millis(200);

/// Calls `on_change` with the new state whenever it changes, until the process ends.
pub(crate) fn start(store: Store, on_change: impl Fn(ThemeState) + Send + 'static) -> notify::Result<()> {
    let (tx, rx) = mpsc::channel::<()>();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        // Reading the files here must not count as a change
        if !matches!(event, Ok(Event { kind: EventKind::Access(_), .. })) {
            let _ = tx.send(());
        }
    })?;
    watch(&mut watcher, &store);
    let mut last = store.state();
    thread::spawn(move || {
        while rx.recv().is_ok() {
            while rx.recv_timeout(DEBOUNCE).is_ok() {}
            // A folder made anew, or a new link
            watch(&mut watcher, &store);
            let now = store.state();
            if now != last {
                last = now.clone();
                on_change(now);
            }
        }
    });
    Ok(())
}

fn watch(watcher: &mut RecommendedWatcher, store: &Store) {
    for dir in store.watch_dirs() {
        // A folder which is not there is watched once its parent tells that it was made
        let _ = watcher.watch(&dir, RecursiveMode::NonRecursive);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Scope;

    fn next(rx: &mpsc::Receiver<ThemeState>, done: impl Fn(&ThemeState) -> bool) -> ThemeState {
        loop {
            let state = rx.recv_timeout(Duration::from_secs(10)).expect("no change told");
            if done(&state) {
                return state;
            }
        }
    }

    #[test]
    fn tells_choices_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(shared.join("themes")).unwrap();
        let store = Store::new(shared, "fixplor");
        let (tx, rx) = mpsc::channel();
        start(store.clone(), move |state| {
            let _ = tx.send(state);
        })
        .unwrap();

        // Another app's choice and a saved file
        let other = Store::new(dir.path().join("shared"), "disnans");
        std::fs::write(store.theme_path("a"), "x{}").unwrap();
        other.select(Scope::All, Some("a")).unwrap();
        assert_eq!(next(&rx, |s| !s.css.is_empty()).css, "x{}");

        app_paths::fs::atomic_write(&store.theme_path("a"), b"y{}").unwrap();
        assert_eq!(next(&rx, |s| s.css != "x{}").css, "y{}");
    }

    #[cfg(unix)]
    #[test]
    fn tells_saves_of_a_linked_theme() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(shared.join("themes")).unwrap();
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::write(dotfiles.join("a.css"), "x{}").unwrap();
        let store = Store::new(shared, "fixplor");
        std::os::unix::fs::symlink(dotfiles.join("a.css"), store.theme_path("a")).unwrap();
        store.select(Scope::All, Some("a")).unwrap();
        let (tx, rx) = mpsc::channel();
        start(store, move |state| {
            let _ = tx.send(state);
        })
        .unwrap();

        std::fs::write(dotfiles.join("a.css"), "y{}").unwrap();
        assert_eq!(next(&rx, |s| s.css != "x{}").css, "y{}");
    }
}
