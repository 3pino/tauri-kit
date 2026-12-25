//! Unified diagnostic log plugin for 3pino Works Tauri apps (Rust + Android Kotlin).
//!
//! Guarantees that previewed, uploaded, saved, and shared reports are byte-for-byte identical:
//! `diag_build` generates and caches the redacted report inside Rust and returns a `reportId`;
//! `diag_send`, `diag_save`, and `diag_share` accept only `reportId` and never accept arbitrary
//! text or file paths from WebView JavaScript.

pub mod config;
pub mod platform;
pub mod server;
pub mod writer;

pub use config::{DiagConfig, RateLimitConfig};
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
use tauri::{AppHandle, Manager, Runtime};
use writer::BackgroundWriter;

static PANIC_HOOK_INSTALLED: Once = Once::new();
static NEXT_REPORT_ID: AtomicU64 = AtomicU64::new(1);

const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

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

struct CachedReport {
    report_id: u64,
    built: BuiltReport,
    device: Option<String>,
    summary: String,
}

struct InnerState {
    config: DiagConfig,
    logs_dir: Option<PathBuf>,
    os_label: Option<String>,
    writer: BackgroundWriter,
    cached: Mutex<Option<CachedReport>>,
    last_saved: Mutex<Option<PathBuf>>,
    progress: Mutex<DiagProgress>,
    send_in_flight: AtomicBool,
    #[cfg(feature = "server")]
    http_client: Option<reqwest::Client>,
}

impl InnerState {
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

    fn snapshot_for(&self, report_id: u64) -> Result<(BuiltReport, Option<String>, String), SendError> {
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
        Ok((entry.built.clone(), entry.device.clone(), entry.summary.clone()))
    }
}

/// Cloneable handle apps can use from Rust to write diagnostic logs or update progress.
#[derive(Clone)]
pub struct DiagHandle {
    inner: Arc<InnerState>,
}

impl DiagHandle {
    /// Writes a log entry asynchronously without blocking the calling thread.
    pub fn log(&self, level: Level, scope: &str, message: &str) {
        self.inner.writer.enqueue(level, scope, message);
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
        self.inner.logs_dir.as_deref()
    }

    /// Total number of log entries dropped due to queue saturation.
    pub fn dropped_count(&self) -> u64 {
        self.inner.writer.dropped_count()
    }

    /// Flushes queued writes up to `timeout`.
    pub fn flush(&self, timeout: Duration) {
        self.inner.writer.flush(timeout);
    }

    /// Updates the progress indicator returned by `diag_progress`.
    pub fn set_progress(&self, active: bool, percent: Option<u8>, label: impl Into<String>) {
        self.inner.set_progress(active, percent, label);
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

fn resolve_logs_dir(config: &DiagConfig, android_files_dir: Option<&str>) -> Option<PathBuf> {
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

fn install_panic_hook_once(config: &DiagConfig, logs_dir: &Path) {
    if !config.install_panic_hook {
        return;
    }
    let dir = logs_dir.to_path_buf();
    let app = config.app_id.clone();
    let version = config.version.clone();
    PANIC_HOOK_INSTALLED.call_once(move || {
        diag_log::install_panic_hook(diag_log::PanicHookOptions::new(dir, app, version));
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
        .inner
        .writer
        .enqueue(level, &scope, &message);
    Ok(())
}

#[tauri::command]
async fn diag_write_batch<R: Runtime>(
    app: AppHandle<R>,
    entries: Vec<LogEntryArg>,
) -> Result<(), String> {
    let writer = app.state::<DiagHandle>().inner.writer.clone();
    for entry in entries.into_iter().take(128) {
        writer.enqueue(entry.level, &entry.scope, &entry.message);
    }
    Ok(())
}

#[tauri::command]
async fn diag_progress<R: Runtime>(app: AppHandle<R>) -> Result<DiagProgress, String> {
    Ok(app.state::<DiagHandle>().inner.get_progress())
}

#[tauri::command]
async fn diag_build<R: Runtime>(app: AppHandle<R>) -> Result<ReportPreview, String> {
    let state = app.state::<DiagHandle>().inner.clone();
    state.set_progress(true, Some(10), "情報を集めています");

    #[cfg(target_os = "android")]
    let android_sections = {
        let channels = state.config.android_notification_channels.clone();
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
            if let Ok(text) = platform::android::exit_reasons(&app_clone) {
                if !text.trim().is_empty() {
                    sections.push(ReportSection {
                        title: "exit_reasons".to_owned(),
                        body: text,
                    });
                }
            }
            sections
        })
        .await
        .unwrap_or_default()
    };

    #[cfg(not(target_os = "android"))]
    let android_sections: Vec<ReportSection> = Vec::new();

    state.set_progress(true, Some(45), "ログを読み込んでいます");

    let build_state = state.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        build_state.writer.flush(FLUSH_TIMEOUT);

        let cfg = &build_state.config;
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

        let meta = ReportMeta::new(
            cfg.app_id.clone(),
            cfg.app_name.clone(),
            cfg.version.clone(),
            current_platform_id(),
            os_label,
        );
        let mut input = ReportInput::new(meta);
        input.max_bytes = cfg.max_report_bytes;
        input.home_override = cfg.home_override.clone();
        input.context = cfg.context.as_ref().and_then(|f| f());
        input.crash_extra = cfg.crash_extra.as_ref().map(|f| f()).unwrap_or_default();
        input.extra_logs = cfg.extra_logs.as_ref().map(|f| f()).unwrap_or_default();

        let mut sections = android_sections;
        if let Some(extra_fn) = &cfg.extra_sections {
            sections.extend(extra_fn());
        }
        input.extra_sections = sections;

        if let Some(dir) = &build_state.logs_dir {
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

        let built = diag_log::build_report(input).map_err(|e| e.to_string())?;
        let device = cfg.device_label.as_ref().and_then(|f| f());
        let summary = cfg
            .summary_fn
            .as_ref()
            .map(|f| f(&built.text))
            .unwrap_or_default();
        let report_id = NEXT_REPORT_ID.fetch_add(1, Ordering::Relaxed);
        let preview = ReportPreview {
            report_id,
            filename: built.filename.clone(),
            bytes: built.bytes,
            truncated: built.truncated,
            created_at: built.meta.created_at.clone(),
            text: built.text.clone(),
        };

        if let Ok(mut guard) = build_state.cached.lock() {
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

    state.set_progress(false, None, "");
    result
}

#[tauri::command]
async fn diag_clear<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let state = app.state::<DiagHandle>().inner.clone();
    tauri::async_runtime::spawn_blocking(move || {
        state.writer.reset(FLUSH_TIMEOUT);
        if let Some(dir) = &state.logs_dir {
            let res = if state.config.multi_process {
                diag_log::clear_multi_dir(dir)
            } else {
                diag_log::clear_logs_dir(dir)
            };
            res.map_err(|e| e.to_string())?;
        }
        if let Some(clear_extra) = &state.config.clear_extra {
            clear_extra();
        }
        if let Ok(mut guard) = state.cached.lock() {
            *guard = None;
        }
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
        let state = app.state::<DiagHandle>().inner.clone();
        let (built, _, _) = state.snapshot_for(report_id).map_err(|e| e.message)?;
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

        if let Ok(mut guard) = state.last_saved.lock() {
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
        let state = app.state::<DiagHandle>().inner.clone();
        let path = state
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
        let state = app.state::<DiagHandle>().inner.clone();
        let (built, _, _) = state.snapshot_for(report_id).map_err(|e| e.message)?;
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
    let state = app.state::<DiagHandle>().inner.clone();
    let Some(server_fn) = &state.config.server_url else {
        return Ok(ServerStatus::unconfigured());
    };
    let Some(url) = server_fn() else {
        return Ok(ServerStatus::unconfigured());
    };
    #[cfg(feature = "server")]
    {
        let Some(client) = &state.http_client else {
            return Ok(ServerStatus::offline());
        };
        Ok(server::check_server_status(client, &url).await)
    }
    #[cfg(not(feature = "server"))]
    {
        Ok(server::check_server_status(&url).await)
    }
}

#[tauri::command]
async fn diag_send<R: Runtime>(app: AppHandle<R>, report_id: u64) -> Result<SendResult, SendError> {
    let state = app.state::<DiagHandle>().inner.clone();

    if state
        .send_in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(SendError::new(
            SendErrorKind::InFlight,
            "a diagnostic report upload is already in progress",
        ));
    }
    let _flight = SendFlightGuard(&state.send_in_flight);

    let (built, device, summary) = state.snapshot_for(report_id)?;
    let url = state
        .config
        .server_url
        .as_ref()
        .and_then(|f| f())
        .ok_or_else(|| SendError::new(SendErrorKind::NotConfigured, "server URL is not configured"))?;

    let payload = built.server_payload_with_device(summary, device.as_deref());

    #[cfg(feature = "server")]
    {
        let client = state
            .http_client
            .as_ref()
            .ok_or_else(|| SendError::new(SendErrorKind::Server, "HTTP client unavailable"))?;
        server::upload_report(client, &url, &payload).await
    }
    #[cfg(not(feature = "server"))]
    {
        server::upload_report(&url, &payload).await
    }
}

/// Initializes the `diag` plugin with app-specific configuration.
pub fn init<R: Runtime>(config: DiagConfig) -> TauriPlugin<R> {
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

            #[cfg(feature = "server")]
            let http_client = server::build_http_client().ok();

            let inner = Arc::new(InnerState {
                config: config.clone(),
                logs_dir,
                os_label,
                writer,
                cached: Mutex::new(None),
                last_saved: Mutex::new(None),
                progress: Mutex::new(DiagProgress::default()),
                send_in_flight: AtomicBool::new(false),
                #[cfg(feature = "server")]
                http_client,
            });
            app.manage(DiagHandle { inner });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            diag_write,
            diag_write_batch,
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
