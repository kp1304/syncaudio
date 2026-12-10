package app.syncaudio

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.abs

class PacketTest {
    /** Same layout as net::encode in the hub. */
    private fun pcm(hearAt: Double, samples: List<Short>): ByteArray {
        val b = ByteBuffer.allocate(13 + samples.size * 2).order(ByteOrder.LITTLE_ENDIAN)
        b.put(1).putDouble(hearAt).putInt(samples.size / 2)
        samples.forEach { b.putShort(it) }
        return b.array()
    }

    /** Same layout as net::encode_opus in the hub. */
    private fun opus(hearAt: Double, frames: List<ByteArray>): ByteArray {
        val b = ByteBuffer.allocate(13 + frames.sumOf { it.size + 2 }).order(ByteOrder.LITTLE_ENDIAN)
        b.put(2).putDouble(hearAt).putShort(frames.size.toShort()).putShort(480)
        frames.forEach { b.putShort(it.size.toShort()).put(it) }
        return b.array()
    }

    @Test
    fun parsesPlainAudio() {
        val p = Packet.parse(pcm(1234.5, listOf(16384, -16384, 0, 32767))) as Packet.Pcm
        assertEquals(1234.5, p.hearAtMs, 0.0)
        assertEquals(2, p.left.size)
        assertEquals(0.5f, p.left[0], 1e-6f)
        assertEquals(-0.5f, p.right[0], 1e-6f)
        assertEquals(32767 / 32768f, p.right[1], 1e-6f)
    }

    @Test
    fun parsesOpusFrames() {
        val p = Packet.parse(opus(99.0, listOf(byteArrayOf(1, 2, 3), byteArrayOf(4)))) as Packet.Opus
        assertEquals(99.0, p.hearAtMs, 0.0)
        assertEquals(480, p.samplesPerFrame)
        assertEquals(2, p.frames.size)
        assertEquals(listOf<Byte>(1, 2, 3), p.frames[0].toList())
        assertEquals(listOf<Byte>(4), p.frames[1].toList())
    }

    @Test
    fun rejectsShortOrTruncated() {
        assertNull(Packet.parse(ByteArray(5)))
        val whole = pcm(0.0, listOf(1, 2, 3, 4))
        assertNull(Packet.parse(whole.copyOf(whole.size - 1)))
        // A truncated Opus message keeps the frames that are complete.
        val o = opus(0.0, listOf(byteArrayOf(1, 2), byteArrayOf(3, 4, 5)))
        assertEquals(1, (Packet.parse(o.copyOf(o.size - 1)) as Packet.Opus).frames.size)
        assertNull(Packet.parse(ByteArray(13).also { it[0] = 9 }))
    }

    @Test
    fun opusHeaderIsStereoWithoutPreSkip() {
        val h = OpusDecoder.opusHead()
        assertEquals(19, h.size)
        assertEquals("OpusHead", String(h, 0, 8, Charsets.US_ASCII))
        assertEquals(2, h[9].toInt())
        assertEquals(0, h[10].toInt())
        assertEquals(0, h[11].toInt())
        assertEquals(48000, ByteBuffer.wrap(h, 12, 4).order(ByteOrder.LITTLE_ENDIAN).int)
    }
}

class ClockSyncTest {
    @Test
    fun learnsOffsetFromQuickestRoundTrips() {
        val c = ClockSync()
        assertNull(c.offset)
        val trueOffset = 5000.0
        var t = 0.0
        // Mostly symmetric 4 ms trips, some slow asymmetric ones that would mislead.
        repeat(30) { i ->
            val slow = i % 3 == 0
            val up = if (slow) 40.0 else 2.0
            val down = if (slow) 5.0 else 2.0
            val hub = t + up + trueOffset
            c.onPong(t, hub, t + up + down)
            t += 100
        }
        // Early misleading answers fade out slowly by design (steady clock).
        assertEquals(trueOffset, c.offset!!, 1.0)
        assertEquals(4.0, c.rtt, 1e-9)
    }

    @Test
    fun resetForgetsTheClock() {
        val c = ClockSync()
        c.onPong(0.0, 100.0, 2.0)
        c.reset()
        assertNull(c.offset)
        assertEquals(0, c.count)
    }

    @Test
    fun slowMedianIgnoresSpikes() {
        val m = SlowMedian()
        repeat(20) { m.add(if (it % 5 == 0) 500.0 else 10.0) }
        assertEquals(10.0, m.value!!, 1e-9)
    }
}

class SyncCoreTest {
    private fun ramp(n: Int, start: Int) = FloatArray(n) { (start + it) / 100_000f }

    @Test
    fun playsExactlyTheTargetedFrames() {
        val core = SyncCore()
        // 100 ms of audio heard from hub time 1000 ms (frame 48000).
        core.put(1000.0, ramp(4800, 0), ramp(4800, 0), 4800)
        val out = FloatArray(960 * 2)
        core.render(48_000.0 + 100, out, 960, 1f)
        // Volume fades in over the first block; check the end of it.
        assertEquals((100 + 959) / 100_000f, out[2 * 959], 1e-6f)
        core.render(48_000.0 + 100 + 960, out, 960, 1f)
        assertEquals((100 + 960) / 100_000f, out[0], 1e-6f)
        assertEquals(0, core.jumps)
        assertEquals(0, core.underruns)
    }

    @Test
    fun jumpsWhenFarOffAndNudgesWhenClose() {
        val core = SyncCore()
        core.put(1000.0, ramp(48_000, 0), ramp(48_000, 0), 48_000)
        val out = FloatArray(960 * 2)
        core.render(48_000.0, out, 960, 1f)
        // 2 ms behind: no jump, just a speed nudge.
        core.render(48_000.0 + 960 + 96, out, 960, 1f)
        assertEquals(0, core.jumps)
        assertTrue(core.errMs > 0)
        // 300 ms off: jump.
        core.render(48_000.0 + 1920 + 14_400, out, 960, 1f)
        assertEquals(1, core.jumps)
        assertEquals((1920 + 14_400) / 100_000f, out[0], 1e-6f)
    }

    @Test
    fun countsDropoutsWhenAudioRunsOut() {
        val core = SyncCore()
        core.put(1000.0, ramp(960, 0), ramp(960, 0), 960)
        val out = FloatArray(960 * 2)
        core.render(48_000.0 + 500, out, 960, 1f)
        assertTrue(core.starved)
        assertEquals(1, core.underruns)
        assertEquals(0f, out[2 * 959], 0f)
        core.render(48_000.0 + 1460, out, 960, 1f)
        assertEquals(1, core.underruns) // still the same dropout
    }

    @Test
    fun fillsGapsWithSilenceAndRestartsOnTimelineJump() {
        val core = SyncCore()
        core.put(1000.0, FloatArray(480) { 1f }, FloatArray(480) { 1f }, 480)
        // Next packet 10 ms later than expected: the hole stays silent.
        core.put(1020.0, FloatArray(480) { 1f }, FloatArray(480) { 1f }, 480)
        val out = FloatArray(480 * 2)
        core.render(48_000.0 + 480, out, 480, 1f)
        assertTrue(out.all { abs(it) < 1e-6f })
        // Hub restarted: its clock is somewhere else entirely.
        core.put(9_000_000.0, FloatArray(480), FloatArray(480), 480)
        assertEquals((9_000_000.0 * 48).toLong() + 479, core.hi)
    }

    @Test
    fun mutedMeansSilent() {
        val core = SyncCore()
        core.put(0.0, FloatArray(4800) { 0.5f }, FloatArray(4800) { 0.5f }, 4800)
        val out = FloatArray(960 * 2)
        core.render(0.0, out, 960, 0f)
        core.render(960.0, out, 960, 0f)
        assertTrue(out.all { it == 0f })
    }
}

class DiscoveryTest {
    @Test
    fun scansTheWholeSlash24ExceptItself() {
        val c = Discovery.candidates("192.168.68.115", 24)
        assertEquals(253, c.size)
        assertEquals("192.168.68.1", c.first())
        assertEquals("192.168.68.254", c.last())
        assertTrue("192.168.68.115" !in c)
    }

    @Test
    fun bigNetworksAreLimitedToTheOwnSlash24() {
        val c = Discovery.candidates("10.1.2.3", 16)
        assertEquals(253, c.size)
        assertTrue(c.all { it.startsWith("10.1.2.") })
        assertEquals(1, Discovery.candidates("10.0.0.5", 30).size)
    }

    @Test
    fun knowsWhichAddressesShareASubnet() {
        fun ip(s: String) = s.split(".").map { it.toInt().toByte() }.toByteArray()
        assertTrue(Discovery.sameSubnet(ip("192.168.68.125"), ip("192.168.68.115"), 24))
        assertTrue(!Discovery.sameSubnet(ip("192.168.68.125"), ip("10.94.45.8"), 24))
        assertTrue(Discovery.sameSubnet(ip("10.94.45.25"), ip("10.94.40.1"), 20))
        assertTrue(!Discovery.sameSubnet(ip("10.94.45.25"), ip("10.94.60.1"), 20))
        assertTrue(!Discovery.sameSubnet(ip("10.0.0.1"), ByteArray(16), 8))
    }

    @Test
    fun normalizesTypedAddresses() {
        assertEquals("192.168.1.5:8787", Discovery.normalize(" 192.168.1.5 "))
        assertEquals("192.168.1.5:9000", Discovery.normalize("http://192.168.1.5:9000/"))
        assertEquals("nova.local:8787", Discovery.normalize("nova.local"))
        assertNull(Discovery.normalize(""))
        assertNull(Discovery.normalize("192.168.1.5/listen"))
        assertNotNull(Discovery.normalize("pc"))
    }
}

class HubApiTest {
    @Test
    fun readsTheCurrentPlayer() {
        val np = NowPlaying.parse(
            """{"apps":[{"id":"chrome","app":"Edge","kind":"tab","title":"Too Sweet","artist":"Hozier","playing":true,
               "can_play_pause":true,"can_next":true,"can_previous":false,"current":true},
               {"id":"spotify","app":"Spotify","title":"Other","playing":false}]}""",
        )
        assertEquals(NowPlaying(true, "Too Sweet", "Hozier", "Edge", true, true, false), np)
        assertEquals(NowPlaying(), NowPlaying.parse("""{"apps":[]}"""))
    }

    @Test
    fun readsControlRights() {
        val allowed = ControlState.parse("""{"mode":"approved","is_host":false,"can_control":true,"standing":"allowed"}""")
        assertTrue(allowed.canControl && !allowed.canAsk)
        val ask = ControlState.parse("""{"mode":"approved","can_control":false,"standing":"can_ask"}""")
        assertTrue(ask.canAsk && !ask.waiting)
        assertTrue(ControlState.parse("""{"mode":"approved","can_control":false,"standing":"waiting"}""").waiting)
        val listen = ControlState.parse("""{"mode":"listen_only","can_control":false,"standing":"listen_only"}""")
        assertTrue(!listen.canAsk && !listen.canControl)
    }
}
