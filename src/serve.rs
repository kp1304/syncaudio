//! Serves the web UI only on the networks the user switched on. Each one
//! gets its own listening socket, so switched-off networks can't reach the
//! port at all; this device (127.0.0.1) is always served.

use crate::engine::Engine;
use crate::firewall::{self, Category, FwState, Kind};
use crate::netif::{self, Iface};
use axum::extract::connect_info::Connected;
use axum::serve::IncomingStream;
use axum::Router;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Notify};

/// Who is on each end of a connection.
#[derive(Clone, Copy, Debug)]
pub struct Conn {
    /// The host address the device connected to (which network).
    pub local: SocketAddr,
    pub remote: SocketAddr,
}

impl Connected<IncomingStream<'_, TcpListener>> for Conn {
    fn connect_info(s: IncomingStream<'_, TcpListener>) -> Self {
        let remote = *s.remote_addr();
        let local = s.io().local_addr().unwrap_or(remote);
        Conn { local, remote }
    }
}

/// A connection comes from the host itself if it starts at loopback or at
/// one of the host's own addresses (e.g. opening its own Wi-Fi link).
fn from_host(ip: IpAddr, own: &[Iface]) -> bool {
    ip.is_loopback() || own.iter().any(|i| IpAddr::V4(i.ip) == ip)
}

#[derive(Clone, Debug, Serialize)]
pub struct NetworkInfo {
    #[serde(flatten)]
    pub iface: Iface,
    pub enabled: bool,
    /// Actually reachable on this network right now.
    pub listening: bool,
    pub error: Option<String>,
    pub url: String,
    /// What Windows calls this network (None = unknown, or not Windows).
    pub category: Option<Category>,
    /// The firewalld zone it is in (Linux).
    pub zone: Option<String>,
    /// Does the firewall let other devices in on it? (None = can't tell)
    /// Also true once another device has connected on it.
    pub firewall_ok: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostInfo {
    /// This device's name.
    pub name: String,
    pub port: u16,
    /// The page asking is running on the host itself.
    pub is_host: bool,
    /// Only shown to the host.
    pub networks: Vec<NetworkInfo>,
    /// Couldn't read the firewall (only shown to the host).
    pub firewall_error: Option<String>,
    /// Which firewall the host runs (None = couldn't read it).
    pub firewall_kind: Option<Kind>,
    /// A firewall fix is running (waiting for the Windows prompt / password).
    pub firewall_busy: bool,
    /// How many inbound firewall rules SyncAudio has, to offer removing them
    /// (None = can't tell: ufw keeps its rules root-only).
    pub firewall_rules: Option<usize>,
    /// Running from the installed folder (see install.rs).
    pub installed: bool,
}

struct Bound {
    stop: oneshot::Sender<()>,
}

pub struct Hosting {
    pub port: u16,
    pub name: String,
    engine: Engine,
    ifaces: Mutex<Vec<Iface>>,
    bound: Mutex<HashMap<Ipv4Addr, Bound>>,
    errors: Mutex<HashMap<Ipv4Addr, String>>,
    /// Addresses that may be used right now (loopback + switched-on networks).
    allowed: Mutex<HashSet<IpAddr>>,
    changed: Notify,
    fw: Mutex<Option<Result<FwState, String>>>,
    fw_busy: std::sync::atomic::AtomicBool,
    /// Host addresses another device has connected to: proof the firewall
    /// lets devices in there, when it can't be read.
    reached: Mutex<HashSet<Ipv4Addr>>,
    /// Who may control the hub besides the host.
    pub control: crate::control::Control,
    /// Automatic speaker alignment.
    pub align: Arc<crate::align::Aligner>,
    /// Background microphone check (micsync.rs).
    pub micsync: Arc<crate::micsync::MicSync>,
}

impl Hosting {
    pub fn new(engine: Engine, port: u16) -> Arc<Hosting> {
        firewall::set_port(port);
        let align = crate::align::Aligner::new();
        let micsync = crate::micsync::MicSync::start(engine.clone(), align.clone());
        Arc::new(Hosting {
            port,
            name: netif::host_name(),
            engine,
            ifaces: Mutex::new(Vec::new()),
            bound: Mutex::new(HashMap::new()),
            errors: Mutex::new(HashMap::new()),
            allowed: Mutex::new(HashSet::new()),
            changed: Notify::new(),
            fw: Mutex::new(None),
            fw_busy: Default::default(),
            reached: Mutex::new(HashSet::new()),
            control: crate::control::Control::load(),
            align,
            micsync,
        })
    }

    /// May a request that arrived on `local` be served?
    pub fn allows(&self, local: &SocketAddr) -> bool {
        local.ip().is_loopback() || self.allowed.lock().contains(&local.ip())
    }

    /// Is this connection coming from the host itself?
    pub fn is_host(&self, c: &Conn) -> bool {
        from_host(c.remote.ip(), &self.ifaces.lock())
    }

    /// Note a request from another device: it got through the firewall.
    pub fn note_reached(&self, c: &Conn) {
        if let IpAddr::V4(ip) = c.local.ip() {
            if !ip.is_loopback() && !self.is_host(c) {
                self.reached.lock().insert(ip);
            }
        }
    }

    /// Re-check the networks now (after a switch was flipped).
    pub fn refresh(&self) {
        self.changed.notify_one();
    }

    pub fn info(&self, c: &Conn) -> HostInfo {
        let is_host = self.is_host(c);
        let mut networks = Vec::new();
        let mut firewall_error = None;
        if is_host {
            let fw = self.fw.lock().clone();
            if let Some(Err(e)) = &fw {
                firewall_error = Some(e.clone());
            }
            let fw = fw.and_then(|r| r.ok());
            let choices = self.engine.network_choices();
            let bound = self.bound.lock();
            let errors = self.errors.lock();
            let reached = self.reached.lock();
            for i in self.ifaces.lock().iter() {
                let checked = fw.as_ref().and_then(|f| f.open_on(&i.name, i.ip));
                networks.push(NetworkInfo {
                    enabled: netif::enabled(i, &choices),
                    listening: bound.contains_key(&i.ip),
                    error: errors.get(&i.ip).cloned(),
                    url: format!("http://{}:{}", i.ip, self.port),
                    category: fw.as_ref().and_then(|f| f.category_of(&i.name)),
                    zone: fw.as_ref().and_then(|f| f.zone(&i.name)),
                    firewall_ok: checked.or(reached.contains(&i.ip).then_some(true)),
                    iface: i.clone(),
                });
            }
        }
        HostInfo {
            name: self.name.clone(),
            port: self.port,
            is_host,
            networks,
            firewall_error,
            firewall_kind: if is_host { self.fw.lock().as_ref().and_then(|r| r.as_ref().ok()).map(|f| f.kind) } else { None },
            firewall_busy: self.fw_busy.load(std::sync::atomic::Ordering::Relaxed),
            installed: crate::install::is_installed_copy(),
            firewall_rules: if is_host {
                self.fw.lock().as_ref().and_then(|r| r.as_ref().ok()).and_then(|f| f.our_rules())
            } else {
                Some(0)
            },
        }
    }

    /// Re-read the firewall state.
    pub async fn check_firewall(&self) {
        let r = tokio::task::spawn_blocking(firewall::check).await;
        let r = match r {
            Ok(Ok(s)) => Ok(s),
            Ok(Err(e)) => Err(format!("{e:#}")),
            Err(e) => Err(e.to_string()),
        };
        *self.fw.lock() = Some(r);
    }

    /// Ask Windows (administrator prompt on the host) to let SyncAudio in on
    /// private networks, plus every switched-on network Windows calls Public
    /// or Domain (limited to the host's address there). Linux (password
    /// prompt): every switched-on network.
    pub async fn fix_firewall(&self) -> Result<(), String> {
        let extra: Vec<(String, Ipv4Addr)> = {
            let fw = self.fw.lock().clone().and_then(|r| r.ok());
            let choices = self.engine.network_choices();
            self.ifaces
                .lock()
                .iter()
                .filter(|i| netif::enabled(i, &choices))
                .filter(|i| {
                    cfg!(not(windows)) || matches!(
                        fw.as_ref().map(|f| f.category(&i.name)),
                        Some(firewall::Category::Public | firewall::Category::Domain)
                    )
                })
                .map(|i| (i.name.clone(), i.ip))
                .collect()
        };
        self.elevated(move || firewall::allow(&extra)).await
    }

    /// Remove every firewall rule for SyncAudio (administrator prompt).
    pub async fn remove_firewall(&self) -> Result<(), String> {
        let r = self.elevated(firewall::remove_all).await;
        // Earlier connections no longer prove anything.
        self.reached.lock().clear();
        r
    }

    async fn elevated(&self, f: impl FnOnce() -> anyhow::Result<()> + Send + 'static) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        if self.fw_busy.swap(true, Ordering::SeqCst) {
            return Err("already waiting for approval".into());
        }
        let r = tokio::task::spawn_blocking(f).await;
        self.fw_busy.store(false, Ordering::SeqCst);
        self.check_firewall().await;
        match r {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(format!("{e:#}")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Serve on 127.0.0.1, then keep the network sockets matching the
    /// switches (and the addresses Windows currently has).
    pub async fn run(self: Arc<Self>, app: Router) -> anyhow::Result<()> {
        let local = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))).await?;
        let svc = app.clone().into_make_service_with_connect_info::<Conn>();
        tokio::spawn(async move {
            let _ = axum::serve(local, svc).await;
        });
        // Diagnostics: watch the host's own outputs (and the Wi-Fi mix) for
        // dropouts, refills and resyncs.
        let eng = self.engine.clone();
        tokio::spawn(async move {
            let mut last: HashMap<String, (u64, u64, u64)> = HashMap::new();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                for (name, u, r, s) in eng.sink_counters() {
                    let from = if name == crate::engine::NET_OUT { "Wi-Fi mix".to_string() } else { name.clone() };
                    if let Some(&(u0, r0, s0)) = last.get(&name) {
                        for (kind, now, before) in [("dropout", u, u0), ("refill", r, r0), ("resync", s, s0)] {
                            if now > before {
                                crate::diag::log(&from, kind, serde_json::json!({ "count": now - before }));
                            }
                        }
                    }
                    last.insert(name, (u, r, s));
                }
            }
        });
        // Firewall and network categories: now and every minute (the user
        // may change them in Windows Settings).
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.check_firewall().await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        loop {
            self.sync(&app).await;
            tokio::select! {
                _ = self.changed.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    }

    async fn sync(&self, app: &Router) {
        let ifaces = tokio::task::spawn_blocking(netif::list).await.unwrap_or_default();
        let choices = self.engine.network_choices();
        let want: HashSet<Ipv4Addr> = ifaces.iter().filter(|i| netif::enabled(i, &choices)).map(|i| i.ip).collect();
        *self.ifaces.lock() = ifaces;
        // Stop first so the allowed set never includes a switched-off network.
        *self.allowed.lock() = want.iter().map(|ip| IpAddr::V4(*ip)).collect();
        {
            let mut bound = self.bound.lock();
            let gone: Vec<Ipv4Addr> = bound.keys().filter(|ip| !want.contains(ip)).copied().collect();
            for ip in gone {
                if let Some(b) = bound.remove(&ip) {
                    let _ = b.stop.send(());
                }
            }
        }
        self.errors.lock().retain(|ip, _| want.contains(ip));
        for ip in want {
            if self.bound.lock().contains_key(&ip) {
                continue;
            }
            match TcpListener::bind(SocketAddr::from((ip, self.port))).await {
                Ok(l) => {
                    let (tx, rx) = oneshot::channel();
                    let svc = app.clone().into_make_service_with_connect_info::<Conn>();
                    tokio::spawn(async move {
                        let _ = axum::serve(l, svc)
                            .with_graceful_shutdown(async {
                                let _ = rx.await;
                            })
                            .await;
                    });
                    self.bound.lock().insert(ip, Bound { stop: tx });
                    self.errors.lock().remove(&ip);
                }
                Err(e) => {
                    self.errors.lock().insert(ip, e.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_counts_as_host() {
        let own = vec![Iface {
            name: "Wi-Fi".into(),
            description: String::new(),
            ip: Ipv4Addr::new(192, 168, 1, 5),
            hardware: true,
            wireless: true,
        }];
        assert!(from_host("127.0.0.1".parse().unwrap(), &own));
        assert!(from_host("192.168.1.5".parse().unwrap(), &own));
        assert!(!from_host("192.168.1.20".parse().unwrap(), &own)); // a phone
        assert!(!from_host("10.147.17.3".parse().unwrap(), &own)); // a VPN peer
    }
}
