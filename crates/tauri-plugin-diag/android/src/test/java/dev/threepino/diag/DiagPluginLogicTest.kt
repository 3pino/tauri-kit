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
    fun crashHandlerDoubleInstallIsIdempotentAndWritesFile() {
        val tmp = Files.createTempDirectory("diag-crash-test").toFile()
        val prev = Thread.getDefaultUncaughtExceptionHandler()
        try {
            val dummyPrev = Thread.UncaughtExceptionHandler { _, _ -> }
            Thread.setDefaultUncaughtExceptionHandler(dummyPrev)
            assertTrue(CrashHandler.install(tmp, "disnans", "0.2.98", "ui"))
            assertFalse(CrashHandler.install(tmp, "disnans", "0.2.98", "ui"))

            val entry = CrashHandler.formatEntry("2026-12-25T09:00:00.000+09:00", "disnans", "0.2.98", "ui", "main", "java.lang.IllegalStateException: test")
            val logsDir = CrashHandler.logsDirFor(tmp, "disnans")
            assertNotNull(logsDir)
            CrashHandler.appendCrashEntry(logsDir!!, entry)
            val saved = File(logsDir, CrashHandler.CRASH_LOG_FILE).readText(Charsets.UTF_8)
            assertTrue(saved.contains("IllegalStateException: test"))
        } finally {
            Thread.setDefaultUncaughtExceptionHandler(prev)
            tmp.deleteRecursively()
        }
    }

    @Test
    fun exitReasonsRenderIncludesProcessAndExitCode() {
        val fmt = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.US).apply {
            timeZone = TimeZone.getTimeZone("UTC")
        }
        val entry = ExitReasons.Entry(
            timeMs = 0L,
            reason = 1,
            description = "core fatal",
            importance = 125,
            pssKb = 20480L,
            rssKb = 40960L,
            status = 2,
            processName = "dev.pinohub.app:core",
        )
        val line = ExitReasons.renderEntry(entry, fmt)
        assertTrue(line.contains("EXIT_SELF exit_code=2"))
        assertTrue(line.contains("process=dev.pinohub.app:core"))
        assertTrue(line.contains("pss=20MB rss=40MB"))
        assertTrue(line.contains("desc=\"core fatal\""))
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
