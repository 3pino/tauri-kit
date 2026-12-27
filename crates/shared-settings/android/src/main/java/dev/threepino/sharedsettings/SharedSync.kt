package dev.threepino.sharedsettings

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

enum class Status {
    /** Both files have the same settings (but for the invalid values) */
    OK,
    /** No all-files access, an older Android, or no shared storage: nothing was done */
    UNAVAILABLE,
    /** The shared file cannot be read: nothing was written */
    BROKEN_SHARED,
    /** The app's file cannot be read: nothing was written */
    BROKEN_APP,
    FAILED,
}

/** What one sync did. [imported] were set in the app's file; [invalid] stay in the shared file, not taken in. */
class Report(
    val status: Status,
    val imported: List<String> = emptyList(),
    val invalid: List<String> = emptyList(),
    val error: String? = null,
) {
    /** The shared file holds something the app cannot take in (a screen says that it cannot be read). */
    val unreadable: Boolean get() = status == Status.BROKEN_SHARED || invalid.isNotEmpty()
}

internal enum class Step { BACKUP, APP, SHARED, RECORD }

/**
 * The three files of one sync. The writes are in an order that leaves nothing lost when the process stops
 * between two of them: the copy of an overwritten shared file, the app's file, the shared file, then the record.
 * Each file is written beside itself and renamed into place.
 */
internal class SharedSync(
    private val appFile: File,
    private val sharedFile: File,
    private val recordFile: File,
    private val spec: Spec,
    private val now: () -> Date = { Date() },
    /** For the tests: called after each write */
    private val after: (Step) -> Unit = {},
) {
    fun run(): Report {
        repeat(ATTEMPTS) { attempt()?.let { return it } }
        return Report(Status.FAILED, error = "the files kept changing")
    }

    /** One pass; null when one of the files changed under it. */
    private fun attempt(): Report? {
        val sharedBytes = read(sharedFile)
        val appBytes = read(appFile)
        val sharedText = sharedBytes?.toString(Charsets.UTF_8)
        val shared = sharedText?.let {
            try {
                Jsonc.parse(it)
            } catch (e: JsoncException) {
                return Report(Status.BROKEN_SHARED, error = e.message)
            }
        }
        val appText = appBytes?.toString(Charsets.UTF_8) ?: spec.defaults
        val app = try {
            Jsonc.parse(appText)
        } catch (e: JsoncException) {
            return Report(Status.BROKEN_APP, error = e.message)
        }
        // Without the app's file, what was agreed before says nothing about it
        val record = if (appBytes == null) emptyMap() else readRecord()
        val merged = Merge.merge(spec, app.value, shared?.value, record, Jsonc.parse(spec.defaults).value)

        var newApp = appText
        for ((path, value) in merged.toApp) newApp = Jsonc.set(newApp, path, value)
        val newShared = if (sharedText == null) {
            fresh(newApp)
        } else {
            val values = Jsonc.parse(newApp).value
            merged.toShared.fold(sharedText) { text, path ->
                val value = Merge.lookup(values, path)
                if (value === Absent || value === NotASection) Jsonc.remove(text, path) else Jsonc.set(text, path, value)
            }
        }

        if (!unchanged(sharedFile, sharedBytes) || !unchanged(appFile, appBytes)) return null
        if (merged.overwrites && sharedBytes != null) {
            backup(sharedBytes)
            after(Step.BACKUP)
        }
        if (merged.toApp.isNotEmpty()) {
            write(appFile, newApp)
            after(Step.APP)
        }
        if (newShared != sharedText) {
            if (!unchanged(sharedFile, sharedBytes)) {
                // What was taken in is agreed: a later change of it in the shared file is taken in too
                val taken = merged.toApp.keys.map { it.joinToString(".") }.toSet()
                writeRecord(record + merged.record.filterKeys { it in taken })
                return null
            }
            write(sharedFile, newShared)
            after(Step.SHARED)
        }
        if (merged.record != record || !recordFile.exists()) {
            writeRecord(merged.record)
            after(Step.RECORD)
        }
        return Report(Status.OK, imported = merged.toApp.keys.map { it.joinToString(".") }, invalid = merged.invalid)
    }

    /**
     * A new shared file: the app's file, its comments too; one written without any (compact or by a JSON
     * library) is laid out again. The excluded keys are left out of the latter.
     */
    private fun fresh(appText: String): String {
        val parsed = Jsonc.parse(appText)
        if (parsed.hasComments) return appText
        return Jsonc.stringify(parsed.value.filterKeys { it !in spec.exclude }) + "\n"
    }

    private fun writeRecord(items: Map<String, String>) =
        write(recordFile, Jsonc.stringify(mapOf("items" to items)) + "\n")

    private fun readRecord(): Map<String, String> {
        val bytes = read(recordFile) ?: return emptyMap()
        val items = try {
            Jsonc.parse(bytes.toString(Charsets.UTF_8)).value["items"] as? Map<*, *>
        } catch (_: JsoncException) {
            null
        }
        return items.orEmpty().entries.mapNotNull { (k, v) -> if (k is String && v is String) k to v else null }.toMap()
    }

    private fun read(file: File): ByteArray? {
        if (!file.exists()) return null
        if (file.length() > MAX_BYTES) throw IOException("${file.name} is too large")
        return file.readBytes()
    }

    private fun unchanged(file: File, bytes: ByteArray?): Boolean {
        val now = read(file)
        return if (bytes == null) now == null else now != null && now.contentEquals(bytes)
    }

    private fun write(file: File, text: String) {
        val dir = file.parentFile ?: throw IOException("no folder for ${file.name}")
        if (!dir.isDirectory && !dir.mkdirs() && !dir.isDirectory) throw IOException("cannot make ${dir.name}")
        val temp = File(dir, ".${file.name.removePrefix(".")}.tmp")
        try {
            FileOutputStream(temp).use {
                it.write(text.toByteArray(Charsets.UTF_8))
                it.fd.sync()
            }
            if (!temp.renameTo(file)) throw IOException("cannot replace ${file.name}")
        } finally {
            if (temp.exists()) temp.delete()
        }
    }

    /** A copy of the shared file as it was, beside it; the newest [BACKUPS] are kept. */
    private fun backup(bytes: ByteArray) {
        val prefix = "${sharedFile.name}.conflict-"
        val stamp = SimpleDateFormat("yyyyMMdd-HHmmss-SSS", Locale.US).format(now())
        val dir = sharedFile.parentFile ?: throw IOException("no folder for ${sharedFile.name}")
        File(dir, prefix + stamp).writeBytes(bytes)
        dir.listFiles { f -> f.name.startsWith(prefix) }
            ?.sortedByDescending { it.name }
            ?.drop(BACKUPS)
            ?.forEach { it.delete() }
    }

    private companion object {
        const val ATTEMPTS = 3
        const val BACKUPS = 3
        const val MAX_BYTES = 4L * 1024 * 1024
    }
}
