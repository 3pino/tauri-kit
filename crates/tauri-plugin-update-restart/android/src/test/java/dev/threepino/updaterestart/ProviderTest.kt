package dev.threepino.updaterestart

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test
import java.util.concurrent.atomic.AtomicInteger

/** What [UpdateRestartProvider] answers, without Android. */
class ProviderTest {
    /** A process without a screen. */
    private val noRustSide = object : RustSide {
        override fun status(): String? = null
        override fun prepare(confirmed: String): String? = null
    }

    private val native = NativeWork("n")
    private val coordinator = Coordinator(native, noRustSide, version = { "1.2.3" }, pid = 7, visible = { false })

    private fun ask(caller: String?, method: String, arg: String? = null): String? = UpdateRestartProvider.reply(
        caller,
        signers = { listOf(Contract.PINOHUB_CERT) },
        method,
        arg,
        coordinator = { coordinator },
    )

    @Test
    fun anyoneElseIsRefusedAndNothingIsDone() {
        val hungUp = AtomicInteger()
        native.begin(WorkKind.CALL) { hungUp.incrementAndGet() }
        val mark = coordinator.status().getString("mark")
        for (caller in listOf(null, "dev.disnans.app")) {
            for (method in listOf(Contract.STATUS, Contract.PREPARE, "other")) {
                assertThrows(SecurityException::class.java) { ask(caller, method, mark) }
            }
        }
        // Not signed by pinohub's key
        assertThrows(SecurityException::class.java) {
            UpdateRestartProvider.reply(Contract.PINOHUB_PACKAGE, { listOf("ff") }, Contract.PREPARE, mark) { coordinator }
        }
        assertEquals(0, hungUp.get())
    }

    @Test
    fun aMethodThatIsNotKnownHasNoAnswer() {
        assertNull(ask(Contract.PINOHUB_PACKAGE, "other"))
    }

    @Test
    fun pinohubGetsTheStatusAndThePreparation() {
        val status = JSONObject(ask(Contract.PINOHUB_PACKAGE, Contract.STATUS)!!)
        assertEquals("status", status.getString("result"))
        assertEquals("1.2.3", status.getJSONObject("status").getString("version"))

        val prepared = JSONObject(ask(Contract.PINOHUB_PACKAGE, Contract.PREPARE)!!)
        assertEquals("ready", prepared.getString("result"))
    }

    @Test
    fun aFailureIsAnswered() {
        val reply = UpdateRestartProvider.reply(
            Contract.PINOHUB_PACKAGE,
            { listOf(Contract.PINOHUB_CERT) },
            Contract.STATUS,
            null,
        ) { throw IllegalStateException("broken") }
        val answer = JSONObject(reply!!)
        assertEquals("error", answer.getString("result"))
        assertEquals("broken", answer.getString("message"))
    }
}
