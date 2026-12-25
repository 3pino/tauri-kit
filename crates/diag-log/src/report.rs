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
    /// Builds the JSON payload expected by `POST /pinohub/api/reports`.
    ///
    /// `summary` is redacted with the current environment home path.
    pub fn server_payload(&self, summary: impl Into<String>) -> ServerReportPayload {
        let redacted_summary = redact::redact(&summary.into());
        ServerReportPayload {
            schema: self.meta.schema,
            app: self.meta.app.clone(),
            version: self.meta.version.clone(),
            platform: self.meta.platform.clone(),
            os: self.meta.os.clone(),
            summary: redacted_summary,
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

/// Assembles, redacts once, and size-bounds a diagnostic report.
///
/// The returned `text` never exceeds `min(input.max_bytes, MAX_REPORT_BYTES)`.
/// Any path inside a `secrets/` directory is rejected with [`DiagError::SecretsPathForbidden`].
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

    let app_body = format!(
        "schema: {}\napp: {}\nname: {}\nversion: {}\nplatform: {}\nos: {}\ncreated_at: {}\nredacted: true",
        meta.schema,
        sanitize_single_line(&meta.app),
        sanitize_single_line(&meta.name),
        sanitize_single_line(&meta.version),
        sanitize_single_line(&meta.platform),
        sanitize_single_line(&meta.os),
        sanitize_single_line(&meta.created_at),
    );

    let context_raw = input
        .context
        .as_deref()
        .map(str::trim_end)
        .filter(|s| !s.is_empty())
        .unwrap_or("(none)");
    let context_body = redact::redact_with_home(context_raw, home);

    let mut crash_parts = Vec::new();
    if let Some(dir) = known_logs {
        let local_crash = crash::read_crash_log(dir)?;
        let trimmed = local_crash.trim_end();
        if !trimmed.is_empty() {
            crash_parts.push(trimmed.to_owned());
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
            store::SingleProcessLog::new(dir).read(max_bytes)?
        }
        LogSource::MultiProcess { dir, max_bytes } => {
            reject_secrets_path(&dir, known_logs.or(Some(&dir)))?;
            store::read_multi_dir(&dir, max_bytes)?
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
                let text = read_file_tail_checked(&path, known_logs, max_bytes)?;
                if text.starts_with("... (truncated)\n") {
                    truncated = true;
                }
                let trimmed = text.trim_end();
                let body = if trimmed.is_empty() {
                    "(none)".to_owned()
                } else {
                    redact::redact_with_home(trimmed, home)
                };
                sections.push((sanitize_section_title(&title), body, TrimKind::KeepNewest));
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
                sections.push((sanitize_section_title(&title), body, TrimKind::KeepNewest));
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
        sections.push((sanitize_section_title(&extra.title), body, TrimKind::TailEnd));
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

fn assemble_within_limit(
    sections: &mut [(String, String, TrimKind)],
    limit: usize,
) -> (String, bool) {
    let mut text = render_sections(sections);
    if text.len() <= limit {
        return (text, false);
    }

    let truncated = true;
    // Trim order: primary log (index 3), extra logs (4..), crash (2), extra sections, context (1).
    let mut order: Vec<usize> = Vec::with_capacity(sections.len());
    if sections.len() > 3 {
        order.push(3);
    }
    for (idx, (_, _, kind)) in sections.iter().enumerate().skip(4) {
        if *kind == TrimKind::KeepNewest {
            order.push(idx);
        }
    }
    if sections.len() > 2 {
        order.push(2);
    }
    for (idx, (_, _, kind)) in sections.iter().enumerate().skip(4) {
        if *kind == TrimKind::TailEnd {
            order.push(idx);
        }
    }
    if sections.len() > 1 {
        order.push(1);
    }

    let marker = "... (truncated)\n";
    let end_marker = "\n... (truncated)";
    for idx in order {
        let current_len = text.len();
        if current_len <= limit {
            break;
        }
        let excess = current_len - limit;
        let body = &sections[idx].1;
        if body.is_empty() || body == "(truncated)" || body == "(none)" {
            continue;
        }
        let target = body.len().saturating_sub(excess);
        let new_body = if target <= marker.len() {
            "(truncated)".to_owned()
        } else {
            match sections[idx].2 {
                TrimKind::KeepNewest => {
                    let (cut, _) = truncate_keep_tail(body, target, marker);
                    cut
                }
                TrimKind::TailEnd => {
                    let keep = target.saturating_sub(end_marker.len());
                    format!("{}{end_marker}", truncate_utf8_prefix(body, keep))
                }
                TrimKind::Keep => continue,
            }
        };
        sections[idx].1 = new_body;
        text = render_sections(sections);
    }

    if text.len() > limit {
        text = truncate_utf8_prefix(&text, limit).to_owned();
    }
    (text, truncated)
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

fn sanitize_section_title(title: &str) -> String {
    let cleaned = sanitize_single_line(title).replace('=', " ").trim().to_owned();
    if cleaned.is_empty() {
        "extra".to_owned()
    } else {
        cleaned
    }
}

fn stamp_from_created_at(created_at: &str) -> Option<String> {
    let b = created_at.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let slice = &created_at[..19];
    let ok = slice.as_bytes()[4] == b'-'
        && slice.as_bytes()[7] == b'-'
        && slice.as_bytes()[10] == b'T'
        && slice.as_bytes()[13] == b':'
        && slice.as_bytes()[16] == b':';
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

        let mut input = ReportInput::new(ReportMeta::new("pinohub", "Pinohub", "0.1.0", "linux", "Ubuntu"));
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
}
