package dev.threepino.pinohub

import org.json.JSONObject

/**
 * What pinohub and the apps agree on (pinohub: development/link.md). Every answer and broadcast carries the
 * version `v`; pinohub raises it only when an old reader would misread, so an app reads what it knows.
 */
object Contract {
    /** The newest version of the interface this library reads. */
    const val VERSION = 1

    const val PINOHUB_PACKAGE = "dev.pinohub.app"
    const val AUTHORITY = "dev.pinohub.app.link"

    /** The signing certificate of the genuine pinohub (SHA-256, lower-case hex). Anything else is not asked. */
    const val PINOHUB_CERT = "2b0856cd4386f55663dc70990758ed3e7ad82a8e59c2a1ef8b0e48983ce6ca96"

    const val ACTION_PUSH = "dev.pinohub.action.PUSH"
    const val ACTION_SERVER_CHANGED = "dev.pinohub.action.SERVER_CHANGED"

    /** The manifest's `<meta-data>` that names the app's [PinohubHandler]. */
    const val HANDLER_META = "dev.threepino.pinohub.handler"

    /** Whether the signers include the genuine pinohub's. */
    fun isGenuine(certs: List<String>): Boolean = certs.any { it.equals(PINOHUB_CERT, ignoreCase = true) }

    /** pinohub's answer to `up` -> null when sent, else the reason. */
    fun upAnswer(ok: Boolean, reason: String?): String? = if (ok) null else reason?.ifEmpty { null } ?: "refused"

    /** A version this library can read. */
    fun readable(v: Int): Boolean = v in 1..VERSION
}

/** The server pinohub holds (`plugin:pinohub|server`). */
data class Server(
    /** pinohub is installed (the genuine one). */
    val installed: Boolean,
    /** pinohub refused: this app is not one it knows. */
    val denied: Boolean = false,
    val v: Int = 0,
    /** `http://host:8100`; empty when none is set. */
    val url: String = "",
    /** Who we are on the server; empty until connected. */
    val login: String = "",
    /** `connected`, `connecting` or `off`. */
    val state: String = "off",
    val error: String = "",
    /** The installed pinohub's version name; empty when unknown. */
    val version: String = "",
    /** pinohub's tailnet: `off`, `starting`, `login`, `approval`, `running`; empty when it does not say. */
    val tailnet: String = "",
    /** The server's device on the tailnet: `online`, `offline`, `unknown`. */
    val serverPeer: String = "unknown",
    /** What is wrong with the route from this device; empty when nothing is. */
    val problem: String = "",
    /** This device's id in pinohub (as the server knows it); empty from an older pinohub. */
    val deviceId: String = "",
    /** The name this device is shown by (pinohub's: its name on the tailnet); empty from an older pinohub. */
    val deviceName: String = "",
) {
    /** For the Rust side, which judges the phase from it. */
    fun toJson(): JSONObject = JSONObject()
        .put("installed", installed).put("denied", denied).put("v", v)
        .put("url", url).put("login", login).put("state", state).put("error", error)
        .put("version", version).put("tailnet", tailnet).put("serverPeer", serverPeer).put("problem", problem)
        .put("deviceId", deviceId).put("deviceName", deviceName)

    companion object {
        val ABSENT = Server(installed = false)

        /**
         * One row of `content://dev.pinohub.app.link/server` ([column]: the text of a column, null when the
         * row has none). An older pinohub has no `tailnet`, `server_peer`, `problem`, `device_id` or `device_name`.
         */
        fun of(v: Int, version: String, column: (String) -> String?): Server {
            fun str(name: String) = column(name) ?: ""
            return Server(
                installed = true,
                v = v,
                url = str("url"),
                login = str("login"),
                state = str("state").ifEmpty { "off" },
                error = str("error"),
                version = version,
                tailnet = str("tailnet"),
                serverPeer = str("server_peer").ifEmpty { "unknown" },
                problem = str("problem"),
                deviceId = str("device_id"),
                deviceName = str("device_name"),
            )
        }
    }
}

/** A message from the server (`app`, `data`) as pinohub passes it on. */
data class Push(val v: Int, val app: String, val seq: Long, val at: Long, val data: JSONObject) {
    companion object {
        /** From the broadcast's extras; null when the app name is missing or `data` is not JSON. */
        fun of(v: Int, app: String?, seq: Long, at: Long, data: String?): Push? {
            if (app.isNullOrEmpty()) return null
            val json = runCatching { JSONObject(data ?: "{}") }.getOrNull() ?: return null
            return Push(v, app, seq, at, json)
        }
    }
}
