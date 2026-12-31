//! Tells each change of what the app shows: a theme file saved, a theme chosen in another app, files that Pinohub
//! Sync brought.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::store::{Store, ThemeState};

/// Saves of editors and syncs come as several events.
const DEBOUNCE: Duration = Duration::from_millis(200);

/// Calls `on_change` with the new state whenever it changes, until the process ends.
pub(crate) fn start(store: Store, on_change: impl Fn(ThemeState) + Send + 'static) -> notify::Result<()> {
    // Each change, with the paths which it took away
    let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let gone = match event {
            // Reading the files here must not count as a change
            Ok(Event { kind: EventKind::Access(_), .. }) => return,
            Ok(Event { kind: EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)), paths, .. }) => paths,
            _ => Vec::new(),
        };
        let _ = tx.send(gone);
    })?;
    let mut watched = HashSet::new();
    watch(&mut watcher, &mut watched, &store);
    let mut last = store.state();
    thread::spawn(move || {
        while let Ok(mut gone) = rx.recv() {
            while let Ok(more) = rx.recv_timeout(DEBOUNCE) {
                gone.extend(more);
            }
            // A watched folder which was taken away is watched anew
            for path in gone {
                if watched.remove(&path) {
                    let _ = watcher.unwatch(&path);
                }
            }
            // Also a folder of a new link
            watch(&mut watcher, &mut watched, &store);
            let now = store.state();
            if now != last {
                last = now.clone();
                on_change(now);
            }
        }
    });
    Ok(())
}

/// Watches the folders which are not watched yet. Not the others again: on Windows each time would keep one more
/// handle and tell each change once more.
fn watch(watcher: &mut RecommendedWatcher, watched: &mut HashSet<PathBuf>, store: &Store) {
    for dir in store.watch_dirs() {
        // A folder which is not there is watched once its parent tells that it was made
        if !watched.contains(&dir) && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
            watched.insert(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Change, Scope};

    fn turn_on(store: &Store, theme: &str) {
        store.change(&Change::Set { scope: Scope::All, theme: theme.to_owned(), on: true }).unwrap();
    }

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
        turn_on(&other, "a");
        assert_eq!(next(&rx, |s| !s.css.is_empty()).css, ["x{}"]);

        app_paths::fs::atomic_write(&store.theme_path("a"), b"y{}").unwrap();
        assert_eq!(next(&rx, |s| s.css != ["x{}"]).css, ["y{}"]);
    }

    #[test]
    fn watches_a_themes_folder_which_is_made_anew() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(shared.join("themes")).unwrap();
        let store = Store::new(shared.clone(), "fixplor");
        std::fs::write(store.theme_path("a"), "w{}").unwrap();
        turn_on(&store, "a");
        let (tx, rx) = mpsc::channel();
        start(store.clone(), move |state| {
            let _ = tx.send(state);
        })
        .unwrap();

        std::fs::remove_dir_all(shared.join("themes")).unwrap();
        next(&rx, |s| s.css.is_empty());
        std::fs::create_dir(shared.join("themes")).unwrap();
        thread::sleep(DEBOUNCE * 3);
        std::fs::write(store.theme_path("a"), "x{}").unwrap();
        assert_eq!(next(&rx, |s| !s.css.is_empty()).css, ["x{}"]);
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
        turn_on(&store, "a");
        let (tx, rx) = mpsc::channel();
        start(store, move |state| {
            let _ = tx.send(state);
        })
        .unwrap();

        std::fs::write(dotfiles.join("a.css"), "y{}").unwrap();
        assert_eq!(next(&rx, |s| s.css != ["x{}"]).css, ["y{}"]);
    }
}
