//! Background microphone check: keeps Wi-Fi devices in step with the host's
//! own speakers while music plays, with no test sounds.
//!
//! The hub knows exactly what it sent (the network mix, see [`Reference`]).
//! Every few seconds it takes a stretch of that and the same stretch of the
//! microphone, and finds where the music "lands" in the recording: every
//! speaker shows up as its own echo (a peak in the cross-correlation) at its
//! own lag. The host's speakers are the anchor; each Wi-Fi device gets a fine
//! trim that moves its echo onto theirs.
//!
//! Which echo is which? With all speakers playing the same music, the
//! recording alone can't tell. So when a device isn't known yet, its timing
//! is nudged by a few ms (a "probe", too small to hear in a room): the echo
//! that moves by exactly that much is the device's. From then on it is
//! tracked from reading to reading, since lags only creep.
//!
//! Corrections are small and the device glides into them (listen.js speeds
//! up or slows down by at most 0.3%), so they can't be heard.

use crate::engine::{hub_ms, Engine};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

/// Largest trim the check will give a device, either way (ms).
pub const MAX_TRIM_MS: f32 = 150.0;
/// Rate the matching works at.
const RATE: u32 = 16_000;
/// Stretch of music compared per reading.
const WINDOW_MS: f64 = 1500.0;
/// Where to look for echoes, relative to the reference time (ms): device
/// latency, Bluetooth, the microphone's own latency.
const LAG_MIN_MS: f64 = -100.0;
const LAG_MAX_MS: f64 = 900.0;
/// A reading everyâ€¦
const EVERY_MS: f64 = 3000.0;
/// After changing a device's timing, wait this long before trusting a
/// reading (config reaches it within 1 s, it glides there, and a reading
/// looks at audio from ~2.6 s back).
const SETTLE_MS: f64 = 7500.0;
/// Probe nudge (ms).
const PROBE_MS: f32 = 6.0;
/// Peaks must stand this far above the correlation's background.
const MIN_CLARITY: f32 = 7.0;
/// Music quieter than this (RMS) gives nothing to latch onto.
const MIN_REF_RMS: f32 = 0.004;
/// Ignore gaps smaller than this (ms): that's in sync.
const DEADBAND_MS: f32 = 1.0;
/// Readings that must agree before correcting, and how closely (ms).
const AGREE_N: usize = 3;
const AGREE_MS: f32 = 1.0;
/// Largest single correction (ms).
const MAX_STEP_MS: f32 = 20.0;
/// How far an echo may wander between readings and still be "the same" (ms).
const TRACK_MS: f32 = 2.5;
/// Re-identify a device's echo every this many readings (~1 min): if it
/// jumped while sharing the host's echo, tracking alone wouldn't notice.
const REPROBE_EVERY: u32 = 20;

// ---------------------------------------------------------------------------
// What was sent

/// The last ~20 s of the network mix (mono), by reference time: the hub time
/// at which host devices play it, before their own delay.
#[derive(Default)]
pub struct Reference {
    blocks: VecDeque<(f64, Vec<f32>)>,
}

const SRC_RATE: f64 = crate::net::NET_RATE as f64;

impl Reference {
    /// One block of interleaved stereo for reference time `at`.
    pub fn push(&mut self, at: f64, stereo: &[f32]) {
        self.blocks.push_back((at, stereo.chunks(2).map(|f| (f[0] + f.get(1).copied().unwrap_or(f[0])) * 0.5).collect()));
        while self.blocks.front().is_some_and(|(t, _)| at - t > 20_000.0) {
            self.blocks.pop_front();
        }
    }

    /// `len_ms` from reference time `from`, at `rate` (box-filtered so the
    /// lower rate doesn't alias). None if any of it isn't remembered.
    pub fn get(&self, from: f64, len_ms: f64, rate: u32) -> Option<Vec<f32>> {
        let n = (len_ms * rate as f64 / 1000.0) as usize;
        let span = (SRC_RATE / rate as f64).round().max(1.0) as usize;
        let mut out = Vec::with_capacity(n);
        let mut bi = self.blocks.partition_point(|(t, b)| t + b.len() as f64 * 1000.0 / SRC_RATE <= from);
        for k in 0..n {
            let t = from + k as f64 * 1000.0 / rate as f64;
            loop {
                let (t0, b) = self.blocks.get(bi)?;
                let end = t0 + b.len() as f64 * 1000.0 / SRC_RATE;
                if t < *t0 - 0.5 {
                    return None; // a hole (mix restarted)
                }
                if t < end {
                    let i = (((t - t0) * SRC_RATE / 1000.0) as usize).min(b.len() - 1);
                    let j = (i + span).min(b.len());
                    out.push(b[i..j].iter().sum::<f32>() / (j - i) as f32);
                    break;
                }
                bi += 1;
            }
        }
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// What the microphone heard

/// Rolling microphone recording with hub timing (see align.rs Recorder).
struct Rec {
    rate: u32,
    /// Absolute index of samples[0].
    base: usize,
    samples: Vec<f32>,
    /// (absolute samples so far, hub time) at every callback.
    marks: VecDeque<(usize, f64)>,
}

impl Rec {
    fn push(&mut self, mono: &[f32], now: f64) {
        self.samples.extend_from_slice(mono);
        self.marks.push_back((self.base + self.samples.len(), now));
        let keep = self.rate as usize * 30;
        if self.samples.len() > keep * 2 {
            let cut = self.samples.len() - keep;
            self.samples.drain(..cut);
            self.base += cut;
        }
        while self.marks.front().is_some_and(|(_, t)| now - t > 30_000.0) {
            self.marks.pop_front();
        }
    }

    /// Hub time of absolute sample 0, judged from callbacks near `at`:
    /// callbacks only run late, so the earliest estimate is the best.
    fn t0_near(&self, at: f64) -> Option<f64> {
        let r = self.rate as f64;
        let t = self
            .marks
            .iter()
            .filter(|(_, t)| (at - 1500.0..=at + 2500.0).contains(t))
            .map(|&(n, t)| t - n as f64 * 1000.0 / r)
            .fold(f64::INFINITY, f64::min);
        t.is_finite().then_some(t)
    }

    /// `len_ms` of hub time from `from`, resampled to `rate`.
    fn slice(&self, from: f64, len_ms: f64, rate: u32) -> Option<Vec<f32>> {
        let t0 = self.t0_near(from + len_ms / 2.0)?;
        let r = self.rate as f64;
        let n = (len_ms * rate as f64 / 1000.0) as usize;
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let t = from + k as f64 * 1000.0 / rate as f64;
            let pos = (t - t0) * r / 1000.0 - self.base as f64;
            if pos < 0.0 || pos + 1.0 >= self.samples.len() as f64 {
                return None;
            }
            let i = pos as usize;
            let f = (pos - i as f64) as f32;
            out.push(self.samples[i] + (self.samples[i + 1] - self.samples[i]) * f);
        }
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// Matching

/// One echo: where (ms after the reference time) and how strong.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Peak {
    pub lag_ms: f32,
    pub height: f32,
}

fn fft(a: &mut [(f64, f64)], inverse: bool) {
    let n = a.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            a.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = 2.0 * std::f64::consts::PI / len as f64 * if inverse { 1.0 } else { -1.0 };
        let (wr, wi) = (ang.cos(), ang.sin());
        for i in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (ur, ui) = a[i + k];
                let (xr, xi) = a[i + k + len / 2];
                let (vr, vi) = (xr * cr - xi * ci, xr * ci + xi * cr);
                a[i + k] = (ur + vr, ui + vi);
                a[i + k + len / 2] = (ur - vr, ui - vi);
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

/// Find the echoes of `reference` (starting at lag 0) in `mic` (starting at
/// `lag0_ms`), both at `rate`. Whitened cross-correlation (GCC-PHAT), so
/// echoes are sharp spikes whatever the music's tone. Returns the strongest
/// echoes, strongest first, and how clearly the best one stands out.
#[cfg(test)]
pub fn echoes(reference: &[f32], mic: &[f32], rate: u32, lag0_ms: f64) -> (Vec<Peak>, f32) {
    let c = correlate(reference, mic, rate);
    peaks_of(&c, rate, lag0_ms)
}

/// Whitened cross-correlation: index i = mic lagging the reference by i samples.
pub fn correlate(reference: &[f32], mic: &[f32], rate: u32) -> Vec<f32> {
    if reference.is_empty() || mic.len() <= reference.len() {
        return Vec::new();
    }
    let n = (reference.len() + mic.len()).next_power_of_two();
    let mut x: Vec<(f64, f64)> = reference.iter().map(|&v| (v as f64, 0.0)).chain(std::iter::repeat((0.0, 0.0))).take(n).collect();
    let mut y: Vec<(f64, f64)> = mic.iter().map(|&v| (v as f64, 0.0)).chain(std::iter::repeat((0.0, 0.0))).take(n).collect();
    fft(&mut x, false);
    fft(&mut y, false);
    // Only the band that speakers and webcams actually carry.
    let (lo, hi) = ((150.0 * n as f64 / rate as f64) as usize, (7000.0 * n as f64 / rate as f64) as usize);
    let mut g = vec![(0.0, 0.0); n];
    for k in 0..n {
        let kk = if k <= n / 2 { k } else { n - k };
        if kk < lo || kk > hi {
            continue;
        }
        // conj(X) Â· Y, whitened (Î² = 0.8 keeps a little of the music's
        // loudness shape, which helps in noise).
        let (xr, xi) = x[k];
        let (yr, yi) = y[k];
        let (pr, pi) = (xr * yr + xi * yi, xr * yi - xi * yr);
        let m = (pr * pr + pi * pi).sqrt().powf(0.8) + 1e-12;
        g[k] = (pr / m, pi / m);
    }
    fft(&mut g, true);
    let lags = mic.len() - reference.len() + 1;
    g[..lags].iter().map(|v| v.0 as f32).collect()
}

/// The strongest echoes in a correlation (see [`echoes`]).
pub fn peaks_of(c: &[f32], rate: u32, lag0_ms: f64) -> (Vec<Peak>, f32) {
    if c.len() < 3 {
        return (Vec::new(), 0.0);
    }
    let rms = (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt().max(1e-12);
    // Local maxima, strongest first, at least 0.75 ms apart.
    let mut cand: Vec<usize> = (1..c.len() - 1).filter(|&i| c[i] > 0.0 && c[i] >= c[i - 1] && c[i] > c[i + 1]).collect();
    cand.sort_by(|&a, &b| c[b].total_cmp(&c[a]));
    let apart = (0.75 * rate as f32 / 1000.0) as usize;
    let mut picked: Vec<usize> = Vec::new();
    for i in cand {
        if picked.len() >= 8 || c[i] < c[*picked.first().unwrap_or(&i)] * 0.12 {
            break;
        }
        if picked.iter().all(|&p| p.abs_diff(i) > apart) {
            picked.push(i);
        }
    }
    let best = picked.first().map_or(0.0, |&i| c[i]);
    let peaks = picked
        .iter()
        .map(|&i| {
            // Parabola through the three samples: sub-sample position.
            let (a, b, d) = (c[i - 1], c[i], c[i + 1]);
            let den = a - 2.0 * b + d;
            let off = if den.abs() > 1e-12 { (0.5 * (a - d) / den).clamp(-0.5, 0.5) } else { 0.0 };
            Peak { lag_ms: (lag0_ms + (i as f64 + off as f64) * 1000.0 / rate as f64) as f32, height: b / best.max(1e-12) }
        })
        .collect();
    (peaks, best / rms)
}

// ---------------------------------------------------------------------------
// Deciding

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    /// Don't know which echo is this device's.
    Find,
    /// Nudged by PROBE_MS; `before` = echoes heard before the nudge.
    Probing { before: Vec<Peak> },
    /// Host speakers' echo at `host`, this device's at `dev` (ms).
    Track { host: f32, dev: f32 },
}

/// Follows one Wi-Fi device's echo and decides its corrections.
#[derive(Clone, Debug)]
pub struct Tracker {
    phase: Phase,
    gaps: Vec<f32>,
    misses: u32,
    tracked: u32,
    /// Latest gap: + = the device plays early (ms).
    pub gap: Option<f32>,
    pub corrections: u32,
    /// Probes that found nothing in a row (device not heard).
    pub unheard: u32,
}

impl Default for Tracker {
    fn default() -> Self {
        Tracker { phase: Phase::Find, gaps: Vec::new(), misses: 0, tracked: 0, gap: None, corrections: 0, unheard: 0 }
    }
}

/// Strongest echo within `ms` of `at`, other than `not`.
fn near(peaks: &[Peak], at: f32, ms: f32, not: Option<Peak>) -> Option<Peak> {
    peaks.iter().copied().filter(|p| (p.lag_ms - at).abs() <= ms && Some(*p) != not).max_by(|a, b| a.height.total_cmp(&b.height))
}

impl Tracker {
    pub fn wants_probe(&self) -> bool {
        self.phase == Phase::Find
    }

    pub fn state(&self) -> &'static str {
        match self.phase {
            Phase::Find => "finding",
            Phase::Probing { .. } => "finding",
            Phase::Track { .. } => "tracking",
        }
    }

    /// Start probing: returns the nudge to add to the device's trim.
    pub fn probe(&mut self, peaks: &[Peak]) -> f32 {
        self.phase = Phase::Probing { before: peaks.to_vec() };
        PROBE_MS
    }

    /// A new reading (taken after any change had settled). Returns the
    /// change to make to the device's trim (0 = none).
    pub fn reading(&mut self, peaks: &[Peak]) -> f32 {
        match std::mem::replace(&mut self.phase, Phase::Find) {
            Phase::Find => 0.0,
            Phase::Probing { before } => {
                // The device's echo: one that moved by exactly the nudge
                // (and isn't simply still where an echo was).
                let moved = |p: &Peak| {
                    before.iter().any(|b| (p.lag_ms - (b.lag_ms + PROBE_MS)).abs() <= 0.6)
                        && !before.iter().any(|b| (p.lag_ms - b.lag_ms).abs() <= 0.6)
                };
                let dev = peaks.iter().copied().filter(moved).max_by(|a, b| a.height.total_cmp(&b.height));
                // The host's: the strongest that stayed put.
                let host = peaks
                    .iter()
                    .copied()
                    .filter(|p| Some(*p) != dev && before.iter().any(|b| (p.lag_ms - b.lag_ms).abs() <= 0.6))
                    .max_by(|a, b| a.height.total_cmp(&b.height));
                match (host, dev) {
                    (Some(h), Some(d)) => {
                        self.unheard = 0;
                        self.phase = Phase::Track { host: h.lag_ms, dev: d.lag_ms - PROBE_MS };
                        self.gaps.clear();
                        self.misses = 0;
                    }
                    _ => self.unheard += 1,
                }
                -PROBE_MS // take the nudge back either way
            }
            Phase::Track { host, dev } => {
                let Some(h) = near(peaks, host, TRACK_MS, None) else {
                    return self.miss(host, dev);
                };
                // Its own echo if it has drifted apart, else the shared one.
                let d = near(peaks, dev, TRACK_MS, Some(h)).or_else(|| ((dev - host).abs() <= 2.0).then_some(h));
                let Some(d) = d else {
                    return self.miss(host, dev);
                };
                self.misses = 0;
                self.tracked += 1;
                self.phase = Phase::Track { host: h.lag_ms, dev: d.lag_ms };
                let gap = h.lag_ms - d.lag_ms;
                self.gap = Some(gap);
                self.gaps.push(gap);
                if self.gaps.len() > AGREE_N {
                    self.gaps.remove(0);
                }
                if self.gaps.len() < AGREE_N {
                    return 0.0;
                }
                if self.tracked >= REPROBE_EVERY && self.gaps.iter().all(|g| g.abs() <= DEADBAND_MS) {
                    // Looks in sync: confirm it's really its echo.
                    self.tracked = 0;
                    self.gaps.clear();
                    self.phase = Phase::Find;
                    return 0.0;
                }
                let mut g = self.gaps.clone();
                g.sort_by(f32::total_cmp);
                let mid = g[g.len() / 2];
                if g[g.len() - 1] - g[0] > AGREE_MS || mid.abs() <= DEADBAND_MS {
                    return 0.0;
                }
                let step = mid.clamp(-MAX_STEP_MS, MAX_STEP_MS);
                self.gaps.clear();
                self.corrections += 1;
                // Its echo will move by the step.
                self.phase = Phase::Track { host: h.lag_ms, dev: d.lag_ms + step };
                step
            }
        }
    }

    fn miss(&mut self, host: f32, dev: f32) -> f32 {
        self.misses += 1;
        self.phase = if self.misses >= 4 { Phase::Find } else { Phase::Track { host, dev } };
        if self.misses >= 4 {
            self.gap = None;
            self.misses = 0;
        }
        0.0
    }
}

// ---------------------------------------------------------------------------
// The background worker

/// What the engine says can be checked right now.
#[derive(Default, Clone, Debug)]
pub struct Scene {
    pub net_running: bool,
    /// Host speakers playing (the anchor).
    pub local_outputs: usize,
    pub listeners: Vec<SceneListener>,
    /// When the shared Wi-Fi delay last changed (hub ms).
    pub delay_changed_at: f64,
}

#[derive(Default, Clone, Debug)]
pub struct SceneListener {
    pub key: String,
    pub label: String,
    pub muted: bool,
    /// Dropouts + skips + late packets so far: a change = a hiccup.
    pub trouble: u64,
}

#[derive(Clone, Default, Serialize)]
pub struct DeviceStatus {
    pub key: String,
    pub label: String,
    /// "finding", "tracking", "not heard".
    pub state: String,
    /// + = plays early, ms.
    pub gap_ms: Option<f32>,
    pub trim_ms: f32,
    pub corrections: u32,
}

#[derive(Clone, Default, Serialize)]
pub struct MicSyncStatus {
    pub on: bool,
    /// "off", "waiting", "listening", "paused", "error".
    pub state: String,
    pub message: String,
    pub mic: String,
    /// Hub ms of the last good reading, and ms ago.
    pub last_ok_ago_ms: Option<f64>,
    pub clarity: Option<f32>,
    pub devices: Vec<DeviceStatus>,
}

pub struct MicSync {
    pub status: Mutex<MicSyncStatus>,
    /// Last correlation around its strongest echo, for the debug view:
    /// (hub ms of the reading, lag of the first value, ms per value, values).
    pub curve: Mutex<(f64, f32, f32, Vec<f32>)>,
}

impl MicSync {
    pub fn start(engine: Engine, align: Arc<crate::align::Aligner>) -> Arc<MicSync> {
        let me = Arc::new(MicSync { status: Mutex::new(MicSyncStatus { state: "off".into(), ..Default::default() }), curve: Mutex::new((0.0, 0.0, 0.0, Vec::new())) });
        let m = me.clone();
        std::thread::Builder::new().name("micsync".into()).spawn(move || m.run(engine, align)).expect("spawn micsync");
        me
    }

    fn set(&self, state: &str, message: &str) {
        let mut s = self.status.lock();
        s.state = state.into();
        s.message = message.into();
    }

    fn run(&self, engine: Engine, align: Arc<crate::align::Aligner>) {
        let mut trackers: HashMap<String, Tracker> = HashMap::new();
        let mut mic: Option<(String, cpal::Stream, Arc<Mutex<Rec>>)> = None;
        let mut next_at = 0.0f64;
        let mut settle_until = 0.0f64;
        let mut trouble: HashMap<String, u64> = HashMap::new();
        let mut last_ok = 0.0f64;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let (on, want_mic) = engine.mic_sync_setting();
            let scene = engine.micsync_scene();
            let now = hub_ms();
            {
                let mut s = self.status.lock();
                s.on = on;
                s.mic = want_mic.clone();
                s.last_ok_ago_ms = (last_ok > 0.0).then(|| now - last_ok);
                s.devices = scene
                    .listeners
                    .iter()
                    .map(|l| {
                        let t = trackers.get(&l.key);
                        DeviceStatus {
                            key: l.key.clone(),
                            label: l.label.clone(),
                            state: match t {
                                Some(t) if t.unheard >= 2 && t.state() == "finding" => "not heard".into(),
                                Some(t) => t.state().into(),
                                None => "finding".into(),
                            },
                            gap_ms: t.and_then(|t| t.gap).map(|g| (g * 10.0).round() / 10.0),
                            trim_ms: (engine.mic_trim(&l.key) * 10.0).round() / 10.0,
                            corrections: t.map_or(0, |t| t.corrections),
                        }
                    })
                    .collect();
            }
            if !on {
                if mic.take().is_some() {
                    self.undo_probes(&engine, &mut trackers);
                }
                trackers.clear();
                self.set("off", "");
                continue;
            }
            let aligning = align.status.lock().state == "running";
            let audible: Vec<&SceneListener> = scene.listeners.iter().filter(|l| !l.muted).collect();
            let why_not = if aligning {
                Some(("paused", "Paused while the speakers are being measured."))
            } else if !scene.net_running || audible.is_empty() {
                Some(("waiting", "Waiting for a Wi-Fi device in the room to play."))
            } else if scene.local_outputs == 0 {
                Some(("waiting", "Waiting for a speaker on this PC to play (it's what the others follow)."))
            } else {
                None
            };
            if let Some((state, msg)) = why_not {
                // Free the microphone (and the "in use" icon) while idle.
                if mic.take().is_some() {
                    self.undo_probes(&engine, &mut trackers);
                }
                self.set(state, msg);
                continue;
            }
            // Forget devices that left.
            trackers.retain(|k, _| audible.iter().any(|l| &l.key == k));
            // Microphone.
            if mic.as_ref().is_none_or(|(n, ..)| n != &want_mic) {
                mic = None;
                let name = if want_mic.is_empty() { crate::align::microphones().into_iter().next().unwrap_or_default() } else { want_mic.clone() };
                let rec = Arc::new(Mutex::new(Rec { rate: 48_000, base: 0, samples: Vec::new(), marks: VecDeque::new() }));
                let r2 = rec.clone();
                match crate::align::open_mic(&name, move |m, t| r2.lock().push(m, t)) {
                    Ok((stream, rate)) => {
                        rec.lock().rate = rate;
                        mic = Some((want_mic.clone(), stream, rec));
                        next_at = now + 3500.0; // fill the recording first
                    }
                    Err(e) => {
                        self.set("error", &e);
                        std::thread::sleep(Duration::from_secs(5));
                        continue;
                    }
                }
            }
            if now < next_at {
                continue;
            }
            next_at = now + EVERY_MS;
            let Some((_, _, rec)) = &mic else { continue };
            // A Wi-Fi hiccup, or a delay change, during the stretch makes the
            // reading meaningless.
            let hiccup = audible.iter().any(|l| trouble.get(&l.key).is_some_and(|&t| t != l.trouble));
            for l in &audible {
                trouble.insert(l.key.clone(), l.trouble);
            }
            if now < settle_until || now - scene.delay_changed_at < SETTLE_MS || hiccup {
                continue;
            }
            // The stretch: music for reference time `r0`, heard up to
            // LAG_MAX later, all of it already recorded.
            let r0 = now - WINDOW_MS - LAG_MAX_MS - 250.0;
            let Some(reference) = engine.reference(r0, WINDOW_MS, RATE) else { continue };
            let rms = (reference.iter().map(|v| v * v).sum::<f32>() / reference.len() as f32).sqrt();
            if rms < MIN_REF_RMS {
                self.set("listening", "Waiting for louder music.");
                continue;
            }
            let Some(heard) = rec.lock().slice(r0 + LAG_MIN_MS, WINDOW_MS + LAG_MAX_MS - LAG_MIN_MS, RATE) else { continue };
            let c = correlate(&reference, &heard, RATE);
            let (peaks, clarity) = peaks_of(&c, RATE, LAG_MIN_MS);
            if let Some(p) = peaks.first() {
                let per = 1000.0 / RATE as f32;
                let mid = ((p.lag_ms - LAG_MIN_MS as f32) / per) as usize;
                let (a, b) = (mid.saturating_sub(800), (mid + 800).min(c.len()));
                let rms = (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt();
                *self.curve.lock() = (now, LAG_MIN_MS as f32 + a as f32 * per, per, c[a..b].iter().map(|v| (v / rms * 10.0).round() / 10.0).collect());
            }
            self.status.lock().clarity = Some((clarity * 10.0).round() / 10.0);
            if clarity < MIN_CLARITY {
                crate::diag::log("hub", "micsync_unclear", serde_json::json!({ "clarity": (clarity * 10.0).round() / 10.0 }));
                self.set("listening", "The microphone can't hear the music clearly right now.");
                continue;
            }
            last_ok = now;
            self.set("listening", "");
            // Debugging: measure without changing anything.
            if std::env::var_os("SYNCAUDIO_MICSYNC_WATCH").is_some() {
                continue;
            }
            let mut changed = false;
            // Probe at most one device at a time, so moved echoes are unambiguous.
            let probing = trackers.values().any(|t| matches!(t.phase, Phase::Probing { .. }));
            let mut probe_started = probing;
            for l in &audible {
                let t = trackers.entry(l.key.clone()).or_default();
                let delta = if t.wants_probe() {
                    if probe_started {
                        0.0
                    } else {
                        probe_started = true;
                        t.probe(&peaks)
                    }
                } else {
                    t.reading(&peaks)
                };
                if delta != 0.0 {
                    let trim = engine.mic_trim(&l.key) + delta;
                    engine.set_mic_trim(&l.key, trim);
                    changed = true;
                    crate::diag::log("hub", "micsync_step", serde_json::json!({
                        "output": l.key, "state": t.state(), "deltaMs": (delta * 10.0).round() / 10.0,
                        "trimMs": (trim * 10.0).round() / 10.0, "gapMs": t.gap.map(|g| (g * 10.0).round() / 10.0),
                        "clarity": (clarity * 10.0).round() / 10.0,
                        "peaks": peaks.iter().take(4).map(|p| [ (p.lag_ms * 10.0).round() / 10.0, (p.height * 100.0).round() / 100.0 ]).collect::<Vec<_>>(),
                    }));
                }
            }
            if changed {
                settle_until = now + SETTLE_MS;
            }
        }
    }

    /// The microphone stopped mid-probe: take any nudge back.
    fn undo_probes(&self, engine: &Engine, trackers: &mut HashMap<String, Tracker>) {
        for (k, t) in trackers.iter_mut() {
            if matches!(t.phase, Phase::Probing { .. }) {
                engine.set_mic_trim(k, engine.mic_trim(k) - PROBE_MS);
                t.phase = Phase::Find;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic "music": noise shaped a bit, so it's broadband.
    fn music(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        let mut prev = 0.0f32;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let w = (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
                prev = prev * 0.6 + w;
                prev * 0.3
            })
            .collect()
    }

    /// A room: each (lag ms, gain) speaker plays `src`; mic window starts at
    /// lag0. `src` must start early enough (index = (lag ms + 200) at RATE).
    fn room(src: &[f32], speakers: &[(f32, f32)], lag0: f64, len: usize, noise: f32) -> Vec<f32> {
        let per_ms = RATE as f32 / 1000.0;
        let n = music(len, 99);
        (0..len)
            .map(|k| {
                let t_ms = lag0 as f32 + k as f32 / per_ms;
                let mut v = n[k] * noise;
                for &(lag, g) in speakers {
                    let pos = (t_ms - lag + 200.0) * per_ms;
                    let i = pos.floor() as usize;
                    let f = pos - i as f32;
                    if i + 1 < src.len() {
                        v += g * (src[i] + (src[i + 1] - src[i]) * f);
                    }
                }
                v
            })
            .collect()
    }

    fn setup(speakers: &[(f32, f32)]) -> Vec<Peak> {
        let per_ms = RATE as usize / 1000;
        let src = music(per_ms * 3000, 7);
        let reference = src[200 * per_ms..200 * per_ms + WINDOW_MS as usize * per_ms].to_vec();
        let len = ((WINDOW_MS + LAG_MAX_MS - LAG_MIN_MS) as usize) * per_ms;
        // Pad the source so late lags still have music.
        let mut long = src.clone();
        long.extend(music(per_ms * 2000, 8));
        let heard = room(&long, speakers, LAG_MIN_MS, len, 0.3);
        let (peaks, clarity) = echoes(&reference, &heard, RATE, LAG_MIN_MS);
        assert!(clarity > MIN_CLARITY, "clarity {clarity}");
        peaks
    }

    #[test]
    fn hears_two_speakers_at_their_own_lags() {
        // Host at 120 ms, Wi-Fi device 7.3 ms later and quieter, plus a wall
        // reflection of the host.
        let peaks = setup(&[(120.0, 1.0), (127.3, 0.6), (131.0, 0.25)]);
        let near = |at: f32| peaks.iter().any(|p| (p.lag_ms - at).abs() < 0.2);
        assert!(near(120.0) && near(127.3), "{peaks:?}");
        assert!((peaks[0].lag_ms - 120.0).abs() < 0.2);
    }

    #[test]
    fn noise_alone_is_not_clear() {
        let per_ms = RATE as usize / 1000;
        let reference = music(WINDOW_MS as usize * per_ms, 3);
        let heard = music(((WINDOW_MS + LAG_MAX_MS - LAG_MIN_MS) as usize) * per_ms, 4);
        let (_, clarity) = echoes(&reference, &heard, RATE, LAG_MIN_MS);
        assert!(clarity < MIN_CLARITY, "clarity {clarity}");
    }

    #[test]
    fn reference_returns_what_was_sent_by_time() {
        let mut r = Reference::default();
        let block: Vec<f32> = (0..960).map(|i| (i / 2) as f32).collect(); // 480 frames = 10 ms
        for k in 0..10 {
            r.push(1000.0 + k as f64 * 10.0, &block);
        }
        let got = r.get(1005.0, 20.0, 48_000).unwrap();
        assert_eq!(got.len(), 960);
        assert_eq!(got[0], 240.0); // 5 ms into a block = frame 240
        assert!(r.get(990.0, 10.0, 48_000).is_none()); // before what's remembered
        assert!(r.get(1095.0, 10.0, 48_000).is_none()); // not sent yet
    }

    /// Simulate the loop: the device's echo moves with its trim.
    fn run(tr: &mut Tracker, host: f32, dev_raw: f32, trim: &mut f32, rounds: usize) {
        for _ in 0..rounds {
            let dev = dev_raw + *trim;
            let mut peaks = vec![Peak { lag_ms: host, height: 1.0 }, Peak { lag_ms: host + 4.0, height: 0.3 }];
            if (dev - host).abs() > 0.7 {
                peaks.push(Peak { lag_ms: dev, height: 0.6 });
            }
            let d = if tr.wants_probe() { tr.probe(&peaks) } else { tr.reading(&peaks) };
            *trim += d;
        }
    }

    #[test]
    fn finds_the_device_and_lines_it_up() {
        let mut tr = Tracker::default();
        let mut trim = 0.0;
        // Device 9 ms early.
        run(&mut tr, 120.0, 111.0, &mut trim, 8);
        assert!((trim - 9.0).abs() < 0.01, "trim {trim}");
        assert_eq!(tr.state(), "tracking");
        // It creeps 3 ms late: followed back.
        for step in 1..=6 {
            run(&mut tr, 120.0, 111.0 + step as f32 * 0.5, &mut trim, 1);
        }
        run(&mut tr, 120.0, 114.0, &mut trim, 6);
        assert!((114.0 + trim - 120.0).abs() <= DEADBAND_MS, "trim {trim}");
    }

    #[test]
    fn a_sudden_jump_is_caught_by_the_recheck() {
        let mut tr = Tracker::default();
        let mut trim = 0.0;
        run(&mut tr, 120.0, 120.0, &mut trim, 5);
        // Jumps 3 ms early while sharing the host's echo: looks fine until
        // the periodic re-check nudges it and sees where it really is.
        run(&mut tr, 120.0, 117.0, &mut trim, REPROBE_EVERY as usize + 10);
        assert!((117.0 + trim - 120.0).abs() <= DEADBAND_MS, "trim {trim}");
    }

    #[test]
    fn in_sync_from_the_start_needs_no_change() {
        let mut tr = Tracker::default();
        let mut trim = 0.0;
        run(&mut tr, 120.0, 120.0, &mut trim, 8);
        assert_eq!(trim, 0.0);
        assert_eq!(tr.state(), "tracking");
        assert_eq!(tr.gap, Some(0.0));
    }

    #[test]
    fn a_device_it_cant_hear_is_left_alone() {
        let mut tr = Tracker::default();
        let mut trim = 0.0;
        for _ in 0..6 {
            let peaks = [Peak { lag_ms: 120.0, height: 1.0 }];
            trim += if tr.wants_probe() { tr.probe(&peaks) } else { tr.reading(&peaks) };
        }
        assert_eq!(trim, 0.0); // every probe taken back
        assert!(tr.unheard >= 2);
    }

    #[test]
    fn disagreeing_readings_dont_move_it() {
        let mut tr = Tracker { phase: Phase::Track { host: 120.0, dev: 117.0 }, ..Default::default() };
        let mut total = 0.0;
        for dev in [117.0, 118.9, 116.6] {
            total += tr.reading(&[Peak { lag_ms: 120.0, height: 1.0 }, Peak { lag_ms: dev, height: 0.5 }]);
        }
        assert_eq!(total, 0.0);
    }
}
