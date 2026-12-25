package dev.threepino.diag

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.Context
import android.os.Build
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Reads Android 11+ (`ApplicationExitInfo`) process exit reasons, including child processes
 * for multi-process apps such as Pinohub.
 */
object ExitReasons {
    const val DEFAULT_MAX_ENTRIES = 12

    data class Entry(
        val timeMs: Long,
        val reason: Int,
        val description: String,
        val importance: Int,
        val pssKb: Long,
        val rssKb: Long,
        val status: Int,
        val processName: String,
    )

    /** Human-readable name for `ApplicationExitInfo.REASON_*` constants. */
    fun reasonName(reason: Int): String = when (reason) {
        0 -> "UNKNOWN"
        1 -> "EXIT_SELF"
        2 -> "SIGNALED"
        3 -> "LOW_MEMORY"
        4 -> "CRASH"
        5 -> "CRASH_NATIVE"
        6 -> "ANR"
        7 -> "INITIALIZATION_FAILURE"
        8 -> "PERMISSION_CHANGE"
        9 -> "EXCESSIVE_RESOURCE_USAGE"
        10 -> "USER_REQUESTED"
        11 -> "USER_STOPPED"
        12 -> "DEPENDENCY_DIED"
        13 -> "OTHER"
        14 -> "FREEZER"
        15 -> "PACKAGE_STATE_CHANGE"
        16 -> "PACKAGE_UPDATED"
        else -> "UNKNOWN($reason)"
    }

    /** Short name for `RunningAppProcessInfo.IMPORTANCE_*`. */
    fun importanceName(importance: Int): String = when {
        importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND -> "foreground"
        importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE -> "foreground_service"
        importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_VISIBLE -> "visible"
        importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_SERVICE -> "service"
        importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_CACHED -> "cached"
        else -> "gone($importance)"
    }

    /** Formats a single exit reason entry. Pure function testable on JVM. */
    fun renderEntry(
        entry: Entry,
        formatter: SimpleDateFormat = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.US),
        includeDescription: Boolean = true,
    ): String {
        val sb = StringBuilder()
        sb.append(formatter.format(Date(entry.timeMs)))
        sb.append(' ').append(reasonName(entry.reason))
        when (entry.reason) {
            1 -> sb.append(" exit_code=").append(entry.status)
            2 -> sb.append(" signal=").append(entry.status)
        }
        sb.append(" importance=").append(importanceName(entry.importance))
        sb.append(" pss=").append(entry.pssKb / 1024).append("MB")
        sb.append(" rss=").append(entry.rssKb / 1024).append("MB")
        if (entry.processName.isNotBlank()) {
            sb.append(" process=").append(entry.processName)
        }
        if (includeDescription && entry.description.isNotBlank()) {
            sb.append(" desc=\"").append(entry.description.replace('\n', ' ')).append('"')
        }
        return sb.toString()
    }

    /** Formats a list of exit entries (newest first). */
    fun formatEntries(entries: List<Entry>, includeDescription: Boolean = true): String =
        if (entries.isEmpty()) "(none)" else entries.joinToString("\n") { renderEntry(it, includeDescription = includeDescription) }

    /** Returns historical exit reasons on Android 11+, or an empty list on older versions. */
    fun list(context: Context, max: Int = DEFAULT_MAX_ENTRIES, processFilter: String? = null): List<Entry> {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return emptyList()
        val am = context.getSystemService(ActivityManager::class.java) ?: return emptyList()
        return runCatching {
            am.getHistoricalProcessExitReasons(context.packageName, 0, max)
                .filter { processFilter == null || it.processName == processFilter }
                .map { it.toEntry() }
        }.getOrDefault(emptyList())
    }

    private fun ApplicationExitInfo.toEntry() = Entry(
        timeMs = timestamp,
        reason = reason,
        description = description ?: "",
        importance = importance,
        pssKb = pss,
        rssKb = rss,
        status = status,
        processName = processName ?: "",
    )

    /**
     * Emits only exit reasons newer than the last seen timestamp for `prefsSuffix`.
     * Safe for multi-process apps: each caller passes its own `prefsSuffix` (e.g. `ui`, `core`).
     */
    fun logNew(
        context: Context,
        prefsSuffix: String = "default",
        max: Int = DEFAULT_MAX_ENTRIES,
        processFilter: String? = null,
        includeDescription: Boolean = true,
        onEntry: (String) -> Unit,
    ) {
        val safeSuffix = prefsSuffix.replace(Regex("[^A-Za-z0-9._-]"), "_").ifEmpty { "default" }
        val prefs = context.getSharedPreferences("diag_exit_reasons_$safeSuffix", Context.MODE_PRIVATE)
        val seen = prefs.getLong("seen_ms", 0L)
        val fresh = list(context, max, processFilter).filter { it.timeMs > seen }.sortedBy { it.timeMs }
        if (fresh.isEmpty()) return
        fresh.forEach { onEntry(renderEntry(it, includeDescription = includeDescription)) }
        prefs.edit().putLong("seen_ms", fresh.last().timeMs).apply()
    }

    /** Returns the formatted `exit_reasons` report section. */
    fun report(context: Context, max: Int = DEFAULT_MAX_ENTRIES, includeDescription: Boolean = true): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            return "(Android 10 and older do not keep process exit reasons)"
        }
        return formatEntries(list(context, max), includeDescription)
    }
}
