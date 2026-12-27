package dev.threepino.shizuku

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingChecksTest {
    private val pkg = "dev.example.app"

    @Test
    fun parsesTheIds() {
        assertEquals(SettingChecks.Kind.BATTERY, SettingChecks.parse("battery")!!.kind)
        assertEquals(SettingChecks.Kind.NOTIFICATIONS, SettingChecks.parse("notifications")!!.kind)
        val secure = SettingChecks.parse("secure_settings")!!
        assertEquals(SettingChecks.Kind.PERMISSION, secure.kind)
        assertEquals("android.permission.WRITE_SECURE_SETTINGS", secure.arg)
        val acc = SettingChecks.parse("accessibility:dev.example.Guard")!!
        assertEquals(SettingChecks.Kind.ACCESSIBILITY, acc.kind)
        assertEquals("dev.example.Guard", acc.arg)
        assertEquals("accessibility:dev.example.Guard", acc.id)
        assertEquals("android.permission.CAMERA", SettingChecks.parse("permission:android.permission.CAMERA")!!.arg)
    }

    @Test
    fun refusesUnknownIdsAndMissingArguments() {
        assertNull(SettingChecks.parse("wifi"))
        assertNull(SettingChecks.parse("accessibility"))
        assertNull(SettingChecks.parse("permission:"))
        assertNull(SettingChecks.parse("device_admin: "))
    }

    @Test
    fun batteryWhitelistsAndAllowsBackground() {
        val cmds = SettingChecks.commands(SettingChecks.parse("battery")!!, pkg, 34)
        assertEquals(listOf("cmd", "deviceidle", "whitelist", "+$pkg"), cmds[0])
        assertEquals(listOf("appops", "set", pkg, "RUN_ANY_IN_BACKGROUND", "allow"), cmds[1])
    }

    @Test
    fun notificationsAreGrantedOnlyFromAndroid13() {
        val item = SettingChecks.parse("notifications")!!
        assertEquals(listOf("pm", "grant", pkg, "android.permission.POST_NOTIFICATIONS"), SettingChecks.commands(item, pkg, 33).last())
        assertTrue(SettingChecks.commands(item, pkg, 32).isEmpty())
    }

    @Test
    fun permissionsClearTheUserFlagsBeforeTheGrant() {
        val cmds = SettingChecks.commands(SettingChecks.parse("secure_settings")!!, pkg, 34)
        assertEquals("clear-permission-flags", cmds[0][1])
        assertEquals(listOf("pm", "grant", pkg, "android.permission.WRITE_SECURE_SETTINGS"), cmds[1])
    }

    @Test
    fun allFilesUsesTheAppOpFromAndroid11() {
        val item = SettingChecks.parse("all_files")!!
        assertEquals(listOf(listOf("appops", "set", "--uid", pkg, "MANAGE_EXTERNAL_STORAGE", "allow")), SettingChecks.commands(item, pkg, 30))
        val old = SettingChecks.commands(item, pkg, 29).filter { it[1] == "grant" }.map { it[3] }
        assertEquals(listOf("android.permission.READ_EXTERNAL_STORAGE", "android.permission.WRITE_EXTERNAL_STORAGE"), old)
    }

    @Test
    fun componentsUseTheFullClassName() {
        assertEquals(
            listOf(listOf("cmd", "notification", "allow_listener", "$pkg/dev.example.Listener")),
            SettingChecks.commands(SettingChecks.parse("notification_listener:dev.example.Listener")!!, pkg, 34),
        )
        assertEquals(
            listOf(listOf("dpm", "set-active-admin", "--user", "current", "$pkg/dev.example.Admin")),
            SettingChecks.commands(SettingChecks.parse("device_admin:dev.example.Admin")!!, pkg, 34),
        )
    }

    @Test
    fun accessibilityKeepsTheOtherServices() {
        val cmds = SettingChecks.commands(SettingChecks.parse("accessibility:dev.example.Guard")!!, pkg, 34, "com.other/.Svc")
        assertEquals(listOf("settings", "put", "secure", "enabled_accessibility_services", "com.other/.Svc:$pkg/dev.example.Guard"), cmds[0])
        assertEquals(listOf("settings", "put", "secure", "accessibility_enabled", "1"), cmds[1])
    }

    @Test
    fun doNotDisturbAndVpnHaveCommandsShizukuHasNone() {
        assertEquals(
            listOf(listOf("cmd", "notification", "allow_dnd", pkg)),
            SettingChecks.commands(SettingChecks.parse("notification_policy")!!, pkg, 34),
        )
        assertEquals(
            listOf(listOf("appops", "set", pkg, "ACTIVATE_VPN", "allow")),
            SettingChecks.commands(SettingChecks.parse("vpn")!!, pkg, 34),
        )
        assertTrue(SettingChecks.commands(SettingChecks.parse("shizuku")!!, pkg, 34).isEmpty())
    }

    @Test
    fun mergesComponentLists() {
        val target = "$pkg/dev.example.Guard"
        assertEquals(target, SettingChecks.mergeComponents(null, target))
        assertEquals(target, SettingChecks.mergeComponents("null", target))
        assertEquals("com.other/Svc:$target", SettingChecks.mergeComponents("com.other/Svc", target))
        assertEquals("com.other/Svc:$target", SettingChecks.mergeComponents("com.other/Svc:$target", target))
        // The short form of the same component is not added twice
        assertEquals("dev.example/.Guard", SettingChecks.mergeComponents("dev.example/.Guard", "dev.example/dev.example.Guard"))
    }

    @Test
    fun findsComponentsInLists() {
        assertTrue(SettingChecks.listHolds("a/b.C:$pkg/dev.example.L", "$pkg/dev.example.L"))
        assertTrue(SettingChecks.listHolds("dev.example/.L", "dev.example/dev.example.L"))
        assertFalse(SettingChecks.listHolds("a/b.C", "$pkg/dev.example.L"))
        assertFalse(SettingChecks.listHolds(null, "$pkg/dev.example.L"))
    }
}
