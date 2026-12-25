//! Server capability check (`GET /pinohub/api/me`) and report upload (`POST /pinohub/api/reports`).
//!
//! Because 3pino Works Server disables CORS on `/pinohub/api/reports`, uploads must run natively
//! from Rust rather than from WebView `fetch`.

use diag_log::ServerReportPayload;
use serde::{Deserialize, Serialize};

#[cfg(feature = "server")]
use std::sync::Mutex;
#[cfg(feature = "server")]
use std::time::Duration;

#[cfg(feature = "server")]
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(feature = "server")]
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(65);

/// Result of checking whether the configured server accepts diagnostic reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    /// True when a valid `http(s)` server URL is configured.
    pub configured: bool,
    /// True when `GET /pinohub/api/me` returned `"reports": true`.
    pub supported: bool,
    /// True when a server is configured but could not be reached.
    pub offline: bool,
}

impl ServerStatus {
    pub fn unconfigured() -> Self {
        Self {
            configured: false,
            supported: false,
            offline: false,
        }
    }

    pub fn offline() -> Self {
        Self {
            configured: true,
            supported: false,
            offline: true,
        }
    }
}

/// Successful response from `POST /pinohub/api/reports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendResult {
    pub id: String,
    pub created_at: u64,
    pub expires_at: u64,
}

/// Normalized failure categories returned to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendErrorKind {
    NotConfigured,
    Unsupported,
    Offline,
    Timeout,
    TooLarge,
    Busy,
    Unauthorized,
    BadRequest,
    InFlight,
    ReportExpired,
    Server,
}

/// Structured error returned by `diag_send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendError {
    pub kind: SendErrorKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
}

impl SendError {
    pub fn new(kind: SendErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            status: None,
            code: None,
            message: message.into(),
        }
    }

    pub fn from_status(status: u16, code: Option<String>, message: String) -> Self {
        let kind = match status {
            401 => SendErrorKind::Unauthorized,
            404 => SendErrorKind::Unsupported,
            408 => SendErrorKind::Timeout,
            413 => SendErrorKind::TooLarge,
            429 => SendErrorKind::Busy,
            400 | 415 => SendErrorKind::BadRequest,
            _ => SendErrorKind::Server,
        };
        Self {
            kind,
            status: Some(status),
            code,
            message,
        }
    }
}

/// Normalizes a server base URL to `http(s)://host[:port]` (without trailing `/` or `/pinohub`).
pub fn normalize_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return None;
    }
    let without_slash = trimmed.trim_end_matches('/');
    let base = without_slash
        .strip_suffix("/pinohub")
        .unwrap_or(without_slash)
        .trim_end_matches('/');
    let rest = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))?;
    if rest.is_empty() {
        return None;
    }
    Some(base.to_owned())
}

/// Normalizes an optional proxy URL (accepts `socks5://`, `socks5h://`, `http://`, `https://`).
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let ok = trimmed.starts_with("socks5h://")
        || trimmed.starts_with("socks5://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://");
    ok.then(|| trimmed.to_owned())
}

#[derive(Deserialize)]
struct ApiMeResponse {
    #[serde(default)]
    reports: bool,
}

#[derive(Deserialize)]
struct ApiCreatedResponse {
    id: String,
    created_at: u64,
    expires_at: u64,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Lazily builds and caches the `reqwest::Client` for the active proxy route.
///
/// Always disables redirects and ignores environment proxy variables unless a proxy URL is
/// explicitly supplied by the app callback (e.g. Pinohub's local SOCKS5 proxy).
#[cfg(feature = "server")]
#[derive(Default)]
pub struct HttpClientCache {
    cached: Mutex<Option<(Option<String>, reqwest::Client)>>,
}

#[cfg(feature = "server")]
impl HttpClientCache {
    pub fn client_for(&self, proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
        let key = proxy_url.and_then(normalize_proxy_url);
        if let Ok(guard) = self.cached.lock() {
            if let Some((cached_key, client)) = guard.as_ref() {
                if *cached_key == key {
                    return Ok(client.clone());
                }
            }
        }
        let client = build_http_client(key.as_deref())?;
        if let Ok(mut guard) = self.cached.lock() {
            *guard = Some((key, client.clone()));
        }
        Ok(client)
    }
}

#[cfg(feature = "server")]
pub fn build_http_client(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if let Some(proxy_raw) = proxy_url.and_then(normalize_proxy_url) {
        let proxy =
            reqwest::Proxy::all(&proxy_raw).map_err(|e| format!("invalid proxy URL: {e}"))?;
        builder = builder.proxy(proxy);
    } else {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

#[cfg(feature = "server")]
pub async fn check_server_status(client: &reqwest::Client, base_url: &str) -> ServerStatus {
    let Some(base) = normalize_base_url(base_url) else {
        return ServerStatus::unconfigured();
    };
    let url = format!("{base}/pinohub/api/me");
    let resp = match client.get(&url).timeout(STATUS_TIMEOUT).send().await {
        Ok(r) => r,
        Err(_) => return ServerStatus::offline(),
    };
    if !resp.status().is_success() {
        return ServerStatus {
            configured: true,
            supported: false,
            offline: false,
        };
    }
    let supported = resp
        .json::<ApiMeResponse>()
        .await
        .map(|body| body.reports)
        .unwrap_or(false);
    ServerStatus {
        configured: true,
        supported,
        offline: false,
    }
}

#[cfg(not(feature = "server"))]
pub async fn check_server_status(_base_url: &str) -> ServerStatus {
    ServerStatus::unconfigured()
}

#[cfg(feature = "server")]
pub async fn upload_report(
    client: &reqwest::Client,
    base_url: &str,
    payload: &ServerReportPayload,
) -> Result<SendResult, SendError> {
    let base = normalize_base_url(base_url)
        .ok_or_else(|| SendError::new(SendErrorKind::NotConfigured, "server URL is not configured"))?;
    let url = format!("{base}/pinohub/api/reports");
    let resp = client
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .timeout(UPLOAD_TIMEOUT)
        .json(payload)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                SendError::new(SendErrorKind::Timeout, "request timed out")
            } else {
                SendError::new(SendErrorKind::Offline, format!("network error: {e}"))
            }
        })?;

    let status = resp.status();
    if status.is_success() {
        let created = resp.json::<ApiCreatedResponse>().await.map_err(|e| {
            SendError::new(SendErrorKind::Server, format!("invalid server response: {e}"))
        })?;
        return Ok(SendResult {
            id: created.id,
            created_at: created.created_at,
            expires_at: created.expires_at,
        });
    }

    let body = resp.json::<ApiErrorBody>().await.ok();
    let code = body.as_ref().and_then(|b| b.code.clone());
    let message = body
        .and_then(|b| b.message)
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
    Err(SendError::from_status(status.as_u16(), code, message))
}

#[cfg(not(feature = "server"))]
pub async fn upload_report(_base_url: &str, _payload: &ServerReportPayload) -> Result<SendResult, SendError> {
    Err(SendError::new(
        SendErrorKind::Unsupported,
        "server upload feature is disabled",
    ))
}

// Keep structs referenced cleanly when `server` feature is disabled.
#[allow(dead_code)]
fn _keep_types_used(_: (&ApiMeResponse, &ApiCreatedResponse, &ApiErrorBody, &ServerReportPayload)) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_server_and_proxy_urls() {
        assert_eq!(
            normalize_base_url("http://100.1.2.3:8100/").as_deref(),
            Some("http://100.1.2.3:8100")
        );
        assert_eq!(
            normalize_base_url("https://srv.example.ts.net/pinohub/").as_deref(),
            Some("https://srv.example.ts.net")
        );
        assert_eq!(normalize_base_url("file:///etc/passwd"), None);
        assert_eq!(normalize_base_url("http://bad host:8100"), None);
        assert_eq!(normalize_base_url("http://"), None);
        assert_eq!(normalize_base_url("   "), None);

        assert_eq!(
            normalize_proxy_url("socks5h://127.0.0.1:1080").as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        assert_eq!(normalize_proxy_url("file:///tmp"), None);
        assert_eq!(normalize_proxy_url(""), None);
    }

    #[test]
    fn maps_http_statuses_to_error_kinds() {
        assert_eq!(
            SendError::from_status(408, Some("timeout".into()), "timeout".into()).kind,
            SendErrorKind::Timeout
        );
        assert_eq!(
            SendError::from_status(413, Some("too_large".into()), "too large".into()).kind,
            SendErrorKind::TooLarge
        );
        assert_eq!(
            SendError::from_status(429, Some("busy".into()), "busy".into()).kind,
            SendErrorKind::Busy
        );
        assert_eq!(
            SendError::from_status(401, None, "unauthorized".into()).kind,
            SendErrorKind::Unauthorized
        );
        assert_eq!(
            SendError::from_status(404, None, "not found".into()).kind,
            SendErrorKind::Unsupported
        );
    }

    #[cfg(feature = "server")]
    async fn spawn_one_shot_server(status_line: &str, body: &str, extra_headers: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status_line = status_line.to_owned();
        let body = body.to_owned();
        let extra_headers = extra_headers.to_owned();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn checks_me_reports_flag_uploads_and_does_not_follow_redirects() {
        let cache = HttpClientCache::default();
        let client = cache.client_for(None).unwrap();

        let url_ok = spawn_one_shot_server("200 OK", r#"{"login":"alice","reports":true}"#, "").await;
        assert_eq!(
            check_server_status(&client, &url_ok).await,
            ServerStatus {
                configured: true,
                supported: true,
                offline: false
            }
        );

        let url_old = spawn_one_shot_server("200 OK", r#"{"login":"alice"}"#, "").await;
        assert_eq!(
            check_server_status(&client, &url_old).await,
            ServerStatus {
                configured: true,
                supported: false,
                offline: false
            }
        );

        let url_upload = spawn_one_shot_server(
            "201 Created",
            r#"{"id":"01JK8WTEST","created_at":1000,"expires_at":2000}"#,
            "",
        )
        .await;
        let payload = ServerReportPayload {
            schema: 1,
            app: "disnans".into(),
            version: "0.2.98".into(),
            platform: "linux".into(),
            os: "Linux".into(),
            summary: String::new(),
            device: None,
            text: "report body".into(),
        };
        let res = upload_report(&client, &url_upload, &payload).await.unwrap();
        assert_eq!(res.id, "01JK8WTEST");

        // Redirects must NOT be followed.
        let url_redirect = spawn_one_shot_server(
            "307 Temporary Redirect",
            "{}",
            "Location: http://127.0.0.1:1/steal\r\n",
        )
        .await;
        let redir_err = upload_report(&client, &url_redirect, &payload).await.unwrap_err();
        assert_eq!(redir_err.status, Some(307));

        let url_busy = spawn_one_shot_server("429 Too Many Requests", r#"{"code":"busy","message":"busy"}"#, "").await;
        let err = upload_report(&client, &url_busy, &payload).await.unwrap_err();
        assert_eq!(err.kind, SendErrorKind::Busy);
        assert_eq!(err.status, Some(429));

        // Offline port check.
        let offline_status = check_server_status(&client, "http://127.0.0.1:1").await;
        assert_eq!(offline_status, ServerStatus::offline());
        let offline_err = upload_report(&client, "http://127.0.0.1:1", &payload)
            .await
            .unwrap_err();
        assert_eq!(offline_err.kind, SendErrorKind::Offline);
    }
}
