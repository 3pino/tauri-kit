package dev.threepino.updaterestart

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger

class CoordinatorTest {
    /** The Rust side as `src/android.rs` answers, with one kind of work or none. */
    private class FakeRust : RustSide {
        var loaded = true
        var work: WorkKind? = null
        var failure: String? = null
        val prepared = ArrayList<String>()

        private fun statusJson(): JSONObject {
            val kinds = JSONArray()
            work?.let { kinds.put(JSONObject().put("kind", it.id).put("label", it.label)) }
            return JSONObject().put("work", kinds).put("mark", "r:1").put("closing", false)
        }

        override fun status(): String? = if (loaded) statusJson().toString() else null

        override fun prepare(confirmed: String): String? {
            if (!loaded) return null
            val reply = when {
                failure != null -> JSONObject().put("result", "error").put("message", failure)
                work != null && confirmed != "r:1" -> JSONObject().put("result", "confirm").put("status", statusJson())
                else -> JSONObject().put("result", "ready").also { prepared.add(confirmed) }
            }
            return reply.toString()
        }
    }

    private val native = NativeWork("n")
    private val rust = FakeRust()
    private val coordinator =
        Coordinator(native, rust, version = { "1.2.3" }, pid = 7, visible = { false }, interruptLimitMs = 2_000)

    private fun kinds(status: JSONObject): List<String> {
        val work = status.getJSONArray("work")
        return (0 until work.length()).map { work.getJSONObject(it).getString("kind") }
    }

    private fun confirmation(confirmed: String?): JSONObject {
        val asked = coordinator.prepare(confirmed)
        assertEquals("confirm", asked.getString("result"))
        val status = asked.getJSONObject("status")
        // Nothing is closing: the user is asked first
        assertFalse(status.getBoolean("closing"))
        return status
    }

    @Test
    fun withoutAScreenTheNativeWorkIsAnsweredAndInterrupted() {
        rust.loaded = false
        val hungUp = AtomicInteger()
        native.begin(WorkKind.CALL) { hungUp.incrementAndGet() }

        val status = coordinator.status()
        assertEquals(listOf("call"), kinds(status))
        assertEquals("通話中", status.getJSONArray("work").getJSONObject(0).getString("label"))
        assertEquals("/n:1", status.getString("mark"))
        assertEquals("1.2.3", status.getString("version"))
        assertEquals(7, status.getInt("pid"))
        assertFalse(status.getBoolean("windowVisible"))

        val asked = confirmation(null)
        assertEquals(0, hungUp.get())
        assertEquals("ready", coordinator.prepare(asked.getString("mark")).getString("result"))
        assertEquals(1, hungUp.get())
    }

    @Test
    fun theWorkOfBothSidesIsOne() {
        rust.work = WorkKind.SEND
        native.begin(WorkKind.FILES) {}
        native.begin(WorkKind.CALL) {}
        // The same kind on both sides: a call that the page shows and a service holds
        native.begin(WorkKind.SEND) {}
        val status = coordinator.status()
        assertEquals(listOf("call", "send", "files"), kinds(status))
        assertEquals("r:1/n:3", status.getString("mark"))
        assertEquals("ready", coordinator.prepare(status.getString("mark")).getString("result"))
        assertEquals(listOf("r:1"), rust.prepared)
    }

    @Test
    fun workThatIsNotConfirmedOnEitherSideIsAskedAboutAndNothingIsDone() {
        val hungUp = AtomicInteger()
        rust.loaded = false
        val before = coordinator.status().getString("mark")
        // The screen was opened after the status, and started something
        rust.loaded = true
        rust.work = WorkKind.TRANSFER
        native.begin(WorkKind.CALL) { hungUp.incrementAndGet() }

        val first = confirmation(before)
        assertEquals(listOf("call", "transfer"), kinds(first))
        // A call that started after the confirmation
        native.begin(WorkKind.CALL) { hungUp.incrementAndGet() }
        val second = confirmation(first.getString("mark"))
        // Only the Rust side's work is not confirmed
        assertEquals(listOf("call", "transfer"), kinds(confirmation("/n:2")))
        assertEquals(emptyList<String>(), rust.prepared)
        assertEquals(0, hungUp.get())

        assertEquals("ready", coordinator.prepare(second.getString("mark")).getString("result"))
        assertEquals(2, hungUp.get())
    }

    @Test
    fun finishedWorkNeedsNoConfirmation() {
        val call = native.begin(WorkKind.CALL) { throw AssertionError("the call has ended") }
        call.close()
        assertEquals(emptyList<String>(), kinds(coordinator.status()))
        assertEquals("ready", coordinator.prepare(null).getString("result"))
    }

    @Test
    fun whenTheRustSideCannotSaveNothingIsInterrupted() {
        rust.failure = "cannot save"
        val hungUp = AtomicInteger()
        native.begin(WorkKind.CALL) { hungUp.incrementAndGet() }
        val reply = coordinator.prepare(coordinator.status().getString("mark"))
        assertEquals("error", reply.getString("result"))
        assertEquals("cannot save", reply.getString("message"))
        assertEquals(0, hungUp.get())
    }

    @Test
    fun aHookThatHangsOrFailsDoesNotHoldUpTheUpdate() {
        val never = CountDownLatch(1)
        native.begin(WorkKind.CALL) { never.await() }
        native.begin(WorkKind.FILES) { throw IllegalStateException("broken") }
        val mark = coordinator.status().getString("mark")
        val started = System.nanoTime()
        assertEquals("ready", coordinator.prepare(mark).getString("result"))
        assertTrue(System.nanoTime() - started < 10_000_000_000)
        never.countDown()
    }

    @Test
    fun whileOnePreparesAnotherIsBusy() {
        val answers = ArrayList<String>()
        native.begin(WorkKind.CALL) {
            answers.add(coordinator.prepare(null).getString("result"))
            answers.add("closing: ${coordinator.status().getBoolean("closing")}")
        }
        coordinator.prepare(coordinator.status().getString("mark"))
        assertEquals(listOf("busy", "closing: true"), answers)
        assertFalse(coordinator.status().getBoolean("closing"))
    }
}
