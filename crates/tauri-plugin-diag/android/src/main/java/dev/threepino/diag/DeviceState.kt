package dev.threepino.diag

import android.app.ActivityManager
import android.app.NotificationManager
import android.app.usage.UsageStatsManager
import android.content.Context
import android.net.ConnectivityManager
import android.os.Build
import android.os.PowerManager
import android.webkit.WebView

/**
 * Collects non-sensitive Android device and power/background state for diagnostic reports.
 * Every probe is isolated with `runCatching` so one failing query never aborts report generation.
 */
object DeviceState {
    /** Short OS label for `ReportMeta.os` and server metadata. */
    fun osLabel(release: String = Build.VERSION.RELEASE ?: "?", sdkInt: Int = Build.VERSION.SDK_INT, model: String = Build.MODEL ?: ""): String {
        val suffix = if (model.isNotBlank()) " / $model" else ""
        return "Android $release (API $sdkInt)$suffix".take(128)
    }

    /** Maps `UsageStatsManager` standby bucket constants to readable labels. */
    fun bucketName(bucket: Int): String = when (bucket) {
        UsageStatsManager.STANDBY_BUCKET_ACTIVE -> "ACTIVE"
        UsageStatsManager.STANDBY_BUCKET_WORKING_SET -> "WORKING_SET"
        UsageStatsManager.STANDBY_BUCKET_FREQUENT -> "FREQUENT"
        UsageStatsManager.STANDBY_BUCKET_RARE -> "RARE"
        UsageStatsManager.STANDBY_BUCKET_RESTRICTED -> "RESTRICTED"
        else -> bucket.toString()
    }

    /** Maps `ConnectivityManager.restrictBackgroundStatus` to readable labels. */
    fun dataSaverName(status: Int): String = when (status) {
        ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED -> "enabled"
        ConnectivityManager.RESTRICT_BACKGROUND_STATUS_WHITELISTED -> "whitelisted"
        else -> "disabled"
    }

    /** Returns the app's version name and code, or `"?"` on error. */
    fun appVersion(context: Context): String = runCatching {
        val info = context.packageManager.getPackageInfo(context.packageName, 0)
        @Suppress("DEPRECATION")
        val code = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) info.longVersionCode else info.versionCode.toLong()
        "${info.versionName ?: "?"} ($code)"
    }.getOrDefault("?")

    /** Builds a multi-line device state block suitable for the `===== device =====` section. */
    fun describe(context: Context, notificationChannels: List<String> = emptyList()): String {
        val lines = ArrayList<String>()
        fun add(label: String, value: () -> Any?) {
            val rendered = runCatching { value()?.toString() ?: "unknown" }
                .getOrElse { "unavailable (${it.javaClass.simpleName})" }
            lines.add("$label: $rendered")
        }

        val nm = runCatching { context.getSystemService(NotificationManager::class.java) }.getOrNull()
        val pm = runCatching { context.getSystemService(PowerManager::class.java) }.getOrNull()
        val am = runCatching { context.getSystemService(ActivityManager::class.java) }.getOrNull()

        add("app_version") { appVersion(context) }
        add("model") { "${Build.MANUFACTURER} ${Build.MODEL} (${Build.DEVICE})" }
        add("android") { "${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})" }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            add("webview") {
                WebView.getCurrentWebViewPackage()?.let { "${it.packageName} ${it.versionName}" } ?: "unknown"
            }
        }
        if (nm != null) {
            add("notifications_enabled") { nm.areNotificationsEnabled() }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                for (channelId in notificationChannels) {
                    add("notification_channel_$channelId") {
                        nm.getNotificationChannel(channelId)?.importance ?: "missing"
                    }
                }
            }
        }
        if (pm != null) {
            add("ignoring_battery_optimizations") { pm.isIgnoringBatteryOptimizations(context.packageName) }
            add("power_save_mode") { pm.isPowerSaveMode }
        }
        if (am != null) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                add("background_restricted") { am.isBackgroundRestricted }
                add("standby_bucket") {
                    val usm = context.getSystemService(UsageStatsManager::class.java)
                    usm?.let { bucketName(it.appStandbyBucket) } ?: "unknown"
                }
            }
            add("memory") {
                val info = ActivityManager.MemoryInfo().also { am.getMemoryInfo(it) }
                "avail=${info.availMem / (1024 * 1024)}MB total=${info.totalMem / (1024 * 1024)}MB low=${info.lowMemory}"
            }
        }
        add("data_saver") {
            val cm = context.getSystemService(ConnectivityManager::class.java)
            cm?.let { dataSaverName(it.restrictBackgroundStatus) } ?: "unknown"
        }
        return lines.joinToString("\n")
    }
}
