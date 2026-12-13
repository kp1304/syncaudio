//! Linux audio through the PulseAudio API, which PipeWire also speaks
//! (pipewire-pulse), so this covers both sound servers.
//!
//! Why not cpal here: on Linux cpal talks to ALSA, which has no loopback (an
//! "input stream on an output device" just records the microphone) and sees
//! the sound server as a single "default" device. PulseAudio instead gives
//! every output a *monitor* source carrying exactly what it plays, and lets
//! us play to each output by name.
//!
//! Devices are named by their description ("Built-in Audio Analog Stereo"),
//! like the friendly names on Windows; `find` maps a name back to the server's
//! id. Each stream runs on its own thread with the blocking "simple" API and
//! stops when its handle is dropped.

use anyhow::{anyhow, bail, Result};
use libpulse_binding as pa;
use libpulse_simple_binding::Simple;
use pa::callbacks::ListResult;
use pa::context::{Context, FlagSet as CtxFlags, State as CtxState};
use pa::def::BufferAttr;
use pa::mainloop::standard::{IterateResult, Mainloop};
use pa::operation::State as OpState;
use pa::sample::{Format, Spec};
use pa::stream::Direction;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const APP: &str = "SyncAudio";
/// Every stream is stereo float; the server up/down-mixes other layouts.
const CHANNELS: u8 = 2;
/// Audio handed over per read/write.
const BLOCK_MS: u32 = 10;
/// How much audio an output keeps queued: enough to ride out scheduling
/// hiccups, small enough to keep the delay low. PipeWire moves audio in
/// chunks of its quantum (1024 frames ≈ 21 ms by default, up to 2048); 40 ms
/// was under two of them and crackled. The delay it adds is measured and
/// lined up like any output's.
const PLAY_BUFFER_MS: u32 = 80;

#[derive(Clone, Debug, PartialEq)]
pub struct Dev {
    /// Shown to the user and used as the settings key.
    pub label: String,
    /// The server's name for it, e.g. "alsa_output.pci-0000_00_1f.3.analog-stereo".
    pub id: String,
    /// For an output: the source that carries what it plays.
    pub monitor: Option<String>,
    pub rate: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Devices {
    pub outputs: Vec<Dev>,
    pub inputs: Vec<Dev>,
    /// Label of the default output.
    pub default_output: Option<String>,
}

/// The last list, so streams can be opened by label.
static LAST: Mutex<Option<Devices>> = Mutex::new(None);

/// Ask the sound server for its outputs and inputs (and remember them).
pub fn list() -> Result<Devices> {
    let d = query()?;
    *LAST.lock() = Some(d.clone());
    Ok(d)
}

/// Look up an output (or input) from the last `list` by its label.
pub fn find(label: &str, output: bool) -> Option<Dev> {
    let last = LAST.lock();
    let d = last.as_ref()?;
    (if output { &d.outputs } else { &d.inputs }).iter().find(|x| x.label == label).cloned()
}

/// The label of an output (by its server name) in the last `list`.
pub fn label_of(id: &str) -> Option<String> {
    LAST.lock().as_ref()?.outputs.iter().find(|o| o.id == id).map(|o| o.label.clone())
}

/// Raw entry as the server reports it.
struct Raw {
    id: String,
    description: String,
    monitor: Option<String>,
    rate: u32,
}

/// A short-lived control connection to the sound server, for asking
/// questions and making changes one operation at a time.
pub struct Conn {
    ml: Mainloop,
    pub ctx: Context,
    deadline: Instant,
}

impl Conn {
    pub fn new() -> Result<Conn> {
        let ml = Mainloop::new().ok_or_else(|| anyhow!("no PulseAudio/PipeWire mainloop"))?;
        let mut ctx = Context::new(&ml, APP).ok_or_else(|| anyhow!("no PulseAudio/PipeWire context"))?;
        ctx.connect(None, CtxFlags::NOAUTOSPAWN, None).map_err(|e| anyhow!("connecting to the sound server: {e}"))?;
        let mut c = Conn { ml, ctx, deadline: Instant::now() + Duration::from_secs(2) };
        loop {
            match c.ctx.get_state() {
                CtxState::Ready => break,
                CtxState::Failed | CtxState::Terminated => bail!("no sound server (is PipeWire or PulseAudio running?)"),
                _ => c.step()?,
            }
        }
        Ok(c)
    }

    fn step(&mut self) -> Result<()> {
        match self.ml.iterate(false) {
            IterateResult::Success(0) => std::thread::sleep(Duration::from_millis(1)),
            IterateResult::Success(_) => {}
            IterateResult::Quit(_) | IterateResult::Err(_) => bail!("sound server connection failed"),
        }
        if Instant::now() > self.deadline {
            bail!("sound server did not answer");
        }
        Ok(())
    }

    /// Run the loop until the operation is done (each gets 2 s).
    pub fn wait<F: ?Sized>(&mut self, op: &pa::operation::Operation<F>) -> Result<()> {
        self.deadline = Instant::now() + Duration::from_secs(2);
        while op.get_state() == OpState::Running {
            self.step()?;
        }
        Ok(())
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.ctx.disconnect();
    }
}

fn query() -> Result<Devices> {
    let mut c = Conn::new()?;

    let sinks: Rc<RefCell<Vec<Raw>>> = Rc::default();
    let sources: Rc<RefCell<Vec<Raw>>> = Rc::default();
    let default_sink: Rc<RefCell<Option<String>>> = Rc::default();
    let intro = c.ctx.introspect();
    let s = sinks.clone();
    let op1 = intro.get_sink_info_list(move |r| {
        if let ListResult::Item(i) = r {
            s.borrow_mut().push(Raw {
                id: i.name.as_deref().unwrap_or_default().to_string(),
                description: i.description.as_deref().unwrap_or_default().to_string(),
                monitor: i.monitor_source_name.as_deref().map(str::to_string),
                rate: i.sample_spec.rate,
            });
        }
    });
    let s = sources.clone();
    let op2 = intro.get_source_info_list(move |r| {
        // Monitors are offered as their output instead.
        if let ListResult::Item(i) = r {
            if i.monitor_of_sink.is_none() {
                s.borrow_mut().push(Raw {
                    id: i.name.as_deref().unwrap_or_default().to_string(),
                    description: i.description.as_deref().unwrap_or_default().to_string(),
                    monitor: None,
                    rate: i.sample_spec.rate,
                });
            }
        }
    });
    let d = default_sink.clone();
    let op3 = intro.get_server_info(move |i| *d.borrow_mut() = i.default_sink_name.as_deref().map(str::to_string));
    c.wait(&op1)?;
    c.wait(&op2)?;
    c.wait(&op3)?;
    drop(c);

    let outputs = labelled(std::mem::take(&mut *sinks.borrow_mut()));
    let inputs = labelled(std::mem::take(&mut *sources.borrow_mut()));
    let default_output = default_sink.borrow().as_ref().and_then(|id| outputs.iter().find(|o| &o.id == id)).map(|o| o.label.clone());
    Ok(Devices { outputs, inputs, default_output })
}

/// Friendly, unique labels: the description, numbered when two match.
fn labelled(mut raw: Vec<Raw>) -> Vec<Dev> {
    raw.sort_by(|a, b| a.id.cmp(&b.id)); // stable numbering
    let mut out: Vec<Dev> = Vec::new();
    for r in raw {
        let base = if r.description.trim().is_empty() { r.id.clone() } else { r.description.clone() };
        let mut label = base.clone();
        let mut n = 2;
        while out.iter().any(|o| o.label == label) {
            label = format!("{base} ({n})");
            n += 1;
        }
        out.push(Dev { label, id: r.id, monitor: r.monitor, rate: r.rate });
    }
    out
}

/// A running stream; dropping it stops its thread.
pub struct Stream {
    stop: Arc<AtomicBool>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn spec(rate: u32) -> Spec {
    Spec { format: Format::FLOAT32NE, channels: CHANNELS, rate }
}

fn block_bytes(rate: u32, ms: u32) -> u32 {
    rate * ms / 1000 * CHANNELS as u32 * 4
}

/// Open the stream on its own thread and wait until it's open (or failed).
fn spawn(
    name: &str,
    open: impl FnOnce() -> Result<Simple> + Send + 'static,
    run: impl FnOnce(Simple, &AtomicBool) + Send + 'static,
) -> Result<Stream> {
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new().name(name.into()).spawn(move || match open() {
        Ok(s) => {
            let _ = tx.send(Ok(()));
            run(s, &st);
        }
        Err(e) => {
            let _ = tx.send(Err(e));
        }
    })?;
    rx.recv().map_err(|_| anyhow!("audio thread ended"))??;
    Ok(Stream { stop })
}

/// Record a source (an output's monitor, or a microphone / line-in).
/// `on_data` gets interleaved stereo f32 blocks. Returns (stream, rate, channels).
pub fn capture(
    source: &str,
    rate: u32,
    mut on_data: impl FnMut(&[f32]) + Send + 'static,
    failed: Arc<AtomicBool>,
) -> Result<(Stream, u32, u16)> {
    let rate = if rate == 0 { 48_000 } else { rate };
    let src = source.to_string();
    let frag = block_bytes(rate, BLOCK_MS);
    let stream = spawn(
        "pulse-capture",
        move || {
            let attr = BufferAttr { maxlength: u32::MAX, tlength: u32::MAX, prebuf: u32::MAX, minreq: u32::MAX, fragsize: frag };
            Simple::new(None, APP, Direction::Record, Some(&src), "Capture", &spec(rate), None, Some(&attr))
                .map_err(|e| anyhow!("opening capture: {e}"))
        },
        move |s, stop| {
            let mut bytes = vec![0u8; frag as usize];
            let mut samples: Vec<f32> = Vec::with_capacity(bytes.len() / 4);
            while !stop.load(Ordering::Relaxed) {
                if let Err(e) = s.read(&mut bytes) {
                    eprintln!("capture error: {e}");
                    failed.store(true, Ordering::Relaxed);
                    return;
                }
                samples.clear();
                samples.extend(bytes.chunks_exact(4).map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]])));
                on_data(&samples);
            }
        },
    )?;
    Ok((stream, rate, CHANNELS as u16))
}

/// Play to an output. `render` fills interleaved stereo f32 blocks;
/// `latency_ms` tracks how long after rendering a block starts being heard.
pub fn play(
    sink: &str,
    rate: u32,
    mut render: impl FnMut(&mut [f32]) + Send + 'static,
    failed: Arc<AtomicBool>,
    latency_ms: crate::sink::Shared32,
) -> Result<(Stream, u32, u16)> {
    let rate = if rate == 0 { 48_000 } else { rate };
    let sink = sink.to_string();
    let block = block_bytes(rate, BLOCK_MS);
    let stream = spawn(
        "pulse-play",
        move || {
            let attr = BufferAttr {
                maxlength: u32::MAX,
                tlength: block_bytes(rate, PLAY_BUFFER_MS),
                prebuf: u32::MAX,
                minreq: block,
                fragsize: u32::MAX,
            };
            // The stream is named after its output: if the sound server
            // ever moves it (it does when the default output changes, see
            // localsync.rs), it can be sent back.
            Simple::new(None, APP, Direction::Playback, Some(&sink), &sink, &spec(rate), None, Some(&attr))
                .map_err(|e| anyhow!("opening output: {e}"))
        },
        move |s, stop| {
            let block_ms = BLOCK_MS as f32;
            let mut samples = vec![0f32; block as usize / 4];
            let mut bytes: Vec<u8> = Vec::with_capacity(block as usize);
            while !stop.load(Ordering::Relaxed) {
                for x in samples.iter_mut() {
                    *x = 0.0;
                }
                render(&mut samples);
                bytes.clear();
                bytes.extend(samples.iter().flat_map(|x| x.clamp(-1.0, 1.0).to_ne_bytes()));
                // Blocks while the buffer is full: this is what paces us.
                if let Err(e) = s.write(&bytes) {
                    eprintln!("output error: {e}");
                    failed.store(true, Ordering::Relaxed);
                    return;
                }
                // Latency covers everything queued; the block just written
                // starts being heard one block before its end.
                if let Ok(us) = s.get_latency() {
                    let ms = (us.0 as f32 / 1000.0 - block_ms).max(0.0);
                    let old = latency_ms.get();
                    latency_ms.set(if old == 0.0 { ms } else { old + (ms - old) * 0.05 });
                }
            }
            let _ = s.drain();
        },
    )?;
    Ok((stream, rate, CHANNELS as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(id: &str, d: &str) -> Raw {
        Raw { id: id.into(), description: d.into(), monitor: None, rate: 48_000 }
    }

    #[test]
    fn labels_are_friendly_and_unique() {
        let v = labelled(vec![raw("b", "Speakers"), raw("a", "Speakers"), raw("c", ""), raw("d", "HDMI")]);
        let labels: Vec<_> = v.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Speakers", "Speakers (2)", "c", "HDMI"]);
        assert_eq!(v[1].id, "b");
    }
}
