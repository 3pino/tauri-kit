package dev.threepino.diag

import android.app.Activity
import android.content.ClipData
import android.content.Intent
import androidx.core.content.FileProvider
import java.io.File

/** Shares a report as a text file. Only the latest export stays in `<cacheDir>/diag-export/`. */
object DiagShare {
    private const val EXPORT_DIR = "diag-export"
    private const val DEFAULT_FILENAME = "diagnostic-log.txt"

    /** Strips directory segments and disallowed characters from an exported filename. */
    fun sanitizeFilename(raw: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\')
            .replace(Regex("[^A-Za-z0-9._-]"), "_")
            .trim('.')
        return if (base.isEmpty() || base == "." || base == "..") DEFAULT_FILENAME else base.take(96)
    }

    fun share(activity: Activity, text: String, filename: String, subject: String) {
        val dir = File(activity.cacheDir, EXPORT_DIR)
        if (dir.exists()) {
            dir.deleteRecursively()
        }
        dir.mkdirs()

        val safeName = sanitizeFilename(filename)
        val file = File(dir, safeName)
        file.writeText(text, Charsets.UTF_8)

        val authority = "${activity.packageName}.diag.fileprovider"
        val uri = FileProvider.getUriForFile(activity, authority, file)
        val send = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_STREAM, uri)
            putExtra(Intent.EXTRA_SUBJECT, subject)
            clipData = ClipData.newRawUri(safeName, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        activity.startActivity(Intent.createChooser(send, subject))
    }
}
