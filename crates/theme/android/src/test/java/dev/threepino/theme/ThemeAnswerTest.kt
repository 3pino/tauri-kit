package dev.threepino.theme

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ThemeAnswerTest {
    private val said = """{"available":true,"themes":["明朝体","さくら"],"missing":[],"all":["明朝体","さくら"],
        "own":null,"applied":["明朝体","さくら"],"error":null}"""

    @Test
    fun theChosenThemesComeWithTheirCssInOrder() {
        val state = ThemeAnswer.of(1, said) { name -> ":root{} /* $name */" }
        assertTrue(state.getBoolean("available"))
        assertFalse(state.getBoolean("editable"))
        assertEquals(2, state.getJSONArray("all").length())
        assertTrue(state.isNull("own"))
        assertEquals(":root{} /* 明朝体 */", state.getJSONArray("css").getString(0))
        assertEquals(":root{} /* さくら */", state.getJSONArray("css").getString(1))
        assertTrue(state.isNull("error"))
    }

    @Test
    fun noThemeOfThisAppHasNoCss() {
        val own = """{"available":true,"themes":["さくら"],"all":["さくら"],"own":[],"applied":[]}"""
        val state = ThemeAnswer.of(1, own) { error("not read") }
        assertEquals(0, state.getJSONArray("own").length())
        assertEquals(0, state.getJSONArray("css").length())
        assertTrue(state.isNull("error"))
    }

    @Test
    fun aFileThatCannotBeReadIsSaidAndTheOthersApply() {
        val state = ThemeAnswer.of(1, said) { name -> if (name == "さくら") "a{}" else null }
        assertEquals("さくら", state.getJSONArray("applied").getString(0))
        assertEquals(1, state.getJSONArray("css").length())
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
            assertEquals(0, state.getJSONArray("css").length())
        }
    }
}
