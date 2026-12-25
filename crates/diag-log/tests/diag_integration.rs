use diag_log::time::parse_log_line_timestamp;
use diag_log::{
    build_report, clear_crash_log, clear_logs_dir, clear_multi_dir, prune_multi_dir,
    read_crash_log, read_file_tail, read_multi_dir, record_crash_with_limits, redact_home,
    redact_with_home, DiagError, ExtraLog, Level, LogSource, MultiProcessConfig, MultiProcessLog,
    PanicHookOptions, ReportInput, ReportMeta, ReportSection, SingleProcessLog, WorksHome,
    CLIPBOARD_SAFE_REPORT_BYTES, MAX_REPORT_BYTES, REPORT_SCHEMA_VERSION,
};
use std::fs::{self, OpenOptions};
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
fn log_line_redacts_before_truncating_and_caps_at_2000_chars() {
    let dir = tempfile::tempdir().unwrap();
    let log = SingleProcessLog::new(dir.path().join("logs"));
    let long_msg = "あ".repeat(2500);
    log.error("ui", &long_msg).unwrap();

    let text = log.read(64 * 1024).unwrap();
    let line = text.lines().next().unwrap();
    assert_eq!(line.chars().count(), diag_log::DEFAULT_MAX_LINE_CHARS);
    assert!(line.contains(" E [ui] "));

    // Long JSON line whose closing quote would be truncated must still be redacted on save.
    let secret_payload = format!(r#"{{"password":"supersecret{}"}}"#, "x".repeat(2500));
    log.warn("auth", &secret_payload).unwrap();
    let saved = fs::read_to_string(log.current_path()).unwrap();
    assert!(!saved.contains("supersecret"), "secret leaked into app.log");
    assert!(saved.contains(r#""password":"[REDACTED]"#));
}

#[test]
fn multi_process_attaches_process_pid_tid_and_redacts() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let writer = MultiProcessLog::new(&logs);
    writer.info("ime", "ready password=mysecret").unwrap();

    let merged = read_multi_dir(&logs, 4096).unwrap();
    let line = merged.lines().next().unwrap();
    assert!(line.contains(" I [ime] "), "scope must stay intact: {line}");
    let expected_tag = format!("[{}:{}:", writer.process_name(), writer.pid());
    assert!(
        line.contains(&expected_tag),
        "expected process/pid/tid tag {expected_tag} in line: {line}"
    );
    assert!(!line.contains("mysecret"));
    assert!(line.contains("password=[REDACTED]"));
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
fn multi_process_preserves_same_ms_order_and_survives_invalid_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();

    // Identical millisecond lines must stay in write order (`zeta` before `alpha`).
    let mut raw = Vec::new();
    raw.extend_from_slice(b"2026-12-25T09:00:02.123+09:00 I [a] zeta\n");
    raw.extend_from_slice(b"2026-12-25T09:00:02.123+09:00 I [a] bad-\xff\xfe-bytes\n");
    raw.extend_from_slice(b"2026-12-25T09:00:02.123+09:00 I [a] alpha\n");
    fs::write(logs.join("p-1-100.log"), raw).unwrap();

    let merged = read_multi_dir(&logs, 4096).unwrap();
    let lines: Vec<&str> = merged.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].ends_with("zeta"));
    assert!(lines[1].contains("bad-"));
    assert!(lines[2].ends_with("alpha"));
}

#[test]
fn concurrent_single_and_multi_logging_rotate_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let single_logs = dir.path().join("single");
    let multi_logs = dir.path().join("multi");
    // 4 threads on one log. On a busy Windows runner one file operation can hold the lock for hundreds of
    // milliseconds, so a caller's 200 ms can run out (that has its own test); here every line must be written.
    let single = Arc::new(
        SingleProcessLog::with_limit(&single_logs, 600).with_lock_timeout(Duration::from_secs(60)),
    );
    let mut handles = Vec::new();

    for t in 0..4 {
        let s = Arc::clone(&single);
        let m_dir = multi_logs.clone();
        handles.push(std::thread::spawn(move || {
            let m = MultiProcessLog::with_config(
                &m_dir,
                MultiProcessConfig {
                    max_file_bytes: 600,
                    max_total_bytes: 64 * 1024,
                    max_files: 40,
                },
            );
            for i in 0..20 {
                s.info("worker", &format!("t{t}-i{i}")).unwrap();
                m.info("worker", &format!("t{t}-i{i}")).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    assert!(!single.read(64 * 1024).unwrap().is_empty());
    assert!(!read_multi_dir(&multi_logs, 64 * 1024).unwrap().is_empty());
}

/// Rotation on every few lines, with other writers and with readers that do not take the lock (as a report does):
/// on Windows, a file being removed or renamed must not make an append or a read fail.
#[test]
fn rotation_does_not_fail_concurrent_appends_and_reads() {
    let dir = tempfile::tempdir().unwrap();
    let log = SingleProcessLog::with_limit(dir.path().join("logs"), 600)
        .with_lock_timeout(Duration::from_secs(60));
    let done = AtomicBool::new(false);

    std::thread::scope(|scope| {
        let readers: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        for path in [log.current_path(), log.previous_path()] {
                            read_file_tail(&path, 4096).expect("read during rotation");
                        }
                    }
                })
            })
            .collect();
        let writers: Vec<_> = (0..8)
            .map(|t| {
                let log = &log;
                scope.spawn(move || {
                    for i in 0..500 {
                        log.info("worker", &format!("t{t}-i{i}"))
                            .expect("append during rotation");
                    }
                })
            })
            .collect();
        // stop the readers before reporting a failed writer, or the scope never ends
        let results: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
        done.store(true, Ordering::Relaxed);
        assert!(results.iter().all(Result::is_ok));
        for reader in readers {
            reader.join().unwrap();
        }
    });
}

#[test]
fn single_process_lock_timeout_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    let log = SingleProcessLog::new(&logs).with_lock_timeout(Duration::from_millis(40));

    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(log.lock_path())
        .unwrap();
    lock_file.try_lock().unwrap();

    let err = log.info("app", "blocked").unwrap_err();
    assert!(matches!(err, DiagError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut));

    drop(lock_file);
    log.info("app", "unblocked").unwrap();
}

#[cfg(windows)]
#[test]
fn windows_rotation_continues_when_log_file_is_open_without_delete_share() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2; // intentionally omits FILE_SHARE_DELETE

    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let log = SingleProcessLog::with_limit(&logs, 120);
    log.info("win", "first entry").unwrap();

    let _reader = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .open(log.current_path())
        .unwrap();

    // Rotation rename fails on Windows while `_reader` holds the file without delete share;
    // appends must still succeed rather than dropping entries.
    log.info("win", &"y".repeat(200)).unwrap();
    let content = fs::read_to_string(log.current_path()).unwrap();
    assert!(content.contains("first entry"));
    assert!(content.contains("yyyy"));
}

#[test]
fn japanese_windows_home_and_percent_encoding_are_redacted() {
    let home = r"C:\Users\山田 太郎";
    let input = concat!(
        r"dir=C:\Users\山田 太郎のフォルダ ",
        r"lower=c:\users\山田 太郎\docs ",
        "url=file:///C:/Users/%E5%B1%B1%E7%94%B0%20%E5%A4%AA%E9%83%8E/a.txt ",
        "url_lc=file:///c:/users/%e5%b1%b1%e7%94%b0%20%e5%a4%aa%e9%83%8e/b.txt"
    );
    let out = redact_home(input, home);
    assert!(!out.contains("山田 太郎"), "raw name leaked: {out}");
    assert!(!out.to_ascii_lowercase().contains("%e5%b1%b1"), "encoded name leaked: {out}");
    assert!(out.contains("dir=~のフォルダ"));
    assert!(out.contains(r"lower=~\docs"));
    assert!(out.contains("url=file:///~/a.txt"));
    assert!(out.contains("url_lc=file:///~/b.txt"));
    assert_eq!(redact_with_home(&out, Some(home)), out);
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

    // The hooks set here also call the one that was there. It prints the message and line of a failed assertion
    // (of this test or of one running at the same time); without it the log shows only the name of the test.
    let saved_original = Arc::new(std::panic::take_hook());
    let print = Arc::clone(&saved_original);
    // what crash.log holds when the previous hook runs
    let at_previous = Arc::new(Mutex::new(String::new()));
    let (seen, seen_logs) = (Arc::clone(&at_previous), logs.clone());
    std::panic::set_hook(Box::new(move |info| {
        prev_flag.store(true, Ordering::SeqCst);
        if info.payload().downcast_ref::<&str>() == Some(&"boom password=hunter2") {
            if let (Ok(log), Ok(mut slot)) = (read_crash_log(&seen_logs), seen.lock()) {
                *slot = log;
            }
        }
        print(info);
    }));
    // panics of tests running at the same time are recorded too: look at the entry of this one
    let own_entry = |log: &str| {
        let mut entries = log.split("--- crash ");
        entries
            .find(|e| e.contains("boom password="))
            .unwrap_or_default()
            .to_owned()
    };

    diag_log::install_panic_hook(PanicHookOptions {
        logs_dir: logs.clone(),
        app: "pinohub".to_owned(),
        version: "0.1.0".to_owned(),
        capture_backtrace: true,
        include_body: true,
    });

    // on a thread that goes on: this one installed the hook, so its own panics count as ending the process
    let res = std::thread::spawn(|| {
        panic!("boom password=hunter2");
    })
    .join();
    assert!(res.is_err());
    assert!(prev_called.load(Ordering::SeqCst), "previous hook must run");

    // the record is on disk before the previous hook runs, and the symbols are resolved only after it
    let before = own_entry(&at_previous.lock().unwrap());
    assert!(before.contains("backtrace: (not resolved)"), "{before}");

    assert!(diag_log::wait_for_backtraces(Duration::from_secs(60)));
    let crash = read_crash_log(&logs).unwrap();
    let entry = own_entry(&crash);
    assert!(entry.contains("app: pinohub 0.1.0"), "no record:\n{crash}");
    assert!(entry.contains("boom password=[REDACTED]"), "{crash}");
    assert!(entry.contains("backtrace:"), "{crash}");
    assert!(
        !entry.contains("(unavailable") && !entry.contains("(not resolved)"),
        "expected captured backtrace, got:\n{crash}"
    );
    assert!(!crash.contains("hunter2"));
    // the backtrace went into the entry written before it, not into a second one
    let entries = crash.matches("boom password=").count();
    assert_eq!(entries, 1, "{crash}");

    // Now point logs_dir at a regular file so recording fails; must not nest panics.
    let bad_path = dir.path().join("not-a-dir");
    fs::write(&bad_path, b"blocker").unwrap();
    prev_called.store(false, Ordering::SeqCst);
    let fail_prev_called = Arc::new(AtomicBool::new(false));
    let fail_flag = Arc::clone(&fail_prev_called);
    let _ = std::panic::take_hook();
    let print = Arc::clone(&saved_original);
    std::panic::set_hook(Box::new(move |info| {
        fail_flag.store(true, Ordering::SeqCst);
        print(info);
    }));
    diag_log::install_panic_hook(PanicHookOptions {
        logs_dir: bad_path,
        app: "pinohub".to_owned(),
        version: "0.1.0".to_owned(),
        capture_backtrace: false,
        include_body: true,
    });
    let res2 = std::panic::catch_unwind(|| {
        panic!("second boom");
    });
    assert!(res2.is_err());
    assert!(fail_prev_called.load(Ordering::SeqCst));

    let _ = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| saved_original(info)));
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
    input.context =
        Some("config=/home/alice/.3pino-works/pinohub\n{\"password\":\"s3cr3t\"}".to_owned());
    input.crash_extra.push("exit_info: reason=LOW_MEMORY".to_owned());
    input.log_source = LogSource::SingleProcess {
        dir: logs,
        max_bytes: 64 * 1024,
    };
    input.extra_logs.push(ExtraLog::File {
        title: "/home/alice/core\n=== fake ===".to_owned(),
        path: extra_path,
        max_bytes: 4096,
    });
    input.extra_sections.push(ReportSection {
        title: "notes /home/alice".to_owned(),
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

    // All secrets and home paths (including in section titles) must be gone.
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

    let payload = built.server_payload_with_device("report token=sumsecret", Some("Pixel 9"));
    assert_eq!(payload.schema, REPORT_SCHEMA_VERSION);
    assert_eq!(payload.app, "pinohub");
    assert_eq!(payload.text, built.text);
    assert_eq!(payload.summary, "report token=[REDACTED]");
    assert_eq!(payload.device.as_deref(), Some("Pixel 9"));
}

#[test]
fn build_report_records_unreadable_extra_log_without_failing() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    let mut input =
        ReportInput::new(ReportMeta::new("pinohub", "Pinohub", "0.1.0", "linux", "Ubuntu"));
    input.logs_dir = Some(logs.clone());
    input.log_source = LogSource::Inline("primary log ok".to_owned());

    // Passing a directory path as ExtraLog::File triggers a read error on all OSes.
    input.extra_logs.push(ExtraLog::File {
        title: "broken".to_owned(),
        path: logs,
        max_bytes: 1024,
    });

    let built = build_report(input).unwrap();
    assert!(built.text.contains("primary log ok"));
    assert!(built.text.contains("===== broken ====="));
    assert!(built.text.contains("(read failed:"));
}

#[test]
fn build_report_preserves_primary_log_when_extra_log_is_huge() {
    let meta = ReportMeta::new("pinohub", "Pinohub", "0.1.0", "linux", "Ubuntu");
    let mut input = ReportInput::new(meta);
    input.log_source = LogSource::Inline("primary-line-keep-me\n".repeat(10));
    input.extra_logs.push(ExtraLog::Inline {
        title: "huge".to_owned(),
        content: "extra-noise-line\n".repeat(500),
        max_bytes: None,
    });
    input.max_bytes = 1200;

    let built = build_report(input).unwrap();
    assert!(built.truncated);
    assert!(built.text.len() <= 1200);
    assert!(
        built.text.contains("primary-line-keep-me"),
        "primary log was prematurely dropped:\n{}",
        built.text
    );
}

#[test]
fn build_report_truncates_to_budget_keeping_newest_log_lines() {
    let meta = ReportMeta::new("disnans", "Disnans", "0.2.98", "linux", "Ubuntu");
    let mut big = String::new();
    for i in 0..200 {
        big.push_str(&format!(
            "2026-12-25T08:50:27.000+09:00 I [app] line-{i:03} {}\n",
            "あ".repeat(10)
        ));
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
fn read_file_tail_handles_multibyte_drops_partial_line_and_rejects_secrets() {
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

    // A single line longer than max_bytes must drop the key-less trailing fragment.
    let single_long = logs.join("single.log");
    fs::write(&single_long, format!("password={}", "z".repeat(400))).unwrap();
    let long_tail = read_file_tail(&single_long, 100).unwrap();
    assert_eq!(long_tail, "... (truncated)\n");
    assert!(!long_tail.contains("zzz"));

    // Works secrets path is always refused.
    let works_secret = dir
        .path()
        .join(".3pino-works")
        .join("pinohub")
        .join("secrets")
        .join("k.json");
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

#[cfg(unix)]
#[test]
fn a_log_directory_symlinked_into_secrets_is_never_written() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join(".3pino-works").join("ime");
    let secrets = app.join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    let entries = || fs::read_dir(&secrets).unwrap().count();

    // a symlink before the first line: the directory itself, or a parent of a directory that does not exist
    // yet. Each writer gets such a directory to itself, and nothing at all may appear in `secrets/`.
    let direct = dir.path().join("direct");
    symlink(&secrets, &direct).unwrap();
    let refused = |result: Result<(), DiagError>| {
        assert!(matches!(result, Err(DiagError::SecretsPathForbidden(_))));
        assert_eq!(entries(), 0);
    };
    for logs in [
        direct.clone(),
        direct.join("single"),
        direct.join("a").join("logs"),
    ] {
        let single = SingleProcessLog::new(&logs);
        refused(single.info("app", "first"));
        refused(single.info("app", "second"));
    }
    for logs in [
        direct.clone(),
        direct.join("multi"),
        direct.join("b").join("logs"),
    ] {
        let multi = MultiProcessLog::new(&logs);
        refused(multi.info("ime", "first"));
        refused(multi.info("ime", "second"));
    }

    // replaced by a symlink after the writer opened its file
    let logs = app.join("logs");
    let writer = MultiProcessLog::with_config(
        &logs,
        MultiProcessConfig {
            max_file_bytes: 400,
            ..MultiProcessConfig::default()
        },
    );
    writer.info("ime", "before").unwrap();
    let single = SingleProcessLog::new(&logs);
    single.info("app", "before").unwrap();
    let moved = app.join("moved");
    fs::rename(&logs, &moved).unwrap();
    symlink(&secrets, &logs).unwrap();
    let before = entries();
    assert!(single.info("app", "line").is_err());
    // the open handle still writes to the file that passed the check, until it has to reopen
    let error = (0..20).find_map(|_| writer.info("ime", "later").err());
    assert!(matches!(error, Some(DiagError::SecretsPathForbidden(_))));
    assert!(writer.info("ime", "after rotation").is_err());
    assert_eq!(entries(), before);
}

#[test]
fn clear_multi_dir_removes_the_crash_log() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    record_crash_with_limits(&logs, "crash entry", 4096, 5).unwrap();
    clear_multi_dir(&logs).unwrap();
    assert_eq!(read_crash_log(&logs).unwrap(), "");
}

#[test]
fn redaction_does_not_bleed_into_next_log_line() {
    let cases = [
        "password=[REDA",
        "token={unclosed",
        "password=\"unclosed",
        "token: {err: can't open}",
        "pem parse: expected -----BEGIN PRIVATE KEY----- header",
        "-----BEGIN PRIVATE KEY-----",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA",
        "password: Ok(\"unclosed",
        "token: String(\"unclosed",
    ];
    let sentinel = "2026-12-25T09:10:00.000+09:00 I [app] unrelated-next-line";
    for prefix in cases {
        let input = format!("{prefix}\n{sentinel}");
        let out = redact_with_home(&input, None);
        assert!(
            out.contains(sentinel),
            "next line was swallowed for input {prefix:?}:\n{out}"
        );
    }
}

#[test]
fn clipboard_safe_limit_preserves_crash_and_primary_log_over_huge_extra_sections() {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    record_crash_with_limits(&logs, "fatal-crash-sentinel", 64 * 1024, 5).unwrap();

    let mut input = ReportInput::new(ReportMeta::new(
        "pinohub",
        "Pinohub",
        "0.3.16",
        "android",
        "Android 16",
    ));
    input.logs_dir = Some(logs);
    input.max_bytes = CLIPBOARD_SAFE_REPORT_BYTES;
    input.log_source = LogSource::Inline(
        (0..2000)
            .map(|i| format!("2026-12-25T09:00:00.000+09:00 I [app] log-line-{i:04} {}\n", "x".repeat(120)))
            .collect(),
    );
    input.extra_sections.push(ReportSection {
        title: "huge_section".to_owned(),
        body: "noise-line\n".repeat(30_000),
    });

    let built = build_report(input).unwrap();
    assert!(built.truncated);
    assert!(built.bytes <= CLIPBOARD_SAFE_REPORT_BYTES);
    assert!(built.text.encode_utf16().count() < 400_000);
    assert!(built.text.contains("fatal-crash-sentinel"), "crash record was dropped");
    assert!(built.text.contains("log-line-1999"), "newest primary log line was dropped");
    assert!(built.text.contains("log-line-1000"), "primary log floor was trimmed too aggressively");
}

#[test]
fn adversarial_large_single_line_finishes_quickly() {
    let inputs = [
        "k:v,".repeat(80_000),                     // ~320 KB
        "password=x ".repeat(30_000),             // ~330 KB
        format!("password={}{}", " ".repeat(300_000), "secret"),
        format!("token={}", "\\".repeat(300_000)),
    ];
    let start = std::time::Instant::now();
    for msg in &inputs {
        let line = diag_log::format_log_line(Level::Info, "perf", msg);
        assert!(line.chars().count() <= diag_log::DEFAULT_MAX_LINE_CHARS + 1);
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "adversarial large lines took too long: {:?}",
        start.elapsed()
    );
}
