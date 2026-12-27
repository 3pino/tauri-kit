package dev.threepino.sharedsettings

import java.security.MessageDigest

/** How an item is put together when there is no record of what was last agreed (the first run, a reinstall). */
enum class Combine { WHOLE, MAP, LIST }

/**
 * One setting kept in both files. [path] is its name, or `section.name` inside an object of settings.
 *
 * [combine] and [identity] only matter when there is no record: a map takes the entries of both files (the
 * shared file's value for the same key), a list takes the shared file's elements and then the app's elements
 * that are not among them (the same element when every key of one of the [identity] sets is equal).
 *
 * A value in the shared file of another JSON type than the app's is not taken in; [nullable] allows `null`,
 * and [valid] checks the rest.
 */
class Item(
    val path: String,
    val combine: Combine = Combine.WHOLE,
    val identity: List<List<String>> = listOf(listOf("id")),
    val nullable: Boolean = false,
    val valid: (Any?) -> Boolean = { true },
)

/**
 * The app's settings.
 *
 * @param items the settings the app knows. The keys of the app's file are synced too; a key that only the
 *   shared file has stays there and is not taken in.
 * @param defaults the app's file (JSON) as it is before anything is changed.
 * @param exclude keys of the app's file that are not shared (`version` and `schemaVersion` never are taken in).
 */
class Spec(val items: List<Item>, val defaults: String, val exclude: Set<String> = emptySet())

/** No value at a path. */
internal object Absent

/** A section that is not an object. */
internal object NotASection

internal class Merged(
    /** Values to set in the app's file */
    val toApp: Map<List<String>, Any?>,
    /** Paths whose value in the shared file becomes the app file's (after [toApp]); removed when it has none */
    val toShared: List<List<String>>,
    /** What both files now agree on: path to digest */
    val record: Map<String, String>,
    /** A value the shared file has and the app's file does not take is written over */
    val overwrites: Boolean,
    /** Values of the shared file that cannot be taken in */
    val invalid: List<String>,
)

internal object Merge {
    private val VERSIONS = setOf("version", "schemaVersion")

    /**
     * Item by item, against what was agreed before ([record]; empty when there is none). [shared] is null when
     * there is no shared file.
     */
    fun merge(
        spec: Spec,
        app: Map<String, Any?>,
        shared: Map<String, Any?>?,
        record: Map<String, String>,
        defaults: Map<String, Any?>,
    ): Merged {
        val known = spec.items.associateBy { it.path }
        val sections = spec.items.mapNotNull { if ('.' in it.path) it.path.substringBefore('.') else null }.toSet()
        fun keys(doc: Map<String, Any?>): List<String> = doc.entries.flatMap { (key, value) ->
            when {
                key !in sections -> listOf(key)
                value is Map<*, *> -> value.keys.map { "$key.$it" }
                else -> emptyList()
            }
        }

        val paths = LinkedHashSet(spec.items.map { it.path } + keys(app) + keys(defaults) + record.keys)
        paths.removeAll { path ->
            val top = path.substringBefore('.')
            path in spec.exclude || top in spec.exclude || path in VERSIONS
        }

        val toApp = LinkedHashMap<List<String>, Any?>()
        val toShared = ArrayList<List<String>>()
        val next = LinkedHashMap<String, String>()
        var overwrites = false
        val invalid = ArrayList<String>()

        for (path in paths) {
            val at = split(path, sections)
            val item = known[path] ?: Item(path)
            // A JSON null is a value: only a section that is not an object counts as no value
            val a = lookup(app, at).let { if (it === NotASection) Absent else it }
            val s = if (shared == null) Absent else lookup(shared, at)
            val before = record[path]
            val default = lookup(defaults, at).let { if (it === NotASection) Absent else it }

            fun take(value: Any?) {
                toApp[at] = value
                next[path] = digest(value)
            }

            fun give() {
                toShared.add(at)
                next[path] = digest(a)
            }

            val usable = s === Absent ||
                (s !== NotASection && compatible(if (a !== Absent) a else default, s, item.nullable) && item.valid(s))
            if (!usable) {
                invalid.add(path)
                if (before != null) next[path] = before
                continue
            }
            if (digest(a) == digest(s)) {
                next[path] = digest(a)
                continue
            }
            if (before == null) {
                val untouched = a === Absent || (default !== Absent && digest(a) == digest(default))
                when {
                    s === Absent -> give()
                    untouched -> take(s)
                    item.combine != Combine.WHOLE -> {
                        val both = combine(item, s, a)
                        if (digest(both) != digest(a)) toApp[at] = both
                        if (digest(both) != digest(s)) {
                            toShared.add(at)
                            overwrites = true
                        }
                        next[path] = digest(both)
                    }
                    else -> {
                        give()
                        overwrites = true
                    }
                }
            } else {
                val appChanged = digest(a) != before
                val sharedChanged = digest(s) != before
                if (sharedChanged && !appChanged) {
                    // Deleted in the shared file: it is written back
                    if (s === Absent) give() else take(s)
                } else {
                    give()
                    if (sharedChanged && s !== Absent) overwrites = true
                }
            }
        }
        // No record of a value that neither has: a key removed by the app is not taken back from the shared file
        next.values.removeAll { it == digest(Absent) }
        return Merged(toApp, toShared, next, overwrites, invalid)
    }

    private fun split(path: String, sections: Set<String>): List<String> {
        val top = path.substringBefore('.')
        return if ('.' in path && top in sections) listOf(top, path.substringAfter('.')) else listOf(path)
    }

    fun lookup(doc: Map<String, Any?>, path: List<String>): Any? {
        if (!doc.containsKey(path[0])) return Absent
        if (path.size == 1) return doc[path[0]]
        val section = doc[path[0]] as? Map<*, *> ?: return NotASection
        return if (section.containsKey(path[1])) section[path[1]] else Absent
    }

    private fun kind(value: Any?): String = when (value) {
        null -> "null"
        is Boolean -> "boolean"
        is Number -> "number"
        is String -> "string"
        is List<*> -> "list"
        is Map<*, *> -> "map"
        else -> "other"
    }

    private fun compatible(reference: Any?, value: Any?, nullable: Boolean): Boolean {
        if (value == null) return nullable || reference == null || reference === Absent
        if (reference === Absent || reference == null) return true
        if (kind(reference) != kind(value)) return false
        if (reference is List<*> && value is List<*>) {
            if (reference.isEmpty()) return true
            val element = kind(reference[0])
            return value.all { kind(it) == element }
        }
        return true
    }

    private fun combine(item: Item, shared: Any?, app: Any?): Any? = when {
        item.combine == Combine.MAP && shared is Map<*, *> && app is Map<*, *> -> {
            val out = LinkedHashMap<Any?, Any?>(shared)
            for ((key, value) in app) if (!out.containsKey(key)) out[key] = value
            out
        }
        item.combine == Combine.LIST && shared is List<*> && app is List<*> ->
            shared + app.filter { mine -> shared.none { same(item.identity, mine, it) } }
        else -> app
    }

    private fun same(identity: List<List<String>>, x: Any?, y: Any?): Boolean {
        if (Jsonc.canonical(x) == Jsonc.canonical(y)) return true
        if (x !is Map<*, *> || y !is Map<*, *>) return false
        return identity.any { keys ->
            keys.all { x.containsKey(it) && y.containsKey(it) && Jsonc.canonical(x[it]) == Jsonc.canonical(y[it]) }
        }
    }

    fun digest(value: Any?): String {
        if (value === Absent) return "-"
        return MessageDigest.getInstance("SHA-256").digest(Jsonc.canonical(value).toByteArray())
            .joinToString("") { "%02x".format(it) }
    }
}
