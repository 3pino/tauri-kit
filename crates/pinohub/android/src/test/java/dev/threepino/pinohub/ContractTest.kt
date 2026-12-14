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
    fun anUpAnswerIsNullWhenSentElseTheReason() {
        assertNull(Contract.upAnswer(true, ""))
        assertEquals("not_connected", Contract.upAnswer(false, "not_connected"))
        assertEquals("refused", Contract.upAnswer(false, ""))
        assertEquals("refused", Contract.upAnswer(false, null))
    }
}
