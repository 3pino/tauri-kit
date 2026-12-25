package dev.threepino.diag

import android.content.Context
import android.os.SystemClock
import android.util.Log
import java.io.File
import java.io.RandomAccessFile
import java.nio.channels.FileLock
import java.text.SimpleDateFormat
import java.util.Collections
import java.util.Date
import java.util.IdentityHashMap
import java.util.Locale

/**
 * Process-safe diagnostic log writer usable from Android services, receivers, and background
 * processes even when Tauri, Rust, or the WebView are not running.
 *
 * Writes to `<filesDir>/3pino-works/<appId>/logs/native.log` (and `native.1.log`, 512 KiB each),
 * separate from Rust's `app.log` so Kotlin `fcntl` locks never collide with Rust `flock` locks.
 * `tauri-plugin-diag` automatically reads and redacts `native.log` / `native.1.log` in `diag_build`
 * and clears them in `diag_clear`.
 *
 * Exception messages are not written unless the caller asks for them: parsers such as `org.json`
 * quote the input (settings, user data) in the message.
 */
object NativeLog {
    const val CURRENT_FILE = "native.log"
    const val PREVIOUS_FILE = "native.1.log"
    const val LOCK_FILE = "native.lock"
    const val DEFAULT_MAX_BYTES = 512L * 1024L
    const val MAX_LINE_CHARS = 2000
    const val MAX_STACK_CHARS = 4096

    private const val LOCK_TIMEOUT_MS = 200L
    private const val LOCK_POLL_MS = 10L
    private const val DEDUP_WINDOW_MS = 10_000L
    private const val WINDOW_MS = 10_000L
    private const val MAX_LINES_PER_WINDOW = 60
    private const val MAX_RECENT_KEYS = 32
    private const val REPEAT_RESET_MS = 5 * 60_000L
    private const val MAX_REPEAT_MESSAGE_CHARS = 200
    private const val MAX_CAUSES = 5
    private const val MAX_FRAMES = 24
    private const val MAX_CAUSE_FRAMES = 8

    @Volatile private var logsDir: File? = null
    @Volatile private var processTag: String? = null
    @Volatile private var maxFileBytes: Long = DEFAULT_MAX_BYTES
    @Volatile private var logcatTag: String = "3pino-diag"

    private val rateLock = Any()
    private val fileLock = Any()
    private class Repeat(
        val key: String,
        val level: Char,
        val scope: String,
        val message: String,
        var writtenMs: Long,
        var seenMs: Long,
        var step: Int = 0,
        var pending: Int = 0,
    )

    /** Lines skipped since a key was last written, reported after it stops or is evicted. */
    internal data class Summary(val level: Char, val text: String)

    internal data class Decision(
        val emit: Boolean,
        /** Distinct lines dropped by the window limit. */
        val suppressed: Int = 0,
        /** Times this same line was skipped since it was last written. */
        val repeated: Int = 0,
    )

    // Ordered by last-seen time, oldest first.
    private val recent = ArrayDeque<Repeat>()
    private val summaries = ArrayList<Summary>()
    private var windowStartMs = Long.MIN_VALUE
    private var windowCount = 0
    private var suppressed = 0
    private var lastSummaryMs = 0L
    private var backoffStep = 0
    private val backoffMs = longArrayOf(10_000L, 60_000L, 600_000L)

    /**
     * Initializes the native log directory. Idempotent and safe to call from `Application`,
     * services, receivers, or multiple processes.
     */
    @Synchronized
    fun init(
        context: Context,
        appId: String,
        processTag: String? = null,
        maxBytes: Long = DEFAULT_MAX_BYTES,
        logcatTag: String = appId,
    ): File? {
        val dir = CrashHandler.logsDirFor(context.applicationContext.filesDir, appId) ?: return null
        if (!dir.exists()) dir.mkdirs()
        logsDir = dir
        this.processTag = processTag?.takeIf { it.isNotBlank() } ?: CrashHandler.currentProcessTag()
        maxFileBytes = maxBytes.coerceAtLeast(1024L)
        this.logcatTag = logcatTag.ifBlank { "3pino-diag" }
        return dir
    }

    /** Direct directory initialization for tests and custom callers without a `Context`. */
    @Synchronized
    fun initDir(
        dir: File,
        processTag: String? = null,
        maxBytes: Long = DEFAULT_MAX_BYTES,
    ) {
        if (!dir.exists()) dir.mkdirs()
        logsDir = dir
        this.processTag = processTag?.takeIf { it.isNotBlank() }
        maxFileBytes = maxBytes.coerceAtLeast(1024L)
    }

    fun dir(): File? = logsDir

    fun i(scope: String, message: String) = write('I', scope, message, null)

    /**
     * Writes `message` and, for `error`, the exception types and stack frames. Set
     * `includeErrorMessage` only when the messages (including causes) cannot quote user data.
     * Logcat always receives the full exception.
     */
    fun w(scope: String, message: String, error: Throwable? = null, includeErrorMessage: Boolean = false) =
        write('W', scope, message, error, includeErrorMessage)

    /** Same as [w] at error level. */
    fun e(scope: String, message: String, error: Throwable? = null, includeErrorMessage: Boolean = false) =
        write('E', scope, message, error, includeErrorMessage)

    /** Writes the counts of repeated lines that are still pending in this process. */
    fun flush() {
        val dir = logsDir ?: return
        val elapsedMs = monotonicMs()
        val pending = synchronized(rateLock) {
            recent.forEach { report(it, elapsedMs) }
            takeSummaries()
        }
        if (pending.isNotEmpty()) {
            val nowMs = System.currentTimeMillis()
            appendRaw(dir, pending.joinToString("") { formatSummary(nowMs, it) })
        }
    }

    /** For intervals: the wall clock can jump. Includes deep sleep (`nanoTime` in JVM tests). */
    private fun monotonicMs(): Long =
        runCatching { SystemClock.elapsedRealtime() }.getOrNull()?.takeIf { it > 0 }
            ?: (System.nanoTime() / 1_000_000)

    /** Pure formatter matching `diag-log` ISO 8601 line format, with optional indented stack trace. */
    fun formatLine(
        epochMs: Long,
        level: Char,
        scope: String,
        processTag: String?,
        message: String,
        stackTrace: String? = null,
    ): String {
        val ts = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSSXXX", Locale.US).format(Date(epochMs))
        val safeScope = scope.replace(Regex("[\\s\\[\\]]"), "_").take(64).ifEmpty { "native" }
        val procPart = if (!processTag.isNullOrBlank()) "[$processTag] " else ""
        val safeMsg = message.replace(Regex("[\\r\\n]+"), " ").take(MAX_LINE_CHARS)
        val sb = StringBuilder()
        sb.append("$ts $level [$safeScope] $procPart$safeMsg\n")
        if (!stackTrace.isNullOrBlank()) {
            val capped = if (stackTrace.length > MAX_STACK_CHARS) {
                stackTrace.take(MAX_STACK_CHARS) + "\n...(truncated)"
            } else {
                stackTrace.trimEnd('\r', '\n')
            }
            for (line in capped.lineSequence()) {
                sb.append("  ").append(line.trimStart('\t')).append('\n')
            }
        }
        return sb.toString()
    }

    /**
     * Types and frames of `error` and its causes. Frames are capped per exception so that a deep
     * stack does not push the causes out. Messages are included only with `includeMessage`.
     */
    internal fun formatStackTrace(
        error: Throwable,
        maxChars: Int = MAX_STACK_CHARS,
        includeMessage: Boolean = false,
    ): String {
        val sb = StringBuilder()
        val seen = Collections.newSetFromMap(IdentityHashMap<Throwable, Boolean>())
        var current: Throwable? = error
        while (current != null && seen.size <= MAX_CAUSES && seen.add(current)) {
            if (current !== error) sb.append("Caused by: ")
            sb.append(current.javaClass.name)
            if (includeMessage) current.message?.let { sb.append(": ").append(it) }
            sb.append('\n')
            val frames = current.stackTrace
            val limit = if (current === error) MAX_FRAMES else MAX_CAUSE_FRAMES
            frames.take(limit).forEach { sb.append("\tat ").append(it).append('\n') }
            if (frames.size > limit) sb.append("\t... ").append(frames.size - limit).append(" more\n")
            current = current.cause
        }
        return if (sb.length > maxChars) {
            sb.take(maxChars).toString() + "\n...(truncated)"
        } else {
            sb.toString().trimEnd('\r', '\n')
        }
    }

    /**
     * Decides whether to write a line. The same line seen again is written at growing intervals
     * (10 s, 1 min, then every 10 min) with the number of times it was skipped, until it has been
     * absent for 5 minutes. `variant` separates lines that read the same but are not.
     */
    internal fun checkRateLimit(
        level: Char,
        scope: String,
        message: String,
        nowMs: Long,
        variant: String = "",
    ): Decision {
        synchronized(rateLock) {
            if (windowStartMs == Long.MIN_VALUE || nowMs - windowStartMs >= WINDOW_MS) {
                windowStartMs = nowMs
                windowCount = 0
                if (suppressed == 0 && lastSummaryMs != 0L) {
                    val interval = backoffMs[backoffStep.coerceAtMost(backoffMs.lastIndex)]
                    if (nowMs - lastSummaryMs >= interval) {
                        backoffStep = 0
                        lastSummaryMs = 0L
                    }
                }
            }

            while (recent.isNotEmpty() && nowMs - recent.first().seenMs >= REPEAT_RESET_MS) {
                report(recent.removeFirst(), nowMs)
            }
            val key = "$level\u0000$scope\u0000$message\u0000$variant"
            val existingIdx = recent.indexOfFirst { it.key == key }
            if (existingIdx >= 0) {
                val entry = recent.removeAt(existingIdx)
                entry.seenMs = nowMs
                recent.addLast(entry)
                val interval = maxOf(DEDUP_WINDOW_MS, backoffMs[entry.step])
                if (nowMs - entry.writtenMs < interval || windowCount >= MAX_LINES_PER_WINDOW) {
                    entry.pending++
                    return Decision(false)
                }
                val repeated = entry.pending
                entry.pending = 0
                entry.writtenMs = nowMs
                if (entry.step < backoffMs.lastIndex) entry.step++
                windowCount++
                return Decision(true, takeSuppressed(nowMs), repeated)
            }
            if (windowCount >= MAX_LINES_PER_WINDOW) {
                suppressed++
                return Decision(false)
            }
            val dropped = takeSuppressed(nowMs)
            if (recent.size >= MAX_RECENT_KEYS) report(recent.removeFirst(), nowMs)
            recent.addLast(Repeat(key, level, scope, message, writtenMs = nowMs, seenMs = nowMs))
            windowCount++
            return Decision(true, dropped)
        }
    }

    private fun takeSuppressed(nowMs: Long): Int {
        if (suppressed == 0) return 0
        val interval = backoffMs[backoffStep.coerceAtMost(backoffMs.lastIndex)]
        if (lastSummaryMs != 0L && nowMs - lastSummaryMs < interval) return 0
        val count = suppressed
        suppressed = 0
        lastSummaryMs = nowMs
        if (backoffStep + 1 < backoffMs.size) backoffStep++
        return count
    }

    private fun report(entry: Repeat, nowMs: Long) {
        if (entry.pending == 0) return
        val ago = (nowMs - entry.seenMs) / 1000
        summaries.add(
            Summary(
                entry.level,
                "repeated ${entry.pending} more times (last ${ago}s ago): " +
                    "[${entry.scope}] ${entry.message.take(MAX_REPEAT_MESSAGE_CHARS)}",
            ),
        )
        entry.pending = 0
    }

    /** Returns and clears the counts of lines that stopped repeating or were evicted. */
    internal fun takeSummaries(): List<Summary> = synchronized(rateLock) {
        val out = summaries.toList()
        summaries.clear()
        out
    }

    private fun formatSummary(nowMs: Long, summary: Summary): String =
        formatLine(nowMs, summary.level, "diag", processTag, summary.text)

    private fun write(
        level: Char,
        scope: String,
        message: String,
        error: Throwable?,
        includeErrorMessage: Boolean = false,
    ) {
        runCatching {
            when (level) {
                'E' -> Log.e(logcatTag, "[$scope] $message", error)
                'W' -> Log.w(logcatTag, "[$scope] $message", error)
                else -> Log.i(logcatTag, "[$scope] $message")
            }
        }
        val dir = logsDir ?: return
        val line = if (error == null) {
            message
        } else {
            val type = error.javaClass.name.substringAfterLast('.')
            val detail = if (includeErrorMessage) ": ${error.message ?: ""}" else ""
            "$message: $type$detail"
        }
        // Exception type and throw site of each cause: without messages, different failures can
        // otherwise produce the same line.
        val variant = generateSequence(error) { it.cause }
            .take(MAX_CAUSES + 1)
            .joinToString { "${it.javaClass.name}@${it.stackTrace.firstOrNull()}" }
        val decision = checkRateLimit(level, scope, line, monotonicMs(), variant)
        val nowMs = System.currentTimeMillis()
        val chunk = buildString {
            takeSummaries().forEach { append(formatSummary(nowMs, it)) }
            if (decision.emit) {
                if (decision.suppressed > 0) {
                    append(formatLine(nowMs, 'W', "diag", processTag, "suppressed ${decision.suppressed} excessive log lines"))
                }
                // In front so that truncating a long line keeps the count.
                val text = if (decision.repeated > 0) "(repeated ${decision.repeated} more times) $line" else line
                val stack = error?.let { formatStackTrace(it, includeMessage = includeErrorMessage) }
                append(formatLine(nowMs, level, scope, processTag, text, stack))
            }
        }
        if (chunk.isNotEmpty()) appendRaw(dir, chunk)
    }

    private fun appendRaw(dir: File, chunk: String) {
        synchronized(fileLock) {
            runCatching {
                if (!dir.exists()) dir.mkdirs()
                val lockFile = File(dir, LOCK_FILE)
                val current = File(dir, CURRENT_FILE)
                val previous = File(dir, PREVIOUS_FILE)
                RandomAccessFile(lockFile, "rw").use { raf ->
                    val channel = raf.channel
                    val deadline = System.currentTimeMillis() + LOCK_TIMEOUT_MS
                    var fl: FileLock? = null
                    while (fl == null && System.currentTimeMillis() < deadline) {
                        fl = runCatching { channel.tryLock() }.getOrNull()
                        if (fl == null) runCatching { Thread.sleep(LOCK_POLL_MS) }
                    }
                    if (fl == null) return
                    try {
                        if (current.isFile && current.length() + chunk.toByteArray(Charsets.UTF_8).size > maxFileBytes) {
                            previous.delete()
                            current.renameTo(previous)
                        }
                        current.appendText(chunk, Charsets.UTF_8)
                    } finally {
                        runCatching { fl.release() }
                    }
                }
            }
        }
    }

    /** Reads `native.1.log` then `native.log` (oldest first). Raw; redact before displaying/sending. */
    fun read(): String = synchronized(fileLock) {
        val dir = logsDir ?: return ""
        runCatching {
            listOf(File(dir, PREVIOUS_FILE), File(dir, CURRENT_FILE))
                .filter { it.isFile }
                .joinToString("") { it.readText(Charsets.UTF_8) }
        }.getOrDefault("")
    }

    /** Deletes `native.log` and `native.1.log` and resets rate-limit state. */
    fun clear() {
        synchronized(rateLock) {
            recent.clear()
            summaries.clear()
            windowStartMs = Long.MIN_VALUE
            windowCount = 0
            suppressed = 0
            lastSummaryMs = 0L
            backoffStep = 0
        }
        synchronized(fileLock) {
            val dir = logsDir ?: return
            runCatching {
                File(dir, PREVIOUS_FILE).delete()
                File(dir, CURRENT_FILE).delete()
            }
        }
    }
}
