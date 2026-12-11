package dev.threepino.pinohub

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class SetupArgs {
  lateinit var server: String
}

/**
 * The commands of `plugin:pinohub|…` on Android (the Rust side forwards them). What pinohub hands over
 * (messages, a change of server) goes to the app's [PinohubHandler], not to the screen.
 */
@TauriPlugin
class PinohubPlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun server(invoke: Invoke) {
    // A content query can take a moment: not on the main thread
    Thread {
      try {
        invoke.resolve(JSObject(PinohubLink.server(activity).toJson().toString()))
      } catch (t: Throwable) {
        invoke.reject(t.message ?: t.javaClass.simpleName)
      }
    }.start()
  }

  @Command
  fun open(invoke: Invoke) {
    PinohubLink.open(activity)
    invoke.resolve()
  }

  @Command
  fun setup(invoke: Invoke) {
    PinohubLink.setup(activity, invoke.parseArgs(SetupArgs::class.java).server)
    invoke.resolve()
  }
}
