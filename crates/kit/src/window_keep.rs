//! Writes the main window's size, position and maximized state while the app runs. tauri-plugin-window-state writes
//! its file only on `RunEvent::Exit`, which does not come when the OS shuts down with the app in the tray, or when the
//! updater ends the process (Windows).
//!
//! The values are read from the window once it stops changing, not taken from the plugin's cache: that follows every
//! event, and can hold the size of a full screen or a maximized window as the window's own. They are written in the
//! plugin's format, after the plugin's own write at exit, and the plugin restores from them at the next start.
//!
//! Until the window is first shown, GTK reports what it was made with. Without an entry from an earlier run, the one the
//! plugin writes of such a window is taken out, so that the next start places the window as configured.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Manager, RunEvent, Runtime, Window, WindowEvent};
use tauri_plugin_window_state::AppHandleExt;

use crate::window_state::MAIN_WINDOW;

/// How long the window stays unchanged before it is written
const SETTLED: Duration = Duration::from_secs(1);

/// A window in the plugin's file. The plugin needs every field
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    /// Where the plugin puts a maximized window before it maximizes it
    prev_x: i32,
    prev_y: i32,
    maximized: bool,
    visible: bool,
    decorated: bool,
    fullscreen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl Rect {
    fn overlap(self, other: Rect) -> u64 {
        let along = |a: i32, a_len: u32, b: i32, b_len: u32| {
            let end = (i64::from(a) + i64::from(a_len)).min(i64::from(b) + i64::from(b_len));
            u64::try_from(end - i64::from(a.max(b))).unwrap_or(0)
        };
        along(self.x, self.width, other.x, other.width) * along(self.y, self.height, other.y, other.height)
    }
}

/// The screen `frame` is mostly on (a maximized window reaches a few pixels into the next one)
fn screen_of(frame: Rect, screens: &[Rect]) -> Option<Rect> {
    let screen = screens.iter().copied().max_by_key(|screen| screen.overlap(frame))?;
    (screen.overlap(frame) > 0).then_some(screen)
}

/// The main window as it is now
struct Look {
    /// Minimized, full screen or hidden: its size and position are not the ones to bring back
    aside: bool,
    maximized: bool,
    /// Outer position and inner size in physical pixels
    frame: Rect,
    screens: Vec<Rect>,
}

/// What to keep after `look`, when `record` was kept before. `None`: nothing to write yet
fn kept(record: Option<Record>, look: &Look) -> Option<Record> {
    if look.aside {
        return record;
    }
    // Off every screen: a position that no start could use
    let Some(screen) = screen_of(look.frame, &look.screens) else {
        return record;
    };
    let Rect { x, y, width, height } = look.frame;
    if look.maximized {
        return record.map(|record| maximized_on(record, screen, &look.screens));
    }
    if width == 0 || height == 0 {
        return record;
    }
    Some(Record {
        width,
        height,
        x,
        y,
        prev_x: x,
        prev_y: y,
        maximized: false,
        visible: true,
        decorated: true,
        fullscreen: false,
    })
}

/// Keeps the size and position the window had before it was maximized. Maximized on another screen, the position
/// moves to that screen, so that it is maximized there again
fn maximized_on(mut record: Record, screen: Rect, screens: &[Rect]) -> Record {
    let before = Rect { x: record.prev_x, y: record.prev_y, width: record.width, height: record.height };
    let was_on = screen_of(before, screens);
    if was_on != Some(screen) {
        let (dx, dy) = was_on.map_or((0, 0), |from| (before.x - from.x, before.y - from.y));
        record.prev_x = screen.x + dx.clamp(0, screen.width as i32 / 2);
        record.prev_y = screen.y + dy.clamp(0, screen.height as i32 / 2);
    }
    record.x = record.prev_x;
    record.y = record.prev_y;
    record.maximized = true;
    record
}

fn entries(path: &Path) -> Map<String, Value> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn read(path: &Path) -> Option<Record> {
    let mut record: Record = serde_json::from_value(entries(path).remove(MAIN_WINDOW)?).ok()?;
    if record.width == 0 || record.height == 0 {
        return None;
    }
    // The plugin's `prev_x` of a window that is not maximized is where it was one move ago
    if !record.maximized {
        record.prev_x = record.x;
        record.prev_y = record.y;
    }
    Some(record)
}

/// Puts `record` into the file as the main window's entry, replacing the file at once. Other entries stay
fn write(path: &Path, record: Record) -> io::Result<()> {
    let mut entries = entries(path);
    let value = serde_json::to_value(record)?;
    if entries.get(MAIN_WINDOW) == Some(&value) {
        return Ok(());
    }
    entries.insert(MAIN_WINDOW.to_string(), value);
    app_paths::fs::atomic_write(path, &serde_json::to_vec_pretty(&entries)?)
}

/// Takes the main window's entry out of the file. Other entries stay
fn forget(path: &Path) -> io::Result<()> {
    let mut entries = entries(path);
    if entries.remove(MAIN_WINDOW).is_none() {
        return Ok(());
    }
    app_paths::fs::atomic_write(path, &serde_json::to_vec_pretty(&entries)?)
}

/// Calls `settled` each time the changes stop for `delay`. Returns when nothing can send one any more
fn settle(changes: Receiver<()>, delay: Duration, mut settled: impl FnMut()) {
    while changes.recv().is_ok() {
        loop {
            match changes.recv_timeout(delay) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        settled();
    }
}

struct Keeper {
    changed: Sender<()>,
    record: Mutex<Option<Record>>,
    /// The file had the window's entry, or the window has been on screen
    known: AtomicBool,
}

impl Keeper {
    fn record(&self) -> MutexGuard<'_, Option<Record>> {
        self.record.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The plugin's file: `.window-state.json` in the app's config folder, or the path it was given
fn state_file<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    Some(app.path().app_config_dir().ok()?.join(app.filename()))
}

/// `closing`: the app may have hidden the window already, which was on screen when it was asked to close
fn look<R: Runtime>(window: &Window<R>, closing: bool) -> tauri::Result<Look> {
    let position = window.outer_position()?;
    let size = window.inner_size()?;
    let screens = window
        .available_monitors()?
        .iter()
        .map(|monitor| {
            let (position, size) = (monitor.position(), monitor.size());
            Rect { x: position.x, y: position.y, width: size.width, height: size.height }
        })
        .collect();
    Ok(Look {
        aside: window.is_minimized()? || window.is_fullscreen()? || (!closing && !window.is_visible()?),
        maximized: window.is_maximized()?,
        frame: Rect { x: position.x, y: position.y, width: size.width, height: size.height },
        screens,
    })
}

/// Notes that the main window has been on screen
fn note_shown<R: Runtime>(app: &AppHandle<R>) {
    let Some(keeper) = app.try_state::<Keeper>() else {
        return;
    };
    let visible = || app.get_webview_window(MAIN_WINDOW).is_some_and(|w| w.is_visible().unwrap_or(false));
    if !keeper.known.load(Ordering::Relaxed) && visible() {
        keeper.known.store(true, Ordering::Relaxed);
    }
}

/// Writes the main window as it is now, or what was kept of it. Called on the main thread only, where the window
/// answers at once
fn keep<R: Runtime>(app: &AppHandle<R>, closing: bool) {
    let Some(keeper) = app.try_state::<Keeper>() else {
        return;
    };
    note_shown(app);
    if !keeper.known.load(Ordering::Relaxed) {
        if let Some(Err(e)) = state_file(app).map(|path| forget(&path)) {
            eprintln!("window state: cannot take out a window never shown: {e}");
        }
        return;
    }
    let now = app.get_webview_window(MAIN_WINDOW).and_then(|window| look(&window.as_ref().window(), closing).ok());
    let record = {
        let mut record = keeper.record();
        if let Some(now) = now {
            *record = kept(*record, &now);
        }
        *record
    };
    if let (Some(record), Some(path)) = (record, state_file(app)) {
        if let Err(e) = write(&path, record) {
            eprintln!("window state: cannot write {}: {e}", path.display());
        }
    }
}

/// Register right after the window-state plugin: its write at exit comes first, and this one has the last word
pub(crate) fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("window-state-keeper")
        .setup(|app, _api| {
            let (changed, changes) = channel();
            app.manage(Keeper { changed, record: Mutex::default(), known: AtomicBool::new(false) });
            let app = app.clone();
            std::thread::spawn(move || {
                settle(changes, SETTLED, move || {
                    let handle = app.clone();
                    // Fails only once the event loop has ended
                    let _ = app.run_on_main_thread(move || keep(&handle, false));
                })
            });
            Ok(())
        })
        .on_window_ready(|window| {
            if window.label() != MAIN_WINDOW {
                return;
            }
            let Some(keeper) = window.try_state::<Keeper>() else {
                return;
            };
            let app = window.app_handle().clone();
            // Before the first change: what the plugin restored from, or else the window as it was made
            let saved = state_file(&app).and_then(|path| read(&path));
            if saved.is_some() {
                keeper.known.store(true, Ordering::Relaxed);
            }
            note_shown(&app);
            let first = saved.or_else(|| kept(None, &look(&window, true).ok()?));
            {
                let mut record = keeper.record();
                *record = record.or(first);
            }
            let changed = keeper.changed.clone();
            window.on_window_event(move |event| match event {
                WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    note_shown(&app);
                    let _ = changed.send(());
                }
                WindowEvent::Focused(true) => note_shown(&app),
                // At once: the app may end right after, and the window may be gone when the changes settle
                WindowEvent::CloseRequested { .. } => keep(&app, true),
                _ => {}
            });
        })
        .on_event(|app, event| {
            if let RunEvent::Exit = event {
                keep(app, false);
            }
        })
        .build()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use serde_json::json;

    use super::*;

    const LEFT: Rect = Rect { x: 0, y: 0, width: 1920, height: 1080 };
    const RIGHT: Rect = Rect { x: 1920, y: 0, width: 2560, height: 1440 };

    fn look_at(x: i32, y: i32, width: u32, height: u32) -> Look {
        Look { aside: false, maximized: false, frame: Rect { x, y, width, height }, screens: vec![LEFT, RIGHT] }
    }

    fn maximized(x: i32, y: i32, width: u32, height: u32) -> Look {
        Look { maximized: true, ..look_at(x, y, width, height) }
    }

    fn usual() -> Record {
        kept(None, &look_at(100, 50, 800, 600)).unwrap()
    }

    #[test]
    fn an_ordinary_window_is_kept_as_it_is() {
        let record = usual();
        assert_eq!((record.width, record.height, record.x, record.y), (800, 600, 100, 50));
        assert_eq!((record.prev_x, record.prev_y, record.maximized), (100, 50, false));
    }

    #[test]
    fn a_maximized_window_keeps_the_size_and_position_it_had() {
        // As on Windows: the frame reaches 8 pixels past the screen
        let record = kept(Some(usual()), &maximized(-8, -8, 1936, 1056)).unwrap();
        assert_eq!(record, Record { maximized: true, ..usual() });
        // And back
        assert_eq!(kept(Some(record), &look_at(100, 50, 800, 600)), Some(usual()));
    }

    #[test]
    fn maximized_on_another_screen_it_comes_back_there() {
        let record = kept(Some(usual()), &maximized(1912, -8, 2576, 1416)).unwrap();
        assert_eq!((record.prev_x, record.prev_y), (2020, 50));
        assert_eq!((record.x, record.y, record.width, record.height), (2020, 50, 800, 600));
        assert!(record.maximized);
    }

    #[test]
    fn nothing_is_written_of_a_window_only_ever_seen_maximized() {
        assert_eq!(kept(None, &maximized(-8, -8, 1936, 1056)), None);
    }

    #[test]
    fn set_aside_off_screen_or_without_a_size_changes_nothing() {
        let before = Some(usual());
        // Minimized, full screen or hidden, whatever it reports
        let aside = Look { aside: true, ..look_at(0, 0, 1920, 1080) };
        assert_eq!(kept(before, &aside), before);
        assert_eq!(kept(before, &look_at(-32000, -32000, 800, 600)), before);
        assert_eq!(kept(before, &look_at(100, 50, 0, 0)), before);
        assert_eq!(kept(before, &Look { screens: Vec::new(), ..look_at(100, 50, 640, 480) }), before);
    }

    #[test]
    fn the_file_is_the_plugins_and_other_entries_stay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window-state.json");
        std::fs::write(&path, json!({"other": {"width": 1}}).to_string()).unwrap();
        write(&path, usual()).unwrap();
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({
                "main": {
                    "width": 800, "height": 600, "x": 100, "y": 50, "prev_x": 100, "prev_y": 50,
                    "maximized": false, "visible": true, "decorated": true, "fullscreen": false
                },
                "other": {"width": 1}
            })
        );
        assert_eq!(read(&path), Some(usual()));

        // The same again is not written
        std::fs::write(&path, written.to_string()).unwrap();
        write(&path, usual()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written.to_string());
    }

    #[test]
    fn the_entry_of_a_window_never_shown_is_taken_out_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window-state.json");
        // No file: nothing is made
        forget(&path).unwrap();
        assert!(!path.exists());

        std::fs::write(&path, json!({"main": {"width": 1200}, "other": {"width": 1}}).to_string()).unwrap();
        forget(&path).unwrap();
        let left: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(left, json!({"other": {"width": 1}}));
    }

    #[test]
    fn reads_the_position_before_maximizing_only_from_a_maximized_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window-state.json");
        let entry = |maximized: bool| {
            json!({"main": {
                "width": 800, "height": 600, "x": -8, "y": -8, "prev_x": 300, "prev_y": 200,
                "maximized": maximized, "visible": true, "decorated": true, "fullscreen": false
            }})
            .to_string()
        };
        std::fs::write(&path, entry(true)).unwrap();
        assert_eq!(read(&path).map(|r| (r.prev_x, r.prev_y)), Some((300, 200)));
        std::fs::write(&path, entry(false)).unwrap();
        assert_eq!(read(&path).map(|r| (r.prev_x, r.prev_y)), Some((-8, -8)));
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(read(&path), None);
    }

    #[test]
    fn changes_are_followed_by_one_write_once_they_stop() {
        let delay = Duration::from_millis(300);
        let (changed, changes) = channel();
        let (wrote, writes) = channel();
        std::thread::spawn(move || settle(changes, delay, move || wrote.send(()).unwrap()));
        let start = Instant::now();
        for _ in 0..50 {
            changed.send(()).unwrap();
        }
        writes.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(start.elapsed() >= delay);
        assert!(writes.recv_timeout(delay * 3).is_err());
    }
}
