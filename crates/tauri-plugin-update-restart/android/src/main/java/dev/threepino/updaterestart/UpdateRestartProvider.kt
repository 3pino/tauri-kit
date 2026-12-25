package dev.threepino.updaterestart

import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.net.Uri
import android.os.Bundle
import android.util.Log

/**
 * `content://<applicationId>.updaterestart`: what pinohub asks before it installs an update of this app (see
 * [Contract]). `prepare` saves and interrupts, and takes up to 25 seconds. Only the genuine pinohub is answered.
 *
 * It answers also without a screen (only services running). Asking a process that is not running would start it, though
 * not its screen: pinohub asks running apps only ([UpdateRestartClient]).
 */
class UpdateRestartProvider : ContentProvider() {
    override fun onCreate(): Boolean {
        // Made as the process starts, before any activity: so that every one is counted
        (context?.applicationContext as? Application)?.registerActivityLifecycleCallbacks(Screens)
        return true
    }

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        val ctx = context ?: return null
        val caller = callingPackage
        if (!Contract.isPinohub(caller) { Contract.signers(ctx, Contract.PINOHUB_PACKAGE) }) {
            Log.w(TAG, "refused $method: $caller")
            throw SecurityException("pinohub only")
        }
        val answer = try {
            val coordinator = Coordinator.of(ctx)
            when (method) {
                Contract.STATUS -> Coordinator.result(Contract.STATUS).put("status", coordinator.status())
                Contract.PREPARE -> coordinator.prepare(arg)
                // A method this version does not know
                else -> return null
            }
        } catch (e: Exception) {
            Log.w(TAG, "$method failed", e)
            Coordinator.error(e)
        }
        return Bundle().apply {
            putInt("v", Contract.VERSION)
            putString("reply", answer.toString())
        }
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0

    private companion object {
        const val TAG = "UpdateRestart"
    }
}
