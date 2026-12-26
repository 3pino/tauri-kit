package dev.threepino.apkupdater

import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.util.Log
import java.security.MessageDigest

/**
 * Hands the app's update to pinohub (pinohub's development/link.md, "更新を頼む"). Pinohub installs it with
 * Shizuku, so the app needs no "install unknown apps" permission and the user no installer screen.
 * Pinohub checks who asks (the catalog's signer) and installs only this app, only a newer version,
 * only an APK signed with the catalog's key.
 *
 * In two steps, so that the app saves between them: `update_download` downloads and holds the APK (the state becomes
 * `downloaded`), and `update_install` installs it. `update` does both.
 *
 * Asked only when the app answering is the genuine pinohub: its package and its signer, the same
 * check as tauri-plugin-pinohub's (Contract.PINOHUB_CERT).
 */
internal object PinohubUpdates {
  private const val TAG = "ApkUpdater"
  private const val PACKAGE = "dev.pinohub.app"
  private const val AUTHORITY = "dev.pinohub.app.link"

  /** The signing certificate of the genuine pinohub (SHA-256, lower-case hex). Same as tauri-plugin-pinohub's. */
  private const val CERT = "2b0856cd4386f55663dc70990758ed3e7ad82a8e59c2a1ef8b0e48983ce6ca96"

  data class Status(val state: String, val downloaded: Long, val total: Long, val error: String)

  /** Pinohub is installed and can install now (Shizuku is ready). False for pinohub itself: it refuses its own. */
  fun ready(ctx: Context): Boolean =
    ctx.packageName != PACKAGE && call(ctx, "update_ready", null)?.getBoolean("ok") == true

  /** Asks pinohub to install [tag]. Null when it started, else why not (`absent` without pinohub). */
  fun start(ctx: Context, tag: String): String? {
    val b = call(ctx, "update", tag) ?: return "absent"
    return refusal(b).ifEmpty { null }
  }

  /**
   * Asks pinohub to download [tag] and to hold it for [install]. Empty when it started, else why not. Null from a
   * pinohub that cannot hold a download (v0.3.16-beta.10 and earlier): only [start] then.
   */
  fun download(ctx: Context, tag: String): String? = call(ctx, "update_download", tag)?.let { refusal(it) }

  /** Asks pinohub to install what [download] got. Null when it started, else why not. */
  fun install(ctx: Context, tag: String): String? {
    val b = call(ctx, "update_install", tag) ?: return "absent"
    return refusal(b).ifEmpty { null }
  }

  /** Why [answer] refuses; empty when it does not. */
  private fun refusal(answer: Bundle): String =
    if (answer.getBoolean("ok")) "" else answer.getString("reason")?.ifEmpty { null } ?: "refused"

  /** The install pinohub runs for this app; null when pinohub does not answer. */
  fun status(ctx: Context): Status? {
    val b = call(ctx, "update_status", null) ?: return null
    return Status(b.getString("state") ?: "", b.getLong("downloaded"), b.getLong("total", -1), b.getString("error") ?: "")
  }

  private fun call(ctx: Context, method: String, arg: String?): Bundle? {
    // The authority is first come, first served: check who runs it before asking
    val provider = ctx.packageManager.resolveContentProvider(AUTHORITY, 0) ?: return null
    if (provider.packageName != PACKAGE || CERT !in signers(ctx)) return null
    return try {
      ctx.contentResolver.call(Uri.parse("content://$AUTHORITY"), method, arg, null)
    } catch (e: Exception) {
      // An older pinohub (no such method), a refusal, or pinohub went away
      Log.w(TAG, "pinohub $method: ${e.message}")
      null
    }
  }

  private fun signers(ctx: Context): List<String> = runCatching {
    val pm = ctx.packageManager
    val info = if (Build.VERSION.SDK_INT >= 33) {
      pm.getPackageInfo(PACKAGE, PackageManager.PackageInfoFlags.of(PackageManager.GET_SIGNING_CERTIFICATES.toLong()))
    } else {
      @Suppress("DEPRECATION")
      pm.getPackageInfo(PACKAGE, PackageManager.GET_SIGNING_CERTIFICATES)
    }
    val s = info.signingInfo ?: return@runCatching emptyList()
    val sigs = if (s.hasMultipleSigners()) s.apkContentsSigners else s.signingCertificateHistory
    sigs.map { sig -> MessageDigest.getInstance("SHA-256").digest(sig.toByteArray()).joinToString("") { "%02x".format(it) } }
  }.getOrDefault(emptyList())
}

/** What to do with pinohub's answer while waiting for it (no Android API, so it is tested on the JVM). */
object PinohubWait {
  sealed class Step {
    object Wait : Step()

    /** Pinohub holds the APK until `update_install` */
    object Downloaded : Step()

    /** Pinohub is installing: Android replaces this app (and ends this process) when it is done. */
    object Installing : Step()

    /** Pinohub gave up (the [reason] is its failure code); the app's own installer takes over. */
    data class Failed(val reason: String) : Step()
  }

  /** Answers pinohub may miss in a row (it is restarting, say) before the app stops waiting. */
  const val MAX_MISSES = 10

  /** How long a download may stay held once the app waits for the install. */
  const val MAX_HELD_MS = 30_000L

  /**
   * [state] is null when pinohub did not answer; [misses] counts those in a row, this one included. [heldMs] is how
   * long it has answered `downloaded` without a break.
   */
  fun step(state: String?, error: String?, misses: Int, heldMs: Long = 0): Step = when (state) {
    null -> if (misses >= MAX_MISSES) Step.Failed("no_answer") else Step.Wait
    "downloading" -> Step.Wait
    "downloaded" -> if (heldMs >= MAX_HELD_MS) Step.Failed("not_installing") else Step.Downloaded
    "installing", "done" -> Step.Installing
    "failed" -> Step.Failed(error?.ifEmpty { null } ?: "install_failed")
    // No install (pinohub restarted and forgot it)
    else -> Step.Failed("lost")
  }

  /**
   * Whether pinohub can be asked to download again what it could not install for [reason]: it no longer holds it. Else
   * the app's own installer takes over.
   */
  fun canDownloadAgain(reason: String): Boolean = reason == "lost" || reason == "not_downloaded"
}
