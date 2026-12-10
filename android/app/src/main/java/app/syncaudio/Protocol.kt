package app.syncaudio

import java.nio.ByteBuffer
import java.nio.ByteOrder

/** The hub's audio stream format (see src/net.rs). */
object Wire {
    const val RATE = 48_000
    const val FRAMES_PER_MS = RATE / 1000.0
}

/** One binary message from the hub's /ws/listen socket. */
sealed class Packet(val hearAtMs: Double) {
    /** [0x01][f64 hear-at][u32 frames][i16 × frames × 2]. */
    class Pcm(hearAtMs: Double, val left: FloatArray, val right: FloatArray) : Packet(hearAtMs)

    /** [0x02][f64 hear-at][u16 count][u16 per-frame][per frame: u16 len, bytes]. */
    class Opus(hearAtMs: Double, val samplesPerFrame: Int, val frames: List<ByteArray>) : Packet(hearAtMs)

    companion object {
        fun parse(bytes: ByteArray): Packet? {
            if (bytes.size < 13) return null
            val b = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            val kind = b.get(0).toInt()
            val hearAt = b.getDouble(1)
            return when (kind) {
                1 -> {
                    val n = b.getInt(9)
                    if (n < 0 || bytes.size < 13 + n.toLong() * 4) return null
                    val l = FloatArray(n)
                    val r = FloatArray(n)
                    for (j in 0 until n) {
                        l[j] = b.getShort(13 + j * 4) / 32768f
                        r[j] = b.getShort(15 + j * 4) / 32768f
                    }
                    Pcm(hearAt, l, r)
                }
                2 -> {
                    val count = b.getShort(9).toInt() and 0xffff
                    val per = b.getShort(11).toInt() and 0xffff
                    val frames = ArrayList<ByteArray>(count)
                    var off = 13
                    for (f in 0 until count) {
                        if (off + 2 > bytes.size) break
                        val len = b.getShort(off).toInt() and 0xffff
                        off += 2
                        if (off + len > bytes.size) break
                        frames.add(bytes.copyOfRange(off, off + len))
                        off += len
                    }
                    Opus(hearAt, per, frames)
                }
                else -> null
            }
        }
    }
}

/**
 * Learns hub time = local ms + offset from ping/pong round trips, keeping the
 * quickest answers (same method as listen.js).
 */
class ClockSync {
    private data class Sample(val rtt: Double, val off: Double)
    private val samples = ArrayDeque<Sample>()

    var offset: Double? = null
        private set
    var rtt = 0.0
        private set
    val count get() = samples.size

    fun reset() {
        samples.clear()
        offset = null
    }

    /** `sentMs` echoed back by the hub, `hubMs` its clock, `nowMs` our clock on arrival. */
    fun onPong(sentMs: Double, hubMs: Double, nowMs: Double) {
        val rt = nowMs - sentMs
        if (rt < 0) return
        samples.addLast(Sample(rt, hubMs - (sentMs + nowMs) / 2))
        if (samples.size > 60) samples.removeFirst()
        val best = samples.sortedBy { it.rtt }.take(5)
        val offs = best.map { it.off }.sorted()
        val est = offs[offs.size / 2]
        val a = if (samples.size < 10) 0.3 else 0.05
        val cur = offset
        offset = if (cur == null) est else cur + (est - cur) * a
        rtt = best[0].rtt
    }
}

/**
 * Follows a noisy reading slowly: the median of the last 40 readings, then
 * a gentle 5% step towards it (how listen.js tracks the speaker timing).
 */
class SlowMedian {
    private val xs = ArrayDeque<Double>()
    var value: Double? = null
        private set

    fun reset() {
        xs.clear()
        value = null
    }

    fun add(x: Double) {
        xs.addLast(x)
        if (xs.size > 40) xs.removeFirst()
        val s = xs.sorted()
        val m = s[s.size / 2]
        val v = value
        value = if (v == null || xs.size < 8) m else v + (m - v) * 0.05
    }
}
