package dev.threepino.shizuku

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.util.concurrent.Executors

@InvokeArg
class ItemsArgs {
    /** Setting ids (SettingChecks): `battery`, `notifications`, `accessibility:<class>` and so on */
    var items: Array<String> = emptyArray()
}

@InvokeArg
class WatchedArgs {
    var id: String = ""
    var name: String = ""
}

@InvokeArg
class WatchArgs {
    var items: Array<WatchedArgs> = emptyArray()
}

/**
 * Shizuku's state and the app's Android settings, for the screen (`plugin:shizuku|…`).
 * Shizuku is reached from this process, so the app's screen must run in the process that holds
 * `ShizukuProvider` (the main process, as usual).
 */
@TauriPlugin
class ShizukuPlugin(private val activity: Activity) : Plugin(activity) {
    /** Waiting for Shizuku's dialog and running commands block, so they run here, one at a time. */
    private val worker = Executors.newSingleThreadExecutor { r -> Thread(r, "shizuku").apply { isDaemon = true } }

    private val ctx get() = activity.applicationContext

    /** A new intent asked to show the missing settings, not yet taken by the screen. */
    @Volatile
    private var openRequested = false

    override fun onNewIntent(intent: Intent) {
        if (PermissionWatch.takeOpenRequest(intent)) openRequested = true
    }

    private fun statusObject(state: ShizukuShell.State = ShizukuShell.state(ctx)): JSObject =
        JSObject()
            .put("state", state.code)
            .put("manager", ShizukuShell.installedManager(ctx) ?: org.json.JSONObject.NULL)

    /** `{ state, manager }`: Shizuku's state, and the installed Shizuku app (null when none). */
    @Command
    fun status(invoke: Invoke) {
        worker.execute { invoke.resolve(statusObject()) }
    }

    /** Asks for Shizuku's permission (its dialog) and resolves like status once answered. */
    @Command
    fun request(invoke: Invoke) {
        worker.execute { invoke.resolve(statusObject(ShizukuShell.awaitPermission(ctx))) }
    }

    /** Opens the Shizuku app. `{ opened }`. */
    @Command
    fun openManager(invoke: Invoke) {
        invoke.resolve(JSObject().put("opened", ShizukuShell.openManager(ctx)))
    }

    /** `{ state, manager, items: [{ id, ok, error }] }`: whether each setting is in place. */
    @Command
    fun check(invoke: Invoke) {
        val args = invoke.parseArgs(ItemsArgs::class.java)
        worker.execute {
            invoke.resolve(statusObject().put("items", outcomes(SettingChecks.check(ctx, args.items.toList()))))
        }
    }

    /** Puts the missing settings in place through Shizuku (asks for its permission first). Resolves like check. */
    @Command
    fun fix(invoke: Invoke) {
        val args = invoke.parseArgs(ItemsArgs::class.java)
        worker.execute {
            val r = SettingChecks.fix(ctx, args.items.toList())
            invoke.resolve(statusObject(r.shizuku).put("items", outcomes(r.items)))
        }
    }

    /**
     * The settings the app needs for what is on, kept for pinohub's notification. Resolves like check.
     */
    @Command
    fun watch(invoke: Invoke) {
        val args = invoke.parseArgs(WatchArgs::class.java)
        val items = args.items.map { PermissionWatch.Watched(it.id, it.name) }
        worker.execute {
            PermissionWatch.save(ctx, items)
            val outcomes = SettingChecks.check(ctx, items.map { it.id })
            PermissionWatch.tellPinohub(ctx)
            invoke.resolve(statusObject().put("items", outcomes(outcomes)))
        }
    }

    /** `{ permissions }`: the app was opened to show the missing settings (pinohub's notification). Once. */
    @Command
    fun takeOpenRequest(invoke: Invoke) {
        val asked = PermissionWatch.takeOpenRequest(activity.intent) || openRequested
        openRequested = false
        invoke.resolve(JSObject().put("permissions", asked))
    }

    /**
     * The app's page in Android's settings ("App info"), for what the shell cannot change. `{ opened }`.
     */
    @Command
    fun openAppSettings(invoke: Invoke) {
        val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
            .setData(Uri.parse("package:${activity.packageName}"))
        val opened = runCatching {
            activity.startActivity(intent)
            true
        }.getOrDefault(false)
        invoke.resolve(JSObject().put("opened", opened))
    }

    private fun outcomes(list: List<SettingChecks.Outcome>): JSArray {
        val out = JSArray()
        for (o in list) {
            out.put(
                JSObject()
                    .put("id", o.id)
                    .put("ok", o.ok)
                    .put("error", o.error ?: org.json.JSONObject.NULL),
            )
        }
        return out
    }
}
