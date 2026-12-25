package dev.threepino.updaterestart

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject
import kotlin.concurrent.thread

@InvokeArg
class PrepareArgs {
    var confirmed: String? = null
}

/**
 * The webview's `status` and `prepare`, with the answers of the desktop's commands. The plugin's other commands are
 * answered in Rust.
 */
@TauriPlugin
class UpdateRestartPlugin(private val activity: Activity) : Plugin(activity) {
    init {
        RustBridge.pluginMade = true
    }

    /** For the Rust side as it is set up: where the app's files are, and when its package was last installed. */
    @Command
    fun appInfo(invoke: Invoke) {
        val info = JSObject()
        info.put("filesDir", activity.filesDir.absolutePath)
        info.put("lastUpdateTime", activity.packageManager.getPackageInfo(activity.packageName, 0).lastUpdateTime)
        invoke.resolve(info)
    }

    @Command
    fun status(invoke: Invoke) = answer(invoke) { it.status() }

    @Command
    fun prepare(invoke: Invoke) {
        val confirmed = invoke.parseArgs(PrepareArgs::class.java).confirmed
        answer(invoke) { it.prepare(confirmed) }
    }

    /** Off the main thread: the webview needs it to save, and saving and interrupting take a while. */
    private fun answer(invoke: Invoke, ask: (Coordinator) -> JSONObject) {
        thread(name = "update-restart") {
            try {
                val reply = ask(Coordinator.of(activity))
                if (reply.optString("result") == "error") {
                    invoke.reject(reply.optString("message"))
                } else {
                    invoke.resolve(JSObject(reply.toString()))
                }
            } catch (e: Exception) {
                invoke.reject(e.message ?: e.toString())
            }
        }
    }
}
