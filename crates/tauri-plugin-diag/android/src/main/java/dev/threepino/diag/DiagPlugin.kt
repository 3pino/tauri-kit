package dev.threepino.diag

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class InitArgs {
    lateinit var appId: String
    var installCrashHandler: Boolean = true
    var processTag: String? = null
}

@InvokeArg
class DeviceStateArgs {
    var channels: Array<String> = emptyArray()
}

@InvokeArg
class ShareArgs {
    lateinit var text: String
    lateinit var filename: String
    var subject: String = "診断ログ"
}

@TauriPlugin
class DiagPlugin(private val activity: Activity) : Plugin(activity) {
    @Command
    fun init(invoke: Invoke) {
        val args = invoke.parseArgs(InitArgs::class.java)
        val appVersion = DeviceState.appVersion(activity)
        if (args.installCrashHandler) {
            CrashHandler.install(
                filesDir = activity.filesDir,
                appId = args.appId,
                version = appVersion,
                processTag = args.processTag,
            )
        }
        val ret = JSObject()
        ret.put("filesDir", activity.filesDir.absolutePath)
        ret.put("logsDir", CrashHandler.logsDirFor(activity.filesDir, args.appId)?.absolutePath)
        ret.put("appVersion", appVersion)
        ret.put("osLabel", DeviceState.osLabel())
        invoke.resolve(ret)
    }

    @Command
    fun deviceState(invoke: Invoke) {
        val args = invoke.parseArgs(DeviceStateArgs::class.java)
        val ret = JSObject()
        ret.put("text", DeviceState.describe(activity, args.channels.toList()))
        invoke.resolve(ret)
    }

    @Command
    fun exitReasons(invoke: Invoke) {
        val ret = JSObject()
        ret.put("text", ExitReasons.report(activity))
        invoke.resolve(ret)
    }

    @Command
    fun share(invoke: Invoke) {
        val args = invoke.parseArgs(ShareArgs::class.java)
        runCatching {
            DiagShare.share(activity, args.text, args.filename, args.subject)
        }.onSuccess {
            invoke.resolve(JSObject())
        }.onFailure { err ->
            invoke.reject(err.message ?: "failed to share diagnostic report")
        }
    }
}
