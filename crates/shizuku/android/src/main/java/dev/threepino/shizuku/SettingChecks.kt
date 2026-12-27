package dev.threepino.shizuku

import android.Manifest
import android.app.AppOpsManager
import android.app.NotificationManager
import android.app.admin.DevicePolicyManager
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Environment
import android.os.PowerManager
import android.os.Process
import android.provider.Settings
import androidx.core.app.NotificationManagerCompat

/**
 * The app's Android settings: whether each is in place, and fixing the missing ones with the shell's
 * rights through Shizuku (no settings screen to walk the user through).
 *
 * A setting is named by an id (the screen passes the same ids):
 *
 * | id | in place when | fixed with |
 * | --- | --- | --- |
 * | `battery` | exempt from battery optimization | `cmd deviceidle whitelist +<pkg>`, `appops set <pkg> RUN_ANY_IN_BACKGROUND allow` |
 * | `notifications` | the app may post notifications | `pm grant <pkg> POST_NOTIFICATIONS` (Android 13 and later) |
 * | `secure_settings` | holds WRITE_SECURE_SETTINGS | `pm grant` |
 * | `usage_access` | the usage-access app op is allowed | `appops set <pkg> GET_USAGE_STATS allow` |
 * | `overlay` | may draw over other apps | `appops set <pkg> SYSTEM_ALERT_WINDOW allow` |
 * | `all_files` | all-files access (Android 11 and later; the storage permissions before) | `appops set --uid <pkg> MANAGE_EXTERNAL_STORAGE allow` |
 * | `permission:<name>` | holds the permission | `pm grant <pkg> <name>` |
 * | `accessibility:<class>` | the accessibility service is on | `settings put secure enabled_accessibility_services …` |
 * | `notification_listener:<class>` | the notification listener is allowed | `cmd notification allow_listener <pkg>/<class>` |
 * | `device_admin:<class>` | the device admin is active | `dpm set-active-admin --user current <pkg>/<class>` |
 * | `notification_policy` | Do Not Disturb access is given | `cmd notification allow_dnd <pkg>` |
 * | `vpn` | the user has allowed the app to be a VPN | `appops set <pkg> ACTIVATE_VPN allow` |
 * | `shizuku` | Shizuku does not refuse the app (also while Shizuku is not running: nothing to allow then) | Shizuku's dialog, which every fix asks first |
 *
 * `<class>` is the component's full class name (not relative to the application id).
 */
object SettingChecks {
    enum class Kind {
        BATTERY,
        NOTIFICATIONS,
        USAGE_ACCESS,
        OVERLAY,
        ALL_FILES,
        PERMISSION,
        ACCESSIBILITY,
        NOTIFICATION_LISTENER,
        DEVICE_ADMIN,
        NOTIFICATION_POLICY,
        VPN,
        SHIZUKU,
    }

    /** A parsed id. [arg] is the permission or the component's class name. */
    data class Item(val id: String, val kind: Kind, val arg: String? = null)

    /** One setting after a check or a fix. [error] says why a fix did not put it in place. */
    data class Outcome(val id: String, val ok: Boolean, val error: String? = null)

    data class FixResult(val shizuku: ShizukuShell.State, val items: List<Outcome>)

    private const val WRITE_SECURE_SETTINGS = "android.permission.WRITE_SECURE_SETTINGS"

    /** AppOpsManager's name for the VPN consent (not among its public constants). */
    private const val OP_ACTIVATE_VPN = "android:activate_vpn"

    /** The id's setting, or null for an id this library does not know. */
    fun parse(id: String): Item? {
        val name = id.substringBefore(':')
        val arg = id.substringAfter(':', "").trim().takeIf { it.isNotEmpty() }
        return when (name) {
            "battery" -> Item(id, Kind.BATTERY)
            "notifications" -> Item(id, Kind.NOTIFICATIONS)
            "secure_settings" -> Item(id, Kind.PERMISSION, WRITE_SECURE_SETTINGS)
            "usage_access" -> Item(id, Kind.USAGE_ACCESS)
            "overlay" -> Item(id, Kind.OVERLAY)
            "all_files" -> Item(id, Kind.ALL_FILES)
            "permission" -> arg?.let { Item(id, Kind.PERMISSION, it) }
            "accessibility" -> arg?.let { Item(id, Kind.ACCESSIBILITY, it) }
            "notification_listener" -> arg?.let { Item(id, Kind.NOTIFICATION_LISTENER, it) }
            "device_admin" -> arg?.let { Item(id, Kind.DEVICE_ADMIN, it) }
            "notification_policy" -> Item(id, Kind.NOTIFICATION_POLICY)
            "vpn" -> Item(id, Kind.VPN)
            "shizuku" -> Item(id, Kind.SHIZUKU)
            else -> null
        }
    }

    /**
     * The shell commands that put [item] in place for [pkg]. [enabledAccessibility] is the current
     * `enabled_accessibility_services` (only read for an accessibility item; the others are kept).
     */
    fun commands(item: Item, pkg: String, sdk: Int, enabledAccessibility: String? = null): List<List<String>> =
        when (item.kind) {
            Kind.BATTERY -> listOf(
                listOf("cmd", "deviceidle", "whitelist", "+$pkg"),
                // "Unrestricted" battery use on Android 12 and later is this op too
                listOf("appops", "set", pkg, "RUN_ANY_IN_BACKGROUND", "allow"),
            )
            Kind.NOTIFICATIONS ->
                if (sdk >= 33) grant(pkg, Manifest.permission.POST_NOTIFICATIONS) else emptyList()
            Kind.USAGE_ACCESS -> listOf(listOf("appops", "set", pkg, "GET_USAGE_STATS", "allow"))
            Kind.OVERLAY -> listOf(listOf("appops", "set", pkg, "SYSTEM_ALERT_WINDOW", "allow"))
            Kind.ALL_FILES ->
                if (sdk >= 30) {
                    listOf(listOf("appops", "set", "--uid", pkg, "MANAGE_EXTERNAL_STORAGE", "allow"))
                } else {
                    grant(pkg, Manifest.permission.READ_EXTERNAL_STORAGE) + grant(pkg, Manifest.permission.WRITE_EXTERNAL_STORAGE)
                }
            Kind.PERMISSION -> grant(pkg, item.arg!!)
            Kind.ACCESSIBILITY -> listOf(
                listOf("settings", "put", "secure", "enabled_accessibility_services", mergeComponents(enabledAccessibility, "$pkg/${item.arg}")),
                listOf("settings", "put", "secure", "accessibility_enabled", "1"),
            )
            Kind.NOTIFICATION_LISTENER -> listOf(listOf("cmd", "notification", "allow_listener", "$pkg/${item.arg}"))
            Kind.DEVICE_ADMIN -> listOf(listOf("dpm", "set-active-admin", "--user", "current", "$pkg/${item.arg}"))
            Kind.NOTIFICATION_POLICY -> listOf(listOf("cmd", "notification", "allow_dnd", pkg))
            Kind.VPN -> listOf(listOf("appops", "set", pkg, "ACTIVATE_VPN", "allow"))
            // Not a command: fix asks for Shizuku's permission before any of them
            Kind.SHIZUKU -> emptyList()
        }

    /**
     * A runtime permission the user denied ("don't ask again") carries flags that may refuse the grant,
     * so they are cleared first (that command may fail on old Android; the grant still runs).
     */
    private fun grant(pkg: String, permission: String): List<List<String>> = listOf(
        listOf("pm", "clear-permission-flags", pkg, permission, "user-set", "user-fixed"),
        listOf("pm", "grant", pkg, permission),
    )

    /** The commands whose failure does not mean the fix failed (the check afterwards decides). */
    private fun optional(args: List<String>) =
        args.getOrNull(1) == "clear-permission-flags" || args.getOrNull(3) == "RUN_ANY_IN_BACKGROUND"

    /** A colon-separated component list (`a/.B:c/d.E`) with [target] added, other entries kept. */
    fun mergeComponents(existing: String?, target: String): String {
        val parts = splitComponents(existing)
        return if (containsComponent(parts, target)) parts.joinToString(":") else (parts + target).joinToString(":")
    }

    /** Whether the colon-separated component list holds [target] (short `pkg/.Cls` forms count). */
    fun listHolds(list: String?, target: String): Boolean = containsComponent(splitComponents(list), target)

    private fun splitComponents(list: String?): List<String> = list.orEmpty()
        .split(':')
        .map { it.trim() }
        .filter { it.isNotEmpty() && !it.equals("null", ignoreCase = true) }

    private fun containsComponent(parts: List<String>, target: String): Boolean {
        val want = normalize(target)
        return parts.any { it.equals(target, ignoreCase = true) || normalize(it) == want }
    }

    /** `pkg/.Cls` to `pkg/pkg.Cls` (what ComponentName.unflattenFromString does, without Android). */
    private fun normalize(component: String): String {
        val pkg = component.substringBefore('/')
        val cls = component.substringAfter('/', "")
        return "$pkg/${if (cls.startsWith(".")) pkg + cls else cls}"
    }

    /** Whether [item] is in place now. */
    fun isOk(ctx: Context, item: Item): Boolean = try {
        val pkg = ctx.packageName
        when (item.kind) {
            Kind.BATTERY ->
                ctx.getSystemService(PowerManager::class.java)?.isIgnoringBatteryOptimizations(pkg) == true
            Kind.NOTIFICATIONS ->
                NotificationManagerCompat.from(ctx).areNotificationsEnabled() &&
                    (Build.VERSION.SDK_INT < 33 || has(ctx, Manifest.permission.POST_NOTIFICATIONS))
            Kind.USAGE_ACCESS -> opAllowed(ctx, AppOpsManager.OPSTR_GET_USAGE_STATS)
            Kind.OVERLAY -> Settings.canDrawOverlays(ctx)
            Kind.ALL_FILES ->
                if (Build.VERSION.SDK_INT >= 30) {
                    Environment.isExternalStorageManager()
                } else {
                    has(ctx, Manifest.permission.READ_EXTERNAL_STORAGE) && has(ctx, Manifest.permission.WRITE_EXTERNAL_STORAGE)
                }
            Kind.PERMISSION -> has(ctx, item.arg!!)
            Kind.ACCESSIBILITY -> {
                val list = Settings.Secure.getString(ctx.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES)
                Settings.Secure.getInt(ctx.contentResolver, Settings.Secure.ACCESSIBILITY_ENABLED, 0) == 1 &&
                    listHolds(list, "$pkg/${item.arg}")
            }
            Kind.NOTIFICATION_LISTENER ->
                listHolds(Settings.Secure.getString(ctx.contentResolver, "enabled_notification_listeners"), "$pkg/${item.arg}")
            Kind.DEVICE_ADMIN -> {
                val dpm = ctx.getSystemService(Context.DEVICE_POLICY_SERVICE) as DevicePolicyManager
                dpm.isAdminActive(ComponentName(pkg, item.arg!!))
            }
            Kind.NOTIFICATION_POLICY ->
                ctx.getSystemService(NotificationManager::class.java)?.isNotificationPolicyAccessGranted == true
            // Not VpnService.prepare: for an app the user has allowed, it takes the VPN from the app that holds it
            Kind.VPN -> opAllowed(ctx, OP_ACTIVATE_VPN)
            Kind.SHIZUKU -> ShizukuShell.state(ctx).let { it != ShizukuShell.State.NO_PERMISSION && it != ShizukuShell.State.DENIED }
        }
    } catch (t: Throwable) {
        ShizukuShell.warn("checking ${item.id} failed", t)
        false
    }

    private fun has(ctx: Context, permission: String) =
        ctx.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    @Suppress("DEPRECATION")
    private fun opAllowed(ctx: Context, op: String): Boolean {
        val ops = ctx.getSystemService(Context.APP_OPS_SERVICE) as AppOpsManager
        val mode = if (Build.VERSION.SDK_INT >= 29) {
            ops.unsafeCheckOpNoThrow(op, Process.myUid(), ctx.packageName)
        } else {
            ops.checkOpNoThrow(op, Process.myUid(), ctx.packageName)
        }
        return mode == AppOpsManager.MODE_ALLOWED
    }

    /** Whether each setting is in place. An unknown id comes back as not in place, with error `unknown`. */
    fun check(ctx: Context, ids: List<String>): List<Outcome> = ids.map { id ->
        val item = parse(id) ?: return@map Outcome(id, false, "unknown")
        Outcome(id, isOk(ctx, item))
    }

    /**
     * Puts the missing settings in place through Shizuku, asking for its permission first when needed
     * (Shizuku shows its dialog). Blocks: call off the main thread. When Shizuku is not ready, nothing
     * runs and each missing setting has the error `shizuku_<state>`; a command that fails gives the
     * error `failed: <output>`; a setting the shell cannot change on this Android gives `unsupported`.
     */
    fun fix(ctx: Context, ids: List<String>): FixResult {
        val before = check(ctx, ids)
        if (before.all { it.ok || it.error == "unknown" }) return FixResult(ShizukuShell.state(ctx), before)
        val state = ShizukuShell.awaitPermission(ctx)
        if (state != ShizukuShell.State.READY) {
            return FixResult(state, before.map { if (it.ok || it.error != null) it else it.copy(error = "shizuku_${state.code}") })
        }
        val pkg = ctx.packageName
        val failures = HashMap<String, String>()
        for (outcome in before) {
            if (outcome.ok) continue
            val item = parse(outcome.id) ?: continue
            // Allowed in Shizuku's dialog above
            if (item.kind == Kind.SHIZUKU) continue
            val current = if (item.kind == Kind.ACCESSIBILITY) {
                runCatching {
                    Settings.Secure.getString(ctx.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES)
                }.getOrNull()
            } else {
                null
            }
            val commands = commands(item, pkg, Build.VERSION.SDK_INT, current)
            if (commands.isEmpty()) {
                failures[item.id] = "unsupported"
                continue
            }
            for (args in commands) {
                val r = ShizukuShell.exec(args, timeoutSeconds = 15)
                if (!r.ok && !optional(args)) {
                    ShizukuShell.warn("${args.joinToString(" ")}: ${r.exitCode} ${r.output}", null)
                    failures[item.id] = "failed: ${r.output.ifEmpty { "exit ${r.exitCode}" }}"
                }
            }
        }
        val after = check(ctx, ids).map { o ->
            if (o.ok) o else o.copy(error = o.error ?: failures[o.id] ?: "failed")
        }
        return FixResult(state, after)
    }
}
