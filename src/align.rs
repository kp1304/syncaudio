//! Automatic speaker alignment.
//!
//! The hub plays a short chirp on one output at a time and listens with a
//! microphone on the host. Every chirp is scheduled so that, if the outputs
//! were perfectly aligned, all of them would be heard at the same moment
//! relative to the music. The difference between when a chirp was due and
//! when the microphone actually heard it is that output's extra lateness;
//! the suggested delays cancel those differences out.
//!
//! Timing (see engine.rs, net thread): music that the network mix renders at
//! hub time `r - net_wait` is
//! - rendered by a host device at `r + delay` (then heard after the
//!   device's own latency), and
//! - stamped for Wi-Fi listeners to be heard at `r + local_latency`, which
//!   they play `delay` later.
//!
//! So a chirp for reference time `r` is rendered on a host device at
//! `r + delay`, and sent to a listener for `r + local_latency`. The
//! microphone's own latency is the same for every output and cancels out.

use crate::engine::{hub_ms, AlignTarget, Engine};
use parking_lot::Mutex;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Chirp: 30 ms rising sweep, 1.5 → 6 kHz (easy to find in room noise).
pub const CHIRP_MS: f64 = 30.0;
const F0: f64 = 1500.0;
const F1: f64 = 6000.0;
const LEVEL: f32 = 0.8;
/// Chirps per output. Headphones reach a room microphone only faintly, so
/// several chirps get lost; the ones that agree are used.
const TRIES: usize = 5;
/// Heard chirps must agree this closely (ms) to count as one measurement.
const AGREE_MS: f32 = 30.0;
/// A chirp must stand out this much above the rest of the listening window.
const MIN_CLARITY: f32 = 12.0;

/// The chirp at `rate` samples per second (mono).
pub fn chirp(rate: u32) -> Vec<f32> {
    let n = (CHIRP_MS / 1000.0 * rate as f64).round() as usize;
    let dur = n as f64 / rate as f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / rate as f64;
            let phase = 2.0 * std::f64::consts::PI * (F0 * t + (F1 - F0) * t * t / (2.0 * dur));
            let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (n - 1) as f64).cos();
            (phase.sin() * w) as f32 * LEVEL
        })
        .collect()
}

/// Add chirps starting at absolute frames `starts` into a block of
/// interleaved audio that begins at absolute frame `frame`.
pub fn add_chirp(out: &mut [f32], channels: usize, frame: i64, starts: &[i64], chirp: &[f32]) {
    let n = (out.len() / channels) as i64;
    for &s in starts {
        let from = (s - frame).max(0);
        let to = (s + chirp.len() as i64 - frame).min(n);
        for i in from..to {
            let v = chirp[(frame + i - s) as usize];
            for c in 0..channels {
                out[i as usize * channels + c] += v;
            }
        }
    }
}

/// Find the chirp in `rec` (mono, `rate`): the sample index where it starts,
/// and how clearly it stands out (peak over median), or None if not heard.
#[cfg(test)]
pub fn detect(rec: &[f32], rate: u32) -> Option<(usize, f32)> {
    locate(rec, rate).filter(|&(_, c)| c >= MIN_CLARITY)
}

/// Best match for the chirp in `rec`, however weak: (start, clarity).
pub fn locate(rec: &[f32], rate: u32) -> Option<(usize, f32)> {
    let tpl = chirp(rate);
    if rec.len() < tpl.len() * 2 {
        return None;
    }
    let m = rec.len() - tpl.len();
    let mut corr = vec![0f32; m];
    for (i, c) in corr.iter_mut().enumerate() {
        let mut acc = 0f32;
        for (j, t) in tpl.iter().enumerate() {
            acc += rec[i + j] * t;
        }
        *c = acc.abs();
    }
    let max = corr.iter().cloned().fold(0f32, f32::max);
    if max <= 0.0 {
        return None;
    }
    let mut sorted = corr.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[sorted.len() / 2].max(1e-9);
    let clarity = max / median;
    // The direct sound comes first; echoes come later and may be louder in
    // a small room, so take the first strong peak.
    let first = corr.iter().position(|&c| c >= max * 0.6)?;
    // The correlation ripples at the chirp's pitch: settle on the top of
    // that first peak (within 2 ms).
    let end = (first + (rate as usize / 500).max(1)).min(corr.len());
    let at = (first..end).max_by(|&a, &b| corr[a].total_cmp(&corr[b])).unwrap_or(first);
    Some((at, clarity))
}

/// Automatic delays from saved lags: every connected output with a measured
/// lag waits for the slowest of them. `active` = (output, measured lag) for
/// outputs playing right now; returns the extra delay for each.
pub fn auto_delays(active: &[(String, f32)]) -> std::collections::HashMap<String, f32> {
    let slowest = active.iter().map(|(_, l)| *l).fold(f32::MIN, f32::max);
    active.iter().map(|(n, l)| (n.clone(), ((slowest - l) / 5.0).round() * 5.0)).collect()
}

/// The measurement: the largest group of chirp timings within AGREE_MS of
/// each other (at least two), and its median. A stray match on room noise
/// then can't spoil the chirps that were really heard.
pub fn agree(found: &mut [f32]) -> (Option<f32>, usize) {
    found.sort_by(|a, b| a.total_cmp(b));
    let mut best = (0, 0); // (start, len)
    for i in 0..found.len() {
        let n = found[i..].iter().take_while(|&&x| x - found[i] <= AGREE_MS).count();
        if n > best.1 {
            best = (i, n);
        }
    }
    if best.1 < 2 {
        return (None, best.1.min(found.len()));
    }
    let g = &found[best.0..best.0 + best.1];
    (Some(g[g.len() / 2]), best.1)
}

/// Suggested delays: every output gets `delay + lateness` equal, with the
/// smallest delay at 0 when every output was heard (keeps the overall delay
/// low). `measured` = (current delay, lateness or None).
pub fn propose(measured: &[(f32, Option<f32>)]) -> Vec<Option<f32>> {
    let total = measured.iter().filter_map(|(d, l)| l.map(|l| d + l)).fold(f32::MIN, f32::max);
    if total == f32::MIN {
        return vec![None; measured.len()];
    }
    let mut out: Vec<Option<f32>> = measured.iter().map(|(_, l)| l.map(|l| total - l)).collect();
    if out.iter().all(Option::is_some) {
        let min = out.iter().flatten().cloned().fold(f32::MAX, f32::min);
        for v in out.iter_mut().flatten() {
            *v = ((*v - min) / 5.0).round() * 5.0; // the page's delay step
        }
    } else {
        for v in out.iter_mut().flatten() {
            *v = (*v / 5.0).round() * 5.0;
        }
    }
    out
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct AlignResult {
    pub name: String,
    pub label: String,
    /// Chirps heard out of TRIES.
    pub heard: usize,
    pub tries: usize,
    /// Extra lateness (ms): what the microphone measured beyond the schedule.
    pub late_ms: Option<f32>,
    pub delay_ms: f32,
    pub proposed_ms: Option<f32>,
    /// Loudest sound the microphone picked up while listening (dBFS), and
    /// how clearly the best match stood out (needs MIN_CLARITY): shown when
    /// an output wasn't heard, to tell "too quiet" from "too noisy".
    pub mic_db: Option<f32>,
    pub clarity: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct AlignStatus {
    /// idle | running | done | error
    pub state: String,
    pub message: String,
    /// Chirps played so far / in total.
    pub step: usize,
    pub steps: usize,
    pub mic: String,
    pub results: Vec<AlignResult>,
}

/// Microphone recording with a hub-time estimate for every sample.
struct Recorder {
    rate: u32,
    samples: Vec<f32>,
    /// (samples recorded so far, hub time) at every callback.
    marks: Vec<(usize, f64)>,
}

impl Recorder {
    /// Hub time of sample 0, judged from the callbacks around `at`.
    ///
    /// Each callback says "these samples ended about now", and callbacks
    /// only ever run late, so the earliest such estimate is the best. Only
    /// nearby callbacks count: microphones often deliver a burst of
    /// buffered sound when they start (which would pin the timeline too
    /// early), and their clock drifts a little from the PC's.
    fn t0_near(&self, at: f64) -> f64 {
        let est = |&(n, t): &(usize, f64)| t - n as f64 * 1000.0 / self.rate as f64;
        let near = self.marks.iter().filter(|(_, t)| (at - 1500.0..=at + 2500.0).contains(t)).map(est).fold(f64::INFINITY, f64::min);
        if near.is_finite() { near } else { self.marks.iter().map(est).fold(f64::INFINITY, f64::min) }
    }

    fn slice(&self, from_ms: f64, to_ms: f64) -> (Vec<f32>, f64) {
        let t0 = self.t0_near(from_ms);
        if !t0.is_finite() {
            return (Vec::new(), from_ms);
        }
        let idx = |t: f64| (((t - t0) * self.rate as f64 / 1000.0).max(0.0) as usize).min(self.samples.len());
        let (a, b) = (idx(from_ms), idx(to_ms));
        (self.samples[a..b].to_vec(), t0 + a as f64 * 1000.0 / self.rate as f64)
    }
}

pub struct Aligner {
    pub status: Mutex<AlignStatus>,
    cancel: AtomicBool,
}

impl Aligner {
    pub fn new() -> Arc<Aligner> {
        Arc::new(Aligner { status: Mutex::new(AlignStatus { state: "idle".into(), ..Default::default() }), cancel: AtomicBool::new(false) })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Start measuring with microphone `mic` (an input device name).
    pub fn start(self: &Arc<Self>, engine: Engine, mic: String) -> Result<(), String> {
        {
            let mut st = self.status.lock();
            if st.state == "running" {
                return Err("already measuring".into());
            }
            *st = AlignStatus { state: "running".into(), message: "Starting the microphone…".into(), mic: mic.clone(), ..Default::default() };
        }
        self.cancel.store(false, Ordering::Relaxed);
        let me = self.clone();
        std::thread::Builder::new()
            .name("align".into())
            .spawn(move || {
                let r = me.run(&engine, &mic);
                let mut st = me.status.lock();
                match r {
                    Ok(()) => {
                        st.state = "done".into();
                        let heard = st.results.iter().filter(|r| r.late_ms.is_some()).count();
                        st.message = if heard == 0 {
                            "The microphone didn't hear any chirp. Turn the speakers up, move the microphone closer, or pick another microphone.".into()
                        } else if heard < st.results.len() {
                            "Some outputs weren't heard; they keep their delay.".into()
                        } else {
                            "Measured every output.".into()
                        };
                    }
                    Err(e) => {
                        st.state = "error".into();
                        st.message = e;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn run(&self, engine: &Engine, mic: &str) -> Result<(), String> {
        let targets: Vec<AlignTarget> = engine.align_targets();
        if targets.is_empty() {
            return Err("Nothing to measure: switch on at least one output (or press Play on a device in the room).".into());
        }
        {
            let mut st = self.status.lock();
            st.steps = targets.len() * TRIES;
            st.results = targets
                .iter()
                .map(|t| AlignResult { name: t.name.clone(), label: t.label.clone(), delay_ms: t.delay_ms, tries: TRIES, ..Default::default() })
                .collect();
        }
        // Pause whatever the host is playing, so the chirps are easy to hear.
        let paused: Vec<String> = crate::media::now_playing().apps.into_iter().filter(|a| a.playing).map(|a| a.id).collect();
        for id in &paused {
            let _ = crate::media::action(crate::media::Action::Pause, Some(id));
        }
        let rec = Arc::new(Mutex::new(Recorder { rate: 48_000, samples: Vec::new(), marks: Vec::new() }));
        let r2 = rec.clone();
        let stream = open_mic(mic, move |mono, now| {
            let mut r = r2.lock();
            r.samples.extend_from_slice(mono);
            let n = r.samples.len();
            r.marks.push((n, now));
        })
        .map(|(st, rate)| {
            rec.lock().rate = rate;
            st
        });
        let result = match stream {
            Err(e) => Err(e),
            Ok(_stream) => {
                std::thread::sleep(Duration::from_millis(700)); // let the microphone settle
                self.measure(engine, &targets, &rec)
            }
        };
        for id in &paused {
            let _ = crate::media::action(crate::media::Action::Play, Some(id));
        }
        result
    }

    fn measure(&self, engine: &Engine, targets: &[AlignTarget], rec: &Arc<Mutex<Recorder>>) -> Result<(), String> {
        let local_lat = engine.local_latency_ms() as f64;
        let mut late: Vec<Option<f32>> = Vec::new();
        for (ti, t) in targets.iter().enumerate() {
            let mut found = Vec::new();
            for k in 0..TRIES {
                if self.cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled.".into());
                }
                {
                    let mut st = self.status.lock();
                    st.step = ti * TRIES + k + 1;
                    st.message = format!("Listening for {}…", t.label);
                }
                let r = hub_ms() + 400.0;
                let delay = t.delay_ms as f64;
                let due = match &t.listener {
                    None => {
                        engine.click_local(&t.name, r + delay);
                        r + delay
                    }
                    Some(id) => {
                        engine.click_listener(id, r + local_lat);
                        r + local_lat + delay
                    }
                };
                // Bluetooth and TVs can add a few hundred ms: listen long enough.
                let (from, to) = (due - 300.0, due + 1200.0);
                while hub_ms() < to + 50.0 {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let (seg, seg_t0, rate) = {
                    let r = rec.lock();
                    let (s, t0) = r.slice(from, to);
                    (s, t0, r.rate)
                };
                let peak = seg.iter().fold(0f32, |m, x| m.max(x.abs()));
                let db = 20.0 * peak.max(1e-6).log10();
                let best = locate(&seg, rate);
                {
                    let mut st = self.status.lock();
                    let res = &mut st.results[ti];
                    res.mic_db = Some(res.mic_db.map_or(db, |d| d.max(db)).round());
                    if let Some((_, c)) = best {
                        res.clarity = Some(res.clarity.map_or(c, |x| x.max(c)));
                    }
                }
                let late = best.map(|(i, _)| (seg_t0 + i as f64 * 1000.0 / rate as f64 - r - delay).round());
                crate::diag::log("hub", "align_try", serde_json::json!({
                    "output": t.name, "samples": seg.len(), "micDb": db.round(),
                    "clarity": best.map(|b| (b.1 * 10.0).round() / 10.0), "lateMs": late,
                }));
                // A match at the very edge of the window is a chirp cut in
                // half, not a reliable time.
                let edge = (rate as usize) / 200; // 5 ms
                if let Some((i, _)) = best.filter(|&(i, c)| c >= MIN_CLARITY && i > edge) {
                    let heard_at = seg_t0 + i as f64 * 1000.0 / rate as f64;
                    found.push((heard_at - r - delay) as f32);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            let (l, agreeing) = agree(&mut found);
            late.push(l);
            let mut st = self.status.lock();
            st.results[ti].heard = agreeing;
            st.results[ti].late_ms = l.map(|v| v.round());
        }
        let measured: Vec<(f32, Option<f32>)> = targets.iter().zip(&late).map(|(t, l)| (t.delay_ms, *l)).collect();
        let proposal = propose(&measured);
        let mut st = self.status.lock();
        for (r, p) in st.results.iter_mut().zip(proposal) {
            r.proposed_ms = p;
        }
        Ok(())
    }
}

/// A running microphone stream; dropping it stops the microphone.
#[cfg(target_os = "linux")]
pub type MicStream = crate::pulse::Stream;
#[cfg(not(target_os = "linux"))]
pub type MicStream = cpal::Stream;

/// Microphones on the host.
#[cfg(target_os = "linux")]
pub fn microphones() -> Vec<String> {
    crate::pulse::list().map(|d| d.inputs.into_iter().map(|i| i.label).collect()).unwrap_or_default()
}

/// Microphones on the host.
#[cfg(not(target_os = "linux"))]
pub fn microphones() -> Vec<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    cpal::default_host().input_devices().map(|d| d.filter_map(|x| x.name().ok()).collect()).unwrap_or_default()
}

/// Open microphone `name`; `push` gets every block of mono samples with the
/// hub time it arrived. Returns the stream (keep it alive) and its rate.
#[cfg(target_os = "linux")]
pub fn open_mic(name: &str, mut push: impl FnMut(&[f32], f64) + Send + 'static) -> Result<(MicStream, u32), String> {
    if crate::pulse::find(name, false).is_none() {
        let _ = crate::pulse::list(); // refresh: it may have just been plugged in
    }
    let dev = crate::pulse::find(name, false).ok_or_else(|| format!("Microphone \"{name}\" not found."))?;
    let mut mono: Vec<f32> = Vec::new();
    let take = move |data: &[f32]| {
        let now = hub_ms();
        mono.clear();
        mono.extend(data.chunks_exact(2).map(|f| (f[0] + f[1]) / 2.0));
        // This block's last sample was captured about now (plus a fixed
        // microphone latency, which cancels out).
        push(&mono, now);
    };
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (stream, rate, _) =
        crate::pulse::capture(&dev.id, dev.rate, take, failed).map_err(|e| format!("Can't open the microphone: {e:#}"))?;
    Ok((stream, rate))
}

/// Open microphone `name`; `push` gets every block of mono samples with the
/// hub time it arrived. Returns the stream (keep it alive) and its rate.
#[cfg(not(target_os = "linux"))]
pub fn open_mic(name: &str, mut push: impl FnMut(&[f32], f64) + Send + 'static) -> Result<(MicStream, u32), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let dev = host
        .input_devices()
        .map_err(|e| e.to_string())?
        .find(|d| d.name().is_ok_and(|n| n == name))
        .ok_or_else(|| format!("Microphone \"{name}\" not found."))?;
    let cfg = dev.default_input_config().map_err(|e| format!("Can't use the microphone: {e}"))?;
    let rate = cfg.sample_rate().0;
    let ch = cfg.channels() as usize;
    let mut mono: Vec<f32> = Vec::new();
    let mut take = move |data: &mut dyn Iterator<Item = f32>| {
        let now = hub_ms();
        mono.clear();
        let all: Vec<f32> = data.collect();
        mono.extend(all.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
        // This callback's last sample was captured about now (plus a fixed
        // microphone latency, which cancels out).
        push(&mono, now);
    };
    let err = |e| eprintln!("microphone error: {e}");
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => dev.build_input_stream(&cfg.config(), move |d: &[f32], _: &_| take(&mut d.iter().copied()), err, None),
        cpal::SampleFormat::I16 => {
            dev.build_input_stream(&cfg.config(), move |d: &[i16], _: &_| take(&mut d.iter().map(|&x| x as f32 / 32768.0)), err, None)
        }
        other => return Err(format!("Unsupported microphone format {other:?}")),
    }
    .map_err(|e| format!("Can't open the microphone: {e}"))?;
    stream.play().map_err(|e| format!("Can't start the microphone: {e}"))?;
    Ok((stream, rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_chirp_in_noise_at_the_right_place() {
        let rate = 48_000;
        let mut rec: Vec<f32> = (0..rate as usize).map(|i| ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.1).collect();
        let c = chirp(rate);
        let at = 20_000;
        for (j, v) in c.iter().enumerate() {
            rec[at + j] += v * 0.3; // quieter than played, as through a room
        }
        let (i, clarity) = detect(&rec, rate).expect("heard");
        assert!((i as i64 - at as i64).abs() <= 2, "found at {i}");
        assert!(clarity > MIN_CLARITY);
    }

    #[test]
    fn silence_and_noise_are_not_a_chirp() {
        let rate = 48_000;
        let noise: Vec<f32> = (0..rate as usize).map(|i| ((i * 7919 % 1000) as f32 / 1000.0 - 0.5) * 0.1).collect();
        assert!(detect(&noise, rate).is_none());
        assert!(detect(&vec![0.0; 30_000], rate).is_none());
    }

    #[test]
    fn first_arrival_beats_a_louder_echo() {
        let rate = 48_000;
        let mut rec = vec![0f32; 30_000];
        let c = chirp(rate);
        for (j, v) in c.iter().enumerate() {
            rec[5_000 + j] += v * 0.5;
            rec[5_600 + j] += v * 0.7; // echo 12 ms later, louder
        }
        assert_eq!(detect(&rec, rate).unwrap().0, 5_000);
    }

    #[test]
    fn chirps_span_blocks_exactly() {
        let c = chirp(48_000);
        let mut whole = vec![0f32; 4000 * 2];
        add_chirp(&mut whole, 2, 0, &[100], &c);
        // Same chirp rendered in 480-frame blocks.
        let mut parts = Vec::new();
        for b in 0..(4000 / 480 + 1) {
            let mut blk = vec![0f32; 480 * 2];
            add_chirp(&mut blk, 2, b as i64 * 480, &[100], &c);
            parts.extend(blk);
        }
        assert_eq!(&parts[..whole.len()], &whole[..]);
    }

    #[test]
    fn others_follow_the_headphones_and_come_back() {
        let hp = ("Headphones".to_string(), 187.0);
        let mac = ("net:mac".to_string(), 42.0);
        let mon = ("Monitor".to_string(), 20.0);
        // Headphones connected: everyone waits for them.
        let d = auto_delays(&[hp.clone(), mac.clone(), mon.clone()]);
        assert_eq!((d["Headphones"], d["net:mac"], d["Monitor"]), (0.0, 145.0, 165.0));
        // Headphones gone: back to lining up with each other only.
        let d = auto_delays(&[mac, mon]);
        assert_eq!((d["net:mac"], d["Monitor"]), (0.0, 20.0));
    }

    #[test]
    fn stray_matches_dont_spoil_the_real_ones() {
        // Your headphones, run 3: two noise matches, one real; plus two more real.
        assert_eq!(agree(&mut [-296.0, 187.0, -297.0, 190.0, 186.0]), (Some(187.0), 3));
        // Noise only: nothing agrees.
        assert_eq!(agree(&mut [494.0, -280.0, 869.0]).0, None);
        // A single heard chirp isn't enough.
        assert_eq!(agree(&mut [187.0]).0, None);
    }

    #[test]
    fn proposal_lines_everything_up() {
        // A: delay 0, 80 ms late. B: delay 0, 20 ms late. C: delay 100, 10 ms late.
        let p = propose(&[(0.0, Some(80.0)), (0.0, Some(20.0)), (100.0, Some(10.0))]);
        let p: Vec<f32> = p.into_iter().map(Option::unwrap).collect();
        // delay + lateness equal for all; smallest delay 0.
        assert_eq!(p, vec![0.0, 60.0, 70.0]);
        // An output not heard keeps its delay and nothing is shifted down.
        let p = propose(&[(0.0, Some(80.0)), (50.0, None), (0.0, Some(20.0))]);
        assert_eq!(p, vec![Some(80.0 - 80.0 + 0.0), None, Some(60.0)]);
    }
}
