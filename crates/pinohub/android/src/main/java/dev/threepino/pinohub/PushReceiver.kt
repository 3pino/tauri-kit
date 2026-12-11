package dev.threepino.pinohub

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import kotlin.concurrent.thread

/**
 * pinohub's broadcasts (a message, a change of server) -> the app's [PinohubHandler].
 *
 * Android lets only pinohub send here (the receiver requires pinohub's signature-level permission);
 * on Android 14 and later the sender's package is checked as well. The work runs on its own thread
 * under `goAsync`, so the process is kept until the handler returns (Android allows about ten seconds).
 */
class PushReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (Build.VERSION.SDK_INT >= 34 && sentFrom() != Contract.PINOHUB_PACKAGE) {
            Log.w(TAG, "ignored a broadcast from ${sentFrom()}")
            return
        }
        val v = intent.getIntExtra("v", 0)
        if (!Contract.readable(v)) {
            // A newer pinohub than this app can read: it keeps the old fields, so this is rare; do not guess
            Log.w(TAG, "interface version $v is not readable")
            return
        }
        val app = context.applicationContext
        val handler = handler(app) ?: return
        val pending = goAsync()
        thread(name = "pinohub-receive") {
            try {
                when (intent.action) {
                    Contract.ACTION_PUSH -> {
                        val push = Push.of(v, intent.getStringExtra("app"), intent.getLongExtra("seq", -1), intent.getLongExtra("at", 0), intent.getStringExtra("data"))
                        if (push != null) {
                            handler.onPush(app, push)
                        }
                    }
                    Contract.ACTION_SERVER_CHANGED -> {
                        val server = Server(
                            installed = true, v = v, url = intent.getStringExtra("url") ?: "",
                            login = intent.getStringExtra("login") ?: "", state = "unknown",
                        )
                        handler.onServerChanged(app, server)
                    }
                }
            } catch (t: Throwable) {
                Log.e(TAG, "handler failed", t)
            } finally {
                pending.finish()
            }
        }
    }

    private fun sentFrom(): String? = if (Build.VERSION.SDK_INT >= 34) sentFromPackage else null

    private fun handler(app: Context): PinohubHandler? = try {
        val meta = app.packageManager.getApplicationInfo(app.packageName, PackageManager.GET_META_DATA).metaData
        val name = meta?.getString(Contract.HANDLER_META)
        if (name == null) {
            Log.w(TAG, "no ${Contract.HANDLER_META} in the manifest")
            null
        } else {
            Class.forName(name).getDeclaredConstructor().newInstance() as PinohubHandler
        }
    } catch (t: Throwable) {
        Log.e(TAG, "cannot create the handler", t)
        null
    }

    private companion object {
        const val TAG = "PinohubReceiver"
    }
}
