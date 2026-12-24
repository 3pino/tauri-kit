//! Comment-preserving JSONC parsing and partial top-level updates.
//!
//! Supports `//` line comments, `/* */` block comments, trailing commas, and an optional UTF-8 BOM.

use std::fmt;
use std::path::Path;
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde_json::Value;

/// Serializes concurrent `update_file` calls within the same process.
static UPDATE_LOCK: Mutex<()> = Mutex::new(());

/// Errors returned by JSONC parsing and update helpers.
#[derive(Debug)]
pub enum JsoncError {
    /// Input bytes are not valid UTF-8.
    InvalidUtf8,
    /// Syntax error in JSONC (including an unterminated block comment).
    Syntax(String),
    /// Root JSON value is not an object (`{ ... }`).
    NotAnObject,
    /// Underlying filesystem error.
    Io(std::io::Error),
}

impl fmt::Display for JsoncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => write!(f, "JSONC file is not valid UTF-8"),
            Self::Syntax(msg) => write!(f, "{msg}"),
            Self::NotAnObject => write!(f, "expected a JSON object at top level"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for JsoncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for JsoncError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Replaces `//` comments, `/* */` comments, and trailing commas with ASCII spaces while keeping
/// every line break (`\n`, `\r`) and every other byte at its original offset.
///
/// Returns [`JsoncError::Syntax`] if a `/*` block comment is unterminated.
pub(crate) fn blank_jsonc(text: &str) -> Result<String, JsoncError> {
    let mut out = blank_comments(text)?.into_bytes();
    let mut at = 0usize;
    let mut last_comma: Option<usize> = None;

    while at < out.len() {
        match out[at] {
            b'"' => {
                last_comma = None;
                at = skip_string(&out, at);
            }
            b',' => {
                last_comma = Some(at);
                at += 1;
            }
            b'}' | b']' => {
                if let Some(pos) = last_comma.take() {
                    out[pos] = b' ';
                }
                at += 1;
            }
            b if b.is_ascii_whitespace() => at += 1,
            _ => {
                last_comma = None;
                at += 1;
            }
        }
    }

    String::from_utf8(out).map_err(|_| JsoncError::InvalidUtf8)
}

/// Replaces `//` and `/* */` comments with ASCII spaces while keeping trailing commas and line breaks.
fn blank_comments(text: &str) -> Result<String, JsoncError> {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut at = 0usize;

    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                at = skip_string(bytes, at);
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    if out[at] != b'\r' {
                        out[at] = b' ';
                    }
                    at += 1;
                }
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let start = at;
                at += 2;
                let mut closed = false;
                while at < bytes.len() {
                    if bytes[at] == b'*' && bytes.get(at + 1) == Some(&b'/') {
                        at += 2;
                        closed = true;
                        break;
                    }
                    at += 1;
                }
                if !closed {
                    return Err(JsoncError::Syntax("unterminated block comment".into()));
                }
                for b in &mut out[start..at] {
                    if *b != b'\n' && *b != b'\r' {
                        *b = b' ';
                    }
                }
            }
            _ => at += 1,
        }
    }

    // All replaced bytes are ASCII (< 0x80) and only replaced ASCII tokens, so UTF-8 validity holds.
    String::from_utf8(out).map_err(|_| JsoncError::InvalidUtf8)
}

/// Parses JSONC bytes into a [`serde_json::Value`].
pub fn parse_value(bytes: &[u8]) -> Result<Value, JsoncError> {
    let text = std::str::from_utf8(bytes).map_err(|_| JsoncError::InvalidUtf8)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let blanked = blank_jsonc(text)?;
    serde_json::from_str(&blanked).map_err(|e| JsoncError::Syntax(e.to_string()))
}

/// Parses JSONC bytes into a typed value `T`.
///
/// Note: `serde` error messages may include field values on type mismatch; do not use on secret files.
pub fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, JsoncError> {
    let value = parse_value(bytes)?;
    serde_json::from_value(value).map_err(|e| JsoncError::Syntax(e.to_string()))
}

/// Sets a single top-level field of a JSONC object while preserving comments, layout, BOM, and
/// line endings of all other entries.
///
/// - Comment-only input (containing at least one `//` or `/* */` comment) is treated as `{}`
///   with existing comments preserved.
/// - Empty (0-byte) or whitespace-only input returns [`JsoncError::Syntax`] so an editor truncating
///   a file mid-save is never overwritten with a single key.
/// - If the field already holds an equal JSON value, the input is returned unchanged byte-for-byte
///   (preserving nested comments and key order).
/// - When an object or array value changes, comments inside that replaced value are removed and
///   nested keys may be reordered.
///
/// The returned text is re-parsed before returning so a partial update can never emit invalid JSONC.
pub fn set_field(text: &str, field: &str, value: &Value) -> Result<String, JsoncError> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    if body.trim().is_empty() {
        return Err(JsoncError::Syntax("empty JSONC input".into()));
    }
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    // Keep trailing commas in the scan view so appending does not emit a duplicate comma.
    let blank = blank_comments(body)?;

    if blank.trim().is_empty() {
        let key = serde_json::to_string(field).map_err(|e| JsoncError::Syntax(e.to_string()))?;
        let raw_value = format_value(value, "  ", eol)?;
        let mut out = String::from(body);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push('{');
        out.push_str(eol);
        out.push_str("  ");
        out.push_str(&key);
        out.push_str(": ");
        out.push_str(&raw_value);
        out.push_str(eol);
        out.push('}');
        out.push_str(eol);
        let result = format!("{bom}{out}");
        let _ = parse_value(result.as_bytes())?;
        return Ok(result);
    }

    let parsed = parse_value(body.as_bytes())?;
    let obj = parsed.as_object().ok_or(JsoncError::NotAnObject)?;
    if obj.get(field) == Some(value) {
        return Ok(text.to_owned());
    }

    let scan = scan_top_level(&blank, field)?;
    let indent = scan.indent.as_deref().unwrap_or("  ");
    let raw_value = format_value(value, indent, eol)?;

    let out = if let Some((start, end)) = scan.found {
        let mut s = String::with_capacity(body.len() + raw_value.len());
        s.push_str(&body[..start]);
        s.push_str(&raw_value);
        s.push_str(&body[end..]);
        s
    } else {
        let _close = scan.close_brace.ok_or(JsoncError::NotAnObject)?;
        let key = serde_json::to_string(field).map_err(|e| JsoncError::Syntax(e.to_string()))?;
        insert_top_level_field(
            body,
            &blank,
            &scan,
            &NewField {
                key: &key,
                raw_value: &raw_value,
                indent,
                eol,
            },
        )
    };

    let result = format!("{bom}{out}");
    // Safety net: verify the updated document still parses cleanly.
    let _ = parse_value(result.as_bytes())?;
    Ok(result)
}

/// Reads `path`, updates a single top-level field preserving comments, atomically writes the file
/// back if changed, and returns the updated text (so callers can record it with a file watcher).
///
/// - If `path` does not exist yet (`NotFound`), it is created as a new JSON object with `field`.
/// - If `path` is 0 bytes or whitespace-only, returns [`JsoncError::Syntax`] without writing.
/// - Serialized in-process and re-checked immediately before rename to minimize races with
///   external editors. Apps using `tauri_kit::config_watch::ConfigWatcher` should write through
///   `ConfigWatcher::update_jsonc_field` instead so concurrent external edits are never swallowed.
pub fn update_file(path: &Path, field: &str, value: &Value) -> Result<String, JsoncError> {
    let _guard = UPDATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for _ in 0..3 {
        let bytes = match std::fs::read(path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let text = match bytes.as_deref() {
            Some(b) => std::str::from_utf8(b).map_err(|_| JsoncError::InvalidUtf8)?,
            None => "{}\n",
        };
        let updated = set_field(text, field, value)?;
        if bytes.is_some() && updated == text {
            return Ok(updated);
        }
        match crate::fs::atomic_write_if_unchanged(path, bytes.as_deref(), updated.as_bytes())? {
            crate::fs::WriteIfUnchanged::Written => return Ok(updated),
            crate::fs::WriteIfUnchanged::Changed => continue,
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::Interrupted,
        "file kept changing concurrently while updating",
    )
    .into())
}

struct TopLevelScan {
    found: Option<(usize, usize)>,
    last_value_end: Option<usize>,
    close_brace: Option<usize>,
    indent: Option<String>,
}

fn format_value(value: &Value, indent: &str, eol: &str) -> Result<String, JsoncError> {
    let pretty =
        serde_json::to_string_pretty(value).map_err(|e| JsoncError::Syntax(e.to_string()))?;
    if !pretty.contains('\n') {
        return Ok(pretty);
    }
    let replacement = format!("{eol}{indent}");
    Ok(pretty.replace('\n', &replacement))
}

struct NewField<'a> {
    key: &'a str,
    raw_value: &'a str,
    indent: &'a str,
    eol: &'a str,
}

fn insert_top_level_field(
    body: &str,
    blank: &str,
    scan: &TopLevelScan,
    field: &NewField<'_>,
) -> String {
    let close = scan.close_brace.expect("checked by caller");
    let NewField {
        key,
        raw_value,
        indent,
        eol,
    } = *field;
    let mut insert_at = close;
    let before_close = &body[..close];
    let has_line_break_before_close = before_close
        .rfind('\n')
        .is_some_and(|nl| body[nl + 1..close].bytes().all(|b| b == b' ' || b == b'\t'));
    if has_line_break_before_close {
        while insert_at > 0 && matches!(body.as_bytes()[insert_at - 1], b' ' | b'\t') {
            insert_at -= 1;
        }
    }

    let mut out = String::with_capacity(body.len() + key.len() + raw_value.len() + 16);
    if let Some(last_end) = scan.last_value_end {
        let already_has_comma = blank.as_bytes()[last_end..close].contains(&b',');
        if already_has_comma {
            out.push_str(&body[..insert_at]);
        } else {
            // Put the comma right after the last value so any trailing inline comment stays intact.
            out.push_str(&body[..last_end]);
            out.push(',');
            out.push_str(&body[last_end..insert_at]);
        }
        if !has_line_break_before_close {
            out.push_str(eol);
        }
        out.push_str(indent);
        out.push_str(key);
        out.push_str(": ");
        out.push_str(raw_value);
        out.push_str(eol);
        out.push_str(&body[insert_at..]);
    } else {
        out.push_str(&body[..insert_at]);
        if !has_line_break_before_close {
            out.push_str(eol);
        }
        out.push_str(indent);
        out.push_str(key);
        out.push_str(": ");
        out.push_str(raw_value);
        out.push_str(eol);
        out.push_str(&body[insert_at..]);
    }
    out
}

fn scan_top_level(blank: &str, field: &str) -> Result<TopLevelScan, JsoncError> {
    let bytes = blank.as_bytes();
    let mut depth = 0usize;
    let mut at = 0usize;
    let mut found = None;
    let mut last_value_end = None;
    let mut close_brace = None;
    let mut indent = None;

    while at < bytes.len() {
        match bytes[at] {
            b'{' => {
                depth += 1;
                at += 1;
            }
            b'[' => {
                depth += 1;
                at += 1;
            }
            b'}' => {
                if depth == 1 {
                    close_brace = Some(at);
                    break;
                }
                depth = depth.saturating_sub(1);
                at += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                at += 1;
            }
            b'"' if depth == 1 => {
                let key_start = at;
                at = skip_string(bytes, at);
                let key_raw = &blank[key_start..at];
                let key: String = serde_json::from_str(key_raw)
                    .map_err(|e| JsoncError::Syntax(e.to_string()))?;

                if indent.is_none() {
                    if let Some(nl) = blank[..key_start].rfind('\n') {
                        let prefix = &blank[nl + 1..key_start];
                        if !prefix.is_empty() && prefix.bytes().all(|b| b == b' ' || b == b'\t') {
                            indent = Some(prefix.to_owned());
                        }
                    }
                }

                let mut after = at;
                while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                    after += 1;
                }
                if bytes.get(after) == Some(&b':') {
                    let mut val_start = after + 1;
                    while val_start < bytes.len() && bytes[val_start].is_ascii_whitespace() {
                        val_start += 1;
                    }
                    let end = scan_value_end(bytes, val_start);
                    let mut val_end = end;
                    while val_end > val_start && bytes[val_end - 1].is_ascii_whitespace() {
                        val_end -= 1;
                    }
                    if key == field {
                        found = Some((val_start, val_end));
                    }
                    last_value_end = Some(val_end);
                    at = end;
                }
            }
            b'"' => {
                at = skip_string(bytes, at);
            }
            _ => at += 1,
        }
    }

    Ok(TopLevelScan {
        found,
        last_value_end,
        close_brace,
        indent,
    })
}

fn skip_string(bytes: &[u8], start: usize) -> usize {
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at = (at + 2).min(bytes.len()),
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

fn scan_value_end(bytes: &[u8], start: usize) -> usize {
    let mut at = start;
    let mut level = 0usize;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => at = skip_string(bytes, at),
            b'{' | b'[' => {
                level += 1;
                at += 1;
            }
            b'}' | b']' => {
                if level == 0 {
                    return at;
                }
                level -= 1;
                at += 1;
            }
            b',' if level == 0 => return at,
            _ => at += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_comments_trailing_commas_and_bom() {
        let raw = "\u{feff}{\n  // URL comment\n  \"url\": \"https://example.com\", /* block\n  comment */\n  \"list\": [1, 2, /* keep */],\n}\n";
        let v = parse_value(raw.as_bytes()).unwrap();
        assert_eq!(v["url"], "https://example.com");
        assert_eq!(v["list"], json!([1, 2]));
    }

    #[test]
    fn rejects_unterminated_block_comment_and_bad_utf8() {
        assert!(matches!(blank_jsonc("{ /* unclosed"), Err(JsoncError::Syntax(_))));
        assert!(matches!(parse_value(&[0xff, 0xfe]), Err(JsoncError::InvalidUtf8)));
    }

    #[test]
    fn updates_existing_field_preserving_comments_and_utf8() {
        let raw = "\u{feff}{\n  // サーバー設定\n  \"server_url\": \"http://old\", // inline\n  /* 他の設定 */\n  \"enabled\": true,\n}\n";
        let updated = set_field(raw, "server_url", &json!("http://new:8100")).unwrap();
        assert!(updated.starts_with('\u{feff}'));
        assert!(updated.contains("// サーバー設定"));
        assert!(updated.contains("// inline"));
        assert!(updated.contains("/* 他の設定 */"));
        assert!(updated.contains("\"enabled\": true,"));
        let parsed = parse_value(updated.as_bytes()).unwrap();
        assert_eq!(parsed["server_url"], "http://new:8100");
        assert_eq!(parsed["enabled"], true);
    }

    #[test]
    fn appends_new_field_with_or_without_trailing_comma_and_inline_comment() {
        let no_comma = "{\n  \"a\": 1 // keep\n}\n";
        let out = set_field(no_comma, "b", &json!({"nested": [1, 2]})).unwrap();
        assert!(out.contains("\"a\": 1, // keep"));
        assert_eq!(parse_value(out.as_bytes()).unwrap()["b"], json!({"nested": [1, 2]}));

        let with_comma = "{\n  \"a\": 1, // keep\n}\n";
        let out = set_field(with_comma, "b", &json!(2)).unwrap();
        assert!(!out.contains(",,"));
        assert!(out.contains("// keep"));
        assert_eq!(parse_value(out.as_bytes()).unwrap()["b"], json!(2));

        let empty = "{}\n";
        let out = set_field(empty, "a", &json!("ok")).unwrap();
        assert_eq!(parse_value(out.as_bytes()).unwrap()["a"], json!("ok"));

        let escaped = "{ \"a\\u0020b\": 1 }\n";
        let out = set_field(escaped, "a b", &json!(42)).unwrap();
        assert_eq!(parse_value(out.as_bytes()).unwrap()["a b"], json!(42));
    }

    #[test]
    fn preserves_crlf_and_rejects_non_object() {
        let crlf = "{\r\n  \"a\": 1\r\n}\r\n";
        let out = set_field(crlf, "b", &json!(2)).unwrap();
        assert!(out.contains("\r\n"));
        assert!(matches!(set_field("[1, 2]", "a", &json!(1)), Err(JsoncError::NotAnObject)));
    }

    #[test]
    fn unchanged_value_preserves_exact_bytes_including_nested_comments() {
        let raw = "\u{feff}{\n  \"nested\": {\n    // keep inner comment\n    \"z\": 2,\n    \"a\": 1, // trailing\n  },\n}\n";
        let updated = set_field(raw, "nested", &json!({ "a": 1, "z": 2 })).unwrap();
        assert_eq!(updated, raw);
    }

    #[test]
    fn rejects_empty_and_whitespace_only_and_handles_comments_and_missing_file() {
        // N4: 0-byte or whitespace-only must error so truncated files mid-save are never clobbered.
        assert!(matches!(set_field("", "theme", &json!("dark")), Err(JsoncError::Syntax(_))));
        assert!(matches!(
            set_field("  \n\t\r\n", "theme", &json!("dark")),
            Err(JsoncError::Syntax(_))
        ));
        assert!(matches!(
            set_field("\u{feff}   \n", "theme", &json!("dark")),
            Err(JsoncError::Syntax(_))
        ));

        let commented = "// header comment\n/* block */\n";
        let from_commented = set_field(commented, "theme", &json!("light")).unwrap();
        assert!(from_commented.contains("// header comment"));
        assert!(from_commented.contains("/* block */"));
        assert_eq!(parse_value(from_commented.as_bytes()).unwrap()["theme"], json!("light"));

        let bom_comment = "\u{feff}// no newline";
        let from_bom = set_field(bom_comment, "k", &json!(true)).unwrap();
        assert!(from_bom.starts_with('\u{feff}'));
        assert!(from_bom.contains("// no newline"));
        assert_eq!(parse_value(from_bom.as_bytes()).unwrap()["k"], json!(true));

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("new-settings.jsonc");
        let created = update_file(&missing, "theme", &json!("dark")).unwrap();
        assert_eq!(parse_value(created.as_bytes()).unwrap()["theme"], json!("dark"));
        assert_eq!(
            parse_value(&std::fs::read(&missing).unwrap()).unwrap()["theme"],
            json!("dark")
        );

        let truncated = dir.path().join("truncated.jsonc");
        std::fs::write(&truncated, b"").unwrap();
        assert!(matches!(
            update_file(&truncated, "theme", &json!("dark")),
            Err(JsoncError::Syntax(_))
        ));
        assert_eq!(std::fs::read(&truncated).unwrap(), b"");
    }

    #[test]
    fn concurrent_update_file_keeps_all_keys() {
        let dir = tempfile::tempdir().unwrap();
        for round in 0..20 {
            let path = dir.path().join(format!("settings-{round}.jsonc"));
            std::fs::write(&path, "{}\n").unwrap();

            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let handles: Vec<_> = (0..4)
                .map(|idx| {
                    let p = path.clone();
                    let b = std::sync::Arc::clone(&barrier);
                    std::thread::spawn(move || {
                        b.wait();
                        update_file(&p, &format!("k{idx}"), &json!(idx)).unwrap();
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }

            let parsed = parse_value(&std::fs::read(&path).unwrap()).unwrap();
            for idx in 0..4 {
                assert_eq!(parsed[format!("k{idx}")], json!(idx), "round {round} lost k{idx}");
            }
        }
    }
}
