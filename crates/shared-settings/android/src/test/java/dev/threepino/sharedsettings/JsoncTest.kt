package dev.threepino.sharedsettings

import java.math.BigDecimal
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class JsoncTest {
    private fun value(text: String) = Jsonc.parse(text).value

    @Test
    fun readsCommentsAndTrailingCommas() {
        val parsed = Jsonc.parse("// head\n{\n  /* block */ \"a\": true, // line\n  \"b\": [1, 2,],\n  \"c\": {\"d\": null,},\n}\n")
        assertTrue(parsed.hasComments)
        assertEquals(true, parsed.value["a"])
        assertEquals(listOf(BigDecimal(1), BigDecimal(2)), parsed.value["b"])
        assertEquals(mapOf("d" to null), parsed.value["c"])
    }

    @Test
    fun readsEscapes() {
        assertEquals("https://a\n\"b\"\u3042", value("{\"a\": \"https:\\/\\/a\\n\\\"b\\\"\\u3042\"}")["a"])
    }

    @Test
    fun refusesWhatIsNotAnObject() {
        for (text in listOf("", "   ", "[1]", "{\"a\": tru", "{\"a\": 1", "{a: 1}", "{\"a\": 'x'}", "{\"a\": 1} x", "{\"a\": \"x\ny\"}", "{\"a\" 1}", "{\"a\": 1 \"b\": 2}", "/* {}")) {
            assertThrows(text, JsoncException::class.java) { Jsonc.parse(text) }
        }
    }

    @Test
    fun changesOneValueAndKeepsTheRest() {
        val text = "// mine\n{\n  // hidden\n  \"showHidden\": true, // why\n  \"views\": {\n    \"swipe\": \"places\"\n  }\n}\n"
        val out = Jsonc.set(text, listOf("showHidden"), false)
        assertEquals(text.replace("true", "false"), out)
        val nested = Jsonc.set(text, listOf("views", "swipe"), "preview")
        assertEquals(text.replace("\"places\"", "\"preview\""), nested)
    }

    @Test
    fun laysOutANewValueUnderItsKey() {
        val out = Jsonc.set("{\n  \"a\": []\n}\n", listOf("a"), listOf(linkedMapOf("id" to "x")))
        assertEquals("{\n  \"a\": [\n    {\n      \"id\": \"x\"\n    }\n  ]\n}\n", out)
    }

    @Test
    fun addsMembers() {
        assertEquals("{\n  \"a\": 1\n}", Jsonc.set("{}", listOf("a"), BigDecimal(1)))
        assertEquals(
            "{\n  \"a\": 1, // one\n  \"b\": 2\n}\n",
            Jsonc.set("{\n  \"a\": 1 // one\n}\n", listOf("b"), BigDecimal(2)),
        )
        assertEquals(
            "{\n  \"a\": 1,\n  \"b\": 2\n}\n",
            Jsonc.set("{\n  \"a\": 1,\n}\n", listOf("b"), BigDecimal(2)),
        )
        val section = Jsonc.set("{\n  \"a\": 1\n}\n", listOf("s", "n"), "v")
        assertEquals(mapOf("a" to BigDecimal(1), "s" to mapOf("n" to "v")), value(section))
        assertEquals(mapOf("s" to mapOf("n" to "v", "m" to true)), value(Jsonc.set(Jsonc.set("{}", listOf("s", "n"), "v"), listOf("s", "m"), true)))
    }

    @Test
    fun removesMembers() {
        val text = "{\n  \"a\": 1, // one\n  \"b\": 2,\n  \"c\": 3 // three\n}\n"
        assertEquals("{\n  \"b\": 2,\n  \"c\": 3 // three\n}\n", Jsonc.remove(text, listOf("a")))
        assertEquals("{\n  \"a\": 1, // one\n  \"c\": 3 // three\n}\n", Jsonc.remove(text, listOf("b")))
        assertEquals("{\n  \"a\": 1, // one\n  \"b\": 2\n}\n", Jsonc.remove(text, listOf("c")))
        assertEquals(mapOf("a" to BigDecimal(1)), value(Jsonc.remove("{\"a\": 1, \"b\": 2}", listOf("b"))))
        assertEquals(mapOf("b" to BigDecimal(2)), value(Jsonc.remove("{\"a\": 1, \"b\": 2, \"a\": 3}", listOf("a"))))
        assertEquals("{}", Jsonc.remove("{}", listOf("s", "n")))
    }

    @Test
    fun comparesValuesNotTheirText() {
        assertEquals(Jsonc.canonical(value("{\"a\": {\"x\": 1.0, \"y\": 100}}")), Jsonc.canonical(value("{\"a\": {\"y\": 1e2, \"x\": 1}}")))
    }
}
