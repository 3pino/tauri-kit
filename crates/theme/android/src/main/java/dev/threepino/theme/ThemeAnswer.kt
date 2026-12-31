package dev.threepino.theme

import org.json.JSONArray
import org.json.JSONObject

/**
 * pinohub's answer about the themes (pinohub: development/link.md) as the screen's `ThemeState` (the crate's
 * `store::ThemeState`). A phone chooses and orders the themes; their files are made and edited on a PC.
 */
internal object ThemeAnswer {
    /** The newest version of the interface this library reads. */
    private const val VERSION = 1

    /** Shown in place of the screen's state: no pinohub, one too old, or one without access to the files. */
    fun unavailable(): JSONObject = state(false, JSONObject(), JSONArray(), JSONArray())

    /**
     * [json] is the `state` of an answer of version [v]; [css] reads one of the themes `applied` (null when it cannot
     * be read).
     */
    fun of(v: Int, json: String?, css: (String) -> String?): JSONObject {
        val said = json?.takeIf { v in 1..VERSION }?.let { runCatching { JSONObject(it) }.getOrNull() }
        if (said == null || !said.optBoolean("available")) return unavailable()
        val names = said.optJSONArray("applied") ?: JSONArray()
        val applied = JSONArray()
        val sheets = JSONArray()
        for (i in 0 until names.length()) {
            val name = names.optString(i)
            val content = css(name) ?: continue
            applied.put(name)
            sheets.put(content)
        }
        val state = state(true, said, applied, sheets)
        return if (applied.length() < names.length()) state.put("error", "テーマを読み込めません") else state
    }

    private fun state(available: Boolean, said: JSONObject, applied: JSONArray, css: JSONArray): JSONObject {
        fun list(key: String) = said.optJSONArray(key) ?: JSONArray()
        return JSONObject()
            .put("available", available)
            .put("editable", false)
            .put("themes", list("themes"))
            .put("missing", list("missing"))
            .put("all", list("all"))
            // null: the same as all apps
            .put("own", said.optJSONArray("own") ?: JSONObject.NULL)
            .put("applied", applied)
            .put("css", css)
            .put("error", if (said.isNull("error")) JSONObject.NULL else said.optString("error"))
    }
}
