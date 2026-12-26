package dev.threepino.updaterestart

import android.content.Context
import android.os.Process
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/** The Rust side of the plugin in this process. */
internal interface RustSide {
    /** Its status as JSON; null while it is not running here (no screen has been made in this process). */
    fun status(): String?

    /** Its `prepare`: the outcome as JSON (`result`); null while it is not running here. */
    fun prepare(confirmed: String): String?
}

/**
 * What pinohub and the app's own screen ask: the work of the Rust side and of the native parts as one. The answers have
 * the shape of the desktop's: `status` is `{ version, pid, windowVisible, work: [{ kind, label }], mark, closing }`,
 * `prepare` is `{ result: "ready" | "confirm" | "busy" | "error", status?, message? }`.
 */
internal class Coordinator(
    private val native: NativeWork,
    private val rust: RustSide,
    private val version: () -> String,
    private val pid: Int,
    private val visible: () -> Boolean,
    private val interruptLimitMs: Long = INTERRUPT_LIMIT_MS,
) {
    private val preparing = AtomicBoolean()

    fun status(): JSONObject {
        val status = merge(rustStatus())
        return if (preparing.get()) status.put("closing", true) else status
    }

    /**
     * Saves and interrupts, unless work that [confirmed] (the `mark` of a status) does not cover is in progress. The app
     * goes on running until the install replaces it. Blocks while it saves and interrupts.
     */
    fun prepare(confirmed: String?): JSONObject {
        if (!preparing.compareAndSet(false, true)) return result("busy")
        try {
            // The mark is that of the Rust side and that of the native parts, either of them empty
            val rustMark = confirmed.orEmpty().substringBefore('/')
            val nativeMark = confirmed.orEmpty().substringAfter('/', "")
            // Asked first: the Rust side interrupts as soon as it agrees
            if (!native.covers(nativeMark)) return result("confirm").put("status", merge(rustStatus()))
            val reply = rust.prepare(rustMark)?.let(::JSONObject)
            if (reply != null) {
                when (reply.getString("result")) {
                    "ready" -> {}
                    "confirm" -> return result("confirm").put("status", merge(reply.getJSONObject("status")))
                    else -> return reply
                }
            }
            interrupt()
            return result("ready")
        } finally {
            preparing.set(false)
        }
    }

    private fun rustStatus(): JSONObject? {
        val json = rust.status()?.let(::JSONObject) ?: return null
        check(!json.has("result")) { json.optString("message") }
        return json
    }

    private fun merge(rustStatus: JSONObject?): JSONObject {
        val (nativeKinds, nativeMark) = native.snapshot()
        val labels = HashMap<String, String>()
        nativeKinds.forEach { labels[it.id] = it.label }
        val rustWork = rustStatus?.getJSONArray("work") ?: JSONArray()
        for (i in 0 until rustWork.length()) {
            val work = rustWork.getJSONObject(i)
            labels[work.getString("kind")] = work.getString("label")
        }
        val order = WorkKind.values().map { it.id }
        val work = JSONArray()
        for (kind in labels.keys.sortedBy { order.indexOf(it) }) {
            work.put(JSONObject().put("kind", kind).put("label", labels[kind]))
        }
        return JSONObject()
            .put("version", version())
            .put("pid", pid)
            .put("windowVisible", visible())
            .put("work", work)
            .put("mark", "${rustStatus?.getString("mark").orEmpty()}/$nativeMark")
            .put("closing", rustStatus?.optBoolean("closing") == true)
    }

    /** Ends the work of the native parts, all at once, and waits for them up to the limit. */
    private fun interrupt() {
        val threads = native.interrupts().map { interrupt ->
            thread(name = "update-restart-interrupt") {
                runCatching(interrupt).onFailure { Log.w(TAG, "an interrupt hook failed", it) }
            }
        }
        val deadline = System.nanoTime() + interruptLimitMs * 1_000_000
        for (t in threads) t.join(maxOf(1, (deadline - System.nanoTime()) / 1_000_000))
    }

    companion object {
        private const val TAG = "UpdateRestart"
        private const val INTERRUPT_LIMIT_MS = 10_000L
        private var made: Coordinator? = null

        fun result(result: String): JSONObject = JSONObject().put("result", result)

        fun error(e: Exception): JSONObject = result("error").put("message", e.message ?: e.toString())

        /** The one of this process: the provider and the webview's commands share it. */
        @Synchronized
        fun of(context: Context): Coordinator = made ?: context.applicationContext.let { app ->
            Coordinator(
                UpdateRestart.work,
                RustBridge,
                version = { app.packageManager.getPackageInfo(app.packageName, 0).versionName.orEmpty() },
                pid = Process.myPid(),
                visible = { Screens.visible },
            )
        }.also { made = it }
    }
}
