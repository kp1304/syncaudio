//! Remote control: which devices (other than the host) may change settings
//! and press the host's media keys.
//!
//! Each browser makes a random secret key the first time and sends it with
//! every request. The host decides the mode:
//! - `Approved` (default): a device asks once, the host allows or denies it,
//!   allowed devices are remembered (in `control.json` next to the program).
//! - `Everyone`: any device on a switched-on network may control.
//! - `ListenOnly`: other devices may only listen.
//!
//! The host itself can always control everything.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Approved,
    Everyone,
    ListenOnly,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Remote {
    pub name: String,
    /// When it was allowed (ms since 1970).
    pub since: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    mode: Mode,
    /// Allowed devices by key.
    remotes: BTreeMap<String, Remote>,
    /// Names the host gave devices, by key (browsers can't read a phone's
    /// own name, so the host can name them).
    names: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
struct Pending {
    name: String,
    addr: String,
    since: u64,
}

/// Where a device stands, from its own point of view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Allowed,
    /// Approved mode, hasn't asked yet (or was removed).
    CanAsk,
    Waiting,
    Denied,
    ListenOnly,
}

/// A device as the host sees it. `id` is a short public stand-in for the
/// secret key.
#[derive(Clone, Debug, Serialize)]
pub struct DeviceRow {
    pub id: String,
    pub name: String,
    pub addr: String,
    pub since: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ControlInfo {
    pub mode: Mode,
    pub is_host: bool,
    pub can_control: bool,
    pub standing: Standing,
    /// Host only.
    pub requests: Vec<DeviceRow>,
    /// Host only.
    pub allowed: Vec<DeviceRow>,
    /// Host only: devices with the page open right now that aren't allowed
    /// (and aren't asking), to allow straight away.
    pub others: Vec<DeviceRow>,
    /// The name the host gave this device, if any.
    pub my_name: Option<String>,
    /// Host only: every device it knows (allowed ones, ones asking, ones that
    /// opened the page since the hub started), for the device cards.
    pub devices: Vec<DeviceCard>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceCard {
    pub id: String,
    pub name: String,
    /// What the device calls itself (e.g. "Android phone (Edge)").
    pub guess: String,
    /// The host gave it a name.
    pub named: bool,
    pub addr: String,
    pub allowed: bool,
    pub asking: bool,
    /// Has the page open right now.
    pub online: bool,
    /// Last seen (ms since 1970; 0 = not since the hub started).
    pub last_seen: u64,
}

pub struct Control {
    saved: Mutex<Saved>,
    /// Devices that have the page open (by key), so the host can allow one
    /// without it having to ask first.
    seen: Mutex<BTreeMap<String, Pending>>,
    pending: Mutex<BTreeMap<String, Pending>>,
    denied: Mutex<BTreeMap<String, u64>>,
    path: Option<PathBuf>,
}

/// Denied devices may ask again after this long.
const DENY_FOR_MS: u64 = 60_000;
/// A device counts as "open now" for this long after its last check-in.
const SEEN_FOR_MS: u64 = 30_000;
/// Unanswered requests expire after this long.
const PENDING_FOR_MS: u64 = 10 * 60_000;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Short public id for a key (shown to the host, used to allow/remove).
pub fn public_id(key: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ("syncaudio", key).hash(&mut h);
    format!("{:012x}", h.finish() & 0xffff_ffff_ffff)
}

/// Keys come from the browser: 16..64 plain characters.
pub fn valid_key(k: &str) -> bool {
    (16..=64).contains(&k.len()) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Control {
    pub fn load() -> Control {
        let path = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("control.json")));
        let saved = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Control { saved: Mutex::new(saved), seen: Default::default(), pending: Default::default(), denied: Default::default(), path }
    }

    #[cfg(test)]
    fn in_memory() -> Control {
        Control { saved: Default::default(), seen: Default::default(), pending: Default::default(), denied: Default::default(), path: None }
    }

    fn save(&self, s: &Saved) {
        if let (Some(p), Ok(txt)) = (&self.path, serde_json::to_string_pretty(s)) {
            if let Err(e) = std::fs::write(p, txt) {
                eprintln!("could not save control settings: {e}");
            }
        }
    }

    pub fn mode(&self) -> Mode {
        self.saved.lock().mode
    }

    pub fn can_control(&self, is_host: bool, key: Option<&str>) -> bool {
        if is_host {
            return true;
        }
        let s = self.saved.lock();
        match s.mode {
            Mode::Everyone => true,
            Mode::ListenOnly => false,
            Mode::Approved => key.is_some_and(|k| s.remotes.contains_key(k)),
        }
    }

    fn standing(&self, key: Option<&str>, now: u64) -> Standing {
        let s = self.saved.lock();
        match s.mode {
            Mode::Everyone => return Standing::Allowed,
            Mode::ListenOnly => return Standing::ListenOnly,
            Mode::Approved => {}
        }
        let Some(k) = key else { return Standing::CanAsk };
        if s.remotes.contains_key(k) {
            Standing::Allowed
        } else if self.pending.lock().get(k).is_some_and(|p| now - p.since < PENDING_FOR_MS) {
            Standing::Waiting
        } else if self.denied.lock().get(k).is_some_and(|t| now - t < DENY_FOR_MS) {
            Standing::Denied
        } else {
            Standing::CanAsk
        }
    }

    /// A device (not the host) checked in: remember it for the host's list.
    pub fn saw(&self, key: &str, name: &str, addr: &str) {
        let now = now_ms();
        let mut seen = self.seen.lock();
        if seen.len() >= 50 && !seen.contains_key(key) {
            // Forget the device not seen for longest.
            if let Some(old) = seen.iter().min_by_key(|(_, p)| p.since).map(|(k, _)| k.clone()) {
                seen.remove(&old);
            }
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
        if !name.is_empty() {
            // Keep an allowed device's name current.
            let mut s = self.saved.lock();
            let named = s.names.contains_key(key);
            if let Some(r) = s.remotes.get_mut(key).filter(|_| !named) {
                if r.name != name {
                    r.name = name.clone();
                    self.save(&s);
                }
            }
        }
        let name = if name.is_empty() { seen.get(key).map(|p| p.name.clone()).unwrap_or_default() } else { name };
        seen.insert(key.to_string(), Pending { name, addr: addr.to_string(), since: now });
    }

    /// Host: allow a device straight away (from the "open now" list).
    pub fn allow_seen(&self, id: &str) -> bool {
        let found = self.seen.lock().iter().find(|(k, _)| public_id(k) == id).map(|(k, p)| (k.clone(), p.clone()));
        let Some((key, p)) = found else { return false };
        self.pending.lock().remove(&key);
        self.denied.lock().remove(&key);
        let mut s = self.saved.lock();
        s.remotes.insert(key, Remote { name: p.name, since: now_ms() });
        self.save(&s);
        true
    }

    pub fn info(&self, is_host: bool, key: Option<&str>) -> ControlInfo {
        let now = now_ms();
        let (mut requests, mut allowed, mut others, mut devices) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        if is_host {
            {
                let saved = self.saved.lock();
                let pending = self.pending.lock();
                let seen = self.seen.lock();
                let mut keys: Vec<&String> = saved.remotes.keys().chain(pending.keys()).chain(seen.keys()).collect();
                keys.sort();
                keys.dedup();
                for k in keys {
                    let sn = seen.get(k);
                    let last_seen = sn.map_or(0, |p| p.since);
                    let name = saved.names.get(k).cloned()
                        .or_else(|| sn.map(|p| p.name.clone()).filter(|n| !n.is_empty()))
                        .or_else(|| pending.get(k).map(|p| p.name.clone()))
                        .or_else(|| saved.remotes.get(k).map(|r| r.name.clone()))
                        .unwrap_or_default();
                    let addr = sn.map(|p| p.addr.clone()).or_else(|| pending.get(k).map(|p| p.addr.clone())).unwrap_or_default();
                    let guess = sn.map(|p| p.name.clone()).filter(|n| !n.is_empty())
                        .or_else(|| pending.get(k).map(|p| p.name.clone()))
                        .unwrap_or_default();
                    devices.push(DeviceCard {
                        id: public_id(k),
                        name,
                        guess,
                        named: saved.names.contains_key(k),
                        addr,
                        allowed: saved.remotes.contains_key(k),
                        asking: pending.get(k).is_some_and(|p| now - p.since < PENDING_FOR_MS),
                        online: now.saturating_sub(last_seen) < SEEN_FOR_MS,
                        last_seen,
                    });
                }
                // Asking first, then by name: a stable order, so cards don't
                // jump around while devices check in.
                devices.sort_by(|a, b| (!a.asking, a.name.to_lowercase(), &a.id).cmp(&(!b.asking, b.name.to_lowercase(), &b.id)));
            }
            {
                let saved = self.saved.lock();
                let pending = self.pending.lock();
                others = self
                    .seen
                    .lock()
                    .iter()
                    .filter(|(k, p)| now - p.since < SEEN_FOR_MS && !saved.remotes.contains_key(*k) && !pending.contains_key(*k))
                    .map(|(k, p)| DeviceRow { id: public_id(k), name: p.name.clone(), addr: p.addr.clone(), since: p.since })
                    .collect();
            }
            self.pending.lock().retain(|_, p| now - p.since < PENDING_FOR_MS);
            requests = self
                .pending
                .lock()
                .iter()
                .map(|(k, p)| DeviceRow { id: public_id(k), name: p.name.clone(), addr: p.addr.clone(), since: p.since })
                .collect();
            allowed = self
                .saved
                .lock()
                .remotes
                .iter()
                .map(|(k, r)| DeviceRow { id: public_id(k), name: r.name.clone(), addr: String::new(), since: r.since })
                .collect();
        }
        ControlInfo {
            mode: self.mode(),
            is_host,
            can_control: self.can_control(is_host, key),
            standing: if is_host { Standing::Allowed } else { self.standing(key, now) },
            requests,
            allowed,
            others,
            my_name: key.and_then(|k| self.saved.lock().names.get(k).cloned()),
            devices,
        }
    }

    /// A device asks for control. Returns its standing afterwards.
    pub fn request(&self, key: &str, name: &str, addr: &str) -> Standing {
        let now = now_ms();
        match self.standing(Some(key), now) {
            Standing::CanAsk => {
                let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
                let mut p = self.pending.lock();
                // Keep the list small: a page reloading over and over can't flood it.
                if p.len() >= 20 {
                    if let Some(oldest) = p.iter().min_by_key(|(_, v)| v.since).map(|(k, _)| k.clone()) {
                        p.remove(&oldest);
                    }
                }
                p.insert(key.to_string(), Pending { name, addr: addr.to_string(), since: now });
                Standing::Waiting
            }
            s => s,
        }
    }

    /// Host: allow or deny a waiting device (by public id).
    pub fn decide(&self, id: &str, allow: bool) -> bool {
        let key = self.pending.lock().keys().find(|k| public_id(k) == id).cloned();
        let Some(key) = key else { return false };
        let p = self.pending.lock().remove(&key).expect("just found");
        if allow {
            let mut s = self.saved.lock();
            s.remotes.insert(key, Remote { name: p.name, since: now_ms() });
            self.save(&s);
        } else {
            self.denied.lock().insert(key, now_ms());
        }
        true
    }

    /// Host: take control away from an allowed device (by public id).
    pub fn revoke(&self, id: &str) -> bool {
        let mut s = self.saved.lock();
        let key = s.remotes.keys().find(|k| public_id(k) == id).cloned();
        let Some(key) = key else { return false };
        s.remotes.remove(&key);
        self.save(&s);
        true
    }

    /// Host: name a device (by public id); empty = back to its own guess.
    pub fn rename(&self, id: &str, name: &str) -> bool {
        let key = {
            let s = self.saved.lock();
            let p = self.pending.lock();
            let seen = self.seen.lock();
            s.remotes.keys().chain(p.keys()).chain(seen.keys()).find(|k| public_id(k) == id).cloned()
        };
        let Some(key) = key else { return false };
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(40).collect();
        let mut s = self.saved.lock();
        if name.is_empty() {
            s.names.remove(&key);
        } else {
            s.names.insert(key.clone(), name.clone());
            if let Some(r) = s.remotes.get_mut(&key) {
                r.name = name;
            }
        }
        self.save(&s);
        true
    }

    pub fn set_mode(&self, mode: Mode) {
        let mut s = self.saved.lock();
        s.mode = mode;
        self.save(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: &str = "abcdefghijklmnop1234";

    #[test]
    fn approved_mode_needs_the_host_to_allow() {
        let c = Control::in_memory();
        assert!(c.can_control(true, None), "host always can");
        assert!(!c.can_control(false, Some(K)));
        assert_eq!(c.info(false, Some(K)).standing, Standing::CanAsk);
        assert_eq!(c.request(K, "Android phone", "192.168.1.9"), Standing::Waiting);
        let host = c.info(true, None);
        assert_eq!(host.requests.len(), 1);
        assert_eq!(host.requests[0].addr, "192.168.1.9");
        assert!(c.decide(&public_id(K), true));
        assert!(c.can_control(false, Some(K)));
        assert_eq!(c.info(true, None).allowed[0].name, "Android phone");
        assert!(c.revoke(&public_id(K)));
        assert!(!c.can_control(false, Some(K)));
    }

    #[test]
    fn host_can_allow_an_open_device_without_a_request() {
        let c = Control::in_memory();
        c.saw(K, "Mac (Safari)", "192.168.1.7");
        let host = c.info(true, None);
        assert_eq!(host.others.len(), 1);
        assert_eq!(host.others[0].name, "Mac (Safari)");
        assert!(c.allow_seen(&host.others[0].id));
        assert!(c.can_control(false, Some(K)));
        assert!(c.info(true, None).others.is_empty(), "allowed devices leave the list");
        let cards = c.info(true, None).devices;
        assert_eq!(cards.len(), 1);
        assert!(cards[0].allowed && cards[0].online);
        // Taking control away keeps the card (now not allowed).
        assert!(c.revoke(&cards[0].id));
        let cards = c.info(true, None).devices;
        assert!(!cards[0].allowed);
        assert_eq!(cards[0].name, "Mac (Safari)");
    }

    #[test]
    fn host_names_stick_and_order_is_stable() {
        let c = Control::in_memory();
        c.saw("bbbbbbbbbbbbbbbbbbbb", "Android phone (Edge)", "1");
        c.saw(K, "Android phone (Edge)", "2");
        let id = public_id(K);
        assert!(c.rename(&id, "Kevin's Pixel"));
        c.saw(K, "Android phone (Edge)", "2"); // its own guess doesn't replace it
        let d = c.info(true, None).devices;
        assert_eq!(d[1].name, "Kevin's Pixel");
        assert_eq!(c.info(false, Some(K)).my_name.as_deref(), Some("Kevin's Pixel"));
        // Checking in again doesn't reorder.
        c.saw("bbbbbbbbbbbbbbbbbbbb", "Android phone (Edge)", "1");
        assert_eq!(c.info(true, None).devices[1].id, id);
        assert!(c.rename(&id, ""));
        assert_eq!(c.info(true, None).devices[0].name, "Android phone (Edge)");
    }

    #[test]
    fn denied_devices_wait_before_asking_again() {
        let c = Control::in_memory();
        c.request(K, "x", "");
        assert!(c.decide(&public_id(K), false));
        assert_eq!(c.request(K, "x", ""), Standing::Denied);
        assert!(!c.can_control(false, Some(K)));
    }

    #[test]
    fn modes() {
        let c = Control::in_memory();
        c.set_mode(Mode::Everyone);
        assert!(c.can_control(false, None));
        c.set_mode(Mode::ListenOnly);
        assert!(!c.can_control(false, Some(K)));
        assert!(c.can_control(true, None));
        assert_eq!(c.request(K, "x", ""), Standing::ListenOnly);
    }

    #[test]
    fn host_sees_no_keys_only_ids() {
        let c = Control::in_memory();
        c.request(K, "x", "");
        let json = serde_json::to_string(&c.info(true, None)).unwrap();
        assert!(!json.contains(K));
        // Other devices don't see the lists at all.
        assert!(c.info(false, Some("zzzzzzzzzzzzzzzzzzzz")).requests.is_empty());
    }

    #[test]
    fn keys_are_checked() {
        assert!(valid_key(K));
        assert!(!valid_key("short"));
        assert!(!valid_key("abcdefghijklmnop\"; rm"));
    }
}
