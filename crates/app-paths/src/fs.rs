//! Permissioned directory creation, atomic file writes, stale temp cleanup, and file locks.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Filename prefix for temporary files written by [`atomic_write`] and [`atomic_write_secret`].
pub const TEMP_PREFIX: &str = ".tmp-3pino-";

/// Filename prefix for temporary files written during migration.
pub const MIGRATE_TEMP_PREFIX: &str = ".migrate-tmp-";

/// Suffix for temporary files created by this crate.
pub const TEMP_SUFFIX: &str = ".tmp";

/// Maximum symlink hops followed by [`resolve_symlink_target`].
const MAX_SYMLINK_HOPS: usize = 40;

/// Creates `path` and any missing parent directories with mode `0700` on Unix.
/// Does not change permissions on existing parent directories.
pub fn ensure_dir(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    create_dir_all_mode(path, 0o700)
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
            create_dir_all_mode(parent, 0o700)?;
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

fn create_dir_all_mode(path: &Path, _mode: u32) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() || (meta.file_type().is_symlink() && path.is_dir()) => {
            return Ok(());
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("parent path is not a directory: {}", path.display()),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            create_dir_all_mode(parent, _mode)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(_mode).create(path) {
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

/// Resolves a symlink chain at `path` (even when the final target does not exist yet).
///
/// Relative link targets are resolved against the symlink's parent directory.
pub fn resolve_symlink_target(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link_target = fs::read_link(&current)?;
                current = if link_target.is_absolute() {
                    link_target
                } else {
                    parent_dir(&current)?.join(link_target)
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("too many levels of symbolic links: {}", path.display()),
    ))
}

/// Atomically writes `bytes` to `path` via a temp file in the same directory, `fsync`, and rename.
///
/// If `path` is a symlink (e.g. managed by dotfiles), the final target is resolved and replaced
/// in its own directory so the symlink itself remains intact.
///
/// Creates missing parent directories (`0700` on Unix). On Unix, if the target already exists its
/// permission bits are preserved on the replacement file; new files are created with mode `0600`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let target = resolve_symlink_target(path)?;
    let parent = parent_dir(&target)?;
    ensure_dir(parent)?;
    #[cfg(unix)]
    let existing_mode = fs::symlink_metadata(&target)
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
    persist_with_retry(temp, &target)?;
    sync_parent_dir(parent)?;
    Ok(())
}

/// Result of [`atomic_write_if_unchanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteIfUnchanged {
    /// Target matched `expected_old` right before rename and was replaced with the new bytes.
    Written,
    /// Target changed on disk before rename; temp file was discarded and target was left untouched.
    Changed,
}

/// Atomically writes `bytes` to `path` only if its contents still match `expected_old` immediately
/// before renaming the synced temp file into place (`None` expects the file not to exist yet).
///
/// Follows symlinks like [`atomic_write`].
pub fn atomic_write_if_unchanged(
    path: &Path,
    expected_old: Option<&[u8]>,
    bytes: &[u8],
) -> io::Result<WriteIfUnchanged> {
    let target = resolve_symlink_target(path)?;
    let parent = parent_dir(&target)?;
    ensure_dir(parent)?;
    #[cfg(unix)]
    let existing_mode = fs::symlink_metadata(&target)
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

    // Re-read immediately before rename to shrink the race window with external editors.
    let matches = match fs::read(&target) {
        Ok(latest) => expected_old == Some(latest.as_slice()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => expected_old.is_none(),
        Err(e) => return Err(e),
    };
    if !matches {
        return Ok(WriteIfUnchanged::Changed);
    }

    persist_with_retry(temp, &target)?;
    sync_parent_dir(parent)?;
    Ok(WriteIfUnchanged::Written)
}

/// Atomically writes a secret file so it is owner-only (`0600`) from the moment of creation on Unix.
///
/// Ensures the parent directory is a real directory with `0700` on Unix (via [`ensure_secret_dir`]),
/// cleans up stale temp files older than 1 hour, and refuses to write when `path` is a symlink.
/// Apps should also call [`cleanup_stale_temps`] on `secrets/` at startup so leftover temp files
/// from a crash are removed even if no secret is written again (e.g. after logout).
/// On Windows, the file inherits the user folder's ACL.
pub fn atomic_write_secret(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = parent_dir(path)?;
    ensure_secret_dir(parent)?;
    reject_symlink(path, "secret file path")?;
    let _ = cleanup_stale_temps(parent, Duration::from_secs(3600));

    let mut temp = create_temp_file(parent, TEMP_PREFIX, 0o600)?;
    temp.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.as_file().sync_all()?;
    persist_with_retry(temp, path)?;
    sync_parent_dir(parent)?;
    Ok(())
}

#[cfg(windows)]
fn persist_with_retry(mut temp: tempfile::NamedTempFile, target: &Path) -> io::Result<()> {
    const DELAYS_MS: [u64; 5] = [10, 20, 40, 80, 160];
    for delay_ms in DELAYS_MS {
        match temp.persist(target) {
            Ok(_) => return Ok(()),
            Err(err) => {
                // Retry briefly on access denied / sharing / lock violations (e.g. editors or AV scanners).
                let retryable = err.error.kind() == io::ErrorKind::PermissionDenied
                    || matches!(err.error.raw_os_error(), Some(5 | 32 | 33));
                if !retryable {
                    return Err(err.error);
                }
                temp = err.file;
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
        }
    }
    temp.persist(target).map(|_| ()).map_err(|e| e.error)
}

#[cfg(not(windows))]
fn persist_with_retry(temp: tempfile::NamedTempFile, target: &Path) -> io::Result<()> {
    temp.persist(target).map(|_| ()).map_err(|e| e.error)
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
    #[cfg(test)]
    fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = open_lock_file(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

pub(crate) fn open_lock_file(path: &Path) -> io::Result<File> {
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
        let nested_dir = dir.path().join("nested");
        let target = nested_dir.join("settings.jsonc");
        atomic_write(&target, b"first").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::symlink_metadata(&nested_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        atomic_write(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_symlinks_and_updates_target() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        let app_dir = dir.path().join("app");
        fs::create_dir_all(&dotfiles).unwrap();
        fs::create_dir_all(&app_dir).unwrap();

        let dot_file = dotfiles.join("settings.jsonc");
        fs::write(&dot_file, b"old").unwrap();
        let link = app_dir.join("settings.jsonc");
        std::os::unix::fs::symlink(&dot_file, &link).unwrap();

        atomic_write(&link, b"new").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&dot_file).unwrap(), b"new");
        assert_eq!(fs::read(&link).unwrap(), b"new");

        // Dangling symlink writes to the target path and keeps the symlink intact.
        let dangling_target = dotfiles.join("future.jsonc");
        let dangling_link = app_dir.join("future.jsonc");
        std::os::unix::fs::symlink(&dangling_target, &dangling_link).unwrap();
        atomic_write(&dangling_link, b"created").unwrap();
        assert!(fs::symlink_metadata(&dangling_link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&dangling_target).unwrap(), b"created");

        // Symlink loop returns an error instead of hanging.
        let a = app_dir.join("loop-a");
        let b = app_dir.join("loop-b");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        assert!(atomic_write(&a, b"x").is_err());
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
    fn atomic_write_if_unchanged_detects_concurrent_edit_and_creation() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.jsonc");

        // File does not exist yet: expect None succeeds, then expecting None fails.
        assert_eq!(
            atomic_write_if_unchanged(&target, None, b"v1").unwrap(),
            WriteIfUnchanged::Written
        );
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        assert_eq!(
            atomic_write_if_unchanged(&target, None, b"v2").unwrap(),
            WriteIfUnchanged::Changed
        );
        assert_eq!(fs::read(&target).unwrap(), b"v1");

        // Mismatched expected bytes leaves disk untouched.
        assert_eq!(
            atomic_write_if_unchanged(&target, Some(b"stale"), b"v2").unwrap(),
            WriteIfUnchanged::Changed
        );
        assert_eq!(fs::read(&target).unwrap(), b"v1");

        // Matching expected bytes writes through.
        assert_eq!(
            atomic_write_if_unchanged(&target, Some(b"v1"), b"v2").unwrap(),
            WriteIfUnchanged::Written
        );
        assert_eq!(fs::read(&target).unwrap(), b"v2");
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
