//! Non-blocking background log writer with deduplication and rate limiting.

use crate::config::{RateLimitConfig, WriteFilterFn};
use diag_log::{Level, MultiProcessLog, SingleProcessLog};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Action returned by [`LogRateLimiter::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateDecision {
    /// Emit this line normally (optionally preceded by a suppression summary).
    Emit { suppressed_before: u64 },
    /// Drop this line for now and count it toward the next suppression summary.
    Suppress,
}

/// Pure deduplication and sliding-window rate limiter to avoid flash wear and battery drain
/// during error loops.
#[derive(Debug)]
pub struct LogRateLimiter {
    config: RateLimitConfig,
    window_start: Instant,
    window_count: usize,
    last_key: Option<(Level, String, String)>,
    last_seen: Option<Instant>,
    suppressed: u64,
}

impl LogRateLimiter {
    pub fn new(config: RateLimitConfig, now: Instant) -> Self {
        Self {
            config,
            window_start: now,
            window_count: 0,
            last_key: None,
            last_seen: None,
            suppressed: 0,
        }
    }

    /// Evaluates whether `(level, scope, message)` should be written at `now`.
    pub fn check(&mut self, level: Level, scope: &str, message: &str, now: Instant) -> RateDecision {
        if now.duration_since(self.window_start) >= self.config.window {
            self.window_start = now;
            self.window_count = 0;
        }

        let is_duplicate = match (&self.last_key, self.last_seen) {
            (Some((l, s, m)), Some(ts)) => {
                *l == level
                    && s == scope
                    && m == message
                    && now.duration_since(ts) < self.config.dedup_window
            }
            _ => false,
        };

        if is_duplicate {
            self.suppressed = self.suppressed.saturating_add(1);
            return RateDecision::Suppress;
        }

        if self.window_count >= self.config.max_lines_per_window {
            self.suppressed = self.suppressed.saturating_add(1);
            return RateDecision::Suppress;
        }

        let suppressed_before = self.suppressed;
        self.suppressed = 0;
        self.window_count += 1;
        self.last_key = Some((level, scope.to_owned(), message.to_owned()));
        self.last_seen = Some(now);
        RateDecision::Emit { suppressed_before }
    }

    /// Consumes and returns any pending suppressed count (used before flush/clear).
    pub fn take_suppressed(&mut self) -> u64 {
        let count = self.suppressed;
        self.suppressed = 0;
        count
    }
}

enum WriterMsg {
    Entry {
        level: Level,
        scope: String,
        message: String,
    },
    Flush(SyncSender<()>),
    ResetLimiter(SyncSender<()>),
}

enum LogBackend {
    Single(SingleProcessLog),
    Multi(Box<MultiProcessLog>),
}

impl LogBackend {
    fn open(dir: PathBuf, multi_process: bool) -> Self {
        if multi_process {
            Self::Multi(Box::new(MultiProcessLog::new(dir)))
        } else {
            Self::Single(SingleProcessLog::new(dir))
        }
    }

    fn write(&self, level: Level, scope: &str, message: &str) {
        let result = match self {
            Self::Single(log) => log.append(level, scope, message),
            Self::Multi(log) => log.append(level, scope, message),
        };
        // Never panic or crash the app if diagnostic logging fails.
        let _ = result;
    }

    fn reset_handle(&self) {
        if let Self::Multi(log) = self {
            log.reset_handle();
        }
    }
}

/// Non-blocking handle backed by a dedicated writer thread and a bounded channel.
#[derive(Clone)]
pub struct BackgroundWriter {
    tx: Option<SyncSender<WriterMsg>>,
    dropped: Arc<AtomicU64>,
    filter: Option<WriteFilterFn>,
}

impl BackgroundWriter {
    /// Spawns a background writer thread targeting `logs_dir`.
    ///
    /// If `logs_dir` is `None` or thread spawning fails, returns a no-op writer so the app
    /// keeps running normally.
    pub fn spawn(
        logs_dir: Option<PathBuf>,
        multi_process: bool,
        rate_limit: RateLimitConfig,
        filter: Option<WriteFilterFn>,
    ) -> Self {
        let dropped = Arc::new(AtomicU64::new(0));
        let Some(dir) = logs_dir else {
            return Self {
                tx: None,
                dropped,
                filter,
            };
        };

        let capacity = rate_limit.queue_capacity.max(16);
        let (tx, rx) = mpsc::sync_channel::<WriterMsg>(capacity);
        let spawned = thread::Builder::new()
            .name("diag-writer".to_owned())
            .spawn(move || run_writer_loop(dir, multi_process, rate_limit, rx));

        let tx = spawned.ok().map(|_| tx);
        Self {
            tx,
            dropped,
            filter,
        }
    }

    /// Enqueues a log entry without blocking. Drops the line if the queue is full or the
    /// configured write filter rejects it.
    pub fn enqueue(&self, level: Level, scope: &str, message: &str) {
        let Some(tx) = &self.tx else { return };
        let (scope, message) = match &self.filter {
            Some(f) => match f(level, scope, message) {
                Some(pair) => pair,
                None => return,
            },
            None => (scope.to_owned(), message.to_owned()),
        };

        let msg = WriterMsg::Entry {
            level,
            scope,
            message,
        };
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = tx.try_send(msg) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Total number of entries dropped because the bounded queue was full.
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Waits up to `timeout` for queued entries to be written and flushes any suppression summary.
    pub fn flush(&self, timeout: Duration) {
        let Some(tx) = &self.tx else { return };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if send_with_timeout(tx, WriterMsg::Flush(ack_tx), timeout) {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    /// Flushes the queue and resets the rate limiter state (called after clearing logs).
    pub fn reset(&self, timeout: Duration) {
        let Some(tx) = &self.tx else { return };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if send_with_timeout(tx, WriterMsg::ResetLimiter(ack_tx), timeout) {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }
}

fn send_with_timeout(tx: &SyncSender<WriterMsg>, mut msg: WriterMsg, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match tx.try_send(msg) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    return false;
                }
                msg = returned;
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn run_writer_loop(
    dir: PathBuf,
    multi_process: bool,
    rate_limit: RateLimitConfig,
    rx: mpsc::Receiver<WriterMsg>,
) {
    let backend = LogBackend::open(dir, multi_process);
    let mut limiter = LogRateLimiter::new(rate_limit, Instant::now());

    while let Ok(msg) = rx.recv() {
        match msg {
            WriterMsg::Entry {
                level,
                scope,
                message,
            } => match limiter.check(level, &scope, &message, Instant::now()) {
                RateDecision::Suppress => {}
                RateDecision::Emit { suppressed_before } => {
                    if suppressed_before > 0 {
                        backend.write(
                            Level::Warn,
                            "diag",
                            &format!(
                                "suppressed {suppressed_before} repeated or excessive log lines"
                            ),
                        );
                    }
                    backend.write(level, &scope, &message);
                }
            },
            WriterMsg::Flush(ack) => {
                let suppressed = limiter.take_suppressed();
                if suppressed > 0 {
                    backend.write(
                        Level::Warn,
                        "diag",
                        &format!("suppressed {suppressed} repeated or excessive log lines"),
                    );
                }
                let _ = ack.send(());
            }
            WriterMsg::ResetLimiter(ack) => {
                limiter = LogRateLimiter::new(rate_limit, Instant::now());
                backend.reset_handle();
                let _ = ack.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn rate_limiter_dedups_and_caps_window() {
        let base = Instant::now();
        let cfg = RateLimitConfig {
            dedup_window: Duration::from_secs(2),
            window: Duration::from_secs(10),
            max_lines_per_window: 2,
            queue_capacity: 16,
        };
        let mut limiter = LogRateLimiter::new(cfg, base);

        assert_eq!(
            limiter.check(Level::Error, "ui", "boom", base),
            RateDecision::Emit {
                suppressed_before: 0
            }
        );
        // Duplicate within dedup_window is suppressed.
        assert_eq!(
            limiter.check(Level::Error, "ui", "boom", base + Duration::from_millis(500)),
            RateDecision::Suppress
        );
        // Distinct line allowed (2nd in window).
        assert_eq!(
            limiter.check(Level::Error, "ui", "other", base + Duration::from_millis(600)),
            RateDecision::Emit {
                suppressed_before: 1
            }
        );
        // Third distinct line exceeds window cap.
        assert_eq!(
            limiter.check(Level::Error, "ui", "third", base + Duration::from_millis(700)),
            RateDecision::Suppress
        );
        // After window resets, line is emitted with suppressed count.
        assert_eq!(
            limiter.check(Level::Error, "ui", "third", base + Duration::from_secs(11)),
            RateDecision::Emit {
                suppressed_before: 1
            }
        );
    }

    #[test]
    fn background_writer_applies_filter_and_flushes() {
        let tmp = tempfile::tempdir().unwrap();
        let filter: WriteFilterFn = Arc::new(|_level, scope, msg| {
            if scope == "allowed" {
                Some(("allowed".to_owned(), format!("code={}", msg.len())))
            } else {
                None
            }
        });
        let writer = BackgroundWriter::spawn(
            Some(tmp.path().to_path_buf()),
            false,
            RateLimitConfig::default(),
            Some(filter),
        );
        writer.enqueue(Level::Error, "secret", "super-private-path");
        writer.enqueue(Level::Info, "allowed", "hello");
        writer.flush(Duration::from_secs(2));

        let content = std::fs::read_to_string(tmp.path().join(diag_log::APP_LOG_FILE)).unwrap();
        assert!(!content.contains("super-private-path"));
        assert!(content.contains("[allowed] code=5"));
    }

    #[test]
    fn background_writer_flushes_suppressed_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let writer = BackgroundWriter::spawn(
            Some(tmp.path().to_path_buf()),
            false,
            RateLimitConfig::default(),
            None,
        );
        for _ in 0..5 {
            writer.enqueue(Level::Warn, "net", "retrying");
        }
        writer.flush(Duration::from_secs(2));

        let content = std::fs::read_to_string(tmp.path().join(diag_log::APP_LOG_FILE)).unwrap();
        assert_eq!(content.matches("retrying").count(), 1);
        assert!(content.contains("suppressed 4 repeated or excessive log lines"));
    }
}
