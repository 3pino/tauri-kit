package dev.threepino.theme

import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import org.json.JSONObject
import java.security.MessageDigest

/**
 * Asks pinohub for the themes, after making sure the app that answers is the genuine pinohub: an app on a phone does
 * not read the shared storage, pinohub does (and writes the choice).
 */
internal object ThemeLink {
    // As in tauri-plugin-pinohub's Contract
    private const val PACKAGE = "dev.pinohub.app"
    private const val AUTHORITY = "dev.pinohub.app.link"
    private const val CERT = "2b0856cd4386f55663dc70990758ed3e7ad82a8e59c2a1ef8b0e48983ce6ca96"

    private const val UNSAVED = "テーマを保存できません"

    fun state(ctx: Context): JSONObject {
        if (!genuine(ctx)) return ThemeAnswer.unavailable()
        val answer = runCatching { ask(ctx, "theme", null) }.getOrNull() ?: return ThemeAnswer.unavailable()
        return read(ctx, answer)
    }

    /** [change] is the crate's `store::Change`, as pinohub takes it. The new state, or why it was not saved. */
    fun change(ctx: Context, change: JSONObject): Result<JSONObject> {
        if (!genuine(ctx)) return Result.failure(Refused(UNSAVED))
        val answer = runCatching { ask(ctx, "theme_change", change.toString()) }.getOrNull()
            ?: return Result.failure(Refused(UNSAVED))
        answer.getString("error")?.takeIf { it.isNotEmpty() }?.let { return Result.failure(Refused(it)) }
        return Result.success(read(ctx, answer))
    }

    /** A failure with a message for the screen. */
    class Refused(message: String) : Exception(message)

    private fun ask(ctx: Context, method: String, arg: String?): Bundle? =
        ctx.contentResolver.call(Uri.parse("content://$AUTHORITY"), method, arg, null)

    private fun read(ctx: Context, answer: Bundle): JSONObject =
        ThemeAnswer.of(answer.getInt("v"), answer.getString("state")) { name -> css(ctx, name) }

    private fun css(ctx: Context, name: String): String? = runCatching {
        val uri = Uri.parse("content://$AUTHORITY").buildUpon().appendPath("theme").appendPath(name).build()
        ctx.contentResolver.openInputStream(uri)?.use { it.readBytes().toString(Charsets.UTF_8) }
    }.getOrNull()

    /** The installed pinohub is ours, and the authority (first come, first served) is its own. */
    private fun genuine(ctx: Context): Boolean = runCatching {
        val pm = ctx.packageManager
        if (pm.resolveContentProvider(AUTHORITY, 0)?.packageName != PACKAGE) return false
        val info = if (Build.VERSION.SDK_INT >= 33) {
            pm.getPackageInfo(PACKAGE, PackageManager.PackageInfoFlags.of(PackageManager.GET_SIGNING_CERTIFICATES.toLong()))
        } else {
            @Suppress("DEPRECATION")
            pm.getPackageInfo(PACKAGE, PackageManager.GET_SIGNING_CERTIFICATES)
        }
        val signing = info.signingInfo ?: return false
        val signers = if (signing.hasMultipleSigners()) signing.apkContentsSigners else signing.signingCertificateHistory
        signers.any { signer ->
            MessageDigest.getInstance("SHA-256").digest(signer.toByteArray()).joinToString("") { "%02x".format(it) } == CERT
        }
    }.getOrDefault(false)
}
