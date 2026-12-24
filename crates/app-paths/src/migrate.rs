//! Safe, idempotent, non-destructive migration helper for moving app data to the unified folder.
//!
//! Guarantees:
//! - **Use the legacy side until `completed`:** call [`MigrationReport::active_side`] and do NOT
//!   read from or write to the new folder unless `migrate_files` returned `Ok` with `completed == true`.
//! - **Per-item tracking:** once an item `id` is recorded as `copied` or `skipped_existing`, it is
//!   never copied again even if deleted later or if a later app version adds new items.
//! - **All-or-nothing per run:** if any item fails or conflicts in a run, every file newly copied
//!   during that run is rolled back so the legacy side stays the single source of truth.
//! - **Conflict detection:** if an item previously failed and a destination file now exists, it
//!   reports [`ItemOutcome::Conflict`] and never marks the migration completed.
//! - **Unreachable roots fail loudly:** broken ancestor symlinks and missing drives/UNC roots
//!   report [`ItemOutcome::Failed`] instead of silently completing as missing sources.
//! - **State safety:** only `NotFound` means "not run yet"; unreadable or corrupt
//!   `migration-state.json` returns `Err` without copying anything. A newer `schemaVersion` is
//!   left untouched and treated as completed.
//! - Original (source) files are never modified or deleted.

use std::collections::{HashMap, HashSet};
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

/// Which side the app should use after running [`migrate_files`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveSide {
    /// Migration is complete for all requested items; use the new unified folder.
    New,
    /// Migration is incomplete (or conflicted); continue using legacy paths and do not write to new.
    Legacy,
}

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
    /// Legacy source file did not exist (and its root/ancestors were reachable).
    SkippedMissingSource,
    /// File was copied during this run, then removed because another item failed or conflicted.
    RolledBack,
    /// Item previously failed and a destination now exists; manual check required (never completes).
    Conflict { message: String },
    /// Source could not be read, root was unreachable, source changed during copy, or write failed.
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
    /// True when all requested items were already recorded as completed (or a newer schema exists).
    pub already_completed: bool,
    /// True when every requested item succeeded or was safely skipped (`migration-state.json` is `completed`).
    pub completed: bool,
    /// Per-item outcomes from this run (empty when `already_completed` is true).
    pub items: Vec<ItemReport>,
}

impl MigrationReport {
    /// Returns the single side the app should use based on this migration result.
    pub fn active_side(&self) -> ActiveSide {
        if self.completed {
            ActiveSide::New
        } else {
            ActiveSide::Legacy
        }
    }
}

/// Returns true when `local/migration-state.json` is readable and reports `status == "completed"`
/// for the current or a newer schema version.
///
/// Note: when adding new items in a later app version, call [`migrate_files`] directly instead of
/// guarding it with `is_completed`, because `migrate_files` tracks completion per item `id`.
pub fn is_completed(app: &AppPaths) -> bool {
    matches!(
        read_state(&app.migration_state_json()),
        Ok(Some(s)) if s.schema_version >= MIGRATION_SCHEMA_VERSION && s.status == STATUS_COMPLETED
    )
}

/// Runs an idempotent, locked, non-destructive migration of `items`.
///
/// - Until this returns `Ok` with `report.completed == true` (`ActiveSide::New`), the caller must
///   keep using the legacy paths and must not write defaults to the new folder.
/// - Acquires `app.migration_lock()` before reading `app.migration_state_json()`.
/// - Returns `Err` without copying anything if `migration-state.json` exists but cannot be read
///   or parsed.
/// - If any item fails or conflicts, all copies created during this run are rolled back and
///   `migration-state.json` is recorded as `incomplete`.
pub fn migrate_files(
    app: &AppPaths,
    app_version: &str,
    source_root: Option<&Path>,
    items: &[MigrateItem],
) -> io::Result<MigrationReport> {
    migrate_files_inner(app, app_version, source_root, items, &mut |_| Ok(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum Step<'a> {
    BeforeItem(&'a str),
    AfterOpenSource(&'a str),
    AfterStreamCopy(&'a str),
    AfterSyncTemp(&'a str),
    AfterPersist(&'a str),
    BeforeRollback(&'a str),
    AfterRollback(&'a str),
    BeforeWriteState,
    AfterWriteState,
}

fn is_settled(outcome: &ItemOutcome) -> bool {
    matches!(outcome, ItemOutcome::Copied | ItemOutcome::SkippedExisting)
}

fn is_done_when_completed(outcome: &ItemOutcome) -> bool {
    matches!(
        outcome,
        ItemOutcome::Copied | ItemOutcome::SkippedExisting | ItemOutcome::SkippedMissingSource
    )
}

fn migrate_files_inner(
    app: &AppPaths,
    app_version: &str,
    source_root: Option<&Path>,
    items: &[MigrateItem],
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<MigrationReport> {
    let _lock = FileLock::acquire(&app.migration_lock())?;
    let prev_state = read_state(&app.migration_state_json())?;

    if prev_state
        .as_ref()
        .is_some_and(|s| s.schema_version > MIGRATION_SCHEMA_VERSION)
    {
        return Ok(MigrationReport {
            already_completed: true,
            completed: true,
            items: Vec::new(),
        });
    }

    let prev_completed = prev_state
        .as_ref()
        .is_some_and(|s| s.status == STATUS_COMPLETED);
    let prev_by_id: HashMap<&str, &ItemReport> = prev_state
        .as_ref()
        .map(|s| s.items.iter().map(|r| (r.id.as_str(), r)).collect())
        .unwrap_or_default();

    if prev_completed
        && !items.is_empty()
        && items.iter().all(|item| {
            prev_by_id
                .get(item.id.as_str())
                .is_some_and(|r| is_done_when_completed(&r.outcome))
        })
    {
        return Ok(MigrationReport {
            already_completed: true,
            completed: true,
            items: Vec::new(),
        });
    }

    let mut reports = Vec::with_capacity(items.len());
    let mut created_this_run: Vec<(usize, PathBuf)> = Vec::new();
    let mut failed_dsts: HashSet<String> = HashSet::new();
    let mut cleaned_dirs = Vec::<PathBuf>::new();
    let mut any_failed = false;

    for item in items {
        hook(Step::BeforeItem(&item.id))?;

        if let Some(prev) = prev_by_id.get(item.id.as_str()) {
            // Once settled (copied or skipped_existing), never resurrect from legacy even if deleted.
            if is_settled(&prev.outcome)
                || (prev_completed && matches!(prev.outcome, ItemOutcome::SkippedMissingSource))
            {
                reports.push((*prev).clone());
                continue;
            }
        }

        let key = dst_key(&item.dst);
        if failed_dsts.contains(&key) {
            any_failed = true;
            reports.push(ItemReport {
                id: item.id.clone(),
                src: item.src.display().to_string(),
                dst: item.dst.display().to_string(),
                outcome: ItemOutcome::Failed {
                    message: "skipped because an earlier item for the same destination failed"
                        .to_owned(),
                },
                from_symlink: false,
            });
            continue;
        }

        // Under migration.lock no other migrator is active, so leftover migration temps are stale.
        if let Ok(dst_parent) = parent_dir(&item.dst) {
            if !cleaned_dirs.iter().any(|d| d == dst_parent) {
                let _ = cleanup_temps_with_prefix(dst_parent, MIGRATE_TEMP_PREFIX, Duration::ZERO);
                cleaned_dirs.push(dst_parent.to_path_buf());
            }
        }

        let prev_failed = prev_by_id.get(item.id.as_str()).is_some_and(|p| {
            matches!(
                p.outcome,
                ItemOutcome::Failed { .. } | ItemOutcome::Conflict { .. }
            )
        });

        let mut from_symlink = false;
        let outcome = copy_item_inner(item, source_root, prev_failed, &mut from_symlink, hook)?;
        let report = ItemReport {
            id: item.id.clone(),
            src: item.src.display().to_string(),
            dst: item.dst.display().to_string(),
            outcome,
            from_symlink,
        };
        match &report.outcome {
            ItemOutcome::Copied => {
                created_this_run.push((reports.len(), item.dst.clone()));
            }
            ItemOutcome::Failed { .. } | ItemOutcome::Conflict { .. } => {
                any_failed = true;
                failed_dsts.insert(key);
            }
            _ => {}
        }
        reports.push(report);
    }

    if any_failed {
        for (idx, dst) in created_this_run {
            hook(Step::BeforeRollback(&reports[idx].id))?;
            match fs::remove_file(&dst) {
                Ok(()) => {
                    reports[idx].outcome = ItemOutcome::RolledBack;
                    if let Ok(parent) = parent_dir(&dst) {
                        let _ = sync_parent_dir(parent);
                    }
                    hook(Step::AfterRollback(&reports[idx].id))?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    reports[idx].outcome = ItemOutcome::RolledBack;
                    hook(Step::AfterRollback(&reports[idx].id))?;
                }
                Err(e) => {
                    reports[idx].outcome = ItemOutcome::Failed {
                        message: format!("rollback failed: {e}"),
                    };
                }
            }
        }
    }

    // Preserve previously recorded items not present in this call so settled records are never lost.
    let current_ids: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let mut state_items: Vec<ItemReport> = prev_state
        .map(|s| {
            s.items
                .into_iter()
                .filter(|r| !current_ids.contains(r.id.as_str()))
                .collect()
        })
        .unwrap_or_default();
    state_items.extend(reports.clone());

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
        items: state_items,
    };
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    hook(Step::BeforeWriteState)?;
    crate::fs::atomic_write(&app.migration_state_json(), &bytes)?;
    hook(Step::AfterWriteState)?;

    Ok(MigrationReport {
        already_completed: false,
        completed,
        items: reports,
    })
}

fn read_state(path: &Path) -> io::Result<Option<MigrationState>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let state = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid migration state: {e}")))?;
    Ok(Some(state))
}

fn dst_key(path: &Path) -> String {
    let s = path.display().to_string();
    if cfg!(windows) {
        s.replace('/', "\\").to_ascii_lowercase()
    } else {
        s
    }
}

/// Checks whether a `NotFound` source is genuinely missing vs unreachable (e.g. broken ancestor
/// symlink to an unmounted disk, non-directory parent, or disconnected Windows drive/UNC root).
fn check_missing_source_reachability(src: &Path, source_root: Option<&Path>) -> io::Result<()> {
    if let Some(root) = source_root {
        check_path_reachability(root)?;
    }
    check_path_reachability(src)
}

fn check_path_reachability(path: &Path) -> io::Result<()> {
    for anc in path.ancestors() {
        match fs::symlink_metadata(anc) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target_meta = fs::metadata(anc).map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!(
                            "source ancestor is a broken or unreachable symlink {}: {e}",
                            anc.display()
                        ),
                    )
                })?;
                if !target_meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("source ancestor symlink is not a directory: {}", anc.display()),
                    ));
                }
                return Ok(());
            }
            Ok(meta) if meta.is_dir() => return Ok(()),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("source ancestor is not a directory: {}", anc.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if anc.parent().is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("source root or drive is not reachable: {}", anc.display()),
                    ));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("source path is not reachable: {}", path.display()),
    ))
}

fn copy_item_inner(
    item: &MigrateItem,
    source_root: Option<&Path>,
    prev_failed: bool,
    from_symlink: &mut bool,
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<ItemOutcome> {
    match copy_item_fallible(item, source_root, prev_failed, from_symlink, hook) {
        Ok(outcome) => Ok(outcome),
        Err(err) => {
            if err.kind() == io::ErrorKind::Other && err.to_string().starts_with(HOOK_ABORT_PREFIX) {
                return Err(err);
            }
            Ok(ItemOutcome::Failed {
                message: err.to_string(),
            })
        }
    }
}

const HOOK_ABORT_PREFIX: &str = "injected-crash:";

fn copy_item_fallible(
    item: &MigrateItem,
    source_root: Option<&Path>,
    prev_failed: bool,
    from_symlink: &mut bool,
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<ItemOutcome> {
    // 1. Never overwrite an existing destination (including a dangling symlink).
    match fs::symlink_metadata(&item.dst) {
        Ok(_) => {
            if prev_failed {
                return Ok(ItemOutcome::Conflict {
                    message: format!(
                        "destination appeared after a previous failure: {}",
                        item.dst.display()
                    ),
                });
            }
            return Ok(ItemOutcome::SkippedExisting);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    // 2. Inspect source without following symlinks first.
    let src_lmeta = match fs::symlink_metadata(&item.src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            check_missing_source_reachability(&item.src, source_root)?;
            return Ok(ItemOutcome::SkippedMissingSource);
        }
        Err(e) => return Err(e),
    };

    let target_meta = if src_lmeta.file_type().is_symlink() {
        *from_symlink = true;
        // Follow to verify the target exists and is a regular file (dangling symlinks fail loudly).
        let meta = fs::metadata(&item.src)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink source does not point to a regular file",
            ));
        }
        meta
    } else if !src_lmeta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path is not a regular file",
        ));
    } else {
        src_lmeta
    };

    let before_len = target_meta.len();
    let before_mtime = target_meta.modified().ok();

    // 3. Open source for reading before creating destination directories/temps.
    let mut reader = File::open(&item.src)?;
    hook(Step::AfterOpenSource(&item.id))?;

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
            target_meta.permissions().mode() & 0o666
        }
        #[cfg(not(unix))]
        {
            0o600
        }
    };

    // 4. Stream into a temp file in the destination's directory, verify source stability, fsync,
    //    and persist without clobbering.
    let mut temp = create_temp_file(dst_parent, MIGRATE_TEMP_PREFIX, unix_mode)?;
    stream_copy(&mut reader, &mut temp)?;
    hook(Step::AfterStreamCopy(&item.id))?;

    let after_meta = fs::metadata(&item.src)?;
    if after_meta.len() != before_len || after_meta.modified().ok() != before_mtime {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "source file changed while copying",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(unix_mode))?;
    }
    temp.as_file().sync_all()?;
    hook(Step::AfterSyncTemp(&item.id))?;

    match temp.persist_noclobber(&item.dst) {
        Ok(_) => {
            sync_parent_dir(dst_parent)?;
            hook(Step::AfterPersist(&item.id))?;
            Ok(ItemOutcome::Copied)
        }
        Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
            if prev_failed {
                Ok(ItemOutcome::Conflict {
                    message: format!(
                        "destination appeared after a previous failure: {}",
                        item.dst.display()
                    ),
                })
            } else {
                Ok(ItemOutcome::SkippedExisting)
            }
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
        assert_eq!(first.active_side(), ActiveSide::New);
        assert_eq!(first.items[0].outcome, ItemOutcome::Copied);
        assert_eq!(first.items[1].outcome, ItemOutcome::Copied);
        assert_eq!(first.items[2].outcome, ItemOutcome::SkippedMissingSource);

        assert_eq!(fs::read(&src_settings).unwrap(), b"// comment\n{\"a\": 1}\n");
        assert_eq!(fs::read(&src_secret).unwrap(), br#"{"token":"t"}"#);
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
        assert_eq!(second.active_side(), ActiveSide::New);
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

        fs::write(app.root().join("a.json"), b"user-new-a").unwrap();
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
    fn rolls_back_new_copies_on_failure_and_keeps_settled_deletions_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(app.root()).unwrap();

        let src_existing = legacy.join("existing.json");
        let src_ok = legacy.join("ok.json");
        let src_dir = legacy.join("is-a-dir");
        fs::write(&src_existing, b"old-existing").unwrap();
        fs::write(&src_ok, b"ok").unwrap();
        fs::create_dir_all(&src_dir).unwrap();
        // Pre-existing user file at destination -> settled as SkippedExisting (not rolled back).
        fs::write(app.root().join("existing.json"), b"user-existing").unwrap();

        let items = vec![
            MigrateItem::new("existing", &src_existing, app.root().join("existing.json")),
            MigrateItem::new("ok", &src_ok, app.root().join("ok.json")),
            MigrateItem::new("dir", &src_dir, app.root().join("dir.json")),
        ];
        let report1 = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(!report1.completed);
        assert_eq!(report1.active_side(), ActiveSide::Legacy);
        assert!(!is_completed(&app));
        assert_eq!(report1.items[0].outcome, ItemOutcome::SkippedExisting);
        assert_eq!(report1.items[1].outcome, ItemOutcome::RolledBack);
        assert!(matches!(report1.items[2].outcome, ItemOutcome::Failed { .. }));
        // M2: newly copied ok.json was rolled back so legacy remains the single source of truth.
        assert!(!app.root().join("ok.json").exists());
        assert!(!app.root().join("dir.json").exists());
        assert_eq!(fs::read(app.root().join("existing.json")).unwrap(), b"user-existing");

        // M1 (Review test #1): user deletes the settled destination while another item still fails.
        fs::remove_file(app.root().join("existing.json")).unwrap();
        let report2 = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(!report2.completed);
        assert_eq!(report2.items[0].outcome, ItemOutcome::SkippedExisting);
        assert!(!app.root().join("existing.json").exists(), "settled deletion must not resurrect");
    }

    #[test]
    fn failure_followed_by_destination_creation_reports_conflict_and_never_completes() {
        // Review test #2.
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let src_ok = legacy.join("ok.json");
        let src_bad = legacy.join("bad.json");
        fs::write(&src_ok, b"ok").unwrap();
        fs::create_dir_all(&src_bad).unwrap();

        let items = vec![
            MigrateItem::new("ok", &src_ok, app.root().join("ok.json")),
            MigrateItem::new("bad", &src_bad, app.root().join("bad.json")),
        ];
        let r1 = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(!r1.completed);
        assert!(!app.root().join("ok.json").exists());

        // Fix source, but something already wrote defaults/edits to bad.json at the new path.
        fs::remove_dir(&src_bad).unwrap();
        fs::write(&src_bad, b"legacy-bad").unwrap();
        fs::create_dir_all(app.root()).unwrap();
        fs::write(app.root().join("bad.json"), b"app-default-bad").unwrap();

        let r2 = migrate_files(&app, "0.1.0", Some(&legacy), &items).unwrap();
        assert!(!r2.completed);
        assert_eq!(r2.active_side(), ActiveSide::Legacy);
        assert!(!is_completed(&app));
        assert_eq!(r2.items[0].outcome, ItemOutcome::RolledBack);
        assert!(matches!(r2.items[1].outcome, ItemOutcome::Conflict { .. }));
        assert!(!app.root().join("ok.json").exists());
        assert_eq!(fs::read(app.root().join("bad.json")).unwrap(), b"app-default-bad");
    }

    #[test]
    fn adding_new_item_after_completion_migrates_only_the_new_item() {
        // Review test #3.
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let src_a = legacy.join("a.json");
        let src_b = legacy.join("b.json");
        fs::write(&src_a, b"old-a").unwrap();
        fs::write(&src_b, b"old-b").unwrap();

        let first = migrate_files(
            &app,
            "1.0.0",
            Some(&legacy),
            &[MigrateItem::new("a", &src_a, app.root().join("a.json"))],
        )
        .unwrap();
        assert!(first.completed);
        assert_eq!(fs::read(app.root().join("a.json")).unwrap(), b"old-a");

        // User deletes a.json after completion, then upgrades to 1.1.0 which adds item b.
        fs::remove_file(app.root().join("a.json")).unwrap();
        let second = migrate_files(
            &app,
            "1.1.0",
            Some(&legacy),
            &[
                MigrateItem::new("a", &src_a, app.root().join("a.json")),
                MigrateItem::new("b", &src_b, app.root().join("b.json")),
            ],
        )
        .unwrap();
        assert!(!second.already_completed);
        assert!(second.completed);
        assert!(!app.root().join("a.json").exists(), "old settled item must not resurrect");
        assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"old-b");
        assert_eq!(second.items[1].outcome, ItemOutcome::Copied);

        // Next launch with both items is a no-op.
        let third = migrate_files(
            &app,
            "1.1.0",
            Some(&legacy),
            &[
                MigrateItem::new("a", &src_a, app.root().join("a.json")),
                MigrateItem::new("b", &src_b, app.root().join("b.json")),
            ],
        )
        .unwrap();
        assert!(third.already_completed);
        assert!(third.completed);
    }

    #[test]
    fn corrupt_state_and_newer_schema_are_handled_safely() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(app.local_dir()).unwrap();

        let src = legacy.join("settings.jsonc");
        fs::write(&src, b"{\"a\":1}").unwrap();
        let items = vec![MigrateItem::new("settings", &src, app.settings_jsonc())];

        // Corrupt state -> Err, copies nothing.
        fs::write(app.migration_state_json(), b"{corrupt").unwrap();
        assert!(migrate_files(&app, "1.0.0", Some(&legacy), &items).is_err());
        assert!(!app.settings_jsonc().exists());

        // Newer schemaVersion -> treated as completed, state file left untouched.
        let future_state = serde_json::json!({
            "schemaVersion": MIGRATION_SCHEMA_VERSION + 1,
            "status": "completed",
            "appVersion": "9.9.9",
            "updatedAt": "2030-01-01T00:00:00Z",
            "items": []
        });
        let future_bytes = serde_json::to_vec(&future_state).unwrap();
        fs::write(app.migration_state_json(), &future_bytes).unwrap();
        let report = migrate_files(&app, "1.0.0", Some(&legacy), &items).unwrap();
        assert!(report.already_completed);
        assert!(report.completed);
        assert!(!app.settings_jsonc().exists());
        assert_eq!(fs::read(app.migration_state_json()).unwrap(), future_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn broken_source_root_symlink_fails_instead_of_completing() {
        // Review test #4.
        let dir = tempfile::tempdir().unwrap();
        let unmounted = dir.path().join("unmounted-disk");
        let legacy_link = dir.path().join("legacy");
        std::os::unix::fs::symlink(&unmounted, &legacy_link).unwrap();

        let app = AppPaths::from_root(dir.path().join("new").join("kakiume")).unwrap();
        let report = migrate_files(
            &app,
            "0.1.0",
            Some(&legacy_link),
            &[MigrateItem::new(
                "settings",
                legacy_link.join("settings.jsonc"),
                app.settings_jsonc(),
            )],
        )
        .unwrap();
        assert!(!report.completed);
        assert_eq!(report.active_side(), ActiveSide::Legacy);
        assert!(!is_completed(&app));
        assert!(matches!(report.items[0].outcome, ItemOutcome::Failed { .. }));
    }

    #[cfg(windows)]
    #[test]
    fn missing_windows_drive_fails_instead_of_completing() {
        let missing_drive = ('D'..='Z')
            .rev()
            .map(|c| PathBuf::from(format!(r"{c}:\")))
            .find(|p| fs::symlink_metadata(p).is_err());
        let Some(drive) = missing_drive else {
            return;
        };
        let legacy = drive.join("old-app");
        let dir = tempfile::tempdir().unwrap();
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        let report = migrate_files(
            &app,
            "0.1.0",
            Some(&legacy),
            &[MigrateItem::new("settings", legacy.join("settings.jsonc"), app.settings_jsonc())],
        )
        .unwrap();
        assert!(!report.completed);
        assert!(!is_completed(&app));
        assert!(matches!(report.items[0].outcome, ItemOutcome::Failed { .. }));
    }

    #[test]
    fn duplicate_destination_does_not_fall_back_to_older_source_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("widfull")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let newer_bad = legacy.join("widfull-config.json");
        let older_good = legacy.join("fullwid-config.json");
        fs::create_dir_all(&newer_bad).unwrap();
        fs::write(&older_good, b"older").unwrap();

        let report = migrate_files(
            &app,
            "0.1.0",
            Some(&legacy),
            &[
                MigrateItem::new("widfull-config", &newer_bad, app.settings_jsonc()),
                MigrateItem::new("fullwid-config", &older_good, app.settings_jsonc()),
            ],
        )
        .unwrap();
        assert!(!report.completed);
        assert!(matches!(report.items[0].outcome, ItemOutcome::Failed { .. }));
        assert!(matches!(report.items[1].outcome, ItemOutcome::Failed { .. }));
        assert!(!app.settings_jsonc().exists());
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
    fn crash_at_every_step_never_loses_source_data_and_recovers_cleanly() {
        // First measure total hook calls on a clean run (including rollback path with a failing item).
        let setup = |root: &Path| {
            let legacy = root.join("legacy");
            let app = AppPaths::from_root(root.join("new").join("app")).unwrap();
            fs::create_dir_all(&legacy).unwrap();
            let a = legacy.join("a.json");
            let b = legacy.join("b.json");
            fs::write(&a, b"data-a").unwrap();
            fs::write(&b, b"data-b").unwrap();
            let items = vec![
                MigrateItem::new("a", &a, app.root().join("a.json")),
                MigrateItem::new("b", &b, app.root().join("b.json")),
            ];
            (legacy, app, items)
        };

        let probe = tempfile::tempdir().unwrap();
        let (legacy, app, items) = setup(probe.path());
        let mut total_steps = 0usize;
        migrate_files_inner(&app, "1.0.0", Some(&legacy), &items, &mut |_| {
            total_steps += 1;
            Ok(())
        })
        .unwrap();
        assert!(total_steps >= 6);

        for fail_at in 0..total_steps {
            let dir = tempfile::tempdir().unwrap();
            let (legacy, app, items) = setup(dir.path());
            let mut step = 0usize;
            let res = migrate_files_inner(&app, "1.0.0", Some(&legacy), &items, &mut |_| {
                let current = step;
                step += 1;
                if current == fail_at {
                    return Err(io::Error::other(format!("{HOOK_ABORT_PREFIX}{fail_at}")));
                }
                Ok(())
            });
            assert!(res.is_err(), "step {fail_at} should have failed");
            // Source files are always intact.
            assert_eq!(fs::read(legacy.join("a.json")).unwrap(), b"data-a");
            assert_eq!(fs::read(legacy.join("b.json")).unwrap(), b"data-b");

            // Re-running without failure always finishes with complete, intact data.
            let recovered = migrate_files(&app, "1.0.0", Some(&legacy), &items).unwrap();
            assert!(recovered.completed, "recovery failed after crash at step {fail_at}");
            assert_eq!(fs::read(app.root().join("a.json")).unwrap(), b"data-a");
            assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"data-b");
        }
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

        let dot_src = dotfiles.join("settings.jsonc");
        fs::write(&dot_src, b"{\"from\":\"dotfiles\"}").unwrap();
        let link_src = legacy.join("settings.jsonc");
        std::os::unix::fs::symlink(&dot_src, &link_src).unwrap();

        let dot_dst = dotfiles.join("existing.json");
        fs::write(&dot_dst, b"{\"from\":\"new-dotfiles\"}").unwrap();
        fs::create_dir_all(app.root()).unwrap();
        let link_dst = app.root().join("existing.json");
        std::os::unix::fs::symlink(&dot_dst, &link_dst).unwrap();
        let src_existing = legacy.join("existing.json");
        fs::write(&src_existing, b"old-existing").unwrap();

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
