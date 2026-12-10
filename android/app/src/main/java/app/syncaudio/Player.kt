package app.syncaudio

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTimestamp
import android.media.AudioTrack
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import org.json.JSONObject
import java.net.URLEncoder
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

/** What the screen and notification show. */
data class PlayerStatus(
    val state: String,
    val rttMs: Double = 0.0,
    val errMs: Double = 0.0,
    val latencyMs: Double = 0.0,
    val netDelayMs: Double = 0.0,
    val underruns: Int = 0,
    val jumps: Int = 0,
    val codec: String = "",
    /** This phone's volume on the hub (0–1, more with boost) and mute. */
    val volume: Float = 1f,
    val muted: Boolean = false,
)

/**
 * Plays one hub's sound in sync, like the web page's player (listen.js):
 *  1. ping the hub to learn its clock;
 *  2. every packet says at which hub time it must be heard;
 *  3. AudioTrack timestamps say when each frame we write will be heard;
 *  4. SyncCore picks (and gently speeds up / slows down) the audio to match.
 */
class Player(
    private val address: String,
    private val id: String,
    private var name: String,
    private val onStatus: (PlayerStatus) -> Unit,
) {
    private val http = OkHttpClient.Builder().pingInterval(0, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .socketFactory(WifiRoute.factoryFor(address.substringBeforeLast(':')))
        .build()
    private val timers = Executors.newSingleThreadScheduledExecutor()
    private val tasks = ArrayList<ScheduledFuture<*>>()

    private val core = SyncCore()
    private val clock = ClockSync()
    private val kMap = SlowMedian() // local ms at which track frame 0 is heard

    @Volatile private var running = false
    @Volatile private var ws: WebSocket? = null
    @Volatile private var open = false
    @Volatile private var decoder: OpusDecoder? = null
    private var audio: Thread? = null

    // Config from the hub (sent every second).
    @Volatile private var enabled = true
    @Volatile private var volume = 1f
    @Volatile private var muted = false
    @Volatile private var delayMs = 0.0
    @Volatile private var netDelayMs = 0.0

    // Report stats.
    @Volatile private var aheadMs = 0.0 // how far ahead of the speaker we write
    private var minMargin = Double.POSITIVE_INFINITY
    private var late = 0
    private var playStart = 0.0

    private fun nowMs() = System.nanoTime() / 1e6

    fun start() {
        if (running) return
        running = true
        decoder = OpusDecoder.create()
        audio = Thread(::audioLoop, "syncaudio-audio").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }
        connect()
        tasks += timers.scheduleAtFixedRate({ ping() }, 1000, 1000, TimeUnit.MILLISECONDS)
        tasks += timers.scheduleAtFixedRate({ report(true) }, 2000, 2000, TimeUnit.MILLISECONDS)
        tasks += timers.scheduleAtFixedRate({ onStatus(status()) }, 500, 500, TimeUnit.MILLISECONDS)
    }

    fun stop() {
        if (!running) return
        report(false)
        running = false
        tasks.forEach { it.cancel(false) }
        timers.shutdown()
        ws?.close(1000, null)
        ws = null
        audio?.join(1000)
        decoder?.release()
        decoder = null
        http.dispatcher.executorService.shutdown()
        onStatus(PlayerStatus("off"))
    }

    /** Change this phone's volume on the hub (applied here at once). */
    fun setVolume(v: Float, mute: Boolean) {
        volume = v
        muted = mute
        // Ignore the hub's echo of the old value for a moment.
        volumeSetAt = nowMs()
        send(JSONObject().put("type", "volume").put("volume", v.toDouble()).put("muted", mute))
    }

    @Volatile private var volumeSetAt = 0.0

    fun rename(newName: String) {
        name = newName
        send(JSONObject().put("type", "name").put("name", newName))
    }

    private fun connect() {
        if (!running) return
        val codec = if (decoder != null) "opus" else "pcm"
        fun enc(s: String) = URLEncoder.encode(s, "UTF-8")
        val url = "ws://$address/ws/listen?id=${enc(id)}&name=${enc(name)}&codec=$codec"
        ws = http.newWebSocket(Request.Builder().url(url).build(), object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                open = true
                // The hub may have restarted with a new clock: start over.
                clock.reset()
                core.reset()
                playStart = nowMs()
                resetStats()
                for (i in 0 until 8) timers.schedule({ ping() }, i * 150L, TimeUnit.MILLISECONDS)
            }

            override fun onMessage(webSocket: WebSocket, text: String) = onText(text)

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) = onPacket(bytes.toByteArray())

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = retry(webSocket)

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = retry(webSocket)
        })
    }

    private fun retry(s: WebSocket) {
        if (ws !== s) return
        ws = null
        open = false
        if (running) timers.schedule({ connect() }, 1000, TimeUnit.MILLISECONDS)
    }

    private fun send(j: JSONObject) {
        ws?.send(j.toString())
    }

    private fun ping() = send(JSONObject().put("type", "ping").put("t", nowMs()))

    private fun onText(text: String) {
        val m = try { JSONObject(text) } catch (e: Exception) { return }
        when (m.optString("type")) {
            "pong" -> clock.onPong(m.getDouble("t"), m.getDouble("hub"), nowMs())
            "config" -> {
                enabled = m.optBoolean("enabled", true)
                if (nowMs() - volumeSetAt > 1500) {
                    volume = m.optDouble("volume", 1.0).toFloat()
                    muted = m.optBoolean("muted", false)
                }
                delayMs = m.optDouble("delay_ms", 0.0)
                netDelayMs = m.optDouble("net_delay_ms", 0.0)
            }
            // "click" (alignment chirps) isn't supported by the app yet.
        }
    }

    private fun onPacket(bytes: ByteArray) {
        val p = Packet.parse(bytes) ?: return
        when (p) {
            is Packet.Pcm -> core.put(p.hearAtMs, p.left, p.right, p.left.size)
            is Packet.Opus -> {
                val d = decoder ?: return
                val n = p.frames.size * p.samplesPerFrame
                val l = FloatArray(n)
                val r = FloatArray(n)
                d.decode(p.frames, p.samplesPerFrame, l, r)
                core.put(p.hearAtMs, l, r, n)
            }
        }
        // How much time did this packet have to spare?
        val off = clock.offset ?: return
        if (clock.count < 5 || nowMs() - playStart < 3000) return
        val hear = p.hearAtMs - off + delayMs
        val margin = hear - aheadMs - CHUNK * 1000.0 / Wire.RATE - nowMs()
        synchronized(this) {
            minMargin = minOf(minMargin, margin)
            if (margin < 0) late++
        }
    }

    private fun resetStats() = synchronized(this) {
        minMargin = Double.POSITIVE_INFINITY
        late = 0
    }

    private fun report(playing: Boolean) {
        val j = synchronized(this) {
            JSONObject()
                .put("type", "stats")
                .put("min_margin_ms", if (minMargin.isInfinite()) 999.0 else minMargin)
                .put("late", late)
                .put("output_latency_ms", aheadMs)
                .put("rtt_ms", clock.rtt)
                .put("underruns", core.underruns)
                .put("jumps", core.jumps)
                .put("playing", playing && running && enabled)
        }
        send(j)
        resetStats()
    }

    private fun status(): PlayerStatus {
        val state = when {
            !open -> "connecting"
            clock.offset == null -> "syncing"
            !enabled -> "switched off on the hub"
            core.hi < 0 || core.starved -> "waiting for sound"
            else -> "playing"
        }
        return PlayerStatus(
            state, clock.rtt, core.errMs, aheadMs, netDelayMs, core.underruns, core.jumps,
            if (decoder != null) "opus" else "pcm", volume, muted,
        )
    }

    /** Writes audio to the speaker, CHUNK frames at a time, each exactly on time. */
    private fun audioLoop() {
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO)
        val fmt = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_FLOAT)
            .setSampleRate(Wire.RATE)
            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
            .build()
        val min = AudioTrack.getMinBufferSize(Wire.RATE, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_FLOAT)
        // ~100 ms of room: enough to ride out a busy moment, small enough to stay responsive.
        val bytes = maxOf(min, Wire.RATE / 10 * 8)
        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build(),
            )
            .setAudioFormat(fmt)
            .setBufferSizeInBytes(bytes)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()
        val ts = AudioTimestamp()
        val out = FloatArray(CHUNK * 2)
        var written = 0L
        var lastMap = 0.0
        kMap.reset()
        track.play()
        try {
            while (running) {
                val now = nowMs()
                if (now - lastMap > 250) {
                    lastMap = now
                    // When is track frame 0 heard (local ms)? Best from the
                    // hardware timestamp; until there is one, from the play head.
                    val k = if (track.getTimestamp(ts) && ts.framePosition > 0) {
                        ts.nanoTime / 1e6 - ts.framePosition * 1000.0 / Wire.RATE
                    } else {
                        now - track.playbackHeadPosition * 1000.0 / Wire.RATE
                    }
                    kMap.add(k)
                }
                val k = kMap.value
                val off = clock.offset
                if (k != null) aheadMs = k + written * 1000.0 / Wire.RATE - now
                if (k == null || off == null) {
                    out.fill(0f)
                } else {
                    val heardMs = k + written * 1000.0 / Wire.RATE
                    val target = (heardMs + off - delayMs) * Wire.FRAMES_PER_MS
                    val v = if (enabled && !muted) volume.coerceIn(0f, 4f) else 0f
                    core.render(target, out, CHUNK, v)
                }
                var done = 0
                while (done < out.size && running) {
                    val w = track.write(out, done, out.size - done, AudioTrack.WRITE_BLOCKING)
                    if (w < 0) break
                    done += w
                }
                written += CHUNK
            }
        } finally {
            try { track.stop() } catch (_: Exception) {}
            track.release()
        }
    }

    companion object {
        /** Frames per write: 20 ms. */
        const val CHUNK = 960
    }
}
