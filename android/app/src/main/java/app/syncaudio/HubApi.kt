package app.syncaudio

import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.util.concurrent.TimeUnit

/** What the host's player is playing (from /api/media). */
data class NowPlaying(
    val known: Boolean = false,
    val title: String = "",
    val artist: String = "",
    val app: String = "",
    val playing: Boolean = false,
    val canNext: Boolean = false,
    val canPrevious: Boolean = false,
) {
    companion object {
        /** The app Windows considers current (listed first). */
        fun parse(json: String): NowPlaying {
            val apps = JSONObject(json).optJSONArray("apps") ?: return NowPlaying()
            if (apps.length() == 0) return NowPlaying()
            val a = apps.getJSONObject(0)
            return NowPlaying(
                true, a.optString("title"), a.optString("artist"), a.optString("app"),
                a.optBoolean("playing"), a.optBoolean("can_next"), a.optBoolean("can_previous"),
            )
        }
    }
}

/** Whether this phone may press play/pause etc. on the host (/api/control). */
data class ControlState(val canControl: Boolean = false, val standing: String = "", val mode: String = "") {
    /** The host uses "Approved devices" and hasn't been asked by this phone yet. */
    val canAsk get() = !canControl && (standing == "can_ask" || standing == "denied")
    val waiting get() = standing == "waiting"

    companion object {
        fun parse(json: String): ControlState {
            val j = JSONObject(json)
            return ControlState(j.optBoolean("can_control"), j.optString("standing"), j.optString("mode"))
        }
    }
}

/**
 * The hub's web API, as the phone's own device (its key is like the web
 * page's: the host approves it once in Remote control).
 */
class HubApi(private val address: String, private val key: String, private val name: () -> String) {
    private val http = OkHttpClient.Builder()
        .connectTimeout(3, TimeUnit.SECONDS)
        .readTimeout(5, TimeUnit.SECONDS)
        .socketFactory(WifiRoute.factoryFor(address.substringBeforeLast(':')))
        .build()

    private fun get(path: String): String? = try {
        http.newCall(Request.Builder().url("http://$address$path").header("X-SyncAudio-Key", key).build())
            .execute().use { if (it.isSuccessful) it.body!!.string() else null }
    } catch (e: Exception) { null }

    private fun post(path: String, body: JSONObject): String? = try {
        val req = Request.Builder().url("http://$address$path").header("X-SyncAudio-Key", key)
            .post(body.toString().toRequestBody("application/json".toMediaType())).build()
        http.newCall(req).execute().use { if (it.isSuccessful) it.body!!.string() else null }
    } catch (e: Exception) { null }

    private fun q(s: String) = java.net.URLEncoder.encode(s, "UTF-8")

    fun control(): ControlState? = get("/api/control?name=${q(name())}")?.let(ControlState::parse)
    fun askControl(): ControlState? = post("/api/control/request", JSONObject().put("name", name()))?.let(ControlState::parse)
    fun media(): NowPlaying? = get("/api/media")?.let(NowPlaying::parse)

    /** "play_pause", "play", "pause", "next" or "previous". */
    fun media(action: String): NowPlaying? = post("/api/media", JSONObject().put("action", action))?.let(NowPlaying::parse)
}
