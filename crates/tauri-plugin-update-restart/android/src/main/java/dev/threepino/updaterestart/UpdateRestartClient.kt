package dev.threepino.updaterestart

import android.content.ContentProviderClient
import android.content.Context
import org.json.JSONException
import org.json.JSONObject
import java.util.concurrent.ExecutionException
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import kotlin.concurrent.thread

/**
 * pinohub's side: asks an app for its work in progress, and to save and interrupt before an update is installed
 * ([UpdateRestartProvider]). Both block: not on the main thread.
 *
 * pinohub's manifest needs `<queries>` for the apps it asks.
 */
object UpdateRestartClient {
    data class Work(val kind: String, val label: String)

    /** [mark] is passed to [prepare] once the user has agreed to interrupt [work]. */
    data class Status(val version: String, val windowVisible: Boolean, val work: List<Work>, val mark: String)

    sealed class Answer {
        /** To `status`. */
        data class Running(val status: Status) : Answer()

        /** To `prepare`: saved and interrupted, the update may be installed. */
        object Ready : Answer()

        /** To `prepare`: work that was not confirmed is in progress. Ask the user, then prepare with `status.mark`. */
        data class Confirm(val status: Status) : Answer()

        /** To `prepare`: another one is running (the app's own update button), so the update is not installed. */
        object Busy : Answer()

        /** The app is not running: there is nothing to save or interrupt, and it was not started. */
        object NotRunning : Answer()

        /** A version of the app without the provider: it is updated as before. */
        object Unsupported : Answer()

        /**
         * No answer in time. To `status`: treated like [Unsupported]. To `prepare`: the app may still be saving, so
         * the update is not installed.
         */
        object NoReply : Answer()

        /**
         * The app answered with an error, ended while it was asked, or could not be reached. To `status`: treated like
         * [Unsupported]. To `prepare`: it did not save, so the update is not installed.
         */
        data class Failed(val message: String) : Answer()
    }

    private const val STATUS_TIMEOUT_MS = 10_000L

    /** Saving and interrupting have 25 seconds at most. */
    private const val PREPARE_TIMEOUT_MS = 30_000L

    /**
     * [running] tells whether the app's process is running (through Shizuku: `pidof <pkg>`), as asking an app that is
     * not running would start it. It is called only for an app that has the provider. When it cannot tell, it should
     * say true: an app taken for stopped is replaced without being asked, in the middle of a call too. The time limit
     * of the answer does not cover it: it needs a short one of its own.
     */
    @JvmStatic
    fun status(context: Context, pkg: String, running: () -> Boolean): Answer =
        ask(context, pkg, running, Contract.STATUS, null, STATUS_TIMEOUT_MS)

    /** As [status]. [confirmed] is the `mark` of the status whose work the user agreed to interrupt. */
    @JvmStatic
    fun prepare(context: Context, pkg: String, confirmed: String?, running: () -> Boolean): Answer =
        ask(context, pkg, running, Contract.PREPARE, confirmed, PREPARE_TIMEOUT_MS)

    private fun ask(
        context: Context,
        pkg: String,
        running: () -> Boolean,
        method: String,
        arg: String?,
        timeoutMs: Long,
    ): Answer {
        val authority = Contract.authority(pkg)
        val owner = context.packageManager.resolveContentProvider(authority, 0)?.packageName
        return ask(pkg, owner, running, timeoutMs) {
            // Unstable: with the stable reference of `ContentResolver.call`, Android ends the caller too when the app's
            // process ends before it has answered
            callProvider(context.contentResolver.acquireUnstableContentProviderClient(authority), method, arg)
        }
    }

    /** [owner] is the package that has the app's authority, or null; [call] asks its provider for the `reply`. */
    internal fun ask(
        pkg: String,
        owner: String?,
        running: () -> Boolean,
        timeoutMs: Long,
        call: () -> String?,
    ): Answer {
        // An authority is first come, first served: it must be the app's own
        if (owner != pkg) return Answer.Unsupported
        if (!running()) return Answer.NotRunning
        return exchange(timeoutMs, call)
    }

    /**
     * The `reply` of the provider behind [client]. Throws when it cannot be reached: it is there, so the app is not one
     * without it.
     */
    internal fun callProvider(client: ContentProviderClient?, method: String, arg: String?): String? {
        checkNotNull(client) { "cannot reach the provider" }
        try {
            return client.call(method, arg, null)?.getString("reply")
        } finally {
            client.close()
        }
    }

    /** Waits for [call] (the `reply` of the provider, or null) up to [timeoutMs], and reads it. */
    internal fun exchange(timeoutMs: Long, call: () -> String?): Answer {
        val task = FutureTask<String?> { call() }
        // A call to a provider cannot be given up: its thread is left behind
        thread(name = "update-restart-ask", isDaemon = true) { task.run() }
        val reply = try {
            task.get(timeoutMs, TimeUnit.MILLISECONDS)
        } catch (e: TimeoutException) {
            return Answer.NoReply
        } catch (e: ExecutionException) {
            return Answer.Failed(e.cause?.message ?: e.toString())
        }
        // Nothing: a version without the method, or the app went away
        return if (reply == null) Answer.Unsupported else parse(reply)
    }

    internal fun parse(reply: String): Answer = try {
        val json = JSONObject(reply)
        when (val result = json.getString("result")) {
            Contract.STATUS -> Answer.Running(statusOf(json.getJSONObject("status")))
            "ready" -> Answer.Ready
            "confirm" -> Answer.Confirm(statusOf(json.getJSONObject("status")))
            "busy" -> Answer.Busy
            // With what could not be saved and why (`detail`), for the asker's log
            "error" -> Answer.Failed(
                listOf(json.optString("message"), json.optString("detail")).filter { it.isNotEmpty() }.joinToString(" / "),
            )
            else -> Answer.Failed("unknown result: $result")
        }
    } catch (e: JSONException) {
        Answer.Failed("cannot read the answer: ${e.message}")
    }

    private fun statusOf(json: JSONObject): Status {
        val work = json.getJSONArray("work")
        return Status(
            version = json.getString("version"),
            windowVisible = json.getBoolean("windowVisible"),
            work = (0 until work.length()).map {
                val entry = work.getJSONObject(it)
                Work(entry.getString("kind"), entry.getString("label"))
            },
            mark = json.getString("mark"),
        )
    }
}
