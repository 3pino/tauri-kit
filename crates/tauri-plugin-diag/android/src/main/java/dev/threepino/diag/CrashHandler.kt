package dev.threepino.diag

import android.app.Application
import android.os.Build
import java.io.File
import java.io.RandomAccessFile
import java.nio.channels.FileLock
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Records uncaught JVM/Kotlin exceptions into `<filesDir>/3pino-works/<appId>/logs/crash.log`
 * in the same entry format used by `diag-log::crash` (capped at 64 KiB and 5 entries).
 *
 * Safe to call multiple times or alongside existing handlers:
 * - Tracked with a process-wide flag so even if another handler wraps over us between two calls
 *   (e.g. Pinohub `AppLog.init`), we never double-install or double-record.
 * - Multi-process apps (e.g. Pinohub `:core`) share `crash.log` using a bounded advisory lock
 *   and tag each entry with the process name.
 * - Recording errors are silently swallowed and the previous handler is always invoked.
 * - Entries hold exception types and stack frames. Messages are omitted unless `includeMessage`
 *   is passed, because parsers such as `org.json` quote user data in them.
 */
object CrashHandler {
    const val ANDROID_ROOT_DIR = "3pino-works"
    const val LOGS_DIR_NAME = "logs"
    const val CRASH_LOG_FILE = "crash.log"
    const val CRASH_LOCK_FILE = "crash.lock"
    const val DEFAULT_MAX_BYTES = 64 * 1024
    const val DEFAULT_MAX_ENTRIES = 5
    private const val LOCK_TIMEOUT_MS = 200L
    private const val LOCK_POLL_MS = 10L
    private const val ENTRY_HEADER_PREFIX = "--- crash "
    private const val ENTRY_HEADER_SUFFIX = " ---\n"
    private const val MAX_ENTRY_BODY_CHARS = 12 * 1024

    private val APP_ID_REGEX = Regex("^[a-z0-9-]{1,32}$")
    private val inCrashHandler = ThreadLocal.withInitial { false }

    @Volatile
    private var installed = false

    @Volatile
    private var stripBody = false

    @Volatile
    private var includeMessage = false

    private class DiagUncaughtHandler(
        private val previous: Thread.UncaughtExceptionHandler?,
        private val logsDir: File,
        private val appId: String,
        private val version: String,
        private val processTag: String?,
    ) : Thread.UncaughtExceptionHandler {
        override fun uncaughtException(thread: Thread, throwable: Throwable) {
            if (inCrashHandler.get() != true) {
                inCrashHandler.set(true)
                try {
                    val body = if (stripBody) {
                        "exception: ${throwable.javaClass.simpleName}\nbody: (omitted)"
                    } else {
                        NativeLog.formatStackTrace(throwable, MAX_ENTRY_BODY_CHARS, includeMessage)
                    }
                    val proc = processTag ?: currentProcessTag()
                    val entry = formatEntry(
                        timestamp = formatTimestamp(System.currentTimeMillis()),
                        appId = appId,
                        version = version,
                        processTag = proc,
                        threadName = thread.name,
                        stackTrace = body,
                    )
                    appendCrashEntry(logsDir, entry)
                } catch (_: Throwable) {
                    // Never mask the original exception or loop inside the crash handler.
                } finally {
                    inCrashHandler.set(false)
                }
            }
            previous?.uncaughtException(thread, throwable)
        }
    }

    /** Returns `<filesDir>/3pino-works/<appId>/logs` if `appId` is valid, or null. */
    fun logsDirFor(filesDir: File, appId: String): File? {
        if (!APP_ID_REGEX.matches(appId)) return null
        return File(File(File(filesDir, ANDROID_ROOT_DIR), appId), LOGS_DIR_NAME)
    }

    /**
     * Installs the uncaught exception handler once per process.
     * Returns `true` if a new handler was installed, `false` if already installed or `appId` invalid.
     * `includeMessage` records exception messages too (ignored with `stripBody`).
     */
    @Synchronized
    fun install(
        filesDir: File,
        appId: String,
        version: String,
        processTag: String? = null,
        stripBody: Boolean = false,
        includeMessage: Boolean = false,
    ): Boolean {
        if (includeMessage) CrashHandler.includeMessage = true
        if (stripBody) {
            // Never downgrade stripBody back to false, and let a later strict caller (e.g.
            // Fixplor's strip_crash_body(true)) tighten an earlier default installation.
            CrashHandler.stripBody = true
        }
        if (installed) return false
        val dir = logsDirFor(filesDir, appId) ?: return false
        val current = Thread.getDefaultUncaughtExceptionHandler()
        val wrapped = DiagUncaughtHandler(
            previous = current,
            logsDir = dir,
            appId = appId,
            version = version,
            processTag = processTag?.takeIf { it.isNotBlank() },
        )
        Thread.setDefaultUncaughtExceptionHandler(wrapped)
        installed = true
        return true
    }

    /** Resets the process-wide installed flag (for unit tests only). */
    @Synchronized
    internal fun resetForTest() {
        installed = false
        stripBody = false
        includeMessage = false
    }

    /** Detects a short process tag (e.g. `core` for `dev.pinohub.app:core`), or null for main. */
    fun currentProcessTag(): String? = runCatching {
        val name = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            Application.getProcessName()
        } else {
            File("/proc/self/cmdline").readText(Charsets.UTF_8).substringBefore('\u0000')
        }
        val suffix = name.substringAfter(':', "")
        suffix.takeIf { it.isNotBlank() }?.replace(Regex("[^A-Za-z0-9._-]"), "_")?.take(32)
    }.getOrNull()

    /** Pure formatter producing the same `--- crash <timestamp> ---` framing as `diag-log::crash`. */
    fun formatEntry(
        timestamp: String,
        appId: String,
        version: String,
        processTag: String?,
        threadName: String,
        stackTrace: String,
    ): String {
        val sb = StringBuilder()
        sb.append(ENTRY_HEADER_PREFIX).append(timestamp).append(ENTRY_HEADER_SUFFIX)
        sb.append("app: ").append(appId).append('\n')
        sb.append("version: ").append(version).append('\n')
        sb.append("source: android-uncaught-exception\n")
        if (!processTag.isNullOrBlank()) {
            sb.append("process: ").append(processTag).append('\n')
        }
        sb.append("thread: ").append(threadName.replace('\n', ' ').take(128)).append('\n')
        val trimmedTrace = if (stackTrace.length > MAX_ENTRY_BODY_CHARS) {
            stackTrace.take(MAX_ENTRY_BODY_CHARS) + "\n...(truncated)"
        } else {
            stackTrace.trimEnd('\n')
        }
        sb.append(trimmedTrace).append('\n')
        return sb.toString()
    }

    /** Pure trimmer keeping at most `maxEntries` newest entries and at most `maxBytes` UTF-8 bytes. */
    fun trimEntries(
        existing: String,
        newEntry: String,
        maxBytes: Int = DEFAULT_MAX_BYTES,
        maxEntries: Int = DEFAULT_MAX_ENTRIES,
    ): String {
        val combined = buildString {
            if (existing.isNotEmpty()) {
                append(existing)
                if (!existing.endsWith('\n')) append('\n')
            }
            append(newEntry)
            if (!newEntry.endsWith('\n')) append('\n')
        }
        val entries = splitEntries(combined)
        val kept = if (entries.size > maxEntries) entries.takeLast(maxEntries) else entries
        val mutable = kept.toMutableList()
        while (mutable.size > 1 && mutable.joinToString("").toByteArray(Charsets.UTF_8).size > maxBytes) {
            mutable.removeAt(0)
        }
        val joined = mutable.joinToString("")
        return truncateUtf8Prefix(joined, maxBytes)
    }

    private fun splitEntries(text: String): List<String> {
        val positions = ArrayList<Int>()
        var idx = 0
        while (idx < text.length) {
            val found = text.indexOf(ENTRY_HEADER_PREFIX, startIndex = idx)
            if (found < 0) break
            if (found == 0 || text[found - 1] == '\n') {
                positions.add(found)
            }
            idx = found + ENTRY_HEADER_PREFIX.length
        }
        if (positions.isEmpty()) return listOf(text)
        val result = ArrayList<String>(positions.size)
        for (i in positions.indices) {
            val start = positions[i]
            val end = if (i + 1 < positions.size) positions[i + 1] else text.length
            result.add(text.substring(start, end))
        }
        return result
    }

    private fun truncateUtf8Prefix(text: String, maxBytes: Int): String {
        val bytes = text.toByteArray(Charsets.UTF_8)
        if (bytes.size <= maxBytes) return text
        var end = maxBytes
        while (end > 0 && (bytes[end].toInt() and 0xC0) == 0x80) {
            end--
        }
        return String(bytes, 0, end, Charsets.UTF_8)
    }

    private fun formatTimestamp(epochMs: Long): String =
        SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSSXXX", Locale.US).format(Date(epochMs))

    /** Writes a crash entry into `logsDir/crash.log` with a bounded cross-process file lock. */
    fun appendCrashEntry(
        logsDir: File,
        entry: String,
        maxBytes: Int = DEFAULT_MAX_BYTES,
        maxEntries: Int = DEFAULT_MAX_ENTRIES,
    ) {
        if (!logsDir.exists()) logsDir.mkdirs()
        val lockFile = File(logsDir, CRASH_LOCK_FILE)
        val crashFile = File(logsDir, CRASH_LOG_FILE)
        RandomAccessFile(lockFile, "rw").use { raf ->
            val channel = raf.channel
            val deadline = System.currentTimeMillis() + LOCK_TIMEOUT_MS
            var lock: FileLock? = null
            while (lock == null && System.currentTimeMillis() < deadline) {
                lock = runCatching { channel.tryLock() }.getOrNull()
                if (lock == null) {
                    runCatching { Thread.sleep(LOCK_POLL_MS) }
                }
            }
            if (lock == null) return
            try {
                val existing = if (crashFile.isFile) {
                    runCatching { crashFile.readText(Charsets.UTF_8) }.getOrDefault("")
                } else {
                    ""
                }
                val updated = trimEntries(existing, entry, maxBytes, maxEntries)
                crashFile.writeText(updated, Charsets.UTF_8)
            } finally {
                runCatching { lock.release() }
            }
        }
    }
}
