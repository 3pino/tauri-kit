//! Removing what the versions before left in their places, after a move to the unified folder ([`crate::migrate`]).
//!
//! A removal cannot be undone, so every condition has to hold, else the file stays and a later start looks again:
//! - The move was recorded before this run ([`Earlier`]): what a run moves itself is removed by a later one.
//! - What replaced it is there and can be read ([`Item::ready`], as the app judges it).
//! - No link and no junction from the old folder down to it: what a link leads to belongs to whoever made it.
//! - It is nothing of the new folder's, unless the app names it as an old place inside that folder (the folder itself
//!   is never one). Nor is it what a link or a junction of the new folder leads to, or anything in or around that.
//! - No variable replaces a folder of the app: such a run may have copied the real old files into a test folder and
//!   recorded them as moved.
//! - The old file and the new folder are inside the home folder: a run with only `HOME` changed may still find the
//!   real old places.
//!
//! An app which takes over what a version before changed calls [`remove`] only after that succeeded. [`retired`] is
//! noted before the first removal, and from then on nothing is taken over: a version before which runs again finds
//! nothing and starts anew, and its first settings would replace the present ones.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::migrate::{active_side, ActiveSide};
use crate::{fs::atomic_write, AppPaths, HOME_ENV};

/// In `local/`, once the old places are retired.
const RETIRED: &str = "old-places.json";

/// Whether the move was recorded before this run.
#[derive(Debug, Clone, Copy)]
pub struct Earlier(bool);

impl Earlier {
    /// Call it before the app's own move runs. `id`: the item of the move which is placed last
    /// ([`crate::migrate::MigrateItem::id`]).
    pub fn read(app: &AppPaths, id: &str) -> Self {
        Self(matches!(active_side(app, id), Ok(ActiveSide::New)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    /// A folder which only the app makes: removed with what is in it. A link in it is removed, not followed.
    Folder,
    /// A folder which may hold files of the user's: removed only when it is empty.
    EmptyFolder,
}

/// One thing in an old place. What is not there is passed over.
#[derive(Debug, Clone)]
pub struct Item {
    /// The app's old folder which `path` is, or is in.
    pub top: PathBuf,
    pub path: PathBuf,
    pub kind: Kind,
    /// What replaced it is there and readable.
    pub ready: bool,
}

impl Item {
    pub fn file(top: &Path, path: impl Into<PathBuf>, ready: bool) -> Self {
        Self::new(top, path.into(), Kind::File, ready)
    }

    pub fn folder(top: &Path, path: impl Into<PathBuf>, ready: bool) -> Self {
        Self::new(top, path.into(), Kind::Folder, ready)
    }

    pub fn empty_folder(top: &Path, path: impl Into<PathBuf>) -> Self {
        Self::new(top, path.into(), Kind::EmptyFolder, true)
    }

    fn new(top: &Path, path: PathBuf, kind: Kind, ready: bool) -> Self {
        Self {
            top: top.to_path_buf(),
            path,
            kind,
            ready,
        }
    }
}

/// The app whose old places are removed, and what holds for all of them.
pub struct Places<'a> {
    pub app: &'a AppPaths,
    pub earlier: Earlier,
    /// The user's home folder; on Android the app's data folder.
    pub home: &'a Path,
    /// Variables which replace folders of the app, besides `THREEPINO_WORKS_HOME`.
    pub overrides: &'a [&'a str],
    /// The process's variables ([`process_env`]).
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
}

/// [`Places::env`] for an app.
pub fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// Why nothing was looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// A variable replaces a folder of the app.
    Replaced,
    /// The move was not recorded before this run.
    NotMoved,
    /// The app's folder is not inside the home folder.
    OutsideHome,
    /// The app's folder cannot be looked through for links.
    Unreadable(io::ErrorKind),
    /// That the old places are retired cannot be noted.
    CannotNote(io::ErrorKind),
}

/// For the diagnostic log: counts only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Removed {
    pub removed: usize,
    /// There, and left where it is: not ready, behind a link, of the new folder's, outside the home folder, or not
    /// of its kind (an empty folder which is not).
    pub left: usize,
    /// Could not be removed. A later start tries again.
    pub failed: Vec<io::ErrorKind>,
}

/// Whether the old places are retired: an app takes nothing over from them then. True also when that cannot be looked
/// up.
pub fn retired(app: &AppPaths) -> bool {
    app.local_dir().join(RETIRED).try_exists().unwrap_or(true)
}

fn note_retired(app: &AppPaths) -> io::Result<()> {
    if app.local_dir().join(RETIRED).try_exists()? {
        return Ok(());
    }
    atomic_write(&app.local_dir().join(RETIRED), b"{\"schemaVersion\":1}\n")
}

/// Removes, in the order given, the `items` for which every condition holds (the module's doc). A folder's own entry
/// therefore comes after what is in it.
pub fn remove(places: &Places<'_>, items: &[Item]) -> Result<Removed, Refused> {
    let replaced = std::iter::once(HOME_ENV)
        .chain(places.overrides.iter().copied())
        .any(|name| (places.env)(name).is_some());
    if replaced {
        return Err(Refused::Replaced);
    }
    if !places.earlier.0 {
        return Err(Refused::NotMoved);
    }
    let home = fs::canonicalize(places.home).map_err(|_| Refused::OutsideHome)?;
    let new = fs::canonicalize(places.app.root()).map_err(|_| Refused::OutsideHome)?;
    if !new.starts_with(&home) {
        return Err(Refused::OutsideHome);
    }
    // Looked through before anything is noted, and only when something is left to remove
    let there = items
        .iter()
        .any(|item| fs::symlink_metadata(&item.path).is_ok());
    let linked_to = if there {
        link_targets(&new, items).map_err(|e| Refused::Unreadable(e.kind()))?
    } else {
        Vec::new()
    };
    note_retired(places.app).map_err(|e| Refused::CannotNote(e.kind()))?;

    let mut done = Removed::default();
    for item in items {
        let kind = match fs::symlink_metadata(&item.path) {
            Ok(meta) => meta.file_type(),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(e) => {
                done.failed.push(e.kind());
                continue;
            }
        };
        let fits = match item.kind {
            Kind::File => kind.is_file(),
            Kind::Folder => kind.is_dir(),
            Kind::EmptyFolder => kind.is_dir() && is_empty(&item.path),
        };
        // Named on purpose; else a link above the old folder led there. The new folder itself is never an old place,
        // though a variable such as `XDG_DATA_HOME` can name it as one.
        let inside = item.top.starts_with(places.app.root())
            && fs::canonicalize(&item.top).is_ok_and(|top| top != new);
        if !item.ready
            || !fits
            || linked(&item.top, &item.path)
            || !apart(&item.path, &home, &new, inside, &linked_to)
        {
            done.left += 1;
            continue;
        }
        let removed = match item.kind {
            Kind::File => fs::remove_file(&item.path),
            Kind::Folder => fs::remove_dir_all(&item.path),
            Kind::EmptyFolder => fs::remove_dir(&item.path),
        };
        match removed {
            Ok(()) => done.removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => done.failed.push(e.kind()),
        }
    }
    Ok(done)
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_none())
}

/// Whether `top`, `path` or a folder between them is a link (a junction counts as one on Windows). Also when `path`
/// is not plainly inside `top`.
fn linked(top: &Path, path: &Path) -> bool {
    let Ok(below) = path.strip_prefix(top) else {
        return true;
    };
    // What cannot be looked at counts as one
    let is_link = |path: &Path| match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(_) => true,
    };
    let mut at = top.to_path_buf();
    if is_link(&at) {
        return true;
    }
    below.components().any(|part| {
        at.push(part);
        !matches!(part, Component::Normal(_)) || is_link(&at)
    })
}

/// Whether the real `path` is inside `home` and apart from the new folder: a link above the old folder, or one in the
/// new folder, can make an old and a new path name one file. (A second hard link of a file is no such case: the other
/// name keeps the file.) `inside`: the old place is one within the new folder.
fn apart(path: &Path, home: &Path, new: &Path, inside: bool, linked_to: &[PathBuf]) -> bool {
    fs::canonicalize(path).is_ok_and(|real| {
        real.starts_with(home)
            && !new.starts_with(&real)
            && (inside || !real.starts_with(new))
            && !linked_to
                .iter()
                .any(|target| target.starts_with(&real) || real.starts_with(target))
    })
}

/// What the links and junctions of the new folder lead to: real paths. A folder which one leads to is not looked
/// through. A `Folder` which is to be removed is not either: a link in it goes with it.
fn link_targets(new: &Path, items: &[Item]) -> io::Result<Vec<PathBuf>> {
    let going: Vec<PathBuf> = items
        .iter()
        .filter(|item| item.kind == Kind::Folder)
        .filter_map(|item| fs::canonicalize(&item.path).ok())
        .collect();
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let mut found = Vec::new();
    let mut folders = vec![new.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) if gone(&e) => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let kind = match entry.file_type() {
                Ok(kind) => kind,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(e),
            };
            let path = entry.path();
            if kind.is_symlink() {
                // One which leads to nothing that can be reached replaces no file
                found.extend(fs::canonicalize(&path));
            } else if kind.is_dir() && !going.contains(&path) {
                folders.push(path);
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorksHome;

    const ID: &str = "settings";

    struct World {
        _dir: tempfile::TempDir,
        home: PathBuf,
        app: AppPaths,
        top: PathBuf,
    }

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    /// A moved app, with an old folder that holds `config.json`, `logs/` and an empty `old/`.
    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let app = WorksHome::from_root(home.join(".3pino-works"))
            .unwrap()
            .app("pinohub")
            .unwrap();
        record(&app);
        let top = home.join(".config").join("pinohub");
        write(&top.join("config.json"));
        write(&top.join("logs").join("app.log"));
        fs::create_dir_all(top.join("old")).unwrap();
        World {
            _dir: dir,
            home,
            app,
            top,
        }
    }

    fn record(app: &AppPaths) {
        let path = app.migration_state_json();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, br#"{"schemaVersion":1,"migratedIds":["settings"]}"#).unwrap();
    }

    fn all(world: &World) -> Vec<Item> {
        let top = &world.top;
        vec![
            Item::file(top, top.join("config.json"), true),
            Item::folder(top, top.join("logs"), true),
            Item::empty_folder(top, top.join("old")),
            Item::empty_folder(top, top),
        ]
    }

    fn none(_: &str) -> Option<OsString> {
        None
    }

    fn run(world: &World, items: &[Item]) -> Result<Removed, Refused> {
        run_with(world, items, Earlier::read(&world.app, ID), &none)
    }

    fn run_with(
        world: &World,
        items: &[Item],
        earlier: Earlier,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Result<Removed, Refused> {
        let places = Places {
            app: &world.app,
            earlier,
            home: &world.home,
            overrides: &["PINOHUB_CONFIG_DIR"],
            env,
        };
        remove(&places, items)
    }

    fn untouched(world: &World) {
        assert!(world.top.join("config.json").is_file());
        assert!(world.top.join("logs").join("app.log").is_file());
        assert!(world.top.join("old").is_dir());
    }

    #[test]
    fn removes_when_every_condition_holds() {
        let world = world();
        assert!(!retired(&world.app));
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!(
            done,
            Removed {
                removed: 4,
                left: 0,
                failed: Vec::new()
            }
        );
        assert!(!world.top.exists());
        assert!(world.home.join(".config").is_dir());
        assert!(retired(&world.app));
        // Nothing is left to do
        assert_eq!(run(&world, &all(&world)).unwrap(), Removed::default());
    }

    #[test]
    fn nothing_goes_without_the_record_of_the_move() {
        let world = world();
        fs::remove_file(world.app.migration_state_json()).unwrap();
        assert_eq!(run(&world, &all(&world)), Err(Refused::NotMoved));
        untouched(&world);
        assert!(!retired(&world.app));

        // Nor with one which cannot be read
        fs::write(world.app.migration_state_json(), b"{").unwrap();
        assert_eq!(run(&world, &all(&world)), Err(Refused::NotMoved));
        untouched(&world);
    }

    #[test]
    fn nothing_goes_in_the_run_which_moves() {
        let world = world();
        fs::remove_file(world.app.migration_state_json()).unwrap();
        let earlier = Earlier::read(&world.app, ID);
        record(&world.app);
        let done = run_with(&world, &all(&world), earlier, &none);
        assert_eq!(done, Err(Refused::NotMoved));
        untouched(&world);
    }

    #[test]
    fn what_is_not_ready_stays() {
        let world = world();
        let top = &world.top;
        let items = [
            Item::file(top, top.join("config.json"), false),
            Item::folder(top, top.join("logs"), true),
            Item::empty_folder(top, top),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (1, 2));
        assert!(top.join("config.json").is_file());
        assert!(!top.join("logs").exists());
    }

    #[test]
    fn nothing_goes_while_a_variable_replaces_a_folder() {
        for set in [HOME_ENV, "PINOHUB_CONFIG_DIR"] {
            let world = world();
            let env = move |name: &str| (name == set).then(|| OsString::from("/elsewhere"));
            let earlier = Earlier::read(&world.app, ID);
            let done = run_with(&world, &all(&world), earlier, &env);
            assert_eq!(done, Err(Refused::Replaced), "{set}");
            untouched(&world);
            assert!(!retired(&world.app));
        }
    }

    #[test]
    fn nothing_goes_outside_the_home_folder() {
        // A run with only HOME changed: the new folder is in the other home, the old one is still the real one
        let world = world();
        let other = world.home.parent().unwrap().join("other");
        let app = WorksHome::from_root(other.join(".3pino-works"))
            .unwrap()
            .app("pinohub")
            .unwrap();
        record(&app);
        let places = Places {
            app: &app,
            earlier: Earlier::read(&app, ID),
            home: &other,
            overrides: &[],
            env: &none,
        };
        let done = remove(&places, &all(&world)).unwrap();
        assert_eq!((done.removed, done.left), (0, 4));
        untouched(&world);

        // And an app folder outside the home folder refuses altogether
        let places = Places {
            home: &other,
            app: &world.app,
            earlier: Earlier::read(&world.app, ID),
            ..places
        };
        assert_eq!(remove(&places, &all(&world)), Err(Refused::OutsideHome));
        untouched(&world);
    }

    #[test]
    fn the_new_folder_stays() {
        let world = world();
        let home = world.home.clone();
        let root = world.app.root().to_path_buf();
        let items = [
            Item::folder(&home, home.join(".3pino-works"), true),
            Item::folder(&root, &root, true),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 2));
        assert!(world.app.migration_state_json().is_file());
    }

    /// A variable such as `XDG_DATA_HOME` can make an app's old folder the new one, or one around it.
    #[test]
    fn nothing_goes_when_the_old_folder_is_the_new_one_or_around_it() {
        let world = world();
        let root = world.app.root().to_path_buf();
        let draft = root.join("drafts").join("a.json");
        write(&draft);
        fs::create_dir_all(root.join("empty")).unwrap();
        let around = root.parent().unwrap().to_path_buf();
        let items = [
            Item::file(&root, &draft, true),
            Item::empty_folder(&root, root.join("empty")),
            Item::file(&around, &draft, true),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 3));
        assert!(draft.is_file());
        assert!(root.join("empty").is_dir());
    }

    /// Kakiume keeps what it moved within its own folder.
    #[test]
    fn an_old_place_named_inside_the_new_folder_goes() {
        let world = world();
        let local = world.app.local_dir();
        write(&local.join("before-move-1").join("settings.json"));
        let items = [Item::folder(&local, local.join("before-move-1"), true)];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (1, 0));
        assert!(world.app.migration_state_json().is_file());
    }

    #[test]
    fn a_path_which_is_not_inside_its_folder_stays() {
        let world = world();
        let top = &world.top;
        let items = [
            Item::file(&top.join("logs"), top.join("config.json"), true),
            Item::file(top, top.join("logs").join("..").join("config.json"), true),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 2));
        untouched(&world);
    }

    #[test]
    fn a_folder_of_another_kind_stays() {
        let world = world();
        let top = &world.top;
        let items = [
            Item::file(top, top.join("logs"), true),
            Item::folder(top, top.join("config.json"), true),
            Item::empty_folder(top, top.join("logs")),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 3));
        untouched(&world);
    }

    /// The installer puts the app into a folder which the versions before also kept files in (Windows
    /// `%LOCALAPPDATA%\<app>`).
    #[test]
    fn the_program_in_the_same_folder_stays() {
        let world = world();
        let install = world.home.join("AppData").join("Local").join("pinohub");
        for name in ["pinohub.exe", "uninstall.exe"] {
            write(&install.join(name));
        }
        write(&install.join("downloads").join("app.apk"));
        write(&install.join("display").join("adb").join("adb.exe"));
        let items = [
            Item::folder(&install, install.join("downloads"), true),
            Item::folder(&install, install.join("display").join("adb"), true),
            Item::empty_folder(&install, install.join("display")),
            Item::empty_folder(&install, &install),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (3, 1));
        assert!(install.join("pinohub.exe").is_file());
        assert!(install.join("uninstall.exe").is_file());
        assert!(!install.join("downloads").exists());
        assert!(!install.join("display").exists());
    }

    #[cfg(unix)]
    fn link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction: unlike a symbolic link, every user can make one.
    #[cfg(windows)]
    fn link(target: &Path, link: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
    }

    /// Moves `path` away and puts a link to it there. Returns where it is now.
    fn behind_a_link(world: &World, path: &Path) -> PathBuf {
        let target = world.home.join("dotfiles");
        fs::rename(path, &target).unwrap();
        link(&target, path);
        target
    }

    #[test]
    fn nothing_goes_through_a_link_to_the_old_folder() {
        let world = world();
        let target = behind_a_link(&world, &world.top);
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!((done.removed, done.left), (0, 4));
        assert!(target.join("config.json").is_file());
        assert!(target.join("logs").join("app.log").is_file());
        assert!(world.top.symlink_metadata().is_ok());
    }

    #[test]
    fn a_folder_behind_a_link_stays() {
        let world = world();
        let target = behind_a_link(&world, &world.top.join("logs"));
        let top = &world.top;
        let items = [
            Item::folder(top, top.join("logs"), true),
            Item::file(top, top.join("logs").join("app.log"), true),
        ];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 2));
        assert!(target.join("app.log").is_file());
    }

    #[test]
    fn a_link_inside_a_removed_folder_is_not_followed() {
        let world = world();
        let outside = world.home.join("documents");
        write(&outside.join("mine.txt"));
        link(&outside, &world.top.join("logs").join("documents"));
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!(done.removed, 4, "{done:?}");
        assert!(outside.join("mine.txt").is_file());
    }

    /// A link above the old folder makes it a folder of the new one.
    #[test]
    fn an_old_path_which_leads_to_the_new_folder_stays() {
        let world = world();
        let secrets = world.app.root().join("secrets");
        write(&secrets.join("tunnel-auth.json"));
        let config = world.home.join("other-config");
        link(world.app.root(), &config);
        let top = config.join("secrets");
        let items = [Item::file(&top, top.join("tunnel-auth.json"), true)];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 1));
        assert!(secrets.join("tunnel-auth.json").is_file());
    }

    /// A folder of the new one's is a link to an old folder: what the app reads there is the old files.
    #[test]
    fn what_a_link_in_the_new_folder_leads_to_stays() {
        let world = world();
        let secrets = world.app.root().join("secrets");
        fs::create_dir_all(&secrets).unwrap();
        link(&world.top.join("logs"), &secrets.join("logs"));
        let done = run(&world, &all(&world)).unwrap();
        // `config.json` and the empty `old/`; the folder which is linked to and the one around it stay
        assert_eq!((done.removed, done.left), (2, 2), "{done:?}");
        assert!(secrets.join("logs").join("app.log").is_file());
    }

    /// A link to a folder around the old files: they are files of the new folder's too.
    #[test]
    fn what_is_under_a_link_of_the_new_folder_stays() {
        let world = world();
        let local = world.app.local_dir();
        link(&world.top, &local.join("old-config"));
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!((done.removed, done.left), (0, 4), "{done:?}");
        untouched(&world);
    }

    #[test]
    fn a_link_inside_what_goes_does_not_keep_it() {
        let world = world();
        let local = world.app.local_dir();
        let kept = local.join("before-move-1");
        write(&kept.join("data").join("a"));
        link(&kept.join("data"), &kept.join("current"));
        let items = [Item::folder(&local, &kept, true)];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (1, 0), "{done:?}");
        assert!(!kept.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_file_which_a_new_file_is_a_link_to_stays() {
        let world = world();
        let secrets = world.app.root().join("secrets");
        fs::create_dir_all(&secrets).unwrap();
        let config = world.top.join("config.json");
        link(&config, &secrets.join("tunnel-auth.json"));
        link(
            &world.top.join("logs").join("app.log"),
            &secrets.join("app.log"),
        );
        // A link to nothing keeps nothing
        link(&world.home.join("gone"), &secrets.join("gone"));
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!((done.removed, done.left), (1, 3), "{done:?}");
        untouched_files(&world);
    }

    #[cfg(unix)]
    fn untouched_files(world: &World) {
        assert!(world.top.join("config.json").is_file());
        assert!(world.top.join("logs").join("app.log").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_stays() {
        let world = world();
        let target = behind_a_link(&world, &world.top.join("config.json"));
        let items = [Item::file(&world.top, world.top.join("config.json"), true)];
        let done = run(&world, &items).unwrap();
        assert_eq!((done.removed, done.left), (0, 1));
        assert!(target.is_file());
        assert!(world.top.join("config.json").symlink_metadata().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_removed_is_tried_again() {
        use std::os::unix::fs::PermissionsExt;
        let world = world();
        let logs = world.top.join("logs");
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o500)).unwrap();
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!(done.removed, 2, "{done:?}");
        assert_eq!(done.failed, [io::ErrorKind::PermissionDenied]);
        assert!(logs.join("app.log").is_file());
        assert!(!world.top.join("config.json").exists());

        fs::set_permissions(&logs, fs::Permissions::from_mode(0o700)).unwrap();
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!((done.removed, done.failed.len()), (2, 0));
        assert!(!world.top.exists());
    }

    /// A file which a process holds open without sharing it cannot be removed.
    #[cfg(windows)]
    #[test]
    fn what_cannot_be_removed_is_tried_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let world = world();
        let config = world.top.join("config.json");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&config)
            .unwrap();
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!(done.failed.len(), 1, "{done:?}");
        assert!(config.exists());
        assert!(!world.top.join("logs").exists());

        drop(held);
        let done = run(&world, &all(&world)).unwrap();
        assert_eq!((done.removed, done.failed.len()), (2, 0));
        assert!(!world.top.exists());
    }

    #[cfg(unix)]
    #[test]
    fn nothing_goes_when_the_retirement_cannot_be_noted() {
        use std::os::unix::fs::PermissionsExt;
        let world = world();
        let local = world.app.local_dir();
        fs::set_permissions(&local, fs::Permissions::from_mode(0o500)).unwrap();
        let done = run(&world, &all(&world));
        fs::set_permissions(&local, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            done,
            Err(Refused::CannotNote(io::ErrorKind::PermissionDenied))
        );
        untouched(&world);
    }
}
