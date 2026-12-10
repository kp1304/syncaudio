//! Wi-Fi listeners: the wire format of audio packets, per-listener state, and
//! the auto-adapting network delay.
//!
//! Timing model: every packet carries the hub-clock time (ms) at which its
//! first sample should be *heard*. Listeners sync their clock to the hub's
//! and schedule playback at exactly that time, so every device lines up.
//! Local outputs on the PC are delayed by the same network delay, so they
//! line up with the Wi-Fi listeners too.

use serde::{Deserialize, Serialize};

/// Network stream: 48 kHz stereo, sent as Opus (≈160 kbit/s per device) or,
/// for browsers that can't decode it, plain 16-bit audio (≈1.5 Mbit/s).
pub const NET_RATE: u32 = 48_000;
/// Frames per block (10 ms); also the Opus frame size.
pub const BLOCK: usize = 480;
/// Blocks per network message (50 ms): fewer, bigger messages are much
/// easier on phones and on the Wi-Fi.
pub const BATCH: usize = 5;
/// Opus bitrate (stereo): transparent for music.
pub const OPUS_BITRATE: i32 = 160_000;

/// One network message, in both formats; each device gets the one it asked for.
#[derive(Clone)]
pub struct NetPacket {
    pub opus: axum::body::Bytes,
    pub pcm: axum::body::Bytes,
}

/// Opus message: [0x02][f64 LE: hear-at hub ms of the first frame's decoded
/// output][u16 LE: frame count][u16 LE: samples per frame]
/// then per frame [u16 LE: length][bytes].
pub fn encode_opus(hear_at_ms: f64, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::with_capacity(13 + frames.iter().map(|f| f.len() + 2).sum::<usize>());
    b.push(2u8);
    b.extend_from_slice(&hear_at_ms.to_le_bytes());
    b.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    b.extend_from_slice(&(BLOCK as u16).to_le_bytes());
    for f in frames {
        b.extend_from_slice(&(f.len() as u16).to_le_bytes());
        b.extend_from_slice(f);
    }
    b
}

/// Encodes the network mix, 10 ms at a time.
pub struct OpusEnc {
    enc: opus::Encoder,
    /// The encoder's delay (ms): decoded audio comes out this much later
    /// than it went in, so messages are stamped this much earlier.
    pub lookahead_ms: f64,
    out: Vec<u8>,
}

impl OpusEnc {
    pub fn new() -> anyhow::Result<OpusEnc> {
        let mut enc = opus::Encoder::new(NET_RATE, opus::Channels::Stereo, opus::Application::Audio)?;
        enc.set_bitrate(opus::Bitrate::Bits(OPUS_BITRATE))?;
        enc.set_complexity(10)?;
        let look = enc.get_lookahead()? as f64;
        Ok(OpusEnc { enc, lookahead_ms: look * 1000.0 / NET_RATE as f64, out: vec![0; 4000] })
    }

    /// One 10 ms stereo block (interleaved, BLOCK × 2 samples).
    pub fn encode(&mut self, block: &[f32]) -> anyhow::Result<Vec<u8>> {
        let n = self.enc.encode_float(block, &mut self.out)?;
        Ok(self.out[..n].to_vec())
    }
}

/// Network delay limits and starting value (ms).
pub const DELAY_MIN: f32 = 150.0;
pub const DELAY_MAX: f32 = 1500.0;
pub const DELAY_START: f32 = 300.0;

/// Packet: [0x01][f64 LE: hear-at hub ms][u32 LE: frames][i16 LE × frames × 2].
pub fn encode(hear_at_ms: f64, samples: &[f32]) -> Vec<u8> {
    let frames = samples.len() / 2;
    let mut b = Vec::with_capacity(13 + samples.len() * 2);
    b.push(1u8);
    b.extend_from_slice(&hear_at_ms.to_le_bytes());
    b.extend_from_slice(&(frames as u32).to_le_bytes());
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

/// What a listener reports every couple of seconds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ListenerStats {
    /// Smallest time to spare (ms) between a packet arriving and when it
    /// had to be handed to the speaker, over the last report period.
    /// Negative = it arrived too late.
    pub min_margin_ms: f32,
    /// Packets that arrived too late, since the last report.
    pub late: u32,
    /// The listener's own output latency, as its browser reports it.
    pub output_latency_ms: f32,
    /// Network round trip to the hub.
    pub rtt_ms: f32,
    /// Times the player ran out of audio, since it started.
    pub underruns: u32,
    /// Times the player had to skip to get back in sync, since it started.
    pub jumps: u32,
    /// Whether the player is running (the person pressed Play).
    pub playing: bool,
}

/// Decide the new network delay from every playing listener's report.
/// Rises fast when anyone is short of time, falls slowly when everyone has
/// plenty to spare.
/// Further behind than this (ms) = the listener's page was frozen.
pub const FROZEN_MS: f32 = -1000.0;

/// Lower the delay only after this long without changes…
pub const LOWER_AFTER_S: f64 = 120.0;
/// …and only if every listener had this much time to spare (ms).
pub const LOWER_MARGIN_MS: f32 = 250.0;

/// Seconds to wait after a change before raising the delay again.
pub const RAISE_COOLDOWN_S: f64 = 2.5;
/// Largest single raise, in ms.
pub const MAX_RAISE: f32 = 250.0;

/// Far-away listeners (mobile data, a VPN across town): round trip above
/// FAR_RTT_MS makes a listener "far"; below NEAR_RTT_MS it's near again.
/// Far listeners aren't in the room, so they don't need to be in sync with
/// it: they get their own extra delay instead of making everyone wait.
pub const FAR_RTT_MS: f32 = 80.0;
pub const NEAR_RTT_MS: f32 = 40.0;
/// A far listener's own extra delay (on top of the shared one), ms.
pub const FAR_START_MS: f32 = 1000.0;
pub const FAR_MAX_MS: f32 = 5000.0;

/// Is this listener far away? `was` = its previous classification.
pub fn is_far(was: bool, rtt_ms: f32) -> bool {
    if rtt_ms <= 0.0 {
        return was; // no measurement yet
    }
    if was { rtt_ms > NEAR_RTT_MS } else { rtt_ms > FAR_RTT_MS }
}

/// Adapt a far listener's own extra delay from its report. Mobile networks
/// stall for a second or more, so this rises in big steps and only falls
/// after a long calm stretch with lots of room.
pub fn adapt_far(current: f32, r: &ListenerStats, quiet_for_s: f64) -> f32 {
    if !r.playing {
        return current;
    }
    let m = r.min_margin_ms;
    let next = if r.late > 0 || m < 150.0 {
        if quiet_for_s < RAISE_COOLDOWN_S {
            return current;
        }
        current + (250.0 - m).clamp(200.0, 1000.0)
    } else if m > 1500.0 && quiet_for_s > 60.0 {
        current - 100.0
    } else {
        current
    };
    next.clamp(0.0, FAR_MAX_MS)
}

/// "Force sync": a far-away device the user wants in sync with the room
/// makes everyone wait for it, so the shared delay may go this high…
pub const FORCED_MAX: f32 = 6000.0;
/// …and rises in steps this big (mobile networks stall for seconds).
pub const FORCED_MAX_RAISE: f32 = 1000.0;

#[cfg(test)]
pub fn adapt_delay(current: f32, reports: &[ListenerStats], quiet_for_s: f64) -> f32 {
    adapt_delay_with(current, reports, quiet_for_s, false, f32::INFINITY)
}

/// `forced`: a force-synced far listener is among `reports`.
/// `worst_since_change`: the smallest margin any listener reported since the
/// delay last changed. Lowering looks at that, not just this report: Wi-Fi
/// that freezes every 20 s looks calm between freezes, and lowering then
/// would only bring the stutter back.
pub fn adapt_delay_with(current: f32, reports: &[ListenerStats], quiet_for_s: f64, forced: bool, worst_since_change: f32) -> f32 {
    let (max, max_raise, frozen) =
        if forced { (FORCED_MAX, FORCED_MAX_RAISE, -FORCED_MAX) } else { (DELAY_MAX, MAX_RAISE, FROZEN_MS) };
    // A listener seconds behind isn't on a slow network: its page was frozen
    // (screen off, tab in the background). Don't make everyone wait for it.
    let playing: Vec<&ListenerStats> =
        reports.iter().filter(|r| r.playing && r.min_margin_ms > frozen).collect();
    if playing.is_empty() {
        return current;
    }
    let worst = playing.iter().map(|r| r.min_margin_ms).fold(f32::INFINITY, f32::min);
    let any_late = playing.iter().any(|r| r.late > 0);
    let next = if any_late || worst < 30.0 {
        // Reports from just after a change still describe packets sent with
        // the old delay: wait for fresh ones before raising again.
        if quiet_for_s < RAISE_COOLDOWN_S {
            return current;
        }
        // Make room for the shortfall plus a safety margin (bounded, so one
        // wild report can't push the delay to the maximum).
        current + (60.0 - worst).clamp(50.0, max_raise)
    } else if worst.min(worst_since_change) > LOWER_MARGIN_MS && quiet_for_s > LOWER_AFTER_S {
        // Every change is a tiny jump for the listeners, so only lower the
        // delay after a long calm stretch with lots of time to spare; in
        // bigger steps when there's far more than needed (e.g. after a slow
        // device left), so it doesn't take hours to come back down.
        current - ((worst.min(worst_since_change) - LOWER_MARGIN_MS) / 2.0).clamp(25.0, 150.0)
    } else {
        current
    };
    next.clamp(DELAY_MIN, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(margin: f32, late: u32) -> ListenerStats {
        ListenerStats { min_margin_ms: margin, late, playing: true, ..Default::default() }
    }

    #[test]
    fn far_listeners_are_classified_with_hysteresis() {
        assert!(!is_far(false, 5.0));
        assert!(is_far(false, 340.0));
        assert!(is_far(true, 60.0), "stays far until clearly near");
        assert!(!is_far(true, 20.0));
        assert!(is_far(true, 0.0), "no measurement keeps the old answer");
    }

    #[test]
    fn far_delay_rises_in_big_steps_and_falls_slowly() {
        let late = ListenerStats { min_margin_ms: -800.0, late: 3, playing: true, ..Default::default() };
        assert_eq!(adapt_far(1000.0, &late, 5.0), 2000.0);
        assert_eq!(adapt_far(1000.0, &late, 1.0), 1000.0, "cooldown");
        let calm = ListenerStats { min_margin_ms: 2000.0, playing: true, ..Default::default() };
        assert_eq!(adapt_far(2000.0, &calm, 30.0), 2000.0);
        assert_eq!(adapt_far(2000.0, &calm, 61.0), 1900.0);
        assert_eq!(adapt_far(4900.0, &late, 5.0), FAR_MAX_MS);
    }

    #[test]
    fn force_sync_allows_a_bigger_shared_delay() {
        let far = [ListenerStats { min_margin_ms: -1400.0, late: 5, playing: true, ..Default::default() }];
        // Normally ignored as "frozen"; forced, it raises in a big step.
        assert_eq!(adapt_delay(1500.0, &far, 5.0), 1500.0);
        assert_eq!(adapt_delay_with(1500.0, &far, 5.0, true, f32::INFINITY), 2500.0);
        assert_eq!(adapt_delay_with(5800.0, &far, 5.0, true, f32::INFINITY), FORCED_MAX);
    }

    #[test]
    fn shared_delay_comes_down_faster_with_lots_of_room() {
        let calm = [ListenerStats { min_margin_ms: 1200.0, playing: true, ..Default::default() }];
        assert_eq!(adapt_delay(1500.0, &calm, LOWER_AFTER_S + 1.0), 1350.0);
    }

    #[test]
    fn opus_round_trip_is_clean_and_delay_is_known() {
        let mut enc = OpusEnc::new().unwrap();
        let mut dec = opus::Decoder::new(NET_RATE, opus::Channels::Stereo).unwrap();
        let tone = |i: usize| (i as f32 * 2.0 * std::f32::consts::PI * 441.0 / NET_RATE as f32).sin() * 0.5;
        let (mut input, mut output) = (Vec::new(), Vec::new());
        let mut pcm = vec![0f32; BLOCK * 2];
        let mut total = 0;
        for b in 0..100 {
            let block: Vec<f32> = (0..BLOCK).flat_map(|i| { let v = tone(b * BLOCK + i); [v, v] }).collect();
            input.extend(block.iter().step_by(2).copied());
            let pkt = enc.encode(&block).unwrap();
            total += pkt.len();
            let n = dec.decode_float(&pkt, &mut pcm, false).unwrap();
            output.extend(pcm[..n * 2].iter().step_by(2).copied());
        }
        // ≈160 kbit/s instead of 1536.
        let kbps = total as f64 * 8.0 / 1.0 / 1000.0;
        assert!(kbps < 200.0, "{kbps} kbit/s");
        // Output = input delayed by the lookahead, with little error.
        let d = (enc.lookahead_ms * NET_RATE as f64 / 1000.0).round() as usize;
        let (mut err, mut sig) = (0.0f64, 0.0f64);
        for i in 10_000..40_000 {
            err += ((output[i] - input[i - d]) as f64).powi(2);
            sig += (input[i - d] as f64).powi(2);
        }
        let snr_db = 10.0 * (sig / err).log10();
        assert!(snr_db > 25.0, "SNR {snr_db:.1} dB with delay {d}");
    }

    #[test]
    fn opus_message_layout() {
        let m = encode_opus(10.5, &[vec![1, 2, 3], vec![9]]);
        assert_eq!(m[0], 2);
        assert_eq!(f64::from_le_bytes(m[1..9].try_into().unwrap()), 10.5);
        assert_eq!(u16::from_le_bytes([m[9], m[10]]), 2);
        assert_eq!(u16::from_le_bytes([m[11], m[12]]), BLOCK as u16);
        assert_eq!(&m[13..], &[3, 0, 1, 2, 3, 1, 0, 9]);
    }

    #[test]
    fn packet_layout() {
        let p = encode(1234.5, &[0.5, -1.0, 2.0, 0.0]);
        assert_eq!(p[0], 1);
        assert_eq!(f64::from_le_bytes(p[1..9].try_into().unwrap()), 1234.5);
        assert_eq!(u32::from_le_bytes(p[9..13].try_into().unwrap()), 2);
        let s: Vec<i16> = p[13..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(s, vec![16384, -32767, 32767, 0]); // clamped
    }

    #[test]
    fn delay_rises_fast_when_late() {
        assert_eq!(adapt_delay(300.0, &[r(80.0, 0), r(-40.0, 3)], 5.0), 400.0);
        assert_eq!(adapt_delay(300.0, &[r(20.0, 0)], 5.0), 350.0);
    }

    #[test]
    fn raises_are_bounded_and_spaced_out() {
        // Stale reports right after a change are ignored.
        assert_eq!(adapt_delay(300.0, &[r(-500.0, 9)], 1.0), 300.0);
        // One wild report can raise by at most MAX_RAISE.
        assert_eq!(adapt_delay(300.0, &[r(-900.0, 9)], 5.0), 300.0 + MAX_RAISE);
    }

    #[test]
    fn delay_falls_slowly_only_when_everyone_has_room() {
        assert_eq!(adapt_delay(300.0, &[r(400.0, 0), r(300.0, 0)], 130.0), 275.0);
        assert_eq!(adapt_delay(300.0, &[r(400.0, 0), r(200.0, 0)], 130.0), 300.0);
        assert_eq!(adapt_delay(300.0, &[r(400.0, 0)], 60.0), 300.0); // too soon
        assert_eq!(adapt_delay(160.0, &[r(900.0, 0)], 130.0), DELAY_MIN);
    }

    #[test]
    fn frozen_listeners_dont_count() {
        let frozen = r(-5000.0, 40);
        assert_eq!(adapt_delay(900.0, &[frozen, r(600.0, 0)], 5.0), 900.0);
    }

    #[test]
    fn idle_listeners_dont_count() {
        let idle = ListenerStats { min_margin_ms: -500.0, late: 9, playing: false, ..Default::default() };
        assert_eq!(adapt_delay(300.0, &[idle], 60.0), 300.0);
    }

    /// Wi-Fi that freezes every ~20 s: the delay rises to cover the freeze
    /// and stays there, instead of sliding back down between freezes.
    #[test]
    fn periodic_wifi_freezes_keep_the_delay_up() {
        let calm = [r(700.0, 0)];
        // A freeze 2 min ago (margin -190 ms) still counts…
        assert_eq!(adapt_delay_with(550.0, &calm, LOWER_AFTER_S + 1.0, false, -190.0), 550.0);
        // …a freeze that just used most of the spare time too…
        assert_eq!(adapt_delay_with(550.0, &calm, LOWER_AFTER_S + 1.0, false, 120.0), 550.0);
        // …but after a long stretch with lots to spare it comes down.
        assert_eq!(adapt_delay_with(550.0, &calm, LOWER_AFTER_S + 1.0, false, 600.0), 400.0);
        // A 490 ms freeze with 300 ms of buffer raises it in one step.
        assert_eq!(adapt_delay(300.0, &[r(-190.0, 4)], 5.0), 300.0 + MAX_RAISE);
    }
}
