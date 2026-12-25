package dev.threepino.diag

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class InitArgs {
    lateinit var appId: String
    var installCrashHandler: Boolean = true
    var stripCrashBody: Boolean = false
    var processTag: String? = null
}

@InvokeArg
class DeviceStateArgs {
    var channels: Array<String> = emptyArray()
}

@InvokeArg
class ExitReasonsArgs {
    var includeDescription: Boolean = true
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
        NativeLog.init(
            context = activity,
            appId = args.appId,
            processTag = args.processTag,
        )
        if (args.installCrashHandler) {
            CrashHandler.install(
                filesDir = activity.filesDir,
                appId = args.appId,
                version = appVersion,
                processTag = args.processTag,
                stripBody = args.stripCrashBody,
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
        val args = invoke.parseArgs(ExitReasonsArgs::class.java)
        val ret = JSObject()
        ret.put("text", ExitReasons.report(activity, includeDescription = args.includeDescription))
        invoke.resolve(ret)
    }

    @Command
    fun nativeSections(invoke: Invoke) {
        val worker = Thread({
            // diag_build reads native.log after this, so write the pending repeat counts first.
            runCatching { NativeLog.flush() }
            runCatching {
                val sections = JSArray()
                for (s in DiagSections.collect(activity)) {
                    val obj = JSObject()
                    obj.put("title", s.title)
                    obj.put("body", s.body)
                    sections.put(obj)
                }
                val ret = JSObject()
                ret.put("sections", sections)
                ret
            }.onSuccess { ret ->
                invoke.resolve(ret)
            }.onFailure { err ->
                invoke.reject(err.message ?: "failed to collect native sections")
            }
        }, "diag-native-sections")
        worker.isDaemon = true
        worker.start()
    }

    @Command
    fun clearNative(invoke: Invoke) {
        NativeLog.clear()
        invoke.resolve(JSObject())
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
