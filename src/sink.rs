//! A sync buffer for one (source → output) lane.
//!
//! The source's capture thread pushes stereo frames at the source sample rate.
//! The output's thread pulls them at its own rate through a linear resampler
//! and *adds* them into its mix, so one output can play several sources.
//! Because every sound card's clock runs slightly fast or slow, the resampling
//! ratio is nudged (by at most ±0.3%) to keep the buffer at its target fill.
//! The target is the base latency plus the output's extra delay, which is how
//! outputs with different hardware delays (e.g. Bluetooth) are lined up.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Buffer every lane keeps before playing, in ms. Absorbs scheduling jitter.
pub const BASE_LATENCY_MS: f64 = 80.0;
/// Never hold more than this much audio.
const MAX_BUFFER_SEC: f64 = 8.0; // "force sync" can delay everything ~6 s
/// If the buffer is this far above target, jump instead of slowly catching up.
const HARD_RESYNC_SEC: f64 = 0.25;
/// Far too little buffered (delay was just raised, e.g. a phone joined and
/// local outputs must wait for the network): pause and refill instead of
/// creeping there at the drift-correction speed.
const REFILL_SEC: f64 = 0.1;
/// Largest speed change used to correct clock drift.
const MAX_CORRECTION: f64 = 0.003;

pub type Frame = [f32; 2];

/// High-quality mode: windowed-sinc interpolation using this many source
/// frames on each side of the read position (32 taps, ≈0.3 ms look-ahead).
pub const HQ_HALF: usize = 16;
/// Sub-sample positions the filter is pre-computed for (linearly blended).
const PHASES: usize = 256;

/// A pre-computed windowed-sinc filter bank for one rate pair.
pub struct Kernel {
    /// (PHASES + 1) rows of 2*HQ_HALF weights.
    taps: Vec<f32>,
}

impl Kernel {
    /// `cutoff` is the passband edge as a fraction of the source Nyquist
    /// frequency (below 1 when downsampling, to prevent aliasing).
    pub fn new(cutoff: f64) -> Self {
        let n = 2 * HQ_HALF;
        let mut taps = Vec::with_capacity((PHASES + 1) * n);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..n)
                .map(|k| {
                    let d = (k as f64 - (HQ_HALF as f64 - 1.0)) - frac;
                    cutoff * sinc(cutoff * d) * blackman_harris(d / HQ_HALF as f64)
                })
                .collect();
            let sum: f64 = row.iter().sum();
            taps.extend(row.iter().map(|w| (w / sum) as f32));
        }
        Kernel { taps }
    }

    /// Value at fractional position `i + frac` (needs frames up to i + HQ_HALF).
    #[inline]
    pub fn interp(&self, frames: &VecDeque<Frame>, i: usize, frac: f64) -> Frame {
        let n = 2 * HQ_HALF;
        let ph = frac * PHASES as f64;
        let p0 = (ph as usize).min(PHASES - 1);
        let a = (ph - p0 as f64) as f32;
        let r0 = &self.taps[p0 * n..p0 * n + n];
        let r1 = &self.taps[(p0 + 1) * n..(p0 + 1) * n + n];
        let start = i as isize - (HQ_HALF as isize - 1);
        let (mut l, mut r) = (0f32, 0f32);
        for k in 0..n {
            let idx = start + k as isize;
            if idx < 0 {
                continue; // before the start of the stream: silence
            }
            let f = frames[idx as usize];
            let w = r0[k] + (r1[k] - r0[k]) * a;
            l += f[0] * w;
            r += f[1] * w;
        }
        [l, r]
    }
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Window over t in [-1, 1]; strong stopband (≈ -92 dB sidelobes).
fn blackman_harris(t: f64) -> f64 {
    if t.abs() >= 1.0 {
        return 0.0;
    }
    let x = std::f64::consts::PI * (t + 1.0); // 0..2π
    0.35875 - 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() - 0.01168 * (3.0 * x).cos()
}

/// Kernels are shared between lanes with the same rate pair.
fn kernel_for(in_rate: u32, out_rate: u32) -> Arc<Kernel> {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32), Arc<Kernel>>>> = OnceLock::new();
    let mut c = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock();
    c.entry((in_rate, out_rate))
        .or_insert_with(|| {
            // Keep a little guard band below Nyquist of the lower rate.
            let cutoff = (out_rate as f64 / in_rate as f64).min(1.0) * 0.96;
            Arc::new(Kernel::new(cutoff))
        })
        .clone()
}

pub struct AtomicF32(AtomicU32);
impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
}

pub type Shared32 = Arc<AtomicF32>;
pub fn shared(v: f32) -> Shared32 {
    Arc::new(AtomicF32::new(v))
}

#[derive(Clone, Default, Serialize)]
pub struct SinkStats {
    pub buffer_ms: f64,
    pub target_ms: f64,
    pub correction_ppm: f64,
    pub playing: bool,
}

struct Buf {
    frames: VecDeque<Frame>,
    /// Fractional read position into `frames`.
    pos: f64,
    in_rate: u32,
    priming: bool,
    fill_avg: f64,
    gain: f32,
}

pub struct Sink {
    /// The output's extra delay (shared by all its lanes).
    pub delay_ms: Shared32,
    pub underruns: AtomicU64,
    /// Paused to refill after the delay was raised (diagnostics).
    pub refills: AtomicU64,
    /// Skipped ahead because far too much was buffered (diagnostics).
    pub resyncs: AtomicU64,
    /// Multiplied together: e.g. master, output volume, source volume
    /// (each already 0 when muted).
    gains: Vec<Shared32>,
    /// High-quality (windowed-sinc) resampling instead of linear.
    hq: Arc<AtomicBool>,
    buf: Mutex<Buf>,
    stats: Mutex<SinkStats>,
}

impl Sink {
    pub fn new(delay_ms: Shared32, gains: Vec<Shared32>) -> Self {
        Self {
            delay_ms,
            underruns: AtomicU64::new(0),
            refills: AtomicU64::new(0),
            resyncs: AtomicU64::new(0),
            gains,
            hq: Arc::new(AtomicBool::new(false)),
            buf: Mutex::new(Buf {
                frames: VecDeque::new(),
                pos: 0.0,
                in_rate: 0,
                priming: true,
                fill_avg: 0.0,
                gain: 0.0,
            }),
            stats: Mutex::new(SinkStats::default()),
        }
    }

    pub fn with_quality(mut self, hq: Arc<AtomicBool>) -> Self {
        self.hq = hq;
        self
    }

    pub fn stats(&self) -> SinkStats {
        self.stats.lock().clone()
    }

    fn target_frames(&self, in_rate: u32) -> f64 {
        (BASE_LATENCY_MS + self.delay_ms.get().max(0.0) as f64) / 1000.0 * in_rate as f64
    }

    /// Called from the source's capture thread.
    pub fn push(&self, frames: &[Frame], in_rate: u32) {
        let mut b = self.buf.lock();
        if b.in_rate != in_rate {
            b.frames.clear();
            b.pos = 0.0;
            b.priming = true;
            b.in_rate = in_rate;
        }
        b.frames.extend(frames.iter().copied());
        let max = (MAX_BUFFER_SEC * in_rate as f64) as usize;
        if b.frames.len() > max {
            let n = b.frames.len() - max;
            b.frames.drain(..n);
        }
    }

    /// Called from the output device's thread. Adds into `out` (interleaved).
    pub fn render_add(&self, out: &mut [f32], channels: usize, out_rate: u32) {
        let mut b = self.buf.lock();
        let in_rate = b.in_rate;
        let target = self.target_frames(in_rate.max(1));
        let mut fill = b.frames.len() as f64 - b.pos;

        if in_rate == 0 || b.priming {
            if in_rate != 0 && fill >= target {
                b.priming = false;
                b.fill_avg = fill;
            } else {
                b.gain = 0.0;
                drop(b);
                self.publish(fill, target, in_rate, 1.0, false);
                return;
            }
        }

        // Far too much buffered (e.g. delay was just lowered): skip ahead.
        if fill > target + HARD_RESYNC_SEC * in_rate as f64 {
            let skip = ((fill - target) as usize).min(b.frames.len());
            b.frames.drain(..skip);
            self.resyncs.fetch_add(1, Ordering::Relaxed);
            fill = b.frames.len() as f64 - b.pos;
            b.fill_avg = fill;
        }

        if fill < target - REFILL_SEC * in_rate as f64 {
            self.refills.fetch_add(1, Ordering::Relaxed);
            b.priming = true;
            b.gain = 0.0;
            drop(b);
            self.publish(fill, target, in_rate, 1.0, false);
            return;
        }

        // Smooth the fill level over ~1 s and steer the playback speed toward it.
        let n_frames = out.len() / channels.max(1);
        let alpha = (n_frames as f64 / out_rate as f64).min(1.0);
        b.fill_avg += (fill - b.fill_avg) * alpha;
        let err_sec = (b.fill_avg - target) / in_rate as f64;
        let correction = 1.0 + (err_sec * 0.2).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        let step = in_rate as f64 / out_rate as f64 * correction;

        let want = self.gains.iter().map(|g| g.get().max(0.0)).product::<f32>().min(4.0);
        let g0 = b.gain;
        let mut underrun = false;
        let kernel = if self.hq.load(Ordering::Relaxed) { Some(kernel_for(in_rate, out_rate)) } else { None };
        let ahead = if kernel.is_some() { HQ_HALF } else { 1 };

        for (k, frame) in out.chunks_mut(channels).enumerate() {
            let i = b.pos as usize;
            if i + ahead >= b.frames.len() {
                underrun = true;
                break;
            }
            let frac = b.pos - i as f64;
            let [sl, sr] = match &kernel {
                Some(kn) => kn.interp(&b.frames, i, frac),
                None => {
                    let (a, c, t) = (b.frames[i], b.frames[i + 1], frac as f32);
                    [a[0] + (c[0] - a[0]) * t, a[1] + (c[1] - a[1]) * t]
                }
            };
            // Ramp gain across the callback to avoid clicks on volume changes.
            let g = g0 + (want - g0) * (k as f32 + 1.0) / n_frames as f32;
            let (l, r) = (sl * g, sr * g);
            if frame.len() == 1 {
                frame[0] += (l + r) * 0.5;
            } else {
                frame[0] += l;
                frame[1] += r;
            }
            b.pos += step;
        }
        b.gain = want;

        // Keep a few already-played frames: the high-quality filter looks
        // back as well as ahead.
        let consumed = (b.pos as usize).saturating_sub(HQ_HALF).min(b.frames.len());
        b.frames.drain(..consumed);
        b.pos -= consumed as f64;

        if underrun {
            b.priming = true;
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
        let fill = b.frames.len() as f64 - b.pos;
        drop(b);
        self.publish(fill, target, in_rate, correction, !underrun);
    }

    fn publish(&self, fill: f64, target: f64, in_rate: u32, correction: f64, playing: bool) {
        if let Some(mut s) = self.stats.try_lock() {
            let r = in_rate.max(1) as f64;
            s.buffer_ms = fill / r * 1000.0;
            s.target_ms = target / r * 1000.0;
            s.correction_ppm = (correction - 1.0) * 1e6;
            s.playing = playing;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize) -> Vec<Frame> {
        (0..n).map(|i| [i as f32 * 1e-4, -(i as f32) * 1e-4]).collect()
    }

    fn sink(delay: f32) -> Sink {
        Sink::new(shared(delay), vec![shared(1.0)])
    }

    /// Render one callback into a fresh (silent) buffer.
    fn render(s: &Sink, out: &mut [f32], ch: usize, rate: u32) {
        out.fill(0.0);
        s.render_add(out, ch, rate);
    }

    #[test]
    fn stays_silent_until_target_buffered() {
        let mut out = vec![0.0; 2 * 480];
        let waiting = sink(100.0); // target 180 ms
        waiting.push(&tone(4800), 48_000); // 100 ms
        render(&waiting, &mut out, 2, 48_000);
        assert!(out.iter().all(|&x| x == 0.0), "should still be priming");
        let ready = sink(0.0); // target 80 ms
        ready.push(&tone(4800), 48_000);
        render(&ready, &mut out, 2, 48_000);
        assert!(out.iter().any(|&x| x != 0.0), "should be playing");
    }

    #[test]
    fn resamples_to_output_rate() {
        let s = sink(0.0);
        s.push(&tone(4800), 48_000); // 100 ms: near target, so no skip-ahead
        let before = s.buf.lock().frames.len();
        let mut out = vec![0.0; 2 * 441];
        render(&s, &mut out, 2, 44_100); // 10 ms at 44.1k ≈ 480 source frames
        let used = before - s.buf.lock().frames.len() + HQ_HALF; // history kept
        assert!((470..=490).contains(&used), "consumed {used}");
    }

    /// Error of interpolating a sine at many fractional positions.
    fn interp_error(freq: f64, hq: bool) -> f64 {
        let rate = 48_000.0;
        let frames: VecDeque<Frame> = (0..4000)
            .map(|n| {
                let v = (2.0 * std::f64::consts::PI * freq * n as f64 / rate).sin() as f32;
                [v, v]
            })
            .collect();
        let k = Kernel::new(0.96);
        let mut worst = 0f64;
        for step in 0..1000 {
            let pos = 1000.0 + step as f64 * 1.37;
            let i = pos as usize;
            let frac = pos - i as f64;
            let got = if hq {
                k.interp(&frames, i, frac)[0] as f64
            } else {
                let (a, c) = (frames[i][0] as f64, frames[i + 1][0] as f64);
                a + (c - a) * frac
            };
            let want = (2.0 * std::f64::consts::PI * freq * pos / rate).sin();
            worst = worst.max((got - want).abs());
        }
        worst
    }

    #[test]
    fn high_quality_is_accurate_where_linear_is_not() {
        // 1 kHz: both fine-ish; 15 kHz (cymbals): linear is badly off.
        let (lin1, hq1) = (interp_error(1000.0, false), interp_error(1000.0, true));
        let (lin15, hq15) = (interp_error(15_000.0, false), interp_error(15_000.0, true));
        assert!(hq1 < 1e-3, "hq 1k error {hq1}");
        assert!(hq15 < 5e-3, "hq 15k error {hq15}");
        assert!(lin15 > 0.1, "linear 15k error {lin15}");
        assert!(hq15 * 20.0 < lin15, "hq {hq15} vs linear {lin15}");
        assert!(hq1 < lin1);
    }

    #[test]
    fn high_quality_mode_plays_and_mixes() {
        let s = sink(0.0).with_quality(Arc::new(AtomicBool::new(true)));
        s.push(&vec![[0.5, -0.5]; 9600], 44_100);
        let mut out = vec![0.0; 2 * 480];
        render(&s, &mut out, 2, 48_000);
        render(&s, &mut out, 2, 48_000);
        assert!((out[2 * 400] - 0.5).abs() < 2e-3, "{}", out[2 * 400]);
        assert!((out[2 * 400 + 1] + 0.5).abs() < 2e-3);
        assert_eq!(s.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn mono_and_surround_outputs() {
        let s = sink(0.0);
        s.push(&vec![[0.5, 0.5]; 9600], 48_000);
        let mut mono = vec![0.0; 480];
        render(&s, &mut mono, 1, 48_000);
        assert!((mono[479] - 0.5).abs() < 1e-3);
        let mut six = vec![0.0; 6 * 480];
        render(&s, &mut six, 6, 48_000);
        assert!(six[6 * 479..].iter().skip(2).all(|&x| x == 0.0));
        assert!((six[6 * 479] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn two_sources_mix_into_one_output() {
        let a = sink(0.0);
        let b = Sink::new(a.delay_ms.clone(), vec![shared(0.5)]);
        a.push(&vec![[0.2, 0.2]; 9600], 48_000);
        b.push(&vec![[0.4, -0.4]; 9600], 44_100); // different source rate
        let mut out = vec![0.0; 2 * 480];
        for _ in 0..2 {
            out.fill(0.0);
            a.render_add(&mut out, 2, 48_000);
            b.render_add(&mut out, 2, 48_000);
        }
        assert!((out[0] - 0.4).abs() < 1e-3, "left {}", out[0]); // 0.2 + 0.4*0.5
        assert!((out[1] - 0.0).abs() < 1e-3, "right {}", out[1]); // 0.2 - 0.4*0.5
    }

    #[test]
    fn drift_correction_holds_target() {
        // Source clock 0.1% fast relative to the output: buffer must not grow.
        let s = sink(0.0);
        let mut out = vec![0.0; 2 * 480];
        s.push(&tone(4800), 48_000);
        for i in 0..6000 {
            // 60 s of 10 ms callbacks, ~480.5 frames in per 480 out.
            s.push(&tone(if i % 2 == 0 { 481 } else { 480 }), 48_000);
            render(&s, &mut out, 2, 48_000);
        }
        let st = s.stats();
        assert!((st.buffer_ms - st.target_ms).abs() < 15.0, "buffer {} target {}", st.buffer_ms, st.target_ms);
        assert!(st.correction_ppm > 0.0);
    }

    #[test]
    fn gains_multiply_and_mute() {
        let master = shared(0.5);
        let s = Sink::new(shared(0.0), vec![master.clone(), shared(0.8)]);
        s.push(&vec![[1.0, 1.0]; 9600], 48_000);
        let mut out = vec![0.0; 2 * 480];
        render(&s, &mut out, 2, 48_000); // gain ramps up during the first callback
        render(&s, &mut out, 2, 48_000);
        assert!((out[0] - 0.4).abs() < 1e-3, "got {}", out[0]);
        master.set(0.0);
        render(&s, &mut out, 2, 48_000);
        render(&s, &mut out, 2, 48_000);
        assert!(out.iter().all(|&x| x.abs() < 1e-6));
    }

    #[test]
    fn lowering_delay_skips_ahead() {
        let s = sink(1000.0);
        s.push(&tone(60_000), 48_000);
        let mut out = vec![0.0; 2 * 480];
        render(&s, &mut out, 2, 48_000);
        s.delay_ms.set(0.0);
        render(&s, &mut out, 2, 48_000);
        assert!(s.stats().buffer_ms < 100.0, "buffer {}", s.stats().buffer_ms);
    }

    #[test]
    fn raising_delay_pauses_to_refill() {
        let s = sink(0.0);
        s.push(&tone(4800), 48_000); // 100 ms
        let mut out = vec![0.0; 2 * 480];
        render(&s, &mut out, 2, 48_000);
        assert!(s.stats().playing);
        s.delay_ms.set(300.0);
        render(&s, &mut out, 2, 48_000);
        assert!(!s.stats().playing);
        assert!(out.iter().all(|&x| x == 0.0));
        assert_eq!(s.underruns.load(Ordering::Relaxed), 0);
        s.push(&tone(48_000), 48_000);
        render(&s, &mut out, 2, 48_000);
        assert!(s.stats().playing);
    }

    #[test]
    fn underrun_returns_to_priming() {
        let s = sink(0.0);
        s.push(&tone(4000), 48_000); // ~83 ms
        let mut out = vec![0.0; 2 * 4800];
        render(&s, &mut out, 2, 48_000);
        assert_eq!(s.underruns.load(Ordering::Relaxed), 1);
        render(&s, &mut out, 2, 48_000);
        assert!(out.iter().all(|&x| x == 0.0));
    }
}
