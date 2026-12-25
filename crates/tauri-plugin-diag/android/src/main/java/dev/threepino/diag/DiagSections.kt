package dev.threepino.diag

import android.content.Context
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * Registry allowing an app's Kotlin code (e.g. Disnans service states or Pinohub CoreProvider
 * bridge) to contribute named sections to diagnostic reports built by `tauri-plugin-diag`.
 *
 * Each provider runs on a background daemon thread with a per-section timeout (default 5 s),
 * isolated from exceptions and hangs (`(read failed: ...)` / `(timeout)`), and its output is
 * passed through `diag-log` secret redaction and size bounds.
 */
object DiagSections {
    const val DEFAULT_TIMEOUT_MS = 5_000L

    data class Section(val title: String, val body: String)

    private val providers = ConcurrentHashMap<String, (Context) -> String?>()

    /** Registers or replaces a report section provider keyed by `title`. */
    fun register(title: String, provider: (Context) -> String?) {
        val clean = title.trim()
        if (clean.isEmpty()) return
        providers[clean] = provider
    }

    /** Removes a previously registered provider. */
    fun unregister(title: String) {
        providers.remove(title.trim())
    }

    /** Removes all registered providers (for tests). */
    fun clearForTest() {
        providers.clear()
    }

    /** Evaluates all registered providers in sorted title order with a per-section timeout. */
    fun collect(context: Context, timeoutMs: Long = DEFAULT_TIMEOUT_MS): List<Section> =
        collectEntries(providers.mapValues { (_, fn) -> { fn(context) } }, timeoutMs)

    /** Pure collection logic shared by [collect] and JVM unit tests. */
    internal fun collectEntries(
        entries: Map<String, () -> String?>,
        timeoutMs: Long = DEFAULT_TIMEOUT_MS,
    ): List<Section> {
        val safeTimeout = timeoutMs.coerceAtLeast(1L)
        val out = ArrayList<Section>()
        for (title in entries.keys.sorted()) {
            val provider = entries[title] ?: continue
            val body = runWithTimeout(title, safeTimeout, provider)
            if (!body.isNullOrBlank()) {
                out.add(Section(title, body.trimEnd()))
            }
        }
        return out
    }

    private fun runWithTimeout(
        title: String,
        timeoutMs: Long,
        provider: () -> String?,
    ): String? {
        val done = CountDownLatch(1)
        val result = AtomicReference<String?>(null)
        val worker = Thread({
            try {
                result.set(
                    runCatching { provider() }
                        .getOrElse { "(read failed: ${it.javaClass.simpleName})" },
                )
            } finally {
                done.countDown()
            }
        }, "diag-section-${title.take(24)}")
        worker.isDaemon = true
        worker.start()

        val completed = try {
            done.await(timeoutMs, TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            false
        }
        return if (completed) result.get() else "(timeout)"
    }
}
