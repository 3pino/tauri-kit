package dev.threepino.shizuku

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest

/**
 * The settings the app needs for what the user has turned on, kept for pinohub. Pinohub asks which of
 * them are missing through [PermissionProvider] and tells the user with a notification; its tap opens
 * the app with [EXTRA_OPEN]. An app that is not running is asked too, so nothing of it stays resident.
 */
object PermissionWatch {
    /** On the intent that opens the app to show the missing settings. */
    const val EXTRA_OPEN = "dev.threepino.permissions.OPEN"

    /** The provider's method, and the keys of its answer. */
    const val METHOD_MISSING = "missing"
    const val KEY_ITEMS = "items"
    const val KEY_FRONT = "front"

    const val PINOHUB_PACKAGE = "dev.pinohub.app"
    private const val PINOHUB_LINK = "content://dev.pinohub.app.link"

    /** The signing certificate of the genuine pinohub (SHA-256). Same as tauri-plugin-pinohub's. */
    private const val PINOHUB_CERT = "2b0856cd4386f55663dc70990758ed3e7ad82a8e59c2a1ef8b0e48983ce6ca96"

    private const val PREFS = "threepino-permission-watch"
    private const val KEY = "items"

    /** A setting's id (SettingChecks) and the name the screen calls it. */
    data class Watched(val id: String, val name: String)

    /** The authority of [pkg]'s [PermissionProvider]. */
    fun authority(pkg: String) = "$pkg.permissions"

    fun encode(items: List<Watched>): String =
        JSONArray().also { out -> items.forEach { out.put(JSONObject().put("id", it.id).put("name", it.name)) } }.toString()

    fun decode(text: String?): List<Watched> = runCatching {
        val array = JSONArray(text ?: "[]")
        (0 until array.length()).map { i ->
            val item = array.getJSONObject(i)
            Watched(item.getString("id"), item.getString("name"))
        }
    }.getOrDefault(emptyList())

    fun save(ctx: Context, items: List<Watched>) {
        prefs(ctx).edit().putString(KEY, encode(items)).apply()
    }

    fun load(ctx: Context): List<Watched> = decode(prefs(ctx).getString(KEY, null))

    /** Those of [items] that are not in place (an id this library does not know counts as in place). */
    fun missing(ctx: Context, items: List<Watched> = load(ctx)): List<Watched> =
        items.filter { watched -> SettingChecks.parse(watched.id)?.let { !SettingChecks.isOk(ctx, it) } ?: false }

    /** Has pinohub look again now (it takes its notification away once nothing is missing). */
    fun tellPinohub(ctx: Context) {
        // No pinohub, or one without the method: nothing to do
        runCatching { ctx.contentResolver.call(Uri.parse(PINOHUB_LINK), "permissions", null, null) }
    }

    /** Whether [intent] asks to show the missing settings. Asked once: the mark is taken off the intent. */
    fun takeOpenRequest(intent: Intent?): Boolean {
        if (intent?.getBooleanExtra(EXTRA_OPEN, false) != true) return false
        intent.removeExtra(EXTRA_OPEN)
        // Opened again from the recent apps, the intent of an earlier tap comes back: not a new tap
        return intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0
    }

    /** Whether the installed [PINOHUB_PACKAGE] is the genuine pinohub. */
    fun isGenuinePinohub(ctx: Context): Boolean = runCatching {
        val pm = ctx.packageManager
        val info = if (Build.VERSION.SDK_INT >= 28) {
            pm.getPackageInfo(PINOHUB_PACKAGE, PackageManager.GET_SIGNING_CERTIFICATES).signingInfo?.let {
                if (it.hasMultipleSigners()) it.apkContentsSigners else it.signingCertificateHistory
            }
        } else {
            @Suppress("DEPRECATION")
            pm.getPackageInfo(PINOHUB_PACKAGE, PackageManager.GET_SIGNATURES).signatures
        }
        info.orEmpty().any { signature ->
            MessageDigest.getInstance("SHA-256").digest(signature.toByteArray())
                .joinToString("") { "%02x".format(it) } == PINOHUB_CERT
        }
    }.getOrDefault(false)

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
}
