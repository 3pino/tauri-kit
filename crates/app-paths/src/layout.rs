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
    let file = open_lock_file(&app.local_dir().join(IN_USE_LOCK))?;
    file.lock_shared()?;
    Ok(InUse { _file: Some(file) })
}

/// Fails when another process of this program runs: a version which does not [`hold`] the folder may be among them.
/// For the `stop` of [`move_into_app`]. Linux only: on Windows the installer ends the running app before it replaces
/// it.
pub fn alone() -> io::Result<()> {
    if another_of_this_program_runs() {
        return Err(io::Error::other("another process of this program runs"));
    }
    Ok(())
}

fn another_of_this_program_runs() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    // The name only: the program may have been replaced or started from another place
    let name = |link: &Path| {
        let exe = fs::read_link(link).ok()?;
        let name = exe.file_name()?.to_str()?;
        Some(name.strip_suffix(" (deleted)").unwrap_or(name).to_string())
    };
    let Some(own) = name(Path::new("/proc/self/exe")) else {
        return false;
    };
    let Ok(processes) = fs::read_dir("/proc") else {
        return false;
    };
    processes.flatten().any(|process| {
        let pid = process.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
        pid.is_some_and(|pid| pid != std::process::id())
            && name(&process.path().join("exe")).is_some_and(|other| other == own)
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

    #[cfg(target_os = "linux")]
    #[test]
    fn another_process_of_this_program_is_seen() {
        const WAIT: &str = "APP_PATHS_TEST_WAIT";
        if std::env::var_os(WAIT).is_some() {
            // The other process: until its input is closed
            let _ = io::Read::read(&mut io::stdin(), &mut [0]);
            return;
        }
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "layout::tests::another_process_of_this_program_is_seen"])
            .env(WAIT, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let seen = alone();
        drop(other.stdin.take());
        other.wait().unwrap();
        assert!(seen.is_err());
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
