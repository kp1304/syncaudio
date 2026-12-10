package app.syncaudio

import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.roundToLong

/**
 * Received audio, placed on the hub's timeline (one slot per 48 kHz frame),
 * and the reader that plays it back exactly on time: speed is nudged by at
 * most ±0.3% to follow small drifts, and it jumps when far off. Same logic
 * as listen.js, so the app lines up with every other output.
 *
 * Thread-safe: packets come in on the socket thread, audio goes out on the
 * audio thread.
 */
class SyncCore(private val ring: Int = Wire.RATE * 8) {
    private val ringL = FloatArray(ring)
    private val ringR = FloatArray(ring)

    /** Highest frame index (hub timeline) received, -1 = none yet. */
    var hi = -1L
        private set
    private var readPos: Double? = null
    private var errAvg = 0.0
    private var gain = 0f

    var underruns = 0
        private set
    var jumps = 0
        private set
    var starved = false
        private set
    /** Smoothed sync error, ms (positive = we are behind). */
    var errMs = 0.0
        private set

    @Synchronized
    fun reset() {
        hi = -1
        readPos = null
        errAvg = 0.0
        starved = false
    }

    /** Store `n` frames whose first one is heard at hub time `hearAtMs`. */
    @Synchronized
    fun put(hearAtMs: Double, left: FloatArray, right: FloatArray, n: Int) {
        val idx0 = (hearAtMs * Wire.FRAMES_PER_MS).roundToLong()
        if (hi >= 0) {
            val gap = idx0 - (hi + 1)
            if (gap in 1 until ring) {
                // Missing audio in between: silence.
                var i = hi + 1
                while (i < idx0) {
                    val at = (i % ring).toInt()
                    ringL[at] = 0f; ringR[at] = 0f
                    i++
                }
            } else if (abs(gap) >= ring) {
                // Timeline jumped (hub restarted): start over.
                hi = -1
                readPos = null
            }
        }
        for (j in 0 until n) {
            val at = (Math.floorMod(idx0 + j, ring.toLong())).toInt()
            ringL[at] = left[j]
            ringR[at] = right[j]
        }
        hi = maxOf(hi, idx0 + n - 1)
    }

    /**
     * Fill `out` (interleaved stereo, `n` frames) with the audio that must be
     * heard starting at hub frame `target`. `volume` is faded in over the block.
     */
    @Synchronized
    fun render(target: Double, out: FloatArray, n: Int, volume: Float) {
        if (hi < 0) {
            out.fill(0f, 0, n * 2)
            return
        }
        val rp = readPos
        if (rp == null || abs(target - rp) > JUMP_MS * Wire.FRAMES_PER_MS) {
            if (rp != null) jumps++
            readPos = target
            errAvg = 0.0
        }
        val err = target - readPos!!
        errAvg += (err - errAvg) * 0.15
        errMs = errAvg / Wire.FRAMES_PER_MS
        val corr = 1 + ((errAvg / Wire.RATE) * 0.5).coerceIn(-0.003, 0.003)

        val g0 = gain
        var bad = false
        var p = readPos!!
        for (j in 0 until n) {
            val i = floor(p).toLong()
            if (i + 1 > hi || i < hi - ring + 2) {
                out[2 * j] = 0f; out[2 * j + 1] = 0f
                bad = true
            } else {
                val f = (p - i).toFloat()
                val a = Math.floorMod(i, ring.toLong()).toInt()
                val b = Math.floorMod(i + 1, ring.toLong()).toInt()
                val g = g0 + (volume - g0) * (j + 1) / n
                out[2 * j] = ((ringL[a] + (ringL[b] - ringL[a]) * f) * g).coerceIn(-1f, 1f)
                out[2 * j + 1] = ((ringR[a] + (ringR[b] - ringR[a]) * f) * g).coerceIn(-1f, 1f)
            }
            p += corr
        }
        readPos = p
        gain = volume
        if (bad && !starved) underruns++
        starved = bad
    }

    companion object {
        /** Jump (audible skip) only when this far off, ms. */
        const val JUMP_MS = 150.0
    }
}
