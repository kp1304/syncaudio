//! The host's firewall: is SyncAudio allowed in on each network, and a
//! one-click fix that asks for administrator approval to add the rule.
//!
//! Windows: Windows Firewall. Reading needs no admin rights. The fix only ever
//! touches inbound rules for this program, and only allows *private* networks
//! (home/work Wi-Fi, trusted VPNs); networks Windows calls "Public" stay
//! blocked unless the user switched them on.
//!
//! Linux: firewalld or ufw (see `imp` below). Linux firewalls filter by port,
//! not by program, so the rule allows incoming TCP on SyncAudio's port.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Windows network categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Public,
    Private,
    Domain,
}

impl Category {
    fn profile_bit(self) -> u32 {
        match self {
            Category::Domain => 1,
            Category::Private => 2,
            Category::Public => 4,
        }
    }
}

/// Which firewall the host runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Windows,
    Firewalld,
    Ufw,
    /// No firewall found: nothing blocks the port.
    None,
    /// A firewall SyncAudio can't read or change (plain nftables/iptables...).
    Other,
}

/// One inbound rule that names this program.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Rule {
    /// true = allow, false = block.
    pub allow: bool,
    /// Bitmask: 1 domain, 2 private, 4 public.
    pub profiles: u32,
    pub enabled: bool,
    /// 6 = TCP, 256 = any.
    pub protocol: u32,
    /// Local addresses the rule covers: "*" or a comma list such as
    /// "192.168.1.5/255.255.255.255".
    #[serde(default = "any_addr")]
    pub local: String,
}

fn any_addr() -> String {
    "*".into()
}

impl Rule {
    fn covers_ip(&self, ip: Option<std::net::Ipv4Addr>) -> bool {
        if self.local == "*" || self.local.is_empty() {
            return true;
        }
        let Some(ip) = ip else { return false };
        self.local.split(',').any(|a| a.split('/').next().and_then(|x| x.trim().parse().ok()) == Some(ip))
    }
}

#[derive(Clone, Debug, Default)]
pub struct FwState {
    pub kind: Kind,
    /// Windows: firewall switched on, per profile bit.
    pub on: BTreeMap<u32, bool>,
    /// Windows: inbound rules for this program.
    pub rules: Vec<Rule>,
    /// Windows: category of each connection, by connection name.
    pub categories: BTreeMap<String, Category>,
    /// Linux: are other devices let in, by interface name (None = can't tell)...
    pub open: BTreeMap<String, Option<bool>>,
    /// ...and on interfaces not listed there.
    pub default_open: Option<bool>,
    /// Linux (firewalld): the zone of each interface, and the default zone
    /// used for interfaces without one.
    pub zones: BTreeMap<String, String>,
    pub default_zone: Option<String>,
    /// Linux: how many rules SyncAudio added (None = can't tell).
    pub ours: Option<usize>,
}

impl FwState {
    /// The category Windows uses for a connection. Connections it hasn't
    /// categorised (e.g. this PC's own Mobile hotspot) get the Public rules.
    pub fn category(&self, name: &str) -> Category {
        self.categories.get(name).copied().unwrap_or(Category::Public)
    }

    /// Can other devices on a network of this category reach SyncAudio?
    /// `ip` is the host's address on that network (rules can be limited to one
    /// address).
    pub fn allows(&self, cat: Category, ip: Option<std::net::Ipv4Addr>) -> bool {
        let bit = cat.profile_bit();
        if !self.on.get(&bit).copied().unwrap_or(true) {
            return true; // firewall off for this kind of network
        }
        let covers = |r: &&Rule| {
            r.enabled && r.profiles & bit != 0 && (r.protocol == 6 || r.protocol == 256) && r.covers_ip(ip)
        };
        // A block rule always wins over an allow rule.
        !self.rules.iter().filter(covers).any(|r| !r.allow) && self.rules.iter().filter(covers).any(|r| r.allow)
    }

    /// Can other devices reach SyncAudio on this connection (host address
    /// `ip`)? None = can't tell.
    pub fn open_on(&self, name: &str, ip: std::net::Ipv4Addr) -> Option<bool> {
        match self.kind {
            Kind::Windows => Some(self.allows(self.category(name), Some(ip))),
            _ => self.open.get(name).copied().unwrap_or(self.default_open),
        }
    }

    /// Windows' category for a connection (Windows only).
    pub fn category_of(&self, name: &str) -> Option<Category> {
        (self.kind == Kind::Windows).then(|| self.category(name))
    }

    /// The firewalld zone a connection is in.
    pub fn zone(&self, name: &str) -> Option<String> {
        self.zones.get(name).or(self.default_zone.as_ref()).cloned()
    }

    /// How many firewall rules SyncAudio has (None = can't tell).
    pub fn our_rules(&self) -> Option<usize> {
        match self.kind {
            Kind::Windows => Some(self.rules.len()),
            _ => self.ours,
        }
    }
}

#[cfg(windows)]
pub use imp::{allow, allow_program, check, remove_all};

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::process::CommandExt;

    const NO_WINDOW: u32 = 0x0800_0000;

    #[derive(Deserialize)]
    struct Raw {
        on: Vec<bool>, // domain, private, public
        rules: Vec<Rule>,
        cats: BTreeMap<String, i32>,
    }

    /// Read the firewall's current state (takes about a second).
    pub fn check() -> anyhow::Result<FwState> {
        let exe = std::env::current_exe()?.to_string_lossy().replace('\'', "''");
        let script = format!(
            r#"$ErrorActionPreference='Stop'
$fw = New-Object -ComObject HNetCfg.FwPolicy2
$exe = '{exe}'
$rules = @($fw.Rules | Where-Object {{ $_.Direction -eq 1 -and $_.ApplicationName -and ([Environment]::ExpandEnvironmentVariables($_.ApplicationName) -ieq $exe) }} |
  ForEach-Object {{ @{{ allow = ($_.Action -eq 1); profiles = [uint32]($_.Profiles -band 0x7fffffff); enabled = [bool]$_.Enabled; protocol = [uint32]$_.Protocol; local = [string]$_.LocalAddresses }} }})
$cats = @{{}}
Get-NetConnectionProfile | ForEach-Object {{ $cats[$_.InterfaceAlias] = [int]$_.NetworkCategory }}
@{{ on = @($fw.FirewallEnabled(1), $fw.FirewallEnabled(2), $fw.FirewallEnabled(4)); rules = $rules; cats = $cats }} | ConvertTo-Json -Compress -Depth 4"#
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(NO_WINDOW)
            .output()?;
        if !out.status.success() {
            anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let raw: Raw = serde_json::from_slice(&out.stdout)?;
        let mut on = BTreeMap::new();
        for (bit, v) in [1u32, 2, 4].into_iter().zip(raw.on) {
            on.insert(bit, v);
        }
        let categories = raw
            .cats
            .into_iter()
            .map(|(k, v)| (k, match v { 1 => Category::Private, 2 => Category::Domain, _ => Category::Public }))
            .collect();
        Ok(FwState { kind: Kind::Windows, on, rules: raw.rules, categories, ..Default::default() })
    }

    fn exe() -> anyhow::Result<String> {
        let exe = std::env::current_exe()?.to_string_lossy().to_string();
        if exe.contains('"') || exe.contains('%') {
            anyhow::bail!("unexpected program path");
        }
        Ok(exe)
    }

    /// Replace this program's inbound rules with one that allows private
    /// networks, plus one per extra network (Windows "Public" ones the user
    /// switched on), limited to the host's address on that network.
    /// Shows the Windows administrator prompt; Err if declined.
    pub fn allow(extra: &[(String, std::net::Ipv4Addr)]) -> anyhow::Result<()> {
        let exe = exe()?;
        // Old rules first (including "blocked" ones left by a dismissed
        // Windows popup), so only ours remain afterwards.
        let mut cmd = format!(
            "/c netsh advfirewall firewall delete rule name=all dir=in program=\"{exe}\" >nul & \
             netsh advfirewall firewall add rule name=\"SyncAudio\" dir=in action=allow program=\"{exe}\" profile=private protocol=tcp enable=yes"
        );
        for (name, ip) in extra {
            cmd += &format!(
                " && netsh advfirewall firewall add rule name=\"SyncAudio ({})\" dir=in action=allow program=\"{exe}\" profile=domain,public localip={ip} protocol=tcp enable=yes",
                safe_name(name)
            );
        }
        elevated(&cmd)
    }

    /// The installer: allow the installed copy at `path` on private networks
    /// (one administrator prompt).
    pub fn allow_program(path: &std::path::Path) -> anyhow::Result<()> {
        let exe = path.to_string_lossy().to_string();
        if exe.contains('"') || exe.contains('%') {
            anyhow::bail!("unexpected program path");
        }
        elevated(&format!(
            "/c netsh advfirewall firewall delete rule name=all dir=in program=\"{exe}\" >nul &              netsh advfirewall firewall add rule name=\"SyncAudio\" dir=in action=allow program=\"{exe}\" profile=private protocol=tcp enable=yes"
        ))
    }

    /// Delete every inbound rule for this program (what an uninstaller does).
    pub fn remove_all() -> anyhow::Result<()> {
        let exe = exe()?;
        elevated(&format!("/c netsh advfirewall firewall delete rule name=all dir=in program=\"{exe}\""))
    }

    /// Rule names go into a command line: keep only harmless characters.
    pub(super) fn safe_name(n: &str) -> String {
        n.chars().filter(|c| c.is_alphanumeric() || " -_.#[]()".contains(*c)).take(60).collect()
    }

    /// Run cmd.exe with these parameters through the administrator prompt.
    fn elevated(params: &str) -> anyhow::Result<()> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
        use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (verb, file, params) = (w("runas"), w("cmd.exe"), w(params));
        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = params.as_ptr();
            info.nShow = SW_HIDE;
            if ShellExecuteExW(&mut info) == 0 {
                let e = GetLastError();
                if e == 1223 {
                    anyhow::bail!("the Windows prompt was declined");
                }
                anyhow::bail!("couldn't ask Windows for permission (error {e})");
            }
            if info.hProcess.is_null() {
                anyhow::bail!("Windows didn't run the change");
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 1u32;
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
            if code != 0 {
                anyhow::bail!("Windows couldn't change the firewall (code {code})");
            }
        }
        Ok(())
    }
}

/// The port SyncAudio listens on (Linux rules name the port, not the program).
static PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(8787);

pub fn set_port(port: u16) {
    PORT.store(port, std::sync::atomic::Ordering::Relaxed);
}

#[allow(dead_code)]
pub fn port() -> u16 {
    PORT.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(target_os = "linux")]
pub use imp::{allow, check, elevated_with, find, remove_all};

/// Linux: firewalld (Fedora, openSUSE, RHEL) or ufw (Ubuntu, Mint).
///
/// Changes go through `pkexec`, the desktop's password prompt. Reading needs
/// no rights with firewalld; ufw keeps its rules root-only, so with ufw on
/// the answer is often "can't tell" (see `ufw_check`).
#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// firewalld service name, and the comment on ufw rules.
    const NAME: &str = "syncaudio";
    const UFW_COMMENT: &str = "SyncAudio";
    /// We added the ufw rule during this run (its rules can't be read back).
    static UFW_ADDED: AtomicBool = AtomicBool::new(false);

    /// A system program by absolute path: /usr/sbin is often not in a normal
    /// user's PATH (Debian), and pkexec wants absolute paths anyway.
    pub fn find(prog: &str) -> Option<PathBuf> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .chain(["/usr/sbin", "/sbin", "/usr/bin", "/bin"].map(PathBuf::from))
            .map(|d| d.join(prog))
            .find(|p| p.is_file())
    }

    /// stdout of a command that succeeded.
    fn out(prog: &Path, args: &[&str]) -> Option<String> {
        let o = Command::new(prog).args(args).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    }

    fn firewalld() -> Option<PathBuf> {
        let cmd = find("firewall-cmd")?;
        (out(&cmd, &["--state"])?.trim() == "running").then_some(cmd)
    }

    fn ufw() -> Option<PathBuf> {
        let on = std::fs::read_to_string("/etc/ufw/ufw.conf").ok()?.lines().any(|l| l.trim() == "ENABLED=yes");
        if on { find("ufw") } else { None }
    }

    pub fn check() -> anyhow::Result<FwState> {
        if let Some(cmd) = firewalld() {
            return firewalld_check(&cmd);
        }
        if ufw().is_some() {
            let rules = std::fs::read_to_string("/etc/ufw/user.rules").ok();
            let policy = std::fs::read_to_string("/etc/default/ufw").unwrap_or_default();
            return Ok(ufw_check(&policy, rules.as_deref(), port(), UFW_ADDED.load(Ordering::Relaxed)));
        }
        // Something else that filters (rules SyncAudio can't read without
        // root), or nothing at all, which is common on Debian and Arch.
        let systemctl = find("systemctl");
        let other = ["nftables", "iptables", "netfilter-persistent", "shorewall", "csf"].iter().any(|u| {
            systemctl.as_deref().is_some_and(|s| Command::new(s).args(["is-active", "--quiet", u]).status().is_ok_and(|st| st.success()))
        });
        Ok(if other {
            FwState { kind: Kind::Other, ..Default::default() }
        } else {
            FwState { kind: Kind::None, default_open: Some(true), ours: Some(0), ..Default::default() }
        })
    }

    // ---------- firewalld ----------

    #[derive(Debug, Default, PartialEq)]
    pub(super) struct Zone {
        pub name: String,
        pub target: String,
        pub interfaces: Vec<String>,
        pub services: Vec<String>,
        pub ports: Vec<String>,
    }

    /// Parse `firewall-cmd --list-all-zones`: a header line per zone
    /// ("public (default, active)"), then indented "key: values" lines.
    pub(super) fn parse_zones(text: &str) -> Vec<Zone> {
        let mut zones: Vec<Zone> = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(char::is_whitespace) {
                let name = line.split_whitespace().next().unwrap_or_default();
                zones.push(Zone { name: name.into(), ..Default::default() });
                continue;
            }
            let (Some(z), Some((k, v))) = (zones.last_mut(), line.trim().split_once(':')) else { continue };
            let words = || v.split_whitespace().map(String::from).collect::<Vec<_>>();
            match k {
                "target" => z.target = v.trim().into(),
                "interfaces" => z.interfaces = words(),
                "services" => z.services = words(),
                "ports" => z.ports = words(),
                _ => {}
            }
        }
        zones
    }

    /// Does a list like "8787/tcp 1025-65535/tcp 53/udp" cover TCP `port`?
    pub(super) fn ports_cover(ports: &[String], port: u16) -> bool {
        ports.iter().any(|p| {
            let Some((range, proto)) = p.split_once('/') else { return false };
            let (lo, hi) = range.split_once('-').unwrap_or((range, range));
            proto == "tcp" && matches!((lo.parse::<u16>(), hi.parse::<u16>()), (Ok(lo), Ok(hi)) if lo <= port && port <= hi)
        })
    }

    /// Zone verdicts. `ours` = the ports of the syncaudio service, if it exists.
    pub(super) fn zones_state(zones: &[Zone], default_zone: Option<String>, ours: &[String], port: u16) -> FwState {
        let lets_in = |z: &Zone| {
            z.target == "ACCEPT"
                || ports_cover(&z.ports, port)
                || (z.services.iter().any(|s| s == NAME) && ports_cover(ours, port))
        };
        let mut st = FwState { kind: Kind::Firewalld, ..Default::default() };
        for z in zones {
            for i in &z.interfaces {
                st.open.insert(i.clone(), Some(lets_in(z)));
                st.zones.insert(i.clone(), z.name.clone());
            }
        }
        st.default_open = default_zone.as_ref().and_then(|d| zones.iter().find(|z| &z.name == d)).map(lets_in);
        st.default_zone = default_zone;
        st.ours = Some(zones.iter().filter(|z| z.services.iter().any(|s| s == NAME)).count());
        st
    }

    fn firewalld_check(cmd: &Path) -> anyhow::Result<FwState> {
        let all = out(cmd, &["--list-all-zones"]).ok_or_else(|| anyhow::anyhow!("firewall-cmd --list-all-zones failed"))?;
        let default = out(cmd, &["--get-default-zone"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let ours = out(cmd, &["--info-service", NAME])
            .and_then(|s| s.lines().find_map(|l| l.trim().strip_prefix("ports:").map(|p| p.split_whitespace().map(String::from).collect::<Vec<_>>())))
            .unwrap_or_default();
        Ok(zones_state(&parse_zones(&all), default, &ours, port()))
    }

    /// Zone names go into a shell script: only plain ones.
    fn safe_zone(z: &str) -> bool {
        !z.is_empty() && z.len() <= 64 && z.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }

    // ---------- ufw ----------

    /// One `### tuple ###` line of /etc/ufw/user.rules:
    /// "allow tcp 8787 0.0.0.0/0 any 0.0.0.0/0 in[_IFACE] [comment=HEX]".
    fn tuple(line: &str) -> Option<(&str, &str, &str, Option<&str>, bool)> {
        let f: Vec<&str> = line.strip_prefix("### tuple ###")?.split_whitespace().collect();
        let (action, proto, dport, dir) = (*f.first()?, *f.get(1)?, *f.get(2)?, *f.get(6)?);
        let iface = match dir.strip_prefix("in") {
            Some("") => None,
            Some(i) => Some(i.strip_prefix('_')?),
            None => return None, // outgoing rule
        };
        let ours = f.iter().any(|w| w.strip_prefix("comment=").is_some_and(|c| c == hex(UFW_COMMENT) || c == UFW_COMMENT));
        Some((action, proto, dport, iface, ours))
    }

    fn hex(s: &str) -> String {
        s.bytes().map(|b| format!("{b:02x}")).collect()
    }

    /// "8787", "8000:9000", "80,443,8787", "any"
    fn dport_covers(d: &str, port: u16) -> bool {
        d == "any"
            || d.split(',').any(|p| {
                let (lo, hi) = p.split_once(':').unwrap_or((p, p));
                matches!((lo.parse::<u16>(), hi.parse::<u16>()), (Ok(lo), Ok(hi)) if lo <= port && port <= hi)
            })
    }

    /// `policy` = /etc/default/ufw; `rules` = /etc/ufw/user.rules if readable
    /// (normally root-only). ufw uses the first rule that matches.
    pub(super) fn ufw_check(policy: &str, rules: Option<&str>, port: u16, added: bool) -> FwState {
        let accept = policy.lines().any(|l| l.trim().trim_start_matches("DEFAULT_INPUT_POLICY=").trim_matches('"') == "ACCEPT"
            && l.trim().starts_with("DEFAULT_INPUT_POLICY="));
        let mut st = FwState { kind: Kind::Ufw, ..Default::default() };
        let Some(rules) = rules else {
            // Can't see the rules: only "policy lets everything in" or "we
            // just added the rule ourselves" are certain.
            st.default_open = (accept || added).then_some(true);
            st.ours = added.then_some(1);
            return st;
        };
        let tuples: Vec<_> = rules.lines().filter_map(tuple).collect();
        let matching = |iface: Option<&str>| {
            tuples
                .iter()
                .filter(|t| (t.1 == "tcp" || t.1 == "any") && dport_covers(t.2, port) && (t.3.is_none() || t.3 == iface))
                .map(|t| t.0 == "allow" || t.0 == "limit")
                .next()
                .unwrap_or(accept)
        };
        st.default_open = Some(matching(None));
        for i in tuples.iter().filter_map(|t| t.3) {
            st.open.insert(i.to_string(), Some(matching(Some(i))));
        }
        st.ours = Some(tuples.iter().filter(|t| t.4).count());
        st
    }

    /// ufw: delete SyncAudio's rules (by their comment, highest number
    /// first so the numbers stay valid).
    fn ufw_delete_script(ufw: &str) -> String {
        format!(
            "for n in $({ufw} status numbered | sed -n 's/^\\[ *\\([0-9]*\\)\\].*# {UFW_COMMENT}$/\\1/p' | sort -rn); do {ufw} --force delete $n >/dev/null || exit 1; done"
        )
    }

    // ---------- changes ----------

    /// Let other devices in on the switched-on networks in `on` (interface
    /// name, host address). firewalld: add the syncaudio service (TCP on our
    /// port) to those networks' zones. ufw: one rule for the port (the port
    /// only answers on switched-on networks anyway, see serve.rs).
    pub fn allow(on: &[(String, std::net::Ipv4Addr)]) -> anyhow::Result<()> {
        let p = port();
        if let Some(cmd) = firewalld() {
            let st = firewalld_check(&cmd)?;
            let mut zones: Vec<String> = on.iter().filter_map(|(n, _)| st.zone(n)).collect();
            if zones.is_empty() {
                zones.extend(st.default_zone.clone());
            }
            zones.sort();
            zones.dedup();
            if zones.is_empty() || !zones.iter().all(|z| safe_zone(z)) {
                anyhow::bail!("couldn't tell which firewalld zone to change");
            }
            let fc = cmd.display();
            let zs = zones.join(" ");
            // New service or changed port: reload so the running firewall
            // knows it. Otherwise add it to the running zones directly (a
            // reload drops other programs' temporary rules).
            let script = format!(
                "set -e; fc={fc}; reload=0
if ! $fc --permanent --info-service={NAME} >/dev/null 2>&1; then
  $fc --permanent --new-service={NAME} >/dev/null
  $fc --permanent --service={NAME} --set-short=SyncAudio >/dev/null
  $fc --permanent --service={NAME} --set-description='SyncAudio: play the sound of this computer on other devices' >/dev/null
  reload=1
fi
if [ \"$($fc --permanent --service={NAME} --get-ports)\" != \"{p}/tcp\" ]; then
  for x in $($fc --permanent --service={NAME} --get-ports); do $fc --permanent --service={NAME} --remove-port=$x >/dev/null; done
  $fc --permanent --service={NAME} --add-port={p}/tcp >/dev/null
  reload=1
fi
for z in {zs}; do $fc --permanent --zone=$z --add-service={NAME} >/dev/null 2>&1; done
if [ $reload = 1 ]; then $fc --reload >/dev/null; else for z in {zs}; do $fc --zone=$z --add-service={NAME} >/dev/null 2>&1; done; fi"
            );
            return elevated(&script);
        }
        if let Some(ufw) = ufw() {
            let u = ufw.display().to_string();
            let script = format!(
                "set -e; {}; {u} allow proto tcp to any port {p} comment {UFW_COMMENT} >/dev/null",
                ufw_delete_script(&u)
            );
            elevated(&script)?;
            UFW_ADDED.store(true, Ordering::Relaxed);
            return Ok(());
        }
        anyhow::bail!("this firewall can't be changed from SyncAudio: allow incoming TCP port {p} in its settings")
    }

    /// Remove everything SyncAudio added.
    pub fn remove_all() -> anyhow::Result<()> {
        if let Some(cmd) = firewalld() {
            let fc = cmd.display();
            return elevated(&format!(
                "fc={fc}
for z in $($fc --permanent --get-zones); do
  if $fc --permanent --zone=$z --query-service={NAME} >/dev/null 2>&1; then
    $fc --permanent --zone=$z --remove-service={NAME} >/dev/null
    $fc --zone=$z --remove-service={NAME} >/dev/null 2>&1
  fi
done
$fc --permanent --info-service={NAME} >/dev/null 2>&1 && $fc --permanent --delete-service={NAME} >/dev/null
exit 0"
            ));
        }
        if let Some(ufw) = ufw() {
            elevated(&ufw_delete_script(&ufw.display().to_string()))?;
            UFW_ADDED.store(false, Ordering::Relaxed);
            return Ok(());
        }
        Ok(())
    }

    /// Run a shell script as root through the desktop's password prompt.
    fn elevated(script: &str) -> anyhow::Result<()> {
        elevated_with(script, &[]).map_err(|e| anyhow::anyhow!("the firewall change failed: {e}"))
    }

    /// Run a shell script as root after the desktop's password prompt
    /// (polkit). `args` become $1, $2…: unlike the script they may vary,
    /// and they show in the process list, so nothing secret goes there.
    /// On failure: the script's own error output, or why it didn't run.
    pub fn elevated_with(script: &str, args: &[&str]) -> anyhow::Result<()> {
        let pkexec = find("pkexec").ok_or_else(|| anyhow::anyhow!("pkexec (polkit) isn't installed, so SyncAudio can't ask for your password"))?;
        let o = Command::new(pkexec).args(["/bin/sh", "-c", script, "syncaudio"]).args(args).output()?;
        match o.status.code() {
            Some(0) => Ok(()),
            Some(126) => anyhow::bail!("the password prompt was dismissed"),
            Some(127) => anyhow::bail!("not authorised, or no password prompt could be shown (is a desktop session running?)"),
            c => {
                let err = String::from_utf8_lossy(&o.stderr);
                let err = err.trim();
                anyhow::bail!("{}", if err.is_empty() { format!("exit code {}", c.unwrap_or(-1)) } else { err.to_string() })
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn check() -> anyhow::Result<FwState> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn allow(_on: &[(String, std::net::Ipv4Addr)]) -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn allow_program(_path: &std::path::Path) -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn remove_all() -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(rules: Vec<Rule>) -> FwState {
        FwState { on: [(1, true), (2, true), (4, true)].into(), rules, ..Default::default() }
    }
    fn rule(allow: bool, profiles: u32) -> Rule {
        Rule { allow, profiles, enabled: true, protocol: 6, local: "*".into() }
    }

    #[test]
    fn no_rule_means_blocked() {
        assert!(!st(vec![]).allows(Category::Private, None));
    }

    #[test]
    fn private_rule_leaves_public_blocked() {
        let s = st(vec![rule(true, 2)]);
        assert!(s.allows(Category::Private, None));
        assert!(!s.allows(Category::Public, None));
    }

    #[test]
    fn block_rule_wins_and_disabled_rules_dont_count() {
        assert!(!st(vec![rule(true, 7), rule(false, 2)]).allows(Category::Private, None));
        let mut off = rule(true, 2);
        off.enabled = false;
        assert!(!st(vec![off]).allows(Category::Private, None));
        let mut udp = rule(true, 2);
        udp.protocol = 17;
        assert!(!st(vec![udp]).allows(Category::Private, None));
    }

    #[test]
    fn firewall_off_allows_everything() {
        let mut s = st(vec![]);
        s.on.insert(4, false);
        assert!(s.allows(Category::Public, None));
        assert!(!s.allows(Category::Private, None));
    }

    #[test]
    fn address_limited_rule_only_covers_that_address() {
        let ip: std::net::Ipv4Addr = "192.168.191.59".parse().unwrap();
        let mut r = rule(true, 5);
        r.local = "192.168.191.59/255.255.255.255".into();
        let s = st(vec![r]);
        assert!(s.allows(Category::Public, Some(ip)));
        assert!(!s.allows(Category::Public, Some("10.0.0.1".parse().unwrap())));
        assert!(!s.allows(Category::Public, None));
    }

    #[test]
    fn uncategorised_connections_get_public_rules() {
        let mut s = st(vec![rule(true, 2)]);
        s.categories.insert("Wi-Fi".into(), Category::Private);
        assert_eq!(s.category("Wi-Fi"), Category::Private);
        // e.g. this PC's own Mobile hotspot adapter
        assert_eq!(s.category("Local Area Connection* 12"), Category::Public);
        assert!(!s.allows(s.category("Local Area Connection* 12"), None));
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use super::super::imp::*;
        use super::super::Kind;

        const ZONES: &str = "FedoraWorkstation (default, active)
  target: default
  icmp-block-inversion: no
  interfaces: wlp2s0
  sources: 
  services: dhcpv6-client mdns samba-client ssh
  ports: 1025-65535/udp 1025-65535/tcp
  protocols: 

public (active)
  target: default
  interfaces: enp3s0
  services: dhcpv6-client ssh syncaudio
  ports: 

trusted
  target: ACCEPT
  interfaces: tun0
  services: 
  ports: 
";

        #[test]
        fn reads_this_machines_firewall() {
            let st = super::super::check().expect("readable without root");
            println!("{:?} default_open={:?} ours={:?}", st.kind, st.default_open, st.ours);
        }

        #[test]
        fn parses_firewalld_zones() {
            let z = parse_zones(ZONES);
            assert_eq!(z.len(), 3);
            assert_eq!(z[0].name, "FedoraWorkstation");
            assert_eq!(z[0].interfaces, ["wlp2s0"]);
            assert_eq!(z[1].services, ["dhcpv6-client", "ssh", "syncaudio"]);
            assert!(z[1].ports.is_empty());
            assert_eq!(z[2].target, "ACCEPT");
        }

        #[test]
        fn firewalld_verdicts_per_zone() {
            let z = parse_zones(ZONES);
            let ip = "10.0.0.2".parse().unwrap();
            // syncaudio service exists with our port: public zone lets us in.
            let st = zones_state(&z, Some("FedoraWorkstation".into()), &["8787/tcp".into()], 8787);
            assert_eq!(st.kind, Kind::Firewalld);
            assert_eq!(st.open_on("wlp2s0", ip), Some(true)); // 1025-65535/tcp
            assert_eq!(st.open_on("enp3s0", ip), Some(true));
            assert_eq!(st.open_on("tun0", ip), Some(true)); // target ACCEPT
            assert_eq!(st.open_on("wlan9", ip), Some(true)); // default zone
            assert_eq!(st.zone("wlan9").as_deref(), Some("FedoraWorkstation"));
            assert_eq!(st.our_rules(), Some(1));
            // Service on another port: public blocks.
            let st = zones_state(&z, Some("public".into()), &["9000/tcp".into()], 8787);
            assert_eq!(st.open_on("enp3s0", ip), Some(false));
            assert_eq!(st.open_on("wlan9", ip), Some(false));
            // Low port outside the workstation range.
            let st = zones_state(&z, None, &[], 80);
            assert_eq!(st.open_on("wlp2s0", ip), Some(false));
            assert_eq!(st.open_on("wlan9", ip), None);
        }

        #[test]
        fn port_ranges() {
            let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            assert!(ports_cover(&p(&["8787/tcp"]), 8787));
            assert!(!ports_cover(&p(&["8787/udp"]), 8787));
            assert!(ports_cover(&p(&["53/udp", "8000-9000/tcp"]), 8787));
            assert!(!ports_cover(&p(&["8788-9000/tcp"]), 8787));
        }

        const DROP: &str = "IPV6=yes\nDEFAULT_INPUT_POLICY=\"DROP\"\n";

        #[test]
        fn ufw_unreadable_rules_are_unknown() {
            let ip = "10.0.0.2".parse().unwrap();
            let st = ufw_check(DROP, None, 8787, false);
            assert_eq!(st.kind, Kind::Ufw);
            assert_eq!(st.open_on("wlp2s0", ip), None);
            assert_eq!(st.our_rules(), None);
            // After adding the rule ourselves we know.
            assert_eq!(ufw_check(DROP, None, 8787, true).open_on("wlp2s0", ip), Some(true));
            // Policy ACCEPT lets everything in.
            let accept = "DEFAULT_INPUT_POLICY=\"ACCEPT\"\n";
            assert_eq!(ufw_check(accept, None, 8787, false).open_on("wlp2s0", ip), Some(true));
        }

        #[test]
        fn ufw_readable_rules() {
            let ip = "10.0.0.2".parse().unwrap();
            let rules = "*filter
### RULES ###

### tuple ### allow tcp 22 0.0.0.0/0 any 0.0.0.0/0 in
-A ufw-user-input -p tcp --dport 22 -j ACCEPT

### tuple ### deny tcp 8787 0.0.0.0/0 any 0.0.0.0/0 in_wlp2s0
### tuple ### allow tcp 8787 0.0.0.0/0 any 0.0.0.0/0 in comment=53796e63417564696f
### tuple ### allow tcp 8787 ::/0 any ::/0 in comment=53796e63417564696f
### END RULES ###";
            let st = ufw_check(DROP, Some(rules), 8787, false);
            assert_eq!(st.open_on("enp3s0", ip), Some(true));
            assert_eq!(st.open_on("wlp2s0", ip), Some(false)); // deny comes first there
            assert_eq!(st.our_rules(), Some(2));
            assert_eq!(ufw_check(DROP, Some(rules), 9000, false).open_on("enp3s0", ip), Some(false));
            let range = "### tuple ### allow any 8000:9000 0.0.0.0/0 any 0.0.0.0/0 in";
            assert_eq!(ufw_check(DROP, Some(range), 8787, false).open_on("enp3s0", ip), Some(true));
        }
    }

    #[cfg(windows)]
    #[test]
    fn rule_names_are_command_safe() {
        assert_eq!(imp::safe_name("ZeroTier One [ab12] & del *"), "ZeroTier One [ab12]  del ");
    }

    #[cfg(windows)]
    #[test]
    fn reads_the_real_firewall() {
        let s = check().expect("firewall readable without admin");
        assert_eq!(s.on.len(), 3);
    }
}
