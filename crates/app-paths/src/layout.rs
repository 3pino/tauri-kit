//! Moving what an app manages from the top of its folder into `app/` (see [`AppPaths::managed`]).
//!
//! Desktop only: on Android nothing is moved.
//!
//! [`move_into_app`] renames, so contents and permissions stay, and nothing is copied, written over or deleted.
//! What cannot be renamed is used where it is, and a later call tries again. It moves nothing while another process
//! uses the folder: every process which reads or writes it holds [`hold`] as long as it runs, from before it works
//! out any path.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Component, Path};

use crate::fs::{ensure_dir, open_lock_file, sync_parent_dir, FileLock};
use crate::{present, AppPaths, APP_DIR_NAME};

/// The folders an app may have, which move. `local` is first: when it cannot move, nothing else does.
pub const MANAGED_DIRS: [&str; 6] = ["local", "secrets", "cache", "logs", "models", "tools"];

const LOCAL: &str = "local";
/// Held shared by each process which uses the folder (`local/in-use.lock`).
const IN_USE_LOCK: &str = "in-use.lock";
/// Held while moving (`app/move.lock`).
const MOVE_LOCK: &str = "move.lock";

/// The mark of a process which uses an app's folder. Dropping it takes the mark away.
#[derive(Debug)]
pub struct InUse {
    _file: Option<File>,
}

/// Marks that this process uses `app`'s folder, so that no other process moves it meanwhile. Call it at the start,
/// before any path of the folder is worked out and kept, and keep the result until the process ends.
///
/// Waits while another process is moving. On Android it does nothing.
pub fn hold(app: &AppPaths) -> io::Result<InUse> {
    if cfg!(target_os = "android") {
        return Ok(InUse { _file: None });
    }
    let moving = app.app_dir().join(MOVE_LOCK);
    loop {
        // Windows gives up the locks in `local/` before it renames, so the move's own lock is waited for too
        if moving.is_file() {
            open_lock_file(&moving)?.lock_shared()?;
        }
        let local = app.local_dir();
        let file = open_lock_file(&local.join(IN_USE_LOCK))?;
        file.lock_shared()?;
        // The folder may have moved while this waited: the mark belongs where the folder is now
        if app.local_dir() == local {
            return Ok(InUse { _file: Some(file) });
        }
    }
}

/// Fails when another process of this program runs: a version which does not [`hold`] the folder may be among them.
/// For the `stop` of [`move_into_app`]. Linux only: on Windows the installer ends the running app before it replaces
/// it.
pub fn alone() -> io::Result<()> {
    alone_without(&[])
}

/// [`alone`], which also fails while one of the programs `others` runs: the app's other programs, such as its command
/// line, whose older versions do not [`hold`] the folder. Linux only.
pub fn alone_without(others: &[&str]) -> io::Result<()> {
    let own = program_name(Path::new("/proc/self/exe"));
    let names: Vec<&str> = own.as_deref().into_iter().chain(others.iter().copied()).collect();
    if another_runs(&names) {
        return Err(io::Error::other("another process of the app runs"));
    }
    Ok(())
}

/// The file name of the program which `link` (`/proc/<pid>/exe`) leads to. The name only: the program may have been
/// replaced or started from another place.
fn program_name(link: &Path) -> Option<String> {
    let exe = fs::read_link(link).ok()?;
    let name = exe.file_name()?.to_str()?;
    Some(name.strip_suffix(" (deleted)").unwrap_or(name).to_string())
}

/// Whether another process than this one runs a program with one of `names`.
fn another_runs(names: &[&str]) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let Ok(processes) = fs::read_dir("/proc") else {
        return false;
    };
    processes.flatten().any(|process| {
        let pid = process.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
        pid.is_some_and(|pid| pid != std::process::id())
            && program_name(&process.path().join("exe")).is_some_and(|name| names.contains(&name.as_str()))
    })
}

/// What [`move_into_app`] did.
#[derive(Debug, Default)]
pub struct Moved {
    /// The names which this call moved into `app/`.
    pub moved: Vec<String>,
    /// The names which stay at the top of the folder, with why.
    pub left: Vec<(String, Left)>,
}

/// Why a name stays at the top of the folder.
#[derive(Debug)]
pub enum Left {
    /// Another process uses the folder (see [`hold`]), or holds one of the `*.lock` files in `local/`. Nothing is
    /// moved then.
    InUse,
    /// A link: what it leads to belongs to whoever made it.
    Link,
    /// It is in `app/` already, and that one is used: nothing is written over.
    Both,
    /// It could not be renamed (on Windows, a file in it is open).
    Failed(io::Error),
}

/// Moves [`MANAGED_DIRS`] and `names` (files or folders of the app's own, directly under its folder) into `app/`,
/// which it makes: what is made later goes there too, also on a new install.
///
/// Call it before [`hold`] and before anything works out and keeps a path of the folder: before the logs, the
/// window's place and child processes. `stop` stops what the app has left running from this folder: it is called
/// only when no other process uses the folder and there is something to move.
///
/// Fails when a name is not one plain name, `app/` cannot be made or locked, or `stop` fails. Nothing has moved
/// then.
pub fn move_into_app(
    app: &AppPaths,
    names: &[&str],
    stop: impl FnOnce() -> io::Result<()>,
) -> io::Result<Moved> {
    let mut moved = Moved::default();
    if cfg!(target_os = "android") {
        return Ok(moved);
    }
    if let Some(name) = names.iter().find(|name| !is_plain_name(name)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a name in the app's folder: {name:?}"),
        ));
    }
    let app_dir = app.app_dir();
    ensure_dir(&app_dir)?;
    let _moving = FileLock::acquire(&app_dir.join(MOVE_LOCK))?;

    let locals = [app.root().join(LOCAL), app_dir.join(LOCAL)];
    // Where no process has held the folder yet there is no mark to lock, and a `hold` during the move would not wait
    for local in locals.iter().filter(|local| local.is_dir()) {
        open_lock_file(&local.join(IN_USE_LOCK))?;
    }
    let Some(locks) = lock_all(&locals) else {
        moved.left.push((LOCAL.to_string(), Left::InUse));
        return Ok(moved);
    };
    let to_move = |name: &&str| present(&app.root().join(name)) && !present(&app_dir.join(name));
    if MANAGED_DIRS.iter().chain(names).any(to_move) {
        stop()?;
    }
    // Windows does not rename a folder in which a file is open
    #[cfg(windows)]
    drop(locks);

    for name in MANAGED_DIRS.iter().chain(names) {
        let top = app.root().join(name);
        let left = match top.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => Left::Failed(e),
            Ok(meta) if meta.file_type().is_symlink() => Left::Link,
            Ok(_) if present(&app_dir.join(name)) => Left::Both,
            Ok(_) => match fs::rename(&top, app_dir.join(name)) {
                Ok(()) => {
                    moved.moved.push((*name).to_string());
                    continue;
                }
                Err(e) => Left::Failed(e),
            },
        };
        // The record of what was moved in `local/` belongs with the rest: without it, the rest stays too
        let alone = *name == LOCAL && matches!(left, Left::Failed(_));
        moved.left.push(((*name).to_string(), left));
        if alone {
            break;
        }
    }
    #[cfg(not(windows))]
    drop(locks);
    if !moved.moved.is_empty() {
        // Best effort: the renames are done either way
        let _ = sync_parent_dir(&app_dir);
        let _ = sync_parent_dir(app.root());
    }
    Ok(moved)
}

fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(part)) if part == name)
        && parts.next().is_none()
        && !name.eq_ignore_ascii_case(APP_DIR_NAME)
}

/// Takes every `*.lock` file in `folders` for this process alone. `None` when another process holds one, or that
/// cannot be told.
fn lock_all(folders: &[std::path::PathBuf]) -> Option<Vec<File>> {
    let mut held = Vec::new();
    for folder in folders {
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => continue,
            Err(_) => return None,
        };
        for entry in entries {
            let path = entry.ok()?.path();
            if path.extension().is_none_or(|e| e != "lock") || !path.is_file() {
                continue;
            }
            let file = File::options().read(true).write(true).open(&path).ok()?;
            match file.try_lock() {
                Ok(()) => held.push(file),
                Err(TryLockError::WouldBlock | TryLockError::Error(_)) => return None,
            }
        }
    }
    Some(held)
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    fn temp_app() -> (tempfile::TempDir, AppPaths) {
        let dir = tempfile::tempdir().unwrap();
        let app = AppPaths::from_root(dir.path().join("kakiume")).unwrap();
        (dir, app)
    }

    fn write(path: &Path, bytes: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    fn filled() -> (tempfile::TempDir, AppPaths) {
        let (dir, app) = temp_app();
        write(&app.settings_jsonc(), "settings");
        write(&app.root().join("secrets/token"), "token");
        write(&app.device_json(), "device");
        write(&app.root().join("logs/app.log"), "log");
        write(&app.root().join("learning.tsv"), "learned");
        write(&app.root().join("dictionaries/a.tsv"), "words");
        (dir, app)
    }

    const NAMES: [&str; 2] = ["dictionaries", "learning.tsv"];

    /// [`move_into_app`] with nothing to stop.
    fn move_names(app: &AppPaths, names: &[&str]) -> io::Result<Moved> {
        move_into_app(app, names, || Ok(()))
    }

    #[test]
    fn moves_the_folders_and_the_named_entries_once() {
        let (_dir, app) = filled();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(app.root().join("secrets"), fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(app.root().join("secrets/token"), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let done = move_names(&app, &NAMES).unwrap();
        assert_eq!(done.moved, ["local", "secrets", "logs", "dictionaries", "learning.tsv"]);
        assert!(done.left.is_empty(), "{:?}", done.left);
        assert_eq!(app.secrets_dir(), app.app_dir().join("secrets"));
        assert_eq!(read(&app.secrets_dir().join("token")), "token");
        assert_eq!(read(&app.device_json()), "device");
        assert_eq!(read(&app.managed("learning.tsv")), "learned");
        assert_eq!(read(&app.managed("dictionaries").join("a.tsv")), "words");
        // The settings stay at the top, and no folder is left there
        assert_eq!(read(&app.settings_jsonc()), "settings");
        let mut top: Vec<_> = fs::read_dir(app.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        top.sort();
        assert_eq!(top, ["app", "settings.jsonc"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&app.secrets_dir()), 0o700);
            assert_eq!(mode(&app.secrets_dir().join("token")), 0o600);
        }
        let again = move_into_app(&app, &NAMES, || panic!("nothing to move")).unwrap();
        assert!(again.moved.is_empty() && again.left.is_empty());
    }

    #[test]
    fn a_new_install_starts_in_app() {
        let (_dir, app) = temp_app();
        let done = move_names(&app, &NAMES).unwrap();
        assert!(done.moved.is_empty() && done.left.is_empty());
        assert_eq!(app.secrets_dir(), app.app_dir().join("secrets"));
        assert_eq!(app.managed("learning.tsv"), app.app_dir().join("learning.tsv"));
        let _held = hold(&app).unwrap();
        assert!(!app.root().join("local").exists());
    }

    fn assert_in_use(app: &AppPaths) {
        let done = move_into_app(app, &NAMES, || panic!("stops what the other process uses")).unwrap();
        assert!(done.moved.is_empty(), "{:?}", done.moved);
        assert!(matches!(done.left[..], [(_, Left::InUse)]), "{:?}", done.left);
    }

    #[test]
    fn nothing_moves_while_a_process_uses_the_folder() {
        let (_dir, app) = filled();
        let first = hold(&app).unwrap();
        let second = hold(&app).unwrap();
        assert_in_use(&app);
        drop(first);
        assert_in_use(&app);
        assert_eq!(app.secrets_dir(), app.root().join("secrets"));
        drop(second);
        assert!(move_names(&app, &NAMES).unwrap().left.is_empty());
        assert_eq!(app.secrets_dir(), app.app_dir().join("secrets"));

        // Also after the move, while one runs
        let _held = hold(&app).unwrap();
        write(&app.root().join("secrets/late"), "x");
        assert_in_use(&app);
    }

    #[test]
    fn nothing_moves_while_a_lock_in_local_is_held() {
        let (_dir, app) = filled();
        let lock = FileLock::acquire(&app.local_dir().join("data.lock")).unwrap();
        assert_in_use(&app);
        drop(lock);
        assert!(move_names(&app, &NAMES).unwrap().left.is_empty());
    }

    #[test]
    fn nothing_moves_when_stopping_fails() {
        let (_dir, app) = filled();
        let failed = move_into_app(&app, &NAMES, || Err(io::Error::other("still running")));
        assert!(failed.is_err());
        assert_eq!(app.secrets_dir(), app.root().join("secrets"));
        assert_eq!(app.local_dir(), app.root().join("local"));
        let mut stopped = false;
        let done = move_into_app(&app, &NAMES, || {
            stopped = true;
            Ok(())
        });
        assert!(stopped && done.unwrap().left.is_empty());
    }

    #[test]
    fn what_is_in_app_already_is_not_written_over() {
        let (_dir, app) = filled();
        write(&app.app_dir().join("secrets/token"), "newer");
        let done = move_names(&app, &NAMES).unwrap();
        assert!(matches!(&done.left[..], [(name, Left::Both)] if name == "secrets"), "{:?}", done.left);
        assert_eq!(read(&app.secrets_dir().join("token")), "newer");
        assert_eq!(read(&app.root().join("secrets/token")), "token");
        assert_eq!(app.logs_dir(), app.app_dir().join("logs"));
    }

    #[cfg(unix)]
    #[test]
    fn links_stay() {
        let (dir, app) = filled();
        let elsewhere = dir.path().join("elsewhere");
        fs::rename(app.root().join("secrets"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, app.root().join("secrets")).unwrap();
        let done = move_names(&app, &NAMES).unwrap();
        assert!(matches!(&done.left[..], [(name, Left::Link)] if name == "secrets"), "{:?}", done.left);
        assert_eq!(app.secrets_dir(), app.root().join("secrets"));
        assert_eq!(read(&app.secrets_dir().join("token")), "token");
        assert_eq!(app.logs_dir(), app.app_dir().join("logs"));
    }

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_renamed_is_used_where_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, app) = filled();
        fs::create_dir(app.app_dir()).unwrap();
        write(&app.app_dir().join(MOVE_LOCK), "");
        fs::set_permissions(app.root(), fs::Permissions::from_mode(0o500)).unwrap();
        let done = move_names(&app, &NAMES);
        fs::set_permissions(app.root(), fs::Permissions::from_mode(0o700)).unwrap();
        let done = done.unwrap();
        assert!(done.moved.is_empty());
        assert!(matches!(&done.left[..], [(name, Left::Failed(_))] if name == "local"), "{:?}", done.left);
        assert_eq!(read(&app.device_json()), "device");
        assert_eq!(app.secrets_dir(), app.root().join("secrets"));
    }

    /// What the processes which [`run_until_closed`] starts do: nothing, until their input is closed.
    #[cfg(target_os = "linux")]
    #[test]
    fn waits_for_its_input() {
        if std::env::var_os("APP_PATHS_TEST_WAIT").is_some() {
            let _ = io::Read::read(&mut io::stdin(), &mut [0]);
        }
    }

    #[cfg(target_os = "linux")]
    fn run_until_closed(program: &Path) -> std::process::Child {
        std::process::Command::new(program)
            .args(["--exact", "layout::tests::waits_for_its_input"])
            .env("APP_PATHS_TEST_WAIT", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_process_of_this_program_is_seen() {
        let mut other = run_until_closed(&std::env::current_exe().unwrap());
        let seen = alone();
        drop(other.stdin.take());
        other.wait().unwrap();
        assert!(seen.is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn another_program_of_the_app_is_seen_by_its_name() {
        // A link with its own name; writing a copy of the program could make it "busy" when it is started
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let name = format!("cli-{}", std::process::id());
        let program = dir.path().join(&name);
        fs::hard_link(&exe, &program).unwrap();
        assert!(!another_runs(&[&name]));
        let mut other = run_until_closed(&program);
        let seen = alone_without(&[&name]);
        let found = another_runs(&[&name]);
        drop(other.stdin.take());
        other.wait().unwrap();
        assert!(found && seen.is_err());
    }

    /// Version 1 of an app may not have run on the device, so there is no mark of a process yet
    #[test]
    fn a_process_which_starts_during_the_move_waits_for_it() {
        let (_dir, app) = filled();
        let mut started = None;
        let done = move_into_app(&app, &NAMES, || {
            // Version 1 takes the mark only, without waiting for the move's lock
            let mark = File::options()
                .read(true)
                .write(true)
                .open(app.root().join("local").join(IN_USE_LOCK))
                .expect("the move makes the mark");
            assert!(matches!(mark.try_lock_shared(), Err(TryLockError::WouldBlock)));
            let other = app.clone();
            let thread = std::thread::spawn(move || {
                let _held = hold(&other).unwrap();
                other.secrets_dir()
            });
            // Long enough for a `hold` which does not wait to return
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(!thread.is_finished(), "hold did not wait");
            started = Some(thread);
            Ok(())
        })
        .unwrap();
        assert!(done.left.is_empty(), "{:?}", done.left);
        assert_eq!(started.unwrap().join().unwrap(), app.app_dir().join("secrets"));
    }

    #[test]
    fn only_plain_names_are_taken() {
        let (_dir, app) = filled();
        for name in ["", ".", "..", "a/b", "/a", "app", "App", "a/"] {
            assert!(move_names(&app, &[name]).is_err(), "{name:?}");
        }
        assert_eq!(app.secrets_dir(), app.root().join("secrets"));
    }
}
