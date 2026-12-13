//! The hotspot: lets the host turn this PC into a Wi-Fi network that phones
//! join directly (no router needed).
//!
//! Windows: its Mobile Hotspot, through the tethering API (via PowerShell,
//! like the firewall module), so the name and password are the ones set in
//! Windows Settings → Mobile hotspot.
//!
//! Linux: SyncAudio runs it itself (see `linux` below): a second, virtual
//! interface on the Wi-Fi card, hostapd for the access point, dnsmasq for
//! addresses. The PC stays on its own Wi-Fi meanwhile.

use serde::{Deserialize, Serialize};

/// What the Networks panel shows (host only: it includes the password).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct HotspotInfo {
    /// This PC can run a hotspot (has a Wi-Fi adapter that supports it).
    pub supported: bool,
    /// "on", "off", "starting" or "unknown".
    pub state: String,
    pub ssid: String,
    pub passphrase: String,
    pub clients: u32,
    /// Why it couldn't be read or changed, in Windows' words.
    pub error: Option<String>,
    /// Who keeps the name and password: "windows" (its Settings) or
    /// "syncaudio" (Linux: made up by SyncAudio, kept in its config).
    pub managed_by: String,
}

/// One line of the hotspot check (Linux): what was looked at, how it went,
/// and what it means or what to do.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Check {
    pub name: String,
    /// "ok", "warn" or "fail".
    pub status: &'static str,
    pub detail: String,
}

impl Check {
    #[allow(dead_code)]
    fn new(name: &str, status: &'static str, detail: impl Into<String>) -> Check {
        Check { name: name.into(), status, detail: detail.into() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Status,
    Start,
    Stop,
    /// Start again with the current name and password (only if running).
    Restart,
}

impl Action {
    fn word(self) -> &'static str {
        match self {
            Action::Status => "status",
            Action::Start | Action::Restart => "start",
            Action::Stop => "stop",
        }
    }
}

/// Windows' TetheringOperationalState → our word.
fn state_word(n: i64) -> &'static str {
    match n {
        1 => "on",
        2 => "off",
        3 => "starting",
        _ => "unknown",
    }
}

/// Windows' TetheringOperationStatus when starting/stopping fails.
fn status_text(n: i64) -> String {
    match n {
        0 => String::new(),
        2 => "Mobile hotspot isn't set up on this PC (open Windows Settings → Mobile hotspot once)".into(),
        3 => "Mobile hotspot is turned off by a policy on this PC".into(),
        4 => "The Wi-Fi adapter can't run a hotspot right now".into(),
        5 => "Wi-Fi is off: turn it on first".into(),
        6 => "Bluetooth must be on to start the hotspot remotely".into(),
        7 => "The Wi-Fi adapter doesn't support a hotspot while it is connected (try 2.4 GHz in Windows Settings → Mobile hotspot)".into(),
        8 => "The Wi-Fi adapter needs the hotspot on the same band as its connection".into(),
        _ => format!("Windows couldn't change the hotspot (code {n})"),
    }
}

/// What the PowerShell script prints.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Raw {
    ok: bool,
    state: i64,
    ssid: String,
    pass: String,
    clients: u32,
    status: i64,
    error: String,
}

fn parse(json: &[u8]) -> HotspotInfo {
    let raw: Raw = match serde_json::from_slice(json) {
        Ok(r) => r,
        Err(e) => return HotspotInfo { state: "unknown".into(), error: Some(format!("unreadable answer from Windows: {e}")), ..Default::default() },
    };
    if !raw.ok {
        return HotspotInfo {
            state: "unknown".into(),
            error: Some(if raw.error.is_empty() { "this PC can't run a Mobile hotspot".into() } else { raw.error }),
            ..Default::default()
        };
    }
    // A failed start/stop still reports the state; Windows' own words win.
    let err = if raw.error.is_empty() { status_text(raw.status) } else { raw.error };
    HotspotInfo {
        supported: true,
        state: state_word(raw.state).into(),
        ssid: raw.ssid,
        passphrase: raw.pass,
        clients: raw.clients,
        error: if err.is_empty() { None } else { Some(err) },
        managed_by: "windows".into(),
    }
}

/// The PowerShell script for one action (WinRT via .NET's AsTask bridge).
fn script(a: Action) -> String {
    format!(
        r#"$ErrorActionPreference='Stop'
$o = @{{ ok = $false; state = 0; ssid = ''; pass = ''; clients = 0; status = 0; error = '' }}
try {{
  Add-Type -AssemblyName System.Runtime.WindowsRuntime
  $asTask = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]
  function Wait-Op($op, $type) {{ $t = $asTask.MakeGenericMethod($type).Invoke($null, @($op)); if (-not $t.Wait(20000)) {{ throw 'Windows did not finish switching the hotspot within 20 seconds. This PC may be on a connection it cannot share (e.g. a phone hotspot): try from Windows Settings, Mobile hotspot' }}; $t.Result }}
  $ni = [Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType=WindowsRuntime]
  $cp = $ni::GetInternetConnectionProfile()
  if (-not $cp) {{ $cp = $ni::GetConnectionProfiles() | Where-Object {{ $_.GetNetworkConnectivityLevel() -ge 1 }} | Select-Object -First 1 }}
  if (-not $cp) {{ throw 'No network connection to share: connect to Wi-Fi or Ethernet first' }}
  $tm = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringManager, Windows.Networking.NetworkOperators, ContentType=WindowsRuntime]::CreateFromConnectionProfile($cp)
  $rt = [Windows.Networking.NetworkOperators.NetworkOperatorTetheringOperationResult, Windows.Networking.NetworkOperators, ContentType=WindowsRuntime]
  try {{ switch ('{action}') {{
    'start' {{ if ([int]$tm.TetheringOperationalState -ne 1) {{ $o.status = [int](Wait-Op ($tm.StartTetheringAsync()) $rt).Status }} }}
    'stop'  {{ if ([int]$tm.TetheringOperationalState -ne 2) {{ $o.status = [int](Wait-Op ($tm.StopTetheringAsync()) $rt).Status }} }}
  }} }} catch {{ $o.error = $_.Exception.InnerException.Message; if (-not $o.error) {{ $o.error = $_.Exception.Message }} }}
  $cfg = $tm.GetCurrentAccessPointConfiguration()
  $o.ok = $true
  $o.state = [int]$tm.TetheringOperationalState
  $o.ssid = [string]$cfg.Ssid
  $o.pass = [string]$cfg.Passphrase
  $o.clients = [int]$tm.ClientCount
}} catch {{ $o.error = $_.Exception.Message }}
$o | ConvertTo-Json -Compress"#,
        action = a.word()
    )
}

#[cfg(windows)]
pub fn run(a: Action) -> HotspotInfo {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script(a)])
        .creation_flags(NO_WINDOW)
        .output()
    {
        Ok(out) => parse(&out.stdout),
        Err(e) => HotspotInfo { state: "unknown".into(), error: Some(e.to_string()), ..Default::default() },
    }
}

#[cfg(target_os = "linux")]
pub use linux::{check, configure, run, IFACE};

/// Windows runs its own hotspot: nothing for SyncAudio to check.
#[cfg(not(target_os = "linux"))]
pub fn check() -> Vec<Check> {
    Vec::new()
}

/// Windows keeps the name and password in its own Settings.
#[cfg(not(target_os = "linux"))]
pub fn configure(_ssid: &str, _pass: &str) -> Result<(), String> {
    Err("The name and password are set in Windows Settings › Mobile hotspot.".into())
}

#[cfg(target_os = "linux")]
mod linux {
    //! Why not NetworkManager's own hotspot: it puts the Wi-Fi card itself
    //! into access-point mode, which drops the PC's Wi-Fi connection. A
    //! virtual interface next to it can't be handed to NetworkManager
    //! either (its wpa_supplicant needs the interface in client mode first,
    //! and cards allow one client interface). hostapd runs it instead.
    //!
    //! One radio serves both networks, so the hotspot must use the channel
    //! the PC's Wi-Fi is on. Most cards only start a network on 2.4 GHz
    //! (5 GHz channels are "no initiating radiation" until a router there is
    //! heard); a 5 GHz connection is tried and explained if it fails.
    //!
    //! Starting and stopping need root: one password prompt each (polkit).
    //! Reading the state needs nothing. It keeps running if SyncAudio quits,
    //! like Windows' hotspot, and is gone after a restart.
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// The hotspot's interface (Networks shows it as "SyncAudio hotspot").
    pub const IFACE: &str = "sa-hotspot";
    /// Root's state (pid files, the copy of hostapd.conf, leases).
    const DIR: &str = "/run/syncaudio-hotspot";
    /// When the PC isn't on any Wi-Fi: a 2.4 GHz channel allowed everywhere.
    const IDLE_CHANNEL: (u32, u32) = (6, 2437);

    /// Undo everything the start script does (also run before starting, to
    /// clear leftovers). Never fails. Firewall rules carry the comment
    /// "SyncAudio hotspot", apart from SyncAudio's own "SyncAudio" rule.
    const STOP: &str = r#"
DIR=/run/syncaudio-hotspot AP=sa-hotspot COMMENT='SyncAudio hotspot'
stop_all() {
  for p in hostapd dnsmasq; do
    [ -f $DIR/$p.pid ] && kill "$(cat $DIR/$p.pid)" 2>/dev/null
  done
  nft delete table ip syncaudio_hotspot 2>/dev/null
  [ -f $DIR/ip_forward ] && sysctl -q -w net.ipv4.ip_forward="$(cat $DIR/ip_forward)"
  iw dev $AP del 2>/dev/null
  if [ -f /run/NetworkManager/conf.d/90-syncaudio-hotspot.conf ]; then
    rm -f /run/NetworkManager/conf.d/90-syncaudio-hotspot.conf
    nmcli general reload conf 2>/dev/null
  fi
  [ -f $DIR/power_save ] && iw dev "$(cat $DIR/wifi)" set power_save on 2>/dev/null
  if command -v ufw >/dev/null; then
    for n in $(ufw status numbered | sed -n "s/^\[ *\([0-9]*\)\].*# $COMMENT\$/\1/p" | sort -rn); do
      ufw --force delete "$n" >/dev/null
    done
  fi
  if command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd -q --zone=trusted --remove-interface=$AP 2>/dev/null
  fi
  rm -f $DIR/*.pid $DIR/ip_forward $DIR/power_save $DIR/wifi
  return 0
}
"#;

    /// $1 Wi-Fi interface, $2 hostapd.conf to use (written by SyncAudio,
    /// private to the user), $3 SyncAudio's port.
    const START: &str = r#"
WIFI=$1 CONF=$2 PORT=$3 NET=10.42.0
fail() { echo "$*" >&2; stop_all; exit 1; }
stop_all
mkdir -p $DIR && chmod 755 $DIR
install -m 600 "$CONF" $DIR/hostapd.conf || fail "couldn't read the hotspot settings"
echo "$WIFI" >$DIR/wifi
cat /proc/sys/net/ipv4/ip_forward >$DIR/ip_forward

# Power saving lets the shared radio doze, which phones hear as dropouts.
# Changed before the hotspot interface exists: Intel 9000-series firmware
# crashes (and drops both networks) when it changes while an AP is set up.
iw dev $WIFI get power_save 2>/dev/null | grep -q ': on' && echo on >$DIR/power_save
iw dev $WIFI set power_save off 2>/dev/null

# NetworkManager must leave the hotspot interface alone, or its Wi-Fi client
# takes it before hostapd can. Told before the interface exists ("managed
# no" afterwards loses the race sometimes); /run is gone after a restart.
if command -v nmcli >/dev/null; then
  mkdir -p /run/NetworkManager/conf.d
  printf '[keyfile]\nunmanaged-devices+=interface-name:%s;interface-name:p2p-dev-%s\n' $AP $AP >/run/NetworkManager/conf.d/90-syncaudio-hotspot.conf
  nmcli general reload conf 2>/dev/null
fi

# The access point: a second interface on the card, with its own address
# (the card's, marked "locally administered").
mac=$(cat /sys/class/net/$WIFI/address)
first=$(( 0x${mac%%:*} | 0x02 ))
[ $first -eq $(( 0x${mac%%:*} )) ] && first=$(( first ^ 0x04 ))
iw dev $WIFI interface add $AP type __ap || fail "the Wi-Fi card refused a second (hotspot) interface"
command -v nmcli >/dev/null && nmcli device set $AP managed no 2>/dev/null
ip link set $AP address "$(printf %02x $first):${mac#*:}"

rm -f $DIR/hostapd.log
hostapd -B -P $DIR/hostapd.pid -f $DIR/hostapd.log $DIR/hostapd.conf >/dev/null 2>&1
for i in $(seq 1 20); do grep -q -e AP-ENABLED -e AP-DISABLED -e 'Could not' $DIR/hostapd.log 2>/dev/null && break; sleep 0.5; done
grep -q AP-ENABLED $DIR/hostapd.log 2>/dev/null || fail "hostapd: $(grep -v -e '^Configuration file' -e 'interface state' $DIR/hostapd.log 2>/dev/null | tail -3 | tr '\n' ' ')"

ip addr add $NET.1/24 dev $AP || fail "couldn't give the hotspot its address"
dnsmasq --interface=$AP --bind-interfaces --except-interface=lo \
  --dhcp-range=$NET.10,$NET.200,255.255.255.0,12h --dhcp-option=option:router,$NET.1 \
  --pid-file=$DIR/dnsmasq.pid --dhcp-leasefile=$DIR/leases --log-facility=$DIR/dnsmasq.log \
  || fail "dnsmasq couldn't start (it hands phones their addresses)"

# Internet for the phones (SyncAudio itself doesn't need it).
sysctl -q -w net.ipv4.ip_forward=1
printf 'table ip syncaudio_hotspot {\n chain post {\n  type nat hook postrouting priority 100;\n  ip saddr %s.0/24 oifname != "%s" masquerade\n }\n}\n' $NET $AP | nft -f - 2>/dev/null

# Firewall: addresses, names and SyncAudio on the hotspot only.
if command -v ufw >/dev/null && grep -q '^ENABLED=yes' /etc/ufw/ufw.conf 2>/dev/null; then
  ufw allow in on $AP to any port 67 proto udp comment "$COMMENT" >/dev/null
  ufw allow in on $AP to any port 53 comment "$COMMENT" >/dev/null
  ufw allow in on $AP to any port $PORT proto tcp comment "$COMMENT" >/dev/null
  ufw route allow in on $AP comment "$COMMENT" >/dev/null
fi
if command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
  firewall-cmd -q --zone=trusted --add-interface=$AP
fi
exit 0
"#;

    // ---------- reading (no root needed) ----------

    fn out(prog: &str, args: &[&str]) -> Option<String> {
        let o = Command::new(crate::firewall::find(prog)?).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// The PC's Wi-Fi interface, and its (channel, MHz) when connected.
    #[derive(Debug, PartialEq)]
    pub(super) struct Wifi {
        pub name: String,
        pub channel: Option<(u32, u32)>,
    }

    /// The client interface from `iw dev`, a connected one first.
    pub(super) fn parse_iw_dev(text: &str) -> Option<Wifi> {
        let mut all: Vec<(Wifi, bool)> = Vec::new(); // (interface, managed)
        for line in text.lines().map(str::trim) {
            if let Some(n) = line.strip_prefix("Interface ") {
                all.push((Wifi { name: n.trim().to_string(), channel: None }, false));
            } else if let Some((w, managed)) = all.last_mut() {
                if let Some(t) = line.strip_prefix("type ") {
                    *managed = t.trim() == "managed";
                } else if let Some(c) = line.strip_prefix("channel ") {
                    // "channel 4 (2427 MHz), width: 20 MHz, center1: 2427 MHz"
                    let ch = c.split_whitespace().next().and_then(|x| x.parse().ok());
                    let mhz = c.split('(').nth(1).and_then(|x| x.split_whitespace().next()).and_then(|x| x.parse().ok());
                    if let (Some(ch), Some(mhz)) = (ch, mhz) {
                        w.channel = Some((ch, mhz));
                    }
                }
            }
        }
        let mut v: Vec<Wifi> = all.into_iter().filter(|(w, m)| *m && w.name != IFACE).map(|(w, _)| w).collect();
        v.sort_by_key(|w| w.channel.is_none());
        v.into_iter().next()
    }

    /// The card lists access-point mode among its interface types.
    fn card_can_host() -> bool {
        out("iw", &["phy"]).is_some_and(|t| {
            let modes = t.split("Supported interface modes:").nth(1).unwrap_or("");
            modes.lines().skip(1).take_while(|l| l.trim_start().starts_with('*')).any(|l| l.trim().trim_start_matches(['*', ' ']) == "AP")
        })
    }

    fn running() -> bool {
        std::fs::read_to_string(format!("{DIR}/hostapd.pid"))
            .ok()
            .and_then(|p| std::fs::read_to_string(format!("/proc/{}/comm", p.trim())).ok())
            .is_some_and(|c| c.trim() == "hostapd")
            && Path::new("/sys/class/net").join(IFACE).exists()
    }

    fn clients() -> u32 {
        out("iw", &["dev", IFACE, "station", "dump"]).map_or(0, |t| t.lines().filter(|l| l.starts_with("Station ")).count() as u32)
    }

    // ---------- name and password (kept between runs) ----------

    #[derive(Serialize, Deserialize)]
    struct Saved {
        ssid: String,
        pass: String,
    }

    fn config_dir() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| ".".into())
            .join("syncaudio")
    }

    /// Letters and digits that are easy to read and type on a phone.
    fn random_pass() -> String {
        use std::io::Read;
        const ABC: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
        let mut b = [0u8; 12];
        if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            for (i, x) in b.iter_mut().enumerate() {
                *x = (t >> (i * 5)) as u8;
            }
        }
        b.iter().map(|x| ABC[*x as usize % ABC.len()] as char).collect()
    }

    pub(super) fn default_ssid(host: &str) -> String {
        let host: String = host.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(22).collect();
        if host.is_empty() { "SyncAudio".into() } else { format!("SyncAudio-{host}") }
    }

    /// The name and password, made up the first time.
    fn saved() -> Saved {
        let path = config_dir().join("hotspot.json");
        if let Some(s) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Saved>(&t).ok()) {
            if !s.ssid.is_empty() && s.pass.len() >= 8 {
                return s;
            }
        }
        let s = Saved { ssid: default_ssid(&crate::netif::host_name()), pass: random_pass() };
        let _ = std::fs::create_dir_all(config_dir());
        if let Ok(json) = serde_json::to_string_pretty(&s) {
            let _ = write_private(&path, &json);
        }
        s
    }

    fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::remove_file(path);
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(text.as_bytes())
    }

    /// hostapd's defaults otherwise. Not `dtim_period=1`: Intel 9000-series
    /// firmware crashed right after starting the network with it.
    pub(super) fn hostapd_conf(ssid: &str, pass: &str, channel: u32, mhz: u32) -> String {
        let band = if mhz >= 5000 { "hw_mode=a\nieee80211n=1\nieee80211ac=1" } else { "hw_mode=g\nieee80211n=1" };
        format!(
            "interface={IFACE}\ndriver=nl80211\nssid={ssid}\n{band}\nchannel={channel}\nwmm_enabled=1\n\
             auth_algs=1\nwpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase={pass}\n"
        )
    }

    /// Change the name and password (used from the next start). Wi-Fi
    /// allows names of 1–32 bytes and passwords of 8–63 plain characters.
    pub fn configure(ssid: &str, pass: &str) -> Result<(), String> {
        check_config(ssid, pass)?;
        let s = Saved { ssid: ssid.to_string(), pass: pass.to_string() };
        std::fs::create_dir_all(config_dir()).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?;
        write_private(&config_dir().join("hotspot.json"), &json).map_err(|e| format!("couldn't save it: {e}"))
    }

    pub(super) fn check_config(ssid: &str, pass: &str) -> Result<(), String> {
        if ssid.trim().is_empty() || ssid.len() > 32 {
            return Err("The name must be 1 to 32 characters long.".into());
        }
        if ssid.chars().any(|c| c.is_control()) {
            return Err("The name can't contain line breaks or control characters.".into());
        }
        if pass.len() < 8 || pass.len() > 63 {
            return Err("The password must be 8 to 63 characters long.".into());
        }
        if !pass.chars().all(|c| (' '..='~').contains(&c)) {
            return Err("The password can only use plain letters, digits, spaces and symbols (no accents or emoji).".into());
        }
        Ok(())
    }

    /// Package names for what's missing (Debian/Ubuntu spelling).
    pub(super) fn packages(missing: &[&str]) -> String {
        missing.iter().map(|p| match *p { "ip" => "iproute2", "dnsmasq" => "dnsmasq-base", p => p }).collect::<Vec<_>>().join(" ")
    }

    // ---------- the action ----------

    pub fn run(a: Action) -> HotspotInfo {
        let s = saved();
        let mut info = HotspotInfo {
            state: "unknown".into(),
            ssid: s.ssid.clone(),
            passphrase: s.pass.clone(),
            managed_by: "syncaudio".into(),
            ..Default::default()
        };
        let wifi = out("iw", &["dev"]).and_then(|t| parse_iw_dev(&t));
        let missing: Vec<&str> = ["iw", "hostapd", "dnsmasq", "ip", "pkexec"].into_iter().filter(|p| crate::firewall::find(p).is_none()).collect();
        if wifi.is_none() && !running() {
            info.error = Some("no Wi-Fi card found".into());
            return info;
        }
        if !missing.is_empty() {
            info.error = Some(format!("it needs {} installed first (Ubuntu/Debian: sudo apt install {})", missing.join(", "), packages(&missing)));
            return info;
        }
        if !card_can_host() {
            info.error = Some("the Wi-Fi card can't run an access point".into());
            return info;
        }
        info.supported = true;
        let result = match a {
            Action::Status => Ok(()),
            // Leftovers (e.g. the card restarted and took the interface
            // with it) are cleaned up too.
            Action::Stop if !running() && !Path::new(DIR).join("hostapd.pid").exists() => Ok(()),
            Action::Stop => crate::firewall::elevated_with(&format!("{STOP}stop_all; rm -rf {DIR}"), &[]),
            Action::Restart if !running() => Ok(()),
            Action::Start | Action::Restart => match &wifi {
                Some(w) => start(&s, w, a == Action::Restart),
                None => Err(anyhow::anyhow!("no Wi-Fi card found")),
            },
        };
        if let Err(e) = result {
            info.error = Some(format!("{e:#}"));
        }
        info.state = if running() { "on" } else { "off" }.into();
        if info.state == "on" {
            info.clients = clients();
        } else if info.error.is_none() && stopped_on_its_own() {
            info.error = Some(
                "The hotspot stopped on its own: the Wi-Fi card probably restarted. Turn it on again; \
                 if it keeps happening, click Check hotspot."
                    .into(),
            );
        }
        info
    }

    /// Left behind by a running hotspot whose interface or hostapd vanished
    /// (a normal stop removes the pid files).
    fn stopped_on_its_own() -> bool {
        !running() && Path::new(DIR).join("hostapd.pid").exists()
    }

    fn alive(pidfile: &str, name: &str) -> bool {
        std::fs::read_to_string(Path::new(DIR).join(pidfile))
            .ok()
            .and_then(|p| std::fs::read_to_string(format!("/proc/{}/comm", p.trim())).ok())
            .is_some_and(|c| c.trim() == name)
    }

    /// Whether the card can stay on its Wi-Fi while hosting: a combination
    /// line allowing a client ("managed") and an AP at the same time.
    pub(super) fn concurrent(iw_phy: &str) -> bool {
        iw_phy.lines().any(|l| l.contains("managed") && l.contains("AP") && l.contains("#{"))
    }

    /// Firmware crashes of the Wi-Fi card in the last half hour, from the
    /// kernel log (None when the log can't be read).
    fn firmware_crashes() -> Option<(usize, String)> {
        let t = out("journalctl", &["-k", "-b", "--since", "-30min", "-o", "short", "--no-pager", "-q", "-g", "Microcode SW error|Firmware error|Hardware restart was requested"])?;
        let lines: Vec<&str> = t.lines().filter(|l| l.contains("Microcode SW error") || l.contains("Firmware error")).collect();
        let last = lines.last().and_then(|l| l.split_whitespace().nth(2)).unwrap_or("").to_string();
        Some((lines.len(), last))
    }

    /// Everything the hotspot depends on, in order, with what to do about
    /// each problem. Needs no root and changes nothing.
    pub fn check() -> Vec<Check> {
        let mut v = Vec::new();
        let phy = out("iw", &["phy"]).unwrap_or_default();
        let wifi = out("iw", &["dev"]).and_then(|t| parse_iw_dev(&t));
        match &wifi {
            Some(w) => v.push(Check::new("Wi-Fi card", "ok", format!("found ({})", w.name))),
            None => {
                v.push(Check::new("Wi-Fi card", "fail", "none found: the hotspot needs a Wi-Fi card (switched on, not blocked by airplane mode)"));
                return v;
            }
        }
        if !card_can_host() {
            v.push(Check::new("Hotspot support", "fail", "this Wi-Fi card can't run an access point"));
            return v;
        }
        v.push(if concurrent(&phy) {
            Check::new("Hotspot support", "ok", "the card can host while staying on your Wi-Fi")
        } else {
            Check::new("Hotspot support", "warn", "the card may not host while it's connected to Wi-Fi: if starting fails, disconnect from Wi-Fi (use a cable for internet)")
        });
        let missing: Vec<&str> = ["hostapd", "dnsmasq", "iw", "ip", "pkexec"].into_iter().filter(|p| crate::firewall::find(p).is_none()).collect();
        v.push(if missing.is_empty() {
            Check::new("Programs", "ok", "hostapd, dnsmasq, iw and pkexec are installed")
        } else {
            Check::new("Programs", "fail", format!("missing {}: install with  sudo apt install {}", missing.join(", "), packages(&missing)))
        });
        let w = wifi.as_ref().unwrap();
        v.push(match w.channel {
            Some((ch, mhz)) if mhz < 3000 => Check::new("Wi-Fi band", "ok", format!("your Wi-Fi is on 2.4 GHz channel {ch}; the hotspot shares it")),
            Some((ch, _)) => Check::new(
                "Wi-Fi band",
                "warn",
                format!("your Wi-Fi is on 5 GHz (channel {ch}); most cards only host on 2.4 GHz. If starting fails, connect to a 2.4 GHz network"),
            ),
            None => Check::new("Wi-Fi band", "ok", format!("not connected to Wi-Fi: the hotspot uses 2.4 GHz channel {}", IDLE_CHANNEL.0)),
        });

        let on = running();
        if on {
            let dhcp = alive("dnsmasq.pid", "dnsmasq");
            v.push(if dhcp {
                Check::new("Running", "ok", "the hotspot is on and hands out addresses")
            } else {
                Check::new("Running", "fail", "the hotspot is on, but its address service (dnsmasq) stopped: phones can't join. Turn the hotspot off and on")
            });
            let stations = clients();
            let leases = std::fs::read_to_string(Path::new(DIR).join("leases")).map(|t| t.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0);
            v.push(match stations {
                0 => Check::new("Phones", "ok", "none joined yet"),
                n if leases == 0 => Check::new("Phones", "warn", format!("{n} joined but none got an address yet: if it stays this way, the firewall may block DHCP (port 67)")),
                n => Check::new("Phones", "ok", format!("{n} joined")),
            });
            let ps = out("iw", &["dev", &w.name, "get", "power_save"]).unwrap_or_default();
            if ps.contains(": on") {
                v.push(Check::new("Power saving", "warn", format!("Wi-Fi power saving is on for {} (it came back after the Wi-Fi reconnected): phones may hear dropouts. Turn the hotspot off and on", w.name)));
            } else {
                v.push(Check::new("Power saving", "ok", "off while the hotspot runs"));
            }
        } else if stopped_on_its_own() {
            v.push(Check::new("Running", "fail", "it stopped on its own (its interface or hostapd vanished): the Wi-Fi card probably restarted. Turn it on again"));
        } else {
            v.push(Check::new("Running", "ok", "off"));
        }

        match firmware_crashes() {
            Some((0, _)) => v.push(Check::new("Card stability", "ok", "no Wi-Fi card crashes in the last 30 minutes")),
            Some((n, last)) => v.push(Check::new(
                "Card stability",
                "warn",
                format!(
                    "the Wi-Fi card's firmware crashed {n} time{} in the last 30 minutes (last at {last}); each crash drops your Wi-Fi and the hotspot. \
                     Updating linux-firmware may help",
                    if n == 1 { "" } else { "s" }
                ),
            )),
            None => {} // kernel log not readable: skip
        }
        v
    }

    /// The script stops a running hotspot first, so a restart is one prompt.
    fn start(s: &Saved, w: &Wifi, restart: bool) -> anyhow::Result<()> {
        if running() && !restart {
            return Ok(());
        }
        let (channel, mhz) = w.channel.unwrap_or(IDLE_CHANNEL);
        // The settings go through a private file, not the command line
        // (which every user can read), because they hold the password.
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(config_dir);
        let conf = dir.join("syncaudio-hostapd.conf");
        write_private(&conf, &hostapd_conf(&s.ssid, &s.pass, channel, mhz))?;
        let port = crate::firewall::port().to_string();
        let r = crate::firewall::elevated_with(&format!("{STOP}{START}"), &[&w.name, &conf.to_string_lossy(), &port]);
        let _ = std::fs::remove_file(&conf);
        r.map_err(|e| {
            if mhz >= 5000 {
                anyhow::anyhow!(
                    "This PC's Wi-Fi is on 5 GHz (channel {channel}), and the Wi-Fi card won't start a network there. \
                     Connect it to a 2.4 GHz network, or disconnect it from Wi-Fi, then try again. ({e})"
                )
            } else {
                e
            }
        })
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn run(_a: Action) -> HotspotInfo {
    HotspotInfo { state: "unknown".into(), error: Some("only on Windows".into()), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_running_hotspot() {
        let h = parse(br#"{"ok":true,"state":1,"ssid":"NOVA 1234","pass":"secret12","clients":2,"status":0,"error":""}"#);
        assert_eq!(
            h,
            HotspotInfo { supported: true, state: "on".into(), ssid: "NOVA 1234".into(), passphrase: "secret12".into(), clients: 2, error: None, managed_by: "windows".into() }
        );
    }

    #[test]
    fn explains_failures() {
        let h = parse(br#"{"ok":true,"state":2,"ssid":"x","pass":"y","clients":0,"status":5,"error":""}"#);
        assert_eq!(h.state, "off");
        assert!(h.error.unwrap().contains("Wi-Fi is off"));
        let h = parse(br#"{"ok":false,"error":"No network connection to share"}"#);
        assert!(!h.supported);
        assert_eq!(h.error.as_deref(), Some("No network connection to share"));
        let h = parse(b"garbage");
        assert!(h.error.unwrap().contains("unreadable"));
        assert_eq!(parse(br#"{"ok":true,"state":3}"#).state, "starting");
        // Start timed out: still supported, state known, reason shown.
        let h = parse(br#"{"ok":true,"state":2,"ssid":"x","error":"did not finish within 20 seconds"}"#);
        assert!(h.supported);
        assert_eq!(h.state, "off");
        assert!(h.error.unwrap().contains("20 seconds"));
    }

    #[test]
    fn script_runs_only_the_asked_action() {
        assert!(script(Action::Start).contains("switch ('start')"));
        assert!(script(Action::Start).contains("Wait(20000)"));
        assert!(script(Action::Stop).contains("switch ('stop')"));
        assert!(script(Action::Status).contains("switch ('status')"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_the_wifi_interface_and_channel() {
        let iw = "phy#0\n\tInterface sa-hotspot\n\t\tifindex 8\n\t\ttype AP\n\t\tchannel 4 (2427 MHz), width: 20 MHz, center1: 2427 MHz\n\
                  \tInterface wlo1\n\t\tifindex 3\n\t\ttype managed\n\t\tchannel 4 (2427 MHz), width: 20 MHz, center1: 2427 MHz\n";
        assert_eq!(linux::parse_iw_dev(iw), Some(linux::Wifi { name: "wlo1".into(), channel: Some((4, 2427)) }));
        // Not connected: no channel.
        let iw = "phy#0\n\tInterface wlp2s0\n\t\ttype managed\n\t\ttxpower 0.00 dBm\n";
        assert_eq!(linux::parse_iw_dev(iw), Some(linux::Wifi { name: "wlp2s0".into(), channel: None }));
        assert_eq!(linux::parse_iw_dev(""), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hostapd_settings() {
        let c = linux::hostapd_conf("SyncAudio-infy", "abcdefgh2345", 4, 2427);
        assert!(c.contains("interface=sa-hotspot\n") && c.contains("hw_mode=g\n") && c.contains("channel=4\n"), "{c}");
        assert!(!c.contains("dtim_period") && c.contains("\nauth_algs=1\n") && c.contains("wpa_passphrase=abcdefgh2345\n"), "{c}");
        assert!(linux::hostapd_conf("x", "y", 36, 5180).contains("hw_mode=a\n"));
        assert_eq!(linux::default_ssid("infy"), "SyncAudio-infy");
        assert_eq!(linux::default_ssid("my laptop!"), "SyncAudio-mylaptop");
        assert_eq!(linux::default_ssid(""), "SyncAudio");
        assert_eq!(linux::packages(&["hostapd", "dnsmasq"]), "hostapd dnsmasq-base");
        assert!(linux::check_config("SyncAudio", "music123").is_ok());
        assert!(linux::check_config("", "music123").is_err());
        assert!(linux::check_config("SyncAudio", "short").is_err());
        assert!(linux::check_config("SyncAudio", "pässwort1").is_err());
        assert!(linux::check_config("a\nb", "music123").is_err());
        assert!(linux::check_config(&"x".repeat(33), "music123").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_interface_combinations() {
        assert!(linux::concurrent("\t\t * #{ managed } <= 1, #{ AP, P2P-client, P2P-GO } <= 1, #{ P2P-device } <= 1,\n"));
        assert!(!linux::concurrent("\t\t * #{ managed } <= 2, #{ P2P-device } <= 1,\n\t\t * AP\n"));
    }

    /// Prints what this machine reports (no root needed, changes nothing).
    #[cfg(target_os = "linux")]
    #[test]
    fn reads_this_machines_hotspot() {
        println!("{:?}", run(Action::Status));
        for c in check() {
            println!("{:5} {}: {}", c.status, c.name, c.detail);
        }
    }
}
