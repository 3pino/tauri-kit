package dev.threepino.sharedsettings

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.util.concurrent.Executors

@InvokeArg
class ItemArg {
    var path: String = ""

    /** `whole`, `map` or `list` */
    var combine: String = "whole"

    /** For a list: the key sets that tell an element apart, each joined with `+` */
    var identity: Array<String> = emptyArray()
    var nullable: Boolean = false
}

@InvokeArg
class SyncArgs {
    /** The folder's name in `.3pino-works/` */
    var app: String = ""

    /** The app's settings file */
    var file: String = ""

    /** The settings file before anything is changed */
    var defaults: String = ""
    var items: Array<ItemArg> = emptyArray()
    var exclude: Array<String> = emptyArray()
}

/** [SharedSettings] for the screen (`plugin:shared-settings|sync`), one sync at a time. */
@TauriPlugin
class SharedSettingsPlugin(private val activity: Activity) : Plugin(activity) {
    private val worker = Executors.newSingleThreadExecutor { r -> Thread(r, "shared-settings").apply { isDaemon = true } }

    /** `{ status, imported, invalid, unreadable, error }` */
    @Command
    fun sync(invoke: Invoke) {
        val args = invoke.parseArgs(SyncArgs::class.java)
        worker.execute {
            val file = File(args.file)
            if (!args.app.matches(Regex("[a-z0-9-]+")) || !inside(file)) {
                invoke.reject("not the app's settings file")
                return@execute
            }
            val items = args.items.map { item ->
                Item(
                    path = item.path,
                    combine = when (item.combine) {
                        "map" -> Combine.MAP
                        "list" -> Combine.LIST
                        else -> Combine.WHOLE
                    },
                    identity = item.identity.map { it.split('+') }.ifEmpty { listOf(listOf("id")) },
                    nullable = item.nullable,
                )
            }
            val report = SharedSettings.sync(args.app, file, Spec(items, args.defaults, args.exclude.toSet()))
            invoke.resolve(
                JSObject()
                    .put("status", report.status.name.lowercase())
                    .put("imported", array(report.imported))
                    .put("invalid", array(report.invalid))
                    .put("unreadable", report.unreadable)
                    .put("error", report.error ?: org.json.JSONObject.NULL),
            )
        }
    }

    private fun inside(file: File): Boolean {
        val data = File(activity.applicationInfo.dataDir).canonicalPath
        return file.canonicalPath.startsWith(data + File.separator)
    }

    private fun array(list: List<String>): JSArray = JSArray().also { out -> list.forEach { out.put(it) } }
}
