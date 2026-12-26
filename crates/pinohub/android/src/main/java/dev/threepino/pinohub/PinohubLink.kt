package dev.threepino.pinohub

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import org.json.JSONObject
import java.security.MessageDigest

/** Asks pinohub, after making sure the app that answers is the genuine pinohub. */
object PinohubLink {
    private const val RELEASES = "https://github.com/3pino/pinohub/releases/latest"

    /**
     * The server pinohub holds. [Server.ABSENT] when pinohub is not installed (or is not the genuine one).
     * Installed but without an answer (too old to have the provider, or it failed): `v` is 0.
     */
    fun server(ctx: Context): Server {
        if (!Contract.isGenuine(signers(ctx, Contract.PINOHUB_PACKAGE))) return Server.ABSENT
        val version = runCatching { ctx.packageManager.getPackageInfo(Contract.PINOHUB_PACKAGE, 0).versionName }.getOrNull() ?: ""
        val unanswered = Server(installed = true, version = version)
        // The authority is first come, first served: check who runs it before trusting an answer
        val provider = ctx.packageManager.resolveContentProvider(Contract.AUTHORITY, 0) ?: return unanswered
        if (provider.packageName != Contract.PINOHUB_PACKAGE) return Server.ABSENT
        return try {
            ctx.contentResolver.query(Uri.parse("content://${Contract.AUTHORITY}/server"), null, null, null, null)?.use { c ->
                if (!c.moveToFirst()) return@use unanswered
                val v = c.getColumnIndex("v").takeIf { it >= 0 }?.let { c.getInt(it) } ?: 0
                Server.of(v, version) { name -> c.getColumnIndex(name).takeIf { it >= 0 }?.let { c.getString(it) } }
            } ?: unanswered
        } catch (e: SecurityException) {
            unanswered.copy(denied = true)
        } catch (e: Exception) {
            // pinohub went away while being asked
            unanswered
        }
    }

    /**
     * Sends [data] to this app's part of the server through pinohub's connection. Null when pinohub
     * sent it; otherwise why not: `absent` (no genuine pinohub), `old_pinohub` (it has no `up`),
     * `denied`, or pinohub's reason (`not_connected`, `server_old`, `bad_json`, `too_large`).
     * The server's answer comes back as a push ([PinohubHandler.onPush]). Blocks briefly: not on the main thread.
     */
    fun up(ctx: Context, data: JSONObject): String? {
        val provider = ctx.packageManager.resolveContentProvider(Contract.AUTHORITY, 0)
        if (provider == null || provider.packageName != Contract.PINOHUB_PACKAGE) return "absent"
        if (!Contract.isGenuine(signers(ctx, Contract.PINOHUB_PACKAGE))) return "absent"
        val b = try {
            ctx.contentResolver.call(Uri.parse("content://${Contract.AUTHORITY}"), "up", data.toString(), null)
        } catch (e: SecurityException) {
            return "denied"
        } catch (e: Exception) {
            // An older pinohub (no such method) or pinohub went away
            return "old_pinohub"
        } ?: return "old_pinohub"
        return Contract.upAnswer(b.getBoolean("ok"), b.getString("reason"))
    }

    /** Opens pinohub; when it is not installed, its download page. */
    fun open(ctx: Context) {
        val launch = ctx.packageManager.getLaunchIntentForPackage(Contract.PINOHUB_PACKAGE)
        val intent = launch ?: Intent(Intent.ACTION_VIEW, Uri.parse(RELEASES))
        try {
            ctx.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: ActivityNotFoundException) {
            // no browser: nothing to open
        }
    }

    /** Hands pinohub the address this app used to keep (pinohub asks the user before it uses it). */
    fun setup(ctx: Context, server: String) {
        val uri = Uri.parse("pinohub://setup").buildUpon().appendQueryParameter("server", server).build()
        try {
            ctx.startActivity(Intent(Intent.ACTION_VIEW, uri).setPackage(Contract.PINOHUB_PACKAGE).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: ActivityNotFoundException) {
            open(ctx)
        }
    }

    /** The signing certificates (SHA-256, lower-case hex) of an installed package; empty if it is not installed. */
    internal fun signers(ctx: Context, pkg: String): List<String> = runCatching {
        val pm = ctx.packageManager
        val info = if (Build.VERSION.SDK_INT >= 33) {
            pm.getPackageInfo(pkg, PackageManager.PackageInfoFlags.of(PackageManager.GET_SIGNING_CERTIFICATES.toLong()))
        } else {
            @Suppress("DEPRECATION")
            pm.getPackageInfo(pkg, PackageManager.GET_SIGNING_CERTIFICATES)
        }
        val s = info.signingInfo ?: return@runCatching emptyList()
        val sigs = if (s.hasMultipleSigners()) s.apkContentsSigners else s.signingCertificateHistory
        sigs.map { sig -> MessageDigest.getInstance("SHA-256").digest(sig.toByteArray()).joinToString("") { "%02x".format(it) } }
    }.getOrDefault(emptyList())
}
