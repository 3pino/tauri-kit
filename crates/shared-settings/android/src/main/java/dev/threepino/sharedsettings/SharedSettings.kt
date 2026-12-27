package dev.threepino.sharedsettings

import android.os.Build
import android.os.Environment
import java.io.File

/**
 * The app's settings in the shared storage (`.3pino-works/<app>/settings.jsonc`), where a file manager can
 * see and change them. The app's own file stays the one in use: [sync] brings the two to the same settings,
 * item by item against what they last agreed on (`local/shared-state.json` beside the app's file).
 *
 * | | |
 * | --- | --- |
 * | changed in the shared file only | taken into the app's file |
 * | changed in the app's file only | written to the shared file |
 * | changed in both | the app's value; the shared file as it was is kept as `settings.jsonc.conflict-…` |
 * | deleted from the shared file (a key, the file, the folder) | written back |
 * | unreadable shared file, or a value of another type | left as it is |
 * | no record (the first run, a reinstall) | untouched values take the shared file's; changed ones stay |
 *
 * It needs all-files access (Android 11 and later); without it nothing happens and nothing changes.
 */
object SharedSettings {
    private const val ROOT = ".3pino-works"

    /** `/storage/emulated/<user>/.3pino-works/<app>/settings.jsonc` */
    @Suppress("DEPRECATION")
    fun file(app: String): File = File(Environment.getExternalStorageDirectory(), "$ROOT/$app/settings.jsonc")

    /** Android 11 or later, with all-files access and the shared storage there. */
    fun available(): Boolean =
        Build.VERSION.SDK_INT >= 30 &&
            Environment.isExternalStorageManager() &&
            Environment.getExternalStorageState() == Environment.MEDIA_MOUNTED

    /** Syncs [appFile] with the shared file. The caller keeps its own writes of [appFile] out while this runs. */
    @Synchronized
    fun sync(app: String, appFile: File, spec: Spec): Report {
        if (!available()) return Report(Status.UNAVAILABLE)
        val record = File(appFile.parentFile, "local/shared-state.json")
        return try {
            SharedSync(appFile, file(app), record, spec).run()
        } catch (e: Exception) {
            Report(Status.FAILED, error = "${e.javaClass.simpleName}: ${e.message}")
        }
    }
}
