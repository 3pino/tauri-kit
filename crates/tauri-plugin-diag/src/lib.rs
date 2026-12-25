//! Unified diagnostic log plugin for 3pino Works Tauri apps (Rust + Android Kotlin).
//!
//! Guarantees that previewed, uploaded, saved, and shared reports are byte-for-byte identical:
//! `diag_build` generates and caches the redacted report inside Rust and returns a `reportId`;
//! `diag_send`, `diag_save`, and `diag_share` accept only `reportId` and never accept arbitrary
//! text or file paths as arguments from WebView JavaScript.

pub mod config;
pub mod platform;
pub mod server;
pub mod writer;

pub use config::{DiagConfig, DiagHookContext, RateLimitConfig};
pub use diag_log::{
    self, BuiltReport, ExtraLog, Level, LogSource, ReportInput, ReportMeta, ReportSection,
    ServerReportPayload,
};
pub use server::{SendError, SendErrorKind, SendResult, ServerStatus};

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Manager, RunEvent, Runtime};
use writer::BackgroundWriter;

static PANIC_HOOK_INSTALLED: Once = Once::new();
static NEXT_REPORT_ID: AtomicU64 = AtomicU64::new(1);

const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_WEB_CONTEXT_ENTRIES: usize = 32;
const MAX_WEB_CONTEXT_KEY_CHARS: usize = 64;
const MAX_WEB_CONTEXT_VALUE_CHARS: usize = 2048;
const NATIVE_LOG_FILE: &str = "native.log";
const NATIVE_LOG_PREV_FILE: &str = "native.1.log";
const NATIVE_LOG_EXCERPT_BYTES: usize = 128 * 1024;

struct ProgressGuard(Arc<SharedHandleInner>);

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        self.0.set_progress(false, None, "");
    }
}

fn call_hook<T, F: FnOnce() -> T>(f: F) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| "panic".to_owned())
}

/// Progress snapshot returned by `diag_progress`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagProgress {
    pub active: bool,
    pub percent: Option<u8>,
    pub label: String,
}

/// Preview payload returned to the UI by `diag_build`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportPreview {
    pub report_id: u64,
    pub filename: String,
    pub bytes: usize,
    pub truncated: bool,
    pub created_at: String,
    pub text: String,
}

/// Result returned by `diag_save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub filename: String,
    pub saved: bool,
}

/// One log entry accepted by `diag_write_batch`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntryArg {
    pub level: Level,
    pub scope: String,
    pub message: String,
}

/// One key/value context entry supplied by the WebView via `diag_set_context`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextEntryArg {
    pub key: String,
    pub value: String,
}

struct CachedReport {
    report_id: u64,
    built: BuiltReport,
    device: Option<String>,
    summary: String,
}

struct SharedHandleInner {
    logs_dir: Option<PathBuf>,
    writer: BackgroundWriter,
    progress: Mutex<DiagProgress>,
}

impl SharedHandleInner {
    fn set_progress(&self, active: bool, percent: Option<u8>, label: impl Into<String>) {
        if let Ok(mut guard) = self.progress.lock() {
            *guard = DiagProgress {
                active,
                percent,
                label: label.into(),
            };
        }
    }

    fn get_progress(&self) -> DiagProgress {
        self.progress.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

struct ReportCoreState {
    cached: Mutex<Option<CachedReport>>,
    last_saved: Mutex<Option<PathBuf>>,
    web_context: Mutex<Vec<(String, String)>>,
    send_in_flight: AtomicBool,
}

impl Default for ReportCoreState {
    fn default() -> Self {
        Self {
            cached: Mutex::new(None),
            last_saved: Mutex::new(None),
            web_context: Mutex::new(Vec::new()),
            send_in_flight: AtomicBool::new(false),
        }
    }
}

impl ReportCoreState {
    fn snapshot_for(
        &self,
        report_id: u64,
    ) -> Result<(BuiltReport, Option<String>, String), SendError> {
        let guard = self
            .cached
            .lock()
            .map_err(|_| SendError::new(SendErrorKind::Server, "diagnostic state lock failed"))?;
        let Some(entry) = guard.as_ref() else {
            return Err(SendError::new(
                SendErrorKind::ReportExpired,
                "no diagnostic report is ready",
            ));
        };
        if entry.report_id != report_id {
            return Err(SendError::new(
                SendErrorKind::ReportExpired,
                "diagnostic report is outdated",
            ));
        }
        Ok((
            entry.built.clone(),
            entry.device.clone(),
            entry.summary.clone(),
        ))
    }

    fn clear_cache(&self) {
        if let Ok(mut guard) = self.cached.lock() {
            *guard = None;
        }
    }

    fn try_begin_send(&self) -> Result<SendFlightGuard<'_>, SendError> {
        if self
            .send_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(SendError::new(
                SendErrorKind::InFlight,
                "a diagnostic report upload is already in progress",
            ));
        }
        Ok(SendFlightGuard(&self.send_in_flight))
    }
}

struct InnerState<R: Runtime> {
    config: DiagConfig<R>,
    shared: Arc<SharedHandleInner>,
    os_label: Option<String>,
    core: ReportCoreState,
    #[cfg(feature = "server")]
    http_cache: server::HttpClientCache,
}

impl<R: Runtime> InnerState<R> {
    fn hook_ctx<'a>(&'a self, app: &'a AppHandle<R>) -> DiagHookContext<'a, R> {
        DiagHookContext {
            app,
            logs_dir: self.shared.logs_dir.as_deref(),
        }
    }
}

struct PluginState<R: Runtime>(Arc<InnerState<R>>);

/// Cloneable handle apps can use from Rust to write diagnostic logs or update progress.
#[derive(Clone)]
pub struct DiagHandle {
    shared: Arc<SharedHandleInner>,
}

impl DiagHandle {
    /// Writes a log entry asynchronously without blocking the calling thread.
    pub fn log(&self, level: Level, scope: &str, message: &str) {
        self.shared.writer.enqueue(level, scope, message);
    }

    /// Writes an info-level log entry.
    pub fn info(&self, scope: &str, message: &str) {
        self.log(Level::Info, scope, message);
    }

    /// Writes a warn-level log entry.
    pub fn warn(&self, scope: &str, message: &str) {
        self.log(Level::Warn, scope, message);
    }

    /// Writes an error-level log entry.
    pub fn error(&self, scope: &str, message: &str) {
        self.log(Level::Error, scope, message);
    }

    /// Returns the resolved logs directory (if available).
    pub fn logs_dir(&self) -> Option<&Path> {
        self.shared.logs_dir.as_deref()
    }

    /// Total number of log entries dropped due to queue saturation.
    pub fn dropped_count(&self) -> u64 {
        self.shared.writer.dropped_count()
    }

    /// Flushes queued writes up to `timeout`.
    pub fn flush(&self, timeout: Duration) {
        self.shared.writer.flush(timeout);
    }

    /// Updates the progress indicator returned by `diag_progress`.
    pub fn set_progress(&self, active: bool, percent: Option<u8>, label: impl Into<String>) {
        self.shared.set_progress(active, percent, label);
    }
}

/// Extension trait for accessing [`DiagHandle`] from a Tauri `AppHandle` or `App`.
pub trait DiagExt<R: Runtime> {
    fn diag(&self) -> DiagHandle;
}

impl<R: Runtime, T: Manager<R>> DiagExt<R> for T {
    fn diag(&self) -> DiagHandle {
        self.state::<DiagHandle>().inner().clone()
    }
}

fn sanitize_single_line_capped(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .take(max_chars)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Normalizes WebView context entries with strict count/length bounds before caching.
pub fn sanitize_web_context(entries: Vec<ContextEntryArg>) -> Vec<(String, String)> {
    entries
        .into_iter()
        .take(MAX_WEB_CONTEXT_ENTRIES)
        .filter_map(|e| {
            let key = sanitize_single_line_capped(&e.key, MAX_WEB_CONTEXT_KEY_CHARS);
            if key.is_empty() {
                return None;
            }
            let value = sanitize_single_line_capped(&e.value, MAX_WEB_CONTEXT_VALUE_CHARS);
            Some((key, value))
        })
        .collect()
}

fn merge_context_sections(
    rust_context: Option<String>,
    web_context: &[(String, String)],
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(ctx) = rust_context {
        let trimmed = ctx.trim_end();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    if !web_context.is_empty() {
        let lines: Vec<String> = web_context
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        parts.push(lines.join("\n"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn resolve_logs_dir<R: Runtime>(
    config: &DiagConfig<R>,
    android_files_dir: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = &config.logs_dir_override {
        return Some(dir.clone());
    }
    #[cfg(target_os = "android")]
    {
        let files_dir = android_files_dir?;
        diag_log::android_logs_dir(files_dir, &config.app_id).ok()
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = android_files_dir;
        diag_log::desktop_logs_dir(&config.app_id).ok()
    }
}

fn install_panic_hook_once<R: Runtime>(config: &DiagConfig<R>, logs_dir: &Path) {
    if !config.install_panic_hook {
        return;
    }
    let dir = logs_dir.to_path_buf();
    let app = config.app_id.clone();
    let version = config.version.clone();
    let include_body = !config.strip_crash_body;
    PANIC_HOOK_INSTALLED.call_once(move || {
        let opts = diag_log::PanicHookOptions::new(dir, app, version).with_include_body(include_body);
        diag_log::install_panic_hook(opts);
    });
}

fn current_platform_id() -> &'static str {
    if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "other"
    }
}

/// RAII guard resetting `send_in_flight` even if a future is dropped or cancelled.
#[derive(Debug)]
struct SendFlightGuard<'a>(&'a AtomicBool);

impl Drop for SendFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[tauri::command]
async fn diag_write<R: Runtime>(
    app: AppHandle<R>,
    level: Level,
    scope: String,
    message: String,
) -> Result<(), String> {
    app.state::<DiagHandle>()
        .shared
        .writer
        .enqueue(level, &scope, &message);
    Ok(())
}

#[tauri::command]
async fn diag_write_batch<R: Runtime>(
    app: AppHandle<R>,
    entries: Vec<LogEntryArg>,
) -> Result<(), String> {
    let writer = app.state::<DiagHandle>().shared.writer.clone();
    for entry in entries.into_iter().take(128) {
        writer.enqueue(entry.level, &entry.scope, &entry.message);
    }
    Ok(())
}

#[tauri::command]
async fn diag_set_context<R: Runtime>(
    app: AppHandle<R>,
    entries: Vec<ContextEntryArg>,
) -> Result<(), String> {
    let state = app.state::<PluginState<R>>().0.clone();
    let sanitized = sanitize_web_context(entries);
    if let Ok(mut guard) = state.core.web_context.lock() {
        *guard = sanitized;
    }
    Ok(())
}

#[tauri::command]
async fn diag_progress<R: Runtime>(app: AppHandle<R>) -> Result<DiagProgress, String> {
    Ok(app.state::<DiagHandle>().shared.get_progress())
}

#[tauri::command]
async fn diag_build<R: Runtime>(app: AppHandle<R>) -> Result<ReportPreview, String> {
    let state = app.state::<PluginState<R>>().0.clone();
    state.shared.set_progress(true, Some(10), "情報を集めています");
    let _progress_guard = ProgressGuard(state.shared.clone());

    #[cfg(target_os = "android")]
    let android_sections = {
        let channels = state.config.android_notification_channels.clone();
        let include_exit_desc = !state.config.strip_crash_body;
        let app_clone = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut sections = Vec::new();
            if let Ok(text) = platform::android::device_state(&app_clone, channels) {
                if !text.trim().is_empty() {
                    sections.push(ReportSection {
                        title: "device".to_owned(),
                        body: text,
                    });
                }
            }
            if let Ok(text) = platform::android::exit_reasons(&app_clone, include_exit_desc) {
                if !text.trim().is_empty() {
                    sections.push(ReportSection {
                        title: "exit_reasons".to_owned(),
                        body: text,
                    });
                }
            }
            if let Ok(custom) = platform::android::native_sections(&app_clone) {
                for s in custom {
                    if !s.title.trim().is_empty() && !s.body.trim().is_empty() {
                        sections.push(ReportSection {
                            title: s.title,
                            body: s.body,
                        });
                    }
                }
            }
            sections
        })
        .await
        .unwrap_or_default()
    };

    #[cfg(not(target_os = "android"))]
    let android_sections: Vec<ReportSection> = Vec::new();

    state.shared.set_progress(true, Some(45), "ログを読み込んでいます");

    let build_state = state.clone();
    let app_for_build = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        build_state.shared.writer.flush(FLUSH_TIMEOUT);

        let cfg = &build_state.config;
        let ctx = build_state.hook_ctx(&app_for_build);
        let os_label = build_state.os_label.clone().unwrap_or_else(|| {
            #[cfg(target_os = "android")]
            {
                "Android".to_owned()
            }
            #[cfg(not(target_os = "android"))]
            {
                platform::desktop_os_label()
            }
        });

        let device = cfg
            .device_label
            .as_ref()
            .and_then(|f| call_hook(|| f(&ctx)).ok().flatten());
        let web_context = build_state
            .core
            .web_context
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let rust_context = cfg.context.as_ref().and_then(|f| match call_hook(|| f(&ctx)) {
            Ok(v) => v,
            Err(_) => Some("(read failed: panic)".to_owned()),
        });
        let merged_context = merge_context_sections(rust_context, &web_context);

        let meta = ReportMeta::new(
            cfg.app_id.clone(),
            cfg.app_name.clone(),
            cfg.version.clone(),
            current_platform_id(),
            os_label,
        );

        let mut extra_logs = match cfg.extra_logs.as_ref() {
            Some(f) => call_hook(|| f(&ctx)).unwrap_or_else(|_| {
                vec![ExtraLog::Inline {
                    title: "extra_logs".to_owned(),
                    content: "(read failed: panic)".to_owned(),
                    max_bytes: None,
                }]
            }),
            None => Vec::new(),
        };
        if let Some(dir) = &build_state.shared.logs_dir {
            for (name, title) in [
                (NATIVE_LOG_PREV_FILE, "native_log_prev"),
                (NATIVE_LOG_FILE, "native_log"),
            ] {
                let path = dir.join(name);
                if path.is_file() {
                    extra_logs.push(ExtraLog::File {
                        title: title.to_owned(),
                        path,
                        max_bytes: NATIVE_LOG_EXCERPT_BYTES,
                    });
                }
            }
        }

        let mut sections = android_sections;
        if let Some(extra_fn) = &cfg.extra_sections {
            match call_hook(|| extra_fn(&ctx)) {
                Ok(list) => sections.extend(list),
                Err(_) => sections.push(ReportSection {
                    title: "extra_sections".to_owned(),
                    body: "(read failed: panic)".to_owned(),
                }),
            }
        }

        let mut input = ReportInput::new(meta);
        input.max_bytes = cfg.max_report_bytes;
        input.home_override = cfg.home_override.clone();
        input.context = merged_context;
        input.crash_extra = match cfg.crash_extra.as_ref() {
            Some(f) => {
                call_hook(|| f(&ctx)).unwrap_or_else(|_| vec!["(read failed: panic)".to_owned()])
            }
            None => Vec::new(),
        };
        input.extra_logs = extra_logs;
        input.extra_sections = sections;
        input.device = device.clone();

        if let Some(dir) = &build_state.shared.logs_dir {
            input.logs_dir = Some(dir.clone());
            input.log_source = if cfg.multi_process {
                LogSource::MultiProcess {
                    dir: dir.clone(),
                    max_bytes: cfg.log_excerpt_bytes,
                }
            } else {
                LogSource::SingleProcess {
                    dir: dir.clone(),
                    max_bytes: cfg.log_excerpt_bytes,
                }
            };
        }

        // Build once to let summary_fn inspect the report body, then rebuild with summary in
        // `===== app =====` when a non-empty summary is returned so preview and upload match exactly.
        let initial = diag_log::build_report(input.clone()).map_err(|e| e.to_string())?;
        let summary = cfg
            .summary_fn
            .as_ref()
            .and_then(|f| call_hook(|| f(&ctx, &initial.text)).ok())
            .unwrap_or_default();
        let built = if !summary.trim().is_empty() {
            input.summary = Some(summary.clone());
            diag_log::build_report(input).map_err(|e| e.to_string())?
        } else {
            initial
        };

        let report_id = NEXT_REPORT_ID.fetch_add(1, Ordering::Relaxed);
        let preview = ReportPreview {
            report_id,
            filename: built.filename.clone(),
            bytes: built.bytes,
            truncated: built.truncated,
            created_at: built.meta.created_at.clone(),
            text: built.text.clone(),
        };

        if let Ok(mut guard) = build_state.core.cached.lock() {
            *guard = Some(CachedReport {
                report_id,
                built,
                device,
                summary,
            });
        }

        Ok::<ReportPreview, String>(preview)
    })
    .await
    .map_err(|e| e.to_string())?;

    state.shared.set_progress(false, None, "");
    result
}

#[tauri::command]
async fn diag_clear<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let state = app.state::<PluginState<R>>().0.clone();
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        state.shared.writer.reset(FLUSH_TIMEOUT);
        if let Some(dir) = &state.shared.logs_dir {
            let res = if state.config.multi_process {
                diag_log::clear_multi_dir(dir)
            } else {
                diag_log::clear_logs_dir(dir)
            };
            res.map_err(|e| e.to_string())?;
            for name in [NATIVE_LOG_FILE, NATIVE_LOG_PREV_FILE] {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
        #[cfg(target_os = "android")]
        let _ = platform::android::clear_native(&app_clone);

        if let Some(clear_extra) = &state.config.clear_extra {
            let ctx = state.hook_ctx(&app_clone);
            clear_extra(&ctx);
        }
        state.core.clear_cache();
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn diag_save<R: Runtime>(app: AppHandle<R>, report_id: u64) -> Result<SaveResult, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, report_id);
        Err("saving to Downloads is desktop only".to_owned())
    }
    #[cfg(not(target_os = "android"))]
    {
        let state = app.state::<PluginState<R>>().0.clone();
        let (built, _, _) = state.core.snapshot_for(report_id).map_err(|e| e.message)?;
        let downloads_dir = app
            .path()
            .download_dir()
            .or_else(|_| app.path().home_dir().map(|h| h.join("Downloads")))
            .map_err(|e| e.to_string())?;
        let filename = built.filename.clone();
        let fallback_name = filename.clone();
        let text = built.text;

        let saved_path = tauri::async_runtime::spawn_blocking(move || {
            platform::save_unique_file(&downloads_dir, &filename, &text)
        })
        .await
        .map_err(|e| e.to_string())??;

        let saved_name = saved_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&fallback_name)
            .to_owned();

        if let Ok(mut guard) = state.core.last_saved.lock() {
            *guard = Some(saved_path);
        }

        Ok(SaveResult {
            filename: saved_name,
            saved: true,
        })
    }
}

#[tauri::command]
async fn diag_open_saved<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = app;
        Err("opening saved file is desktop only".to_owned())
    }
    #[cfg(not(target_os = "android"))]
    {
        let state = app.state::<PluginState<R>>().0.clone();
        let path = state
            .core
            .last_saved
            .lock()
            .map_err(|_| "failed to read saved report path".to_owned())?
            .clone()
            .ok_or_else(|| "no report has been saved yet".to_owned())?;
        if let Some(open_fn) = &state.config.open_saved {
            open_fn(&path)
        } else {
            platform::reveal_in_file_manager(&path)
        }
    }
}

#[tauri::command]
async fn diag_share<R: Runtime>(app: AppHandle<R>, report_id: u64) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, report_id);
        Err("sharing is Android only".to_owned())
    }
    #[cfg(target_os = "android")]
    {
        let state = app.state::<PluginState<R>>().0.clone();
        let (built, _, _) = state.core.snapshot_for(report_id).map_err(|e| e.message)?;
        let subject = format!("{} の診断ログ", state.config.app_name);
        let app_clone = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            platform::android::share(&app_clone, built.text, built.filename, subject)
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

#[tauri::command]
async fn diag_server_status<R: Runtime>(app: AppHandle<R>) -> Result<ServerStatus, String> {
    let state = app.state::<PluginState<R>>().0.clone();
    let app_clone = app.clone();
    let resolved = tauri::async_runtime::spawn_blocking(move || {
        let ctx = state.hook_ctx(&app_clone);
        let url = state.config.server_url.as_ref().and_then(|f| f(&ctx));
        let proxy = state.config.proxy_url.as_ref().and_then(|f| f(&ctx));
        (state, url, proxy)
    })
    .await
    .map_err(|e| e.to_string())?;

    let (state, url, proxy) = resolved;
    let Some(url) = url else {
        return Ok(ServerStatus::unconfigured());
    };
    #[cfg(feature = "server")]
    {
        let client = match state.http_cache.client_for(proxy.as_deref()) {
            Ok(c) => c,
            Err(_) => return Ok(ServerStatus::offline()),
        };
        Ok(server::check_server_status(&client, &url).await)
    }
    #[cfg(not(feature = "server"))]
    {
        let _ = (state, proxy);
        Ok(server::check_server_status(&url).await)
    }
}

#[tauri::command]
async fn diag_send<R: Runtime>(app: AppHandle<R>, report_id: u64) -> Result<SendResult, SendError> {
    let state = app.state::<PluginState<R>>().0.clone();
    let _flight = state.core.try_begin_send()?;

    let (built, device, summary) = state.core.snapshot_for(report_id)?;
    let app_clone = app.clone();
    let route_state = state.clone();
    let route = tauri::async_runtime::spawn_blocking(move || {
        let ctx = route_state.hook_ctx(&app_clone);
        let url = route_state.config.server_url.as_ref().and_then(|f| f(&ctx));
        let proxy = route_state.config.proxy_url.as_ref().and_then(|f| f(&ctx));
        (url, proxy)
    })
    .await
    .map_err(|e| SendError::new(SendErrorKind::Server, e.to_string()))?;

    let (url, proxy) = route;
    let url = url.ok_or_else(|| {
        SendError::new(SendErrorKind::NotConfigured, "server URL is not configured")
    })?;

    let payload = built.server_payload_with_device(summary, device.as_deref());

    #[cfg(feature = "server")]
    {
        let client = state
            .http_cache
            .client_for(proxy.as_deref())
            .map_err(|e| SendError::new(SendErrorKind::Server, e))?;
        server::upload_report(&client, &url, &payload).await
    }
    #[cfg(not(feature = "server"))]
    {
        let _ = proxy;
        server::upload_report(&url, &payload).await
    }
}

/// Initializes the `diag` plugin with app-specific configuration.
pub fn init<R: Runtime>(config: DiagConfig<R>) -> TauriPlugin<R> {
    Builder::<R>::new("diag")
        .setup(move |app, api| {
            let (android_files_dir, os_label): (Option<String>, Option<String>) = {
                #[cfg(target_os = "android")]
                {
                    let handle =
                        api.register_android_plugin("dev.threepino.diag", "DiagPlugin")?;
                    app.manage(platform::android::AndroidHandle(handle));
                    match platform::android::init(
                        app.app_handle(),
                        platform::AndroidInitArgs {
                            app_id: config.app_id.clone(),
                            install_crash_handler: config.install_android_crash_handler,
                            strip_crash_body: config.strip_crash_body,
                            process_tag: config.android_process_tag.clone(),
                        },
                    ) {
                        Ok(res) => (res.files_dir, res.os_label),
                        Err(_) => (None, None),
                    }
                }
                #[cfg(not(target_os = "android"))]
                {
                    let _ = api;
                    (None, Some(platform::desktop_os_label()))
                }
            };

            let logs_dir = resolve_logs_dir(&config, android_files_dir.as_deref());
            if let Some(dir) = &logs_dir {
                install_panic_hook_once(&config, dir);
            }

            let writer = BackgroundWriter::spawn(
                logs_dir.clone(),
                config.multi_process,
                config.rate_limit,
                config.write_filter.clone(),
            );

            let shared = Arc::new(SharedHandleInner {
                logs_dir,
                writer,
                progress: Mutex::new(DiagProgress::default()),
            });
            let inner = Arc::new(InnerState {
                config: config.clone(),
                shared: shared.clone(),
                os_label,
                core: ReportCoreState::default(),
                #[cfg(feature = "server")]
                http_cache: server::HttpClientCache::default(),
            });
            app.manage(DiagHandle { shared });
            app.manage(PluginState(inner));
            Ok(())
        })
        .on_event(|app, event| {
            if matches!(event, RunEvent::Exit | RunEvent::ExitRequested { .. }) {
                app.state::<DiagHandle>().shared.writer.flush(FLUSH_TIMEOUT);
                // a panic shortly before the exit may still be adding its backtrace to crash.log
                diag_log::wait_for_backtraces(FLUSH_TIMEOUT);
            }
        })
        .invoke_handler(tauri::generate_handler![
            diag_write,
            diag_write_batch,
            diag_set_context,
            diag_build,
            diag_clear,
            diag_save,
            diag_share,
            diag_open_saved,
            diag_server_status,
            diag_send,
            diag_progress,
        ])
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_built(text: &str) -> BuiltReport {
        let mut input = ReportInput::new(ReportMeta::new(
            "disnans",
            "Disnans",
            "0.2.98",
            "linux",
            "Linux x86_64",
        ));
        input.device = Some("pixel-9".into());
        input.summary = Some("startup check".into());
        input.log_source = LogSource::Inline(text.into());
        diag_log::build_report(input).unwrap()
    }

    #[test]
    fn report_core_state_guards_expired_cleared_and_double_send() {
        let core = ReportCoreState::default();
        assert_eq!(
            core.snapshot_for(1).unwrap_err().kind,
            SendErrorKind::ReportExpired
        );

        let built = sample_built("2026-12-25T09:00:00+09:00 I [app] hello");
        assert!(built.text.contains("device: pixel-9"));
        assert!(built.text.contains("summary: startup check"));

        *core.cached.lock().unwrap() = Some(CachedReport {
            report_id: 5,
            built: built.clone(),
            device: Some("pixel-9".into()),
            summary: "startup check".into(),
        });

        // Stale reportId fails.
        assert_eq!(
            core.snapshot_for(4).unwrap_err().kind,
            SendErrorKind::ReportExpired
        );
        // Matching reportId yields byte-for-byte identical body.
        let (snap, dev, sum) = core.snapshot_for(5).unwrap();
        assert_eq!(snap.text, built.text);
        assert_eq!(dev.as_deref(), Some("pixel-9"));
        assert_eq!(sum, "startup check");

        // Second concurrent send fails with InFlight until guard drops.
        let guard = core.try_begin_send().unwrap();
        assert_eq!(
            core.try_begin_send().unwrap_err().kind,
            SendErrorKind::InFlight
        );
        drop(guard);
        assert!(core.try_begin_send().is_ok());

        // After clear, snapshot is rejected.
        core.clear_cache();
        assert_eq!(
            core.snapshot_for(5).unwrap_err().kind,
            SendErrorKind::ReportExpired
        );
    }

    #[test]
    fn sanitizes_and_merges_web_context() {
        let raw = vec![
            ContextEntryArg {
                key: "chat\nstatus".into(),
                value: "connected\r\nuser=alice".into(),
            },
            ContextEntryArg {
                key: "   ".into(),
                value: "ignored".into(),
            },
        ];
        let sanitized = sanitize_web_context(raw);
        assert_eq!(
            sanitized,
            vec![("chat status".to_owned(), "connected  user=alice".to_owned())]
        );
        let merged = merge_context_sections(Some("server: ok".into()), &sanitized).unwrap();
        assert_eq!(merged, "server: ok\nchat status: connected  user=alice");
    }

    #[test]
    fn call_hook_isolates_panic() {
        assert_eq!(call_hook(|| 42), Ok(42));
        let err = call_hook::<(), _>(|| panic!("boom"));
        assert_eq!(err, Err("panic".to_owned()));
    }

    #[test]
    fn panic_strip_body_omits_message_and_location() {
        static SAW_HOOK: AtomicBool = AtomicBool::new(false);
        SAW_HOOK.store(false, Ordering::SeqCst);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            let formatted = diag_log::format_panic_info_with_options(
                info,
                "fixplor",
                "0.1.77",
                false,
                false,
            );
            assert!(!formatted.contains("secret-path-test"));
            assert!(!formatted.contains("location:"));
            assert!(formatted.contains("body: (omitted)"));
            SAW_HOOK.store(true, Ordering::SeqCst);
        }));
        let _ = std::panic::catch_unwind(|| {
            panic!("/home/user/secret-path-test.txt");
        });
        std::panic::set_hook(prev);
        assert!(SAW_HOOK.load(Ordering::SeqCst));
    }
}
