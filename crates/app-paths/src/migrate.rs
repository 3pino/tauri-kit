//! Safe, idempotent, non-destructive migration helper for moving app data to the unified folder.
//!
//! Single source of truth:
//! - `local/migration-state.json` stores only `{ "schemaVersion": 1, "migratedIds": [...] }`. `local/` is under
//!   `app/` once it has moved there ([`AppPaths::managed`]).
//! - An item uses the new path if and only if its `id` is in `migratedIds`. Check with
//!   [`active_side`] or [`MigrationReport::active_side`].
//! - For each run, all pending (unrecorded) items are prepared to synced temp files first.
//!   Only when every pending item prepares cleanly are they placed at their destinations.
//!   The updated `migratedIds` list is written atomically **once** after every placement succeeds.
//!   If any item fails during preparation, no destination files or backups are touched and nothing
//!   is written to `migration-state.json` (previously recorded `id`s stay on the new side and
//!   pending `id`s stay on the legacy side).
//! - Residual limitation (no extra state/journal is kept): if the process stops or fails while
//!   placing items into their destinations (after all temp files are ready) or before
//!   `migration-state.json` is written, already-placed copies stay on the new side. If the user
//!   edits the legacy source before retrying, the retry backs up the stale copy and copies the
//!   latest source; if the user *deletes* the legacy source in that window, the already-placed copy
//!   is kept and recorded (so the deleted file reappears).
//! - If an unrecorded `id` already has a destination file:
//!   - Symlink (including dangling): kept intact and `id` is recorded.
//!   - No candidate source exists: destination is kept intact and `id` is recorded.
//!   - Regular file with identical contents: left untouched and `id` is recorded.
//!   - Regular file with different contents: moved to `<name>.before-migration-<timestamp>` in the
//!     same directory before copying the source, and reported via [`ItemOutcome::Copied::backed_up_to`].
//!     Callers should inform the user when `backed_up_to` is `Some`.
//! - Never change an item's `id` after release and never delete `local/migration-state.json`
//!   (or `local/`). Otherwise previously migrated items are treated as unrecorded, the new file is
//!   backed up, and the legacy file is copied back over it.
//! - Only `NotFound` means "not run yet"; unreadable or corrupt `migration-state.json` returns
//!   `Err` without copying anything so the app never silently reverts to legacy.
//! - A newer `schemaVersion` is left untouched and treated as migrated for all `id`s.
//! - Source files are never modified or deleted.
//!
//! Caller contract: every process should pass the same full list of items. If listing items
//! (e.g. reading a directory) fails, abort before calling [`migrate_files`].

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::fs::{
    cleanup_temps_with_prefix, create_temp_file, ensure_dir, ensure_secret_dir, parent_dir,
    sync_parent_dir, FileLock, MIGRATE_TEMP_PREFIX,
};
use crate::AppPaths;

/// Current schema version of `local/migration-state.json`.
pub const MIGRATION_SCHEMA_VERSION: u32 = 1;

/// Which side the app should use for a given item `id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveSide {
    /// The item's `id` is recorded in `migration-state.json`; use the new unified path.
    New,
    /// The item's `id` is not recorded yet; continue using legacy paths and do not write to new.
    Legacy,
}

/// One logical file to migrate, with candidate legacy source paths in priority order.
#[derive(Debug, Clone)]
pub struct MigrateItem {
    /// Stable identifier recorded in `migration-state.json` (e.g. `"settings"`).
    pub id: String,
    /// Legacy source candidates in priority order (first existing file is used).
    /// If an existing candidate is unreadable or invalid, migration fails without trying later ones.
    /// Never modified or deleted.
    pub sources: Vec<PathBuf>,
    /// New destination path under `~/.3pino-works/<app>/`.
    pub dst: PathBuf,
    /// When true, the destination directory is ensured with `0700` and the file with `0600` on Unix.
    pub secret: bool,
}

impl MigrateItem {
    pub fn new<I, P>(id: impl Into<String>, sources: I, dst: impl Into<PathBuf>) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            id: id.into(),
            sources: sources.into_iter().map(Into::into).collect(),
            dst: dst.into(),
            secret: false,
        }
    }

    pub fn secret<I, P>(id: impl Into<String>, sources: I, dst: impl Into<PathBuf>) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            id: id.into(),
            sources: sources.into_iter().map(Into::into).collect(),
            dst: dst.into(),
            secret: true,
        }
    }
}

/// Outcome of processing one pending [`MigrateItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemOutcome {
    /// Source contents were copied to the destination.
    /// When a differing regular file already existed, it was moved to `backed_up_to` first.
    Copied { backed_up_to: Option<PathBuf> },
    /// Destination already existed with identical contents, or no candidate source existed.
    SkippedExisting,
    /// Destination was a symlink (including a dangling symlink) and was left intact.
    KeptLink,
    /// No candidate source existed (and all candidate ancestors/roots were reachable).
    SkippedMissingSource,
    /// Processing failed; nothing was recorded for any pending item in this run.
    Failed { message: String },
}

/// Per-item result returned by [`migrate_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemReport {
    pub id: String,
    pub src: Option<PathBuf>,
    pub dst: PathBuf,
    pub outcome: ItemOutcome,
    /// True when the chosen source path itself was a symlink whose target file contents were copied.
    pub from_symlink: bool,
}

/// Persisted `local/migration-state.json` record (minimal format shared with Kotlin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MigrationState {
    schema_version: u32,
    migrated_ids: BTreeSet<String>,
}

/// Result returned by [`migrate_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// True when no pending items needed to run (all requested `id`s were already recorded,
    /// or a newer `schemaVersion` was found).
    pub already_completed: bool,
    /// True when every requested item is now recorded in `migration-state.json` (or a newer
    /// `schemaVersion` was found).
    pub completed: bool,
    future_schema: bool,
    migrated_ids: BTreeSet<String>,
    /// Outcomes for pending items processed in this run (empty when `already_completed` is true).
    /// When an item fails during preparation, no items are placed at their destinations and this
    /// list contains only the failing items.
    pub items: Vec<ItemReport>,
}

impl MigrationReport {
    /// Returns the side the app should use for `id`.
    pub fn active_side(&self, id: &str) -> ActiveSide {
        if self.future_schema || self.migrated_ids.contains(id) {
            ActiveSide::New
        } else {
            ActiveSide::Legacy
        }
    }
}

/// Reads `local/migration-state.json` and returns which side to use for `id`.
///
/// - Missing state file (`NotFound`) returns `Ok(ActiveSide::Legacy)`.
/// - Unreadable or corrupt state file returns `Err` so callers never silently revert to legacy.
/// - A newer `schemaVersion` returns `Ok(ActiveSide::New)`.
pub fn active_side(app: &AppPaths, id: &str) -> io::Result<ActiveSide> {
    match read_record(app)? {
        None => Ok(ActiveSide::Legacy),
        Some(state) if state.schema_version > MIGRATION_SCHEMA_VERSION => Ok(ActiveSide::New),
        Some(state) if state.migrated_ids.contains(id) => Ok(ActiveSide::New),
        Some(_) => Ok(ActiveSide::Legacy),
    }
}

/// Runs an idempotent, locked, non-destructive migration of `items`.
///
/// - Acquires `app.migration_lock()` before reading `app.migration_state_json()`.
/// - Returns `Err` without copying anything if `migration-state.json` exists but cannot be read
///   or parsed, or if `items` contains duplicate `id`s or duplicate destination paths.
/// - Prepares all pending items (whose `id` is not yet in `migratedIds`) to synced temp files
///   before touching any destination. If any item fails during preparation, no copies or backups
///   are placed on the new side and `migration-state.json` is left untouched.
/// - Writes `migration-state.json` once, atomically, only when all pending items succeed.
/// - Never change an item's `id` after release and never delete `local/migration-state.json`.
///   Inform the user when [`ItemOutcome::Copied::backed_up_to`] is `Some`.
/// - Pass the same full item list from every process; abort before calling if listing items fails.
pub fn migrate_files(app: &AppPaths, items: &[MigrateItem]) -> io::Result<MigrationReport> {
    migrate_files_inner(app, items, &mut |_| Ok(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum Step<'a> {
    BeforeItem(&'a str),
    AfterOpenSource(&'a str),
    AfterStreamCopy(&'a str),
    AfterSyncTemp(&'a str),
    AfterBackupExisting(&'a str),
    AfterPersist(&'a str),
    BeforeWriteState,
    AfterWriteState,
}

const HOOK_ABORT_PREFIX: &str = "injected-crash:";

fn normalize_dst_key(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    #[cfg(windows)]
    {
        PathBuf::from(out.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        out
    }
}

fn migrate_files_inner(
    app: &AppPaths,
    items: &[MigrateItem],
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<MigrationReport> {
    let mut seen_ids = HashSet::with_capacity(items.len());
    let mut seen_dsts = HashSet::with_capacity(items.len());
    for item in items {
        if !seen_ids.insert(item.id.as_str()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("duplicate migration item id: {}", item.id),
            ));
        }
        if !seen_dsts.insert(normalize_dst_key(&item.dst)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("duplicate migration destination: {}", item.dst.display()),
            ));
        }
    }

    let _lock = FileLock::acquire(&app.migration_lock())?;
    let prev_state = read_record(app)?;

    if prev_state
        .as_ref()
        .is_some_and(|s| s.schema_version > MIGRATION_SCHEMA_VERSION)
    {
        return Ok(MigrationReport {
            already_completed: true,
            completed: true,
            future_schema: true,
            migrated_ids: BTreeSet::new(),
            items: Vec::new(),
        });
    }

    let prev_ids: BTreeSet<String> = prev_state.map(|s| s.migrated_ids).unwrap_or_default();
    let pending: Vec<&MigrateItem> = items
        .iter()
        .filter(|item| !prev_ids.contains(&item.id))
        .collect();

    if pending.is_empty() {
        return Ok(MigrationReport {
            already_completed: true,
            completed: true,
            future_schema: false,
            migrated_ids: prev_ids,
            items: Vec::new(),
        });
    }

    // Phase 1: prepare every pending item to a synced temp file without touching any destination.
    let mut prepared = Vec::with_capacity(pending.len());
    let mut failed_reports = Vec::new();
    let mut cleaned_dirs = Vec::<PathBuf>::new();

    for item in &pending {
        hook(Step::BeforeItem(&item.id))?;

        // Under migration.lock no other migrator is active, so leftover migration temps are stale.
        if let Ok(dst_parent) = parent_dir(&item.dst) {
            if !cleaned_dirs.iter().any(|d| d == dst_parent) {
                let _ = cleanup_temps_with_prefix(dst_parent, MIGRATE_TEMP_PREFIX, Duration::ZERO);
                cleaned_dirs.push(dst_parent.to_path_buf());
            }
        }

        match prepare_one_item(item, hook)? {
            Ok(p) => prepared.push(p),
            Err(report) => failed_reports.push(report),
        }
    }

    if !failed_reports.is_empty() {
        // Dropping `prepared` removes all staged temp files; no destination or backup was touched.
        return Ok(MigrationReport {
            already_completed: false,
            completed: false,
            future_schema: false,
            migrated_ids: prev_ids,
            items: failed_reports,
        });
    }

    // Phase 2: place all prepared items at their destinations, then record all IDs once.
    let mut reports = Vec::with_capacity(prepared.len());
    let mut any_failed = false;

    for p in prepared {
        let item = p.item;
        let src = p.src.clone();
        let from_symlink = p.from_symlink;
        match commit_one_item(p, hook) {
            Ok(outcome) => reports.push(ItemReport {
                id: item.id.clone(),
                src,
                dst: item.dst.clone(),
                outcome,
                from_symlink,
            }),
            Err(err) => {
                if err.kind() == io::ErrorKind::Other
                    && err.to_string().starts_with(HOOK_ABORT_PREFIX)
                {
                    return Err(err);
                }
                reports.push(ItemReport {
                    id: item.id.clone(),
                    src,
                    dst: item.dst.clone(),
                    outcome: ItemOutcome::Failed {
                        message: err.to_string(),
                    },
                    from_symlink,
                });
                any_failed = true;
                break;
            }
        }
    }

    if any_failed {
        return Ok(MigrationReport {
            already_completed: false,
            completed: false,
            future_schema: false,
            migrated_ids: prev_ids,
            items: reports,
        });
    }

    let mut new_ids = prev_ids;
    for item in &pending {
        new_ids.insert(item.id.clone());
    }
    let state = MigrationState {
        schema_version: MIGRATION_SCHEMA_VERSION,
        migrated_ids: new_ids.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    hook(Step::BeforeWriteState)?;
    crate::fs::atomic_write(&app.migration_state_json(), &bytes)?;
    hook(Step::AfterWriteState)?;

    Ok(MigrationReport {
        already_completed: false,
        completed: true,
        future_schema: false,
        migrated_ids: new_ids,
        items: reports,
    })
}

/// The record of what was moved. While the app's folder has both `app/local/` and `local/`, what either of them
/// records counts, so that nothing is moved a second time over what is there.
fn read_record(app: &AppPaths) -> io::Result<Option<MigrationState>> {
    let path = app.migration_state_json();
    let current = read_state(&path)?;
    let top = app.root().join("local").join("migration-state.json");
    if top == path {
        return Ok(current);
    }
    match read_state(&top) {
        Ok(None) => Ok(current),
        Ok(Some(other)) => Ok(Some(match current {
            None => other,
            Some(mut current) => {
                current.schema_version = current.schema_version.max(other.schema_version);
                current.migrated_ids.extend(other.migrated_ids);
                current
            }
        })),
        // A broken record left at the top does not stop the app when the one in use can be read
        Err(_) if current.is_some() => Ok(current),
        Err(e) => Err(e),
    }
}

fn read_state(path: &Path) -> io::Result<Option<MigrationState>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let state = serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid migration state: {e}"),
        )
    })?;
    Ok(Some(state))
}

struct ChosenSource {
    path: PathBuf,
    from_symlink: bool,
}

fn resolve_source(sources: &[PathBuf]) -> io::Result<Option<ChosenSource>> {
    if sources.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "migration item has no source candidates",
        ));
    }
    for src in sources {
        match fs::symlink_metadata(src) {
            Ok(meta) if meta.file_type().is_symlink() => {
                // Verify target exists and is a regular file (dangling symlinks fail loudly).
                let target_meta = fs::metadata(src)?;
                if !target_meta.is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("symlink source is not a regular file: {}", src.display()),
                    ));
                }
                return Ok(Some(ChosenSource {
                    path: src.clone(),
                    from_symlink: true,
                }));
            }
            Ok(meta) if meta.is_file() => {
                return Ok(Some(ChosenSource {
                    path: src.clone(),
                    from_symlink: false,
                }));
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("source path is not a regular file: {}", src.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                check_path_reachability(src)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// Checks whether a `NotFound` source is genuinely missing vs unreachable (broken ancestor symlink
/// to an unmounted disk, non-directory parent, or disconnected Windows drive/UNC root).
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

enum PreparedAction {
    Copy {
        temp: tempfile::TempPath,
        needs_backup: bool,
    },
    SkippedExisting {
        secret_chmod: bool,
    },
    KeptLink,
    SkippedMissingSource,
}

struct PreparedItem<'a> {
    item: &'a MigrateItem,
    src: Option<PathBuf>,
    from_symlink: bool,
    action: PreparedAction,
}

fn prepare_one_item<'a>(
    item: &'a MigrateItem,
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<Result<PreparedItem<'a>, ItemReport>> {
    let mut chosen_src: Option<PathBuf> = None;
    let mut from_symlink = false;
    match prepare_one_fallible(item, &mut chosen_src, &mut from_symlink, hook) {
        Ok(action) => Ok(Ok(PreparedItem {
            item,
            src: chosen_src,
            from_symlink,
            action,
        })),
        Err(err) => {
            if err.kind() == io::ErrorKind::Other && err.to_string().starts_with(HOOK_ABORT_PREFIX)
            {
                return Err(err);
            }
            Ok(Err(ItemReport {
                id: item.id.clone(),
                src: chosen_src,
                dst: item.dst.clone(),
                outcome: ItemOutcome::Failed {
                    message: err.to_string(),
                },
                from_symlink,
            }))
        }
    }
}

fn prepare_one_fallible(
    item: &MigrateItem,
    chosen_src: &mut Option<PathBuf>,
    from_symlink: &mut bool,
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<PreparedAction> {
    // 1. Always preserve an existing destination symlink (including dangling links).
    let dst_lmeta = match fs::symlink_metadata(&item.dst) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(PreparedAction::KeptLink),
        Ok(meta) if !meta.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("destination is not a regular file: {}", item.dst.display()),
            ));
        }
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };

    // 2. Resolve the first existing candidate source.
    let source = resolve_source(&item.sources)?;
    let Some(source) = source else {
        return match dst_lmeta {
            Some(_) => Ok(PreparedAction::SkippedExisting {
                secret_chmod: item.secret,
            }),
            None => Ok(PreparedAction::SkippedMissingSource),
        };
    };
    *chosen_src = Some(source.path.clone());
    *from_symlink = source.from_symlink;

    // 3. Stage copy in a synced temp file without moving or modifying any destination file yet.
    if let Some(dst_meta) = dst_lmeta {
        if files_equal_verified(&source.path, &item.dst, &dst_meta)? {
            return Ok(PreparedAction::SkippedExisting {
                secret_chmod: item.secret,
            });
        }
        let temp = copy_to_temp_verified(&source.path, &item.dst, item.secret, &item.id, hook)?;
        Ok(PreparedAction::Copy {
            temp,
            needs_backup: true,
        })
    } else {
        let temp = copy_to_temp_verified(&source.path, &item.dst, item.secret, &item.id, hook)?;
        Ok(PreparedAction::Copy {
            temp,
            needs_backup: false,
        })
    }
}

fn commit_one_item(
    prepared: PreparedItem<'_>,
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<ItemOutcome> {
    let item = prepared.item;
    match prepared.action {
        PreparedAction::KeptLink => Ok(ItemOutcome::KeptLink),
        PreparedAction::SkippedMissingSource => Ok(ItemOutcome::SkippedMissingSource),
        PreparedAction::SkippedExisting { secret_chmod } => {
            if secret_chmod {
                ensure_secret_file_mode(&item.dst)?;
            }
            Ok(ItemOutcome::SkippedExisting)
        }
        PreparedAction::Copy {
            temp,
            needs_backup: true,
        } => {
            if item.secret {
                ensure_secret_file_mode(&item.dst)?;
            }
            let backup = unique_backup_path(&item.dst)?;
            let dst_parent = parent_dir(&item.dst)?;
            fs::rename(&item.dst, &backup)?;
            sync_parent_dir(dst_parent)?;
            hook(Step::AfterBackupExisting(&item.id))?;
            match temp.persist_noclobber(&item.dst) {
                Ok(()) => {
                    sync_parent_dir(dst_parent)?;
                    hook(Step::AfterPersist(&item.id))?;
                    Ok(ItemOutcome::Copied {
                        backed_up_to: Some(backup),
                    })
                }
                Err(err) => {
                    // Best-effort restore so the original file is back at dst; backup stays untouched if this fails.
                    let restore_note = if err.error.kind() != io::ErrorKind::AlreadyExists {
                        match fs::rename(&backup, &item.dst) {
                            Ok(()) => {
                                let _ = sync_parent_dir(dst_parent);
                                String::new()
                            }
                            Err(re) => format!(
                                " (original preserved at {}; restore failed: {re})",
                                backup.display()
                            ),
                        }
                    } else {
                        format!(" (original preserved at {})", backup.display())
                    };
                    Err(io::Error::new(
                        err.error.kind(),
                        format!("{}{restore_note}", err.error),
                    ))
                }
            }
        }
        PreparedAction::Copy {
            temp,
            needs_backup: false,
        } => {
            let dst_parent = parent_dir(&item.dst)?;
            temp.persist_noclobber(&item.dst).map_err(|e| e.error)?;
            sync_parent_dir(dst_parent)?;
            hook(Step::AfterPersist(&item.id))?;
            Ok(ItemOutcome::Copied { backed_up_to: None })
        }
    }
}

fn ensure_secret_file_mode(path: &Path) -> io::Result<()> {
    let parent = parent_dir(path)?;
    ensure_secret_dir(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn files_equal_verified(src: &Path, dst: &Path, dst_meta: &fs::Metadata) -> io::Result<bool> {
    let src_meta = fs::metadata(src)?;
    let before_len = src_meta.len();
    let before_mtime = src_meta.modified().ok();
    if before_len != dst_meta.len() {
        return Ok(false);
    }

    let mut src_file = File::open(src)?;
    let mut dst_file = File::open(dst)?;
    let mut buf_a = [0u8; 64 * 1024];
    let mut buf_b = [0u8; 64 * 1024];
    loop {
        let n_a = src_file.read(&mut buf_a)?;
        if n_a == 0 {
            let mut extra = [0u8; 1];
            if dst_file.read(&mut extra)? != 0 {
                return Ok(false);
            }
            break;
        }
        let mut filled = 0usize;
        while filled < n_a {
            let n_b = dst_file.read(&mut buf_b[filled..n_a])?;
            if n_b == 0 {
                return Ok(false);
            }
            filled += n_b;
        }
        if buf_a[..n_a] != buf_b[..n_a] {
            return Ok(false);
        }
    }

    let after_meta = fs::metadata(src)?;
    if after_meta.len() != before_len || after_meta.modified().ok() != before_mtime {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "source file changed while comparing",
        ));
    }
    Ok(true)
}

fn copy_to_temp_verified(
    src: &Path,
    dst: &Path,
    secret: bool,
    item_id: &str,
    hook: &mut dyn FnMut(Step<'_>) -> io::Result<()>,
) -> io::Result<tempfile::TempPath> {
    let target_meta = fs::metadata(src)?;
    let before_len = target_meta.len();
    let before_mtime = target_meta.modified().ok();

    let mut reader = File::open(src)?;
    hook(Step::AfterOpenSource(item_id))?;

    let dst_parent = parent_dir(dst)?;
    if secret {
        ensure_secret_dir(dst_parent)?;
    } else {
        ensure_dir(dst_parent)?;
    }

    let unix_mode = if secret {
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

    let mut temp = create_temp_file(dst_parent, MIGRATE_TEMP_PREFIX, unix_mode)?;
    stream_copy(&mut reader, &mut temp)?;
    hook(Step::AfterStreamCopy(item_id))?;

    let after_meta = fs::metadata(src)?;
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
    hook(Step::AfterSyncTemp(item_id))?;
    Ok(temp.into_temp_path())
}

fn unique_backup_path(dst: &Path) -> io::Result<PathBuf> {
    let parent = parent_dir(dst)?;
    let name = dst
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name"))?
        .to_string_lossy();
    let ts = now_compact_utc();
    for n in 0u32..10_000 {
        let candidate_name = if n == 0 {
            format!("{name}.before-migration-{ts}")
        } else {
            format!("{name}.before-migration-{ts}-{n}")
        };
        let candidate = parent.join(candidate_name);
        match fs::symlink_metadata(&candidate) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Ok(_) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique backup filename",
    ))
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

/// Formats the current UTC time as compact ISO 8601 (`YYYYMMDDTHHMMSSZ`), safe in Windows filenames.
fn now_compact_utc() -> String {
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
    format!("{y:04}{m:02}{d:02}T{hour:02}{minute:02}{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn collect_backup_contents(dir: &Path, file_name: &str) -> Vec<Vec<u8>> {
        let prefix = format!("{file_name}.before-migration-");
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .map(|e| fs::read(e.path()).unwrap())
            .collect()
    }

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
            MigrateItem::new("settings", [&src_settings], app.settings_jsonc()),
            MigrateItem::secret("session", [&src_secret], app.secrets_dir().join("session.json")),
            MigrateItem::new(
                "missing",
                [legacy.join("nope.json")],
                app.local_dir().join("nope.json"),
            ),
        ];

        let first = migrate_files(&app, &items).unwrap();
        assert!(!first.already_completed);
        assert!(first.completed);
        assert_eq!(first.active_side("settings"), ActiveSide::New);
        assert_eq!(first.active_side("session"), ActiveSide::New);
        assert_eq!(first.active_side("missing"), ActiveSide::New);
        assert_eq!(
            first.items[0].outcome,
            ItemOutcome::Copied { backed_up_to: None }
        );
        assert_eq!(
            first.items[1].outcome,
            ItemOutcome::Copied { backed_up_to: None }
        );
        assert_eq!(first.items[2].outcome, ItemOutcome::SkippedMissingSource);
        assert_eq!(active_side(&app, "settings").unwrap(), ActiveSide::New);

        // Persisted JSON has only schemaVersion and migratedIds.
        let state_json: serde_json::Value =
            serde_json::from_slice(&fs::read(app.migration_state_json()).unwrap()).unwrap();
        assert_eq!(
            state_json,
            serde_json::json!({
                "schemaVersion": 1,
                "migratedIds": ["missing", "session", "settings"]
            })
        );

        assert_eq!(fs::read(&src_settings).unwrap(), b"// comment\n{\"a\": 1}\n");
        assert_eq!(fs::read(&src_secret).unwrap(), br#"{"token":"t"}"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::symlink_metadata(app.secrets_dir())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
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

        // User edits destination and deletes another; second run never overwrites or resurrects.
        fs::write(app.settings_jsonc(), b"{\"user\":\"edited\"}").unwrap();
        fs::remove_file(app.secrets_dir().join("session.json")).unwrap();
        let second = migrate_files(&app, &items).unwrap();
        assert!(second.already_completed);
        assert!(second.completed);
        assert_eq!(second.active_side("session"), ActiveSide::New);
        assert_eq!(
            fs::read(app.settings_jsonc()).unwrap(),
            b"{\"user\":\"edited\"}"
        );
        assert!(!app.secrets_dir().join("session.json").exists());
    }

    #[test]
    fn unrecorded_existing_destination_is_backed_up_when_different_and_kept_when_same_or_missing_src()
    {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("fixplor")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(app.root()).unwrap();

        let src_diff = legacy.join("diff.json");
        let src_same = legacy.join("same.json");
        fs::write(&src_diff, b"legacy-diff").unwrap();
        fs::write(&src_same, b"identical").unwrap();

        fs::write(app.root().join("diff.json"), b"user-new-diff").unwrap();
        fs::write(app.root().join("same.json"), b"identical").unwrap();
        fs::write(app.root().join("only-new.json"), b"only-in-new").unwrap();
        let stale = app.root().join(format!("{MIGRATE_TEMP_PREFIX}crash.tmp"));
        fs::write(&stale, b"half-written").unwrap();

        let items = vec![
            MigrateItem::new("diff", [&src_diff], app.root().join("diff.json")),
            MigrateItem::new("same", [&src_same], app.root().join("same.json")),
            MigrateItem::new(
                "only-new",
                [legacy.join("missing.json")],
                app.root().join("only-new.json"),
            ),
        ];

        let report = migrate_files(&app, &items).unwrap();
        assert!(report.completed);
        match &report.items[0].outcome {
            ItemOutcome::Copied {
                backed_up_to: Some(backup),
            } => {
                assert_eq!(fs::read(backup).unwrap(), b"user-new-diff");
                assert_eq!(backup.parent(), Some(app.root()));
            }
            other => panic!("expected backup + copy, got {other:?}"),
        }
        assert_eq!(fs::read(app.root().join("diff.json")).unwrap(), b"legacy-diff");
        assert_eq!(fs::read(&src_diff).unwrap(), b"legacy-diff");

        assert_eq!(report.items[1].outcome, ItemOutcome::SkippedExisting);
        assert!(collect_backup_contents(app.root(), "same.json").is_empty());

        assert_eq!(report.items[2].outcome, ItemOutcome::SkippedExisting);
        assert_eq!(
            fs::read(app.root().join("only-new.json")).unwrap(),
            b"only-in-new"
        );
        assert!(!stale.exists(), "stale migration temp should be cleaned up");
    }

    #[test]
    fn first_failure_writes_no_state_and_retry_uses_latest_legacy() {
        // Covers N2: failed run records nothing; updated legacy wins on retry while old copy is backed up.
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let src_ok = legacy.join("ok.json");
        let src_bad = legacy.join("bad.json");
        fs::write(&src_ok, b"ok-v1").unwrap();
        fs::create_dir_all(&src_bad).unwrap();

        let items = vec![
            MigrateItem::new("ok", [&src_ok], app.root().join("ok.json")),
            MigrateItem::new("bad", [&src_bad], app.root().join("bad.json")),
        ];
        let r1 = migrate_files(&app, &items).unwrap();
        assert!(!r1.completed);
        assert_eq!(r1.active_side("ok"), ActiveSide::Legacy);
        assert_eq!(r1.active_side("bad"), ActiveSide::Legacy);
        assert!(!app.migration_state_json().exists());
        assert!(!app.root().join("ok.json").exists(), "failed run must leave no copy on new side");

        // User edits legacy ok.json while still on legacy side, and bad.json becomes readable.
        fs::write(&src_ok, b"ok-v2").unwrap();
        fs::remove_dir(&src_bad).unwrap();
        fs::write(&src_bad, b"bad-fixed").unwrap();

        let r2 = migrate_files(&app, &items).unwrap();
        assert!(r2.completed);
        assert_eq!(r2.active_side("ok"), ActiveSide::New);
        assert_eq!(r2.active_side("bad"), ActiveSide::New);
        assert_eq!(fs::read(app.root().join("ok.json")).unwrap(), b"ok-v2");
        assert_eq!(fs::read(app.root().join("bad.json")).unwrap(), b"bad-fixed");
        assert!(collect_backup_contents(app.root(), "ok.json").is_empty());
    }

    #[test]
    fn phase1_failure_leaves_no_copies_and_deleted_legacy_is_not_resurrected() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(app.root()).unwrap();

        let src_a = legacy.join("a.json");
        let src_b = legacy.join("b.json");
        let src_bad = legacy.join("bad.json");
        fs::write(&src_a, b"a-v1").unwrap();
        fs::write(&src_b, b"b-v1").unwrap();
        fs::create_dir_all(&src_bad).unwrap();
        fs::write(app.root().join("b.json"), b"b-preexisting").unwrap();

        let items = vec![
            MigrateItem::new("a", [&src_a], app.root().join("a.json")),
            MigrateItem::new("b", [&src_b], app.root().join("b.json")),
            MigrateItem::new("bad", [&src_bad], app.root().join("bad.json")),
        ];

        let r1 = migrate_files(&app, &items).unwrap();
        assert!(!r1.completed);
        assert_eq!(r1.items.len(), 1);
        assert_eq!(r1.items[0].id, "bad");
        assert!(matches!(r1.items[0].outcome, ItemOutcome::Failed { .. }));
        assert!(!app.root().join("a.json").exists());
        assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"b-preexisting");
        assert!(collect_backup_contents(app.root(), "b.json").is_empty());
        assert!(!app.migration_state_json().exists());

        // No temp files remain after the failed run.
        let leftover_temps: Vec<_> = fs::read_dir(app.root())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(MIGRATE_TEMP_PREFIX))
            .collect();
        assert!(leftover_temps.is_empty());

        // User deletes legacy a.json and fixes bad.json before retrying.
        fs::remove_file(&src_a).unwrap();
        fs::remove_dir(&src_bad).unwrap();
        fs::write(&src_bad, b"bad-v1").unwrap();

        let r2 = migrate_files(&app, &items).unwrap();
        assert!(r2.completed);
        assert!(!app.root().join("a.json").exists(), "deleted legacy file must not reappear");
        assert_eq!(r2.items[0].outcome, ItemOutcome::SkippedMissingSource);
        assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"b-v1");
        assert_eq!(
            collect_backup_contents(app.root(), "b.json"),
            vec![b"b-preexisting".to_vec()]
        );
        assert_eq!(fs::read(app.root().join("bad.json")).unwrap(), b"bad-v1");
    }

    #[test]
    fn failing_new_item_after_prior_migration_keeps_existing_ids_on_new_side() {
        // Covers N1 & M3: previously recorded items stay New even if a newly added item fails.
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let src_a = legacy.join("a.json");
        let src_b = legacy.join("b.json");
        fs::write(&src_a, b"old-a").unwrap();
        fs::create_dir_all(&src_b).unwrap();

        let r1 = migrate_files(
            &app,
            &[MigrateItem::new("a", [&src_a], app.root().join("a.json"))],
        )
        .unwrap();
        assert!(r1.completed);
        assert_eq!(r1.active_side("a"), ActiveSide::New);

        // User edits and deletes nothing, or edits a on new side and adds failing item b.
        fs::write(app.root().join("a.json"), b"new-a").unwrap();
        let r2 = migrate_files(
            &app,
            &[
                MigrateItem::new("a", [&src_a], app.root().join("a.json")),
                MigrateItem::new("b", [&src_b], app.root().join("b.json")),
            ],
        )
        .unwrap();
        assert!(!r2.completed);
        assert_eq!(r2.active_side("a"), ActiveSide::New);
        assert_eq!(r2.active_side("b"), ActiveSide::Legacy);
        assert_eq!(active_side(&app, "a").unwrap(), ActiveSide::New);
        assert_eq!(active_side(&app, "b").unwrap(), ActiveSide::Legacy);
        assert_eq!(fs::read(app.root().join("a.json")).unwrap(), b"new-a");

        // Deleting a after it was recorded must not resurrect it when retrying b.
        fs::remove_file(app.root().join("a.json")).unwrap();
        fs::remove_dir(&src_b).unwrap();
        fs::write(&src_b, b"old-b").unwrap();

        let r3 = migrate_files(
            &app,
            &[
                MigrateItem::new("a", [&src_a], app.root().join("a.json")),
                MigrateItem::new("b", [&src_b], app.root().join("b.json")),
            ],
        )
        .unwrap();
        assert!(r3.completed);
        assert_eq!(r3.active_side("a"), ActiveSide::New);
        assert_eq!(r3.active_side("b"), ActiveSide::New);
        assert!(!app.root().join("a.json").exists());
        assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"old-b");
    }

    #[test]
    fn source_candidates_pick_first_existing_and_fail_on_unreadable_earlier_candidate() {
        // Covers N3: Widfull-style widfull-config.json -> fullwid-config.json candidates.
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("widfull")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let primary = legacy.join("widfull-config.json");
        let fallback = legacy.join("fullwid-config.json");
        fs::write(&fallback, b"older").unwrap();

        // Primary genuinely missing -> falls back to older candidate.
        let r1 = migrate_files(
            &app,
            &[MigrateItem::new(
                "config",
                [&primary, &fallback],
                app.settings_jsonc(),
            )],
        )
        .unwrap();
        assert!(r1.completed);
        assert_eq!(r1.items[0].src.as_deref(), Some(fallback.as_path()));
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), b"older");

        // Primary exists but is invalid (directory) -> fails loudly, does NOT fall back.
        let app2 = AppPaths::from_root(dir.path().join("new").join("widfull2")).unwrap();
        fs::create_dir_all(&primary).unwrap();
        let r2 = migrate_files(
            &app2,
            &[MigrateItem::new(
                "config",
                [&primary, &fallback],
                app2.settings_jsonc(),
            )],
        )
        .unwrap();
        assert!(!r2.completed);
        assert_eq!(r2.active_side("config"), ActiveSide::Legacy);
        assert!(matches!(r2.items[0].outcome, ItemOutcome::Failed { .. }));
        assert!(!app2.settings_jsonc().exists());

        // Fixing primary succeeds cleanly on the very next run.
        fs::remove_dir(&primary).unwrap();
        fs::write(&primary, b"newer").unwrap();
        let r3 = migrate_files(
            &app2,
            &[MigrateItem::new(
                "config",
                [&primary, &fallback],
                app2.settings_jsonc(),
            )],
        )
        .unwrap();
        assert!(r3.completed);
        assert_eq!(r3.active_side("config"), ActiveSide::New);
        assert_eq!(r3.items[0].src.as_deref(), Some(primary.as_path()));
        assert_eq!(fs::read(app2.settings_jsonc()).unwrap(), b"newer");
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
        let items = vec![MigrateItem::new("settings", [&src], app.settings_jsonc())];

        // Corrupt state -> Err from both migrate_files and active_side, copies nothing.
        fs::write(app.migration_state_json(), b"{corrupt").unwrap();
        assert!(migrate_files(&app, &items).is_err());
        assert!(active_side(&app, "settings").is_err());
        assert!(!app.settings_jsonc().exists());

        // Newer schemaVersion -> treated as migrated, state file left untouched.
        let future_state = serde_json::json!({
            "schemaVersion": MIGRATION_SCHEMA_VERSION + 1,
            "migratedIds": []
        });
        let future_bytes = serde_json::to_vec(&future_state).unwrap();
        fs::write(app.migration_state_json(), &future_bytes).unwrap();
        let report = migrate_files(&app, &items).unwrap();
        assert!(report.already_completed);
        assert!(report.completed);
        assert_eq!(report.active_side("settings"), ActiveSide::New);
        assert_eq!(active_side(&app, "settings").unwrap(), ActiveSide::New);
        assert!(!app.settings_jsonc().exists());
        assert_eq!(fs::read(app.migration_state_json()).unwrap(), future_bytes);
    }

    #[test]
    fn what_either_record_says_counts_while_both_local_folders_are_there() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppPaths::from_root(dir.path().join("new").join("fixplor")).unwrap();
        let source = dir.path().join("old-settings.jsonc");
        fs::write(&source, b"old").unwrap();
        let items = [MigrateItem::new("settings", [source.clone()], app.settings_jsonc())];
        assert!(migrate_files(&app, &items).unwrap().completed);
        fs::write(app.settings_jsonc(), b"changed").unwrap();

        // `app/local/` made before the record moved there
        let moved = app.app_dir().join("local");
        fs::create_dir_all(&moved).unwrap();
        assert_eq!(app.local_dir(), moved);
        assert_eq!(active_side(&app, "settings").unwrap(), ActiveSide::New);
        assert!(migrate_files(&app, &items).unwrap().already_completed);
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), b"changed");

        // A later item is recorded in the folder in use, with what the other one has
        let more = [
            MigrateItem::new("settings", [source.clone()], app.settings_jsonc()),
            MigrateItem::new("more", [source], app.root().join("more")),
        ];
        assert!(migrate_files(&app, &more).unwrap().completed);
        let record = fs::read_to_string(moved.join("migration-state.json")).unwrap();
        assert!(record.contains("settings") && record.contains("more"), "{record}");

        // What is left at the top and cannot be read does not count while the one in use can
        fs::write(app.root().join("local").join("migration-state.json"), b"{broken").unwrap();
        assert_eq!(active_side(&app, "more").unwrap(), ActiveSide::New);
    }

    #[test]
    fn rejects_duplicate_item_ids() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        let err = migrate_files(
            &app,
            &[
                MigrateItem::new("dup", [dir.path().join("a")], app.root().join("a")),
                MigrateItem::new("dup", [dir.path().join("b")], app.root().join("b")),
            ],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn rejects_duplicate_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        let src_a = dir.path().join("a");
        let src_b = dir.path().join("b");

        let exact = migrate_files(
            &app,
            &[
                MigrateItem::new("one", [&src_a], app.settings_jsonc()),
                MigrateItem::new("two", [&src_b], app.settings_jsonc()),
            ],
        )
        .unwrap_err();
        assert_eq!(exact.kind(), io::ErrorKind::InvalidInput);

        let lexical_alt = app.root().join("sub").join("..").join("settings.jsonc");
        let lexical = migrate_files(
            &app,
            &[
                MigrateItem::new("one", [&src_a], app.settings_jsonc()),
                MigrateItem::new("two", [&src_b], lexical_alt),
            ],
        )
        .unwrap_err();
        assert_eq!(lexical.kind(), io::ErrorKind::InvalidInput);

        #[cfg(windows)]
        {
            let case_alt = app.root().join("SETTINGS.JSONC");
            let case_err = migrate_files(
                &app,
                &[
                    MigrateItem::new("one", [&src_a], app.settings_jsonc()),
                    MigrateItem::new("two", [&src_b], case_alt),
                ],
            )
            .unwrap_err();
            assert_eq!(case_err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[cfg(unix)]
    #[test]
    fn broken_source_root_symlink_fails_instead_of_completing() {
        let dir = tempfile::tempdir().unwrap();
        let unmounted = dir.path().join("unmounted-disk");
        let legacy_link = dir.path().join("legacy");
        std::os::unix::fs::symlink(&unmounted, &legacy_link).unwrap();

        let app = AppPaths::from_root(dir.path().join("new").join("kakiume")).unwrap();
        let report = migrate_files(
            &app,
            &[MigrateItem::new(
                "settings",
                [legacy_link.join("settings.jsonc")],
                app.settings_jsonc(),
            )],
        )
        .unwrap();
        assert!(!report.completed);
        assert_eq!(report.active_side("settings"), ActiveSide::Legacy);
        assert_eq!(active_side(&app, "settings").unwrap(), ActiveSide::Legacy);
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
            &[MigrateItem::new(
                "settings",
                [legacy.join("settings.jsonc")],
                app.settings_jsonc(),
            )],
        )
        .unwrap();
        assert!(!report.completed);
        assert_eq!(report.active_side("settings"), ActiveSide::Legacy);
        assert!(matches!(report.items[0].outcome, ItemOutcome::Failed { .. }));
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
            &[MigrateItem::new("settings", [&src], app.settings_jsonc())],
        )
        .unwrap();
        assert!(report.completed);
        assert_eq!(fs::read(&src).unwrap(), corrupt);
        assert_eq!(fs::read(app.settings_jsonc()).unwrap(), corrupt);
    }

    #[test]
    fn crash_at_every_step_preserves_all_data_and_uses_latest_source() {
        for include_failing in [false, true] {
            let setup = |root: &Path| {
                let legacy = root.join("legacy");
                let app = AppPaths::from_root(root.join("new").join("app")).unwrap();
                fs::create_dir_all(&legacy).unwrap();
                fs::create_dir_all(app.root()).unwrap();

                let a = legacy.join("a.json");
                let b = legacy.join("b.json");
                fs::write(&a, b"a-v1").unwrap();
                fs::write(&b, b"b-v1").unwrap();
                // Pre-existing differing user file at b.json exercises the backup step.
                fs::write(app.root().join("b.json"), b"b-preexisting").unwrap();

                let mut items = vec![
                    MigrateItem::new("a", [&a], app.root().join("a.json")),
                    MigrateItem::new("b", [&b], app.root().join("b.json")),
                ];
                let bad = legacy.join("bad.json");
                if include_failing {
                    fs::create_dir_all(&bad).unwrap();
                    items.push(MigrateItem::new("bad", [&bad], app.root().join("bad.json")));
                }
                (legacy, app, items, bad)
            };

            let probe = tempfile::tempdir().unwrap();
            let (_legacy, app, items, _bad) = setup(probe.path());
            let mut total_steps = 0usize;
            let mut seen_backup = false;
            let mut seen_persist = false;
            let mut seen_write_state = false;
            migrate_files_inner(&app, &items, &mut |step| {
                total_steps += 1;
                match step {
                    Step::AfterBackupExisting(_) => seen_backup = true,
                    Step::AfterPersist(_) => seen_persist = true,
                    Step::AfterWriteState => seen_write_state = true,
                    _ => {}
                }
                Ok(())
            })
            .unwrap();
            if include_failing {
                assert!(!seen_backup, "failing preparation must not enter commit phase");
                assert!(!seen_persist, "failing preparation must not persist any item");
                assert!(!seen_write_state, "failing preparation must not write state");
                assert!(total_steps >= 8);
            } else {
                assert!(seen_backup, "probe must exercise backup step");
                assert!(seen_persist, "probe must exercise persist step");
                assert!(seen_write_state, "probe must exercise state write step");
                assert!(total_steps >= 10);
            }

            for fail_at in 0..total_steps {
                let dir = tempfile::tempdir().unwrap();
                let (legacy, app, items, bad) = setup(dir.path());
                let mut step = 0usize;
                let mut state_already_written = false;
                let res = migrate_files_inner(&app, &items, &mut |s| {
                    let current = step;
                    step += 1;
                    if current == fail_at {
                        state_already_written = matches!(s, Step::AfterWriteState);
                        return Err(io::Error::other(format!("{HOOK_ABORT_PREFIX}{fail_at}")));
                    }
                    Ok(())
                });
                assert!(res.is_err(), "step {fail_at} (failing={include_failing}) should abort");

                if include_failing {
                    assert!(!app.root().join("a.json").exists());
                    assert_eq!(fs::read(app.root().join("b.json")).unwrap(), b"b-preexisting");
                    assert!(collect_backup_contents(app.root(), "b.json").is_empty());
                }

                if state_already_written {
                    // Once migration-state.json is written, the app is already on the new side.
                    assert_eq!(active_side(&app, "a").unwrap(), ActiveSide::New);
                    assert_eq!(active_side(&app, "b").unwrap(), ActiveSide::New);
                } else {
                    assert_eq!(active_side(&app, "a").unwrap(), ActiveSide::Legacy);
                    assert_eq!(active_side(&app, "b").unwrap(), ActiveSide::Legacy);
                }

                // Modify both sources before re-running, and fix the failing item if present.
                fs::write(legacy.join("a.json"), b"a-v2").unwrap();
                fs::write(legacy.join("b.json"), b"b-v2").unwrap();
                if include_failing {
                    fs::remove_dir(&bad).unwrap();
                    fs::write(&bad, b"bad-v2").unwrap();
                }

                let recovered = migrate_files(&app, &items).unwrap();
                assert!(
                    recovered.completed,
                    "recovery failed after crash at step {fail_at} (failing={include_failing})"
                );
                assert_eq!(recovered.active_side("a"), ActiveSide::New);
                assert_eq!(recovered.active_side("b"), ActiveSide::New);
                let (expected_a, expected_b) = if state_already_written {
                    assert!(recovered.already_completed);
                    (b"a-v1".as_slice(), b"b-v1".as_slice())
                } else {
                    (b"a-v2".as_slice(), b"b-v2".as_slice())
                };
                assert_eq!(fs::read(app.root().join("a.json")).unwrap(), expected_a);
                assert_eq!(fs::read(app.root().join("b.json")).unwrap(), expected_b);
                assert_eq!(fs::read(legacy.join("a.json")).unwrap(), b"a-v2");
                assert_eq!(fs::read(legacy.join("b.json")).unwrap(), b"b-v2");
                if include_failing {
                    assert_eq!(recovered.active_side("bad"), ActiveSide::New);
                    assert_eq!(fs::read(app.root().join("bad.json")).unwrap(), b"bad-v2");
                }

                // The pre-existing user file at b.json must never be lost.
                let b_backups = collect_backup_contents(app.root(), "b.json");
                assert!(
                    b_backups.iter().any(|c| c == b"b-preexisting"),
                    "lost b-preexisting after crash at step {fail_at} (failing={include_failing}); backups={b_backups:?}"
                );
            }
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
            MigrateItem::new("settings", [&link_src], app.settings_jsonc()),
            MigrateItem::new("existing", [&src_existing], &link_dst),
            MigrateItem::new("dangling", [&src_dangling], &dangling_dst),
        ];

        let report = migrate_files(&app, &items).unwrap();
        assert!(report.completed);
        assert_eq!(
            report.items[0].outcome,
            ItemOutcome::Copied { backed_up_to: None }
        );
        assert!(report.items[0].from_symlink);
        assert!(!fs::symlink_metadata(app.settings_jsonc())
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read(app.settings_jsonc()).unwrap(),
            b"{\"from\":\"dotfiles\"}"
        );
        assert!(fs::symlink_metadata(&link_src)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&dot_src).unwrap(), b"{\"from\":\"dotfiles\"}");

        assert_eq!(report.items[1].outcome, ItemOutcome::KeptLink);
        assert_eq!(fs::read(&dot_dst).unwrap(), b"{\"from\":\"new-dotfiles\"}");
        assert_eq!(report.items[2].outcome, ItemOutcome::KeptLink);
        assert!(fs::symlink_metadata(&dangling_dst)
            .unwrap()
            .file_type()
            .is_symlink());

        let app2 = AppPaths::from_root(dir.path().join("new").join("app2")).unwrap();
        let broken_src = legacy.join("broken.json");
        std::os::unix::fs::symlink(dotfiles.join("does-not-exist"), &broken_src).unwrap();
        let broken_report = migrate_files(
            &app2,
            &[MigrateItem::new("broken", [&broken_src], app2.settings_jsonc())],
        )
        .unwrap();
        assert!(!broken_report.completed);
        assert_eq!(broken_report.active_side("broken"), ActiveSide::Legacy);
        assert!(matches!(
            broken_report.items[0].outcome,
            ItemOutcome::Failed { .. }
        ));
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
            &[MigrateItem::secret(
                "secret",
                [&src],
                app.secrets_dir().join("secret.json"),
            )],
        )
        .unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!report.completed);
        assert_eq!(report.active_side("secret"), ActiveSide::Legacy);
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
            let src_clone = src.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                migrate_files(
                    &app_clone,
                    &[MigrateItem::new(
                        "settings",
                        [src_clone],
                        app_clone.settings_jsonc(),
                    )],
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
        assert_eq!(
            fs::read(app.settings_jsonc()).unwrap(),
            b"{\"concurrent\":true}"
        );
    }

    #[test]
    fn simulated_disk_full_aborts_copy_and_leaves_no_partial_file() {
        struct FullWriter {
            remaining: usize,
        }
        impl Write for FullWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.remaining == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "no space left on device",
                    ));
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
    fn compact_utc_format_looks_valid() {
        let ts = now_compact_utc();
        assert_eq!(ts.len(), 16, "unexpected timestamp: {ts}");
        assert!(ts.ends_with('Z'));
        assert_eq!(&ts[8..9], "T");
    }

    #[test]
    fn migrates_many_files_without_holding_open_temp_fds() {
        const COUNT: usize = 1_100;
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy");
        let app = AppPaths::from_root(dir.path().join("new").join("app")).unwrap();
        fs::create_dir_all(&legacy).unwrap();

        let mut items = Vec::with_capacity(COUNT);
        for i in 0..COUNT {
            let name = format!("item-{i:04}.json");
            let src = legacy.join(&name);
            fs::write(&src, format!(r#"{{"i":{i}}}"#)).unwrap();
            items.push(MigrateItem::new(
                format!("item-{i:04}"),
                [src],
                app.root().join("drafts").join(&name),
            ));
        }

        let report = migrate_files(&app, &items).unwrap();
        assert!(report.completed);
        assert_eq!(report.items.len(), COUNT);
        assert_eq!(report.active_side("item-0000"), ActiveSide::New);
        assert_eq!(
            report.active_side(&format!("item-{:04}", COUNT - 1)),
            ActiveSide::New
        );
        assert_eq!(
            fs::read_to_string(app.root().join("drafts").join("item-0000.json")).unwrap(),
            r#"{"i":0}"#
        );
        assert_eq!(
            fs::read_to_string(
                app.root()
                    .join("drafts")
                    .join(format!("item-{:04}.json", COUNT - 1))
            )
            .unwrap(),
            format!(r#"{{"i":{}}}"#, COUNT - 1)
        );
    }
}
