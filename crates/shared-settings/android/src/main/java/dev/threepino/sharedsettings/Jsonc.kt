package dev.threepino.sharedsettings

import java.math.BigDecimal

internal class JsoncException(message: String) : Exception(message)

/** A value and where it is in the text: [start] to [end] (exclusive). */
internal sealed class Node {
    abstract val start: Int
    abstract val end: Int

    class Obj(override val start: Int, override val end: Int, val members: List<Member>) : Node() {
        /** The last member of that name: the one a parser reads. */
        fun member(name: String): Member? = members.lastOrNull { it.name == name }
    }

    class Arr(override val start: Int, override val end: Int, val elements: List<Node>) : Node()

    class Value(override val start: Int, override val end: Int, val value: Any?) : Node()
}

/** A member of an object. [comma] is the position of the comma after it, or -1. */
internal class Member(val name: String, val keyStart: Int, val value: Node, val comma: Int)

internal class Parsed(val root: Node.Obj, val hasComments: Boolean) {
    /** The values: maps (in the text's order), lists, strings, [BigDecimal], booleans and null. */
    val value: Map<String, Any?> by lazy { Jsonc.valueOf(root) }
}

/**
 * JSON with `//` and block comments and trailing commas (the settings files). Parsed with the position of each
 * value, so that one value can be changed and everything else, the comments included, stays.
 */
internal object Jsonc {
    private const val MAX_DEPTH = 64

    /** The top-level object. Anything else, an empty text too, is a [JsoncException] (without the content). */
    fun parse(text: String): Parsed {
        val reader = Reader(text)
        val root = reader.value(0) as? Node.Obj ?: throw JsoncException("not an object")
        reader.skip()
        if (reader.pos < text.length) throw JsoncException("text after the object")
        return Parsed(root, reader.comments)
    }

    fun valueOf(obj: Node.Obj): Map<String, Any?> {
        val out = LinkedHashMap<String, Any?>()
        for (member in obj.members) out[member.name] = any(member.value)
        return out
    }

    private fun any(node: Node): Any? = when (node) {
        is Node.Obj -> valueOf(node)
        is Node.Arr -> node.elements.map(::any)
        is Node.Value -> node.value
    }

    // ---- writing ----

    /** [value] as JSON with two-space indentation; the lines after the first start with [indent]. */
    fun stringify(value: Any?, indent: String = ""): String = buildString { write(this, value, indent) }

    private fun write(out: StringBuilder, value: Any?, indent: String) {
        val inner = "$indent  "
        when (value) {
            null -> out.append("null")
            is Boolean -> out.append(value)
            is Number -> out.append(value)
            is String -> out.append(quote(value))
            is Map<*, *> -> {
                if (value.isEmpty()) {
                    out.append("{}")
                    return
                }
                out.append('{')
                var first = true
                for ((key, each) in value) {
                    if (!first) out.append(',')
                    first = false
                    out.append('\n').append(inner).append(quote(key.toString())).append(": ")
                    write(out, each, inner)
                }
                out.append('\n').append(indent).append('}')
            }
            is List<*> -> {
                if (value.isEmpty()) {
                    out.append("[]")
                    return
                }
                out.append('[')
                value.forEachIndexed { i, each ->
                    if (i > 0) out.append(',')
                    out.append('\n').append(inner)
                    write(out, each, inner)
                }
                out.append('\n').append(indent).append(']')
            }
            else -> throw IllegalArgumentException("not a JSON value: ${value.javaClass.simpleName}")
        }
    }

    fun quote(s: String): String = buildString {
        append('"')
        for (c in s) {
            when (c) {
                '"' -> append("\\\"")
                '\\' -> append("\\\\")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                else -> if (c < ' ') append(String.format("\\u%04x", c.code)) else append(c)
            }
        }
        append('"')
    }

    /** The same text for the same value: object keys sorted, numbers without trailing zeros. */
    fun canonical(value: Any?): String = when (value) {
        null -> "null"
        is Boolean -> value.toString()
        is Number -> BigDecimal(value.toString()).let {
            if (it.signum() == 0) "0" else it.stripTrailingZeros().toString()
        }
        is String -> quote(value)
        is List<*> -> value.joinToString(",", "[", "]") { canonical(it) }
        is Map<*, *> -> value.entries.sortedBy { it.key.toString() }
            .joinToString(",", "{", "}") { quote(it.key.toString()) + ":" + canonical(it.value) }
        else -> throw IllegalArgumentException("not a JSON value: ${value.javaClass.simpleName}")
    }

    // ---- changing ----

    /** [text] with the value at [path] (a name, or a section and a name) set to [value]; the rest stays. */
    fun set(text: String, path: List<String>, value: Any?): String {
        val root = parse(text).root
        if (path.size == 1) return setIn(text, root, path[0], value)
        val section = root.member(path[0]) ?: return insert(text, root, path[0], linkedMapOf(path[1] to value))
        val obj = section.value as? Node.Obj
            ?: return text.replaceRange(section.value.start, section.value.end, stringify(linkedMapOf(path[1] to value), lineIndent(text, section.keyStart)))
        return setIn(text, obj, path[1], value)
    }

    /** [text] without the member at [path]. */
    fun remove(text: String, path: List<String>): String {
        var out = text
        while (true) {
            val root = parse(out).root
            val obj = if (path.size == 1) root else root.member(path[0])?.value as? Node.Obj ?: return out
            val index = obj.members.indexOfLast { it.name == path.last() }
            if (index < 0) return out
            out = removeMember(out, obj, index)
        }
    }

    private fun setIn(text: String, obj: Node.Obj, name: String, value: Any?): String {
        val member = obj.member(name) ?: return insert(text, obj, name, value)
        return text.replaceRange(member.value.start, member.value.end, stringify(value, lineIndent(text, member.keyStart)))
    }

    private fun insert(text: String, obj: Node.Obj, name: String, value: Any?): String {
        val braceIndent = lineIndent(text, obj.start)
        val first = obj.members.firstOrNull()
        val indent = if (first == null || text.substring(obj.start, first.keyStart).indexOf('\n') < 0) {
            "$braceIndent  "
        } else {
            lineIndent(text, first.keyStart)
        }
        val entry = indent + quote(name) + ": " + stringify(value, indent)
        val close = obj.end - 1
        val lineStart = text.lastIndexOf('\n', close - 1) + 1
        var out = if (lineStart > obj.start && text.substring(lineStart, close).isBlank()) {
            text.substring(0, lineStart) + entry + "\n" + text.substring(lineStart)
        } else {
            text.substring(0, close) + "\n" + entry + "\n" + braceIndent + text.substring(close)
        }
        val last = obj.members.lastOrNull()
        if (last != null && last.comma < 0) out = out.substring(0, last.value.end) + "," + out.substring(last.value.end)
        return out
    }

    private fun removeMember(text: String, obj: Node.Obj, index: Int): String {
        val member = obj.members[index]
        val lineStart = text.lastIndexOf('\n', member.keyStart) + 1
        val ownLine = text.substring(lineStart, member.keyStart).isBlank()
        val from = if (ownLine) lineStart else member.keyStart
        var to = if (member.comma >= 0) member.comma + 1 else member.value.end
        val lineEnd = text.indexOf('\n', to).let { if (it < 0) text.length else it }
        val rest = text.substring(to, lineEnd).trim()
        // The rest of its line: nothing, or a comment about this member
        if (ownLine && (rest.isEmpty() || rest.startsWith("//"))) to = if (lineEnd < text.length) lineEnd + 1 else lineEnd
        val out = text.substring(0, from) + text.substring(to)
        // The comma before a removed last member
        val before = if (member.comma < 0 && index > 0) obj.members[index - 1].comma else -1
        return if (before < 0) out else out.substring(0, before) + out.substring(before + 1)
    }

    private fun lineIndent(text: String, at: Int): String {
        val start = text.lastIndexOf('\n', at - 1) + 1
        var end = start
        while (end < text.length && (text[end] == ' ' || text[end] == '\t')) end++
        return text.substring(start, end)
    }

    // ---- reading ----

    private val NUMBER = Regex("-?(0|[1-9][0-9]*)(\\.[0-9]+)?([eE][+-]?[0-9]+)?")

    private class Reader(val text: String) {
        var pos = 0
        var comments = false

        private fun fail(): Nothing = throw JsoncException("syntax error at line ${text.take(pos).count { it == '\n' } + 1}")

        private fun peek(): Char = if (pos < text.length) text[pos] else '\u0000'

        fun skip() {
            while (pos < text.length) {
                val c = text[pos]
                when {
                    c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\uFEFF' -> pos++
                    text.startsWith("//", pos) -> {
                        comments = true
                        val end = text.indexOf('\n', pos)
                        pos = if (end < 0) text.length else end
                    }
                    text.startsWith("/*", pos) -> {
                        comments = true
                        val end = text.indexOf("*/", pos + 2)
                        if (end < 0) fail()
                        pos = end + 2
                    }
                    else -> return
                }
            }
        }

        fun value(depth: Int): Node {
            if (depth > MAX_DEPTH) fail()
            skip()
            return when (peek()) {
                '{' -> obj(depth)
                '[' -> arr(depth)
                '"' -> {
                    val start = pos
                    val s = string()
                    Node.Value(start, pos, s)
                }
                else -> literal()
            }
        }

        private fun obj(depth: Int): Node.Obj {
            val start = pos
            pos++
            val members = ArrayList<Member>()
            while (true) {
                skip()
                if (peek() == '}') break
                if (peek() != '"') fail()
                val keyStart = pos
                val name = string()
                skip()
                if (peek() != ':') fail()
                pos++
                val value = value(depth + 1)
                skip()
                var comma = -1
                if (peek() == ',') {
                    comma = pos
                    pos++
                } else if (peek() != '}') {
                    fail()
                }
                members.add(Member(name, keyStart, value, comma))
            }
            pos++
            return Node.Obj(start, pos, members)
        }

        private fun arr(depth: Int): Node.Arr {
            val start = pos
            pos++
            val elements = ArrayList<Node>()
            while (true) {
                skip()
                if (peek() == ']') break
                elements.add(value(depth + 1))
                skip()
                if (peek() == ',') pos++ else if (peek() != ']') fail()
            }
            pos++
            return Node.Arr(start, pos, elements)
        }

        private fun string(): String {
            pos++
            val out = StringBuilder()
            while (true) {
                if (pos >= text.length) fail()
                val c = text[pos++]
                when {
                    c == '"' -> return out.toString()
                    c == '\\' -> {
                        if (pos >= text.length) fail()
                        when (val e = text[pos++]) {
                            '"', '\\', '/' -> out.append(e)
                            'b' -> out.append('\b')
                            'f' -> out.append('\u000C')
                            'n' -> out.append('\n')
                            'r' -> out.append('\r')
                            't' -> out.append('\t')
                            'u' -> {
                                if (pos + 4 > text.length) fail()
                                val code = text.substring(pos, pos + 4).toIntOrNull(16) ?: fail()
                                out.append(code.toChar())
                                pos += 4
                            }
                            else -> fail()
                        }
                    }
                    c < ' ' && c != '\t' -> fail()
                    else -> out.append(c)
                }
            }
        }

        private fun literal(): Node.Value {
            val start = pos
            for ((word, value) in listOf("true" to true, "false" to false, "null" to null)) {
                if (text.startsWith(word, pos)) {
                    pos += word.length
                    return Node.Value(start, pos, value)
                }
            }
            val match = NUMBER.matchAt(text, pos) ?: fail()
            pos += match.value.length
            val number = match.value.toBigDecimalOrNull() ?: fail()
            return Node.Value(start, pos, number)
        }
    }
}
