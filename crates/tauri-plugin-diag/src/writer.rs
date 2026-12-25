//! Non-blocking background log writer with multi-key repeat collapsing, window rate limiting,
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
    /// Emit this line normally (optionally preceded by a suppression summary). `repeated` counts
    /// how many times this same line was skipped since it was last written.
    Emit {
        suppressed_before: u64,
        repeated: u64,
    },
    /// Drop this line for now and count it toward the next suppression summary.
    Suppress,
}

/// A line that has not been seen for this long is treated as new again.
const REPEAT_RESET: Duration = Duration::from_secs(5 * 60);
/// How long the writer thread waits for `app.lock` (held while a report reads the logs, or by another process).
/// No caller is blocked by this wait: `enqueue` only queues. Past it, the line is lost.
const WRITER_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_REPEAT_MESSAGE_CHARS: usize = 200;

#[derive(Debug)]
struct Repeat {
    level: Level,
    scope: String,
    message: String,
    written: Instant,
    seen: Instant,
    step: usize,
    pending: u64,
}

impl Repeat {
    /// The count of skipped lines as a `(level, message)` pair, if any.
    fn take_summary(&mut self, now: Instant) -> Option<(Level, String)> {
        if self.pending == 0 {
            return None;
        }
        let message: String = self
            .message
            .chars()
            .take(MAX_REPEAT_MESSAGE_CHARS)
            .collect();
        let summary = format!(
            "repeated {} more times (last {}s ago): [{}] {message}",
            self.pending,
            now.duration_since(self.seen).as_secs(),
            self.scope,
        );
        self.pending = 0;
        Some((self.level, summary))
    }
}

/// Repeat collapsing and rate limiter remembering multiple recent lines (prevents A/B error
/// loops). The same line seen again is written at growing intervals (10s -> 60s -> 10m) with the
/// number of times it was skipped, so repeated errors cannot rotate away the root cause.
#[derive(Debug)]
pub struct LogRateLimiter {
    config: RateLimitConfig,
    window_start: Instant,
    window_count: usize,
    /// Ordered by last-seen time, oldest first.
    recent: VecDeque<Repeat>,
    /// Counts of lines that stopped repeating or were evicted.
    summaries: Vec<(Level, String)>,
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
            summaries: Vec::new(),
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

        let reset = REPEAT_RESET.max(self.config.dedup_window);
        while self
            .recent
            .front()
            .is_some_and(|r| now.duration_since(r.seen) >= reset)
        {
            self.evict_oldest(now);
        }

        let window_full = self.window_count >= self.config.max_lines_per_window;
        let found = self
            .recent
            .iter()
            .position(|r| r.level == level && r.scope == scope && r.message == message);
        if let Some(mut entry) = found.and_then(|pos| self.recent.remove(pos)) {
            entry.seen = now;
            let interval = self.config.summary_backoff[entry.step].max(self.config.dedup_window);
            if window_full || now.duration_since(entry.written) < interval {
                entry.pending = entry.pending.saturating_add(1);
                self.recent.push_back(entry);
                return RateDecision::Suppress;
            }
            let repeated = std::mem::take(&mut entry.pending);
            entry.written = now;
            entry.step = (entry.step + 1).min(self.config.summary_backoff.len() - 1);
            self.recent.push_back(entry);
            self.window_count += 1;
            return RateDecision::Emit {
                suppressed_before: self.should_emit_summary(now),
                repeated,
            };
        }

        if window_full {
            self.suppressed = self.suppressed.saturating_add(1);
            return RateDecision::Suppress;
        }

        let suppressed_before = self.should_emit_summary(now);
        self.window_count += 1;

        if self.recent.len() >= self.config.recent_keys.max(1) {
            self.evict_oldest(now);
        }
        self.recent.push_back(Repeat {
            level,
            scope: scope.to_owned(),
            message: message.to_owned(),
            written: now,
            seen: now,
            step: 0,
            pending: 0,
        });

        RateDecision::Emit {
            suppressed_before,
            repeated: 0,
        }
    }

    fn evict_oldest(&mut self, now: Instant) {
        if let Some(summary) = self
            .recent
            .pop_front()
            .and_then(|mut r| r.take_summary(now))
        {
            self.summaries.push(summary);
        }
    }

    /// Returns the counts of lines that stopped repeating or were evicted. With `all`, also
    /// those still repeating (used on explicit flush).
    pub fn take_repeats(&mut self, now: Instant, all: bool) -> Vec<(Level, String)> {
        let mut out = std::mem::take(&mut self.summaries);
        if all {
            out.extend(self.recent.iter_mut().filter_map(|r| r.take_summary(now)));
        }
        out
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
            Self::Single(SingleProcessLog::new(dir).with_lock_timeout(WRITER_LOCK_TIMEOUT))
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
            } => {
                let now = Instant::now();
                let decision = limiter.check(level, &scope, &message, now);
                for (level, summary) in limiter.take_repeats(now, false) {
                    backend.write(level, "diag", &summary);
                }
                if let RateDecision::Emit {
                    suppressed_before,
                    repeated,
                } = decision
                {
                    if suppressed_before > 0 {
                        backend.write(
                            Level::Warn,
                            "diag",
                            &format!("suppressed {suppressed_before} excessive log lines"),
                        );
                    }
                    let text = if repeated > 0 {
                        // In front so that truncating a long line keeps the count.
                        format!("(repeated {repeated} more times) {message}")
                    } else {
                        message
                    };
                    backend.write(level, &scope, &text);
                }
            }
            WriterMsg::Flush(ack) => {
                for (level, summary) in limiter.take_repeats(Instant::now(), true) {
                    backend.write(level, "diag", &summary);
                }
                let suppressed = limiter.take_suppressed();
                if suppressed > 0 {
                    backend.write(
                        Level::Warn,
                        "diag",
                        &format!("suppressed {suppressed} excessive log lines"),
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
        // Simulate 10 minutes of alternating A/B errors every 500ms (1200 calls).
        for step in 0..1200u64 {
            let now = base + Duration::from_millis(step * 500);
            let msg = if step % 2 == 0 { "error A" } else { "error B" };
            if let RateDecision::Emit { .. } = limiter.check(Level::Error, "ui", msg, now) {
                emitted += 1;
            }
        }
        // A and B each at 0s, ~10s and ~70s; the next one is due after 10 more minutes.
        assert_eq!(emitted, 6);
    }

    #[test]
    fn rate_limiter_widens_intervals_and_counts_a_line_repeating_every_thirty_seconds() {
        let base = Instant::now();
        let mut limiter = LogRateLimiter::new(RateLimitConfig::default(), base);
        let mut emitted = 0u64;
        let mut counted = 0u64;
        for step in 0..120u64 {
            let now = base + Duration::from_secs(step * 30);
            if let RateDecision::Emit { repeated, .. } =
                limiter.check(Level::Warn, "link", "connect failed", now)
            {
                emitted += 1;
                counted += repeated;
            }
        }
        assert_eq!(emitted, 8);

        // It stops; the next line reports what was not written yet.
        let later = base + Duration::from_secs(4200);
        limiter.check(Level::Info, "link", "connected", later);
        let rest = 120 - emitted - counted;
        assert_eq!(
            limiter.take_repeats(later, false),
            vec![(
                Level::Warn,
                format!("repeated {rest} more times (last 630s ago): [link] connect failed")
            )]
        );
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

        let emit = |suppressed_before| RateDecision::Emit {
            suppressed_before,
            repeated: 0,
        };
        assert_eq!(limiter.check(Level::Error, "ui", "a", base), emit(0));
        assert_eq!(
            limiter.check(Level::Error, "ui", "b", base + Duration::from_millis(100)),
            emit(0)
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "c", base + Duration::from_millis(200)),
            RateDecision::Suppress
        );
        // After window expires, first summary fires.
        assert_eq!(
            limiter.check(Level::Error, "ui", "c", base + Duration::from_secs(11)),
            emit(1)
        );
        // Suppress again and verify backoff prevents emitting another summary after only 10s.
        assert_eq!(
            limiter.check(Level::Error, "ui", "d", base + Duration::from_secs(11)),
            emit(0)
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "e", base + Duration::from_secs(12)),
            RateDecision::Suppress
        );
        assert_eq!(
            limiter.check(Level::Error, "ui", "f", base + Duration::from_secs(22)),
            emit(0)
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
    fn background_writer_waits_for_a_held_lock_instead_of_losing_the_line() {
        let tmp = tempfile::tempdir().unwrap();
        let lock = std::fs::File::create(tmp.path().join(diag_log::APP_LOG_LOCK_FILE)).unwrap();
        lock.try_lock().unwrap();
        let writer = BackgroundWriter::spawn(
            Some(tmp.path().to_path_buf()),
            false,
            RateLimitConfig::default(),
            None,
        );
        writer.enqueue(Level::Info, "net", "written after the lock is free");
        // longer than a caller of `SingleProcessLog` waits
        thread::sleep(diag_log::DEFAULT_LOCK_TIMEOUT * 3);
        drop(lock);
        writer.flush(Duration::from_secs(10));

        let content = std::fs::read_to_string(tmp.path().join(diag_log::APP_LOG_FILE)).unwrap();
        let written = content.contains("written after the lock is free");
        assert!(written, "{content}");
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
        // The line itself and the count written on flush.
        assert_eq!(content.matches("retrying").count(), 2);
        assert!(content.contains("repeated 4 more times"));
    }
}
