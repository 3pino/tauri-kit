//! Non-blocking background log writer with multi-key deduplication, window rate limiting,
//! and exponential backoff for suppression summaries.

use crate::config::{RateLimitConfig, WriteFilterFn};
use diag_log::{Level, MultiProcessLog, SingleProcessLog};
use std::collections::VecDeque;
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

/// Deduplication and rate limiter remembering multiple recent keys (prevents A/B error loops)
/// and backing off suppression summaries (10s -> 60s -> 10m) so repeated errors cannot rotate
/// away the root cause.
#[derive(Debug)]
pub struct LogRateLimiter {
    config: RateLimitConfig,
    window_start: Instant,
    window_count: usize,
    recent: VecDeque<((Level, String, String), Instant)>,
    suppressed: u64,
    last_summary_at: Option<Instant>,
    backoff_step: usize,
}

impl LogRateLimiter {
    pub fn new(config: RateLimitConfig, now: Instant) -> Self {
        Self {
            config,
            window_start: now,
            window_count: 0,
            recent: VecDeque::with_capacity(config.recent_keys.max(1)),
            suppressed: 0,
            last_summary_at: None,
            backoff_step: 0,
        }
    }

    fn current_backoff(&self) -> Duration {
        let idx = self
            .backoff_step
            .min(self.config.summary_backoff.len() - 1);
        self.config.summary_backoff[idx]
    }

    fn should_emit_summary(&mut self, now: Instant) -> u64 {
        if self.suppressed == 0 {
            return 0;
        }
        let due = match self.last_summary_at {
            None => true,
            Some(prev) => now.duration_since(prev) >= self.current_backoff(),
        };
        if !due {
            return 0;
        }
        let count = self.suppressed;
        self.suppressed = 0;
        self.last_summary_at = Some(now);
        if self.backoff_step + 1 < self.config.summary_backoff.len() {
            self.backoff_step += 1;
        }
        count
    }

    /// Evaluates whether `(level, scope, message)` should be written at `now`.
    pub fn check(&mut self, level: Level, scope: &str, message: &str, now: Instant) -> RateDecision {
        if now.duration_since(self.window_start) >= self.config.window {
            self.window_start = now;
            self.window_count = 0;
            // Reset backoff after a quiet window with no suppressions.
            if self.suppressed == 0 {
                if let Some(prev) = self.last_summary_at {
                    if now.duration_since(prev) >= self.current_backoff() {
                        self.backoff_step = 0;
                        self.last_summary_at = None;
                    }
                }
            }
        }

        // Prune expired dedup entries from the front (entries stay sorted by last-seen time).
        while let Some((_, ts)) = self.recent.front() {
            if now.duration_since(*ts) >= self.config.dedup_window {
                self.recent.pop_front();
            } else {
                break;
            }
        }

        if let Some(pos) = self
            .recent
            .iter()
            .position(|((l, s, m), _)| *l == level && s == scope && m == message)
        {
            // Refresh last-seen timestamp and move to back so continuous duplicates stay
            // suppressed instead of leaking one body line every dedup_window.
            if let Some((key, _)) = self.recent.remove(pos) {
                self.recent.push_back((key, now));
            }
            self.suppressed = self.suppressed.saturating_add(1);
            return RateDecision::Suppress;
        }

        if self.window_count >= self.config.max_lines_per_window {
            self.suppressed = self.suppressed.saturating_add(1);
            return RateDecision::Suppress;
        }

        let suppressed_before = self.should_emit_summary(now);
        self.window_count += 1;

        let max_keys = self.config.recent_keys.max(1);
        if self.recent.len() >= max_keys {
            self.recent.pop_front();
        }
        self.recent
            .push_back(((level, scope.to_owned(), message.to_owned()), now));

        RateDecision::Emit { suppressed_before }
    }

    /// Consumes and returns any pending suppressed count (used on explicit flush).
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
    fn rate_limiter_dedups_alternating_keys_and_backs_off_summaries() {
        let base = Instant::now();
        let cfg = RateLimitConfig {
            dedup_window: Duration::from_secs(2),
            recent_keys: 4,
            window: Duration::from_secs(10),
            max_lines_per_window: 100,
            summary_backoff: [
                Duration::from_secs(10),
                Duration::from_secs(60),
                Duration::from_secs(600),
            ],
            queue_capacity: 16,
        };
        let mut limiter = LogRateLimiter::new(cfg, base);

        let mut emitted = 0usize;
        let mut summaries = 0usize;
        // Simulate 10 minutes of alternating A/B errors every 500ms (1200 calls).
        for step in 0..1200u64 {
            let now = base + Duration::from_millis(step * 500);
            let msg = if step % 2 == 0 { "error A" } else { "error B" };
            if let RateDecision::Emit { suppressed_before } =
                limiter.check(Level::Error, "ui", msg, now)
            {
                emitted += 1;
                if suppressed_before > 0 {
                    summaries += 1;
                }
            }
        }
        assert_eq!(emitted, 2, "expected only initial A and B lines, got {emitted}");
        assert!(summaries <= 4, "emitted too many summary lines: {summaries}");
    }

    #[test]
    fn rate_limiter_suppresses_same_error_every_two_seconds() {
        let base = Instant::now();
        let mut limiter = LogRateLimiter::new(RateLimitConfig::default(), base);
        let mut emitted = 0usize;
        for step in 0..300u64 {
            let now = base + Duration::from_secs(step * 2);
            if matches!(
                limiter.check(Level::Error, "net", "connection reset", now),
                RateDecision::Emit { .. }
            ) {
                emitted += 1;
            }
        }
        assert_eq!(emitted, 1, "repeating error every 2s should only emit once: {emitted}");
    }

    #[test]
    fn rate_limiter_caps_distinct_lines_within_window_and_backs_off_summary() {
        let base = Instant::now();
        let cfg = RateLimitConfig {
            dedup_window: Duration::from_secs(2),
            recent_keys: 8,
            window: Duration::from_secs(10),
            max_lines_per_window: 2,
            summary_backoff: [
                Duration::from_secs(10),
                Duration::from_secs(60),
                Duration::from_secs(600),
            ],
            queue_capacity: 16,
        };
        let mut limiter = LogRateLimiter::new(cfg, base);

        assert_eq!(
            limiter.check(Level::Error, "ui", "a", base),
            RateDecision::Emit {
                suppressed_before: 0
            }
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "b", base + Duration::from_millis(100)),
            RateDecision::Emit {
                suppressed_before: 0
            }
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "c", base + Duration::from_millis(200)),
            RateDecision::Suppress
        );
        // After window expires, first summary fires.
        assert_eq!(
            limiter.check(Level::Error, "ui", "c", base + Duration::from_secs(11)),
            RateDecision::Emit {
                suppressed_before: 1
            }
        );
        // Suppress again and verify backoff prevents emitting another summary after only 10s.
        assert_eq!(
            limiter.check(Level::Error, "ui", "d", base + Duration::from_secs(11)),
            RateDecision::Emit {
                suppressed_before: 0
            }
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "e", base + Duration::from_secs(12)),
            RateDecision::Suppress
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "f", base + Duration::from_secs(22)),
            RateDecision::Emit {
                suppressed_before: 0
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
