package dev.threepino.pinohub

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ContractTest {
    @Test
    fun onlyThePinnedCertificateIsPinohub() {
        assertTrue(Contract.isGenuine(listOf("ff", Contract.PINOHUB_CERT.uppercase())))
        assertFalse(Contract.isGenuine(listOf("ff")))
        assertFalse(Contract.isGenuine(emptyList()))
    }

    @Test
    fun readsOnlyVersionsItKnows() {
        assertTrue(Contract.readable(1))
        assertFalse(Contract.readable(0))
        assertFalse(Contract.readable(Contract.VERSION + 1))
    }

    @Test
    fun aPushNeedsAnAppAndJsonData() {
        val p = Push.of(1, "disnans", 5, 10, """{"title":"x"}""")!!
        assertEquals("x", p.data.getString("title"))
        assertEquals(5L, p.seq)
        assertNotNull(Push.of(1, "disnans", 5, 10, null))
        assertNull(Push.of(1, "", 5, 10, "{}"))
        assertNull(Push.of(1, null, 5, 10, "{}"))
        assertNull(Push.of(1, "disnans", 5, 10, "not json"))
    }

    @Test
    fun aServerBecomesTheJsonTheScreenReads() {
        val j = Server(true, false, 1, "http://s:8100", "a@github", "connected", "").toJson()
        assertEquals("http://s:8100", j.getString("url"))
        assertEquals("connected", j.getString("state"))
        assertTrue(j.getBoolean("installed"))
        assertFalse(Server.ABSENT.toJson().getBoolean("installed"))
    }

    @Test
    fun aRowOfANewPinohubCarriesItsTailnet() {
        val row = mapOf(
            "url" to "http://s:8100", "login" to "a@github", "state" to "connected", "error" to "",
            "tailnet" to "running", "server_peer" to "online", "problem" to "",
            "device_id" to "android-1", "device_name" to "pixei9",
        )
        val s = Server.of(1, "0.3.17") { row[it] }
        assertEquals("android-1", s.toJson().getString("deviceId"))
        assertEquals("pixei9", s.toJson().getString("deviceName"))
        assertEquals("running", s.tailnet)
        assertEquals("online", s.serverPeer)
        assertEquals("0.3.17", s.version)
        assertEquals("online", s.toJson().getString("serverPeer"))
        assertEquals("0.3.17", s.toJson().getString("version"))
    }

    @Test
    fun aRowOfAnOlderPinohubHasNoTailnet() {
        // pinohub v0.3.16
        val row = mapOf("url" to "http://s:8100", "login" to "", "state" to "connecting", "error" to "")
        val s = Server.of(1, "0.3.16") { row[it] }
        assertEquals("http://s:8100", s.url)
        assertEquals("connecting", s.state)
        assertEquals("", s.tailnet)
        assertEquals("unknown", s.serverPeer)
        assertEquals("", s.problem)
        assertEquals("", s.deviceId)
        assertEquals("", s.deviceName)
    }

    @Test
    fun anUpAnswerIsNullWhenSentElseTheReason() {
        assertNull(Contract.upAnswer(true, ""))
        assertEquals("not_connected", Contract.upAnswer(false, "not_connected"))
        assertEquals("refused", Contract.upAnswer(false, ""))
        assertEquals("refused", Contract.upAnswer(false, null))
    }
}
