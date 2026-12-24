//! Permissioned directory creation, atomic file writes, stale temp cleanup, and file locks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Filename prefix for temporary files written by [`atomic_write`] and [`atomic_write_secret`].
pub const TEMP_PREFIX: &str = ".tmp-3pino-";

/// Filename prefix for temporary files written during migration.
pub const MIGRATE_TEMP_PREFIX: &str = ".migrate-tmp-";

/// Suffix for temporary files created by this crate.
pub const TEMP_SUFFIX: &str = ".tmp";

/// Creates `path` and any missing parent directories.
pub fn ensure_dir(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    fs::create_dir_all(path)
}

/// Ensures `path` is a real directory restricted to the current user on Unix (`0700`).
///
/// Missing parent directories are created without changing permissions on existing parent
/// directories. Refuses symlinks at `path` so permissions are never changed on another location.
///
/// On Windows, directories are created normally so they inherit the user profile folder's ACL.
pub fn ensure_secret_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("secret directory must not be a symlink: {}", path.display()),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("secret directory path is not a directory: {}", path.display()),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o777 != 0o700 {
                    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
                }
            }
            return Ok(());
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            create_private_parents(parent)?;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Re-check race: must be a real directory, then tighten mode.
                return ensure_secret_dir(path);
            }
            Err(e) => return Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return ensure_secret_dir(path);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn create_private_parents(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("parent path is not a directory: {}", path.display()),
        ));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            create_private_parents(parent)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
            Err(e) => Err(e),
        }
    }
    #[cfg(not(unix))]
    {
        match fs::create_dir(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Atomically writes `bytes` to `path` via a temp file in the same directory, `fsync`, and rename.
///
/// Creates missing parent directories. On Unix, if `path` already exists its permission bits are
/// preserved on the replacement file; new files are created with mode `0600`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = parent_dir(path)?;
    ensure_dir(parent)?;
    #[cfg(unix)]
    let existing_mode = fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.permissions().mode() & 0o777
        });

    let mut temp = create_temp_file(parent, TEMP_PREFIX, 0o600)?;
    temp.write_all(bytes)?;
    #[cfg(unix)]
    if let Some(mode) = existing_mode {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    sync_parent_dir(parent)?;
    Ok(())
}

/// Atomically writes a secret file so it is owner-only (`0600`) from the moment of creation on Unix.
///
/// Ensures the parent directory is a real directory with `0700` on Unix (via [`ensure_secret_dir`]).
/// Refuses to write when `path` is a symlink. On Windows, the file inherits the user folder's ACL.
pub fn atomic_write_secret(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = parent_dir(path)?;
    ensure_secret_dir(parent)?;
    reject_symlink(path, "secret file path")?;

    let mut temp = create_temp_file(parent, TEMP_PREFIX, 0o600)?;
    temp.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    sync_parent_dir(parent)?;
    Ok(())
}

/// Removes stale temp files created by this crate (`TEMP_PREFIX`..`TEMP_SUFFIX`) in `dir`
/// that are at least `min_age` old. Never follows symlinks or deletes unrelated files.
pub fn cleanup_stale_temps(dir: &Path, min_age: Duration) -> io::Result<usize> {
    cleanup_temps_with_prefix(dir, TEMP_PREFIX, min_age)
}

pub(crate) fn cleanup_temps_with_prefix(
    dir: &Path,
    prefix: &str,
    min_age: Duration,
) -> io::Result<usize> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !name.starts_with(prefix) || !name.ends_with(TEMP_SUFFIX) {
            continue;
        }
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        if !min_age.is_zero() {
            let age = meta
                .modified()
                .ok()
                .and_then(|mtime| now.duration_since(mtime).ok());
            if age.is_some_and(|a| a < min_age) {
                continue;
            }
        }
        match fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(removed)
}

pub(crate) fn create_temp_file(
    parent: &Path,
    prefix: &str,
    _unix_mode: u32,
) -> io::Result<tempfile::NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix).suffix(TEMP_SUFFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(_unix_mode));
    }
    builder.tempfile_in(parent)
}

pub(crate) fn parent_dir(path: &Path) -> io::Result<&Path> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path has no parent directory: {}", path.display()),
        )),
    }
}

pub(crate) fn reject_symlink(path: &Path, label: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} must not be a symlink: {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
pub(crate) fn sync_parent_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_parent_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// An OS advisory exclusive file lock, released automatically when dropped.
pub struct FileLock {
    _file: File,
}

impl FileLock {
    /// Opens or creates `path` (with `0600` on Unix) and waits for an exclusive lock.
    pub fn acquire(path: &Path) -> io::Result<Self> {
        let file = open_lock_file(path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }

    /// Opens or creates `path` (with `0600` on Unix) and attempts a non-blocking exclusive lock.
    pub fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = open_lock_file(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    let parent = parent_dir(path)?;
    ensure_dir(parent)?;
    reject_symlink(path, "lock file path")?;

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_creates_parents_and_replaces_content() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("settings.jsonc");
        atomic_write(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
        atomic_write(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
    }

    #[test]
    fn atomic_write_secret_sets_owner_only_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let secret_dir = dir.path().join("secrets");
        let secret_file = secret_dir.join("session.json");
        atomic_write_secret(&secret_file, br#"{"token":"abc"}"#).unwrap();
        assert_eq!(fs::read(&secret_file).unwrap(), br#"{"token":"abc"}"#);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dmode = fs::symlink_metadata(&secret_dir).unwrap().permissions().mode() & 0o777;
            let fmode = fs::symlink_metadata(&secret_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(dmode, 0o700);
            assert_eq!(fmode, 0o600);

            // Existing loose permissions on the secret dir/file are tightened.
            fs::set_permissions(&secret_dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o644)).unwrap();
            atomic_write_secret(&secret_file, br#"{"token":"xyz"}"#).unwrap();
            assert_eq!(
                fs::symlink_metadata(&secret_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::symlink_metadata(&secret_file).unwrap().permissions().mode() & 0o777,
                0o600
            );

            // Symlink at secret file path is rejected.
            let outside = dir.path().join("outside.txt");
            fs::write(&outside, b"keep").unwrap();
            let sym = secret_dir.join("linked.json");
            std::os::unix::fs::symlink(&outside, &sym).unwrap();
            assert!(atomic_write_secret(&sym, b"overwrite").is_err());
            assert_eq!(fs::read(&outside).unwrap(), b"keep");

            // Symlink at secret dir path is rejected.
            let sym_dir = dir.path().join("sym-secrets");
            std::os::unix::fs::symlink(&outside, &sym_dir).unwrap();
            assert!(ensure_secret_dir(&sym_dir).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_secret_file_inherits_user_folder_permissions() {
        // Confirm a secret dir/file created under a user-owned folder has the same restricted
        // principals as the user folder (no Everyone, BUILTIN\Users, or Authenticated Users).
        let base = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let dir = tempfile::Builder::new()
            .prefix("3pino-acl-test-")
            .tempdir_in(&base)
            .unwrap();
        let secret_dir = dir.path().join("secrets");
        let secret_file = secret_dir.join("token.json");
        atomic_write_secret(&secret_file, br#"{"token":"secret"}"#).unwrap();

        let base_out = std::process::Command::new("icacls")
            .arg(&base)
            .output()
            .expect("icacls must run on Windows");
        assert!(base_out.status.success(), "icacls base failed: {base_out:?}");
        let base_acl = String::from_utf8_lossy(&base_out.stdout);

        let file_out = std::process::Command::new("icacls")
            .arg(&secret_file)
            .output()
            .expect("icacls must run on Windows");
        assert!(file_out.status.success(), "icacls file failed: {file_out:?}");
        let file_acl = String::from_utf8_lossy(&file_out.stdout);

        let principals = |path: &Path, text: &str, only_oi: bool| -> std::collections::BTreeSet<String> {
            let prefix = path.display().to_string();
            text.lines()
                .filter_map(|line| {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with("Successfully processed") {
                        return None;
                    }
                    let rest = trimmed.strip_prefix(&prefix).unwrap_or(trimmed).trim();
                    let (principal, rights) = rest.split_once(':')?;
                    if only_oi && !rights.contains("(OI)") {
                        return None;
                    }
                    Some(principal.trim().to_ascii_lowercase())
                })
                .filter(|p| p != "creator owner")
                .collect()
        };

        let base_principals = principals(&base, &base_acl, true);
        let file_principals = principals(&secret_file, &file_acl, false);
        assert_eq!(
            file_principals, base_principals,
            "secret file principals differ from user folder\nbase:\n{base_acl}\nfile:\n{file_acl}"
        );
        for broad in ["everyone", "builtin\\users", "nt authority\\authenticated users"] {
            assert!(
                !file_principals.contains(broad),
                "unexpected broad principal {broad} in icacls output:\n{file_acl}"
            );
        }
    }

    #[test]
    fn cleanup_removes_only_matching_stale_temps() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join(format!("{TEMP_PREFIX}abc{TEMP_SUFFIX}"));
        let user_file = dir.path().join("notes.tmp");
        fs::write(&stale, b"partial").unwrap();
        fs::write(&user_file, b"keep").unwrap();

        assert_eq!(cleanup_stale_temps(dir.path(), Duration::from_secs(3600)).unwrap(), 0);
        assert!(stale.exists());

        assert_eq!(cleanup_stale_temps(dir.path(), Duration::ZERO).unwrap(), 1);
        assert!(!stale.exists());
        assert_eq!(fs::read(&user_file).unwrap(), b"keep");
    }

    #[test]
    fn file_lock_blocks_second_try_acquire_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("migration.lock");
        let lock = FileLock::acquire(&lock_path).unwrap();
        assert!(FileLock::try_acquire(&lock_path).unwrap().is_none());
        drop(lock);
        assert!(FileLock::try_acquire(&lock_path).unwrap().is_some());
    }
}
