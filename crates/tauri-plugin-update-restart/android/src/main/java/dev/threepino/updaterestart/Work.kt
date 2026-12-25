package dev.threepino.updaterestart

/** A kind of work that an update would interrupt: the same ids and labels as `WorkKind` of the Rust side. */
enum class WorkKind(val id: String, val label: String) {
    CALL("call", "通話中"),
    SEND("send", "送信中"),
    TRANSFER("transfer", "転送中"),
    FILES("files", "ファイル操作中"),
    DOWNLOAD("download", "ダウンロード中"),
    UNSAVED("unsaved", "未保存の編集あり"),
    DISPLAY("display", "拡張画面の接続中"),
}

/**
 * For the parts of an app that run without its screen (a service): the work that an update would interrupt. The screen
 * and the Rust side register theirs with the Rust plugin, which is not loaded in a process that has no screen yet.
 */
object UpdateRestart {
    internal val work = NativeWork(java.util.UUID.randomUUID().toString())

    /**
     * Registers work until the returned handle is closed. [interrupt] ends it before an update is installed (hanging up
     * a call): it runs on a thread of its own and has 10 seconds.
     */
    @JvmStatic
    fun begin(kind: WorkKind, interrupt: () -> Unit): AutoCloseable = work.begin(kind, interrupt)
}

/** The work of the native parts. [instance] differs between processes and contains no `:` or `/`. */
internal class NativeWork(private val instance: String) {
    private class Active(val kind: WorkKind, val interrupt: () -> Unit)

    private var latest = 0L
    private val active = LinkedHashMap<Long, Active>()

    @Synchronized
    fun begin(kind: WorkKind, interrupt: () -> Unit): AutoCloseable {
        val number = ++latest
        active[number] = Active(kind, interrupt)
        return AutoCloseable { end(number) }
    }

    @Synchronized
    private fun end(number: Long) {
        active.remove(number)
    }

    /** The kinds in progress, and the mark that confirms interrupting them and nothing that starts later. */
    @Synchronized
    fun snapshot(): Pair<Set<WorkKind>, String> = active.values.mapTo(HashSet()) { it.kind } to "$instance:$latest"

    /** Whether [confirmed] (a mark) covers all work in progress. */
    @Synchronized
    fun covers(confirmed: String): Boolean {
        if (active.isEmpty()) return true
        if (confirmed.substringBefore(':') != instance) return false
        val number = confirmed.substringAfter(':', "").toLongOrNull() ?: return false
        return active.keys.all { it <= number }
    }

    @Synchronized
    fun interrupts(): List<() -> Unit> = active.values.map { it.interrupt }
}
