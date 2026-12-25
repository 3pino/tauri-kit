//! Diagnostic report assembly with single-pass redaction and a hard 2 MiB ceiling.

use crate::crash;
use crate::redact;
use crate::store::{
    self, read_file_tail_checked, reject_secrets_path, truncate_keep_tail, truncate_utf8_prefix,
};
use crate::time;
use crate::DiagError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Report format schema version.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// Maximum report text size matching the 3pino Works Server limit (2 MiB).
pub const MAX_REPORT_BYTES: usize = 2 * 1024 * 1024;

/// Default report size ceiling guaranteed to fit within Android's clipboard limit
/// (~1 MB UTF-16) with wide margin: 384 KiB UTF-8 is always <= 393,216 UTF-16 code units.
pub const CLIPBOARD_SAFE_REPORT_BYTES: usize = 384 * 1024;

/// Minimum bytes reserved for the primary `log` section before trimming it below extra logs.
const MIN_PRIMARY_LOG_BYTES: usize = 256 * 1024;
// How long `build_report` waits for `app.lock`: past it, the report has no log at all. A slow device can hold the
// lock for longer than the deadline of a writer while one line is written.
const LOG_READ_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Maximum lengths enforced by `POST /pinohub/api/reports`.
const MAX_SERVER_ID_CHARS: usize = 32;
const MAX_SERVER_VERSION_CHARS: usize = 64;
const MAX_SERVER_OS_CHARS: usize = 128;
const MAX_SERVER_SUMMARY_CHARS: usize = 200;
const MAX_SERVER_DEVICE_CHARS: usize = 64;

/// Metadata written to the `===== app =====` section and server payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportMeta {
    pub schema: u32,
    pub app: String,
    pub name: String,
    pub version: String,
    pub platform: String,
    pub os: String,
    pub created_at: String,
}

impl ReportMeta {
    /// Creates metadata with `schema = 1` and `created_at` set to the current local timestamp.
    pub fn new(
        app: impl Into<String>,
        name: impl Into<String>,
        version: impl Into<String>,
        platform: impl Into<String>,
        os: impl Into<String>,
    ) -> Self {
        Self {
            schema: REPORT_SCHEMA_VERSION,
            app: app.into(),
            name: name.into(),
            version: version.into(),
            platform: platform.into(),
            os: os.into(),
            created_at: time::report_timestamp(),
        }
    }
}

/// Source for the primary `===== log =====` section.
#[derive(Debug, Clone, Default)]
pub enum LogSource {
    #[default]
    None,
    SingleProcess { dir: PathBuf, max_bytes: usize },
    MultiProcess { dir: PathBuf, max_bytes: usize },
    Inline(String),
}

/// An additional log source appended as its own `===== <title> =====` section.
#[derive(Debug, Clone)]
pub enum ExtraLog {
    File {
        title: String,
        path: PathBuf,
        max_bytes: usize,
    },
    Inline {
        title: String,
        content: String,
        max_bytes: Option<usize>,
    },
}

/// An arbitrary named section appended to the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSection {
    pub title: String,
    pub body: String,
}

/// Inputs passed to [`build_report`].
#[derive(Debug, Clone)]
pub struct ReportInput {
    pub meta: ReportMeta,
    pub context: Option<String>,
    pub crash_extra: Vec<String>,
    pub logs_dir: Option<PathBuf>,
    pub log_source: LogSource,
    pub extra_logs: Vec<ExtraLog>,
    pub extra_sections: Vec<ReportSection>,
    pub max_bytes: usize,
    pub home_override: Option<String>,
    /// Optional non-sensitive `device` label printed in `===== app =====` and sent to the server.
    pub device: Option<String>,
    /// Optional non-sensitive `summary` printed in `===== app =====` and sent to the server.
    pub summary: Option<String>,
}

impl ReportInput {
    /// Creates an input with default limits (`MAX_REPORT_BYTES`, no logs).
    pub fn new(meta: ReportMeta) -> Self {
        Self {
            meta,
            context: None,
            crash_extra: Vec::new(),
            logs_dir: None,
            log_source: LogSource::None,
            extra_logs: Vec::new(),
            extra_sections: Vec::new(),
            max_bytes: MAX_REPORT_BYTES,
            home_override: None,
            device: None,
            summary: None,
        }
    }
}

/// JSON payload for `POST /pinohub/api/reports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerReportPayload {
    pub schema: u32,
    pub app: String,
    pub version: String,
    pub platform: String,
    pub os: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub text: String,
}

/// A finished, redacted diagnostic report.
///
/// Use `text` identically for preview, server upload, file save, and clipboard copy
/// so what the user reviews is always byte-for-byte identical to what is sent or saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltReport {
    pub meta: ReportMeta,
    pub text: String,
    pub bytes: usize,
    pub truncated: bool,
    pub filename: String,
}

impl BuiltReport {
    /// Builds the JSON payload expected by `POST /pinohub/api/reports` without a `device` label.
    ///
    /// `summary` is redacted and normalized to match the server validation rules.
    pub fn server_payload(&self, summary: impl Into<String>) -> ServerReportPayload {
        self.server_payload_with_device(summary, None)
    }

    /// Builds the JSON payload expected by `POST /pinohub/api/reports` with an optional `device` label.
    ///
    /// `app`, `platform`, `version`, `os`, `summary`, and `device` are normalized to match the
    /// server validation rules (`os` defaults to `"unknown"` when empty; `summary` and `device`
    /// are redacted before truncation).
    pub fn server_payload_with_device(
        &self,
        summary: impl Into<String>,
        device: Option<&str>,
    ) -> ServerReportPayload {
        let redacted_summary = redact::redact(&summary.into());
        let os = sanitize_server_text(&self.meta.os, MAX_SERVER_OS_CHARS);
        let normalized_device = device
            .map(|d| sanitize_server_text(&redact::redact(d), MAX_SERVER_DEVICE_CHARS))
            .filter(|d| !d.is_empty());
        ServerReportPayload {
            schema: self.meta.schema,
            app: sanitize_server_id(&self.meta.app, "app"),
            version: sanitize_server_version(&self.meta.version),
            platform: sanitize_server_id(&self.meta.platform, "unknown"),
            os: if os.is_empty() {
                "unknown".to_owned()
            } else {
                os
            },
            summary: sanitize_server_text(&redacted_summary, MAX_SERVER_SUMMARY_CHARS),
            device: normalized_device,
            text: self.text.clone(),
        }
    }
}

/// Builds an exported filename in the standard format `<app>-log-YYYYMMDD-HHMMSS.txt`.
pub fn export_filename(app_id: &str, stamp: &str) -> String {
    let safe_app: String = app_id
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
        .take(32)
        .collect();
    let app = if safe_app.is_empty() {
        "app"
    } else {
        safe_app.as_str()
    };
    let safe_stamp: String = stamp
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '-')
        .take(15)
        .collect();
    let stamp = if safe_stamp.is_empty() {
        "00000000-000000"
    } else {
        safe_stamp.as_str()
    };
    format!("{app}-log-{stamp}.txt")
}

/// Assembles, redacts, and size-bounds a diagnostic report.
///
/// The returned `text` never exceeds `min(input.max_bytes, MAX_REPORT_BYTES)`.
/// Any path inside a `secrets/` directory is rejected with [`DiagError::SecretsPathForbidden`].
/// Other read failures (permission denied, sharing violations, symlinks, lock timeouts) are
/// recorded inline as `(read failed: ...)` so the rest of the report can still be built.
pub fn build_report(input: ReportInput) -> Result<BuiltReport, DiagError> {
    let home_owned = input.home_override.or_else(redact::current_home_dir);
    let home = home_owned.as_deref();
    let limit = input.max_bytes.min(MAX_REPORT_BYTES);
    let known_logs = input.logs_dir.as_deref();

    if let Some(dir) = known_logs {
        reject_secrets_path(dir, Some(dir))?;
    }

    let meta = ReportMeta {
        schema: input.meta.schema,
        app: redact::redact_with_home(&input.meta.app, home),
        name: redact::redact_with_home(&input.meta.name, home),
        version: redact::redact_with_home(&input.meta.version, home),
        platform: redact::redact_with_home(&input.meta.platform, home),
        os: redact::redact_with_home(&input.meta.os, home),
        created_at: if input.meta.created_at.trim().is_empty() {
            time::report_timestamp()
        } else {
            input.meta.created_at
        },
    };

    let mut app_body = format!(
        "schema: {}\napp: {}\nname: {}\nversion: {}\nplatform: {}\nos: {}\ncreated_at: {}\nredacted: true",
        meta.schema,
        sanitize_single_line(&meta.app),
        sanitize_single_line(&meta.name),
        sanitize_single_line(&meta.version),
        sanitize_single_line(&meta.platform),
        sanitize_single_line(&meta.os),
        sanitize_single_line(&meta.created_at),
    );
    if let Some(device) = input
        .device
        .as_deref()
        .map(|d| sanitize_server_text(&redact::redact_with_home(d, home), MAX_SERVER_DEVICE_CHARS))
        .filter(|d| !d.is_empty())
    {
        app_body.push_str(&format!("\ndevice: {device}"));
    }
    if let Some(summary) = input
        .summary
        .as_deref()
        .map(|s| sanitize_server_text(&redact::redact_with_home(s, home), MAX_SERVER_SUMMARY_CHARS))
        .filter(|s| !s.is_empty())
    {
        app_body.push_str(&format!("\nsummary: {summary}"));
    }

    let context_raw = input
        .context
        .as_deref()
        .map(str::trim_end)
        .filter(|s| !s.is_empty())
        .unwrap_or("(none)");
    let context_body = redact::redact_with_home(context_raw, home);

    let mut crash_parts = Vec::new();
    if let Some(dir) = known_logs {
        match crash::read_crash_log(dir) {
            Ok(local_crash) => {
                let trimmed = local_crash.trim_end();
                if !trimmed.is_empty() {
                    crash_parts.push(trimmed.to_owned());
                }
            }
            Err(e @ DiagError::SecretsPathForbidden(_)) => return Err(e),
            Err(e) => crash_parts.push(format!("(read failed: {e})")),
        }
    }
    for extra in input.crash_extra {
        let trimmed = extra.trim_end();
        if !trimmed.is_empty() {
            crash_parts.push(trimmed.to_owned());
        }
    }
    let crash_raw = if crash_parts.is_empty() {
        "(none)".to_owned()
    } else {
        crash_parts.join("\n\n")
    };
    let crash_body = redact::redact_with_home(&crash_raw, home);

    let mut truncated = false;
    let log_raw = match input.log_source {
        LogSource::None => String::new(),
        LogSource::SingleProcess { dir, max_bytes } => {
            reject_secrets_path(&dir, known_logs.or(Some(&dir)))?;
            let log = store::SingleProcessLog::new(dir).with_lock_timeout(LOG_READ_LOCK_TIMEOUT);
            match log.read(max_bytes) {
                Ok(text) => text,
                Err(e @ DiagError::SecretsPathForbidden(_)) => return Err(e),
                Err(e) => format!("(read failed: {e})"),
            }
        }
        LogSource::MultiProcess { dir, max_bytes } => {
            reject_secrets_path(&dir, known_logs.or(Some(&dir)))?;
            match store::read_multi_dir(&dir, max_bytes) {
                Ok(text) => text,
                Err(e @ DiagError::SecretsPathForbidden(_)) => return Err(e),
                Err(e) => format!("(read failed: {e})"),
            }
        }
        LogSource::Inline(text) => text,
    };
    let log_trimmed = log_raw.trim_end();
    let log_body = if log_trimmed.is_empty() {
        "(none)".to_owned()
    } else {
        redact::redact_with_home(log_trimmed, home)
    };
    if log_body.starts_with("... (truncated)\n") || log_body.starts_with("... (omitted ") {
        truncated = true;
    }

    let mut sections: Vec<(String, String, TrimKind)> = vec![
        ("app".to_owned(), app_body, TrimKind::Keep),
        ("context".to_owned(), context_body, TrimKind::TailEnd),
        ("crash".to_owned(), crash_body, TrimKind::KeepNewest),
        ("log".to_owned(), log_body, TrimKind::KeepNewest),
    ];

    for extra in input.extra_logs {
        match extra {
            ExtraLog::File {
                title,
                path,
                max_bytes,
            } => {
                let text = match read_file_tail_checked(&path, known_logs, max_bytes) {
                    Ok(t) => t,
                    Err(e @ DiagError::SecretsPathForbidden(_)) => return Err(e),
                    Err(e) => format!("(read failed: {e})"),
                };
                if text.starts_with("... (truncated)\n") {
                    truncated = true;
                }
                let trimmed = text.trim_end();
                let body = if trimmed.is_empty() {
                    "(none)".to_owned()
                } else {
                    redact::redact_with_home(trimmed, home)
                };
                sections.push((
                    sanitize_section_title(&title, home),
                    body,
                    TrimKind::KeepNewest,
                ));
            }
            ExtraLog::Inline {
                title,
                content,
                max_bytes,
            } => {
                let redacted = redact::redact_with_home(content.trim_end(), home);
                let (body, was_cut) = match max_bytes {
                    Some(cap) => truncate_keep_tail(&redacted, cap, "... (truncated)\n"),
                    None => (redacted, false),
                };
                if was_cut {
                    truncated = true;
                }
                let body = if body.is_empty() {
                    "(none)".to_owned()
                } else {
                    body
                };
                sections.push((
                    sanitize_section_title(&title, home),
                    body,
                    TrimKind::KeepNewest,
                ));
            }
        }
    }

    for extra in input.extra_sections {
        let trimmed = extra.body.trim_end();
        let body = if trimmed.is_empty() {
            "(none)".to_owned()
        } else {
            redact::redact_with_home(trimmed, home)
        };
        sections.push((
            sanitize_section_title(&extra.title, home),
            body,
            TrimKind::TailEnd,
        ));
    }

    let (text, size_cut) = assemble_within_limit(&mut sections, limit);
    if size_cut {
        truncated = true;
    }

    let stamp = stamp_from_created_at(&meta.created_at).unwrap_or_else(time::export_stamp);
    let filename = export_filename(&meta.app, &stamp);
    let bytes = text.len();

    Ok(BuiltReport {
        meta,
        text,
        bytes,
        truncated,
        filename,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrimKind {
    Keep,
    KeepNewest,
    TailEnd,
}

fn is_trimmable(body: &str) -> bool {
    !body.is_empty() && body != "(truncated)" && body != "(none)"
}

fn trim_section_by(
    section: &mut (String, String, TrimKind),
    reduce_by: usize,
    marker: &str,
    end_marker: &str,
) {
    let target = section.1.len().saturating_sub(reduce_by);
    section.1 = if target <= marker.len() {
        "(truncated)".to_owned()
    } else {
        match section.2 {
            TrimKind::KeepNewest => {
                let (cut, _) = truncate_keep_tail(&section.1, target, marker);
                cut
            }
            TrimKind::TailEnd => {
                let keep = target.saturating_sub(end_marker.len());
                format!("{}{end_marker}", truncate_utf8_prefix(&section.1, keep))
            }
            TrimKind::Keep => return,
        }
    };
}

fn assemble_within_limit(
    sections: &mut [(String, String, TrimKind)],
    limit: usize,
) -> (String, bool) {
    let mut text = render_sections(sections);
    if text.len() <= limit {
        return (text, false);
    }

    let marker = "... (truncated)\n";
    let end_marker = "\n... (truncated)";
    let primary_log_floor = MIN_PRIMARY_LOG_BYTES.min(limit / 2);

    // Phase 1: Trim extra logs (indices 4..) and primary log (index 3) largest-first while
    // keeping a protected floor for the primary `log` section.
    loop {
        if text.len() <= limit {
            break;
        }
        let excess = text.len() - limit;
        let mut best: Option<(usize, usize)> = None; // (idx, reducible_bytes)
        for (idx, (_, body, kind)) in sections.iter().enumerate() {
            if *kind != TrimKind::KeepNewest || idx == 2 || !is_trimmable(body) {
                continue;
            }
            let floor = if idx == 3 { primary_log_floor } else { 0 };
            let reducible = body.len().saturating_sub(floor);
            if reducible == 0 {
                continue;
            }
            if best.is_none_or(|(_, best_red)| reducible > best_red) {
                best = Some((idx, reducible));
            }
        }
        let Some((idx, reducible)) = best else {
            break;
        };
        let before = sections[idx].1.len();
        let reduce = excess.min(reducible);
        trim_section_by(&mut sections[idx], reduce, marker, end_marker);
        if sections[idx].1.len() >= before {
            break;
        }
        text = render_sections(sections);
    }

    // Phase 2: Trim TailEnd extra sections (indices 4..), then context (index 1), so the
    // crash record and primary log floor survive oversized app sections.
    if text.len() > limit {
        let mut order: Vec<usize> = (4..sections.len())
            .filter(|&i| sections[i].2 == TrimKind::TailEnd)
            .collect();
        if sections.len() > 1 {
            order.push(1);
        }
        for idx in order {
            if text.len() <= limit {
                break;
            }
            let excess = text.len() - limit;
            if is_trimmable(&sections[idx].1) {
                trim_section_by(&mut sections[idx], excess, marker, end_marker);
                text = render_sections(sections);
            }
        }
    }

    // Phase 3: Only if still over budget, trim crash (index 2) and primary log (index 3).
    if text.len() > limit {
        let mut order: Vec<usize> = Vec::new();
        if sections.len() > 2 {
            order.push(2);
        }
        if sections.len() > 3 {
            order.push(3);
        }
        for idx in order {
            if text.len() <= limit {
                break;
            }
            let excess = text.len() - limit;
            if is_trimmable(&sections[idx].1) {
                trim_section_by(&mut sections[idx], excess, marker, end_marker);
                text = render_sections(sections);
            }
        }
    }

    if text.len() > limit {
        text = truncate_utf8_prefix(&text, limit).to_owned();
    }
    (text, true)
}

fn render_sections(sections: &[(String, String, TrimKind)]) -> String {
    let mut out = String::new();
    for (idx, (title, body, _)) in sections.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        out.push_str("===== ");
        out.push_str(title);
        out.push_str(" =====\n");
        out.push_str(body);
    }
    out.push('\n');
    out
}

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn sanitize_server_text(s: &str, max_chars: usize) -> String {
    let cleaned = sanitize_single_line(s);
    cleaned.trim().chars().take(max_chars).collect()
}

fn sanitize_server_id(s: &str, fallback: &str) -> String {
    let lowered: String = s
        .chars()
        .filter_map(|c| {
            let l = c.to_ascii_lowercase();
            if l.is_ascii_lowercase() || l.is_ascii_digit() || l == '-' {
                Some(l)
            } else {
                None
            }
        })
        .collect();
    let trimmed = lowered.trim_start_matches(|c: char| !c.is_ascii_lowercase());
    let capped: String = trimmed.chars().take(MAX_SERVER_ID_CHARS).collect();
    if capped.is_empty() {
        fallback.to_owned()
    } else {
        capped
    }
}

fn sanitize_server_version(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '.' | '_' | '+' | '-'))
        .take(MAX_SERVER_VERSION_CHARS)
        .collect();
    if cleaned.is_empty() {
        "0.0.0".to_owned()
    } else {
        cleaned
    }
}

fn sanitize_section_title(title: &str, home: Option<&str>) -> String {
    let redacted = redact::redact_with_home(title, home);
    let cleaned = sanitize_single_line(&redacted)
        .replace('=', " ")
        .trim()
        .to_owned();
    if cleaned.is_empty() {
        "extra".to_owned()
    } else {
        cleaned
    }
}

fn stamp_from_created_at(created_at: &str) -> Option<String> {
    let slice = created_at.get(..19)?;
    let b = slice.as_bytes();
    let ok = b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && [0..4, 5..7, 8..10, 11..13, 14..16, 17..19]
            .into_iter()
            .all(|r| b[r].iter().all(u8::is_ascii_digit));
    if !ok {
        return None;
    }
    Some(format!(
        "{}{}{}-{}{}{}",
        &slice[0..4],
        &slice[5..7],
        &slice[8..10],
        &slice[11..13],
        &slice[14..16],
        &slice[17..19]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_export_filename_and_stamp() {
        assert_eq!(
            export_filename("pinohub", "20261225-085027"),
            "pinohub-log-20261225-085027.txt"
        );
        assert_eq!(
            export_filename("../Pinohub!", "20261225-085027"),
            "inohub-log-20261225-085027.txt"
        );
        assert_eq!(
            stamp_from_created_at("2026-12-25T08:50:27+09:00").as_deref(),
            Some("20261225-085027")
        );
        assert!(stamp_from_created_at("bad").is_none());
        // Multi-byte boundary at byte 19 must not panic.
        assert!(stamp_from_created_at("あいうえおかきくけこ").is_none());
    }

    #[test]
    fn a_report_waits_for_a_held_log_lock() {
        let dir = tempfile::tempdir().unwrap();
        let log = store::SingleProcessLog::new(dir.path());
        log.info("net", "line before the report").unwrap();
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .open(log.lock_path())
            .unwrap();
        lock.try_lock().unwrap();
        let meta = ReportMeta::new("pinohub", "Pinohub", "0.1.0", "linux", "Ubuntu");
        let mut input = ReportInput::new(meta);
        input.log_source = LogSource::SingleProcess {
            dir: dir.path().to_path_buf(),
            max_bytes: 4096,
        };
        let report = std::thread::scope(|scope| {
            let report = scope.spawn(move || build_report(input));
            // longer than the deadline of a writer
            std::thread::sleep(crate::DEFAULT_LOCK_TIMEOUT * 3);
            drop(lock);
            report.join().unwrap()
        });
        let text = report.unwrap().text;
        assert!(text.contains("line before the report"), "{text}");
    }

    #[test]
    fn rejects_secrets_dir_in_report_input() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = dir.path().join("secrets");
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let secret_file = secrets.join("token.json");
        std::fs::write(&secret_file, r#"{"token":"topsecret"}"#).unwrap();

        let mut input =
            ReportInput::new(ReportMeta::new("pinohub", "Pinohub", "0.1.0", "linux", "Ubuntu"));
        input.logs_dir = Some(logs);
        input.extra_logs.push(ExtraLog::File {
            title: "leaked".to_owned(),
            path: secret_file,
            max_bytes: 1024,
        });
        assert!(matches!(
            build_report(input),
            Err(DiagError::SecretsPathForbidden(_))
        ));
    }

    #[test]
    fn rejects_non_existent_path_under_secrets_sibling() {
        use std::path::Path;
        let logs = Path::new("/tmp/app-root/logs");
        let target = Path::new("/tmp/app-root/logs/../secrets/key.pem");
        assert!(reject_secrets_path(target, Some(logs)).is_err());
    }

    #[test]
    fn normalizes_server_payload_fields() {
        let meta = ReportMeta::new("Pinohub!", "Pinohub", "v1.0 beta\n", "Android 16", "");
        let built = BuiltReport {
            meta,
            text: "===== app =====\n".to_owned(),
            bytes: 16,
            truncated: false,
            filename: "pinohub-log-20261225-085027.txt".to_owned(),
        };
        let payload = built.server_payload_with_device(
            format!("summary\nline {}", "a".repeat(250)),
            Some(&format!("Pixel 9\t{}", "b".repeat(80))),
        );
        assert_eq!(payload.app, "pinohub");
        assert_eq!(payload.version, "v1.0beta");
        assert_eq!(payload.platform, "android16");
        assert_eq!(payload.os, "unknown");
        assert_eq!(payload.summary.chars().count(), MAX_SERVER_SUMMARY_CHARS);
        assert!(!payload.summary.contains('\n'));
        let device = payload.device.unwrap();
        assert_eq!(device.chars().count(), MAX_SERVER_DEVICE_CHARS);
        assert!(!device.contains('\t'));

        let no_dev = built.server_payload("ok");
        assert!(no_dev.device.is_none());
    }
}
