//! Secret and home-directory redaction for diagnostic logs and reports.
//!
//! All redaction functions are pure, safe Rust with no panics so they can run
//! both during report generation and inside panic hooks.

use std::path::{Component, Path, PathBuf};

/// Replacement marker inserted for redacted values.
pub const REDACTED: &str = "[REDACTED]";

/// Exact secret keys matched in JSON, `key=value`, and `key: value` pairs
/// (compared after ASCII lowercasing and replacing `-` with `_`).
const EXACT_SECRET_KEYS: &[&str] = &[
    "auth_key",
    "authkey",
    "password",
    "passwd",
    "pwd",
    "secret",
    "api_secret",
    "apisecret",
    "token",
    "access_token",
    "accesstoken",
    "refresh_token",
    "refreshtoken",
    "api_key",
    "apikey",
    "cookie",
    "authorization",
    "private_key",
    "privatekey",
    "signing_key",
    "signingkey",
    "session_id",
    "sessionid",
    "username",
];

/// Suffixes matched on compound keys delimited by `_` or `-`
/// (e.g., `x-api-key`, `set-cookie`, `db_password`, `bot_token`).
const SUFFIX_SECRET_KEYS: &[&str] = &[
    "auth_key",
    "password",
    "passwd",
    "pwd",
    "secret",
    "api_secret",
    "token",
    "access_token",
    "refresh_token",
    "api_key",
    "apikey",
    "cookie",
    "authorization",
    "private_key",
    "signing_key",
    "session_id",
];

/// Query/fragment parameter names redacted inside URLs (case-insensitive, after percent-decoding).
const SENSITIVE_URL_PARAMS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "auth",
    "auth_key",
    "secret",
    "api_secret",
    "key",
    "apikey",
    "api_key",
    "password",
    "passwd",
    "pwd",
    "sig",
    "signature",
    "session",
    "session_id",
    "ticket",
    "jwt",
    "code",
    "cookie",
    "authorization",
    "private_key",
    "signing_key",
];

/// Redacts home paths (from `HOME` / `USERPROFILE`), URL credentials/query secrets,
/// secret key-value/JSON pairs, and known token formats (`Bearer`, JWT, `tskey-`).
pub fn redact(text: &str) -> String {
    let home = current_home_dir();
    redact_with_home(text, home.as_deref())
}

/// Same as [`redact`], using an explicit home directory path instead of environment variables.
///
/// Pass `None` to skip home-directory replacement.
pub fn redact_with_home(text: &str, home: Option<&str>) -> String {
    let step1 = match home {
        Some(h) => redact_home(text, h),
        None => text.to_owned(),
    };
    let step2 = redact_urls(&step1);
    let step3 = redact_key_values(&step2);
    redact_tokens(&step3)
}

/// Returns the current process's home directory from `USERPROFILE` (Windows) or `HOME` (Unix).
pub fn current_home_dir() -> Option<String> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

/// Replaces occurrences of `home` (and its `/`-normalized and JSON-escaped variants on Windows)
/// with `~`, ensuring match boundaries do not corrupt longer sibling usernames.
pub fn redact_home(text: &str, home: &str) -> String {
    let trimmed = home.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || is_filesystem_root(trimmed) {
        return text.to_owned();
    }
    let mut out = replace_path_prefix(text, trimmed, "~");
    if trimmed.contains('\\') {
        let slashed = trimmed.replace('\\', "/");
        out = replace_path_prefix(&out, &slashed, "~");
        let json_escaped = trimmed.replace('\\', "\\\\");
        out = replace_path_prefix(&out, &json_escaped, "~");
    }
    out
}

fn is_filesystem_root(path: &str) -> bool {
    if path == "/" || path == "\\" {
        return true;
    }
    let b = path.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn replace_path_prefix(text: &str, prefix: &str, replacement: &str) -> String {
    if prefix.is_empty() || !text.contains(prefix) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        let before = &rest[..pos];
        let after = &rest[pos + prefix.len()..];
        let valid_after = after.is_empty()
            || after.starts_with(['/', '\\', '"', '\'', ',', ';', ':', ')', ']', '}', '>', '?', '#'])
            || after.chars().next().is_some_and(char::is_whitespace);
        out.push_str(before);
        if valid_after {
            out.push_str(replacement);
        } else {
            out.push_str(prefix);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Checks whether `path` points inside a `secrets/` directory.
///
/// Rejects:
/// - Any path inside `<parent_of_logs>/secrets` when `known_logs_dir` ends in `logs`
/// - Any path containing `.3pino-works/<app>/secrets` or `3pino-works/<app>/secrets`
/// - Both lexically normalized and canonicalized forms (when the path exists)
pub fn is_secrets_path(path: &Path, known_logs_dir: Option<&Path>) -> bool {
    let mut candidates = vec![normalize_lexical(path)];
    if let Ok(canon) = std::fs::canonicalize(path) {
        candidates.push(canon);
    }

    let mut forbidden_roots: Vec<PathBuf> = Vec::new();
    if let Some(logs_dir) = known_logs_dir {
        let norm_logs = normalize_lexical(logs_dir);
        if is_dir_name(&norm_logs, "logs") {
            if let Some(parent) = norm_logs.parent() {
                forbidden_roots.push(parent.join("secrets"));
            }
        }
        if let Ok(canon_logs) = std::fs::canonicalize(logs_dir) {
            if is_dir_name(&canon_logs, "logs") {
                if let Some(parent) = canon_logs.parent() {
                    forbidden_roots.push(parent.join("secrets"));
                }
            }
        }
    }

    for cand in &candidates {
        for root in &forbidden_roots {
            if starts_with_ci(cand, root) {
                return true;
            }
        }
        if has_works_secrets_segment(cand) {
            return true;
        }
    }
    false
}

fn is_dir_name(path: &Path, expected: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(expected))
}

fn starts_with_ci(path: &Path, prefix: &Path) -> bool {
    let mut p_it = path.components();
    for pref in prefix.components() {
        let Some(part) = p_it.next() else {
            return false;
        };
        let a = part.as_os_str().to_string_lossy();
        let b = pref.as_os_str().to_string_lossy();
        if !a.eq_ignore_ascii_case(&b) {
            return false;
        }
    }
    true
}

fn has_works_secrets_segment(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.len() < 3 {
        return false;
    }
    for win in parts.windows(3) {
        let root = &win[0];
        let leaf = &win[2];
        if (root.eq_ignore_ascii_case(app_paths::ROOT_DIR_NAME)
            || root.eq_ignore_ascii_case(app_paths::ANDROID_ROOT_DIR_NAME))
            && leaf.eq_ignore_ascii_case("secrets")
        {
            return true;
        }
    }
    false
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Pass 2: URL credentials and sensitive query/fragment parameters
// ---------------------------------------------------------------------------

fn redact_urls(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        // Check for `<scheme>://`
        if let Some(scheme_len) = match_url_scheme_at(bytes, i) {
            let prefix_end = i + scheme_len + 3; // includes "://"
            let url_end = find_url_end(bytes, prefix_end);
            out.push_str(&text[i..prefix_end]);
            out.push_str(&sanitize_url_body(&text[prefix_end..url_end]));
            i = url_end;
            continue;
        }

        // Check for protocol-relative `//user:pass@host` (avoid matching `// comment`).
        if bytes.get(i..i + 2) == Some(b"//") && is_proto_relative_start(bytes, i) {
            let body_start = i + 2;
            let url_end = find_url_end(bytes, body_start);
            let body = &text[body_start..url_end];
            if has_userinfo(body) || body.contains(['?', '#']) {
                out.push_str("//");
                out.push_str(&sanitize_url_body(body));
                i = url_end;
                continue;
            }
        }

        let ch_len = next_char_len(text, i);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }

    out
}

fn match_url_scheme_at(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_ident_char(bytes[i - 1]) {
        return None;
    }
    if !bytes.get(i)?.is_ascii_alphabetic() {
        return None;
    }
    let mut j = i + 1;
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.') {
            j += 1;
        } else {
            break;
        }
    }
    if j - i <= 20 && bytes.get(j..j + 3) == Some(b"://") {
        Some(j - i)
    } else {
        None
    }
}

fn is_proto_relative_start(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'(' | b'=' | b'<')
}

fn find_url_end(bytes: &[u8], start: usize) -> usize {
    let mut j = start;
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_whitespace()
            || matches!(c, b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'\\' | b'`')
        {
            break;
        }
        j += 1;
    }
    j
}

fn has_userinfo(body: &str) -> bool {
    let auth_end = body.find(['/', '?', '#']).unwrap_or(body.len());
    body[..auth_end].contains('@')
}

fn sanitize_url_body(body: &str) -> String {
    let auth_end = body.find(['/', '?', '#']).unwrap_or(body.len());
    let authority = &body[..auth_end];
    let rest = &body[auth_end..];

    let mut out = String::with_capacity(body.len());
    if let Some(at_pos) = authority.rfind('@') {
        let userinfo = &authority[..at_pos];
        if !userinfo.is_empty() {
            out.push_str(REDACTED);
            out.push('@');
            out.push_str(&authority[at_pos + 1..]);
        } else {
            out.push_str(authority);
        }
    } else {
        out.push_str(authority);
    }

    // Sanitize query/fragment parameters.
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if matches!(c, b'?' | b'&' | b'#' | b';') {
            out.push(c as char);
            i += 1;
            let name_start = i;
            while i < bytes.len() && !matches!(bytes[i], b'=' | b'&' | b'#' | b'?' | b';') {
                i += 1;
            }
            let name = &rest[name_start..i];
            out.push_str(name);
            if i < bytes.len() && bytes[i] == b'=' {
                out.push('=');
                i += 1;
                let val_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'&' | b'#' | b';') {
                    i += 1;
                }
                let val = &rest[val_start..i];
                let decoded = percent_decode(name).to_ascii_lowercase();
                let normalized = decoded.replace('-', "_");
                if !val.is_empty() && SENSITIVE_URL_PARAMS.contains(&normalized.as_str()) {
                    out.push_str(REDACTED);
                } else {
                    out.push_str(val);
                }
            }
        } else {
            let ch_len = next_char_len(rest, i);
            out.push_str(&rest[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pass 3: JSON, `key=value`, and `key: value` secret masking
// ---------------------------------------------------------------------------

fn redact_key_values(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        if let Some(m) = try_match_secret_kv(text, i) {
            out.push_str(&text[i..m.val_start]);
            let raw_val = &text[m.val_start..m.val_end];
            if should_skip_value(raw_val) {
                out.push_str(raw_val);
            } else {
                out.push_str(REDACTED);
            }
            out.push_str(&text[m.val_end..m.total_end]);
            i = m.total_end;
            continue;
        }

        let ch_len = next_char_len(text, i);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }

    out
}

struct KvMatch {
    val_start: usize,
    val_end: usize,
    total_end: usize,
}

fn try_match_secret_kv(text: &str, start: usize) -> Option<KvMatch> {
    let bytes = text.as_bytes();
    let mut i = start;

    // Optional opening quote for JSON / dict keys: `"key"`, `\"key\"`, or `'key'`.
    let (quote_kind, escaped_quote) = match bytes.get(i)? {
        b'\\' if bytes.get(i + 1) == Some(&b'"') => {
            i += 2;
            (Some(b'"'), true)
        }
        b'"' => {
            i += 1;
            (Some(b'"'), false)
        }
        b'\'' => {
            i += 1;
            (Some(b'\''), false)
        }
        _ => {
            if start > 0 && is_ident_char(bytes[start - 1]) {
                return None;
            }
            (None, false)
        }
    };

    let key_start = i;
    if !bytes.get(i)?.is_ascii_alphabetic() {
        return None;
    }
    while let Some(&c) = bytes.get(i) {
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
            i += 1;
        } else {
            break;
        }
    }
    let key = &text[key_start..i];
    if !is_secret_key(key) {
        return None;
    }

    // Matching closing quote for quoted keys.
    if let Some(q) = quote_kind {
        if escaped_quote {
            if bytes.get(i..i + 2) != Some(b"\\\"") {
                return None;
            }
            i += 2;
        } else if bytes.get(i) == Some(&q) {
            i += 1;
        } else {
            return None;
        }
    }

    // Optional horizontal whitespace before `:` or `=`.
    while let Some(&c) = bytes.get(i) {
        if c == b' ' || c == b'\t' {
            i += 1;
        } else {
            break;
        }
    }

    let sep = *bytes.get(i)?;
    if sep != b':' && sep != b'=' {
        return None;
    }
    // Avoid matching `:=`, `==`, or `::` (Rust path separator).
    if sep == b':' && matches!(bytes.get(i + 1), Some(b':' | b'=')) {
        return None;
    }
    if sep == b'=' && bytes.get(i + 1) == Some(&b'=') {
        return None;
    }
    i += 1;

    // Optional horizontal whitespace after `:` or `=`.
    while let Some(&c) = bytes.get(i) {
        if c == b' ' || c == b'\t' {
            i += 1;
        } else {
            break;
        }
    }

    if i >= bytes.len() {
        return None;
    }

    // Parse value: escaped JSON string, quoted string, or unquoted value.
    if bytes.get(i..i + 2) == Some(b"\\\"") {
        let val_start = i + 2;
        let mut j = val_start;
        while j < bytes.len() {
            if bytes.get(j..j + 2) == Some(b"\\\"") {
                return Some(KvMatch {
                    val_start,
                    val_end: j,
                    total_end: j + 2,
                });
            }
            if bytes[j] == b'\n' || bytes[j] == b'\r' {
                return None;
            }
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
            } else {
                j += 1;
            }
        }
        return None;
    }

    if matches!(bytes[i], b'"' | b'\'') {
        let q = bytes[i];
        let val_start = i + 1;
        let mut j = val_start;
        while j < bytes.len() {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if bytes[j] == q {
                return Some(KvMatch {
                    val_start,
                    val_end: j,
                    total_end: j + 1,
                });
            }
            if bytes[j] == b'\n' || bytes[j] == b'\r' {
                return None;
            }
            j += 1;
        }
        return None;
    }

    let val_start = i;
    let is_header_style = sep == b':' && is_multiword_header_key(key);
    let mut j = val_start;
    while let Some(&c) = bytes.get(j) {
        if c == b'\n' || c == b'\r' || matches!(c, b'}' | b']') {
            break;
        }
        if !is_header_style
            && (c.is_ascii_whitespace()
                || matches!(c, b',' | b';' | b')' | b'&' | b'"' | b'\'' | b'>' | b'<'))
        {
            break;
        }
        j += 1;
    }

    // Trim trailing horizontal whitespace for multi-word header values.
    let mut val_end = j;
    while val_end > val_start && matches!(bytes[val_end - 1], b' ' | b'\t') {
        val_end -= 1;
    }
    if val_end == val_start {
        return None;
    }
    // For unquoted values starting with `{` or `[` (except `[REDACTED]`), leave structure intact.
    let first = bytes[val_start];
    if first == b'{' || (first == b'[' && &text[val_start..val_end] != REDACTED) {
        return None;
    }

    Some(KvMatch {
        val_start,
        val_end,
        total_end: val_end,
    })
}

fn is_secret_key(key: &str) -> bool {
    let norm = key.to_ascii_lowercase().replace('-', "_");
    if EXACT_SECRET_KEYS.contains(&norm.as_str()) {
        return true;
    }
    for &suffix in SUFFIX_SECRET_KEYS {
        if let Some(prefix) = norm.strip_suffix(suffix) {
            if prefix.ends_with('_') {
                return true;
            }
        }
    }
    false
}

fn is_multiword_header_key(key: &str) -> bool {
    let norm = key.to_ascii_lowercase().replace('-', "_");
    norm == "authorization"
        || norm.ends_with("_authorization")
        || norm == "cookie"
        || norm.ends_with("_cookie")
}

fn should_skip_value(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == REDACTED || trimmed == "***" {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "null" | "true" | "false" | "none" | "(none)" | "(unset)" | "<none>" | "<empty>" | "<omitted>"
    )
}

// ---------------------------------------------------------------------------
// Pass 4: Known standalone token formats (`Bearer`, JWT, `tskey-`)
// ---------------------------------------------------------------------------

fn redact_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        // Bearer <16+ token chars>
        if let Some(end) = match_bearer(bytes, i) {
            out.push_str(&text[i..i + 6]); // preserve original casing of "Bearer"
            out.push(' ');
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        // JWT: eyJ<10+>.eyJ<10+>.<10+>
        if let Some(end) = match_jwt(bytes, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        // Tailscale auth key: tskey-<6+ chars>
        if let Some(end) = match_tskey(bytes, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }

        let ch_len = next_char_len(text, i);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }

    out
}

fn match_bearer(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_ident_char(bytes[i - 1]) {
        return None;
    }
    let prefix = bytes.get(i..i + 6)?;
    if !prefix.eq_ignore_ascii_case(b"bearer") {
        return None;
    }
    let mut j = i + 6;
    let ws_start = j;
    while let Some(&c) = bytes.get(j) {
        if c == b' ' || c == b'\t' {
            j += 1;
        } else {
            break;
        }
    }
    if j == ws_start {
        return None;
    }
    let tok_start = j;
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
        {
            j += 1;
        } else {
            break;
        }
    }
    if j - tok_start >= 16 {
        Some(j)
    } else {
        None
    }
}

fn match_jwt(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (is_ident_char(bytes[i - 1]) || bytes[i - 1] == b'.') {
        return None;
    }
    if bytes.get(i..i + 3) != Some(b"eyJ") {
        return None;
    }
    let p1_end = scan_b64url(bytes, i + 3);
    if p1_end - (i + 3) < 10 || bytes.get(p1_end) != Some(&b'.') {
        return None;
    }
    let p2_start = p1_end + 1;
    if bytes.get(p2_start..p2_start + 3) != Some(b"eyJ") {
        return None;
    }
    let p2_end = scan_b64url(bytes, p2_start + 3);
    if p2_end - (p2_start + 3) < 10 || bytes.get(p2_end) != Some(&b'.') {
        return None;
    }
    let p3_start = p2_end + 1;
    let p3_end = scan_b64url(bytes, p3_start);
    if p3_end - p3_start < 10 {
        return None;
    }
    Some(p3_end)
}

fn match_tskey(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_ident_char(bytes[i - 1]) {
        return None;
    }
    if bytes.get(i..i + 6) != Some(b"tskey-") {
        return None;
    }
    let start = i + 6;
    let mut j = start;
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
            j += 1;
        } else {
            break;
        }
    }
    if j - start >= 6 {
        Some(j)
    } else {
        None
    }
}

fn scan_b64url(bytes: &[u8], mut j: usize) -> usize {
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
            j += 1;
        } else {
            break;
        }
    }
    j
}

fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

fn next_char_len(s: &str, idx: usize) -> usize {
    s[idx..].chars().next().map_or(1, char::len_utf8)
}
