//! Linux: keep this PC's own speakers in sync with everything else.
//!
//! SyncAudio records what the default output plays. That output itself plays
//! the apps directly: ahead of every other speaker (they wait for the shared
//! delay) and out of reach of SyncAudio's volume and mute. With this on,
//! a silent "SyncAudio" output (a PulseAudio/PipeWire null sink) becomes the
//! default instead; apps play into it, SyncAudio records it, and the real
//! speakers become ordinary SyncAudio outputs, delayed to match.
//!
//! Loudness stays the same: the speaker's volume moves to the SyncAudio
//! output (which the volume keys now control) and the speaker goes to 100%.
//! Turning it off, or quitting, puts the speaker back as the default with
//! that volume. The speaker's name is saved, so a crash or restart can be
//! undone (or picked up again) on the next start.

use crate::pulse::Conn;
use anyhow::{anyhow, Result};
use libpulse_binding as pa;
use pa::callbacks::ListResult;
use pa::volume::{ChannelVolumes, Volume};
use std::cell::RefCell;
use std::rc::Rc;

/// The virtual output's server name and label.
pub const SINK: &str = "syncaudio";
const LABEL: &str = "SyncAudio";

#[derive(Clone)]
struct Sink {
    name: String,
    volume: ChannelVolumes,
    module: Option<u32>,
}

struct Server {
    default: Option<String>,
    sinks: Vec<Sink>,
}

fn server(c: &mut Conn) -> Result<Server> {
    let sinks: Rc<RefCell<Vec<Sink>>> = Rc::default();
    let default: Rc<RefCell<Option<String>>> = Rc::default();
    let intro = c.ctx.introspect();
    let s = sinks.clone();
    let op1 = intro.get_sink_info_list(move |r| {
        if let ListResult::Item(i) = r {
            s.borrow_mut().push(Sink { name: i.name.as_deref().unwrap_or_default().to_string(), volume: i.volume, module: i.owner_module });
        }
    });
    let d = default.clone();
    let op2 = intro.get_server_info(move |i| *d.borrow_mut() = i.default_sink_name.as_deref().map(str::to_string));
    c.wait(&op1)?;
    c.wait(&op2)?;
    let sinks = sinks.borrow().clone();
    let default = default.borrow().clone();
    Ok(Server { default, sinks })
}

fn set_volume(c: &mut Conn, sink: &str, v: &ChannelVolumes) -> Result<()> {
    let op = c.ctx.introspect().set_sink_volume_by_name(sink, v, None);
    c.wait(&op)
}

fn set_default(c: &mut Conn, sink: &str) -> Result<()> {
    let ok = Rc::new(RefCell::new(false));
    let k = ok.clone();
    let op = c.ctx.set_default_sink(sink, move |r| *k.borrow_mut() = r);
    c.wait(&op)?;
    if *ok.borrow() { Ok(()) } else { Err(anyhow!("the sound server didn't switch the default output")) }
}

/// Move the apps playing on the sink with index `sinks_index` to `to`. SyncAudio's own streams stay
/// (it plays to the real speakers on purpose).
fn move_apps(c: &mut Conn, to: &str, sinks_index: u32) -> Result<()> {
    let list: Rc<RefCell<Vec<u32>>> = Rc::default();
    let l = list.clone();
    let op = c.ctx.introspect().get_sink_input_info_list(move |r| {
        if let ListResult::Item(i) = r {
            let app = i.proplist.get_str("application.name").unwrap_or_default();
            if i.sink == sinks_index && app != LABEL {
                l.borrow_mut().push(i.index);
            }
        }
    });
    c.wait(&op)?;
    for idx in list.borrow().iter() {
        let op = c.ctx.introspect().move_sink_input_by_name(*idx, to, None);
        c.wait(&op)?;
    }
    Ok(())
}

/// SyncAudio's own streams that the sound server moved onto the SyncAudio
/// output (it moves every stream when the default changes, even ones that
/// asked for a device), sent back to the output they're named after.
/// Otherwise SyncAudio would record its own output: an echo loop.
pub fn fix_strays() -> Result<usize> {
    let mut c = Conn::new()?;
    let Some(ours) = sink_index(&mut c, SINK)? else { return Ok(0) };
    let strays: Rc<RefCell<Vec<(u32, String)>>> = Rc::default();
    let l = strays.clone();
    let op = c.ctx.introspect().get_sink_input_info_list(move |r| {
        if let ListResult::Item(i) = r {
            let app = i.proplist.get_str("application.name").unwrap_or_default();
            let name = i.proplist.get_str("media.name").unwrap_or_default();
            if i.sink == ours && app == LABEL {
                l.borrow_mut().push((i.index, name));
            }
        }
    });
    c.wait(&op)?;
    let list = strays.borrow().clone();
    let mut moved = 0;
    for (idx, target) in list {
        if target != SINK && sink_index(&mut c, &target)?.is_some() {
            let op = c.ctx.introspect().move_sink_input_by_name(idx, &target, None);
            c.wait(&op)?;
            moved += 1;
        }
    }
    Ok(moved)
}

fn sink_index(c: &mut Conn, name: &str) -> Result<Option<u32>> {
    let found: Rc<RefCell<Option<u32>>> = Rc::default();
    let f = found.clone();
    let op = c.ctx.introspect().get_sink_info_by_name(name, move |r| {
        if let ListResult::Item(i) = r {
            *f.borrow_mut() = Some(i.index);
        }
    });
    c.wait(&op)?;
    let v = *found.borrow();
    Ok(v)
}

fn full() -> ChannelVolumes {
    let mut v = ChannelVolumes::default();
    v.set(2, Volume::NORMAL);
    v
}

/// The speaker to use: the default unless that's already ours, then the
/// saved one, then any other output.
fn pick_speaker(s: &Server, saved: Option<&str>) -> Option<String> {
    let real = |n: &str| n != SINK && s.sinks.iter().any(|x| x.name == n);
    match s.default.as_deref() {
        Some(d) if real(d) => Some(d.to_string()),
        _ => saved.filter(|n| real(n)).map(str::to_string).or_else(|| s.sinks.iter().find(|x| x.name != SINK).map(|x| x.name.clone())),
    }
}

/// Make the SyncAudio output the default. Returns the speaker's server name
/// (to save, and to switch on as an output).
pub fn enable(saved: Option<&str>) -> Result<String> {
    let mut c = Conn::new()?;
    let s = server(&mut c)?;
    let speaker = pick_speaker(&s, saved).ok_or_else(|| anyhow!("no speakers or headphones found"))?;
    if !s.sinks.iter().any(|x| x.name == SINK) {
        let index = Rc::new(RefCell::new(u32::MAX));
        let i = index.clone();
        let args = format!("sink_name={SINK} sink_properties=device.description={LABEL}");
        let op = c.ctx.introspect().load_module("module-null-sink", &args, move |n| *i.borrow_mut() = n);
        c.wait(&op)?;
        if *index.borrow() == u32::MAX {
            return Err(anyhow!("the sound server couldn't create the SyncAudio output"));
        }
    }
    if s.default.as_deref() != Some(SINK) {
        // Same loudness: the speaker's level moves to our output.
        if let Some(sp) = s.sinks.iter().find(|x| x.name == speaker) {
            set_volume(&mut c, SINK, &sp.volume)?;
        }
        set_volume(&mut c, &speaker, &full())?;
        set_default(&mut c, SINK)?;
        if let Some(idx) = sink_index(&mut c, &speaker)? {
            move_apps(&mut c, SINK, idx)?;
        }
        // The session manager moves streams to the new default shortly after.
        drop(c);
        std::thread::sleep(std::time::Duration::from_millis(300));
        fix_strays()?;
    }
    Ok(speaker)
}

/// Put the speaker back as the default (with the volume the SyncAudio
/// output had) and remove the SyncAudio output. Nothing to do if it's gone.
pub fn disable(saved: Option<&str>) -> Result<()> {
    let mut c = Conn::new()?;
    let s = server(&mut c)?;
    let Some(ours) = s.sinks.iter().find(|x| x.name == SINK).cloned() else { return Ok(()) };
    let speaker = pick_speaker(&s, saved);
    if let Some(sp) = &speaker {
        if s.default.as_deref() == Some(SINK) {
            set_volume(&mut c, sp, &ours.volume)?;
            set_default(&mut c, sp)?;
        }
        if let Some(idx) = sink_index(&mut c, SINK)? {
            move_apps(&mut c, sp, idx)?;
        }
    }
    if let Some(m) = ours.module {
        let op = c.ctx.introspect().unload_module(m, |_| {});
        c.wait(&op)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srv(default: &str, names: &[&str]) -> Server {
        Server {
            default: Some(default.into()),
            sinks: names.iter().map(|n| Sink { name: n.to_string(), volume: ChannelVolumes::default(), module: None }).collect(),
        }
    }

    #[test]
    fn picks_the_real_speaker() {
        assert_eq!(pick_speaker(&srv("alsa.a", &["alsa.a", "alsa.b"]), None).as_deref(), Some("alsa.a"));
        // Ours is already the default (e.g. after a crash): the saved one.
        assert_eq!(pick_speaker(&srv(SINK, &[SINK, "alsa.a", "alsa.b"]), Some("alsa.b")).as_deref(), Some("alsa.b"));
        // Saved one unplugged: any other.
        assert_eq!(pick_speaker(&srv(SINK, &[SINK, "alsa.a"]), Some("usb.x")).as_deref(), Some("alsa.a"));
        assert_eq!(pick_speaker(&srv(SINK, &[SINK]), None), None);
    }

    /// Changes this machine's sound settings and puts them back:
    /// cargo test localsync -- --ignored --nocapture
    #[test]
    #[ignore]
    fn round_trip_on_this_machine() {
        let show = || {
            let mut c = Conn::new().unwrap();
            let s = server(&mut c).unwrap();
            let vols: Vec<String> = s.sinks.iter().map(|x| format!("{} {}", x.name, x.volume.avg().print())).collect();
            println!("default {:?}; {}", s.default, vols.join("; "));
        };
        show();
        disable(None).unwrap();
        show();
        let speaker = enable(None).unwrap();
        println!("speaker {speaker}");
        show();
    }

    /// A SyncAudio stream to the speaker survives switching on:
    /// cargo test localsync -- --ignored --nocapture
    #[test]
    #[ignore]
    fn own_stream_stays_on_the_speaker() {
        let speaker = { let mut c = Conn::new().unwrap(); pick_speaker(&server(&mut c).unwrap(), None).unwrap() };
        let lat = crate::sink::shared(0.0);
        let failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let _s = crate::pulse::play(&speaker, 48_000, |b| b.fill(0.0), failed, lat).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        disable(None).unwrap();
        enable(Some(&speaker)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let mut c = Conn::new().unwrap();
        let target = sink_index(&mut c, &speaker).unwrap().unwrap();
        let found: Rc<RefCell<Vec<(String, u32)>>> = Rc::default();
        let f = found.clone();
        let op = c.ctx.introspect().get_sink_input_info_list(move |r| {
            if let ListResult::Item(i) = r {
                if i.proplist.get_str("application.name").as_deref() == Some(LABEL) {
                    f.borrow_mut().push((i.proplist.get_str("media.name").unwrap_or_default(), i.sink));
                }
            }
        });
        c.wait(&op).unwrap();
        println!("speaker sink {target}; SyncAudio streams: {:?}", found.borrow());
        assert!(found.borrow().iter().any(|(n, s)| n == &speaker && *s == target));
    }
}
