//! Stutter diagnostics: a rolling log of everything on the host and on each
//! listening device that can make the sound break up. Viewed/downloaded by
//! the host from the web page (/api/diag).

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::OnceLock;

const MAX_EVENTS: usize = 2000;

#[derive(Clone, Serialize)]
pub struct Event {
    /// Hub time (ms).
    pub t: f64,
    /// What reported it: "hub", an output device name, or "listener:<id>".
    pub from: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(flatten)]
    pub data: Value,
}

#[derive(Clone, Default, Serialize)]
pub struct DeviceDiag {
    pub name: String,
    pub info: Value,
    pub counters: BTreeMap<String, u64>,
    pub max: BTreeMap<String, f64>,
    pub last_report: f64,
}

#[derive(Default)]
struct Store {
    events: VecDeque<Event>,
    counters: BTreeMap<String, BTreeMap<String, u64>>,
    devices: HashMap<String, DeviceDiag>,
    started: f64,
}

fn store() -> &'static Mutex<Store> {
    static S: OnceLock<Mutex<Store>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Store { started: crate::engine::hub_ms(), ..Default::default() }))
}

fn push(s: &mut Store, e: Event) {
    *s.counters.entry(e.from.clone()).or_default().entry(e.kind.clone()).or_default() += 1;
    if s.events.len() >= MAX_EVENTS {
        s.events.pop_front();
    }
    s.events.push_back(e);
}

/// Log something that happened on the host. Never call from an audio callback.
pub fn log(from: &str, kind: &str, data: Value) {
    let e = Event { t: crate::engine::hub_ms(), from: from.into(), kind: kind.into(), data };
    push(&mut store().lock(), e);
}

/// A listening device's periodic report (see Diag in listen.js).
pub fn listener_report(id: &str, name: &str, mut v: Value) {
    let from = format!("listener:{id}");
    let now = crate::engine::hub_ms();
    let mut s = store().lock();
    if let Some(Value::Array(evs)) = v.get_mut("events").map(Value::take) {
        for mut ev in evs.into_iter().take(300) {
            let Some(o) = ev.as_object_mut() else { continue };
            let kind = o.remove("type").and_then(|k| k.as_str().map(String::from)).unwrap_or_default();
            if kind.is_empty() || kind.len() > 40 {
                continue;
            }
            let local = o.remove("local").and_then(|x| x.as_bool()).unwrap_or(false);
            let t = o.remove("t").and_then(|x| x.as_f64()).unwrap_or(now);
            // Unsynced times are the device's own clock: use arrival time.
            let t = if local { now } else { t };
            push(&mut s, Event { t, from: from.clone(), kind, data: Value::Object(o.clone()) });
        }
    }
    let d = s.devices.entry(from).or_default();
    d.name = name.chars().take(60).collect();
    d.last_report = now;
    if let Some(info) = v.get("info") {
        d.info = info.clone();
    }
    if let Some(Value::Object(m)) = v.get("max") {
        for (k, x) in m {
            if let Some(x) = x.as_f64() {
                let e = d.max.entry(k.clone()).or_default();
                *e = e.max(x);
            }
        }
    }
    if let Some(Value::Object(c)) = v.get("counters") {
        d.counters = c.iter().filter_map(|(k, x)| x.as_u64().map(|x| (k.clone(), x))).collect();
    }
}

#[derive(Serialize)]
pub struct Report {
    pub hub_now: f64,
    pub since: f64,
    /// Event counts per reporter (since the log was cleared).
    pub counts: BTreeMap<String, BTreeMap<String, u64>>,
    pub devices: HashMap<String, DeviceDiag>,
    pub events: Vec<Event>,
}

pub fn report() -> Report {
    let s = store().lock();
    Report {
        hub_now: crate::engine::hub_ms(),
        since: s.started,
        counts: s.counters.clone(),
        devices: s.devices.clone(),
        events: s.events.iter().cloned().collect(),
    }
}

pub fn clear() {
    let mut s = store().lock();
    *s = Store { started: crate::engine::hub_ms(), ..Default::default() };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collects_listener_and_hub_events() {
        clear();
        log("hub", "delay_change", json!({ "was": 300, "to": 550 }));
        listener_report(
            "abc",
            "Android phone",
            json!({
                "events": [{ "t": 1234.0, "type": "dropout", "behindMs": 12 },
                           { "t": 5.0, "local": true, "type": "page_hidden" },
                           { "no_type": 1 }],
                "counters": { "dropout": 3 },
                "max": { "packetGapMs": 410.5 },
                "info": { "buffer": 8192 }
            }),
        );
        let r = report();
        assert_eq!(r.counts["hub"]["delay_change"], 1);
        assert_eq!(r.counts["listener:abc"]["dropout"], 1);
        assert_eq!(r.devices["listener:abc"].counters["dropout"], 3);
        assert_eq!(r.devices["listener:abc"].max["packetGapMs"], 410.5);
        let drop = r.events.iter().find(|e| e.kind == "dropout").unwrap();
        assert_eq!(drop.t, 1234.0);
        assert_eq!(drop.data["behindMs"], 12);
        assert_eq!(r.events.len(), 3); // the event without a type is dropped
    }
}
