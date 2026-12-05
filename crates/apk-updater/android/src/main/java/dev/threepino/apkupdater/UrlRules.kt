package dev.threepino.apkupdater

/**
 * Rules for which URLs may be downloaded (no Android API, so it can be tested on the JVM).
 * `repo` is `owner/name` (plugins.apk-updater.repo in tauri.conf.json).
 */
class UrlRules(repo: String) {
  init {
    require(REPO.matches(repo) && repo.split('/').none { it == "." || it == ".." }) {
      "plugins.apk-updater.repo must look like owner/name: $repo"
    }
  }

  /** An APK is taken only from the release assets of this repository, never from anywhere else. */
  private val allowedPrefix = "https://github.com/$repo/releases/download/"

  /** Entry point to the latest release. It is a normal page, not the GitHub API, so the API rate limit (60 per hour when unauthenticated) does not apply. */
  val latestUrl = "https://github.com/$repo/releases/latest"

  private val tagLocation = Regex("^https://github\\.com/${Regex.escape(repo)}/releases/tag/([A-Za-z0-9._-]{1,40})$")

  /** Extracts the tag name (`v1.2.3`) from the redirect target of `latestUrl` (`.../releases/tag/v1.2.3`); null if it is not as expected. */
  fun tagFromLocation(location: String?): String? = location?.let { tagLocation.matchEntire(it)?.groupValues?.get(1) }

  fun isAllowed(url: String): Boolean =
    url.startsWith(allowedPrefix) &&
      url.endsWith(".apk") &&
      // Do not let `..` or `@` point outside the allowed prefix
      !url.contains("..") && !url.contains('@') && !url.contains('\\') && url.none { it.isWhitespace() }

  companion object {
    private val REPO = Regex("^[A-Za-z0-9_.-]{1,100}/[A-Za-z0-9_.-]{1,100}$")
  }
}

/** Checks on the content of a downloaded APK (no Android API). */
object ApkRules {
  /** The leading magic of a zip (APK). The signature is checked by the installer ("same signature as the installed version"). */
  fun looksLikeApk(head: ByteArray): Boolean =
    head.size >= 4 && head[0] == 'P'.code.toByte() && head[1] == 'K'.code.toByte() && head[2] == 3.toByte() && head[3] == 4.toByte()
}
