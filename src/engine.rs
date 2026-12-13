//! Audio engine: captures any number of sources (what an output device is
//! playing, via WASAPI loopback on Windows or a PulseAudio/PipeWire monitor
//! on Linux, or an input device like a mic / line-in) and plays their mix on
//! any number of output devices.
//!
//! Every (source, output) pair has its own `Sink` lane, so each pair gets its
//! own resampling and clock-drift correction; the output adds its lanes up.
//!
//! cpal streams can't move between threads on Windows, so one dedicated thread
//! owns every stream. The web server talks to it through `Engine`.

use crate::settings::{LaneSettings, OutputSettings, Settings, SourceSettings, DEFAULT_LOOPBACK};
use crate::sink::{shared, Frame, Shared32, Sink, SinkStats};
use anyhow::{anyhow, Result};
#[cfg(not(target_os = "linux"))]
use anyhow::Context;
#[cfg(not(target_os = "linux"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "linux"))]
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

pub enum Cmd {
    SetSource(String, SourceSettings),
    SetOutput(String, OutputSettings),
    SetMaster { volume: f32, muted: bool },
    SetBoost(bool),
    SetExtraBoost(bool),
    SetLimiter(bool),
    SetQuality { high: bool },
    /// Make this source the master source (timing and loudness are preserved).
    SetMasterSource(String),
    /// Volume/delay of a secondary source on one output, relative to the master.
    SetLane { output: String, key: String, lane: LaneSettings },
    /// Re-check everything now (a listener joined/left, network delay changed).
    Refresh,
    SetListenerName { id: String, name: String },
    /// A listener changed its own volume (from the phone app).
    SetListenerVolume { id: String, volume: f32, muted: bool },
    /// Switch a network connection on/off for other devices.
    SetNetwork { name: String, on: bool },
    /// Keep a far-away listener in sync with the room (see OutputSettings).
    SetForceSync { name: String, on: bool },
    /// Save measured lags (automatic alignment); their outputs' own delay
    /// goes back to 0, since the lags now line them up.
    SetMeasured(Vec<(String, f32)>),
    SetAutoAlign(bool),
    /// Background microphone check mode ("off", "measure", "auto"), with
    /// this microphone (empty = keep).
    SetMicSync { mode: String, mic: String },
    SetExperimental(bool),
    /// Forget an output's measured lag.
    ForgetMeasured(String),
    /// Linux: keep this PC's own speakers in sync too (localsync.rs).
    SetLocalSync(bool),
}

/// Pseudo-output that mixes for all Wi-Fi listeners.
pub const NET_OUT: &str = "@net";
/// Audio kept queued per Wi-Fi device (10 ms blocks): 4 s, so a brief Wi-Fi
/// stall delays its sound instead of cutting it (the player catches up).
const NET_QUEUE_BLOCKS: usize = 400;
/// Wi-Fi listeners' outputs are keyed `net:<listener id>`.
pub fn listener_key(id: &str) -> String {
    format!("net:{id}")
}

/// Output delays may be negative (relative to the others), down to this.
pub const MIN_DELAY_MS: f32 = -1000.0;
pub const MAX_DELAY_MS: f32 = 2000.0;

/// Highest volume when boost is on / off.
pub const BOOST_MAX: f32 = 1.5;
pub const EXTRA_BOOST_MAX: f32 = 4.0;
pub const NORMAL_MAX: f32 = 1.0;

pub fn max_volume(s: &Settings) -> f32 {
    match (s.allow_boost, s.extra_boost) {
        (true, true) => EXTRA_BOOST_MAX,
        (true, false) => BOOST_MAX,
        _ => NORMAL_MAX,
    }
}

fn start_instant() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now)
}

/// Milliseconds since the program started (for "recently clipped" meters).
fn now_ms() -> u64 {
    start_instant().elapsed().as_millis() as u64
}

/// The hub clock every listener syncs to, in ms (sub-millisecond precision).
pub fn hub_ms() -> f64 {
    start_instant().elapsed().as_secs_f64() * 1000.0
}

/// A connected Wi-Fi listener.
#[derive(Clone, Default)]
struct Listener {
    /// Open connections (a page reload can briefly overlap).
    conns: usize,
    stats: crate::net::ListenerStats,
    /// Far away (mobile data, internet): plays with its own extra delay
    /// instead of in sync with the room (see net::adapt_far).
    far: bool,
    /// That extra delay (ms) and when it last changed (hub ms).
    far_ms: f32,
    far_changed: f64,
}

#[derive(Clone, Serialize)]
pub struct ListenerInfo {
    pub playing: bool,
    pub rtt_ms: f32,
    pub margin_ms: f32,
    pub output_latency_ms: f32,
    pub underruns: u32,
    pub jumps: u32,
    /// Far away: not kept in sync with the room, plays `far_ms` later.
    pub far: bool,
    pub far_ms: f32,
    pub force_sync: bool,
}

/// What a listener needs to know to play (sent to it every second).
#[derive(Clone, Serialize)]
pub struct ListenerConfig {
    pub enabled: bool,
    pub volume: f32,
    pub muted: bool,
    /// This listener's own extra delay; it adds this when scheduling.
    pub delay_ms: f32,
    pub net_delay_ms: f32,
    pub name: String,
}

/// Output meters written by the output thread.
#[derive(Default)]
struct OutMeters {
    /// now_ms() of the last block that clipped / was limited (0 = never).
    last_clip: std::sync::atomic::AtomicU64,
    last_limit: std::sync::atomic::AtomicU64,
}

fn recent(t: &std::sync::atomic::AtomicU64) -> bool {
    let t = t.load(Ordering::Relaxed);
    t != 0 && now_ms().saturating_sub(t) < 1500
}

#[derive(Clone, Serialize)]
pub struct SourceInfo {
    pub key: String,
    /// "loopback" (what an output device plays) or "input" (mic / line-in).
    pub kind: &'static str,
    /// Device this source captures (for the default entry: the current default).
    pub device: String,
    pub is_default_entry: bool,
    pub is_master: bool,
    pub enabled: bool,
    pub volume: f32,
    pub muted: bool,
    pub running: bool,
    pub error: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub level: f32,
    /// How many times louder this source can go before clipping (recent peaks).
    pub headroom: Option<f32>,
}

#[derive(Clone, Serialize)]
pub struct OutputInfo {
    pub name: String,
    /// What to show (device name, or the listener's name).
    pub label: String,
    /// "device" (on this PC) or "network" (a Wi-Fi listener).
    pub kind: &'static str,
    pub net: Option<ListenerInfo>,
    pub is_default: bool,
    /// Being captured as a source, so it can't also be an output (echo).
    pub is_source: bool,
    pub enabled: bool,
    pub volume: f32,
    pub muted: bool,
    pub delay_ms: f32,
    /// Measured lag (automatic alignment) and the delay it adds right now.
    pub measured_ms: Option<f32>,
    pub auto_delay_ms: f32,
    /// Fine trim from the background microphone check.
    pub mic_trim_ms: f32,
    pub running: bool,
    pub error: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub underruns: u64,
    pub stats: SinkStats,
    /// Distorting right now (limiter off and the mix went over full scale).
    pub clipping: bool,
    /// The soft limiter is turning loud peaks down right now.
    pub limiting: bool,
    /// Secondary sources on this output (only when 2+ sources are on).
    pub extras: Vec<ExtraInfo>,
}

#[derive(Clone, Serialize)]
pub struct ExtraInfo {
    pub key: String,
    pub device: String,
    pub volume: f32,
    pub delay_ms: f32,
}

#[derive(Clone, Serialize)]
pub struct Snapshot {
    /// Key of the master source, if any source is on.
    pub master_source: Option<String>,
    /// Extra delay added to everything so no source has to play "early".
    /// Measured lags are in use (see Settings::auto_align).
    pub auto_align: bool,
    /// Experimental features shown; microphone check mode and microphone.
    pub experimental: bool,
    pub mic_sync_mode: String,
    pub mic_sync_mic: String,
    pub global_offset_ms: f32,
    pub sources: Vec<SourceInfo>,
    pub outputs: Vec<OutputInfo>,
    pub base_latency_ms: f64,
    pub master_volume: f32,
    pub master_muted: bool,
    pub allow_boost: bool,
    pub max_volume: f32,
    pub extra_boost: bool,
    pub limiter: bool,
    pub high_quality: bool,
    /// Current auto-adapted Wi-Fi delay (applies while listeners are playing).
    pub net_delay_ms: f32,
    pub net_active: bool,
    /// Linux only: "sync this PC's speakers" (None elsewhere).
    pub local_sync: Option<LocalSyncInfo>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LocalSyncInfo {
    pub on: bool,
    /// The speaker it plays through (its label, as on its output card).
    pub speaker: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Default)]
struct Devices {
    outputs: Vec<String>,
    inputs: Vec<String>,
    default_output: Option<String>,
}

#[derive(Clone, Default)]
struct SrcStatus {
    device: String,
    running: bool,
    error: Option<String>,
    rate: u32,
    channels: u16,
}

struct SharedState {
    settings: Mutex<Settings>,
    devices: Mutex<Devices>,
    src_status: Mutex<HashMap<String, SrcStatus>>,
    /// Per output: (sample rate, channels, last error).
    out_status: Mutex<HashMap<String, (u32, u16, Option<String>)>>,
    /// Lanes of each running output, for stats.
    out_lanes: Mutex<HashMap<String, Vec<Arc<Sink>>>>,
    /// Loopback devices currently used as sources.
    captured: Mutex<HashSet<String>>,
    levels: Mutex<HashMap<String, Shared32>>,
    /// Recent peak per source (decaying hold), for the headroom readout.
    peaks: Mutex<HashMap<String, Shared32>>,
    meters: Mutex<HashMap<String, Arc<OutMeters>>>,
    limiter_on: Arc<AtomicBool>,
    high_quality: Arc<AtomicBool>,
    /// Effective master gain (0 when muted), shared by every lane.
    master: Shared32,
    master_key: Mutex<Option<String>>,
    global_offset: Shared32,
    /// Packets for Wi-Fi listeners.
    net_tx: tokio::sync::broadcast::Sender<crate::net::NetPacket>,
    listeners: Mutex<HashMap<String, Listener>>,
    /// Auto-adapted network delay (ms) and when it last changed (hub ms).
    net_delay: Shared32,
    net_delay_changed: Mutex<f64>,
    /// Smallest margin any in-sync listener reported since the delay changed.
    net_worst_since: Mutex<f32>,
    /// The network mix is running (local outputs then wait `net_delay` too).
    net_active: Arc<AtomicBool>,
    /// Measured output latency of each local output (ms).
    out_latency: Mutex<HashMap<String, Shared32>>,
    /// Alignment test chirps waiting to be played, per local output: hub
    /// time (ms) at which the chirp is to be *rendered* (see align.rs).
    clicks: Mutex<HashMap<String, Vec<f64>>>,
    /// Extra delay per output from saved measured lags (see align::auto_delays).
    auto_extra: Mutex<HashMap<String, f32>>,
    /// Fine trim per Wi-Fi output from the background microphone check
    /// (see micsync.rs), added on top of everything else.
    mic_trim: Mutex<HashMap<String, f32>>,
    /// What the network mix sent lately, by reference time (see micsync.rs).
    reference: Mutex<crate::micsync::Reference>,
    /// Alignment chirps for Wi-Fi listeners: (listener id, hub hear-at ms).
    listener_clicks: tokio::sync::broadcast::Sender<(String, f64)>,
    /// Why "sync this PC's speakers" couldn't be switched (Linux).
    local_sync_error: Mutex<Option<String>>,
}

/// An output that automatic alignment can measure.
#[derive(Clone, Debug)]
pub struct AlignTarget {
    /// Output key (device name, or `net:<id>`).
    pub name: String,
    pub label: String,
    /// Wi-Fi listener id, or None for a device on the host.
    pub listener: Option<String>,
    /// Its current delay setting (ms).
    pub delay_ms: f32,
}

/// The master source: the chosen one if it's on, else the first one that's on
/// ("Windows default" first).
pub fn effective_master(s: &Settings) -> Option<String> {
    if let Some(m) = &s.master_source {
        if s.sources.get(m).map(|c| c.enabled).unwrap_or(false) {
            return Some(m.clone());
        }
    }
    let mut on: Vec<&String> = s.sources.iter().filter(|(_, c)| c.enabled).map(|(k, _)| k).collect();
    on.sort_by_key(|k| *k != DEFAULT_LOOPBACK);
    on.first().map(|k| (*k).clone())
}

fn gain(volume: f32, muted: bool) -> f32 {
    if muted { 0.0 } else { volume }
}

#[derive(Clone)]
pub struct Engine {
    sh: Arc<SharedState>,
    tx: Sender<Cmd>,
}

impl Engine {
    pub fn start(settings: Settings) -> Engine {
        let limiter_initial = settings.allow_boost && settings.limiter;
        let hq_initial = settings.high_quality;
        let sh = Arc::new(SharedState {
            master: shared(gain(settings.master_volume, settings.master_muted)),
            settings: Mutex::new(settings),
            devices: Mutex::new(Devices::default()),
            src_status: Mutex::new(HashMap::new()),
            out_status: Mutex::new(HashMap::new()),
            out_lanes: Mutex::new(HashMap::new()),
            captured: Mutex::new(HashSet::new()),
            levels: Mutex::new(HashMap::new()),
            peaks: Mutex::new(HashMap::new()),
            meters: Mutex::new(HashMap::new()),
            limiter_on: Arc::new(AtomicBool::new(limiter_initial)),
            high_quality: Arc::new(AtomicBool::new(hq_initial)),
            master_key: Mutex::new(None),
            global_offset: shared(0.0),
            net_tx: tokio::sync::broadcast::channel(NET_QUEUE_BLOCKS / crate::net::BATCH).0,
            listeners: Mutex::new(HashMap::new()),
            net_delay: shared(crate::net::DELAY_START),
            net_delay_changed: Mutex::new(0.0),
            net_worst_since: Mutex::new(f32::INFINITY),
            net_active: Arc::new(AtomicBool::new(false)),
            out_latency: Mutex::new(HashMap::new()),
            clicks: Mutex::new(HashMap::new()),
            auto_extra: Mutex::new(HashMap::new()),
            mic_trim: Mutex::new(HashMap::new()),
            reference: Mutex::new(crate::micsync::Reference::default()),
            listener_clicks: tokio::sync::broadcast::channel(64).0,
            local_sync_error: Mutex::new(None),
        });
        // Linux: set the speakers up again (after a restart), or undo what a
        // crash left behind.
        #[cfg(target_os = "linux")]
        {
            let mut st = sh.settings.lock();
            let want = st.local_sync;
            if want || st.local_sync_speaker.is_some() {
                let r = local_sync(&mut st, want);
                *sh.local_sync_error.lock() = r.err();
                st.save();
            }
        }
        let (tx, rx) = channel();
        let s = sh.clone();
        std::thread::Builder::new()
            .name("audio-engine".into())
            .spawn(move || Worker::new(s).run(rx))
            .expect("spawn audio thread");
        Engine { sh, tx }
    }

    /// Before quitting: put the PC's speakers back as the default (the
    /// setting stays on, for next time).
    pub fn shutdown(&self) {
        #[cfg(target_os = "linux")]
        {
            let st = self.sh.settings.lock();
            if st.local_sync {
                if let Err(e) = crate::localsync::disable(st.local_sync_speaker.as_deref()) {
                    eprintln!("couldn't put the speakers back: {e:#}");
                }
            }
        }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    /// Outputs alignment can measure: running devices on the host, and
    /// Wi-Fi listeners that are playing in the room (not far away).
    pub fn align_targets(&self) -> Vec<AlignTarget> {
        let st = self.sh.settings.lock();
        let status = self.sh.out_status.lock();
        let mut out = Vec::new();
        for (name, o) in &st.outputs {
            if !o.enabled || name == NET_OUT {
                continue;
            }
            if let Some(id) = name.strip_prefix("net:") {
                let l = self.sh.listeners.lock();
                if l.get(id).is_some_and(|x| x.stats.playing && !x.far) {
                    let label = st.listener_names.get(id).cloned().filter(|n| !n.is_empty()).unwrap_or_else(|| "Wi-Fi device".into());
                    out.push(AlignTarget { name: name.clone(), label: format!("Wi-Fi · {label}"), listener: Some(id.to_string()), delay_ms: o.delay_ms });
                }
            } else if status.get(name).is_some_and(|(_, _, err)| err.is_none()) {
                out.push(AlignTarget { name: name.clone(), label: name.clone(), listener: None, delay_ms: o.delay_ms });
            }
        }
        out
    }

    /// Play a test chirp on a device on the host, rendered at hub time `at`.
    pub fn click_local(&self, name: &str, at: f64) {
        self.sh.clicks.lock().entry(name.to_string()).or_default().push(at);
    }

    /// Ask a Wi-Fi listener to play a test chirp at hub hear-time `at`.
    pub fn click_listener(&self, id: &str, at: f64) {
        let _ = self.sh.listener_clicks.send((id.to_string(), at));
    }

    pub fn listener_clicks(&self) -> tokio::sync::broadcast::Receiver<(String, f64)> {
        self.sh.listener_clicks.subscribe()
    }

    /// What the background microphone check can work with right now.
    pub fn micsync_scene(&self) -> crate::micsync::Scene {
        // Each lock on its own first, then the same order as align_targets.
        let mut scene = crate::micsync::Scene {
            net_running: self.sh.out_lanes.lock().contains_key(NET_OUT),
            delay_changed_at: *self.sh.net_delay_changed.lock(),
            ..Default::default()
        };
        let st = self.sh.settings.lock();
        let status = self.sh.out_status.lock();
        let listeners = self.sh.listeners.lock();
        for (name, o) in &st.outputs {
            if !o.enabled || name == NET_OUT {
                continue;
            }
            match name.strip_prefix("net:") {
                Some(id) => {
                    if let Some(l) = listeners.get(id).filter(|l| l.stats.playing && !l.far) {
                        scene.listeners.push(crate::micsync::SceneListener {
                            key: name.clone(),
                            label: st.listener_names.get(id).cloned().filter(|n| !n.is_empty()).unwrap_or_else(|| "Wi-Fi device".into()),
                            muted: o.muted || o.volume < 0.05,
                            trouble: l.stats.underruns as u64 + l.stats.jumps as u64 + l.stats.late as u64,
                        });
                    }
                }
                None => {
                    if !o.muted && status.get(name).is_some_and(|(_, _, err)| err.is_none()) {
                        scene.local_outputs += 1;
                    }
                }
            }
        }
        scene
    }

    /// Mono audio the network mix sent for reference times
    /// `from..from + len_ms`, at `rate` Hz; None if not (all) remembered.
    pub fn reference(&self, from: f64, len_ms: f64, rate: u32) -> Option<Vec<f32>> {
        self.sh.reference.lock().get(from, len_ms, rate)
    }

    /// Background microphone check: (mode, microphone name).
    pub fn mic_sync_setting(&self) -> (String, String) {
        let st = self.sh.settings.lock();
        let mode = if st.experimental { st.mic_sync_mode.clone() } else { "off".into() };
        (mode, st.mic_sync_mic.clone())
    }

    /// Current fine trim of a Wi-Fi output (ms).
    pub fn mic_trim(&self, key: &str) -> f32 {
        self.sh.mic_trim.lock().get(key).copied().unwrap_or(0.0)
    }

    /// Set the fine trim of a Wi-Fi output; the device glides there.
    pub fn set_mic_trim(&self, key: &str, ms: f32) {
        let ms = ms.clamp(-crate::micsync::MAX_TRIM_MS, crate::micsync::MAX_TRIM_MS);
        if ms == 0.0 {
            self.sh.mic_trim.lock().remove(key);
        } else {
            self.sh.mic_trim.lock().insert(key.to_string(), ms);
        }
    }

    /// The hub's estimate of local output latency, which network
    /// timestamps include (see the net thread).
    pub fn local_latency_ms(&self) -> f32 {
        let m = self.sh.out_latency.lock();
        let v: Vec<f32> = m.values().map(|x| x.get()).filter(|x| *x > 0.0).collect();
        if v.is_empty() { 20.0 } else { v.iter().sum::<f32>() / v.len() as f32 }
    }

    /// A Wi-Fi listener connected: register it and hand it the packet stream.
    pub fn listener_connect(&self, id: &str, name: &str) -> tokio::sync::broadcast::Receiver<crate::net::NetPacket> {
        let rx = self.sh.net_tx.subscribe();
        self.sh.listeners.lock().entry(id.to_string()).or_default().conns += 1;
        {
            let mut st = self.sh.settings.lock();
            let key = listener_key(id);
            if !st.outputs.contains_key(&key) {
                // New listeners play straight away.
                st.outputs.insert(key, OutputSettings { enabled: true, ..Default::default() });
            }
            if !name.is_empty() {
                st.listener_names.insert(id.to_string(), name.to_string());
            }
            st.save();
        }
        self.send(Cmd::Refresh);
        rx
    }

    /// Per output (including the Wi-Fi mix "@net"): total dropouts, refills
    /// and resyncs of its lanes, for diagnostics.
    pub fn sink_counters(&self) -> Vec<(String, u64, u64, u64)> {
        self.sh
            .out_lanes
            .lock()
            .iter()
            .map(|(name, lanes)| {
                let sum = |f: fn(&Sink) -> &std::sync::atomic::AtomicU64| {
                    lanes.iter().map(|s| f(s).load(Ordering::Relaxed)).sum::<u64>()
                };
                (name.clone(), sum(|s| &s.underruns), sum(|s| &s.refills), sum(|s| &s.resyncs))
            })
            .collect()
    }

    /// The user's network on/off choices.
    pub fn network_choices(&self) -> std::collections::BTreeMap<String, bool> {
        self.sh.settings.lock().networks.clone()
    }

    pub fn listener_disconnect(&self, id: &str) {
        let mut l = self.sh.listeners.lock();
        if let Some(x) = l.get_mut(id) {
            x.conns = x.conns.saturating_sub(1);
            if x.conns == 0 {
                l.remove(id);
            }
        }
        drop(l);
        self.send(Cmd::Refresh);
    }

    /// A listener's periodic report; adapts the network delay.
    pub fn listener_report(&self, id: &str, stats: crate::net::ListenerStats) {
        let now = hub_ms();
        let forced_ids: HashSet<String> = self
            .sh
            .settings
            .lock()
            .outputs
            .iter()
            .filter(|(_, o)| o.force_sync)
            .filter_map(|(k, _)| k.strip_prefix("net:").map(str::to_string))
            .collect();
        let forced;
        let reports: Vec<crate::net::ListenerStats> = {
            let mut l = self.sh.listeners.lock();
            if let Some(x) = l.get_mut(id) {
                let was = x.far;
                x.far = crate::net::is_far(was, stats.rtt_ms);
                if x.far && !was {
                    // Just found to be far: start with a generous buffer right
                    // away instead of stuttering while it grows.
                    x.far_ms = crate::net::FAR_START_MS;
                    x.far_changed = now;
                    crate::diag::log(&format!("listener:{id}"), "far_away", serde_json::json!({ "rttMs": stats.rtt_ms.round(), "extraMs": x.far_ms }));
                } else if x.far {
                    let next = crate::net::adapt_far(x.far_ms, &stats, (now - x.far_changed) / 1000.0);
                    if (next - x.far_ms).abs() > 0.5 {
                        crate::diag::log(&format!("listener:{id}"), "far_delay_change", serde_json::json!({ "was": x.far_ms.round(), "to": next.round(), "marginMs": stats.min_margin_ms.round() }));
                        x.far_ms = next;
                        x.far_changed = now;
                    }
                } else if was {
                    crate::diag::log(&format!("listener:{id}"), "near_again", serde_json::json!({ "rttMs": stats.rtt_ms.round() }));
                }
                x.stats = stats;
            }
            // Far listeners don't make the room wait for them, unless the
            // user chose "force sync" for that device.
            forced = l.iter().any(|(k, x)| x.far && forced_ids.contains(k));
            l.iter().filter(|(k, x)| !x.far || forced_ids.contains(*k)).map(|(_, x)| x.stats.clone()).collect()
        };
        let mut changed_at = self.sh.net_delay_changed.lock();
        let cur = self.sh.net_delay.get();
        let frozen = if forced { -crate::net::FORCED_MAX } else { crate::net::FROZEN_MS };
        let worst_now = reports.iter().filter(|r| r.playing && r.min_margin_ms > frozen).map(|r| r.min_margin_ms).fold(f32::INFINITY, f32::min);
        let mut worst_since = self.sh.net_worst_since.lock();
        let next = crate::net::adapt_delay_with(cur, &reports, (now - *changed_at) / 1000.0, forced, *worst_since);
        *worst_since = worst_since.min(worst_now);
        if (next - cur).abs() > 0.5 {
            self.sh.net_delay.set(next);
            let worst = reports.iter().filter(|r| r.playing).map(|r| r.min_margin_ms).fold(f32::INFINITY, f32::min);
            crate::diag::log(
                "hub",
                "delay_change",
                serde_json::json!({ "was": cur.round(), "to": next.round(), "worstMarginMs": if worst.is_finite() { worst.round() } else { 0.0 } }),
            );
            *changed_at = now;
            *worst_since = f32::INFINITY;
            drop(worst_since);
            drop(changed_at);
            self.send(Cmd::Refresh);
        }
    }

    pub fn listener_config(&self, id: &str) -> ListenerConfig {
        let st = self.sh.settings.lock();
        let cfg = st.outputs.get(&listener_key(id)).cloned().unwrap_or_default();
        ListenerConfig {
            enabled: cfg.enabled,
            // Master volume and source volumes are already in the network mix.
            volume: cfg.volume,
            muted: cfg.muted,
            delay_ms: cfg.delay_ms
                + self.sh.auto_extra.lock().get(&listener_key(id)).copied().unwrap_or(0.0)
                + self.sh.mic_trim.lock().get(&listener_key(id)).copied().unwrap_or(0.0)
                + if cfg.force_sync { 0.0 } else { self.sh.listeners.lock().get(id).filter(|l| l.far).map_or(0.0, |l| l.far_ms) },
            net_delay_ms: self.sh.net_delay.get(),
            name: st.listener_names.get(id).cloned().unwrap_or_default(),
        }
    }

    /// Current level of every running source (cheap; polled often by the page).
    pub fn levels(&self) -> HashMap<String, f32> {
        let running = self.sh.src_status.lock().iter().filter(|(_, s)| s.running).map(|(k, _)| k.clone()).collect::<HashSet<_>>();
        self.sh.levels.lock().iter().filter(|(k, _)| running.contains(*k)).map(|(k, v)| (k.clone(), v.get())).collect()
    }

    pub fn snapshot(&self) -> Snapshot {
        let sh = &self.sh;
        let settings = sh.settings.lock().clone();
        let dev = sh.devices.lock().clone();
        let src_status = sh.src_status.lock().clone();
        let levels = sh.levels.lock().clone();
        let peaks = sh.peaks.lock().clone();
        let meters = sh.meters.lock().clone();
        let out_status = sh.out_status.lock().clone();
        let lanes = sh.out_lanes.lock().clone();
        let auto = sh.auto_extra.lock().clone();
        let captured = sh.captured.lock().clone();

        let mut keys: Vec<(String, &'static str, String, bool)> = vec![(
            DEFAULT_LOOPBACK.into(),
            "loopback",
            dev.default_output.clone().unwrap_or_default(),
            true,
        )];
        keys.extend(dev.outputs.iter().map(|n| (format!("loop:{n}"), "loopback", n.clone(), false)));
        keys.extend(dev.inputs.iter().map(|n| (format!("in:{n}"), "input", n.clone(), false)));
        // Keep showing enabled sources whose device is unplugged.
        for k in settings.sources.keys() {
            if !keys.iter().any(|(key, ..)| key == k) {
                let (kind, name) = match k.split_once(':') {
                    Some(("in", n)) => ("input", n),
                    Some((_, n)) => ("loopback", n),
                    None => ("loopback", k.as_str()),
                };
                keys.push((k.clone(), kind, name.into(), false));
            }
        }
        let master = effective_master(&settings);
        let sources: Vec<SourceInfo> = keys
            .into_iter()
            .map(|(key, kind, device, is_default_entry)| {
                let cfg = settings.sources.get(&key).cloned().unwrap_or_default();
                let st = src_status.get(&key).cloned().unwrap_or_default();
                SourceInfo {
                    is_master: master.as_deref() == Some(key.as_str()),
                    level: if st.running { levels.get(&key).map(|l| l.get()).unwrap_or(0.0) } else { 0.0 },
                    headroom: if st.running { peaks.get(&key).and_then(|p| crate::dsp::headroom(p.get())) } else { None },
                    key,
                    kind,
                    device: if st.device.is_empty() { device } else { st.device },
                    is_default_entry,
                    enabled: cfg.enabled,
                    volume: cfg.volume,
                    muted: cfg.muted,
                    running: st.running,
                    error: if cfg.enabled { st.error } else { None },
                    sample_rate: st.rate,
                    channels: st.channels,
                }
            })
            .collect();
        // Secondary sources (on, but not the master), in display order.
        let secondaries: Vec<(String, String)> = if sources.iter().filter(|s| s.enabled).count() >= 2 {
            sources.iter().filter(|s| s.enabled && !s.is_master).map(|s| (s.key.clone(), s.device.clone())).collect()
        } else {
            Vec::new()
        };
        let m = master.clone().unwrap_or_default();

        let mut outputs: Vec<OutputInfo> = dev
            .outputs
            .iter()
            .map(|name| {
                let cfg = settings.outputs.get(name).cloned().unwrap_or_default();
                let l = lanes.get(name);
                let (rate, ch, err) = out_status.get(name).cloned().unwrap_or((0, 0, None));
                let mut stats = SinkStats::default();
                let mut underruns = 0;
                if let Some(l) = l {
                    for s in l {
                        let st = s.stats();
                        underruns += s.underruns.load(Ordering::Relaxed);
                        if st.playing && !stats.playing || stats.target_ms == 0.0 {
                            stats = st;
                        }
                    }
                }
                OutputInfo {
                    name: name.clone(),
                    label: name.clone(),
                    kind: "device",
                    net: None,
                    is_default: Some(name) == dev.default_output.as_ref(),
                    is_source: captured.contains(name),
                    enabled: cfg.enabled,
                    volume: cfg.volume,
                    muted: cfg.muted,
                    delay_ms: cfg.delay_ms,
                    measured_ms: cfg.measured_ms,
                    auto_delay_ms: auto.get(name).copied().unwrap_or(0.0),
                    mic_trim_ms: 0.0,
                    running: l.is_some(),
                    error: if cfg.enabled { err } else { None },
                    sample_rate: rate,
                    channels: ch,
                    underruns,
                    stats,
                    clipping: l.is_some() && meters.get(name).map(|m| recent(&m.last_clip)).unwrap_or(false),
                    limiting: l.is_some() && meters.get(name).map(|m| recent(&m.last_limit)).unwrap_or(false),
                    extras: secondaries
                        .iter()
                        .map(|(key, device)| {
                            let l = cfg.lane(key, &m);
                            ExtraInfo { key: key.clone(), device: device.clone(), volume: l.volume, delay_ms: l.delay_ms }
                        })
                        .collect(),
                }
            })
            .collect();

        // Wi-Fi listeners that are connected right now.
        let net_running = lanes.contains_key(NET_OUT);
        let mut listeners: Vec<(String, Listener)> =
            sh.listeners.lock().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        listeners.sort_by(|a, b| a.0.cmp(&b.0));
        for (id, l) in listeners {
            let key = listener_key(&id);
            let cfg = settings.outputs.get(&key).cloned().unwrap_or_default();
            let auto_here = auto.get(&key).copied().unwrap_or(0.0);
            let label = settings.listener_names.get(&id).cloned().filter(|n| !n.is_empty()).unwrap_or_else(|| "Unnamed device".into());
            outputs.push(OutputInfo {
                name: key,
                label,
                kind: "network",
                net: Some(ListenerInfo {
                    playing: l.stats.playing,
                    rtt_ms: l.stats.rtt_ms,
                    margin_ms: l.stats.min_margin_ms,
                    output_latency_ms: l.stats.output_latency_ms,
                    underruns: l.stats.underruns,
                    jumps: l.stats.jumps,
                    far: l.far,
                    far_ms: if l.far && !cfg.force_sync { l.far_ms } else { 0.0 },
                    force_sync: cfg.force_sync,
                }),
                is_default: false,
                is_source: false,
                enabled: cfg.enabled,
                volume: cfg.volume,
                muted: cfg.muted,
                delay_ms: cfg.delay_ms,
                measured_ms: cfg.measured_ms,
                auto_delay_ms: auto_here,
                mic_trim_ms: sh.mic_trim.lock().get(&listener_key(&id)).copied().unwrap_or(0.0),
                running: net_running && cfg.enabled,
                error: None,
                sample_rate: crate::net::NET_RATE,
                channels: 2,
                underruns: l.stats.underruns as u64,
                stats: SinkStats { playing: l.stats.playing, ..Default::default() },
                clipping: false,
                limiting: false,
                // Secondary-source fine tuning isn't per listener yet: all
                // listeners share one network mix.
                extras: Vec::new(),
            });
        }

        Snapshot {
            net_delay_ms: sh.net_delay.get(),
            net_active: sh.net_active.load(Ordering::Relaxed),
            master_source: master,
            auto_align: settings.auto_align,
            experimental: settings.experimental,
            mic_sync_mode: settings.mic_sync_mode.clone(),
            mic_sync_mic: settings.mic_sync_mic.clone(),
            global_offset_ms: sh.global_offset.get(),
            sources,
            outputs,
            base_latency_ms: crate::sink::BASE_LATENCY_MS,
            master_volume: settings.master_volume,
            master_muted: settings.master_muted,
            allow_boost: settings.allow_boost,
            max_volume: max_volume(&settings),
            extra_boost: settings.extra_boost,
            limiter: settings.limiter,
            high_quality: settings.high_quality,
            local_sync: cfg!(target_os = "linux").then(|| LocalSyncInfo {
                on: settings.local_sync,
                speaker: settings
                    .local_sync_speaker
                    .as_deref()
                    .and_then(|id| speaker_label(id)),
                error: sh.local_sync_error.lock().clone(),
            }),
        }
    }
}

/// An output's label from its server name (Linux).
fn speaker_label(id: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        crate::pulse::label_of(id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = id;
        None
    }
}

/// Switch "sync this PC's speakers" (localsync.rs) and update the settings:
/// on, the speaker is saved and switched on as an output, so it keeps
/// playing; off, the speaker is the default again.
#[cfg(target_os = "linux")]
fn local_sync(st: &mut Settings, on: bool) -> Result<(), String> {
    if on {
        let id = crate::localsync::enable(st.local_sync_speaker.as_deref()).map_err(|e| format!("{e:#}"))?;
        st.local_sync = true;
        st.local_sync_speaker = Some(id.clone());
        // The device list must know the new output before labels resolve.
        let _ = crate::pulse::list();
        if let Some(label) = crate::pulse::label_of(&id) {
            st.outputs.entry(label).or_default().enabled = true;
        }
        Ok(())
    } else {
        crate::localsync::disable(st.local_sync_speaker.as_deref()).map_err(|e| format!("{e:#}"))?;
        st.local_sync = false;
        st.local_sync_speaker = None;
        Ok(())
    }
}

/// A running device stream (cpal on Windows, PulseAudio on Linux); dropping
/// it stops the stream.
type DevStream = Box<dyn std::any::Any>;

struct RunSrc {
    device: String,
    _stream: DevStream,
    failed: Arc<AtomicBool>,
    /// Lanes this source feeds (one per running output).
    routes: Arc<Mutex<Vec<Arc<Sink>>>>,
}

/// One source playing on one output.
struct Lane {
    key: String,
    sink: Arc<Sink>,
    /// Relative volume of this source on this output (1.0 for the master).
    gain: Shared32,
    /// Effective delay: output delay + relative delay + global offset.
    delay: Shared32,
}

type Lanes = Arc<Mutex<Vec<Lane>>>;

struct RunOut {
    /// The device stream (None for the network mix, which runs on a thread).
    _stream: Option<DevStream>,
    _net: Option<NetThread>,
    failed: Arc<AtomicBool>,
    lanes: Lanes,
    gain: Shared32,
}

/// Stops the network mixing thread when dropped.
struct NetThread(Arc<AtomicBool>);
impl Drop for NetThread {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Worker {
    sh: Arc<SharedState>,
    #[cfg(not(target_os = "linux"))]
    host: cpal::Host,
    sources: HashMap<String, RunSrc>,
    outputs: HashMap<String, RunOut>,
    src_gain: HashMap<String, Shared32>,
}

impl Worker {
    fn new(sh: Arc<SharedState>) -> Self {
        Worker {
            sh,
            #[cfg(not(target_os = "linux"))]
            host: cpal::default_host(),
            sources: HashMap::new(),
            outputs: HashMap::new(),
            src_gain: HashMap::new(),
        }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            self.reconcile();
            self.update_auto_align();
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(cmd) => {
                    self.apply(cmd);
                    // Apply any burst of commands (e.g. slider drags) at once.
                    while let Ok(cmd) = rx.try_recv() {
                        self.apply(cmd);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn src_gain(&mut self, key: &str) -> Shared32 {
        self.src_gain.entry(key.to_string()).or_insert_with(|| shared(1.0)).clone()
    }

    fn apply(&mut self, cmd: Cmd) {
        let sh = self.sh.clone();
        let mut st = sh.settings.lock();
        let max = max_volume(&st);
        match cmd {
            Cmd::SetSource(key, mut cfg) => {
                cfg.volume = cfg.volume.clamp(0.0, max);
                self.src_gain(&key).set(gain(cfg.volume, cfg.muted));
                st.sources.insert(key, cfg);
            }
            Cmd::SetOutput(name, mut cfg) => {
                cfg.volume = cfg.volume.clamp(0.0, max);
                // An output can only wait longer, never play before the audio
                // arrives (measured lags handle early/late devices).
                cfg.delay_ms = cfg.delay_ms.clamp(0.0, MAX_DELAY_MS);
                cfg.extra = st.outputs.get(&name).map(|o| o.extra.clone()).unwrap_or_default();
                cfg.force_sync = st.outputs.get(&name).is_some_and(|o| o.force_sync);
                // Volume/delay changes keep the measured lag.
                cfg.measured_ms = st.outputs.get(&name).and_then(|o| o.measured_ms);
                st.outputs.insert(name, cfg);
            }
            Cmd::SetMeasured(list) => {
                for (name, lag) in list {
                    // A fresh measurement replaces the background check's trim.
                    self.sh.mic_trim.lock().remove(&name);
                    let o = st.outputs.entry(name).or_default();
                    o.measured_ms = Some(lag);
                    o.delay_ms = 0.0;
                }
                st.auto_align = true;
            }
            Cmd::SetAutoAlign(on) => st.auto_align = on,
            Cmd::SetLocalSync(on) => {
                #[cfg(target_os = "linux")]
                {
                    let r = local_sync(&mut st, on);
                    *self.sh.local_sync_error.lock() = r.err();
                }
                #[cfg(not(target_os = "linux"))]
                let _ = on;
            }
            Cmd::SetExperimental(on) => {
                st.experimental = on;
                if !on {
                    st.mic_sync_mode = "off".into();
                }
            }
            Cmd::SetMicSync { mode, mic } => {
                st.mic_sync_mode = if matches!(mode.as_str(), "measure" | "auto") { mode } else { "off".into() };
                if !mic.is_empty() {
                    st.mic_sync_mic = mic;
                }
            }
            Cmd::ForgetMeasured(name) => {
                self.sh.mic_trim.lock().remove(&name);
                if let Some(o) = st.outputs.get_mut(&name) {
                    o.measured_ms = None;
                }
            }
            Cmd::SetForceSync { name, on } => {
                st.outputs.entry(name).or_default().force_sync = on;
            }
            Cmd::SetLane { output, key, mut lane } => {
                lane.volume = lane.volume.clamp(0.0, max);
                lane.delay_ms = lane.delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS);
                let master = effective_master(&st);
                if master.as_deref() != Some(key.as_str()) {
                    st.outputs.entry(output).or_default().extra.insert(key, lane);
                }
            }
            Cmd::SetMasterSource(new) => {
                if let Some(old) = effective_master(&st) {
                    if old != new {
                        for o in st.outputs.values_mut() {
                            o.rebase(&old, &new, max);
                        }
                    }
                }
                st.master_source = Some(new);
            }
            Cmd::SetMaster { volume, muted } => {
                st.master_volume = volume.clamp(0.0, 1.0);
                st.master_muted = muted;
                sh.master.set(gain(st.master_volume, muted));
            }
            Cmd::SetBoost(on) => {
                st.allow_boost = on;
                if !on {
                    // Turning boost off brings every loud volume back to 100%.
                    st.extra_boost = false;
                    st.clamp_volumes(NORMAL_MAX);
                }
            }
            Cmd::SetExtraBoost(on) => {
                st.extra_boost = on && st.allow_boost;
                if !st.extra_boost {
                    st.clamp_volumes(BOOST_MAX);
                }
            }
            Cmd::SetLimiter(on) => st.limiter = on,
            Cmd::Refresh => {}
            Cmd::SetListenerName { id, name } => {
                st.listener_names.insert(id, name.chars().take(60).collect());
            }
            Cmd::SetListenerVolume { id, volume, muted } => {
                // Only a listener the hub knows (it connected before).
                if let Some(o) = st.outputs.get_mut(&listener_key(&id)) {
                    o.volume = volume.clamp(0.0, max);
                    o.muted = muted;
                }
            }
            Cmd::SetNetwork { name, on } => {
                st.networks.insert(name, on);
            }
            Cmd::SetQuality { high } => {
                st.high_quality = high;
                sh.high_quality.store(high, Ordering::Relaxed);
            }
        }
        for (key, s) in &st.sources {
            if let Some(g) = self.src_gain.get(key) {
                g.set(gain(s.volume, s.muted));
            }
        }
        self.sh.limiter_on.store(st.allow_boost && st.limiter, Ordering::Relaxed);
        self.update_lanes(&st);
        st.save();
    }

    /// Push every volume/delay from the settings into the running lanes.
    /// Relative delays can be negative (a secondary source playing before the
    /// master), which can't be done live; instead every lane on every output
    /// is delayed by the same extra amount so nothing needs to play early and
    /// all outputs stay in sync with each other.
    fn update_lanes(&self, st: &Settings) {
        let master = effective_master(st).unwrap_or_default();
        *self.sh.master_key.lock() = Some(master.clone()).filter(|m| !m.is_empty());
        let mut min_delay = 0f32;
        for (name, out) in &self.outputs {
            let cfg = st.outputs.get(name).cloned().unwrap_or_default();
            for l in out.lanes.lock().iter() {
                min_delay = min_delay.min(cfg.effective(&l.key, &master).1);
            }
        }
        let offset = -min_delay;
        self.sh.global_offset.set(offset);
        // While Wi-Fi listeners play, local outputs wait for the network
        // delay too, so everything is heard at the same moment.
        let net_wait = if self.outputs.contains_key(NET_OUT) { self.sh.net_delay.get() } else { 0.0 };
        for (name, out) in &self.outputs {
            let cfg = st.outputs.get(name).cloned().unwrap_or_default();
            out.gain.set(gain(cfg.volume, cfg.muted));
            let wait = if name == NET_OUT { 0.0 } else { net_wait };
            for l in out.lanes.lock().iter() {
                let rel = cfg.lane(&l.key, &master);
                l.gain.set(rel.volume);
                let auto = self.sh.auto_extra.lock().get(name).copied().unwrap_or(0.0);
                l.delay.set(cfg.delay_ms + auto + rel.delay_ms + offset + wait);
            }
        }
    }

    /// Recompute the automatic delays from which measured outputs are
    /// playing right now; apply them if they changed.
    fn update_auto_align(&self) {
        let st = self.sh.settings.lock().clone();
        let mut active: Vec<(String, f32)> = Vec::new();
        if st.auto_align {
            let listeners = self.sh.listeners.lock();
            for (name, o) in &st.outputs {
                let Some(m) = o.measured_ms.filter(|_| o.enabled) else { continue };
                let on = match name.strip_prefix("net:") {
                    Some(id) => listeners.get(id).is_some_and(|l| l.stats.playing && (!l.far || o.force_sync)),
                    None => self.outputs.get(name).is_some_and(|r| !r.failed.load(Ordering::Relaxed)),
                };
                if on {
                    active.push((name.clone(), m));
                }
            }
        }
        let new = crate::align::auto_delays(&active);
        let changed = *self.sh.auto_extra.lock() != new;
        if changed {
            crate::diag::log("hub", "auto_align", serde_json::json!({ "delays": &new }));
            *self.sh.auto_extra.lock() = new;
            self.update_lanes(&st);
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn find_output(&self, name: &str) -> Option<cpal::Device> {
        self.host.output_devices().ok()?.find(|d| d.name().map(|n| n == name).unwrap_or(false))
    }

    #[cfg(not(target_os = "linux"))]
    fn find_input(&self, name: &str) -> Option<cpal::Device> {
        self.host.input_devices().ok()?.find(|d| d.name().map(|n| n == name).unwrap_or(false))
    }

    #[cfg(target_os = "linux")]
    fn list_devices(&self) -> Devices {
        match crate::pulse::list() {
            Ok(d) => {
                let names = |v: &[crate::pulse::Dev]| {
                    let mut n: Vec<String> = v.iter().map(|x| x.label.clone()).collect();
                    n.sort();
                    n
                };
                Devices { outputs: names(&d.outputs), inputs: names(&d.inputs), default_output: d.default_output }
            }
            Err(e) => {
                crate::diag::log("hub", "devices_error", serde_json::json!({ "error": format!("{e:#}") }));
                Devices::default()
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn list_devices(&self) -> Devices {
        let names = |it: Result<_, _>| -> Vec<String> {
            let mut v: Vec<String> = match it {
                Ok(it) => Iterator::filter_map(it, |d: cpal::Device| d.name().ok()).collect(),
                Err(_) => Vec::new(),
            };
            v.sort();
            v
        };
        let dev = Devices {
            outputs: names(self.host.output_devices()),
            inputs: names(self.host.input_devices()),
            default_output: self.host.default_output_device().and_then(|d| d.name().ok()),
        };
        dev
    }

    fn reconcile(&mut self) {
        // 0. Linux: SyncAudio's speaker streams never belong on its own
        //    virtual output (the sound server can move them there).
        #[cfg(target_os = "linux")]
        if self.sh.settings.lock().local_sync {
            if let Ok(n) = crate::localsync::fix_strays() {
                if n > 0 {
                    crate::diag::log("hub", "stream_moved_back", serde_json::json!({ "count": n }));
                }
            }
        }
        // 1. Devices.
        let dev = self.list_devices();
        *self.sh.devices.lock() = dev.clone();
        let settings = self.sh.settings.lock().clone();

        // 2. Which sources should run, and on which device. A device captured
        //    explicitly wins over the "default output" entry pointing at it.
        let mut wanted_src: HashMap<String, (bool, String)> = HashMap::new(); // key -> (is_input, device)
        let mut status: HashMap<String, SrcStatus> = HashMap::new();
        let mut claimed: HashSet<(bool, String)> = HashSet::new();
        let mut keys: Vec<&String> = settings.sources.iter().filter(|(_, c)| c.enabled).map(|(k, _)| k).collect();
        keys.sort_by_key(|k| *k == DEFAULT_LOOPBACK); // explicit ones first
        for key in keys {
            let (is_input, device) = if key == DEFAULT_LOOPBACK {
                (false, dev.default_output.clone().unwrap_or_default())
            } else if let Some(n) = key.strip_prefix("in:") {
                (true, n.to_string())
            } else {
                (false, key.strip_prefix("loop:").unwrap_or(key).to_string())
            };
            let exists = if is_input { dev.inputs.contains(&device) } else { dev.outputs.contains(&device) };
            let mut st = SrcStatus { device: device.clone(), ..Default::default() };
            if !exists {
                st.error = Some("Device not connected".into());
            } else if !claimed.insert((is_input, device.clone())) {
                st.error = Some("Already captured by another source entry".into());
            } else {
                wanted_src.insert(key.clone(), (is_input, device));
            }
            status.insert(key.clone(), st);
        }

        // 3. Stop / (re)start sources.
        self.sources.retain(|k, r| {
            wanted_src.get(k).map(|(_, d)| *d == r.device).unwrap_or(false) && !r.failed.load(Ordering::Relaxed)
        });
        for (key, (is_input, device)) in &wanted_src {
            if let Some(r) = self.sources.get(key) {
                let _ = r;
                continue;
            }
            match self.start_source(key, *is_input, device) {
                Ok((r, rate, ch)) => {
                    let s = status.get_mut(key).unwrap();
                    s.rate = rate;
                    s.channels = ch;
                    self.sources.insert(key.clone(), r);
                }
                Err(e) => status.get_mut(key).unwrap().error = Some(format!("{e:#}")),
            }
        }
        {
            // Keep rate/channels of sources that were already running.
            let old = self.sh.src_status.lock().clone();
            for (key, s) in status.iter_mut() {
                if self.sources.contains_key(key) {
                    s.running = true;
                    if s.rate == 0 {
                        if let Some(o) = old.get(key) {
                            s.rate = o.rate;
                            s.channels = o.channels;
                        }
                    }
                }
            }
        }
        *self.sh.src_status.lock() = status;
        for (key, cfg) in &settings.sources {
            self.src_gain(key).set(gain(cfg.volume, cfg.muted));
        }

        // 4. Outputs. A device being captured can't also be an output (echo).
        let captured: HashSet<String> =
            wanted_src.values().filter(|(is_in, _)| !is_in).map(|(_, d)| d.clone()).collect();
        *self.sh.captured.lock() = captured.clone();
        let wanted_out = |name: &str| {
            !captured.contains(name)
                && dev.outputs.iter().any(|n| n == name)
                && settings.outputs.get(name).map(|o| o.enabled).unwrap_or(false)
        };
        // The network mix runs while any connected listener is switched on.
        let net_wanted = self
            .sh
            .listeners
            .lock()
            .iter()
            .any(|(id, l)| l.conns > 0 && settings.outputs.get(&listener_key(id)).map(|o| o.enabled).unwrap_or(false));
        self.outputs.retain(|name, r| {
            (if name == NET_OUT { net_wanted } else { wanted_out(name) }) && !r.failed.load(Ordering::Relaxed)
        });
        if net_wanted && !self.outputs.contains_key(NET_OUT) {
            let r = self.start_net();
            self.outputs.insert(NET_OUT.into(), r);
        }
        self.sh.net_active.store(net_wanted, Ordering::Relaxed);
        for (name, cfg) in &settings.outputs {
            if name.starts_with("net:") || !wanted_out(name) || self.outputs.contains_key(name) {
                continue;
            }
            let res = self.start_output(name, cfg);
            let mut status = self.sh.out_status.lock();
            match res {
                Ok((r, rate, ch)) => {
                    status.insert(name.clone(), (rate, ch, None));
                    self.outputs.insert(name.clone(), r);
                }
                Err(e) => {
                    status.insert(name.clone(), (0, 0, Some(format!("{e:#}"))));
                }
            }
        }

        // 5. Lanes: one per (running source, running output). Existing lanes
        //    are kept so playback isn't interrupted.
        let master = self.sh.master.clone();
        let src_keys: Vec<String> = self.sources.keys().cloned().collect();
        let mut routes: HashMap<String, Vec<Arc<Sink>>> = HashMap::new();
        let mut out_lanes = HashMap::new();
        for (name, out) in &self.outputs {
            let mut lanes = out.lanes.lock();
            lanes.retain(|l| src_keys.contains(&l.key));
            for k in &src_keys {
                if !lanes.iter().any(|l| &l.key == k) {
                    let g = self.src_gain.entry(k.clone()).or_insert_with(|| shared(1.0)).clone();
                    let (rel_gain, delay) = (shared(1.0), shared(0.0));
                    let sink = Sink::new(delay.clone(), vec![master.clone(), out.gain.clone(), g, rel_gain.clone()])
                        .with_quality(self.sh.high_quality.clone());
                    lanes.push(Lane { key: k.clone(), sink: Arc::new(sink), gain: rel_gain, delay });
                }
            }
            for l in lanes.iter() {
                routes.entry(l.key.clone()).or_default().push(l.sink.clone());
            }
            out_lanes.insert(name.clone(), lanes.iter().map(|l| l.sink.clone()).collect());
        }
        for (k, src) in &self.sources {
            *src.routes.lock() = routes.remove(k).unwrap_or_default();
        }
        *self.sh.out_lanes.lock() = out_lanes;
        self.update_lanes(&settings);
    }

    fn start_source(&mut self, key: &str, is_input: bool, device: &str) -> Result<(RunSrc, u32, u16)> {
        #[cfg(target_os = "linux")]
        let (pdev, rate, ch) = {
            // An output's monitor carries what it plays (the WASAPI loopback
            // equivalent); an input is recorded directly.
            let d = crate::pulse::find(device, !is_input).ok_or_else(|| anyhow!("device not found"))?;
            let id = if is_input { d.id.clone() } else { d.monitor.clone().ok_or_else(|| anyhow!("this output can't be captured"))? };
            let rate = if d.rate == 0 { 48_000 } else { d.rate };
            (id, rate, 2u16)
        };
        #[cfg(not(target_os = "linux"))]
        let dev = if is_input { self.find_input(device) } else { self.find_output(device) }
            .ok_or_else(|| anyhow!("device not found"))?;
        // An input stream on an *output* device = WASAPI loopback.
        #[cfg(not(target_os = "linux"))]
        let sup = if is_input { dev.default_input_config() } else { dev.default_output_config() }
            .context("reading device format")?;
        #[cfg(not(target_os = "linux"))]
        let (fmt, cfg) = (sup.sample_format(), sup.config());
        #[cfg(not(target_os = "linux"))]
        let (rate, ch) = (cfg.sample_rate.0, cfg.channels);
        let failed = Arc::new(AtomicBool::new(false));
        let routes: Arc<Mutex<Vec<Arc<Sink>>>> = Arc::new(Mutex::new(Vec::new()));
        let level = shared(0.0);
        self.sh.levels.lock().insert(key.to_string(), level.clone());
        let held = shared(0.0);
        self.sh.peaks.lock().insert(key.to_string(), held.clone());
        let mut hold = crate::dsp::PeakHold::new(rate, 4.0);
        let r = routes.clone();
        let mut frames: Vec<Frame> = Vec::new();
        let on_data = move |data: &[f32]| {
            frames.clear();
            let c = ch as usize;
            let mut peak = 0f32;
            for f in data.chunks_exact(c) {
                let fr = if c == 1 { [f[0], f[0]] } else { [f[0], f[1]] };
                peak = peak.max(fr[0].abs()).max(fr[1].abs());
                frames.push(fr);
            }
            level.set(level.get() * 0.9 + peak * 0.1);
            held.set(hold.update(peak, frames.len()));
            for s in r.lock().iter() {
                s.push(&frames, rate);
            }
        };
        #[cfg(target_os = "linux")]
        let stream: DevStream = Box::new(crate::pulse::capture(&pdev, rate, on_data, failed.clone())?.0);
        #[cfg(not(target_os = "linux"))]
        let stream: DevStream = {
            let stream = match fmt {
                SampleFormat::F32 => input::<f32>(&dev, &cfg, on_data, failed.clone()),
                SampleFormat::I16 => input::<i16>(&dev, &cfg, on_data, failed.clone()),
                SampleFormat::I32 => input::<i32>(&dev, &cfg, on_data, failed.clone()),
                other => Err(anyhow!("unsupported sample format {other:?}")),
            }?;
            stream.play().context("starting capture")?;
            Box::new(stream)
        };
        Ok((RunSrc { device: device.into(), _stream: stream, failed, routes }, rate, ch))
    }

    fn start_output(&self, name: &str, o: &OutputSettings) -> Result<(RunOut, u32, u16)> {
        #[cfg(target_os = "linux")]
        let (pdev, rate, ch) = {
            let d = crate::pulse::find(name, true).ok_or_else(|| anyhow!("device not found"))?;
            (d.id, if d.rate == 0 { 48_000 } else { d.rate }, 2u16)
        };
        #[cfg(not(target_os = "linux"))]
        let dev = self.find_output(name).ok_or_else(|| anyhow!("device not found"))?;
        #[cfg(not(target_os = "linux"))]
        let sup = dev.default_output_config().context("reading device format")?;
        #[cfg(not(target_os = "linux"))]
        let (fmt, cfg) = (sup.sample_format(), sup.config());
        #[cfg(not(target_os = "linux"))]
        let (rate, ch) = (cfg.sample_rate.0, cfg.channels);
        let lanes: Lanes = Arc::new(Mutex::new(Vec::new()));
        let failed = Arc::new(AtomicBool::new(false));
        let l = lanes.clone();
        let meters = Arc::new(OutMeters::default());
        self.sh.meters.lock().insert(name.to_string(), meters.clone());
        let limiter_on = self.sh.limiter_on.clone();
        let mut limiter = crate::dsp::Limiter::new(rate);
        // Alignment chirps: (absolute start frame) of chirps being played.
        let (sh, nm) = (self.sh.clone(), name.to_string());
        let chirp = crate::align::chirp(rate);
        let mut frame: i64 = 0;
        let mut active: Vec<i64> = Vec::new();
        let render = move |out: &mut [f32]| {
            out.fill(0.0);
            for lane in l.lock().iter() {
                lane.sink.render_add(out, ch as usize, rate);
            }
            let n = (out.len() / ch as usize) as i64;
            {
                // New chirps: turn their hub time into a frame position once,
                // then count frames, so callback timing jitter can't smear them.
                let mut c = sh.clicks.lock();
                if let Some(v) = c.get_mut(&nm) {
                    if !v.is_empty() {
                        let now = hub_ms();
                        v.retain(|&t| {
                            if t < now + n as f64 * 1000.0 / rate as f64 {
                                active.push(frame + ((t - now) * rate as f64 / 1000.0).round() as i64);
                                false
                            } else {
                                true
                            }
                        });
                    }
                }
            }
            if !active.is_empty() {
                crate::align::add_chirp(out, ch as usize, frame, &active, &chirp);
                let len = chirp.len() as i64;
                active.retain(|&s| s + len > frame + n);
            }
            frame += n;
            if limiter_on.load(Ordering::Relaxed) {
                // ≈ 1 dB or more of gain reduction counts as "limiting".
                if limiter.process(out, ch as usize) < 0.89 {
                    meters.last_limit.store(now_ms().max(1), Ordering::Relaxed);
                }
            } else if out.iter().any(|s| s.abs() > 1.0) {
                meters.last_clip.store(now_ms().max(1), Ordering::Relaxed);
            }
        };
        let lat = shared(0.0);
        self.sh.out_latency.lock().insert(name.to_string(), lat.clone());
        #[cfg(target_os = "linux")]
        let stream: DevStream = Box::new(crate::pulse::play(&pdev, rate, render, failed.clone(), lat)?.0);
        #[cfg(not(target_os = "linux"))]
        let stream: DevStream = {
            let stream = match fmt {
                SampleFormat::F32 => output::<f32>(&dev, &cfg, render, failed.clone(), lat),
                SampleFormat::I16 => output::<i16>(&dev, &cfg, render, failed.clone(), lat),
                SampleFormat::I32 => output::<i32>(&dev, &cfg, render, failed.clone(), lat),
                other => Err(anyhow!("unsupported sample format {other:?}")),
            }?;
            stream.play().context("starting output")?;
            Box::new(stream)
        };
        Ok((
            RunOut {
                _stream: Some(stream),
                _net: None,
                failed,
                lanes,
                gain: shared(gain(o.volume, o.muted)),
            },
            rate,
            ch,
        ))
    }

    /// The network mix: a thread paced by the hub clock renders 10 ms blocks
    /// from its lanes and broadcasts them, stamped with when they must be heard.
    fn start_net(&self) -> RunOut {
        /// Timeline changes smaller than this are ignored (well inside the
        /// 5 ms that counts as in sync).
        const TIMELINE_SNAP_MS: f64 = 2.0;
        use crate::net::{encode, encode_opus, NetPacket, OpusEnc, BATCH, BLOCK, NET_RATE};
        let lanes: Lanes = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (l, s) = (lanes.clone(), stop.clone());
        let sh = self.sh.clone();
        std::thread::Builder::new()
            .name("net-mix".into())
            .spawn(move || {
                let block_ms = BLOCK as f64 * 1000.0 / NET_RATE as f64;
                let mut t0 = hub_ms();
                let mut k: u64 = 0;
                let mut buf = vec![0f32; BLOCK * 2];
                let mut was_late = false;
                // Messages carry BATCH consecutive blocks, in both formats.
                let mut opus = match OpusEnc::new() {
                    Ok(e) => Some(e),
                    Err(e) => {
                        crate::diag::log("hub", "opus_error", serde_json::json!({ "error": e.to_string() }));
                        None
                    }
                };
                let mut pcm_batch: Vec<f32> = Vec::with_capacity(BLOCK * 2 * BATCH);
                let mut opus_batch: Vec<Vec<u8>> = Vec::with_capacity(BATCH);
                let mut batch_at = 0.0f64; // hear-at of the batch's first block
                let mut next_at = f64::NAN; // expected hear-at of the next block
                let flush = |pcm: &mut Vec<f32>, op: &mut Vec<Vec<u8>>, at: f64, look: f64| {
                    if pcm.is_empty() {
                        return;
                    }
                    let opus_msg = if op.len() * BLOCK * 2 == pcm.len() { encode_opus(at - look, op) } else { Vec::new() };
                    let _ = sh.net_tx.send(NetPacket { opus: opus_msg.into(), pcm: encode(at, pcm).into() });
                    pcm.clear();
                    op.clear();
                };
                while !s.load(Ordering::Relaxed) {
                    let due = t0 + k as f64 * block_ms;
                    let now = hub_ms();
                    if now < due {
                        std::thread::sleep(Duration::from_secs_f64((due - now) / 1000.0));
                    } else if now - due > 30.0 && now - due <= 200.0 && !was_late {
                        // Once per hiccup, not for every block while catching up.
                        crate::diag::log("hub", "mix_late", serde_json::json!({ "ms": (now - due).round() }));
                    }
                    was_late = now - due > 30.0;
                    if now - due > 200.0 {
                        crate::diag::log("hub", "mix_restart", serde_json::json!({ "behindMs": (now - due).round() }));
                        // Fell far behind (PC was busy/asleep): restart the clock.
                        t0 = now;
                        k = 0;
                        continue;
                    }
                    buf.fill(0.0);
                    for lane in l.lock().iter() {
                        lane.sink.render_add(&mut buf, 2, NET_RATE);
                    }
                    // Remember what was sent, by reference time: host devices
                    // play it at due + net delay (+ their own delay).
                    sh.reference.lock().push(due + sh.net_delay.get() as f64, &buf);
                    // Local outputs render this same audio now and are heard
                    // after their device latency plus the network wait.
                    let local_lat = {
                        let m = sh.out_latency.lock();
                        let v: Vec<f32> = m.values().map(|x| x.get()).filter(|x| *x > 0.0).collect();
                        if v.is_empty() { 20.0 } else { v.iter().sum::<f32>() / v.len() as f32 }
                    };
                    let mut hear_at = due + sh.net_delay.get() as f64 + local_lat as f64;
                    // Keep the timeline seamless. Device latency readings
                    // wobble by fractions of a millisecond from block to block
                    // (PulseAudio's especially); following them left tiny gaps
                    // and overlaps between messages, which listeners fill with
                    // silence or overwrite: constant crackle. Only a real change
                    // moves the timeline (and starts a new batch below).
                    if next_at.is_finite() && (hear_at - next_at).abs() <= TIMELINE_SNAP_MS {
                        hear_at = next_at;
                    }
                    let look = opus.as_ref().map(|o| o.lookahead_ms).unwrap_or(0.0);
                    // Timeline moved (delay changed, clock restarted): close the batch.
                    if !pcm_batch.is_empty() && (hear_at - next_at).abs() > 0.5 {
                        flush(&mut pcm_batch, &mut opus_batch, batch_at, look);
                    }
                    if pcm_batch.is_empty() {
                        batch_at = hear_at;
                    }
                    pcm_batch.extend_from_slice(&buf);
                    if let Some(enc) = opus.as_mut() {
                        match enc.encode(&buf) {
                            Ok(f) => opus_batch.push(f),
                            Err(e) => crate::diag::log("hub", "opus_error", serde_json::json!({ "error": e.to_string() })),
                        }
                    }
                    next_at = hear_at + block_ms;
                    if pcm_batch.len() >= BLOCK * 2 * BATCH {
                        flush(&mut pcm_batch, &mut opus_batch, batch_at, look);
                    }
                    k += 1;
                }
            })
            .expect("spawn net thread");
        RunOut { _stream: None, _net: Some(NetThread(stop)), failed: Arc::new(AtomicBool::new(false)), lanes, gain: shared(1.0) }
    }
}

#[cfg(not(target_os = "linux"))]
fn input<T>(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    mut on_data: impl FnMut(&[f32]) + Send + 'static,
    failed: Arc<AtomicBool>,
) -> Result<Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let mut tmp: Vec<f32> = Vec::new();
    Ok(dev.build_input_stream(
        cfg,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            tmp.clear();
            tmp.extend(data.iter().map(|&x| <f32 as FromSample<T>>::from_sample_(x)));
            on_data(&tmp);
        },
        move |e| {
            eprintln!("capture error: {e}");
            failed.store(true, Ordering::Relaxed);
        },
        None,
    )?)
}

#[cfg(not(target_os = "linux"))]
fn output<T>(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    mut render: impl FnMut(&mut [f32]) + Send + 'static,
    failed: Arc<AtomicBool>,
    latency_ms: Shared32,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let mut tmp: Vec<f32> = Vec::new();
    Ok(dev.build_output_stream(
        cfg,
        move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
            // How far ahead of being heard this block is written.
            let ts = info.timestamp();
            if let Some(d) = ts.playback.duration_since(&ts.callback) {
                let ms = d.as_secs_f32() * 1000.0;
                let old = latency_ms.get();
                latency_ms.set(if old == 0.0 { ms } else { old + (ms - old) * 0.05 });
            }
            tmp.resize(data.len(), 0.0);
            render(&mut tmp);
            for (d, &s) in data.iter_mut().zip(tmp.iter()) {
                *d = T::from_sample(s.clamp(-1.0, 1.0));
            }
        },
        move |e| {
            eprintln!("output error: {e}");
            failed.store(true, Ordering::Relaxed);
        },
        None,
    )?)
}
