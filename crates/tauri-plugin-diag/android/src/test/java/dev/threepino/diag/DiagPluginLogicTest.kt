package dev.threepino.diag

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.text.SimpleDateFormat
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger

class DiagPluginLogicTest {
    @Test
    fun crashHandlerLogsDirValidatesAppId() {
        val root = File("/data/user/0/dev.pinohub.app/files")
        assertEquals(
            File(root, "3pino-works/pinohub/logs"),
            CrashHandler.logsDirFor(root, "pinohub"),
        )
        assertNull(CrashHandler.logsDirFor(root, "../bad"))
        assertNull(CrashHandler.logsDirFor(root, "Pinohub"))
        assertNull(CrashHandler.logsDirFor(root, ""))
    }

    @Test
    fun crashHandlerFormatsAndTrimsEntries() {
        val e1 = CrashHandler.formatEntry("2026-12-25T09:00:00.000+09:00", "pinohub", "0.3.16", "core", "worker-1", "boom-1")
        val e2 = CrashHandler.formatEntry("2026-12-25T09:01:00.000+09:00", "pinohub", "0.3.16", "ui", "main", "boom-2")
        val e3 = CrashHandler.formatEntry("2026-12-25T09:02:00.000+09:00", "pinohub", "0.3.16", null, "main", "boom-3")

        assertTrue(e1.startsWith("--- crash 2026-12-25T09:00:00.000+09:00 ---\n"))
        assertTrue(e1.contains("process: core\n"))
        assertFalse(e3.contains("process:"))

        val trimmed = CrashHandler.trimEntries(e1 + e2, e3, maxBytes = 64 * 1024, maxEntries = 2)
        assertFalse(trimmed.contains("boom-1"))
        assertTrue(trimmed.contains("boom-2"))
        assertTrue(trimmed.contains("boom-3"))
    }

    @Test
    fun crashHandlerDoubleInstallWithInterposedHandlerInvokesPreviousOnce() {
        val tmp = Files.createTempDirectory("diag-crash-test").toFile()
        val prev = Thread.getDefaultUncaughtExceptionHandler()
        try {
            CrashHandler.resetForTest()
            val prevCalls = AtomicInteger(0)
            val baseHandler = Thread.UncaughtExceptionHandler { _, _ -> prevCalls.incrementAndGet() }
            Thread.setDefaultUncaughtExceptionHandler(baseHandler)

            assertTrue(CrashHandler.install(tmp, "disnans", "0.2.98", "ui"))
            val firstInstalled = Thread.getDefaultUncaughtExceptionHandler()
            assertNotNull(firstInstalled)

            // Simulate another library (e.g. AppLog.init) wrapping over CrashHandler.
            val interposedCalls = AtomicInteger(0)
            Thread.setDefaultUncaughtExceptionHandler { t, e ->
                interposedCalls.incrementAndGet()
                firstInstalled?.uncaughtException(t, e)
            }

            // Re-installing must return false even though CrashHandler is no longer on top.
            assertFalse(CrashHandler.install(tmp, "disnans", "0.2.98", "ui"))

            val ex = IllegalStateException("crash-body-secret")
            Thread.getDefaultUncaughtExceptionHandler()?.uncaughtException(Thread.currentThread(), ex)

            assertEquals(1, interposedCalls.get())
            assertEquals(1, prevCalls.get())
            val logsDir = CrashHandler.logsDirFor(tmp, "disnans")!!
            val saved = File(logsDir, CrashHandler.CRASH_LOG_FILE).readText(Charsets.UTF_8)
            assertEquals(1, saved.split("--- crash ").size - 1)
        } finally {
            CrashHandler.resetForTest()
            Thread.setDefaultUncaughtExceptionHandler(prev)
            tmp.deleteRecursively()
        }
    }

    @Test
    fun crashHandlerStripBodyOmitsMessageAndStack() {
        val tmp = Files.createTempDirectory("diag-crash-strip").toFile()
        val prev = Thread.getDefaultUncaughtExceptionHandler()
        try {
            CrashHandler.resetForTest()
            Thread.setDefaultUncaughtExceptionHandler { _, _ -> }
            assertTrue(CrashHandler.install(tmp, "fixplor", "0.1.77", "ui", stripBody = true))
            val ex = IllegalStateException("/home/user/private-file.txt")
            Thread.getDefaultUncaughtExceptionHandler()?.uncaughtException(Thread.currentThread(), ex)
            val logsDir = CrashHandler.logsDirFor(tmp, "fixplor")!!
            val saved = File(logsDir, CrashHandler.CRASH_LOG_FILE).readText(Charsets.UTF_8)
            assertTrue(saved.contains("exception: IllegalStateException"))
            assertTrue(saved.contains("body: (omitted)"))
            assertFalse(saved.contains("private-file.txt"))
        } finally {
            CrashHandler.resetForTest()
            Thread.setDefaultUncaughtExceptionHandler(prev)
            tmp.deleteRecursively()
        }
    }

    @Test
    fun crashHandlerUpgradesStripBodyFromFalseToTrue() {
        val tmp = Files.createTempDirectory("diag-crash-upgrade").toFile()
        val prev = Thread.getDefaultUncaughtExceptionHandler()
        try {
            CrashHandler.resetForTest()
            Thread.setDefaultUncaughtExceptionHandler { _, _ -> }
            assertTrue(CrashHandler.install(tmp, "fixplor", "0.1.77", "ui", stripBody = false))
            // Second install returns false, but upgrades stripBody to true.
            assertFalse(CrashHandler.install(tmp, "fixplor", "0.1.77", "ui", stripBody = true))
            // A later false must not downgrade stripBody back to false.
            assertFalse(CrashHandler.install(tmp, "fixplor", "0.1.77", "ui", stripBody = false))

            val ex = IllegalStateException("/home/user/later-secret.txt")
            Thread.getDefaultUncaughtExceptionHandler()?.uncaughtException(Thread.currentThread(), ex)
            val logsDir = CrashHandler.logsDirFor(tmp, "fixplor")!!
            val saved = File(logsDir, CrashHandler.CRASH_LOG_FILE).readText(Charsets.UTF_8)
            assertTrue(saved.contains("body: (omitted)"))
            assertFalse(saved.contains("later-secret.txt"))
        } finally {
            CrashHandler.resetForTest()
            Thread.setDefaultUncaughtExceptionHandler(prev)
            tmp.deleteRecursively()
        }
    }

    @Test
    fun nativeLogWritesDeduplicatesAndClears() {
        val tmp = Files.createTempDirectory("diag-native-log").toFile()
        try {
            NativeLog.clear()
            NativeLog.initDir(tmp, processTag = "core", maxBytes = 64 * 1024)
            NativeLog.i("notify", "service started")
            NativeLog.w("notify", "retrying")
            NativeLog.w("notify", "retrying")
            NativeLog.w("notify", "retrying")
            val content = NativeLog.read()
            assertTrue(content.contains("I [notify] [core] service started"))
            assertEquals(1, content.split("retrying").size - 1)

            NativeLog.clear()
            assertEquals("", NativeLog.read())
        } finally {
            NativeLog.clear()
            tmp.deleteRecursively()
        }
    }

    @Test
    fun nativeLogKeepsMultilineStackTrace() {
        val tmp = Files.createTempDirectory("diag-native-stack").toFile()
        try {
            NativeLog.clear()
            NativeLog.initDir(tmp, processTag = "core", maxBytes = 64 * 1024)
            NativeLog.e("hub", "boom", IllegalStateException("bad state"))
            val content = NativeLog.read()
            assertTrue(content.contains("E [hub] [core] boom: IllegalStateException: bad state\n"))
            assertTrue(content.contains("  at "), "expected indented stack trace lines:\n$content")
        } finally {
            NativeLog.clear()
            tmp.deleteRecursively()
        }
    }

    @Test
    fun nativeLogSlidingDedupAndWindowLimitWork() {
        NativeLog.clear()
        try {
            var emitted = 0
            // Simulate repeating the same error every 2 seconds for 10 minutes.
            for (step in 0 until 300) {
                val (ok, _) = NativeLog.checkRateLimit("E|net|reset", step * 2_000L)
                if (ok) emitted++
            }
            assertEquals(1, emitted)

            NativeLog.clear()
            var numbered = 0
            // Simulate 100 distinct numbered lines inside a single 10-second window.
            for (i in 0 until 100) {
                val (ok, _) = NativeLog.checkRateLimit("I|net|retry #$i", 1_000L + i * 10L)
                if (ok) numbered++
            }
            assertEquals(60, numbered)
        } finally {
            NativeLog.clear()
        }
    }

    @Test
    fun diagSectionsCollectsSortedAndIsolatesErrors() {
        val collected = DiagSections.collectEntries(
            mapOf(
                "zebra" to { "last section" },
                "alpha" to { "first section" },
                "empty" to { "   " },
                "broken" to { throw RuntimeException("boom") },
            ),
        )
        assertEquals(listOf("alpha", "broken", "zebra"), collected.map { it.title })
        assertEquals("first section", collected[0].body)
        assertTrue(collected[1].body.contains("read failed: RuntimeException"))
        assertEquals("last section", collected[2].body)
    }

    @Test
    fun diagSectionsTimesOutHungProviderAndContinues() {
        val gate = CountDownLatch(1)
        try {
            val start = System.currentTimeMillis()
            val collected = DiagSections.collectEntries(
                mapOf(
                    "alpha" to { "ok-before" },
                    "hung" to {
                        gate.await()
                        "never"
                    },
                    "zebra" to { "ok-after" },
                ),
                timeoutMs = 150L,
            )
            val elapsed = System.currentTimeMillis() - start
            assertTrue("expected timeout within deadline, took ${elapsed}ms", elapsed < 2_000L)
            assertEquals(listOf("alpha", "hung", "zebra"), collected.map { it.title })
            assertEquals("ok-before", collected[0].body)
            assertEquals("(timeout)", collected[1].body)
            assertEquals("ok-after", collected[2].body)
        } finally {
            gate.countDown()
        }
    }

    @Test
    fun exitReasonsRenderIncludesProcessAndSupportsStrippingDescription() {
        val fmt = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.US).apply {
            timeZone = TimeZone.getTimeZone("UTC")
        }
        val entry = ExitReasons.Entry(
            timeMs = 0L,
            reason = 1,
            description = "core fatal /secret/path",
            importance = 125,
            pssKb = 20480L,
            rssKb = 40960L,
            status = 2,
            processName = "dev.pinohub.app:core",
        )
        val line = ExitReasons.renderEntry(entry, fmt, includeDescription = true)
        assertTrue(line.contains("EXIT_SELF exit_code=2"))
        assertTrue(line.contains("process=dev.pinohub.app:core"))
        assertTrue(line.contains("pss=20MB rss=40MB"))
        assertTrue(line.contains("desc=\"core fatal /secret/path\""))

        val stripped = ExitReasons.renderEntry(entry, fmt, includeDescription = false)
        assertFalse(stripped.contains("secret/path"))
        assertEquals("(none)", ExitReasons.formatEntries(emptyList()))
    }

    @Test
    fun diagShareSanitizesFilenameAndOsLabelFormats() {
        assertEquals("pinohub-log-20261225-090000.txt", DiagShare.sanitizeFilename("../../pinohub-log-20261225-090000.txt"))
        assertEquals("diagnostic-log.txt", DiagShare.sanitizeFilename(".."))
        assertEquals("a_b_c.txt", DiagShare.sanitizeFilename("a b:c.txt"))
        assertEquals("Android 16 (API 36) / Pixel 9", DeviceState.osLabel("16", 36, "Pixel 9"))
        assertEquals("Android 15 (API 35)", DeviceState.osLabel("15", 35, ""))
    }
}
