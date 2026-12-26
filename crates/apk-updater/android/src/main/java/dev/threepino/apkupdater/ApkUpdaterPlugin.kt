package dev.threepino.apkupdater

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.util.Log
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

/** plugins.apk-updater in tauri.conf.json */
@InvokeArg
class UpdaterConfig {
  lateinit var repo: String
}

@InvokeArg
class DownloadArgs {
  lateinit var url: String
  var onProgress: Channel? = null
}

@TauriPlugin
class ApkUpdaterPlugin(private val activity: Activity) : Plugin(activity) {
  private companion object {
    const val TAG = "ApkUpdater"
    const val POLL_MS = 500L
    const val NOT_ALLOWED = "このアドレスからはダウンロードしません"
  }

  /** What `download` got ready, for `install` */
  private sealed class Ready {
    /** Pinohub holds the APK of [tag] */
    class ByPinohub(val tag: String, val url: String) : Ready()

    class Apk(val file: File) : Ready()
  }

  // The config is read after the plugin is loaded (when a command is called)
  private val rules by lazy { UrlRules(getConfig(UpdaterConfig::class.java).repo) }

  @Volatile private var ready: Ready? = null

  /** The APK whose install pinohub gave up: the app downloads it itself from then on, for the installer */
  @Volatile private var pinohubGaveUp: String? = null

  private fun canInstallPackages(): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.O || activity.packageManager.canRequestPackageInstalls()

  /**
   * Whether the app can update now: pinohub can install it (`via` is `pinohub`), or the app may open
   * the system installer (`installer`). `split`: `download` and `install` are there.
   */
  @Command
  fun canInstall(invoke: Invoke) {
    Thread {
      val viaPinohub = PinohubUpdates.ready(activity)
      val ret = JSObject()
      ret.put("granted", viaPinohub || canInstallPackages())
      ret.put("via", if (viaPinohub) "pinohub" else "installer")
      ret.put("split", true)
      invoke.resolve(ret)
    }.start()
  }

  /** Opens the "install unknown apps" settings screen (Android 8 and later). */
  @Command
  fun openInstallSettings(invoke: Invoke) {
    try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        val intent = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${activity.packageName}"))
        activity.startActivity(intent)
      }
      invoke.resolve()
    } catch (ex: Exception) {
      invoke.reject(ex.message)
    }
  }

  /**
   * Finds the tag of the latest release without the GitHub API (unauthenticated, the API allows 60 requests
   * per hour, and other people on the same IP, such as a mobile network or a VPN, can make it return 403).
   * It reads the redirect target of the "latest release" page instead.
   */
  @Command
  fun latestTag(invoke: Invoke) {
    Thread {
      try {
        val conn = URL(rules.latestUrl).openConnection() as HttpURLConnection
        try {
          conn.instanceFollowRedirects = false
          conn.connectTimeout = 15_000
          conn.readTimeout = 15_000
          if (conn.responseCode !in 300..399) throw Exception("最新のリリースを確認できません (HTTP ${conn.responseCode})")
          val tag = rules.tagFromLocation(conn.getHeaderField("Location"))
            ?: throw Exception("最新のリリースのタグを読めません")
          invoke.resolve(JSObject().put("tag", tag))
        } finally {
          conn.disconnect()
        }
      } catch (ex: Exception) {
        invoke.reject(ex.message ?: ex.toString())
      }
    }.start()
  }

  /**
   * Downloads the APK and installs it in one go: pinohub does both, or the APK is downloaded into the cache and the
   * system installer opens.
   * The signature check on replacement is done by the Android installer (only an APK signed with the same key as the installed app gets in).
   */
  @Command
  fun downloadAndInstall(invoke: Invoke) {
    val args = invoke.parseArgs(DownloadArgs::class.java)
    if (!rules.isAllowed(args.url)) {
      invoke.reject(NOT_ALLOWED)
      return
    }
    Thread {
      try {
        // pinohub first: it installs with Shizuku (no permission, no installer screen)
        val tag = rules.tagOf(args.url)
        if (tag != null && PinohubUpdates.ready(activity)) {
          val why = PinohubUpdates.start(activity, tag) ?: awaitPinohub(args.onProgress, PinohubWait.Step.Installing)
          if (why == null) {
            invoke.resolve(JSObject().put("via", "pinohub"))
            return@Thread
          }
          installerTakesOver(why)
        }
        openInstaller(downloadApk(args.url, args.onProgress))
        invoke.resolve(JSObject().put("via", "installer"))
      } catch (ex: Exception) {
        invoke.reject(ex.message ?: ex.toString())
      }
    }.start()
  }

  /**
   * Gets the APK ready without installing it, so that the app saves before `install`: pinohub downloads and holds it,
   * or it is downloaded into the cache for the system installer. `{ ready: false }`, having done nothing, when pinohub
   * can only do both in one go (`downloadAndInstall`).
   */
  @Command
  fun download(invoke: Invoke) {
    val args = invoke.parseArgs(DownloadArgs::class.java)
    if (!rules.isAllowed(args.url)) {
      invoke.reject(NOT_ALLOWED)
      return
    }
    ready = null
    Thread {
      try {
        val tag = rules.tagOf(args.url)
        if (tag != null && pinohubGaveUp != args.url && PinohubUpdates.ready(activity)) {
          val refusal = PinohubUpdates.download(activity, tag)
          if (refusal == null) {
            invoke.resolve(JSObject().put("ready", false))
            return@Thread
          }
          val why = refusal.ifEmpty { null } ?: awaitPinohub(args.onProgress, PinohubWait.Step.Downloaded)
          if (why == null) {
            ready = Ready.ByPinohub(tag, args.url)
            invoke.resolve(JSObject().put("ready", true))
            return@Thread
          }
          installerTakesOver(why)
        }
        ready = Ready.Apk(downloadApk(args.url, args.onProgress))
        invoke.resolve(JSObject().put("ready", true))
      } catch (ex: Exception) {
        invoke.reject(ex.message ?: ex.toString())
      }
    }.start()
  }

  /**
   * Installs what `download` got ready. `{ via }` once pinohub installs it or the installer is opened. `{ again: true }`
   * when it is gone (pinohub could not install what it held, or Android cleared the cache): `download` again.
   */
  @Command
  fun install(invoke: Invoke) {
    val got = ready
    if (got == null) {
      invoke.reject("ダウンロードしたファイルがありません")
      return
    }
    Thread {
      try {
        when (got) {
          is Ready.Apk -> {
            if (!ApkRules.stillThere(got.file)) {
              ready = null
              invoke.resolve(JSObject().put("again", true))
              return@Thread
            }
            openInstaller(got.file)
            invoke.resolve(JSObject().put("via", "installer"))
          }
          is Ready.ByPinohub -> {
            val why = PinohubUpdates.install(activity, got.tag) ?: awaitPinohub(null, PinohubWait.Step.Installing)
            if (why == null) {
              invoke.resolve(JSObject().put("via", "pinohub"))
              return@Thread
            }
            ready = null
            if (!PinohubWait.canDownloadAgain(why)) {
              installerTakesOver(why)
              pinohubGaveUp = got.url
            }
            invoke.resolve(JSObject().put("again", true))
          }
        }
      } catch (ex: Exception) {
        invoke.reject(ex.message ?: ex.toString())
      }
    }.start()
  }

  /** Pinohub did not update the app: the installer takes over, if the app may use it */
  private fun installerTakesOver(why: String) {
    Log.w(TAG, "pinohub did not update the app ($why); the installer takes over")
    if (!canInstallPackages()) throw Exception("pinohub で更新できませんでした（$why）")
  }

  /**
   * Waits for pinohub's job to reach [until] (installing also ends a wait for the download), passing the download on to
   * [progress]. Null then (when it installs, Android replaces this app and ends this process), else why pinohub gave up.
   */
  private fun awaitPinohub(progress: Channel?, until: PinohubWait.Step): String? {
    var misses = 0
    // Since when pinohub has answered `downloaded` without a break
    var heldSince: Long? = null
    while (true) {
      Thread.sleep(POLL_MS)
      val status = PinohubUpdates.status(activity)
      misses = if (status == null) misses + 1 else 0
      val now = System.nanoTime() / 1_000_000
      heldSince = if (status?.state == "downloaded") heldSince ?: now else null
      val heldMs = heldSince?.let { now - it } ?: 0
      when (val step = PinohubWait.step(status?.state, status?.error, misses, heldMs)) {
        is PinohubWait.Step.Failed -> return step.reason
        until, PinohubWait.Step.Installing -> return null
        else -> if (status != null && status.state == "downloading") {
          progress?.send(progressObj(status.downloaded, status.total))
        }
      }
    }
  }

  private fun downloadApk(url: String, progress: Channel?): File {
    val dir = File(activity.cacheDir, "updates")
    dir.deleteRecursively()
    dir.mkdirs()
    val part = File(dir, "update.apk.part")
    val file = File(dir, "update.apk")
    fetch(url, part, progress)
    if (!looksLikeApk(part)) {
      part.delete()
      throw Exception("ダウンロードした APK が壊れています")
    }
    if (!part.renameTo(file)) throw Exception("ダウンロードした APK を保存できませんでした")
    return file
  }

  private fun looksLikeApk(file: File): Boolean {
    val head = ByteArray(4)
    val n = file.inputStream().use { it.read(head) }
    return n == 4 && ApkRules.looksLikeApk(head)
  }

  private fun fetch(url: String, file: File, progress: Channel?) {
    // A GitHub download goes through a redirect to another host (objects.githubusercontent.com)
    val conn = URL(url).openConnection() as HttpURLConnection
    conn.instanceFollowRedirects = true
    conn.connectTimeout = 15_000
    conn.readTimeout = 30_000
    try {
      if (conn.responseCode !in 200..299) throw Exception("ダウンロードに失敗しました (HTTP ${conn.responseCode})")
      val total = conn.contentLengthLong
      var downloaded = 0L
      var lastSent = 0L
      conn.inputStream.use { input ->
        file.outputStream().use { output ->
          val buf = ByteArray(64 * 1024)
          while (true) {
            val n = input.read(buf)
            if (n < 0) break
            output.write(buf, 0, n)
            downloaded += n
            val now = System.currentTimeMillis()
            if (progress != null && now - lastSent > 150) {
              lastSent = now
              progress.send(progressObj(downloaded, total))
            }
          }
        }
      }
      progress?.send(progressObj(downloaded, total))
    } finally {
      conn.disconnect()
    }
  }

  private fun progressObj(downloaded: Long, total: Long): JSObject {
    val o = JSObject()
    o.put("downloaded", downloaded)
    o.put("total", if (total > 0) total else null)
    return o
  }

  private fun openInstaller(file: File) {
    val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.apkupdater", file)
    @Suppress("DEPRECATION")
    val intent = Intent(Intent.ACTION_INSTALL_PACKAGE).apply {
      setDataAndType(uri, "application/vnd.android.package-archive")
      addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
    }
    try {
      activity.startActivity(intent)
    } catch (_: ActivityNotFoundException) {
      intent.action = Intent.ACTION_VIEW
      activity.startActivity(intent)
    }
  }
}
