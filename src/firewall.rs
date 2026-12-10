//! Windows Firewall: is SyncAudio allowed in on each network, and a one-click
//! fix that asks Windows for administrator approval to add the rule.
//!
//! Reading needs no admin rights. The fix only ever touches inbound rules for
//! this program, and only allows *private* networks (home/work Wi-Fi, trusted
//! VPNs); networks Windows calls "Public" stay blocked.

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
    /// Firewall switched on, per profile bit.
    pub on: BTreeMap<u32, bool>,
    pub rules: Vec<Rule>,
    /// Category of each connection, by connection name.
    pub categories: BTreeMap<String, Category>,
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
        Ok(FwState { on, rules: raw.rules, categories })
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

#[cfg(not(windows))]
pub fn check() -> anyhow::Result<FwState> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(not(windows))]
pub fn allow(_extra: &[(String, std::net::Ipv4Addr)]) -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(not(windows))]
pub fn allow_program(_path: &std::path::Path) -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(not(windows))]
pub fn remove_all() -> anyhow::Result<()> {
    anyhow::bail!("not supported on this system yet")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(rules: Vec<Rule>) -> FwState {
        FwState { on: [(1, true), (2, true), (4, true)].into(), rules, categories: BTreeMap::new() }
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
