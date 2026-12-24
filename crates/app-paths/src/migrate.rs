//! Safe, idempotent, non-destructive migration helper for moving app data to the unified folder.
//!
//! Guarantees:
//! - Original (source) files are never modified or deleted.
//! - Existing destination files and symlinks are never overwritten, even when no completion
//!   record exists yet (user edits in the new location always win).
//! - Copying goes through a temp file + `fsync` + `persist_noclobber` so crashes or disk-full
//!   errors never leave half-written destination files.
//! - Symlink sources pointing to regular files (including across filesystems or dotfiles repos)
//!   are copied as regular files without modifying the symlink or its target.
//! - Two processes migrating concurrently serialize on `local/migration.lock`; the second sees
//!   the completed `local/migration-state.json` and exits immediately.
//! - `local/migration-state.json` is marked `completed` only when zero items failed.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::fs::{
    cleanup_temps_with_prefix, create_temp_file, ensure_dir, ensure_secret_dir, parent_dir,
    sync_parent_dir, FileLock, MIGRATE_TEMP_PREFIX,
};
use crate::AppPaths;

/// Current schema version of `local/migration-state.json`.
pub const MIGRATION_SCHEMA_VERSION: u32 = 1;

const STATUS_COMPLETED: &str = "completed";
const STATUS_INCOMPLETE: &str = "incomplete";

/// One file to copy during migration.
#[derive(Debug, Clone)]
pub struct MigrateItem {
    /// Stable identifier recorded in `migration-state.json` (e.g. `"settings"`).
    pub id: String,
    /// Legacy source path. Never modified or deleted.
    pub src: PathBuf,
    /// New destination path under `~/.3pino-works/<app>/`.
    pub dst: PathBuf,
    /// When true, the destination parent directory is created with `0700` and the file with `0600` on Unix.
    pub secret: bool,
}

impl MigrateItem {
    pub fn new(id: impl Into<String>, src: impl Into<PathBuf>, dst: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            src: src.into(),
            dst: dst.into(),
            secret: false,
        }
    }

    pub fn secret(id: impl Into<String>, src: impl Into<PathBuf>, dst: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            src: src.into(),
            dst: dst.into(),
            secret: true,
        }
    }
}

/// Outcome of migrating a single [`MigrateItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ItemOutcome {
    /// File contents were copied to the destination.
    Copied,
    /// Destination already existed (regular file or symlink); left untouched.
    SkippedExisting,
    /// Legacy source file did not exist.
    SkippedMissingSource,
    /// Source could not be read or destination could not be written.
    Failed { message: String },
}

/// Recorded result for one item inside `migration-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemReport {
    pub id: String,
    pub src: String,
    pub dst: String,
    #[serde(flatten)]
    pub outcome: ItemOutcome,
    /// True when the source path itself was a symlink whose target file contents were copied.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_symlink: bool,
}

/// Persisted `local/migration-state.json` record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationState {
    pub schema_version: u32,
    pub status: String,
    pub app_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_root: Option<String>,
    pub updated_at: String,
    pub items: Vec<ItemReport>,
}

/// Result returned by [`migrate_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// True when `migration-state.json` was already marked `completed` and no copy ran.
    pub already_completed: bool,
    /// True when every item succeeded or was safely skipped (`migration-state.json` is `completed`).
    pub completed: bool,
    /// Per-item outcomes from this run (empty when `already_completed` is true).
    pub items: Vec<ItemReport>,
}

/// Returns `new_path` if it exists (including as a dangling symlink), otherwise `legacy_path`
/// if it exists, otherwise `new_path`.
pub fn preferred_path(new_path: PathBuf, legacy_path: PathBuf) -> PathBuf {
    if fs::symlink_metadata(&new_path).is_ok() {
        return new_path;
    }
    if fs::symlink_metadata(&legacy_path).is_ok() {
        return legacy_path;
    }
    new_path
}

/// Returns true when `local/migration-state.json` exists and reports `status == "completed"`.
pub fn is_completed(app: &AppPaths) -> bool {
    read_state(&app.migration_state_json())
        .is_some_and(|s| s.schema_version == MIGRATION_SCHEMA_VERSION && s.status == STATUS_COMPLETED)
}

/// Runs an idempotent, locked, non-destructive migration of `items`.
///
/// Acquires `app.migration_lock()` before checking `app.migration_state_json()`. If any item
/// fails, `migration-state.json` is recorded as `incomplete` so the next launch retries only the
/// items whose destinations are still absent. Existing destination files and symlinks are never
/// overwritten, and source files are never modified or deleted.
pub fn migrate_files(
    app: &AppPaths,
    app_version: &str,
    source_root: Option<&Path>,
    items: &[MigrateItem],
) -> io::Result<MigrationReport> {
    let _lock = FileLock::acquire(&app.migration_lock())?;
    if is_completed(app) {
        return Ok(MigrationReport {
            already_completed: true,
            completed: true,
            items: Vec::new(),
        });
    }

    let mut reports = Vec::with_capacity(items.len());
    let mut cleaned_dirs = Vec::<PathBuf>::new();
    let mut any_failed = false;

    for item in items {
        // Under migration.lock no other migrator is active, so leftover migration temps are stale.
        if let Ok(dst_parent) = parent_dir(&item.dst) {
            if !cleaned_dirs.iter().any(|d| d == dst_parent) {
                let _ = cleanup_temps_with_prefix(dst_parent, MIGRATE_TEMP_PREFIX, Duration::ZERO);
                cleaned_dirs.push(dst_parent.to_path_buf());
            }
        }
        let report = copy_item_safely(item);
        if matches!(report.outcome, ItemOutcome::Failed { .. }) {
            any_failed = true;
        }
        reports.push(report);
    }

    let completed = !any_failed;
    let state = MigrationState {
        schema_version: MIGRATION_SCHEMA_VERSION,
        status: if completed {
            STATUS_COMPLETED.to_owned()
        } else {
            STATUS_INCOMPLETE.to_owned()
        },
        app_version: app_version.to_owned(),
        source_root: source_root.map(|p| p.display().to_string()),
        updated_at: now_rfc3339_utc(),
        items: reports.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    crate::fs::atomic_write(&app.migration_state_json(), &bytes)?;

    Ok(MigrationReport {
        already_completed: false,
        completed,
        items: reports,
    })
}

fn read_state(path: &Path) -> Option<MigrationState> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn copy_item_safely(item: &MigrateItem) -> ItemReport {
    let mut from_symlink = false;
    let outcome = match copy_item_inner(item, &mut from_symlink) {
        Ok(outcome) => outcome,
        Err(err) => ItemOutcome::Failed {
            message: err.to_string(),
        },
    };
    ItemReport {
        id: item.id.clone(),
        src: item.src.display().to_string(),
        dst: item.dst.display().to_string(),
        outcome,
        from_symlink,
    }
}

fn copy_item_inner(item: &MigrateItem, from_symlink: &mut bool) -> io::Result<ItemOutcome> {
    // 1. Never overwrite an existing destination (including a dangling symlink).
    match fs::symlink_metadata(&item.dst) {
        Ok(_) => return Ok(ItemOutcome::SkippedExisting),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    // 2. Inspect source without following symlinks first.
    let src_lmeta = match fs::symlink_metadata(&item.src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(ItemOutcome::SkippedMissingSource);
        }
        Err(e) => return Err(e),
    };

    if src_lmeta.file_type().is_symlink() {
        *from_symlink = true;
        // Follow to verify the target exists and is a regular file (dangling symlinks fail loudly).
        let target_meta = fs::metadata(&item.src)?;
        if !target_meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink source does not point to a regular file",
            ));
        }
    } else if !src_lmeta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path is not a regular file",
        ));
    }

    if same_canonical_path(&item.src, &item.dst) {
        return Ok(ItemOutcome::SkippedExisting);
    }

    // 3. Open source for reading before creating destination directories/temps.
    let mut reader = File::open(&item.src)?;

    let dst_parent = parent_dir(&item.dst)?;
    if item.secret {
        ensure_secret_dir(dst_parent)?;
    } else {
        ensure_dir(dst_parent)?;
    }

    let unix_mode = if item.secret {
        0o600
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&item.src)?.permissions().mode() & 0o666
        }
        #[cfg(not(unix))]
        {
            0o600
        }
    };

    // 4. Stream into a temp file in the destination's directory, fsync, and persist without clobbering.
    let mut temp = create_temp_file(dst_parent, MIGRATE_TEMP_PREFIX, unix_mode)?;
    stream_copy(&mut reader, &mut temp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(unix_mode))?;
    }
    temp.as_file().sync_all()?;

    match temp.persist_noclobber(&item.dst) {
        Ok(_) => {
            sync_parent_dir(dst_parent)?;
            Ok(ItemOutcome::Copied)
        }
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            // Racing external writer created the destination between check and persist: keep theirs.
            Ok(ItemOutcome::SkippedExisting)
        }
        Err(err) => Err(err.error),
    }
}

fn stream_copy<R: Read, W: Write>(reader: &mut R, writer: &mut W) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
    }
    Ok(())
}

fn same_canonical_path(src: &Path, dst: &Path) -> bool {
    match (fs::canonicalize(src), fs::canonicalize(dst)) {
        (Ok(a), Ok(b)) => a == b,
        _ => src == dst,
    }
}

/// Formats the current UTC time as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`) without extra crates.
fn now_rfc3339_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn migrates_copies_without_touching_source_and_second_run_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("offsave")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let src_settings = legacy.join("settings.jsonc");
        let src_secret = legacy.join("session.json");
        fs::write(&src_settings, b"// comment\n{\"a\": 1}\n").unwrap();
        fs::write(&src_secret, br#"{"token":"t"}"#).unwrap();

        let items = vec![
            MigrateItem::new("settings", &src_settings, app.settings_jsonc()),
            MigrateItem::secret("session", &src_secret, app.secrets_dir().join("session.json")),
            MigrateItem::new("missing", legacy.join("nope.json"), app.local_dir().join("nope.json")),
        ];

        let first = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(!first.already_completed);
        assert!(first.completed);
        assert_eq!(first.items[0].outcome, ItemOutcome::Copied);
        assert_eq!(first.items[1].outcome, ItemOutcome::Copied);
        assert_eq!(first.items[2].outcome, ItemOutcome::SkippedMissingSource);

        // Sources are unchanged.
        assert_eq!(fs::read(&src_settings).unwrap(), b"// comment\n{\"a\": 1}\n");
        assert_eq!(fs::read(&src_secret).unwrap(), br#"{"token":"t"}"#);
        // Secret file is owner-only on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::symlink_metadata(app.secrets_dir()).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::symlink_metadata(app.secrets_dir().join("session.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        // User edits destination, then deletes another destination; second run does NOT overwrite or resurrect.
        fs::write(app.settings_jsonc(), b"{\"user\":\"edited\"}").unwrap();
        fs::remove_file(app.secrets_dir().join("session.json")).unwrap();
        let second = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(second.already_completed);
        assert!(second.completed);
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), b"{\"user\":\"edited\"}");
        assert!(!app.secrets_dir().join("session.json").exists());
    }

    #[test]
    fn preserves_user_edit_at_destination_when_no_completion_record_exists() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("fixplor")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(app.root()).unwrap();

        let src_a = legacy.join("a.json");
        let src_b = legacy.join("b.json");
        fs::write(&src_a, b"old-a").unwrap();
        fs::write(&src_b, b"old-b").unwrap();

        // User already edited a.json at the new location with no migration-state.json.
        fs::write(app.root().join("a.json"), b"user-new-a").unwrap();
        // Simulate leftover temp file from a crashed earlier migration.
        let stale = app.root().join(format!("{MIGRATE_TEMP_PREFIX}crash.tmp"));
        fs::write(&stale, b"half-written").unwrap();

        let items = vec![
            MigrateItem::new("a", &src_a, app.root().join("a.json")),
            MigrateItem::new("b", &src_b, app.root().join("b.json")),
        ];

        let report = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(report.completed);
        assert_eq!(report.items[0].outcome, ItemOutcome::SkippedExisting);
        assert_eq!(report.items[1].outcome, ItemOutcome::Copied);
        assert_eq!(fs::read(app.root().join("a.json")).unwrap(), b"user-new-a");
        assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"old-b");
        assert_eq!(fs::read(&src_a).unwrap(), b"old-a");
        assert!(!stale.exists(), "stale migration temp should be cleaned up");
    }

    #[test]
    fn copies_corrupt_file_verbatim_without_data_loss() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let corrupt = b"\xff\xfe{not valid json at all";
        let src = legacy.join("settings.jsonc");
        fs::write(&src, corrupt).unwrap();

        let report = migrate_files(
            &app,
            "0.1.0",
            Some(&legacy),
            &[MigrateItem::new("settings", &src, app.settings_jsonc())],
        )
        .unwrap();
        assert!(report.completed);
        assert_eq!(fs::read(&src).unwrap(), corrupt);
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), corrupt);
    }

    #[test]
    fn fails_without_marking_completed_on_unwritable_destination_or_directory_source() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        // Source is a directory (unreadable as a regular file) -> fails without completing.
        let src_dir = legacy.join("is-a-dir");
        fs::create_dir_all(&src_dir).unwrap();
        let src_ok = legacy.join("ok.json");
        fs::write(&src_ok, b"ok").unwrap();

        let items = vec![
            MigrateItem::new("dir", &src_dir, app.root().join("dir.json")),
            MigrateItem::new("ok", &src_ok, app.root().join("ok.json")),
        ];
        let report = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(!report.completed);
        assert!(!is_completed(&app));
        assert!(matches!(report.items[0].outcome, ItemOutcome::Failed { .. }));
        assert_eq!(report.items[1].outcome, ItemOutcome::Copied);
        assert!(!app.root().join("dir.json").exists());

        // Destination parent is a regular file (simulates unwritable / ENOSPC-style write failure).
        let blocker = app.root().join("blocker");
        fs::write(&blocker, b"not-a-dir").unwrap();
        let bad_dst = blocker.join("child.json");
        let report2 = migrate_files(
            &app,
            "0.1.0",
            Some(&legacy),
            &[MigrateItem::new("blocked", &src_ok, &bad_dst)],
        )
        .unwrap();
        assert!(!report2.completed);
        assert!(!is_completed(&app));
        assert!(matches!(report2.items[0].outcome, ItemOutcome::Failed { .. }));
        assert_eq!(fs::read(&src_ok).unwrap(), b"ok");
    }

    #[cfg(unix)]
    #[test]
    fn handles_symlinks_without_modifying_targets_or_overwriting_destination_links() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles");
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&dotfiles).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        // Source symlink pointing to a dotfiles repo file -> copied as regular file; target untouched.
        let dot_src = dotfiles.join("settings.jsonc");
        fs::write(&dot_src, b"{\"from\":\"dotfiles\"}").unwrap();
        let link_src = legacy.join("settings.jsonc");
        std::os::unix::fs::symlink(&dot_src, &link_src).unwrap();

        // Destination symlink (valid) -> untouched (SkippedExisting).
        let dot_dst = dotfiles.join("existing.json");
        fs::write(&dot_dst, b"{\"from\":\"new-dotfiles\"}").unwrap();
        fs::create_dir_all(app.root()).unwrap();
        let link_dst = app.root().join("existing.json");
        std::os::unix::fs::symlink(&dot_dst, &link_dst).unwrap();
        let src_existing = legacy.join("existing.json");
        fs::write(&src_existing, b"old-existing").unwrap();

        // Destination dangling symlink -> untouched (SkippedExisting).
        let dangling_dst = app.root().join("dangling.json");
        std::os::unix::fs::symlink(dotfiles.join("missing-target"), &dangling_dst).unwrap();
        let src_dangling = legacy.join("dangling.json");
        fs::write(&src_dangling, b"old-dangling").unwrap();

        let items = vec![
            MigrateItem::new("settings", &link_src, app.settings_jsonc()),
            MigrateItem::new("existing", &src_existing, &link_dst),
            MigrateItem::new("dangling", &src_dangling, &dangling_dst),
        ];

        let report = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(report.completed);
        assert_eq!(report.items[0].outcome, ItemOutcome::Copied);
        assert!(report.items[0].from_symlink);
        assert!(!fs::symlink_metadata(app.settings_jsonc()).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), b"{\"from\":\"dotfiles\"}");
        assert!(fs::symlink_metadata(&link_src).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&dot_src).unwrap(), b"{\"from\":\"dotfiles\"}");

        assert_eq!(report.items[1].outcome, ItemOutcome::SkippedExisting);
        assert_eq!(fs::read(&dot_dst).unwrap(), b"{\"from\":\"new-dotfiles\"}");
        assert_eq!(report.items[2].outcome, ItemOutcome::SkippedExisting);
        assert!(fs::symlink_metadata(&dangling_dst).unwrap().file_type().is_symlink());

        // Broken source symlink fails loudly without marking a fresh migration complete.
        let app2 = AppPaths::from_root(dir.path().join("new").join("app2")).unwrap();
        let broken_src = legacy.join("broken.json");
        std::os::unix::fs::symlink(dotfiles.join("does-not-exist"), &broken_src).unwrap();
        let broken_report = migrate_files(
            &app2,
            "0.1.0",
            Some(&legacy),
            &[MigrateItem::new("broken", &broken_src, app2.settings_jsonc())],
        )
        .unwrap();
        assert!(!broken_report.completed);
        assert!(!is_completed(&app2));
        assert!(matches!(broken_report.items[0].outcome, ItemOutcome::Failed { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_source_permission_denied_fails_without_completing() {
        use std::os::unix::fs::PermissionsExt;
        // Skip when running as root (root bypasses chmod 000).
        let probe = tempfile::tempdir().unwrap();
        let test_file = probe.path().join("probe");
        fs::write(&test_file, b"x").unwrap();
        fs::set_permissions(&test_file, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&test_file).is_ok() {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        let src = legacy.join("secret.json");
        fs::write(&src, b"top-secret").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o000)).unwrap();

        let report = migrate_files(
            &app,
            "0.1.0",
            Some(&legacy),
            &[MigrateItem::secret("secret", &src, app.secrets_dir().join("secret.json"))],
        )
        .unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!report.completed);
        assert!(!is_completed(&app));
        assert!(matches!(report.items[0].outcome, ItemOutcome::Failed { .. }));
        assert!(!app.secrets_dir().join("secret.json").exists());
    }

    #[test]
    fn concurrent_migrations_serialize_and_copy_once() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        let src = legacy.join("settings.jsonc");
        fs::write(&src, b"{\"concurrent\":true}").unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let b = Arc::clone(&barrier);
            let app_clone = app.clone();
            let legacy_clone = legacy.clone();
            let src_clone = src.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                migrate_files(
                    &app_clone,
                    "0.1.0",
                    Some(&legacy_clone),
                    &[MigrateItem::new("settings", src_clone, app_clone.settings_jsonc())],
                )
                .unwrap()
            }));
        }
        let r1 = handles.remove(0).join().unwrap();
        let r2 = handles.remove(0).join().unwrap();
        assert!(r1.completed && r2.completed);
        let ran_count = [!r1.already_completed, !r2.already_completed]
            .into_iter()
            .filter(|x| *x)
            .count();
        assert_eq!(ran_count, 1, "exactly one migrator should execute the copy");
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), b"{\"concurrent\":true}");
    }

    #[test]
    fn preferred_path_prefers_new_then_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let new_p = dir.path().join("new.json");
        let old_p = dir.path().join("old.json");
        assert_eq!(preferred_path(new_p.clone(), old_p.clone()), new_p);
        fs::write(&old_p, b"old").unwrap();
        assert_eq!(preferred_path(new_p.clone(), old_p.clone()), old_p);
        fs::write(&new_p, b"new").unwrap();
        assert_eq!(preferred_path(new_p.clone(), old_p.clone()), new_p);
    }

    #[test]
    fn simulated_disk_full_aborts_copy_and_leaves_no_partial_file() {
        struct FullWriter {
            remaining: usize,
        }
        impl Write for FullWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.remaining == 0 {
                    return Err(io::Error::new(io::ErrorKind::StorageFull, "no space left on device"));
                }
                let take = buf.len().min(self.remaining);
                self.remaining -= take;
                Ok(take)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let data = vec![b'x'; 4096];
        let mut writer = FullWriter { remaining: 100 };
        let err = stream_copy(&mut &data[..], &mut writer).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    }

    #[test]
    fn rfc3339_format_looks_valid() {
        let ts = now_rfc3339_utc();
        assert_eq!(ts.len(), 20, "unexpected timestamp: {ts}");
        assert!(ts.ends_with('Z'));
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[7..8], "-");
        assert_eq!(&ts[10..11], "T");
    }
}
