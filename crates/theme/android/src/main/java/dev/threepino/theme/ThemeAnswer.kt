package dev.threepino.theme

import org.json.JSONArray
import org.json.JSONObject

/**
 * pinohub's answer about the themes (pinohub: development/link.md) as the screen's `ThemeState` (the crate's
 * `store::ThemeState`). A phone chooses among the themes; their files are made and edited on a PC.
 */
internal object ThemeAnswer {
    /** The newest version of the interface this library reads. */
    private const val VERSION = 1

    /** Shown in place of the section's state: no pinohub, one too old, or one without access to the files. */
    fun unavailable(): JSONObject = state(false, JSONObject(), "")

    /**
     * [json] is the `state` of an answer of version [v]; [css] reads the theme `applied` (null when it cannot be
     * read).
     */
    fun of(v: Int, json: String?, css: (String) -> String?): JSONObject {
        val said = json?.takeIf { v in 1..VERSION }?.let { runCatching { JSONObject(it) }.getOrNull() }
        if (said == null || !said.optBoolean("available")) return unavailable()
        val applied = said.optString("applied")
        if (applied.isEmpty()) return state(true, said, "")
        val content = css(applied)
        return if (content == null) {
            state(true, said, "").put("applied", "").put("error", "テーマを読み込めません")
        } else {
            state(true, said, content)
        }
    }

    private fun state(available: Boolean, said: JSONObject, css: String): JSONObject = JSONObject()
        .put("available", available)
        .put("editable", false)
        .put("all", said.optString("all"))
        // null: the same as all apps
        .put("own", if (said.isNull("own")) JSONObject.NULL else said.optString("own"))
        .put("themes", said.optJSONArray("themes") ?: JSONArray())
        .put("applied", said.optString("applied"))
        .put("css", css)
        .put("error", if (said.isNull("error")) JSONObject.NULL else said.optString("error"))
}
