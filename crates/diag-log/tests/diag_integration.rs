use diag_log::time::parse_log_line_timestamp;
use diag_log::{
    build_report, clear_crash_log, clear_logs_dir, clear_multi_dir, prune_multi_dir,
    read_crash_log, read_file_tail, read_multi_dir, record_crash_with_limits, DiagError,
    ExtraLog, Level, LogSource, MultiProcessConfig, MultiProcessLog, PanicHookOptions,
    ReportInput, ReportMeta, ReportSection, SingleProcessLog, WorksHome, MAX_REPORT_BYTES,
    REPORT_SCHEMA_VERSION,
};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static PANIC_HOOK_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn single_process_append_rotate_read_clear() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let log = SingleProcessLog::with_limit(&logs, 220);

    for i in 0..8 {
        log.append(Level::Info, "net req", &format!("event {i}\nline2"))
            .unwrap();
    }

    assert!(log.current_path().exists());
    assert!(log.previous_path().exists());
    assert!(log.lock_path().exists());

    let content = log.read(4096).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert!(lines.len() >= 2);
    for line in &lines {
        assert!(parse_log_line_timestamp(line).is_some(), "bad timestamp: {line}");
        assert!(line.contains(" I [net_req] "), "bad format: {line}");
    }
    assert!(content.contains("event 7 line2"));
    assert!(!content.contains("event 7\nline2"));

    // Reading with a tiny cap keeps the newest line.
    let tail = log.read(120).unwrap();
    assert!(tail.len() <= 120);
    assert!(tail.contains("event 7 line2"));

    log.clear().unwrap();
    assert_eq!(log.read(4096).unwrap(), "");
    assert!(!log.current_path().exists());
    assert!(!log.previous_path().exists());
}

#[test]
fn log_line_caps_at_2000_chars() {
    let dir = tempfile::tempdir().unwrap();
    let log = SingleProcessLog::new(dir.path().join("logs"));
    let long_msg = "あ".repeat(2500);
    log.error("ui", &long_msg).unwrap();

    let text = log.read(64 * 1024).unwrap();
    let line = text.lines().next().unwrap();
    assert_eq!(line.chars().count(), diag_log::DEFAULT_MAX_LINE_CHARS);
    assert!(line.contains(" E [ui] "));
}

#[test]
fn multi_process_merge_rotate_prune_and_clear() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();

    // Mixed timezone offsets must sort in true UTC order.
    fs::write(
        logs.join("p-1-100.log"),
        "2026-12-25T09:00:02.000+09:00 I [a:100] second\n2026-12-25T00:00:04.000Z W [a:100] fourth\n",
    )
    .unwrap();
    fs::write(
        logs.join("p-2-200.log"),
        "2026-12-24T19:00:01.000-05:00 I [b:200] first\n2026-12-25T09:00:03.000+09:00 E [b:200] third\n",
    )
    .unwrap();

    let merged = read_multi_dir(&logs, 4096).unwrap();
    let lines: Vec<&str> = merged.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].ends_with("first"));
    assert!(lines[1].ends_with("second"));
    assert!(lines[2].ends_with("third"));
    assert!(lines[3].ends_with("fourth"));

    // Clear hides pre-clear entries while keeping future writes from a live writer.
    clear_multi_dir(&logs).unwrap();
    assert_eq!(read_multi_dir(&logs, 4096).unwrap(), "");
    std::thread::sleep(Duration::from_millis(5));

    let writer = MultiProcessLog::with_config(
        &logs,
        MultiProcessConfig {
            max_file_bytes: 200,
            max_total_bytes: 1024 * 1024,
            max_files: 40,
        },
    );
    for i in 0..8 {
        writer.info("ime", &format!("after-clear-{i}")).unwrap();
    }
    assert!(writer.previous_path().exists());
    let after = read_multi_dir(&logs, 4096).unwrap();
    assert!(after.contains("after-clear-7"));
    assert!(!after.contains("first"));

    // Prune removes oldest dead-pid files beyond count/size budget.
    let prune_dir = dir.path().join("prune");
    fs::create_dir_all(&prune_dir).unwrap();
    for i in 0..5 {
        let p = prune_dir.join(format!("p-{i}-99999999.log"));
        fs::write(&p, "x".repeat(100)).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    prune_multi_dir(
        &prune_dir,
        MultiProcessConfig {
            max_file_bytes: 256,
            max_total_bytes: 250,
            max_files: 10,
        },
        None,
    )
    .unwrap();
    let remaining = fs::read_dir(&prune_dir).unwrap().count();
    assert!(remaining <= 2);

    // clear_logs_dir clears single, crash, and multi-process files together.
    let single = SingleProcessLog::new(&logs);
    single.info("app", "single-entry").unwrap();
    record_crash_with_limits(&logs, "crash entry", 4096, 5).unwrap();
    clear_logs_dir(&logs).unwrap();
    assert_eq!(single.read(4096).unwrap(), "");
    assert_eq!(read_crash_log(&logs).unwrap(), "");
}

#[test]
fn crash_log_caps_entries_and_bytes_and_redacts() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");

    for i in 0..7 {
        record_crash_with_limits(
            &logs,
            &format!("panic #{i} token=secret{i}"),
            64 * 1024,
            5,
        )
        .unwrap();
    }
    let text = read_crash_log(&logs).unwrap();
    assert!(!text.contains("panic #0"));
    assert!(!text.contains("panic #1"));
    assert!(text.contains("panic #2"));
    assert!(text.contains("panic #6"));
    assert!(!text.contains("secret6"));
    assert!(text.contains("token=[REDACTED]"));

    // Byte cap drops oldest entries.
    let capped = dir.path().join("capped-logs");
    for i in 0..5 {
        record_crash_with_limits(
            &capped,
            &format!("entry-{i} {}", "z".repeat(300)),
            750,
            5,
        )
        .unwrap();
    }
    let capped_text = read_crash_log(&capped).unwrap();
    assert!(capped_text.len() <= 750);
    assert!(capped_text.contains("entry-4"));
    assert!(!capped_text.contains("entry-0"));

    clear_crash_log(&logs).unwrap();
    assert_eq!(read_crash_log(&logs).unwrap(), "");
}

#[test]
fn panic_hook_records_calls_previous_and_survives_io_error() {
    let _guard = PANIC_HOOK_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let prev_called = Arc::new(AtomicBool::new(false));
    let prev_flag = Arc::clone(&prev_called);

    let saved_original = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |_info| {
        prev_flag.store(true, Ordering::SeqCst);
    }));

    diag_log::install_panic_hook(PanicHookOptions {
        logs_dir: logs.clone(),
        app: "pinohub".to_owned(),
        version: "0.1.0".to_owned(),
        capture_backtrace: false,
    });

    let res = std::panic::catch_unwind(|| {
        panic!("boom password=hunter2");
    });
    assert!(res.is_err());
    assert!(prev_called.load(Ordering::SeqCst), "previous hook must run");

    let crash = read_crash_log(&logs).unwrap();
    assert!(crash.contains("app: pinohub 0.1.0"));
    assert!(crash.contains("boom password=[REDACTED]"));
    assert!(!crash.contains("hunter2"));

    // Now point logs_dir at a regular file so recording fails; must not nest panics.
    let bad_path = dir.path().join("not-a-dir");
    fs::write(&bad_path, b"blocker").unwrap();
    prev_called.store(false, Ordering::SeqCst);
    let fail_prev_called = Arc::new(AtomicBool::new(false));
    let fail_flag = Arc::clone(&fail_prev_called);
    let _ = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |_info| {
        fail_flag.store(true, Ordering::SeqCst);
    }));
    diag_log::install_panic_hook(PanicHookOptions {
        logs_dir: bad_path,
        app: "pinohub".to_owned(),
        version: "0.1.0".to_owned(),
        capture_backtrace: false,
    });
    let res2 = std::panic::catch_unwind(|| {
        panic!("second boom");
    });
    assert!(res2.is_err());
    assert!(fail_prev_called.load(Ordering::SeqCst));

    let _ = std::panic::take_hook();
    std::panic::set_hook(saved_original);
}

#[test]
fn build_report_matches_schema_redacts_once_and_respects_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let works = WorksHome::from_root(dir.path()).unwrap();
    let app_paths = works.app("pinohub").unwrap();
    let logs = app_paths.logs_dir();
    let log = SingleProcessLog::from_app_paths(&app_paths);
    log.info("net", "connected to https://alice:pw@example.com/?token=tok1")
        .unwrap();
    record_crash_with_limits(&logs, "crash auth_key=tskey-auth-1234567890", 4096, 5).unwrap();

    let extra_path = logs.join("core.log");
    fs::write(&extra_path, "core line api_key=sk_test_12345\n").unwrap();

    let mut meta = ReportMeta::new(
        "pinohub",
        "Pinohub",
        "v0.3.16-beta.5",
        "linux",
        "Ubuntu 24.04",
    );
    meta.created_at = "2026-12-25T08:50:27+09:00".to_owned();

    let mut input = ReportInput::new(meta);
    input.home_override = Some("/home/alice".to_owned());
    input.logs_dir = Some(logs.clone());
    input.context = Some("config=/home/alice/.3pino-works/pinohub\n{\"password\":\"s3cr3t\"}".to_owned());
    input.crash_extra.push("exit_info: reason=LOW_MEMORY".to_owned());
    input.log_source = LogSource::SingleProcess {
        dir: logs,
        max_bytes: 64 * 1024,
    };
    input.extra_logs.push(ExtraLog::File {
        title: "core\n=== fake ===".to_owned(),
        path: extra_path,
        max_bytes: 4096,
    });
    input.extra_sections.push(ReportSection {
        title: "notes".to_owned(),
        body: "Bearer abcdef1234567890".to_owned(),
    });

    let built = build_report(input).unwrap();
    assert!(!built.truncated);
    assert_eq!(built.bytes, built.text.len());
    assert!(built.bytes <= MAX_REPORT_BYTES);
    assert_eq!(built.filename, "pinohub-log-20261225-085027.txt");

    assert!(built.text.contains("===== app ====="));
    assert!(built.text.contains(&format!("schema: {REPORT_SCHEMA_VERSION}")));
    assert!(built.text.contains("app: pinohub"));
    assert!(built.text.contains("name: Pinohub"));
    assert!(built.text.contains("created_at: 2026-12-25T08:50:27+09:00"));
    assert!(built.text.contains("redacted: true"));
    assert!(built.text.contains("===== context ====="));
    assert!(built.text.contains("===== crash ====="));
    assert!(built.text.contains("===== log ====="));
    assert!(built.text.contains("exit_info: reason=LOW_MEMORY"));
    assert!(!built.text.contains("===== fake ====="));

    // All secrets and home paths must be gone.
    for leaked in [
        "/home/alice",
        "alice:pw",
        "tok1",
        "tskey-auth-1234567890",
        "sk_test_12345",
        "s3cr3t",
        "abcdef1234567890",
    ] {
        assert!(!built.text.contains(leaked), "secret leaked: {leaked}\n{}", built.text);
    }

    let payload = built.server_payload("report token=sumsecret");
    assert_eq!(payload.schema, REPORT_SCHEMA_VERSION);
    assert_eq!(payload.app, "pinohub");
    assert_eq!(payload.text, built.text);
    assert_eq!(payload.summary, "report token=[REDACTED]");
}

#[test]
fn build_report_truncates_to_budget_keeping_newest_log_lines() {
    let meta = ReportMeta::new("disnans", "Disnans", "0.2.98", "linux", "Ubuntu");
    let mut big = String::new();
    for i in 0..200 {
        big.push_str(&format!("2026-12-25T08:50:27.000+09:00 I [app] line-{i:03} {}\n", "あ".repeat(10)));
    }
    let mut input = ReportInput::new(meta);
    input.log_source = LogSource::Inline(big);
    input.max_bytes = 1200;

    let built = build_report(input).unwrap();
    assert!(built.truncated);
    assert!(built.text.len() <= 1200);
    assert_eq!(built.bytes, built.text.len());
    assert!(built.text.contains("line-199"));
    assert!(!built.text.contains("line-000"));
}

#[test]
fn read_file_tail_handles_multibyte_and_rejects_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    let log_file = logs.join("ext.log");
    let content = (0..50)
        .map(|i| format!("行-{i:02}: テストデータ\n"))
        .collect::<String>();
    fs::write(&log_file, content).unwrap();

    let tail = read_file_tail(&log_file, 160).unwrap();
    assert!(tail.len() <= 160);
    assert!(tail.starts_with("... (truncated)\n"));
    assert!(tail.contains("行-49"));

    // Works secrets path is always refused.
    let works_secret = dir.path().join(".3pino-works").join("pinohub").join("secrets").join("k.json");
    fs::create_dir_all(works_secret.parent().unwrap()).unwrap();
    fs::write(&works_secret, r#"{"token":"x"}"#).unwrap();
    assert!(matches!(
        read_file_tail(&works_secret, 1024),
        Err(DiagError::SecretsPathForbidden(_))
    ));
}

#[cfg(unix)]
#[test]
fn symlink_in_logs_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = dir.path().join("secrets");
    let logs = dir.path().join("logs");
    fs::create_dir_all(&secrets).unwrap();
    fs::create_dir_all(&logs).unwrap();
    let secret_file = secrets.join("session.json");
    fs::write(&secret_file, r#"{"token":"do-not-read"}"#).unwrap();

    let link = logs.join("app.log");
    std::os::unix::fs::symlink(&secret_file, &link).unwrap();

    let log = SingleProcessLog::new(&logs);
    assert!(matches!(
        log.append(Level::Info, "app", "hi"),
        Err(DiagError::SymlinkForbidden(_))
    ));
    assert!(matches!(
        log.read(1024),
        Err(DiagError::SymlinkForbidden(_))
    ));
    assert!(matches!(
        read_file_tail(&link, 1024),
        Err(DiagError::SecretsPathForbidden(_) | DiagError::SymlinkForbidden(_))
    ));
}
