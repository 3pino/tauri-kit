package dev.threepino.theme

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ThemeAnswerTest {
    private val said = """{"available":true,"all":"さくら","own":null,"themes":["さくら"],"applied":"さくら","error":null}"""

    @Test
    fun theChosenThemeComesWithItsCss() {
        val state = ThemeAnswer.of(1, said) { name -> ":root{} /* $name */" }
        assertTrue(state.getBoolean("available"))
        assertFalse(state.getBoolean("editable"))
        assertEquals("さくら", state.getString("all"))
        assertTrue(state.isNull("own"))
        assertEquals(1, state.getJSONArray("themes").length())
        assertEquals(":root{} /* さくら */", state.getString("css"))
        assertTrue(state.isNull("error"))
    }

    @Test
    fun theStandardLookOfThisAppHasNoCss() {
        val own = """{"available":true,"all":"さくら","own":"","themes":["さくら"],"applied":""}"""
        val state = ThemeAnswer.of(1, own) { error("not read") }
        assertEquals("", state.getString("own"))
        assertEquals("", state.getString("css"))
        assertTrue(state.isNull("error"))
    }

    @Test
    fun aFileThatCannotBeReadIsSaid() {
        val state = ThemeAnswer.of(1, said) { null }
        assertEquals("", state.getString("applied"))
        assertEquals("テーマを読み込めません", state.getString("error"))
    }

    @Test
    fun nothingIsShownForAnUnreadableAnswer() {
        for (state in listOf(
            ThemeAnswer.of(2, said) { "" },
            ThemeAnswer.of(1, null) { "" },
            ThemeAnswer.of(1, "not json") { "" },
            ThemeAnswer.of(1, JSONObject().put("available", false).toString()) { "" },
        )) {
            assertFalse(state.getBoolean("available"))
            assertEquals("", state.getString("css"))
        }
    }
}
