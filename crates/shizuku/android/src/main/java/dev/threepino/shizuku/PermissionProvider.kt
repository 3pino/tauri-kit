package dev.threepino.shizuku

import android.app.Activity
import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.Process
import java.util.concurrent.atomic.AtomicInteger

/**
 * `content://<app id>.permissions`, method `missing`: which of the settings [PermissionWatch] keeps are
 * not in place (JSON `[{ id, name }]`), and whether the app is in front. For pinohub (and the shell)
 * only.
 */
class PermissionProvider : ContentProvider() {
    /** Activities between onStart and onStop: the app is in front while there is one. */
    private val started = AtomicInteger()

    override fun onCreate(): Boolean {
        (context?.applicationContext as? Application)?.registerActivityLifecycleCallbacks(
            object : Application.ActivityLifecycleCallbacks {
                override fun onActivityStarted(activity: Activity) {
                    started.incrementAndGet()
                }

                override fun onActivityStopped(activity: Activity) {
                    started.decrementAndGet()
                }

                override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) = Unit
                override fun onActivityResumed(activity: Activity) = Unit
                override fun onActivityPaused(activity: Activity) = Unit
                override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) = Unit
                override fun onActivityDestroyed(activity: Activity) = Unit
            },
        )
        return true
    }

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        if (method != PermissionWatch.METHOD_MISSING) return null
        val ctx = context ?: return null
        val uid = Binder.getCallingUid()
        val pinohub = callingPackage == PermissionWatch.PINOHUB_PACKAGE && PermissionWatch.isGenuinePinohub(ctx)
        if (uid != Process.myUid() && uid != Process.SHELL_UID && !pinohub) throw SecurityException("pinohub only")
        return Bundle().apply {
            putString(PermissionWatch.KEY_ITEMS, PermissionWatch.encode(PermissionWatch.missing(ctx)))
            putBoolean(PermissionWatch.KEY_FRONT, started.get() > 0)
        }
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0
}
