package org.example.myproxy

import org.json.JSONArray
import org.json.JSONObject

/** IPC message codes between the UI process and the `:vpn` service process. */
object Control {
    const val MSG_CONNECT = 1
    const val MSG_DISCONNECT = 2
    const val MSG_SWITCH = 3
    const val MSG_UPDATE_SUB = 4
    const val MSG_SET_SCENARIO = 5
    const val MSG_SET_EMULATION = 6
    const val MSG_STATUS = 7
    const val MSG_START_TV_PAIR = 8
    const val MSG_TV_SEND = 9
    const val MSG_SHUTDOWN = 10

    const val KEY_NODE_ID = "node_id"
    const val KEY_URL = "url"
    const val KEY_JSON = "json"
    const val KEY_MODE = "mode"
    const val KEY_UA = "user_agent"
    const val KEY_IP = "ip"
    const val KEY_PORT = "port"
    const val KEY_TOKEN = "token"
    const val KEY_PAYLOAD = "payload"
    const val KEY_DEVICE = "device"
    const val KEY_STATUS = "status"

    /** Builds a `SetAutoSelect` JSON for the native bridge. */
    fun scenarioJson(
        mode: String,
        whitelist: List<String> = emptyList(),
        excludedLocations: List<String> = emptyList(),
        excludedSubstrings: List<String> = emptyList(),
        excludedProtocols: List<String> = emptyList(),
        maxPingMs: Int? = null,
    ): String = JSONObject().apply {
        put("mode", mode)
        put("whitelist", JSONArray(whitelist))
        put("excluded_locations", JSONArray(excludedLocations))
        put("excluded_substrings", JSONArray(excludedSubstrings))
        put("excluded_protocols", JSONArray(excludedProtocols))
        if (maxPingMs != null) put("max_ping_ms", maxPingMs) else put("max_ping_ms", JSONObject.NULL)
    }.toString()

    fun splitList(text: String): List<String> =
        text.split(',', ';', '\n').map { it.trim() }.filter { it.isNotEmpty() }
}
