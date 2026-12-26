package dev.threepino.updaterestart

import dev.threepino.updaterestart.UpdateRestartClient.Answer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch

class ClientTest {
    private val status = """{"version":"1.2.3","pid":7,"windowVisible":false,
        "work":[{"kind":"call","label":"通話中"}],"mark":"r:1/n:1","closing":false}"""

    private val read = UpdateRestartClient.Status(
        version = "1.2.3",
        windowVisible = false,
        work = listOf(UpdateRestartClient.Work("call", "通話中")),
        mark = "r:1/n:1",
    )

    @Test
    fun readsTheAnswersOfTheProvider() {
        fun parse(reply: String) = UpdateRestartClient.parse(reply)
        assertEquals(Answer.Running(read), parse("""{"result":"status","status":$status}"""))
        assertEquals(Answer.Confirm(read), parse("""{"result":"confirm","status":$status}"""))
        assertEquals(Answer.Ready, parse("""{"result":"ready"}"""))
        assertEquals(Answer.Busy, parse("""{"result":"busy"}"""))
        assertEquals(Answer.Failed("cannot save"), parse("""{"result":"error","message":"cannot save"}"""))
        assertEquals(
            Answer.Failed("cannot save / the window main"),
            parse("""{"result":"error","message":"cannot save","detail":"the window main"}"""),
        )
        assertTrue(parse("""{"result":"newer"}""") is Answer.Failed)
        assertTrue(parse("not JSON") is Answer.Failed)
    }

    /** Fails the test if the provider is asked. */
    private val notAsked = { throw AssertionError("the provider is asked") }

    @Test
    fun onlyAProviderOfTheAppsOwnIsAsked() {
        for (owner in listOf(null, "dev.other.app")) {
            val answer = UpdateRestartClient.ask("dev.disnans.app", owner, { true }, 10_000, notAsked)
            assertEquals(Answer.Unsupported, answer)
        }
    }

    @Test
    fun anAppThatIsNotRunningIsNotAsked() {
        val answer = UpdateRestartClient.ask("dev.disnans.app", "dev.disnans.app", { false }, 10_000, notAsked)
        assertEquals(Answer.NotRunning, answer)
    }

    @Test
    fun aRunningAppIsAsked() {
        val answer = UpdateRestartClient.ask("dev.disnans.app", "dev.disnans.app", { true }, 10_000) {
            """{"result":"ready"}"""
        }
        assertEquals(Answer.Ready, answer)
    }

    @Test
    fun anAppWhoseProviderCannotBeReachedIsNotAnOldOne() {
        val answer = UpdateRestartClient.exchange(10_000) {
            UpdateRestartClient.callProvider(null, Contract.PREPARE, null)
        }
        assertEquals(Answer.Failed("cannot reach the provider"), answer)
    }

    @Test
    fun anAppWithoutTheMethodIsAnOldOne() {
        assertEquals(Answer.Unsupported, UpdateRestartClient.exchange(10_000) { null })
    }

    @Test
    fun anAppThatDoesNotAnswerIsNotWaitedFor() {
        val never = CountDownLatch(1)
        val answer = UpdateRestartClient.exchange(100) {
            never.await()
            null
        }
        assertEquals(Answer.NoReply, answer)
        never.countDown()
    }

    @Test
    fun aRefusalIsReported() {
        val answer = UpdateRestartClient.exchange(10_000) { throw SecurityException("pinohub only") }
        assertEquals(Answer.Failed("pinohub only"), answer)
    }

    @Test
    fun onlyTheGenuinePinohubIsAnswered() {
        val genuine = { listOf("ff", Contract.PINOHUB_CERT.uppercase()) }
        assertTrue(Contract.isPinohub(Contract.PINOHUB_PACKAGE, genuine))
        assertFalse(Contract.isPinohub(Contract.PINOHUB_PACKAGE) { listOf("ff") })
        assertFalse(Contract.isPinohub(Contract.PINOHUB_PACKAGE) { emptyList() })
        // Neither another package, whatever signer is found, nor a caller without one
        assertFalse(Contract.isPinohub("dev.disnans.app", genuine))
        assertFalse(Contract.isPinohub(null, genuine))
    }
}
