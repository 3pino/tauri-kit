//! Secret and home-directory redaction for diagnostic logs and reports.
//!
//! All redaction functions are pure, safe Rust designed not to panic so they can run
//! both during log/report generation and inside panic hooks.

use std::path::{Component, Path, PathBuf};

/// Replacement marker inserted for redacted values.
pub const REDACTED: &str = "[REDACTED]";

/// Exact secret keys matched in JSON, `key=value`, and `key: value` pairs
/// (compared after camelCase splitting, ASCII lowercasing, and replacing `-` with `_`).
const EXACT_SECRET_KEYS: &[&str] = &[
    "auth_key",
    "authkey",
    "auth_keys",
    "password",
    "passwords",
    "pgpassword",
    "passwd",
    "pwd",
    "passphrase",
    "secret",
    "secrets",
    "api_secret",
    "apisecret",
    "secret_key",
    "secret_access_key",
    "access_key",
    "access_keys",
    "token",
    "tokens",
    "access_token",
    "accesstoken",
    "refresh_token",
    "refreshtoken",
    "id_token",
    "session_token",
    "device_token",
    "api_key",
    "api_keys",
    "apikey",
    "apikeys",
    "cookie",
    "authorization",
    "private_key",
    "privatekey",
    "private_node_key",
    "private_machine_key",
    "signing_key",
    "signingkey",
    "credential",
    "credentials",
    "session_id",
    "sessionid",
    "username",
    "exit_user",
];

/// Suffixes matched on compound keys delimited by `_`
/// (e.g., `x-api-key`, `set-cookie`, `db_password`, `exitPassword`, `TS_AUTHKEY`).
const SUFFIX_SECRET_KEYS: &[&str] = &[
    "auth_key",
    "authkey",
    "auth_keys",
    "password",
    "passwords",
    "pgpassword",
    "passwd",
    "pwd",
    "passphrase",
    "secret",
    "secrets",
    "api_secret",
    "secret_key",
    "secret_access_key",
    "access_key",
    "access_keys",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "session_token",
    "device_token",
    "api_key",
    "api_keys",
    "apikey",
    "apikeys",
    "cookie",
    "authorization",
    "private_key",
    "private_node_key",
    "private_machine_key",
    "signing_key",
    "credential",
    "credentials",
    "session_id",
    "exit_user",
];

/// Query/fragment parameter names redacted inside URLs (case-insensitive, after percent-decoding).
const SENSITIVE_URL_PARAMS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "session_token",
    "device_token",
    "auth",
    "auth_key",
    "authkey",
    "secret",
    "api_secret",
    "key",
    "apikey",
    "api_key",
    "access_key",
    "password",
    "pgpassword",
    "passwd",
    "pwd",
    "passphrase",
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
    "credential",
];

/// Non-credential field prefixes before `:` that commonly precede `@` in logs
/// (e.g., `from:alice@example.com`, `pkg:npm@1.2.3`, `device:pixel@tailnet.ts.net`).
const SCHEMELESS_SKIP_PREFIXES: &[&str] = &[
    "mailto", "http", "https", "from", "to", "cc", "bcc", "sender", "contact", "mail", "email",
    "author", "owner", "pkg", "package", "device", "node", "peer", "host", "git", "branch", "ref",
    "tag",
];

/// Redacts PEM private keys, home paths (from `HOME` / `USERPROFILE`), URL credentials/query
/// secrets (including Tailscale login URLs), secret key-value/JSON/YAML/Debug pairs,
/// and known token formats (`Bearer`, `Basic`, JWT, `tskey-`, `privkey:`).
pub fn redact(text: &str) -> String {
    let home = current_home_dir();
    redact_with_home(text, home.as_deref())
}

/// Same as [`redact`], using an explicit home directory path instead of environment variables.
///
/// Pass `None` to skip home-directory replacement.
pub fn redact_with_home(text: &str, home: Option<&str>) -> String {
    let mut out = redact_pem_blocks(text);
    if let Some(h) = home {
        out = redact_home(&out, h);
    }
    // Each `may_contain_*` is a cheap necessary condition for its pass to change anything, so ordinary lines
    // skip the byte-by-byte passes. Keep them in step with the passes (see `skipping_passes_changes_nothing`).
    if may_contain_url_secret(&out) {
        out = redact_urls(&out);
    }
    if may_contain_secret_pair(&out) {
        out = redact_key_values(&out);
    }
    if may_contain_token(&out) {
        out = redact_tokens(&out);
    }
    out
}

/// Userinfo needs `@`, a query or fragment parameter needs `=`, and a Tailscale login code needs `/a/`.
fn may_contain_url_secret(text: &str) -> bool {
    text.bytes().any(|c| matches!(c, b'@' | b'=')) || text.contains("/a/")
}

/// Every key in [`EXACT_SECRET_KEYS`] and [`SUFFIX_SECRET_KEYS`] contains one of these.
const SECRET_KEY_STEMS: &[&str] = &[
    "auth",
    "cookie",
    "credential",
    "key",
    "pass",
    "pwd",
    "secret",
    "session",
    "token",
    "user",
];

/// A secret pair needs a `:` or `=` separator and a secret key.
fn may_contain_secret_pair(text: &str) -> bool {
    text.bytes().any(|c| matches!(c, b':' | b'='))
        && SECRET_KEY_STEMS
            .iter()
            .any(|stem| contains_ignore_ascii_case(text, stem))
}

fn may_contain_token(text: &str) -> bool {
    text.contains("eyJ")
        || text.contains("tskey-")
        || text.contains("Basic")
        || contains_ignore_ascii_case(text, "bearer")
        || contains_ignore_ascii_case(text, "privkey:")
}

/// `needle` must be non-empty lowercase ASCII.
fn contains_ignore_ascii_case(text: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    let first = needle[0];
    text.as_bytes()
        .windows(needle.len())
        .any(|w| w[0].to_ascii_lowercase() == first && w.eq_ignore_ascii_case(needle))
}

/// Returns the current process's home directory from `USERPROFILE` (Windows) or `HOME` (Unix).
pub fn current_home_dir() -> Option<String> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Pass 1: PEM private key blocks (multi-line or truncated)
// ---------------------------------------------------------------------------

fn redact_pem_blocks(text: &str) -> String {
    const BEGIN_MARKER: &str = "-----BEGIN ";
    const END_MARKER: &str = "-----END ";

    if !text.contains(BEGIN_MARKER) {
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(pos) = rest.find(BEGIN_MARKER) {
        let after_begin = &rest[pos + BEGIN_MARKER.len()..];
        let header_end_rel = after_begin.find('\n').unwrap_or(after_begin.len());
        let header_line = &after_begin[..header_end_rel];
        let label_part = header_line.split("-----").next().unwrap_or(header_line);

        if !label_part.to_ascii_uppercase().contains("PRIVATE KEY") {
            let advance = pos + BEGIN_MARKER.len();
            out.push_str(&rest[..advance]);
            rest = &rest[advance..];
            continue;
        }

        out.push_str(&rest[..pos]);
        out.push_str(REDACTED);

        // Header truncated before closing `-----`: redact only to the end of this line.
        let Some(close) = header_line.find("-----") else {
            let line_end = pos + BEGIN_MARKER.len() + header_end_rel;
            let trimmed_end = line_end_without_cr(rest, line_end);
            rest = &rest[trimmed_end..];
            continue;
        };

        let after_header_marker = pos + BEGIN_MARKER.len() + close + 5;
        let same_line_tail = &rest[after_header_marker..pos + BEGIN_MARKER.len() + header_end_rel];

        // If non-whitespace text follows on the same line (e.g. prose like
        // `pem parse: expected -----BEGIN PRIVATE KEY----- header`, or a single-line PEM),
        // stay on this line so subsequent unrelated log lines are never swallowed.
        if !same_line_tail.trim_end_matches('\r').trim().is_empty() {
            if let Some(end_offset) = find_end_marker_in_line(same_line_tail, END_MARKER) {
                rest = &rest[after_header_marker + end_offset..];
            } else {
                let line_end = pos + BEGIN_MARKER.len() + header_end_rel;
                let trimmed_end = line_end_without_cr(rest, line_end);
                rest = &rest[trimmed_end..];
            }
            continue;
        }

        // Standard multi-line PEM block: consume base64/header lines until matching END marker,
        // stopping before any non-PEM line so an orphan BEGIN never wipes later logs.
        let body_start = pos + BEGIN_MARKER.len() + header_end_rel;
        let bytes = rest.as_bytes();
        let mut cursor = body_start;
        let mut end_pos = body_start;

        while cursor < bytes.len() {
            let nl_start = cursor;
            while cursor < bytes.len() && matches!(bytes[cursor], b'\n' | b'\r') {
                cursor += 1;
            }
            if cursor >= bytes.len() {
                break;
            }
            let line_start = cursor;
            let line_end = find_line_end(bytes, line_start);
            let line = &rest[line_start..line_end];

            if let Some(end_marker_rel) = find_end_marker_in_line(line, END_MARKER) {
                end_pos = line_start + end_marker_rel;
                break;
            }
            if line.trim().is_empty() {
                // Only keep blank lines if a PEM body/END line follows.
                let _ = nl_start;
                cursor = line_end;
                continue;
            }
            if is_pem_body_line(line) {
                end_pos = line_end;
                cursor = line_end;
                continue;
            }
            // Unrelated line reached without seeing END: stop before it.
            break;
        }

        rest = &rest[end_pos..];
    }

    out.push_str(rest);
    out
}

fn line_end_without_cr(s: &str, end: usize) -> usize {
    if end > 0 && s.as_bytes().get(end - 1) == Some(&b'\r') {
        end - 1
    } else {
        end
    }
}

fn find_end_marker_in_line(line: &str, end_marker: &str) -> Option<usize> {
    let pos = line.find(end_marker)?;
    let after = &line[pos + end_marker.len()..];
    let label = after.split("-----").next().unwrap_or(after);
    if !label.to_ascii_uppercase().contains("PRIVATE KEY") {
        return None;
    }
    if let Some(close) = after.find("-----") {
        Some(pos + end_marker.len() + close + 5)
    } else {
        Some(line.trim_end_matches('\r').len())
    }
}

fn is_pem_body_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    // PEM header fields (RFC 1421 / OpenSSH / PGP armor).
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("PROC-TYPE:")
        || upper.starts_with("DEK-INFO:")
        || upper.starts_with("VERSION:")
        || upper.starts_with("COMMENT:")
        || upper.starts_with("HASH:")
        || upper.starts_with("CIPHER:")
    {
        return true;
    }
    // Contiguous base64/base64url body line with no internal whitespace.
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
}

// ---------------------------------------------------------------------------
// Pass 2: Home directory path replacement
// ---------------------------------------------------------------------------

/// Replaces occurrences of `home` (including `/`-normalized, JSON-escaped, double-JSON-escaped,
/// and percent-encoded variants) with `~`.
///
/// On Windows paths, ASCII letters match case-insensitively. A match is skipped only when the
/// immediately following character is an ASCII letter, digit, `_`, or `-` so sibling usernames
/// (e.g. `alice2`) are preserved while non-ASCII suffixes (e.g. `山田のフォルダ`) are replaced.
pub fn redact_home(text: &str, home: &str) -> String {
    let trimmed = home.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || is_filesystem_root(trimmed) {
        return text.to_owned();
    }
    // Every variant of a home path that has a separator also has one (percent-encoding keeps `/`).
    if trimmed.contains(['/', '\\']) && !text.contains(['/', '\\']) {
        return text.to_owned();
    }
    replace_home_variants(text, trimmed)
}

/// The replacement itself, for a `trimmed` home without trailing separators.
fn replace_home_variants(text: &str, trimmed: &str) -> String {

    let is_windows = trimmed.contains('\\')
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':');

    let mut variants: Vec<(String, bool)> = Vec::new();
    let push_unique = |list: &mut Vec<(String, bool)>, s: String, ci: bool| {
        if !s.is_empty() && !list.iter().any(|(existing, eci)| existing == &s && *eci == ci) {
            list.push((s, ci));
        }
    };

    if is_windows {
        let slashed = trimmed.replace('\\', "/");
        push_unique(&mut variants, trimmed.replace('\\', "\\\\\\\\"), true);
        push_unique(&mut variants, trimmed.replace('\\', "\\\\"), true);
        push_unique(&mut variants, trimmed.to_owned(), true);
        push_unique(&mut variants, slashed.clone(), true);
        let pct_slash = percent_encode_path(&slashed);
        push_unique(&mut variants, pct_slash, true);
    } else {
        push_unique(&mut variants, trimmed.to_owned(), false);
        let pct = percent_encode_path(trimmed);
        if pct != trimmed {
            push_unique(&mut variants, pct, true);
        }
    }

    // Replace longest variants first so double-escaped JSON matches before single-escaped forms.
    variants.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));

    let mut out = text.to_owned();
    for (variant, ascii_ci) in variants {
        out = replace_path_prefix(&out, &variant, "~", ascii_ci);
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

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

fn hex_upper(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'A' + (n - 10)) as char,
        _ => '0',
    }
}

fn replace_path_prefix(text: &str, prefix: &str, replacement: &str, ascii_ci: bool) -> String {
    if prefix.is_empty() || text.len() < prefix.len() {
        return text.to_owned();
    }
    if !ascii_ci && !text.contains(prefix) {
        return text.to_owned();
    }

    let t_bytes = text.as_bytes();
    let p_bytes = prefix.as_bytes();
    let p_len = p_bytes.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut last_emit = 0usize;

    while i + p_len <= t_bytes.len() {
        let matched = if ascii_ci {
            t_bytes[i..i + p_len].eq_ignore_ascii_case(p_bytes)
        } else {
            &t_bytes[i..i + p_len] == p_bytes
        };
        if matched && text.is_char_boundary(i) && text.is_char_boundary(i + p_len) {
            let after = &text[i + p_len..];
            let continues_ident = after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !continues_ident {
                out.push_str(&text[last_emit..i]);
                out.push_str(replacement);
                i += p_len;
                last_emit = i;
                continue;
            }
        }
        i += next_char_len(text, i);
    }

    if last_emit == 0 {
        return text.to_owned();
    }
    out.push_str(&text[last_emit..]);
    out
}

// ---------------------------------------------------------------------------
// Secrets path guard
// ---------------------------------------------------------------------------

/// Checks whether `path` points inside a `secrets/` directory.
///
/// Rejects:
/// - Any path inside `<parent_of_logs>/secrets` when `known_logs_dir` ends in `logs`, and inside
///   `<parent_of_app>/secrets` when those logs are in `app/logs`
/// - Any path inside `<THREEPINO_WORKS_HOME>/<app>/secrets` or `.../<app>/app/secrets`
/// - Any path containing `.3pino-works/<app>/secrets` or `3pino-works/<app>/secrets`, also with `app/` before
///   `secrets`
/// - Both lexically normalized and resolved forms; for a path that does not exist yet, symlinks in its
///   existing part are resolved, so nothing is created through a symlink into `secrets/`
pub fn is_secrets_path(path: &Path, known_logs_dir: Option<&Path>) -> bool {
    let mut candidates = vec![normalize_lexical(path)];
    let canon_path = resolve_existing_prefix(path);
    candidates.extend(canon_path.clone());

    let mut forbidden_roots: Vec<PathBuf> = Vec::new();
    if let Some(logs_dir) = known_logs_dir {
        let norm_logs = normalize_lexical(logs_dir);
        if is_dir_name(&norm_logs, "logs") {
            forbidden_roots.extend(secrets_beside(&norm_logs));
        }
        // the writers pass the logs directory as both arguments: resolve it only once
        let canon_logs = if logs_dir == path {
            canon_path
        } else {
            resolve_existing_prefix(logs_dir)
        };
        if let Some(canon_logs) = canon_logs {
            if is_dir_name(&canon_logs, "logs") {
                forbidden_roots.extend(secrets_beside(&canon_logs));
            }
        }
    }

    let mut works_roots: Vec<PathBuf> = Vec::new();
    if let Some(raw_home) = std::env::var_os(app_paths::HOME_ENV).filter(|v| !v.is_empty()) {
        let root = PathBuf::from(raw_home);
        if root.is_absolute() {
            works_roots.push(normalize_lexical(&root));
            if let Ok(canon_root) = std::fs::canonicalize(&root) {
                works_roots.push(canon_root);
            }
        }
    }

    for cand in &candidates {
        for root in &forbidden_roots {
            if starts_with_ci(cand, root) {
                return true;
            }
        }
        for root in &works_roots {
            if is_under_works_root_secrets(cand, root) {
                return true;
            }
        }
        if has_works_secrets_segment(cand) {
            return true;
        }
    }
    false
}

/// Canonicalizes the longest existing part of `path` and appends the rest.
fn resolve_existing_prefix(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if let Ok(canon) = std::fs::canonicalize(ancestor) {
            let rest = path.strip_prefix(ancestor).ok()?;
            return Some(if rest.as_os_str().is_empty() {
                canon
            } else {
                normalize_lexical(&canon.join(rest))
            });
        }
    }
    None
}

/// The `secrets/` folders which belong to the logs folder `logs`: the one beside it, and, when it is `app/logs`,
/// the one still beside `app/`.
fn secrets_beside(logs: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(parent) = logs.parent() {
        out.push(parent.join("secrets"));
        if is_dir_name(parent, app_paths::APP_DIR_NAME) {
            out.extend(parent.parent().map(|above| above.join("secrets")));
        }
    }
    out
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

fn is_under_works_root_secrets(path: &Path, works_root: &Path) -> bool {
    let mut p_it = path.components();
    for pref in works_root.components() {
        let Some(part) = p_it.next() else {
            return false;
        };
        let a = part.as_os_str().to_string_lossy();
        let b = pref.as_os_str().to_string_lossy();
        if !a.eq_ignore_ascii_case(&b) {
            return false;
        }
    }
    let Some(_app) = p_it.next() else {
        return false;
    };
    let below: Vec<String> = p_it
        .take(2)
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    starts_in_secrets(&below)
}

/// Whether these names, under an app's folder, start in its secrets: `secrets/` or `app/secrets/`.
fn starts_in_secrets(below: &[String]) -> bool {
    let is = |name: Option<&String>, expected: &str| name.is_some_and(|n| n.eq_ignore_ascii_case(expected));
    is(below.first(), "secrets")
        || (is(below.first(), app_paths::APP_DIR_NAME) && is(below.get(1), "secrets"))
}

fn has_works_secrets_segment(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.iter().enumerate().any(|(i, root)| {
        (root.eq_ignore_ascii_case(app_paths::ROOT_DIR_NAME)
            || root.eq_ignore_ascii_case(app_paths::ANDROID_ROOT_DIR_NAME))
            && parts.get(i + 2..).is_some_and(starts_in_secrets)
    })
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
// Pass 3: URL credentials, Tailscale login URLs, and sensitive query params
// ---------------------------------------------------------------------------

fn redact_urls(text: &str) -> String {
    let bytes = text.as_bytes();
    let last_at = bytes.iter().rposition(|&c| c == b'@');
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        let has_at_ahead = last_at.is_some_and(|pos| pos >= i);

        // Check for `<scheme>://`
        if let Some(scheme_len) = match_url_scheme_at(bytes, i) {
            let prefix_end = i + scheme_len + 3; // includes "://"
            let url_end = find_scheme_url_end(bytes, prefix_end, has_at_ahead);
            out.push_str(&text[i..prefix_end]);
            out.push_str(&sanitize_url_body(&text[prefix_end..url_end]));
            i = url_end;
            continue;
        }

        // Check for protocol-relative `//user:pass@host` (avoid matching `// comment`).
        if bytes.get(i..i + 2) == Some(b"//") && is_proto_relative_start(bytes, i) {
            let body_start = i + 2;
            let url_end = find_scheme_url_end(bytes, body_start, has_at_ahead);
            let body = &text[body_start..url_end];
            if has_userinfo(body) || body.contains(['?', '#']) {
                out.push_str("//");
                out.push_str(&sanitize_url_body(body));
                i = url_end;
                continue;
            }
        }

        // Check for schemeless `user:pw@host` credentials (only when an `@` exists ahead).
        if has_at_ahead {
            if let Some((cred_end, total_end)) = match_schemeless_userinfo(text, i) {
                out.push_str(REDACTED);
                out.push_str(&text[cred_end..total_end]);
                i = total_end;
                continue;
            }
        }

        // Check for standalone relative/schemeless query strings (e.g. `/ws?session=abc&page=1`).
        if bytes[i] == b'?' {
            if let Some(end) = find_query_end(bytes, i) {
                let query = &text[i..end];
                if query.contains('=') {
                    out.push_str(&sanitize_query_params(query));
                    i = end;
                    continue;
                }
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
        if j - i > 20 {
            return None;
        }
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

/// Finds the end of a `<scheme>://...` URL, extending through unencoded `/`, `#`, `?`, `'`,
/// or spaces when they belong to a `user:password@host` userinfo segment on the same line.
fn find_scheme_url_end(bytes: &[u8], start: usize, has_at_ahead: bool) -> usize {
    let basic_end = find_url_end(bytes, start);
    if !has_at_ahead || has_userinfo_bytes(&bytes[start..basic_end]) {
        return basic_end;
    }

    let mut line_end = start;
    while let Some(&c) = bytes.get(line_end) {
        if matches!(c, b'\n' | b'\r' | b'"' | b'>' | b'`') {
            break;
        }
        line_end += 1;
    }
    if line_end <= basic_end {
        return basic_end;
    }

    let seg = &bytes[start..line_end];
    let Some(colon_pos) = seg.iter().position(|&c| c == b':') else {
        return basic_end;
    };
    if colon_pos == 0
        || seg[..colon_pos]
            .iter()
            .any(|&c| c.is_ascii_whitespace() || matches!(c, b'/' | b'?' | b'#'))
    {
        return basic_end;
    }

    // Pick the `@<host>` terminating userinfo without swallowing a following token on the same line.
    let mut candidate_at = None;
    let mut idx = colon_pos + 1;
    while idx < seg.len() {
        if seg[idx] == b'@' && is_host_start(&seg[idx + 1..]) {
            candidate_at = Some(idx);
            let after_at = &seg[idx + 1..];
            let token_end = find_url_end(after_at, 0);
            let token = &after_at[..token_end];
            if !token.contains(&b'@') {
                let host_end = token
                    .iter()
                    .position(|&c| matches!(c, b'/' | b'?' | b'#'))
                    .unwrap_or(token.len());
                if let Ok(host) = std::str::from_utf8(&token[..host_end]) {
                    if looks_like_host(host) {
                        break;
                    }
                }
            }
        }
        idx += 1;
    }
    let Some(at_pos) = candidate_at else {
        return basic_end;
    };

    // Guard against matching `https://example.com:8443/path contact alice@example.com`
    // or `url=http://h:1,mail=a@b.co`.
    let between_colon_and_at = &seg[colon_pos + 1..at_pos];
    if looks_like_port_then_separator(between_colon_and_at) {
        return basic_end;
    }

    find_url_end(bytes, start + at_pos + 1)
}

fn looks_like_port_then_separator(slice: &[u8]) -> bool {
    let digits_end = slice
        .iter()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(slice.len());
    if digits_end == 0 || digits_end > 5 {
        return false;
    }
    let rest = &slice[digits_end..];
    match rest.first() {
        Some(b',' | b';') => true,
        Some(b'/' | b'?' | b'#' | b' ' | b'\t') => rest.iter().any(u8::is_ascii_whitespace),
        _ => false,
    }
}

fn is_host_start(bytes: &[u8]) -> bool {
    let Some(&first) = bytes.first() else {
        return false;
    };
    first.is_ascii_alphanumeric() || first == b'['
}

fn find_url_end(bytes: &[u8], start: usize) -> usize {
    let mut j = start;
    while let Some(&c) = bytes.get(j) {
        if c == b'[' && bytes[j..].starts_with(REDACTED.as_bytes()) {
            j += REDACTED.len();
            continue;
        }
        if c == b',' && starts_kv_pair_after(bytes, j + 1) {
            break;
        }
        if c.is_ascii_whitespace()
            || matches!(c, b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'\\' | b'`')
        {
            break;
        }
        j += 1;
    }
    j
}

fn find_query_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    while let Some(&c) = bytes.get(j) {
        if c == b'[' && bytes[j..].starts_with(REDACTED.as_bytes()) {
            j += REDACTED.len();
            continue;
        }
        if c.is_ascii_whitespace()
            || matches!(c, b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'\\' | b'`' | b',')
        {
            break;
        }
        j += 1;
    }
    if j > start + 1 { Some(j) } else { None }
}

fn has_userinfo(body: &str) -> bool {
    has_userinfo_bytes(body.as_bytes())
}

fn has_userinfo_bytes(bytes: &[u8]) -> bool {
    let auth_end = bytes
        .iter()
        .position(|&c| matches!(c, b'/' | b'?' | b'#'))
        .unwrap_or(bytes.len());
    bytes[..auth_end].contains(&b'@')
}

fn match_schemeless_userinfo(text: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if start > 0
        && !matches!(
            bytes[start - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'(' | b'[' | b'=' | b',' | b';' | b'<'
        )
    {
        return None;
    }
    if text[start..].starts_with(REDACTED) {
        return None;
    }
    let mut i = start;
    while let Some(&c) = bytes.get(i) {
        if i - start > 64 {
            return None;
        }
        if c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'+') {
            i += 1;
        } else {
            break;
        }
    }
    if i == start || bytes.get(i) != Some(&b':') {
        return None;
    }
    let user = &text[start..i];
    let lower_user = user.to_ascii_lowercase();
    if SCHEMELESS_SKIP_PREFIXES.contains(&lower_user.as_str()) {
        return None;
    }
    let pw_start = i + 1;
    let first_pw = *bytes.get(pw_start)?;
    if first_pw.is_ascii_whitespace() || matches!(first_pw, b'/' | b':' | b'@' | b'"' | b'\'' | b',')
    {
        return None;
    }

    let token_end = find_url_end(bytes, pw_start);
    let seg = &bytes[pw_start..token_end];
    // Avoid quadratic scans on comma-separated `k:v,k:v,...` lists with no `@` inside the token.
    let at_rel = seg.iter().rposition(|&c| c == b'@')?;
    let host_start = pw_start + at_rel + 1;
    let host_and_rest = &text[host_start..token_end];
    let host_end_rel = host_and_rest
        .find(['/', '?', '#', ','])
        .unwrap_or(host_and_rest.len());
    let host = &host_and_rest[..host_end_rel];
    if !looks_like_host(host) {
        return None;
    }
    Some((host_start - 1, token_end))
}

fn looks_like_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.starts_with('[') && host.contains(']') {
        return true;
    }
    if host.eq_ignore_ascii_case("localhost") || host.starts_with("localhost:") {
        return true;
    }
    let host_no_port = match host.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => host,
    };
    if host_no_port.is_empty() || !host_no_port.as_bytes()[0].is_ascii_alphanumeric() {
        return false;
    }
    // Reject semver/version strings like `1.2.3` or `2.0.0-beta.1` while accepting IPv4 addresses.
    if host_no_port
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.')
    {
        let octets: Vec<&str> = host_no_port.split('.').collect();
        return octets.len() == 4 && octets.iter().all(|o| o.parse::<u8>().is_ok());
    }
    if let Some((prefix, _)) = host_no_port.split_once('-') {
        if !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return false;
        }
    }
    host_no_port.contains('.') || host.contains(':')
}

fn sanitize_url_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());

    let (authority_and_rest, userinfo_redacted) =
        if let Some(at_pos) = find_userinfo_at(body) {
            (&body[at_pos + 1..], true)
        } else {
            (body, false)
        };

    if userinfo_redacted {
        out.push_str(REDACTED);
        out.push('@');
    }

    let auth_end = authority_and_rest
        .find(['/', '?', '#'])
        .unwrap_or(authority_and_rest.len());
    let authority = &authority_and_rest[..auth_end];
    let rest = &authority_and_rest[auth_end..];
    out.push_str(authority);

    // Redact Tailscale login URLs: `https://login.tailscale.com/a/<code>`.
    let host_only = authority
        .split(':')
        .next()
        .unwrap_or(authority)
        .to_ascii_lowercase();
    if host_only == "login.tailscale.com" {
        if let Some(after_a) = rest.strip_prefix("/a/") {
            let code_end = after_a
                .find(['/', '?', '#', ';'])
                .unwrap_or(after_a.len());
            if code_end > 0 {
                out.push_str("/a/");
                out.push_str(REDACTED);
                out.push_str(&sanitize_query_params(&after_a[code_end..]));
                return out;
            }
        }
    }

    out.push_str(&sanitize_query_params(rest));
    out
}

fn find_userinfo_at(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let auth_end = bytes
        .iter()
        .position(|&c| matches!(c, b'/' | b'?' | b'#'))
        .unwrap_or(bytes.len());
    if let Some(at_pos) = bytes[..auth_end].iter().rposition(|&c| c == b'@') {
        if at_pos > 0 {
            return Some(at_pos);
        }
    }
    let colon_pos = bytes[..auth_end].iter().position(|&c| c == b':')?;
    if colon_pos == 0 {
        return None;
    }
    let mut best = None;
    for (idx, &c) in bytes.iter().enumerate() {
        if c == b'@' && idx > colon_pos && is_host_start(&bytes[idx + 1..]) {
            best = Some(idx);
        }
    }
    best
}

fn sanitize_query_params(rest: &str) -> String {
    let bytes = rest.as_bytes();
    let mut out = String::with_capacity(rest.len());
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
                let decoded = percent_decode(name);
                let normalized = normalize_key(&decoded);
                if !val.is_empty()
                    && !should_skip_value(val)
                    && SENSITIVE_URL_PARAMS.contains(&normalized.as_str())
                {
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
// Pass 4: JSON (including nested escaped JSON), YAML, `key=value`, `key: value`,
// and Rust `Some(...)` / `Ok(...)` / `String(...)` secret masking
// ---------------------------------------------------------------------------

fn redact_key_values(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut current_line_start = 0usize;

    while i < bytes.len() {
        if let Some(m) = try_match_secret_kv(text, i, current_line_start) {
            out.push_str(&text[i..m.val_start]);
            let raw_val = &text[m.val_start..m.val_end];
            if should_skip_value(raw_val) {
                out.push_str(raw_val);
            } else {
                out.push_str(REDACTED);
            }
            out.push_str(&text[m.val_end..m.total_end]);
            // Keep `current_line_start` accurate across any matched newlines.
            if let Some(rel_nl) = bytes[i..m.total_end]
                .iter()
                .rposition(|&c| c == b'\n' || c == b'\r')
            {
                current_line_start = i + rel_nl + 1;
            }
            i = m.total_end;
            continue;
        }

        // Skip long backslash runs in one step so adversarial inputs stay linear.
        if bytes[i] == b'\\' {
            let bs = count_backslashes(bytes, i);
            if bytes.get(i + bs) != Some(&b'"') {
                out.push_str(&text[i..i + bs]);
                i += bs;
                continue;
            }
        }

        let ch_len = next_char_len(text, i);
        let chunk = &text[i..i + ch_len];
        out.push_str(chunk);
        i += ch_len;
        if chunk == "\n" || chunk == "\r" {
            current_line_start = i;
        }
    }

    out
}

struct KvMatch {
    val_start: usize,
    val_end: usize,
    total_end: usize,
}

fn try_match_secret_kv(text: &str, start: usize, current_line_start: usize) -> Option<KvMatch> {
    let bytes = text.as_bytes();
    let mut i = start;

    let (quote_char, bs_depth): (Option<u8>, usize) = match bytes.get(i)? {
        b'\\' => {
            let bs = count_backslashes(bytes, i);
            if bytes.get(i + bs) == Some(&b'"') {
                i += bs + 1;
                (Some(b'"'), bs)
            } else {
                return None;
            }
        }
        b'"' => {
            i += 1;
            (Some(b'"'), 0)
        }
        b'\'' => {
            i += 1;
            (Some(b'\''), 0)
        }
        _ => {
            if start > 0 && is_ident_char(bytes[start - 1]) {
                return None;
            }
            (None, 0)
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

    if let Some(q) = quote_char {
        if q == b'"' && bs_depth > 0 {
            let close_bs = count_backslashes(bytes, i);
            if close_bs != bs_depth || bytes.get(i + close_bs) != Some(&b'"') {
                return None;
            }
            i += close_bs + 1;
        } else if bytes.get(i) == Some(&q) {
            i += 1;
        } else {
            return None;
        }
    }

    i = skip_hws(bytes, i);

    let sep = *bytes.get(i)?;
    if sep != b':' && sep != b'=' {
        return None;
    }
    if sep == b':' && matches!(bytes.get(i + 1), Some(b':' | b'=')) {
        return None;
    }
    if sep == b'=' && bytes.get(i + 1) == Some(&b'=') {
        return None;
    }
    i += 1;

    i = skip_hws(bytes, i);

    let key_indent = skip_hws(bytes, current_line_start) - current_line_start;
    let mut moved_to_next_line = false;
    if matches!(bytes.get(i), Some(b'\n' | b'\r')) {
        let next_line_start = skip_newlines(bytes, i);
        let next_val = skip_hws(bytes, next_line_start);
        if next_val >= bytes.len() {
            return None;
        }
        let next_indent = next_val - next_line_start;
        let next_byte = bytes[next_val];
        let starts_structured = matches!(next_byte, b'"' | b'\'' | b'[' | b'{' | b'\\')
            || match_wrapper_prefix(&text[next_val..]).is_some();
        if starts_structured || next_indent > key_indent {
            i = next_val;
            moved_to_next_line = true;
        } else {
            return None;
        }
    }

    if i >= bytes.len() {
        return None;
    }

    // YAML block scalar indicators (`|`, `|-`, `|+`, `>`, `>-`, `>+`).
    if sep == b':' && !moved_to_next_line && matches!(bytes[i], b'|' | b'>') {
        let mut j = i + 1;
        if matches!(bytes.get(j), Some(b'-' | b'+')) {
            j += 1;
        }
        j = skip_hws(bytes, j);
        if matches!(bytes.get(j), Some(b'\n' | b'\r')) {
            let block_start = skip_newlines(bytes, j);
            let block_end = scan_indented_block(bytes, block_start, key_indent);
            if block_end > block_start {
                return Some(KvMatch {
                    val_start: block_start,
                    val_end: block_end,
                    total_end: block_end,
                });
            }
        }
    }

    // Rust `Debug` wrappers: `Some(...)`, `Ok(...)`, `String(...)`.
    if let Some(prefix_len) = match_wrapper_prefix(&text[i..]) {
        return match_wrapper_value(text, i, prefix_len);
    }

    // Escaped JSON string value at matching backslash depth (`\"...\"`, `\\\"...\\\"`, etc.).
    if bs_depth > 0 && bytes[i] == b'\\' {
        let open_bs = count_backslashes(bytes, i);
        if open_bs == bs_depth && bytes.get(i + open_bs) == Some(&b'"') {
            let val_start = i + open_bs + 1;
            if let Some((val_end, total_end)) = scan_escaped_json_string(bytes, val_start, bs_depth)
            {
                return Some(KvMatch {
                    val_start,
                    val_end,
                    total_end,
                });
            }
            let val_end = find_line_end(bytes, val_start);
            return Some(KvMatch {
                val_start,
                val_end,
                total_end: val_end,
            });
        }
    }

    // Standard quoted string value (`"..."` or `'...'`).
    if matches!(bytes[i], b'"' | b'\'') {
        let q = bytes[i];
        let val_start = i + 1;
        if let Some((val_end, total_end)) = scan_quoted_string(bytes, val_start, q) {
            return Some(KvMatch {
                val_start,
                val_end,
                total_end,
            });
        }
        let val_end = find_line_end(bytes, val_start);
        return Some(KvMatch {
            val_start,
            val_end,
            total_end: val_end,
        });
    }

    // Array or object value (`[...]`, `{...}`), keeping `[REDACTED]` idempotent.
    // Never eat past the current line (and strictly indented continuation lines) when unclosed.
    if bytes[i] == b'[' || bytes[i] == b'{' {
        if bytes[i] == b'[' && text[i..].starts_with(REDACTED) {
            return Some(KvMatch {
                val_start: i,
                val_end: i + REDACTED.len(),
                total_end: i + REDACTED.len(),
            });
        }
        let open = bytes[i];
        let close = if open == b'[' { b']' } else { b'}' };
        let val_end = scan_balanced_container(bytes, i, open, close, bs_depth, key_indent)
            .unwrap_or_else(|| {
                let line_end = find_line_end(bytes, i);
                let next_start = skip_newlines(bytes, line_end);
                let indented_end = scan_indented_block(bytes, next_start, key_indent);
                if indented_end > next_start {
                    indented_end
                } else {
                    line_end
                }
            });
        return Some(KvMatch {
            val_start: i,
            val_end,
            total_end: val_end,
        });
    }

    // Unquoted value:
    // - Headers (`authorization`, `cookie`): mask to end of line.
    // - Multi-word (`password`, `passphrase`, `pgpassword`): mask until `,`, `&`, `)`, ` key=`, etc.
    // - Everything else (`token`, `secret`, `credential`, ...): single word only to avoid over-redacting logs.
    let val_start = i;
    let is_header = is_header_key(key);
    let is_multiword = is_multiword_secret_key(key);
    let mut j = val_start;

    while let Some(&c) = bytes.get(j) {
        if c == b'\n' || c == b'\r' || matches!(c, b'}' | b']') {
            break;
        }
        if !is_header {
            if matches!(c, b',' | b'&' | b')' | b'"' | b'>' | b'<') {
                break;
            }
            if !is_multiword {
                if c.is_ascii_whitespace() || c == b';' || c == b'\'' {
                    break;
                }
            } else {
                if c == b';' && starts_kv_pair_after(bytes, j + 1) {
                    break;
                }
                if c == b' ' || c == b'\t' {
                    let ws_end = skip_hws(bytes, j);
                    if starts_kv_pair_after(bytes, ws_end) {
                        break;
                    }
                    j = ws_end;
                    continue;
                }
            }
        }
        j += 1;
    }

    let mut val_end = j;
    while val_end > val_start && matches!(bytes[val_end - 1], b' ' | b'\t') {
        val_end -= 1;
    }
    if val_end == val_start {
        return None;
    }

    Some(KvMatch {
        val_start,
        val_end,
        total_end: val_end,
    })
}

fn match_wrapper_prefix(rest: &str) -> Option<usize> {
    for prefix in ["Some(", "Ok(", "String("] {
        if rest.starts_with(prefix) {
            return Some(prefix.len());
        }
    }
    None
}

fn match_wrapper_value(text: &str, start: usize, prefix_len: usize) -> Option<KvMatch> {
    let bytes = text.as_bytes();
    let inner_start = skip_hws(bytes, start + prefix_len);
    if inner_start >= bytes.len() {
        return None;
    }

    if matches!(bytes[inner_start], b'"' | b'\'') {
        let q = bytes[inner_start];
        let val_start = inner_start + 1;
        if let Some((val_end, after_quote)) = scan_quoted_string(bytes, val_start, q) {
            let after_ws = skip_hws(bytes, after_quote);
            let total_end = if bytes.get(after_ws) == Some(&b')') {
                after_ws + 1
            } else {
                after_quote
            };
            return Some(KvMatch {
                val_start,
                val_end,
                total_end,
            });
        }
        let val_end = find_line_end(bytes, val_start);
        return Some(KvMatch {
            val_start,
            val_end,
            total_end: val_end,
        });
    }

    let mut j = inner_start;
    let mut depth = 1usize;
    while let Some(&c) = bytes.get(j) {
        if c == b'\n' || c == b'\r' {
            break;
        }
        if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(KvMatch {
                    val_start: inner_start,
                    val_end: j,
                    total_end: j + 1,
                });
            }
        }
        j += 1;
    }
    let val_end = find_line_end(bytes, inner_start);
    Some(KvMatch {
        val_start: inner_start,
        val_end,
        total_end: val_end,
    })
}

fn scan_quoted_string(bytes: &[u8], val_start: usize, quote: u8) -> Option<(usize, usize)> {
    let mut j = val_start;
    while j < bytes.len() {
        let c = bytes[j];
        if c == b'\n' || c == b'\r' {
            return None;
        }
        if c == b'\\' {
            let bs = count_backslashes(bytes, j);
            if bytes.get(j + bs) == Some(&quote) {
                if bs % 2 == 0 {
                    return Some((j + bs, j + bs + 1));
                }
                j += bs + 1;
                continue;
            }
            j += bs;
            continue;
        }
        if c == quote {
            return Some((j, j + 1));
        }
        j += 1;
    }
    None
}

fn scan_escaped_json_string(
    bytes: &[u8],
    val_start: usize,
    bs_depth: usize,
) -> Option<(usize, usize)> {
    let mut j = val_start;
    while j < bytes.len() {
        let c = bytes[j];
        if c == b'\n' || c == b'\r' {
            return None;
        }
        if c == b'\\' {
            let bs = count_backslashes(bytes, j);
            if bytes.get(j + bs) == Some(&b'"') && is_closing_escaped_quote(bs, bs_depth) {
                return Some((j + (bs - bs_depth), j + bs + 1));
            }
            j += bs;
            if bytes.get(j) == Some(&b'"') {
                j += 1;
            }
            continue;
        }
        j += 1;
    }
    None
}

fn is_closing_escaped_quote(bs: usize, bs_depth: usize) -> bool {
    if bs < bs_depth {
        return false;
    }
    if bs == bs_depth {
        return true;
    }
    let unit = bs_depth + 1;
    if unit.is_power_of_two() {
        (bs - bs_depth).is_multiple_of(2 * unit)
    } else {
        false
    }
}

fn scan_balanced_container(
    bytes: &[u8],
    start: usize,
    open: u8,
    close: u8,
    bs_depth: usize,
    base_indent: usize,
) -> Option<usize> {
    let mut depth = 0usize;
    let mut j = start;
    while j < bytes.len() {
        let c = bytes[j];
        if c == b'\n' || c == b'\r' {
            let next_start = skip_newlines(bytes, j);
            if next_start >= bytes.len() {
                return None;
            }
            let content_start = skip_hws(bytes, next_start);
            if content_start < bytes.len() {
                let line_end = find_line_end(bytes, next_start);
                if content_start < line_end {
                    let indent = content_start - next_start;
                    // Allow a closing bracket at `base_indent` (pretty-printed JSON/YAML),
                    // otherwise stop so an unclosed bracket never consumes subsequent log lines.
                    if indent <= base_indent && bytes[content_start] != close {
                        return None;
                    }
                }
            }
            j = next_start;
            continue;
        }
        if c == b'\\' {
            let bs = count_backslashes(bytes, j);
            if bs_depth > 0 && bs == bs_depth && bytes.get(j + bs) == Some(&b'"') {
                if let Some((_, after)) = scan_escaped_json_string(bytes, j + bs + 1, bs_depth) {
                    j = after;
                    continue;
                }
                return None;
            }
            j += bs;
            continue;
        }
        if c == b'"' {
            if let Some((_, after)) = scan_quoted_string(bytes, j + 1, b'"') {
                j = after;
                continue;
            }
            return None;
        }
        // Only treat `'` as a quote delimiter when not preceded by an alphanumeric char
        // so contractions like `{err: can't open}` do not swallow the rest of the log.
        if c == b'\'' && !(j > start && bytes[j - 1].is_ascii_alphanumeric()) {
            if let Some((_, after)) = scan_quoted_string(bytes, j + 1, b'\'') {
                j = after;
                continue;
            }
            return None;
        }
        if c == open {
            depth += 1;
        } else if c == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(j + 1);
            }
        }
        j += 1;
    }
    None
}

fn scan_indented_block(bytes: &[u8], start: usize, base_indent: usize) -> usize {
    let mut pos = start;
    let mut last_content_end = start;
    while pos < bytes.len() {
        let line_end = find_line_end(bytes, pos);
        let content_start = skip_hws(bytes, pos);
        if content_start == line_end {
            pos = skip_newlines(bytes, line_end);
            continue;
        }
        let indent = content_start - pos;
        if indent <= base_indent {
            break;
        }
        last_content_end = line_end;
        pos = skip_newlines(bytes, line_end);
    }
    last_content_end
}

fn starts_kv_pair_after(bytes: &[u8], start: usize) -> bool {
    let mut j = start;
    if !bytes.get(j).is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
            j += 1;
        } else {
            break;
        }
    }
    if j == start {
        return false;
    }
    j = skip_hws(bytes, j);
    match bytes.get(j) {
        Some(b'=') => bytes.get(j + 1) != Some(&b'='),
        Some(b':') => !matches!(bytes.get(j + 1), Some(b':' | b'=')),
        _ => false,
    }
}

fn count_backslashes(bytes: &[u8], start: usize) -> usize {
    let mut n = 0usize;
    while bytes.get(start + n) == Some(&b'\\') {
        n += 1;
    }
    n
}

fn skip_hws(bytes: &[u8], mut i: usize) -> usize {
    while let Some(&c) = bytes.get(i) {
        if c == b' ' || c == b'\t' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn skip_newlines(bytes: &[u8], mut i: usize) -> usize {
    while let Some(&c) = bytes.get(i) {
        if c == b'\n' || c == b'\r' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn find_line_end(bytes: &[u8], start: usize) -> usize {
    let mut j = start;
    while let Some(&c) = bytes.get(j) {
        if c == b'\n' || c == b'\r' {
            break;
        }
        j += 1;
    }
    j
}

/// Normalizes a key name for matching by splitting camelCase boundaries with `_`,
/// replacing `-` with `_`, and ASCII-lowercasing.
fn normalize_key(key: &str) -> String {
    let bytes = key.as_bytes();
    let mut out = String::with_capacity(key.len() + 4);
    for (idx, &c) in bytes.iter().enumerate() {
        if c == b'-' || c == b'_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            continue;
        }
        if c.is_ascii_uppercase() && idx > 0 {
            let prev = bytes[idx - 1];
            let next_is_lower = bytes.get(idx + 1).is_some_and(u8::is_ascii_lowercase);
            let prev_is_lower_or_digit = prev.is_ascii_lowercase() || prev.is_ascii_digit();
            let acronym_end = prev.is_ascii_uppercase() && next_is_lower;
            if (prev_is_lower_or_digit || acronym_end) && !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
        }
        out.push(c.to_ascii_lowercase() as char);
    }
    out
}

fn is_secret_key(key: &str) -> bool {
    let norm = normalize_key(key);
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

fn is_header_key(key: &str) -> bool {
    let norm = normalize_key(key);
    norm == "authorization"
        || norm.ends_with("_authorization")
        || norm == "cookie"
        || norm.ends_with("_cookie")
}

fn is_multiword_secret_key(key: &str) -> bool {
    let norm = normalize_key(key);
    matches!(norm.as_str(), "password" | "passphrase" | "pgpassword")
        || norm.ends_with("_password")
        || norm.ends_with("_passphrase")
        || norm.ends_with("_pgpassword")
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
// Pass 5: Known standalone token formats (`Bearer`, `Basic`, JWT, `tskey-`, `privkey:`)
// ---------------------------------------------------------------------------

fn redact_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        if let Some(end) = match_bearer(bytes, i) {
            out.push_str(&text[i..i + 6]);
            out.push(' ');
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if let Some(end) = match_basic_auth(bytes, i) {
            out.push_str(&text[i..i + 5]);
            out.push(' ');
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if let Some(end) = match_privkey(bytes, i) {
            out.push_str(&text[i..i + 8]);
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if let Some(end) = match_jwt(bytes, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }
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

fn match_basic_auth(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_ident_char(bytes[i - 1]) {
        return None;
    }
    // Match HTTP-style `Basic <base64>` (capital `B`) so prose like `basic GStreamer pipeline`
    // or `basic PipeWire node` is preserved.
    if bytes.get(i..i + 5) != Some(b"Basic") {
        return None;
    }
    let mut j = i + 5;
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
        if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'_' | b'-') {
            j += 1;
        } else {
            break;
        }
    }
    let tok = &bytes[tok_start..j];
    if tok.len() < 8 {
        return None;
    }
    let has_digit = tok.iter().any(u8::is_ascii_digit);
    let has_b64_sym = tok.iter().any(|&c| matches!(c, b'+' | b'/' | b'=' | b'_'));
    let has_non_initial_upper = tok.iter().skip(1).any(u8::is_ascii_uppercase);
    if has_digit || has_b64_sym || (tok.len() >= 12 && has_non_initial_upper) {
        Some(j)
    } else {
        None
    }
}

fn match_privkey(bytes: &[u8], i: usize) -> Option<usize> {
    if i > 0 && is_ident_char(bytes[i - 1]) {
        return None;
    }
    let prefix = bytes.get(i..i + 8)?;
    if !prefix.eq_ignore_ascii_case(b"privkey:") {
        return None;
    }
    let start = i + 8;
    let mut j = start;
    while let Some(&c) = bytes.get(j) {
        if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'_' | b'-') {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_camel_case_and_acronyms() {
        assert_eq!(normalize_key("exitPassword"), "exit_password");
        assert_eq!(normalize_key("exitUser"), "exit_user");
        assert_eq!(normalize_key("deviceToken"), "device_token");
        assert_eq!(normalize_key("clientSecret"), "client_secret");
        assert_eq!(normalize_key("sessionToken"), "session_token");
        assert_eq!(normalize_key("idToken"), "id_token");
        assert_eq!(normalize_key("PrivateNodeKey"), "private_node_key");
        assert_eq!(normalize_key("APIKey"), "api_key");
        assert_eq!(normalize_key("x-api-key"), "x_api_key");
        assert_eq!(normalize_key("TS_AUTHKEY"), "ts_authkey");
        assert_eq!(normalize_key("PGPASSWORD"), "pgpassword");
        assert_eq!(normalize_key("accessKey"), "access_key");
        assert!(!is_secret_key("token_count"));
        assert!(!is_secret_key("auth_key_len"));
        assert!(!is_secret_key("password_required"));
        assert!(!is_secret_key("keyevent"));
        assert!(!is_secret_key("key"));
        assert!(is_secret_key("exitPassword"));
        assert!(is_secret_key("exitUser"));
        assert!(is_secret_key("PrivateNodeKey"));
        assert!(is_secret_key("secret_access_key"));
        assert!(is_secret_key("private_machine_key"));
        assert!(is_secret_key("passphrase"));
        assert!(is_secret_key("credential"));
        assert!(is_secret_key("TS_AUTHKEY"));
        assert!(is_secret_key("PGPASSWORD"));
        assert!(is_secret_key("accessKey"));
        assert!(is_secret_key("tokens"));
        assert!(is_secret_key("ApiKeys"));
    }

    #[test]
    fn every_secret_key_contains_a_stem() {
        for key in EXACT_SECRET_KEYS.iter().chain(SUFFIX_SECRET_KEYS) {
            assert!(SECRET_KEY_STEMS.iter().any(|s| key.contains(s)), "{key}");
        }
    }

    #[test]
    fn skipping_passes_changes_nothing() {
        fn all_passes(text: &str, home: &str) -> String {
            let step = replace_home_variants(&redact_pem_blocks(text), home);
            redact_tokens(&redact_key_values(&redact_urls(&step)))
        }
        // Fragments that sit on the edges of the conditions, joined in every order of up to three.
        const PARTS: &[&str] = &[
            "ime", " ", "\n", ":", "=", "@", "/", "\\", "%", "?", "#", "&", "\"", "//", "://", "/a/",
            "https", "LOGIN.tailscale.com", "example.com", "user", "pw", "Token", "PassWord", "api-Key",
            "clientSecret", "Cookie", "BEARER ", "Basic ", "basic ", "PrivKey:", "tskey-", "eyJ",
            "abcdefgh12345678ABCD", ".", "/home/alice", "%2Fhome%2Falice", "C:\\Users\\alice",
            "/home/山田 太郎", "%2Fhome%2F%E5%B1%B1%E7%94%B0%20%E5%A4%AA%E9%83%8E", "c:/users/山田 太郎",
            "C:\\\\Users\\\\山田 太郎", "山田",
        ];
        for home in [
            "/home/alice",
            "/home/山田 太郎",
            r"C:\Users\alice",
            r"C:\Users\山田 太郎",
        ] {
            for a in PARTS {
                for b in PARTS {
                    for c in PARTS {
                        for text in [format!("{a}{b}{c}"), format!("{a}{b}{c}abcdefgh12345678ABCD")] {
                            assert_eq!(
                                redact_with_home(&text, Some(home)),
                                all_passes(&text, home),
                                "{text:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn checks_secrets_path_under_works_home_override() {
        let prev = std::env::var_os(app_paths::HOME_ENV);
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\custom-works-root")
        } else {
            PathBuf::from("/tmp/custom-works-root")
        };
        std::env::set_var(app_paths::HOME_ENV, &root);
        let secret = root.join("pinohub").join("secrets").join("token.json");
        let moved = root.join("pinohub").join("app").join("secrets").join("token.json");
        let log = root.join("pinohub").join("logs").join("app.log");
        let moved_log = root.join("pinohub").join("app").join("logs").join("app.log");
        let secret_hit = is_secrets_path(&secret, None);
        let moved_hit = is_secrets_path(&moved, None);
        let log_hit = is_secrets_path(&log, None) || is_secrets_path(&moved_log, None);
        match prev {
            Some(v) => std::env::set_var(app_paths::HOME_ENV, v),
            None => std::env::remove_var(app_paths::HOME_ENV),
        }
        assert!(secret_hit);
        assert!(moved_hit);
        assert!(!log_hit);
    }

    #[test]
    fn checks_secrets_in_the_app_folder() {
        let base = std::env::temp_dir().join("secrets-in-app");
        for root in [app_paths::ROOT_DIR_NAME, app_paths::ANDROID_ROOT_DIR_NAME] {
            let app = base.join(root).join("offsave");
            assert!(is_secrets_path(&app.join("app").join("secrets").join("session.json"), None));
            assert!(is_secrets_path(&app.join("secrets"), None));
            assert!(!is_secrets_path(&app.join("app").join("logs").join("app.log"), None));
            assert!(!is_secrets_path(&app.join("app"), None));
        }
        // By the logs folder alone: the moved secrets and the ones not moved yet
        let app = base.join("elsewhere").join("offsave");
        let logs = app.join("app").join("logs");
        for secrets in [app.join("app").join("secrets"), app.join("secrets")] {
            assert!(is_secrets_path(&secrets.join("session.json"), Some(&logs)));
        }
        assert!(!is_secrets_path(&logs.join("app.log"), Some(&logs)));
    }
}
