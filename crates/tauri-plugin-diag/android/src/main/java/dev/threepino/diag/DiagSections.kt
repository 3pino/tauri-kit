package dev.threepino.diag

import android.content.Context
import java.util.concurrent.ConcurrentHashMap

/**
 * Registry allowing an app's Kotlin code (e.g. Disnans service states or Pinohub CoreProvider
 * bridge) to contribute named sections to diagnostic reports built by `tauri-plugin-diag`.
 *
 * Sections are evaluated off the main thread during `diag_build`, each isolated in `runCatching`,
 * and passed through `diag-log` secret redaction and size bounds.
 */
object DiagSections {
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

    /** Evaluates all registered providers in sorted title order. */
    fun collect(context: Context): List<Section> = collectWith { provider -> provider(context) }

    /** Internal testable helper running registered providers through a caller-supplied invoker. */
    internal fun collectWith(invoke: ((Context) -> String?) -> String?): List<Section> {
        val out = ArrayList<Section>()
        for (title in providers.keys.sorted()) {
            val provider = providers[title] ?: continue
            val body = runCatching { invoke(provider) }
                .getOrElse { "(read failed: ${it.javaClass.simpleName})" }
            if (!body.isNullOrBlank()) {
                out.add(Section(title, body.trimEnd()))
            }
        }
        return out
    }
}
