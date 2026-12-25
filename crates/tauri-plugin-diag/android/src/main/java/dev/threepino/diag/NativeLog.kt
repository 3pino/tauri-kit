package dev.threepino.diag

import android.content.Context
import android.util.Log
import java.io.File
import java.io.PrintWriter
import java.io.RandomAccessFile
import java.io.StringWriter
import java.nio.channels.FileLock
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Process-safe diagnostic log writer usable from Android services, receivers, and background
 * processes even when Tauri, Rust, or the WebView are not running.
 *
 * Writes to `<filesDir>/3pino-works/<appId>/logs/native.log` (and `native.1.log`, 512 KiB each),
 * separate from Rust's `app.log` so Kotlin `fcntl` locks never collide with Rust `flock` locks.
 * `tauri-plugin-diag` automatically reads and redacts `native.log` / `native.1.log` in `diag_build`
 * and clears them in `diag_clear`.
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
    private const val MAX_RECENT_KEYS = 8

    @Volatile private var logsDir: File? = null
    @Volatile private var processTag: String? = null
    @Volatile private var maxFileBytes: Long = DEFAULT_MAX_BYTES
    @Volatile private var logcatTag: String = "3pino-diag"

    private val rateLock = Any()
    private val fileLock = Any()
    private val recent = ArrayDeque<Pair<String, Long>>()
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

    fun w(scope: String, message: String, error: Throwable? = null) = write('W', scope, message, error)

    fun e(scope: String, message: String, error: Throwable? = null) = write('E', scope, message, error)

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

    internal fun formatStackTrace(error: Throwable, maxChars: Int = MAX_STACK_CHARS): String {
        val fromAndroid = runCatching { Log.getStackTraceString(error) }
            .getOrNull()
            ?.takeIf { it.isNotBlank() }
        val raw = fromAndroid ?: run {
            val sw = StringWriter()
            error.printStackTrace(PrintWriter(sw))
            sw.toString()
        }
        return if (raw.length > maxChars) {
            raw.take(maxChars) + "\n...(truncated)"
        } else {
            raw.trimEnd('\r', '\n')
        }
    }

    internal fun checkRateLimit(key: String, nowMs: Long): Pair<Boolean, Int> {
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

            while (recent.isNotEmpty() && nowMs - recent.first().second >= DEDUP_WINDOW_MS) {
                recent.removeFirst()
            }
            val existingIdx = recent.indexOfFirst { it.first == key }
            if (existingIdx >= 0) {
                // Refresh last-seen timestamp and move to back so continuous duplicates stay
                // suppressed instead of emitting one body line every dedup window.
                recent.removeAt(existingIdx)
                recent.addLast(key to nowMs)
                suppressed++
                return false to 0
            }
            if (windowCount >= MAX_LINES_PER_WINDOW) {
                suppressed++
                return false to 0
            }
            var summaryCount = 0
            if (suppressed > 0) {
                val interval = backoffMs[backoffStep.coerceAtMost(backoffMs.lastIndex)]
                if (lastSummaryMs == 0L || nowMs - lastSummaryMs >= interval) {
                    summaryCount = suppressed
                    suppressed = 0
                    lastSummaryMs = nowMs
                    if (backoffStep + 1 < backoffMs.size) backoffStep++
                }
            }
            if (recent.size >= MAX_RECENT_KEYS) recent.removeFirst()
            recent.addLast(key to nowMs)
            windowCount++
            return true to summaryCount
        }
    }

    private fun write(level: Char, scope: String, message: String, error: Throwable?) {
        val fullMessage = if (error != null) {
            "$message: ${error.javaClass.simpleName}: ${error.message ?: ""}"
        } else {
            message
        }
        runCatching {
            when (level) {
                'E' -> Log.e(logcatTag, "[$scope] $fullMessage", error)
                'W' -> Log.w(logcatTag, "[$scope] $fullMessage", error)
                else -> Log.i(logcatTag, "[$scope] $fullMessage")
            }
        }
        val dir = logsDir ?: return
        val nowMs = System.currentTimeMillis()
        val (emit, suppressedBefore) = checkRateLimit("$level|$scope|$fullMessage", nowMs)
        if (!emit) return

        val stack = if (error != null) formatStackTrace(error) else null
        val chunk = buildString {
            if (suppressedBefore > 0) {
                append(formatLine(nowMs, 'W', "diag", processTag, "suppressed $suppressedBefore repeated log lines"))
            }
            append(formatLine(nowMs, level, scope, processTag, fullMessage, stack))
        }
        appendRaw(dir, chunk)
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
