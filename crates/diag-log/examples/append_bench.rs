//! Prints how long one log line takes to write (median and 99th percentile).
//!
//! `cargo run --release -p diag-log --example append_bench`. It only reports numbers and never fails on time.

use diag_log::{MultiProcessLog, SingleProcessLog};
use std::fs;
use std::time::Instant;

fn measure(name: &str, lines: usize, mut write: impl FnMut()) {
    // warm up: the first line creates the directory and the file
    write();
    let mut micros: Vec<f64> = (0..lines)
        .map(|_| {
            let start = Instant::now();
            write();
            start.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    micros.sort_by(f64::total_cmp);
    println!(
        "{name:<28} median {:>9.2} us  p99 {:>9.2} us  ({lines} lines)",
        micros[lines / 2],
        micros[lines * 99 / 100],
    );
}

fn main() {
    let tmp = tempfile::tempdir().expect("temporary directory");
    let logs = tmp.path().join(".3pino-works").join("bench").join("logs");
    let messages = [
        ("plain", "native_message vk=229 lparam 001e0001 handled 1"),
        ("key=value", "edit_done ms=3 core_ms=1 len=12 candidates=9"),
        ("secret", "request token=abcdefgh12345678 url=https://a:b@host/x"),
    ];
    for (kind, message) in messages {
        let multi = MultiProcessLog::new(&logs);
        measure(&format!("multi {kind}"), 5000, || {
            multi.info("ime", message).expect("append");
        });
        let single = SingleProcessLog::new(&logs);
        measure(&format!("single {kind}"), 2000, || {
            single.info("app", message).expect("append");
        });
    }

    // a log file that cannot be opened: a read-only file stands in for a folder without write access
    let denied = MultiProcessLog::new(tmp.path().join("denied"));
    fs::create_dir_all(denied.dir()).expect("directory");
    fs::write(denied.current_path(), b"").expect("file");
    let mut permissions = fs::metadata(denied.current_path()).expect("metadata").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(denied.current_path(), permissions).expect("read-only");
    measure("multi cannot open", 100, || {
        let _ = denied.info("ime", "plain line");
    });
}
