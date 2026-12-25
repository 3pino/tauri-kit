//! Developer IPC of a running 3pino Works desktop app (`dev` subcommands).
//!
//! Every entry point takes an `app_id`. One connection carries one request line and one response
//! line (NDJSON).
//!
//! - Linux / macOS: a Unix domain socket `<runtime>/3pino-works/<app_id>/dev.sock`
//!   (folder 0700, socket 0600, peers of the same user only)
//! - Windows: the named pipe `\\.\pipe\3pino-works-<app_id>-dev-<user SID>`, open to that user
//!   and the system only, without remote clients
//!
//! The app listens for as long as it runs, so no server means "not running". The protocol types
//! compile on every target; the transport is desktop only.
//!
//! `local` is the same transport without the developer protocol, for another endpoint of an app
//! (tauri-plugin-update-restart).

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_MAX_BYTES: usize = 128 * 1024;
pub const MAX_ALLOWED_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_ALLOWED_LIMIT: usize = 200;
pub const MAX_ALLOWED_DEPTH: usize = 128;
pub const MAX_SELECTOR_BYTES: usize = 2048;
pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_EVAL_CODE_BYTES: usize = 1024 * 1024;
pub const DEFAULT_EVAL_TIMEOUT_MS: u64 = 5000;
pub const MIN_EVAL_TIMEOUT_MS: u64 = 100;
pub const MAX_EVAL_TIMEOUT_MS: u64 = 30_000;
pub const MAX_REQUEST_LINE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RESPONSE_LINE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_CONCURRENT_REQUESTS: usize = 4;
/// How long the app waits for its own window (DOM queries).
pub const DOM_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the app waits for a screenshot or a layout change.
pub const WINDOW_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
fn validate_app_id(app_id: &str) -> Result<(), DevError> {
    let ok = !app_id.is_empty()
        && app_id.len() <= 32
        && app_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(DevError::InvalidAppId)
    }
}

/// What `dom` reads from each matching element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DomMode {
    Outer,
    Inner,
    Text,
    Attr { name: String },
    Css { prop: String },
    Count,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MobileAction {
    Status,
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DevRequest {
    Dom {
        selector: String,
        mode: DomMode,
        all: bool,
        #[serde(default)]
        max_depth: Option<usize>,
        max_bytes: usize,
        limit: usize,
    },
    Screenshot,
    Mobile {
        action: MobileAction,
    },
    Eval {
        code: String,
        timeout_ms: u64,
    },
}

impl DevRequest {
    pub fn validate(&self) -> Result<(), DevError> {
        let fail = |message: &str| Err(DevError::InvalidRequest(message.to_owned()));
        match self {
            Self::Dom {
                selector,
                mode,
                max_depth,
                max_bytes,
                limit,
                ..
            } => {
                if selector.trim().is_empty() {
                    return fail("selector is empty");
                }
                if selector.len() > MAX_SELECTOR_BYTES {
                    return fail("selector is too long");
                }
                if let DomMode::Attr { name } | DomMode::Css { prop: name } = mode {
                    if name.trim().is_empty() || name.len() > MAX_NAME_BYTES {
                        return fail("invalid attribute or property name");
                    }
                }
                if !(1..=MAX_ALLOWED_BYTES).contains(max_bytes) {
                    return fail("max_bytes is out of range");
                }
                if !(1..=MAX_ALLOWED_LIMIT).contains(limit) {
                    return fail("limit is out of range");
                }
                if max_depth.is_some_and(|d| d > MAX_ALLOWED_DEPTH) {
                    return fail("max_depth is out of range");
                }
            }
            Self::Eval { code, timeout_ms } => {
                if code.trim().is_empty() {
                    return fail("code is empty");
                }
                if code.len() > MAX_EVAL_CODE_BYTES {
                    return fail("code is too long");
                }
                if !(MIN_EVAL_TIMEOUT_MS..=MAX_EVAL_TIMEOUT_MS).contains(timeout_ms) {
                    return fail("timeout_ms is out of range");
                }
            }
            Self::Screenshot | Self::Mobile { .. } => {}
        }
        Ok(())
    }
}

/// The request line.
#[derive(Debug, Serialize, Deserialize)]
pub struct RequestLine {
    pub v: u32,
    #[serde(flatten)]
    pub request: DevRequest,
}

/// One match of `dom`. `present` is false for a missing attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomMatch {
    pub present: bool,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomResult {
    pub total: usize,
    pub returned: usize,
    pub truncated: bool,
    pub truncated_bytes: bool,
    pub truncated_depth: bool,
    pub matches: Vec<DomMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotResult {
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileResult {
    /// `mobile on` is in effect, whatever the width.
    pub forced: bool,
    /// The mobile layout is shown.
    pub is_mobile: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalResult {
    #[serde(rename = "type")]
    pub value_type: String,
    pub json_serializable: bool,
    pub value: serde_json::Value,
    pub display: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DevPayload {
    Dom(DomResult),
    Screenshot(ScreenshotResult),
    Mobile(MobileResult),
    Eval(EvalResult),
}

/// The response line: a payload (`ok: true`) or `code`, `message` and `stack` (`ok: false`).
/// `error_truncated` says that the app cut `message` or `stack` (a flattened payload has its own
/// `truncated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevResponse {
    pub v: u32,
    pub ok: bool,
    #[serde(flatten)]
    pub payload: Option<DevPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub error_truncated: bool,
}

impl DevResponse {
    pub fn success(payload: DevPayload) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: true,
            payload: Some(payload),
            code: None,
            message: None,
            stack: None,
            error_truncated: false,
        }
    }

    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            ok: false,
            payload: None,
            code: Some(code.into()),
            message: Some(message.into()),
            stack: None,
            error_truncated: false,
        }
    }

    pub fn eval_error(message: impl Into<String>, stack: Option<String>) -> Self {
        Self {
            stack,
            ..Self::err("eval_error", message)
        }
    }

    pub fn into_result(self) -> Result<DevPayload, DevError> {
        if self.v != PROTOCOL_VERSION {
            return Err(DevError::Protocol(
                "unsupported protocol version".to_owned(),
            ));
        }
        match (self.ok, self.payload, self.code) {
            (true, Some(payload), _) => Ok(payload),
            (false, _, Some(code)) => Err(DevError::Remote {
                code,
                message: self.message.unwrap_or_default(),
                stack: self.stack,
                truncated: self.error_truncated,
            }),
            _ => Err(DevError::Protocol("incomplete response".to_owned())),
        }
    }
}

#[derive(Debug)]
pub enum DevError {
    InvalidAppId,
    InvalidRequest(String),
    AppNotRunning,
    Timeout,
    Remote {
        code: String,
        message: String,
        stack: Option<String>,
        truncated: bool,
    },
    Protocol(String),
    Io(std::io::Error),
}

impl DevError {
    /// The error code of the protocol.
    pub fn code(&self) -> &str {
        match self {
            Self::InvalidAppId | Self::InvalidRequest(_) => "invalid_request",
            Self::AppNotRunning => "app_not_running",
            Self::Timeout => "timeout",
            Self::Remote { code, .. } => code,
            Self::Protocol(_) | Self::Io(_) => "internal_error",
        }
    }
}

impl fmt::Display for DevError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAppId => f.write_str("invalid app id"),
            Self::InvalidRequest(m) => write!(f, "invalid request: {m}"),
            Self::AppNotRunning => f.write_str("the app is not running"),
            Self::Timeout => f.write_str("request timed out"),
            Self::Remote { code, message, .. } => write!(f, "{code}: {message}"),
            Self::Protocol(m) => write!(f, "protocol error: {m}"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for DevError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for DevError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use transport::{
    DevServer, Endpoint, HandlerFuture, default_endpoint, local, new_secret, request, request_at,
};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod transport {
    use std::future::Future;
    use std::io;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::io::{
        AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
    };
    use tokio::sync::{Semaphore, watch};
    use tokio::task::JoinSet;

    use super::{
        DevError, DevPayload, DevRequest, DevResponse, MAX_CONCURRENT_REQUESTS,
        MAX_REQUEST_LINE_BYTES, MAX_RESPONSE_LINE_BYTES, PROTOCOL_VERSION, RequestLine,
        validate_app_id,
    };

    /// How long the server waits for the request line, and for the client to close.
    const IO_TIMEOUT: Duration = Duration::from_secs(2);

    pub type HandlerFuture = Pin<Box<dyn Future<Output = DevResponse> + Send>>;
    type Handler = Arc<dyn Fn(DevRequest) -> HandlerFuture + Send + Sync>;

    pub use imp::Endpoint;

    /// The endpoint of the developer CLI of `app_id`.
    pub fn default_endpoint(app_id: &str) -> Result<Endpoint, DevError> {
        local::endpoint(app_id, "dev")
    }

    /// The transport without the developer protocol, for another local endpoint of a desktop app: the
    /// same places and the same checks of who is on the other side (this user only), with the caller's
    /// protocol on the connections.
    pub mod local {
        use std::future::Future;
        use std::io;

        use tokio::io::AsyncRead;
        use tokio::sync::watch;
        use tokio::task::JoinHandle;

        use super::{DevError, LineError, imp};

        pub use imp::{ClientStream, Endpoint, ServerStream};

        /// How an endpoint is opened and checked.
        #[derive(Debug, Clone, Copy, Default)]
        pub struct Options {
            /// Windows only. The app may run with the administrator's rights while the other side does
            /// not: the pipe gets a medium integrity label, so that the same user's normal processes can
            /// open it, and a client accepts a server whose process it may not open (the owner of the
            /// pipe is checked either way).
            pub across_elevation: bool,
        }

        /// The endpoint `<channel>` of `app_id`: `<runtime>/3pino-works/<app_id>/<channel>.sock`, or the
        /// named pipe `\\.\pipe\3pino-works-<app_id>-<channel>-<user SID>`. The developer CLI's is `dev`.
        pub fn endpoint(app_id: &str, channel: &str) -> Result<Endpoint, DevError> {
            imp::endpoint(app_id, channel)
        }

        /// A listening endpoint. Dropping it stops listening.
        pub struct Server {
            stop: watch::Sender<bool>,
            task: Option<JoinHandle<()>>,
            endpoint: Endpoint,
        }

        impl Server {
            /// Listens (call it inside a tokio runtime). Each connection of this user goes to `serve`
            /// in a task of its own. `stopped` turns true when the server stops; open tasks are aborted.
            pub fn bind<F, Fut>(
                endpoint: Endpoint,
                options: Options,
                serve: F,
            ) -> Result<Self, DevError>
            where
                F: Fn(ServerStream, watch::Receiver<bool>) -> Fut + Send + Sync + 'static,
                Fut: Future<Output = ()> + Send + 'static,
            {
                let listener = imp::Listener::bind(&endpoint, options)?;
                let (stop, stopped) = watch::channel(false);
                let task = tokio::spawn(listener.run(serve, stopped));
                Ok(Self {
                    stop,
                    task: Some(task),
                    endpoint,
                })
            }

            /// Stops accepting, aborts open connections and removes the socket.
            pub fn shutdown(&mut self) {
                if !self.stop.send_replace(true) {
                    imp::remove_endpoint(&self.endpoint);
                }
            }

            /// `shutdown`, then waits until the endpoint is released.
            pub async fn close(mut self) {
                self.shutdown();
                if let Some(task) = self.task.take() {
                    let _ = task.await;
                }
            }
        }

        impl Drop for Server {
            fn drop(&mut self) {
                self.shutdown();
            }
        }

        /// Connects to the server of `endpoint` after checking that it is this user's.
        pub async fn connect(endpoint: &Endpoint, options: Options) -> io::Result<ClientStream> {
            imp::connect(endpoint, options).await
        }

        /// Whether a connection failed because nothing listens (the app is not running).
        pub fn is_not_running(error: &io::Error) -> bool {
            // 2: ERROR_FILE_NOT_FOUND
            (cfg!(windows) && error.raw_os_error() == Some(2))
                || matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                )
        }

        /// Reads one line of at most `max` bytes, without the newline. `None`: the stream ended.
        pub async fn read_line<R: AsyncRead + Unpin>(
            reader: &mut R,
            max: usize,
        ) -> io::Result<Option<Vec<u8>>> {
            match super::read_line(reader, max).await {
                Ok(line) => Ok(Some(line)),
                Err(LineError::Closed) => Ok(None),
                Err(LineError::TooLong) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "line is too long",
                )),
                Err(LineError::Io(e)) => Err(e),
            }
        }

        /// Reads until the other side closes (at most 2 s), so that closing does not discard what was
        /// sent.
        pub async fn drain<S: AsyncRead + Unpin>(stream: &mut S) {
            super::drain(stream).await;
        }
    }

    /// A cryptographically random 128-bit value as 32 hex digits.
    pub fn new_secret() -> io::Result<String> {
        let mut bytes = [0u8; 16];
        imp::fill_random(&mut bytes)?;
        Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    enum LineError {
        Closed,
        TooLong,
        Io(io::Error),
    }

    /// Reads one line of at most `max` bytes, without the newline.
    async fn read_line<R: AsyncRead + Unpin>(
        reader: &mut R,
        max: usize,
    ) -> Result<Vec<u8>, LineError> {
        let mut line = Vec::new();
        BufReader::new(reader.take(max as u64 + 1))
            .read_until(b'\n', &mut line)
            .await
            .map_err(LineError::Io)?;
        if line.is_empty() {
            return Err(LineError::Closed);
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        } else if line.len() > max {
            return Err(LineError::TooLong);
        }
        Ok(line)
    }

    fn encode_response(response: &DevResponse) -> Vec<u8> {
        let fallback = |message: &str| {
            serde_json::to_vec(&DevResponse::err("internal_error", message)).unwrap_or_default()
        };
        let mut line = match serde_json::to_vec(response) {
            Ok(line) if line.len() <= MAX_RESPONSE_LINE_BYTES => line,
            Ok(_) => fallback("response is too large"),
            Err(_) => fallback("response could not be encoded"),
        };
        line.push(b'\n');
        line
    }

    async fn write_response<S: AsyncWrite + Unpin>(stream: &mut S, response: &DevResponse) {
        let line = encode_response(response);
        if stream.write_all(&line).await.is_ok() {
            let _ = stream.flush().await;
            let _ = stream.shutdown().await;
        }
    }

    /// Reads until the client closes, so that closing does not discard the response.
    async fn drain<S: AsyncRead + Unpin>(stream: &mut S) {
        let _ = tokio::time::timeout(IO_TIMEOUT, async {
            let mut buf = [0u8; 4096];
            while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
        })
        .await;
    }

    async fn serve<S>(
        mut stream: S,
        handler: Handler,
        limiter: Arc<Semaphore>,
        stopped: watch::Receiver<bool>,
    ) where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let Ok(permit) = limiter.try_acquire_owned() else {
            let busy = DevResponse::err("busy", "too many concurrent requests");
            write_response(&mut stream, &busy).await;
            drain(&mut stream).await;
            return;
        };
        let read =
            tokio::time::timeout(IO_TIMEOUT, read_line(&mut stream, MAX_REQUEST_LINE_BYTES)).await;
        let invalid = |message: String| DevResponse::err("invalid_request", message);
        let stopping = *stopped.borrow();
        let response = match read {
            Ok(Ok(line)) => match serde_json::from_slice::<RequestLine>(&line) {
                Ok(line) if line.v != PROTOCOL_VERSION => {
                    invalid("unsupported protocol version".to_owned())
                }
                Ok(line) => match line.request.validate() {
                    Ok(()) if !stopping => handler(line.request).await,
                    Ok(()) => return,
                    Err(e) => invalid(e.to_string()),
                },
                Err(_) => invalid("request is not valid".to_owned()),
            },
            Ok(Err(LineError::TooLong)) => invalid("request line is too long".to_owned()),
            Ok(Err(LineError::Closed | LineError::Io(_))) | Err(_) => return,
        };
        write_response(&mut stream, &response).await;
        drop(permit);
        drain(&mut stream).await;
    }

    /// A listening developer server. Dropping it stops listening.
    pub struct DevServer {
        server: local::Server,
    }

    impl DevServer {
        /// Listens on the default endpoint of `app_id`.
        pub async fn bind<F>(app_id: &str, handler: F) -> Result<Self, DevError>
        where
            F: Fn(DevRequest) -> HandlerFuture + Send + Sync + 'static,
        {
            let endpoint = default_endpoint(app_id)?;
            Self::bind_at(endpoint, handler).await
        }

        pub async fn bind_at<F>(endpoint: Endpoint, handler: F) -> Result<Self, DevError>
        where
            F: Fn(DevRequest) -> HandlerFuture + Send + Sync + 'static,
        {
            let handler: Handler = Arc::new(handler);
            let limiter = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
            let server = local::Server::bind(
                endpoint,
                local::Options::default(),
                move |stream, stopped| serve(stream, handler.clone(), limiter.clone(), stopped),
            )?;
            Ok(Self { server })
        }

        /// Stops accepting, aborts open connections and removes the socket.
        pub fn shutdown(&mut self) {
            self.server.shutdown();
        }

        /// `shutdown`, then waits until the endpoint is released.
        pub async fn close(self) {
            self.server.close().await;
        }
    }

    fn connect_error(e: io::Error) -> DevError {
        let missing = local::is_not_running(&e);
        // 231: ERROR_PIPE_BUSY
        if cfg!(windows) && e.raw_os_error() == Some(231) {
            DevError::Remote {
                code: "busy".to_owned(),
                message: "too many concurrent requests".to_owned(),
                stack: None,
                truncated: false,
            }
        } else if missing {
            DevError::AppNotRunning
        } else {
            DevError::Io(e)
        }
    }

    async fn exchange<S>(mut stream: S, request: &DevRequest) -> Result<DevPayload, DevError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut line = serde_json::to_vec(&RequestLine {
            v: PROTOCOL_VERSION,
            request: request.clone(),
        })
        .map_err(|e| DevError::Protocol(e.to_string()))?;
        line.push(b'\n');
        if line.len() > MAX_REQUEST_LINE_BYTES {
            return Err(DevError::InvalidRequest("request is too long".to_owned()));
        }
        // A busy server answers without reading, so read even when writing fails.
        let written = async {
            stream.write_all(&line).await?;
            stream.flush().await
        }
        .await;
        let answer = match read_line(&mut stream, MAX_RESPONSE_LINE_BYTES).await {
            Ok(answer) => answer,
            Err(error) => {
                written?;
                return Err(match error {
                    LineError::Closed => DevError::Protocol("closed without a response".to_owned()),
                    LineError::TooLong => {
                        DevError::Protocol("response line is too long".to_owned())
                    }
                    LineError::Io(e) => DevError::Io(e),
                });
            }
        };
        serde_json::from_slice::<DevResponse>(&answer)
            .map_err(|_| DevError::Protocol("response is not valid".to_owned()))?
            .into_result()
    }

    /// Sends one request to the running app of `app_id`.
    pub async fn request(
        app_id: &str,
        request: &DevRequest,
        timeout: Duration,
    ) -> Result<DevPayload, DevError> {
        let endpoint = default_endpoint(app_id)?;
        request_at(&endpoint, request, timeout).await
    }

    pub async fn request_at(
        endpoint: &Endpoint,
        request: &DevRequest,
        timeout: Duration,
    ) -> Result<DevPayload, DevError> {
        request.validate()?;
        tokio::time::timeout(timeout, async {
            let stream = local::connect(endpoint, local::Options::default())
                .await
                .map_err(connect_error)?;
            exchange(stream, request).await
        })
        .await
        .map_err(|_| DevError::Timeout)?
    }

    #[cfg(unix)]
    mod imp {
        use std::ffi::{CString, OsString};
        use std::fs;
        use std::future::Future;
        use std::io::{self, Read};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
        use std::path::{Path, PathBuf};
        use std::time::Duration;

        use tokio::net::{UnixListener, UnixStream};
        use tokio::sync::watch;

        use super::{DevError, JoinSet, local::Options, validate_app_id};

        pub type ServerStream = UnixStream;
        pub type ClientStream = UnixStream;

        /// The path of the socket.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Endpoint(PathBuf);

        impl Endpoint {
            pub fn from_path(path: PathBuf) -> Self {
                Self(path)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        /// `<base>/3pino-works/<app_id>` from the three folder variables.
        pub(super) fn app_dir(
            app_id: &str,
            runtime: Option<OsString>,
            config: Option<OsString>,
            home: Option<OsString>,
        ) -> Option<PathBuf> {
            let absolute = |v: Option<OsString>| v.map(PathBuf::from).filter(|p| p.is_absolute());
            let base = absolute(runtime)
                .or_else(|| absolute(config))
                .or_else(|| absolute(home).map(|p| p.join(".config")))?;
            Some(base.join("3pino-works").join(app_id))
        }

        fn default_dir(app_id: &str) -> Result<PathBuf, DevError> {
            validate_app_id(app_id)?;
            let var = std::env::var_os;
            app_dir(
                app_id,
                var("XDG_RUNTIME_DIR"),
                var("XDG_CONFIG_HOME"),
                var("HOME"),
            )
            .ok_or_else(|| io::Error::other("no folder for the socket").into())
        }

        pub(super) fn endpoint(app_id: &str, channel: &str) -> Result<Endpoint, DevError> {
            Ok(Endpoint(
                default_dir(app_id)?.join(format!("{channel}.sock")),
            ))
        }

        pub(super) fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
            fs::File::open("/dev/urandom")?.read_exact(bytes)
        }

        fn uid() -> u32 {
            // SAFETY: no arguments or memory access.
            unsafe { libc::geteuid() }
        }

        fn denied(what: &'static str) -> io::Error {
            io::Error::new(io::ErrorKind::PermissionDenied, what)
        }

        // Check from the root down so that another UID cannot substitute a component after
        // validation. In a root-owned sticky directory (e.g. /tmp) it cannot replace our entries.
        fn secure_parent(path: &Path, create: bool) -> io::Result<()> {
            let dir = path.parent().ok_or_else(|| denied("no IPC directory"))?;
            if !dir.is_absolute()
                || dir
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(denied("unsafe IPC directory path"));
            }
            let uid = uid();
            let mut ancestors: Vec<_> = dir.ancestors().collect();
            while let Some(part) = ancestors.pop() {
                let meta = match fs::symlink_metadata(part) {
                    Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                        match fs::DirBuilder::new().mode(0o700).create(part) {
                            Ok(()) => {}
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(e) => return Err(e),
                        }
                        fs::symlink_metadata(part)?
                    }
                    other => other?,
                };
                let mode = meta.mode();
                let trusted = if part == dir {
                    meta.uid() == uid && mode & 0o777 == 0o700
                } else {
                    (meta.uid() == uid || meta.uid() == 0)
                        && (mode & 0o022 == 0 || (meta.uid() == 0 && mode & 0o1000 != 0))
                };
                if !meta.is_dir() || !trusted {
                    return Err(denied(
                        "unsafe IPC directory ownership, permissions, or type",
                    ));
                }
            }
            Ok(())
        }

        pub(super) fn remove_endpoint(endpoint: &Endpoint) {
            if secure_parent(&endpoint.0, false).is_ok()
                && fs::symlink_metadata(&endpoint.0)
                    .is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid())
            {
                let _ = fs::remove_file(&endpoint.0);
            }
        }

        fn set_socket_mode(path: &Path) -> io::Result<()> {
            let name = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: the name is NUL-terminated. Do not chmod the target of a link.
            if unsafe {
                libc::fchmodat(
                    libc::AT_FDCWD,
                    name.as_ptr(),
                    0o600,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } == 0
            {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        fn verify_uid(stream: &UnixStream, expected: u32) -> io::Result<()> {
            if stream.peer_cred()?.uid() != expected {
                return Err(denied("the local IPC peer belongs to another user"));
            }
            Ok(())
        }

        pub(super) struct Listener {
            listener: UnixListener,
            owner_uid: u32,
        }

        impl Listener {
            pub(super) fn bind(endpoint: &Endpoint, _options: Options) -> Result<Self, DevError> {
                let path = &endpoint.0;
                secure_parent(path, true)?;
                match fs::symlink_metadata(path) {
                    Ok(meta) => {
                        if !meta.file_type().is_socket() || meta.uid() != uid() {
                            return Err(io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "the socket path is not a socket",
                            )
                            .into());
                        }
                        if std::os::unix::net::UnixStream::connect(path).is_ok() {
                            return Err(io::Error::new(
                                io::ErrorKind::AddrInUse,
                                "another instance is listening",
                            )
                            .into());
                        }
                        fs::remove_file(path)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                let listener = UnixListener::bind(path)?;
                if let Err(e) = set_socket_mode(path) {
                    remove_endpoint(endpoint);
                    return Err(e.into());
                }
                let owner_uid = uid();
                Ok(Self {
                    listener,
                    owner_uid,
                })
            }

            pub(super) async fn run<F, Fut>(self, serve: F, mut stopped: watch::Receiver<bool>)
            where
                F: Fn(ServerStream, watch::Receiver<bool>) -> Fut,
                Fut: Future<Output = ()> + Send + 'static,
            {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        _ = stopped.changed() => break,
                        Some(_) = connections.join_next() => {}
                        accepted = self.listener.accept() => match accepted {
                            Ok((stream, _)) => {
                                if verify_uid(&stream, self.owner_uid).is_ok() && !*stopped.borrow() {
                                    connections.spawn(serve(stream, stopped.clone()));
                                }
                            }
                            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                        },
                    }
                }
                connections.shutdown().await;
            }
        }

        pub(super) async fn connect(
            endpoint: &Endpoint,
            _options: Options,
        ) -> io::Result<UnixStream> {
            secure_parent(&endpoint.0, false)?;
            let meta = fs::symlink_metadata(&endpoint.0)?;
            if !meta.file_type().is_socket() || meta.uid() != uid() || meta.mode() & 0o777 != 0o600
            {
                return Err(denied("unsafe IPC socket ownership, permissions, or type"));
            }
            let stream = UnixStream::connect(&endpoint.0).await?;
            verify_uid(&stream, uid())?;
            Ok(stream)
        }

        #[cfg(test)]
        #[tokio::test]
        async fn peer_uid_must_match_the_expected_identity() {
            let (stream, _peer) = UnixStream::pair().unwrap();
            assert!(verify_uid(&stream, uid()).is_ok());
            assert_eq!(
                verify_uid(&stream, uid() ^ 1).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }

    #[cfg(windows)]
    mod imp {
        use std::ffi::c_void;
        use std::future::Future;
        use std::io;
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use std::time::Duration;

        use tokio::net::windows::named_pipe::{
            ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
        };
        use tokio::sync::watch;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
        use windows_sys::Win32::Security::Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        use windows_sys::Win32::Security::{
            GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        };
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        use super::{DevError, JoinSet, local::Options, validate_app_id};

        pub type ServerStream = NamedPipeServer;
        pub type ClientStream = NamedPipeClient;

        /// The name of the pipe.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Endpoint(String);

        impl Endpoint {
            pub fn from_pipe_name(name: String) -> Self {
                Self(name)
            }

            pub fn pipe_name(&self) -> &str {
                &self.0
            }
        }

        /// A process token's user SID as text (`S-1-5-21-…`).
        fn token_user_sid(process: HANDLE) -> io::Result<String> {
            // SAFETY: the handle and the allocated text are released here, and the buffer is
            // large enough and aligned for TOKEN_USER.
            unsafe {
                let mut token: HANDLE = std::ptr::null_mut();
                if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut len = 0u32;
                GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
                let mut buf = vec![0u64; (len as usize).div_ceil(8)];
                let ok = GetTokenInformation(
                    token,
                    TokenUser,
                    buf.as_mut_ptr().cast::<c_void>(),
                    len,
                    &mut len,
                );
                let failure = io::Error::last_os_error();
                CloseHandle(token);
                if ok == 0 {
                    return Err(failure);
                }
                let user = &*buf.as_ptr().cast::<TOKEN_USER>();
                sid_text(user.User.Sid)
            }
        }

        /// `sid` must be a valid SID from the OS for the duration of this call.
        unsafe fn sid_text(sid: PSID) -> io::Result<String> {
            let mut text: *mut u16 = std::ptr::null_mut();
            // SAFETY: the caller supplies a live SID. The OS allocates the terminated string.
            unsafe {
                if ConvertSidToStringSidW(sid, &mut text) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let n = (0..).take_while(|&i| *text.add(i) != 0).count();
                let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
                LocalFree(text.cast::<c_void>());
                Ok(sid)
            }
        }

        fn pipe_owner(client: &NamedPipeClient) -> io::Result<String> {
            let mut sid: PSID = std::ptr::null_mut();
            let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: the live pipe handle and requested output pointers are valid.
            let status = unsafe {
                GetSecurityInfo(
                    client.as_raw_handle(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    &mut sid,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut descriptor,
                )
            };
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            // SAFETY: the SID lives in the descriptor returned by GetSecurityInfo.
            unsafe {
                let owner = sid_text(sid);
                LocalFree(descriptor);
                owner
            }
        }

        fn user_sid() -> io::Result<String> {
            // SAFETY: the current process pseudo-handle is always valid.
            token_user_sid(unsafe { GetCurrentProcess() })
        }

        /// The user of the process of the pipe's server.
        fn server_process_user(client: &NamedPipeClient) -> io::Result<String> {
            let mut pid = 0;
            // SAFETY: the connected pipe is live and pid is an output u32.
            if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the returned handle, if any, is owned by this function.
            let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenProcess returned a valid new handle.
            let process = unsafe { OwnedHandle::from_raw_handle(process) };
            token_user_sid(process.as_raw_handle())
        }

        fn verify_server_user(
            client: &NamedPipeClient,
            expected: &str,
            across_elevation: bool,
        ) -> io::Result<()> {
            // The connected object itself, independent of the lifetime/reuse of the server's PID: another
            // user cannot make a pipe that names this user as its owner
            let owned = pipe_owner(client)? == expected;
            let ours = match server_process_user(client) {
                Ok(user) => owned && user == expected,
                // 5: ERROR_ACCESS_DENIED. A server with the administrator's rights may refuse the query
                Err(e) if across_elevation && e.raw_os_error() == Some(5) => owned,
                Err(e) => return Err(e),
            };
            if !ours {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the local IPC server belongs to another user",
                ));
            }
            Ok(())
        }

        pub(super) fn endpoint(app_id: &str, channel: &str) -> Result<Endpoint, DevError> {
            validate_app_id(app_id)?;
            let sid = user_sid()?;
            Ok(Endpoint(format!(
                r"\\.\pipe\3pino-works-{app_id}-{channel}-{sid}"
            )))
        }

        pub(super) fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
            // SAFETY: the pointer and the length describe `bytes`.
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!("BCryptGenRandom: {status:#x}")))
            }
        }

        /// The pipe goes away with its last handle.
        pub(super) fn remove_endpoint(_endpoint: &Endpoint) {}

        /// Only this user (and the system) may open the pipe.
        struct Security {
            attrs: SECURITY_ATTRIBUTES,
            descriptor: PSECURITY_DESCRIPTOR,
        }

        // SAFETY: the descriptor is only read after it is made.
        unsafe impl Send for Security {}
        // SAFETY: as above.
        unsafe impl Sync for Security {}

        fn sddl(sid: &str, across_elevation: bool) -> String {
            let mut sddl = format!("O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;SY)");
            if across_elevation {
                // Medium integrity, no write up: an elevated process's pipe is not writable by the same
                // user's normal processes without this label. Low integrity processes still cannot write
                sddl.push_str("S:(ML;;NW;;;ME)");
            }
            sddl
        }

        impl Security {
            fn for_user(sid: &str, across_elevation: bool) -> io::Result<Self> {
                let sddl: Vec<u16> = sddl(sid, across_elevation)
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
                let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
                // SAFETY: `sddl` is NUL-terminated and `descriptor` is freed on drop.
                let ok = unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        sddl.as_ptr(),
                        SDDL_REVISION_1,
                        &mut descriptor,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self {
                    attrs: SECURITY_ATTRIBUTES {
                        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                        lpSecurityDescriptor: descriptor,
                        bInheritHandle: 0,
                    },
                    descriptor,
                })
            }

            fn create(&mut self, name: &str, first: bool) -> io::Result<NamedPipeServer> {
                let mut options = ServerOptions::new();
                options
                    .first_pipe_instance(first)
                    .reject_remote_clients(true);
                // SAFETY: `attrs` and its descriptor live as long as `self`.
                unsafe {
                    options.create_with_security_attributes_raw(
                        name,
                        (&raw mut self.attrs).cast::<c_void>(),
                    )
                }
            }
        }

        impl Drop for Security {
            fn drop(&mut self) {
                // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
                unsafe { LocalFree(self.descriptor) };
            }
        }

        pub(super) struct Listener {
            name: String,
            security: Security,
            server: NamedPipeServer,
        }

        impl Listener {
            pub(super) fn bind(endpoint: &Endpoint, options: Options) -> Result<Self, DevError> {
                let mut security = Security::for_user(&user_sid()?, options.across_elevation)?;
                // first: a pipe of that name that already exists is not ours
                let server = security.create(&endpoint.0, true)?;
                Ok(Self {
                    name: endpoint.0.clone(),
                    security,
                    server,
                })
            }

            pub(super) async fn run<F, Fut>(mut self, serve: F, mut stopped: watch::Receiver<bool>)
            where
                F: Fn(ServerStream, watch::Receiver<bool>) -> Fut,
                Fut: Future<Output = ()> + Send + 'static,
            {
                let mut connections = JoinSet::new();
                loop {
                    tokio::select! {
                        biased;
                        _ = stopped.changed() => break,
                        Some(_) = connections.join_next() => {}
                        connected = self.server.connect() => {
                            if *stopped.borrow() {
                                break;
                            }
                            // Make the next instance first, so that the name stays ours
                            let next = match self.security.create(&self.name, false) {
                                Ok(next) => next,
                                Err(e) => {
                                    eprintln!("local ipc: cannot create the next pipe of {}: {e}", self.name);
                                    break;
                                }
                            };
                            let stream = std::mem::replace(&mut self.server, next);
                            if connected.is_ok() {
                                connections.spawn(serve(stream, stopped.clone()));
                            } else {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
                connections.shutdown().await;
            }
        }

        pub(super) async fn connect(
            endpoint: &Endpoint,
            options: Options,
        ) -> io::Result<NamedPipeClient> {
            let mut attempts = 0;
            loop {
                match ClientOptions::new().open(&endpoint.0) {
                    // 231: ERROR_PIPE_BUSY
                    Err(e) if e.raw_os_error() == Some(231) && attempts < 40 => {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Ok(client) => {
                        verify_server_user(&client, &user_sid()?, options.across_elevation)
                            .map_err(|e| {
                                io::Error::new(
                                    io::ErrorKind::PermissionDenied,
                                    format!("could not verify the local IPC server: {e}"),
                                )
                            })?;
                        return Ok(client);
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[tokio::test]
            async fn verifies_the_server_process_user_before_exchange() {
                let name = format!(
                    r"\\.\pipe\3pino-works-test-{}",
                    super::super::new_secret().unwrap()
                );
                let sid = user_sid().unwrap();
                let _server = Security::for_user(&sid, false)
                    .unwrap()
                    .create(&name, true)
                    .unwrap();
                let client = ClientOptions::new().open(name).unwrap();
                for across_elevation in [false, true] {
                    assert!(verify_server_user(&client, &sid, across_elevation).is_ok());
                    assert_eq!(
                        verify_server_user(&client, "S-1-0-0", across_elevation)
                            .unwrap_err()
                            .kind(),
                        io::ErrorKind::PermissionDenied
                    );
                }
            }

            #[test]
            fn the_pipe_is_open_to_the_user_and_the_system_only() {
                let sid = user_sid().unwrap();
                assert!(sid.starts_with("S-1-"), "{sid}");
                let plain = "O:S-1-5-1D:P(A;;GA;;;S-1-5-1)(A;;GA;;;SY)";
                assert_eq!(sddl("S-1-5-1", false), plain);
                assert_eq!(sddl("S-1-5-1", true), format!("{plain}S:(ML;;NW;;;ME)"));
                assert!(Security::for_user(&sid, false).is_ok());
                assert!(Security::for_user(&sid, true).is_ok());
                assert!(Security::for_user("not a sid", false).is_err());
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::super::{
            DomMatch, DomMode, DomResult, EvalResult, MobileAction, MobileResult, ScreenshotResult,
        };
        use super::*;

        const TIMEOUT: Duration = Duration::from_secs(10);

        /// A unique endpoint, so that parallel tests never collide.
        struct Test {
            endpoint: Endpoint,
            _dir: tempfile::TempDir,
        }

        fn setup() -> Test {
            let dir = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            let endpoint = Endpoint::from_path(dir.path().join("app").join("d.sock"));
            #[cfg(windows)]
            let endpoint = Endpoint::from_pipe_name(format!(
                r"\\.\pipe\3pino-works-test-{}",
                new_secret().unwrap()
            ));
            Test {
                endpoint,
                _dir: dir,
            }
        }

        impl Test {
            async fn send(&self, request: &DevRequest) -> Result<DevPayload, DevError> {
                request_at(&self.endpoint, request, TIMEOUT).await
            }
        }

        fn mobile() -> DevPayload {
            DevPayload::Mobile(MobileResult {
                forced: true,
                is_mobile: true,
            })
        }

        fn eval(code: &str) -> DevRequest {
            DevRequest::Eval {
                code: code.into(),
                timeout_ms: 1000,
            }
        }

        fn payload_for(request: &DevRequest) -> DevPayload {
            match request {
                DevRequest::Dom { .. } => DevPayload::Dom(DomResult {
                    total: 2,
                    returned: 1,
                    truncated: false,
                    truncated_bytes: false,
                    truncated_depth: false,
                    matches: vec![DomMatch {
                        present: true,
                        value: Some("<p>日本語</p>\n".repeat(20_000)),
                    }],
                }),
                DevRequest::Screenshot => DevPayload::Screenshot(ScreenshotResult {
                    // Larger than the request limit
                    png_base64: "A".repeat(MAX_REQUEST_LINE_BYTES * 2),
                    width: 2,
                    height: 2,
                    bytes: 3,
                }),
                DevRequest::Mobile { .. } => mobile(),
                DevRequest::Eval { code, .. } => DevPayload::Eval(EvalResult {
                    value_type: "string".into(),
                    json_serializable: true,
                    value: serde_json::json!(code),
                    display: code.clone(),
                    truncated: false,
                }),
            }
        }

        fn echo(request: DevRequest) -> HandlerFuture {
            Box::pin(async move {
                if let DevRequest::Eval { code, .. } = &request {
                    match code.as_str() {
                        "throw" => {
                            return DevResponse::eval_error("Error: x", Some("at x".into()));
                        }
                        "huge" => {
                            return DevResponse::success(payload_for(&eval(
                                &"x".repeat(MAX_RESPONSE_LINE_BYTES),
                            )));
                        }
                        "invalid_selector" | "no_match" | "window_hidden" | "window_minimized"
                        | "timeout" => return DevResponse::err(code.clone(), "m"),
                        _ => {}
                    }
                }
                DevResponse::success(payload_for(&request))
            })
        }

        #[tokio::test]
        async fn round_trips_every_operation() {
            let test = setup();
            let server = DevServer::bind_at(test.endpoint.clone(), echo)
                .await
                .unwrap();
            let dom = DevRequest::Dom {
                selector: "a[href=\"x=y\"] .b".into(),
                mode: DomMode::Css {
                    prop: "--accent".into(),
                },
                all: true,
                max_depth: Some(1),
                max_bytes: 10,
                limit: 2,
            };
            let requests = [
                dom,
                DevRequest::Screenshot,
                DevRequest::Mobile {
                    action: MobileAction::Status,
                },
                eval("1 + 1"),
            ];
            for request in requests {
                assert_eq!(test.send(&request).await.unwrap(), payload_for(&request));
            }
            server.close().await;
        }

        #[tokio::test]
        async fn propagates_errors_with_their_codes() {
            let test = setup();
            let _server = DevServer::bind_at(test.endpoint.clone(), echo)
                .await
                .unwrap();
            for code in [
                "invalid_selector",
                "no_match",
                "window_hidden",
                "window_minimized",
                "timeout",
            ] {
                let error = test.send(&eval(code)).await.unwrap_err();
                assert_eq!(error.code(), code, "{error}");
            }
            match test.send(&eval("throw")).await.unwrap_err() {
                DevError::Remote { code, stack, .. } => {
                    assert_eq!(code, "eval_error");
                    assert_eq!(stack.as_deref(), Some("at x"));
                }
                other => panic!("{other}"),
            }
            let error = test.send(&eval("huge")).await.unwrap_err();
            assert_eq!(error.code(), "internal_error", "{error}");
        }

        #[tokio::test]
        async fn no_server_means_the_app_is_not_running() {
            let test = setup();
            let error = test.send(&DevRequest::Screenshot).await.unwrap_err();
            assert!(matches!(error, DevError::AppNotRunning), "{error}");
        }

        #[tokio::test]
        async fn a_second_server_on_the_same_endpoint_is_rejected() {
            let test = setup();
            let _first = DevServer::bind_at(test.endpoint.clone(), echo)
                .await
                .unwrap();
            assert!(
                DevServer::bind_at(test.endpoint.clone(), echo)
                    .await
                    .is_err()
            );
            assert!(test.send(&DevRequest::Screenshot).await.is_ok());
        }

        async fn raw_request(endpoint: &Endpoint, bytes: &[u8]) -> DevResponse {
            let mut stream = local::connect(endpoint, local::Options::default())
                .await
                .unwrap();
            stream.write_all(bytes).await.unwrap();
            stream.flush().await.unwrap();
            let Ok(line) = read_line(&mut stream, MAX_RESPONSE_LINE_BYTES).await else {
                panic!("no response");
            };
            serde_json::from_slice(&line).unwrap()
        }

        #[tokio::test]
        async fn rejects_oversized_and_malformed_request_lines() {
            let test = setup();
            let _server = DevServer::bind_at(test.endpoint.clone(), echo)
                .await
                .unwrap();
            let long = vec![b'x'; MAX_REQUEST_LINE_BYTES + 100];
            for bytes in [
                &long[..],
                b"not json\n",
                b"{\"v\":2,\"op\":\"screenshot\"}\n",
                b"{\"v\":1,\"op\":\"other\"}\n",
            ] {
                let response = raw_request(&test.endpoint, bytes).await;
                assert_eq!(response.code.as_deref(), Some("invalid_request"));
            }
        }

        #[tokio::test]
        async fn limits_concurrent_requests() {
            let test = setup();
            let entered = Arc::new(AtomicUsize::new(0));
            let release = Arc::new(Semaphore::new(0));
            let (entered_in, release_in) = (entered.clone(), release.clone());
            let _server = DevServer::bind_at(test.endpoint.clone(), move |_| {
                let (entered, release) = (entered_in.clone(), release_in.clone());
                Box::pin(async move {
                    entered.fetch_add(1, Ordering::SeqCst);
                    release.acquire().await.unwrap().forget();
                    DevResponse::success(mobile())
                })
            })
            .await
            .unwrap();
            let mut waiting = JoinSet::new();
            for _ in 0..MAX_CONCURRENT_REQUESTS {
                let endpoint = test.endpoint.clone();
                waiting.spawn(async move {
                    request_at(&endpoint, &DevRequest::Screenshot, TIMEOUT).await
                });
            }
            tokio::time::timeout(TIMEOUT, async {
                while entered.load(Ordering::SeqCst) < MAX_CONCURRENT_REQUESTS {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let error = test.send(&DevRequest::Screenshot).await.unwrap_err();
            assert_eq!(error.code(), "busy", "{error}");
            release.add_permits(MAX_CONCURRENT_REQUESTS);
            while let Some(result) = waiting.join_next().await {
                assert!(result.unwrap().is_ok());
            }
        }

        #[tokio::test]
        async fn times_out_when_the_handler_does_not_answer() {
            let test = setup();
            let _server =
                DevServer::bind_at(test.endpoint.clone(), |_| Box::pin(std::future::pending()))
                    .await
                    .unwrap();
            let error = request_at(
                &test.endpoint,
                &DevRequest::Screenshot,
                Duration::from_millis(100),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, DevError::Timeout), "{error}");
        }

        #[test]
        fn secrets_are_random_hex() {
            let (a, b) = (new_secret().unwrap(), new_secret().unwrap());
            assert_eq!(a.len(), 32);
            assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
            assert_ne!(a, b);
        }

        #[test]
        fn default_endpoints_need_a_valid_app_id() {
            assert!(default_endpoint("app-a").is_ok());
            assert!(default_endpoint("App").is_err());
            assert!(default_endpoint("../x").is_err());
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn unix_files_are_private_and_the_socket_is_removed_on_shutdown() {
            use std::os::unix::fs::PermissionsExt;

            let test = setup();
            let path = test.endpoint.path().to_owned();
            let mut server = DevServer::bind_at(test.endpoint.clone(), echo)
                .await
                .unwrap();
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            assert_eq!(mode(&path), 0o600);
            // The accept loop takes connections of this user only (peer credentials)
            assert!(test.send(&DevRequest::Screenshot).await.is_ok());
            server.shutdown();
            assert!(!path.exists());
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn unix_replaces_stale_sockets_but_never_other_files() {
            let test = setup();
            let path = test.endpoint.path().to_owned();
            std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
                .create(path.parent().unwrap())
                .unwrap();
            drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
            assert!(path.exists());
            let server = DevServer::bind_at(test.endpoint.clone(), echo)
                .await
                .unwrap();
            server.close().await;

            std::fs::write(&path, "user data").unwrap();
            assert!(
                DevServer::bind_at(test.endpoint.clone(), echo)
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "user data");

            std::fs::remove_file(&path).unwrap();
            let target = path.with_file_name("target");
            std::fs::write(&target, "target").unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(
                DevServer::bind_at(test.endpoint.clone(), echo)
                    .await
                    .is_err()
            );
            assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn ipc_paths_reject_links_and_unsafe_modes_without_chmod() {
            use std::fs;
            use std::os::unix::fs::{PermissionsExt, symlink};

            let test = setup();
            let path = test.endpoint.path();
            let parent = path.parent().unwrap();
            let target = test._dir.path().join("target");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
            symlink(&target, parent).unwrap();
            assert!(
                DevServer::bind_at(test.endpoint.clone(), echo)
                    .await
                    .is_err()
            );
            assert!(test.send(&DevRequest::Screenshot).await.is_err());
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o755
            );
            fs::remove_file(parent).unwrap();

            fs::create_dir(parent).unwrap();
            fs::set_permissions(parent, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                DevServer::bind_at(test.endpoint.clone(), echo)
                    .await
                    .is_err()
            );
            assert_eq!(
                fs::metadata(parent).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }

        #[tokio::test]
        async fn stopping_rejects_a_waiting_connection_before_dispatch() {
            let (mut client, server) = tokio::io::duplex(1024);
            let (stop, stopped) = watch::channel(false);
            let handler: Handler = Arc::new(|_| panic!("stopped handler ran"));
            let task = tokio::spawn(serve(server, handler, Arc::new(Semaphore::new(1)), stopped));
            stop.send_replace(true);
            client
                .write_all(b"{\"v\":1,\"op\":\"screenshot\"}\n")
                .await
                .unwrap();
            task.await.unwrap();
        }

        #[cfg(unix)]
        #[test]
        fn unix_folder_prefers_absolute_runtime_then_config_then_home() {
            let path = |r: &str, c: &str, h: &str| {
                imp::app_dir("app", Some(r.into()), Some(c.into()), Some(h.into()))
                    .map(|p| p.display().to_string())
            };
            let tail = "3pino-works/app";
            assert_eq!(path("/r", "/c", "/h"), Some(format!("/r/{tail}")));
            assert_eq!(path("rel", "/c", "/h"), Some(format!("/c/{tail}")));
            assert_eq!(path("", "", "/h"), Some(format!("/h/.config/{tail}")));
            assert_eq!(path("", "", "rel"), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dom(edit: impl FnOnce(&mut DevRequest)) -> DevRequest {
        let mut request = DevRequest::Dom {
            selector: "p".into(),
            mode: DomMode::Outer,
            all: false,
            max_depth: None,
            max_bytes: DEFAULT_MAX_BYTES,
            limit: DEFAULT_LIMIT,
        };
        edit(&mut request);
        request
    }

    #[test]
    fn validates_requests() {
        assert!(dom(|_| {}).validate().is_ok());
        let bad = [
            dom(|r| {
                if let DevRequest::Dom { selector, .. } = r {
                    *selector = "  ".into();
                }
            }),
            dom(|r| {
                if let DevRequest::Dom { mode, .. } = r {
                    *mode = DomMode::Attr {
                        name: String::new(),
                    };
                }
            }),
            dom(|r| {
                if let DevRequest::Dom { max_bytes, .. } = r {
                    *max_bytes = MAX_ALLOWED_BYTES + 1;
                }
            }),
            dom(|r| {
                if let DevRequest::Dom { limit, .. } = r {
                    *limit = 0;
                }
            }),
            dom(|r| {
                if let DevRequest::Dom { max_depth, .. } = r {
                    *max_depth = Some(MAX_ALLOWED_DEPTH + 1);
                }
            }),
            DevRequest::Eval {
                code: " ".into(),
                timeout_ms: 1000,
            },
            DevRequest::Eval {
                code: "1".into(),
                timeout_ms: MAX_EVAL_TIMEOUT_MS + 1,
            },
        ];
        for request in bad {
            assert!(request.validate().is_err(), "{request:?}");
        }
    }

    #[test]
    fn validates_app_ids() {
        for ok in ["app-1", "a", "app-2"] {
            assert!(validate_app_id(ok).is_ok());
        }
        let long = "a".repeat(33);
        for bad in ["", "App", "a_b", "../x", "a b", long.as_str()] {
            assert!(validate_app_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn serializes_lines_as_flat_objects() {
        let line = serde_json::to_value(RequestLine {
            v: 1,
            request: DevRequest::Mobile {
                action: MobileAction::On,
            },
        })
        .unwrap();
        assert_eq!(
            line,
            serde_json::json!({"v": 1, "op": "mobile", "action": "on"})
        );
        let response = DevResponse::success(DevPayload::Mobile(MobileResult {
            forced: false,
            is_mobile: false,
        }));
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "v": 1, "ok": true, "kind": "mobile",
                "forced": false, "is_mobile": false
            })
        );
        let back: DevResponse = serde_json::from_value(value).unwrap();
        assert_eq!(back, response);
        let value = serde_json::to_value(DevResponse::err("busy", "m")).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"v": 1, "ok": false, "code": "busy", "message": "m"})
        );
    }
}
