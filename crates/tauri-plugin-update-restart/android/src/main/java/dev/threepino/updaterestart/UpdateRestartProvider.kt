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
        val reply = reply(
            callingPackage,
            signers = { Contract.signers(ctx, Contract.PINOHUB_PACKAGE) },
            method,
            arg,
            coordinator = { Coordinator.of(ctx) },
        ) ?: return null
        return Bundle().apply {
            putInt("v", Contract.VERSION)
            putString("reply", reply)
        }
    }

    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun getType(uri: Uri): String? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = 0

    internal companion object {
        private const val TAG = "UpdateRestart"

        /**
         * The `reply` to [caller] (`callingPackage`), or null for a method this version does not know. Throws for
         * anyone but the genuine pinohub, before anything is asked or done.
         */
        fun reply(
            caller: String?,
            signers: () -> List<String>,
            method: String,
            arg: String?,
            coordinator: () -> Coordinator,
        ): String? {
            if (!Contract.isPinohub(caller, signers)) {
                Log.w(TAG, "refused $method: $caller")
                throw SecurityException("pinohub only")
            }
            val answer = try {
                when (method) {
                    Contract.STATUS -> Coordinator.result(Contract.STATUS).put("status", coordinator().status())
                    Contract.PREPARE -> coordinator().prepare(arg)
                    else -> return null
                }
            } catch (e: Exception) {
                Log.w(TAG, "$method failed", e)
                Coordinator.error(e)
            }
            return answer.toString()
        }
    }
}
