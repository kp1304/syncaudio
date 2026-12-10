package app.syncaudio

import android.media.MediaCodec
import android.media.MediaFormat
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Decodes the hub's Opus frames with Android's own decoder (every Android
 * since 5.0 has one). Pre-skip is 0: the hub already stamps packets for the
 * encoder's delay, exactly like the browser decoder, so nothing is trimmed.
 */
class OpusDecoder private constructor(private val codec: MediaCodec) {
    private val info = MediaCodec.BufferInfo()
    private var ptsUs = 0L

    /**
     * Decode one packet's frames into `left`/`right` (size count × per).
     * Returns the frames written; failed frames are left silent so the
     * timeline stays even.
     */
    fun decode(frames: List<ByteArray>, per: Int, left: FloatArray, right: FloatArray): Int {
        val total = frames.size * per
        for (f in frames) {
            val i = codec.dequeueInputBuffer(20_000)
            if (i < 0) continue
            val buf = codec.getInputBuffer(i)!!
            buf.clear()
            buf.put(f)
            codec.queueInputBuffer(i, 0, f.size, ptsUs, 0)
            ptsUs += per * 1_000_000L / Wire.RATE
        }
        var got = 0
        var waits = 0
        while (got < total && waits < 6) {
            val o = codec.dequeueOutputBuffer(info, 5_000)
            when {
                o >= 0 -> {
                    val out = codec.getOutputBuffer(o)!!.order(ByteOrder.LITTLE_ENDIAN)
                    out.position(info.offset)
                    out.limit(info.offset + info.size)
                    val s = out.asShortBuffer()
                    val n = minOf(s.remaining() / 2, total - got)
                    for (j in 0 until n) {
                        left[got + j] = s.get(2 * j) / 32768f
                        right[got + j] = s.get(2 * j + 1) / 32768f
                    }
                    got += n
                    codec.releaseOutputBuffer(o, false)
                }
                o == MediaCodec.INFO_TRY_AGAIN_LATER -> waits++
                else -> {} // format / buffers changed
            }
        }
        for (j in got until total) { left[j] = 0f; right[j] = 0f }
        return total
    }

    fun release() {
        try { codec.stop() } catch (_: Exception) {}
        try { codec.release() } catch (_: Exception) {}
    }

    companion object {
        /** null if this phone can't decode Opus (then the hub sends plain audio). */
        fun create(): OpusDecoder? = try {
            val fmt = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_OPUS, Wire.RATE, 2)
            fmt.setByteBuffer("csd-0", ByteBuffer.wrap(opusHead()))
            fmt.setByteBuffer("csd-1", longLe(0))            // codec delay, ns
            fmt.setByteBuffer("csd-2", longLe(80_000_000))   // seek pre-roll, ns
            val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_OPUS)
            c.configure(fmt, null, null, 0)
            c.start()
            OpusDecoder(c)
        } catch (e: Exception) {
            null
        }

        /** The 19-byte Opus ID header: stereo, 48 kHz, no pre-skip. */
        fun opusHead(): ByteArray {
            val b = ByteBuffer.allocate(19).order(ByteOrder.LITTLE_ENDIAN)
            b.put("OpusHead".toByteArray(Charsets.US_ASCII))
            b.put(1)              // version
            b.put(2)              // channels
            b.putShort(0)         // pre-skip
            b.putInt(Wire.RATE)   // input rate
            b.putShort(0)         // gain
            b.put(0)              // mapping family
            return b.array()
        }

        private fun longLe(v: Long): ByteBuffer =
            ByteBuffer.allocate(8).order(ByteOrder.nativeOrder()).putLong(v).also { it.flip() }
    }
}
