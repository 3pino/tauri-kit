package dev.threepino.theme

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject

@InvokeArg
class SelectArgs {
  lateinit var scope: String
  var theme: String? = null
}

/** The commands `get` and `select` of `plugin:theme|…` on Android; the Rust side forwards them. */
@TauriPlugin
class ThemePlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun get(invoke: Invoke) {
    // A content query can take a moment: not on the main thread
    answer(invoke) { ThemeLink.state(activity) }
  }

  @Command
  fun select(invoke: Invoke) {
    val args = invoke.parseArgs(SelectArgs::class.java)
    val choice = JSONObject().put("scope", args.scope).put("theme", args.theme ?: JSONObject.NULL)
    answer(invoke) {
      ThemeLink.select(activity, choice).fold(
        { JSONObject().put("state", it) },
        { JSONObject().put("error", it.message ?: "") },
      )
    }
  }

  private fun answer(invoke: Invoke, value: () -> JSONObject) {
    Thread {
      try {
        invoke.resolve(JSObject(value().toString()))
      } catch (t: Throwable) {
        invoke.reject(t.message ?: t.javaClass.simpleName)
      }
    }.start()
  }
}
