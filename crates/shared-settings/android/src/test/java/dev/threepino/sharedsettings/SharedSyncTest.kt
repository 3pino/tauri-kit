package dev.threepino.sharedsettings

import java.io.File
import java.math.BigDecimal
import java.util.Date
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

private class Stop : RuntimeException()

class SharedSyncTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private val defaults = "{\"version\": 1, \"url\": \"\", \"on\": false, \"tunnel\": {\"port\": 8080, \"name\": \"a\"}, \"places\": [], \"views\": {}, \"ignore\": null}"

    private val spec = Spec(
        items = listOf(
            Item("url"),
            Item("on"),
            Item("tunnel.port", valid = { (it as BigDecimal).toInt() in 1..65535 }),
            Item("tunnel.name"),
            Item("places", Combine.LIST, identity = listOf(listOf("id"), listOf("url"))),
            Item("views", Combine.MAP),
            Item("ignore", nullable = true),
        ),
        defaults = defaults,
        exclude = setOf("onboarded"),
    )

    private val app get() = File(tmp.root, "app/settings.jsonc")
    private val shared get() = File(tmp.root, "shared/.3pino-works/x/settings.jsonc")
    private val record get() = File(tmp.root, "app/local/shared-state.json")
    private var clock = 0L

    private fun sync(after: (Step) -> Unit = {}) =
        SharedSync(app, shared, record, spec, now = { Date(clock++ * 1000) }, after = after).run()

    private fun put(file: File, text: String) {
        file.parentFile!!.mkdirs()
        file.writeText(text)
    }

    private fun values(file: File) = Jsonc.parse(file.readText()).value

    private fun same(expected: String, file: File) =
        assertEquals(Jsonc.canonical(Jsonc.parse(expected).value), Jsonc.canonical(values(file)))

    private fun backups() = shared.parentFile!!.list()!!.filter { it.startsWith("settings.jsonc.conflict-") }

    private val mine = "// mine\n{\n  \"version\": 1,\n  // the server\n  \"url\": \"http://a\",\n  \"on\": true,\n  \"onboarded\": true,\n  \"tunnel\": {\n    \"port\": 8080,\n    \"name\": \"a\"\n  },\n  \"places\": [],\n  \"views\": {},\n  \"ignore\": null\n}\n"

    /** Both files hold [mine] and the record says so. */
    private fun agreed() {
        put(app, mine)
        assertEquals(Status.OK, sync().status)
    }

    private fun edit(file: File, from: String, to: String) {
        val text = file.readText()
        assertTrue(from, text.contains(from))
        file.writeText(text.replace(from, to))
    }

    @Test
    fun writesTheFirstSharedFileWithItsComments() {
        agreed()
        assertEquals(mine, shared.readText())
        assertEquals(mine, app.readText())
        assertTrue(record.exists())
    }

    @Test
    fun laysOutAFileWrittenWithoutComments() {
        put(app, "{\"url\":\"http:\\/\\/a\",\"onboarded\":true,\"on\":true}")
        sync()
        assertEquals("{\n  \"url\": \"http://a\",\n  \"on\": true\n}\n", shared.readText())
    }

    @Test
    fun takesWhatChangedInTheSharedFile() {
        agreed()
        edit(shared, "http://a", "http://b")
        edit(shared, "\"port\": 8080", "\"port\": 9000")
        val report = sync()
        assertEquals(listOf("url", "tunnel.port"), report.imported)
        assertEquals("http://b", values(app)["url"])
        assertEquals(BigDecimal(9000), (values(app)["tunnel"] as Map<*, *>)["port"])
        assertTrue(app.readText().contains("// the server"))
        assertTrue(backups().isEmpty())
    }

    @Test
    fun writesWhatChangedInTheApp() {
        agreed()
        put(shared, shared.readText().replace("// mine", "// edited by hand"))
        edit(app, "\"on\": true", "\"on\": false")
        sync()
        assertEquals(false, values(shared)["on"])
        assertTrue(shared.readText().startsWith("// edited by hand"))
        assertTrue(backups().isEmpty())
    }

    @Test
    fun theAppWinsWhenBothChangedAndTheSharedFileIsKept() {
        agreed()
        edit(app, "http://a", "http://app")
        edit(shared, "http://a", "http://file")
        sync()
        assertEquals("http://app", values(app)["url"])
        assertEquals("http://app", values(shared)["url"])
        assertEquals(1, backups().size)
        assertTrue(File(shared.parentFile, backups()[0]).readText().contains("http://file"))
    }

    @Test
    fun keepsThreeBackups() {
        agreed()
        for (i in 1..5) {
            val now = values(app)["url"] as String
            edit(app, now, "http://app$i")
            edit(shared, now, "http://file$i")
            sync()
        }
        assertEquals(3, backups().size)
        assertTrue(backups().map { File(shared.parentFile, it).readText() }.any { it.contains("http://file5") })
    }

    @Test
    fun writesBackWhatWasDeleted() {
        agreed()
        put(shared, Jsonc.remove(Jsonc.remove(shared.readText(), listOf("url")), listOf("tunnel")))
        sync()
        assertEquals("http://a", values(shared)["url"])
        assertEquals("a", (values(shared)["tunnel"] as Map<*, *>)["name"])
        assertEquals("http://a", values(app)["url"])

        shared.delete()
        sync()
        assertEquals(mine, shared.readText())

        shared.parentFile!!.parentFile!!.deleteRecursively()
        sync()
        assertEquals(mine, shared.readText())
        assertEquals(mine, app.readText())
    }

    @Test
    fun leavesAnUnreadableSharedFile() {
        agreed()
        for (broken in listOf("", "{ \"url\": ", "[1]")) {
            put(shared, broken)
            edit(app, "\"on\": true", "\"on\": false")
            val report = sync()
            assertEquals(broken, Status.BROKEN_SHARED, report.status)
            assertTrue(report.unreadable)
            assertEquals(broken, shared.readText())
            assertEquals(false, values(app)["on"])
            edit(app, "\"on\": false", "\"on\": true")
        }
    }

    @Test
    fun leavesAnUnreadableAppFile() {
        agreed()
        put(app, "{")
        val before = shared.readText()
        assertEquals(Status.BROKEN_APP, sync().status)
        assertEquals("{", app.readText())
        assertEquals(before, shared.readText())
    }

    @Test
    fun leavesAValueThatCannotBeTakenIn() {
        agreed()
        edit(shared, "\"on\": true", "\"on\": \"yes\"")
        edit(shared, "\"port\": 8080", "\"port\": 70000")
        edit(shared, "http://a", "http://b")
        val report = sync()
        assertEquals(listOf("on", "tunnel.port"), report.invalid)
        assertEquals(listOf("url"), report.imported)
        assertTrue(report.unreadable)
        assertEquals(true, values(app)["on"])
        assertEquals("yes", values(shared)["on"])
        // Mended: taken in
        edit(shared, "\"yes\"", "false")
        sync()
        assertEquals(false, values(app)["on"])
    }

    @Test
    fun takesNullWhereTheItemAllowsIt() {
        agreed()
        edit(shared, "\"ignore\": null", "\"ignore\": [\"a\"]")
        sync()
        assertEquals(listOf("a"), values(app)["ignore"])
        edit(shared, "\"ignore\": [\"a\"]", "\"ignore\": null")
        edit(shared, "\"url\": \"http://a\"", "\"url\": null")
        val report = sync()
        assertNull(values(app)["ignore"])
        assertEquals(listOf("url"), report.invalid)
    }

    @Test
    fun leavesUnknownAndExcludedKeys() {
        agreed()
        edit(shared, "\"url\"", "\"pcOnly\": 1,\n  \"url\"")
        edit(shared, "\"onboarded\": true", "\"onboarded\": false")
        edit(shared, "\"version\": 1", "\"version\": 9")
        val report = sync()
        assertTrue(report.imported.isEmpty())
        assertEquals(true, values(app)["onboarded"])
        assertFalse(values(app).containsKey("pcOnly"))
        edit(app, "http://a", "http://b")
        sync()
        assertEquals(BigDecimal(1), values(shared)["pcOnly"])
        assertEquals(false, values(shared)["onboarded"])
        assertEquals(BigDecimal(9), values(shared)["version"])
    }

    @Test
    fun removesFromTheSharedFileWhatTheAppRemoved() {
        put(app, mine.replace("\"on\": true,", "\"on\": true,\n  \"extra\": 1,"))
        sync()
        edit(app, "\n  \"extra\": 1,", "")
        sync()
        assertFalse(values(shared).containsKey("extra"))
    }

    @Test
    fun afterAReinstallUntouchedSettingsTakeTheSharedFile() {
        put(shared, "{\"url\": \"http://kept\", \"on\": true, \"tunnel\": {\"port\": 9000}}")
        put(app, defaults)
        val report = sync()
        assertEquals("http://kept", values(app)["url"])
        assertEquals(true, values(app)["on"])
        assertEquals(listOf("url", "on", "tunnel.port"), report.imported)
        // What the shared file did not have is written to it
        assertEquals("a", (values(shared)["tunnel"] as Map<*, *>)["name"])
        assertTrue(backups().isEmpty())
    }

    @Test
    fun afterAReinstallChangedSettingsStay() {
        put(shared, "{\"url\": \"http://kept\"}")
        put(app, mine)
        sync()
        assertEquals("http://a", values(app)["url"])
        assertEquals("http://a", values(shared)["url"])
        assertEquals(1, backups().size)
    }

    @Test
    fun afterAReinstallListsAndMapsTakeBoth() {
        put(shared, "{\"places\": [{\"id\": \"1\", \"url\": \"smb://a/\"}, {\"id\": \"2\", \"url\": \"smb://b/\"}], \"views\": {\"/x\": 1, \"/y\": 2}}")
        put(app, mine.replace("\"places\": []", "\"places\": [{\"id\": \"9\", \"url\": \"smb://a/\"}, {\"id\": \"8\", \"url\": \"smb://c/\"}]").replace("\"views\": {}", "\"views\": {\"/x\": 3, \"/z\": 4}"))
        sync()
        for (file in listOf(app, shared)) {
            assertEquals(listOf("1", "2", "8"), (values(file)["places"] as List<*>).map { (it as Map<*, *>)["id"] })
            assertEquals(mapOf("/x" to BigDecimal(1), "/y" to BigDecimal(2), "/z" to BigDecimal(4)), values(file)["views"])
        }
    }

    @Test
    fun withoutTheAppFileTheSharedFileIsRead() {
        agreed()
        app.delete()
        edit(shared, "http://a", "http://b")
        sync()
        assertEquals("http://b", values(app)["url"])
        assertEquals("http://b", values(shared)["url"])
    }

    @Test
    fun withoutEitherFileTheDefaultsAreWritten() {
        sync()
        same(defaults, shared)
        assertFalse(app.exists())
    }

    @Test
    fun anUnreadableRecordCountsAsNone() {
        agreed()
        record.writeText("{")
        edit(shared, "http://a", "http://b")
        sync()
        // Changed in the app (not the default): it stays, the shared file is kept
        assertEquals("http://a", values(shared)["url"])
        assertEquals(1, backups().size)
    }

    /** Stopped after any write, the next run ends as one that was not stopped. */
    @Test
    fun aStopAfterAnyWriteLosesNothing() {
        for (stop in Step.values()) {
            tmp.root.listFiles()!!.forEach { it.deleteRecursively() }
            agreed()
            // Taken in (url), written out (on), and both changed (name)
            edit(shared, "http://a", "http://file")
            edit(app, "\"on\": true", "\"on\": false")
            edit(app, "\"name\": \"a\"", "\"name\": \"app\"")
            edit(shared, "\"name\": \"a\"", "\"name\": \"file\"")
            var stopped = false
            try {
                sync { if (it == stop) throw Stop() }
            } catch (_: Stop) {
                stopped = true
            }
            assertTrue("$stop", stopped)
            assertEquals("$stop", Status.OK, sync().status)
            for (file in listOf(app, shared)) {
                assertEquals("$stop", "http://file", values(file)["url"])
                assertEquals("$stop", false, values(file)["on"])
                assertEquals("$stop", "app", (values(file)["tunnel"] as Map<*, *>)["name"])
            }
            assertTrue("$stop", backups().any { File(shared.parentFile, it).readText().contains("\"name\": \"file\"") })
        }
    }

    @Test
    fun aChangeMadeWhileSyncingIsNotWrittenOver() {
        agreed()
        edit(app, "\"on\": true", "\"on\": false")
        edit(app, "\"name\": \"a\"", "\"name\": \"app\"")
        edit(shared, "\"name\": \"a\"", "\"name\": \"file\"")
        var edited = false
        sync {
            if (it == Step.BACKUP && !edited) {
                edited = true
                edit(shared, "http://a", "http://meanwhile")
            }
        }
        assertEquals("http://meanwhile", values(app)["url"])
        assertEquals("http://meanwhile", values(shared)["url"])
        assertEquals(false, values(shared)["on"])
    }

    @Test
    fun theWritesLeaveNoTemporaryFiles() {
        agreed()
        assertEquals(listOf("settings.jsonc"), shared.parentFile!!.list()!!.toList())
        assertThrows(Stop::class.java) {
            edit(app, "\"on\": true", "\"on\": false")
            sync { throw Stop() }
        }
        assertEquals(listOf("settings.jsonc"), shared.parentFile!!.list()!!.toList())
    }
}
