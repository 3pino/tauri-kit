package dev.threepino.shizuku

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.util.Log
import rikka.shizuku.Shizuku
import rikka.shizuku.ShizukuRemoteProcess
import java.io.OutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Commands with the shell's rights (the same as `adb shell`) through Shizuku, or a compatible server
 * (Shizuku-Next, Shizuku+, Porter's compatibility app): they all answer the Shizuku API under
 * `moe.shizuku.privileged.api`.
 *
 * Shizuku hands its binder to the process that holds `rikka.shizuku.ShizukuProvider` (the library's
 * manifest puts it in the app's main process). An app whose screen runs in another process calls this
 * from the main process.
 */
object ShizukuShell {
    private const val TAG = "shizuku"

    /** One code for the whole app: only this object asks Shizuku for its permission. */
    private const val REQUEST_CODE = 7300

    /** The package that answers the Shizuku API (stock Shizuku and the drop-in forks). */
    const val SHIZUKU_PKG = "moe.shizuku.privileged.api"

    /** Shizuku+ keeps its main app under its own package (with a compatibility app above). */
    const val SHIZUKU_PLUS_PKG = "af.shizuku.plus.api"

    /** How long a permission dialog of Shizuku may stay open in [awaitPermission]. */
    const val PERMISSION_WAIT_SECONDS = 120L

    /** Where warnings go. An app with its own log (pinohub's diagnostics) replaces it. */
    @Volatile
    var warn: (String, Throwable?) -> Unit = { message, t -> Log.w(TAG, message, t) }

    enum class State(val code: String) {
        /** No Shizuku-compatible app is installed. */
        NOT_INSTALLED("not_installed"),

        /** Installed, but the server is not running (it stops on every reboot without root). */
        NOT_RUNNING("not_running"),

        /** Running, but too old for this API. */
        TOO_OLD("too_old"),

        /** Running; this app is not allowed yet (asking shows Shizuku's dialog). */
        NO_PERMISSION("no_permission"),

        /** This app was denied with "don't ask again": allow it in the Shizuku app. */
        DENIED("denied"),
        READY("ready"),
    }

    data class Result(val exitCode: Int, val output: String) {
        val ok get() = exitCode == 0
    }

    fun isInstalled(ctx: Context, pkg: String): Boolean = try {
        ctx.packageManager.getPackageInfo(pkg, 0)
        true
    } catch (_: Throwable) {
        false
    }

    /** The installed Shizuku app (stock or Shizuku+), or null. */
    fun installedManager(ctx: Context): String? =
        listOf(SHIZUKU_PKG, SHIZUKU_PLUS_PKG).firstOrNull { isInstalled(ctx, it) }

    /** Opens the Shizuku app (to start it or allow this app). False when none can be opened. */
    fun openManager(ctx: Context): Boolean {
        val pm = ctx.packageManager
        val intent = listOf(SHIZUKU_PKG, SHIZUKU_PLUS_PKG)
            .firstNotNullOfOrNull { runCatching { pm.getLaunchIntentForPackage(it) }.getOrNull() }
            ?: return false
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return runCatching {
            ctx.startActivity(intent)
            true
        }.getOrDefault(false)
    }

    fun state(ctx: Context): State {
        val running = try {
            Shizuku.pingBinder()
        } catch (_: Throwable) {
            false
        }
        if (!running) return if (installedManager(ctx) == null) State.NOT_INSTALLED else State.NOT_RUNNING
        return try {
            when {
                Shizuku.isPreV11() -> State.TOO_OLD
                Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED -> State.READY
                Shizuku.shouldShowRequestPermissionRationale() -> State.DENIED
                else -> State.NO_PERMISSION
            }
        } catch (_: Throwable) {
            State.NOT_RUNNING
        }
    }

    /** Asks for the permission (Shizuku shows its dialog). `done` gets the new state, on any thread. */
    fun requestPermission(ctx: Context, done: (State) -> Unit) {
        val now = state(ctx)
        if (now != State.NO_PERMISSION) return done(now)
        try {
            lateinit var listener: Shizuku.OnRequestPermissionResultListener
            listener = Shizuku.OnRequestPermissionResultListener { code, _ ->
                if (code != REQUEST_CODE) return@OnRequestPermissionResultListener
                Shizuku.removeRequestPermissionResultListener(listener)
                done(state(ctx))
            }
            Shizuku.addRequestPermissionResultListener(listener)
            Shizuku.requestPermission(REQUEST_CODE)
        } catch (t: Throwable) {
            warn("permission request failed", t)
            done(state(ctx))
        }
    }

    /**
     * Asks for the permission when it is missing and waits for the answer (at most [timeoutSeconds]).
     * Blocks: call off the main thread (Shizuku answers on the main thread).
     */
    fun awaitPermission(ctx: Context, timeoutSeconds: Long = PERMISSION_WAIT_SECONDS): State {
        val now = state(ctx)
        if (now != State.NO_PERMISSION) return now
        val latch = CountDownLatch(1)
        var result = now
        requestPermission(ctx) {
            result = it
            latch.countDown()
        }
        if (!latch.await(timeoutSeconds, TimeUnit.SECONDS)) return state(ctx)
        return result
    }

    /**
     * Runs a command as the shell user and waits for it. Blocks: call off the main thread.
     * [stdin], when given, is written to the process and closed. A failure to start comes back as
     * exit code -1 with the reason as the output.
     */
    fun exec(args: List<String>, timeoutSeconds: Long = 300, stdin: ((OutputStream) -> Unit)? = null): Result {
        val process = try {
            // newProcess is hidden (Shizuku recommends a UserService), but a few short commands are all we need
            val m = Shizuku::class.java.getDeclaredMethod(
                "newProcess", Array<String>::class.java, Array<String>::class.java, String::class.java,
            )
            m.isAccessible = true
            m.invoke(null, args.toTypedArray(), null, null) as ShizukuRemoteProcess
        } catch (t: Throwable) {
            warn("starting ${args.firstOrNull()} failed", t)
            return Result(-1, (t.cause ?: t).message ?: "could not start ${args.firstOrNull()}")
        }
        val output = StringBuilder()
        val reader = Thread {
            runCatching { process.inputStream.bufferedReader().forEachLine { synchronized(output) { output.appendLine(it) } } }
        }.apply { start() }
        val errReader = Thread {
            runCatching { process.errorStream.bufferedReader().forEachLine { synchronized(output) { output.appendLine(it) } } }
        }.apply { start() }
        try {
            if (stdin != null) process.outputStream.use { stdin(it) } else process.outputStream.close()
        } catch (t: Throwable) {
            warn("writing to ${args.firstOrNull()} failed", t)
        }
        // Not Process.waitFor(timeout): it polls exitValue(), which Shizuku answers with an
        // IllegalArgumentException (not IllegalThreadStateException) while the process runs.
        val finished = try {
            process.waitForTimeout(timeoutSeconds, TimeUnit.SECONDS)
        } catch (t: Throwable) {
            warn("waiting for ${args.firstOrNull()} failed", t)
            false
        }
        if (!finished) {
            runCatching { process.destroy() }
            return Result(-1, "timed out")
        }
        reader.join(2000)
        errReader.join(2000)
        return Result(process.exitValue(), synchronized(output) { output.toString().trim() })
    }

    /** Runs a line with `sh -c` (pipes, `;`, redirections). Blocks: call off the main thread. */
    fun sh(command: String, timeoutSeconds: Long = 30): Result {
        if (command.isBlank()) return Result(-1, "empty command")
        return exec(listOf("sh", "-c", command), timeoutSeconds)
    }
}
