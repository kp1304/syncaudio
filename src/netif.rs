//! The host's network connections (Wi-Fi, Ethernet, VPNs/tunnels…), so the
//! user can choose which ones other devices may reach SyncAudio on.

use serde::Serialize;
use std::collections::BTreeMap;
use std::net::Ipv4Addr;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Iface {
    /// The system's name for the connection, e.g. "Wi-Fi 2" on Windows or
    /// "wlo1" on Linux (used as the key).
    pub name: String,
    /// The adapter, e.g. "Intel(R) Wi-Fi 6E AX210".
    pub description: String,
    pub ip: Ipv4Addr,
    /// A physical adapter (Wi-Fi card, Ethernet port), as opposed to a
    /// virtual one (VPN, ZeroTier, WSL, Hyper-V…).
    pub hardware: bool,
    pub wireless: bool,
}

/// Is this connection switched on? Physical ones are on unless the user
/// turned them off; virtual ones are off unless the user turned them on.
pub fn enabled(i: &Iface, choices: &BTreeMap<String, bool>) -> bool {
    choices.get(&i.name).copied().unwrap_or(i.hardware)
}

/// Connected IPv4 networks, physical first. Loopback and self-assigned
/// (169.254.x.x, i.e. not really connected) addresses are left out.
pub fn list() -> Vec<Iface> {
    let mut v: Vec<Iface> = imp::list()
        .into_iter()
        .filter(|i| !i.ip.is_loopback() && !i.ip.is_link_local() && !i.ip.is_unspecified())
        .collect();
    v.sort_by(|a, b| b.hardware.cmp(&a.hardware).then(a.name.cmp(&b.name)).then(a.ip.cmp(&b.ip)));
    v
}

/// This device's name, as shown to other devices.
pub fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        // HOSTNAME is a shell variable, usually not passed to programs.
        .or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|s| s.trim().to_string()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Host".into())
}

#[cfg(windows)]
mod imp {
    use super::Iface;
    use std::net::Ipv4Addr;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GetIfEntry2, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    const IF_OPER_UP: i32 = 1;
    const IF_TYPE_WIFI: u32 = 71;

    unsafe fn wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }

    pub fn list() -> Vec<Iface> {
        let mut out = Vec::new();
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        // u64 storage keeps the structures aligned.
        let mut buf: Vec<u64> = Vec::new();
        unsafe {
            let mut tries = 0;
            loop {
                buf.resize((size as usize).div_ceil(8), 0);
                let r = GetAdaptersAddresses(
                    AF_INET as u32,
                    flags,
                    std::ptr::null(),
                    buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                    &mut size,
                );
                if r == 0 {
                    break;
                }
                tries += 1;
                if r != 111 /* ERROR_BUFFER_OVERFLOW */ || tries > 3 {
                    return out;
                }
            }
            let mut a = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !a.is_null() {
                let ad = &*a;
                if ad.OperStatus == IF_OPER_UP {
                    let mut row: MIB_IF_ROW2 = std::mem::zeroed();
                    row.InterfaceLuid = ad.Luid;
                    let hardware = GetIfEntry2(&mut row) == 0 && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
                    let name = wide(ad.FriendlyName);
                    let description = wide(ad.Description);
                    let mut u = ad.FirstUnicastAddress;
                    while !u.is_null() {
                        let sa = (*u).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let ip = Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes());
                            out.push(Iface {
                                name: name.clone(),
                                description: description.clone(),
                                ip,
                                hardware,
                                wireless: ad.IfType == IF_TYPE_WIFI,
                            });
                        }
                        u = (*u).Next;
                    }
                }
                a = ad.Next;
            }
        }
        out
    }
}

#[cfg(target_os = "linux")]
mod imp {
    //! Addresses from getifaddrs (via if-addrs); what kind of connection each
    //! one is from /sys/class/net/<name>.
    use super::Iface;
    use std::net::IpAddr;
    use std::path::Path;

    pub fn list() -> Vec<Iface> {
        let Ok(addrs) = if_addrs::get_if_addrs() else { return Vec::new() };
        addrs
            .into_iter()
            .filter_map(|a| {
                let IpAddr::V4(ip) = a.ip() else { return None };
                let sys = Path::new("/sys/class/net").join(&a.name);
                // Only a real adapter (PCI/USB card) has a "device" link.
                let hardware = sys.join("device").exists();
                let wireless = sys.join("wireless").exists() || sys.join("phy80211").exists();
                let description = describe(&a.name, &sys, hardware, wireless);
                Some(Iface { name: a.name, description, ip, hardware, wireless })
            })
            .collect()
    }

    /// A readable label, e.g. "Wi-Fi (iwlwifi)" or "ZeroTier".
    fn describe(name: &str, sys: &Path, hardware: bool, wireless: bool) -> String {
        if name == crate::hotspot::IFACE {
            return "SyncAudio hotspot".into();
        }
        if hardware {
            let kind = if wireless { "Wi-Fi" } else { "Ethernet" };
            return match std::fs::read_link(sys.join("device/driver")).ok().and_then(|d| d.file_name().map(|f| f.to_string_lossy().into_owned())) {
                Some(driver) => format!("{kind} ({driver})"),
                None => kind.to_string(),
            };
        }
        virtual_kind(name).to_string()
    }

    /// Guess what a virtual connection is from its usual name.
    pub fn virtual_kind(name: &str) -> &'static str {
        let starts = |p: &[&str]| p.iter().any(|x| name.starts_with(x));
        if starts(&["zt"]) {
            "ZeroTier"
        } else if starts(&["tailscale"]) {
            "Tailscale"
        } else if starts(&["wg", "tun", "tap", "ppp", "vpn", "proton", "nordlynx"]) {
            "VPN"
        } else if starts(&["docker", "br-", "veth", "virbr", "lxc", "lxd", "podman", "cni", "flannel"]) {
            "Containers / virtual machines"
        } else {
            "Virtual connection"
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    // TODO(macOS): enumerate with getifaddrs. Until then only the host
    // itself can reach SyncAudio.
    pub fn list() -> Vec<super::Iface> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(name: &str, hardware: bool) -> Iface {
        Iface { name: name.into(), description: String::new(), ip: Ipv4Addr::new(10, 0, 0, 1), hardware, wireless: false }
    }

    #[test]
    fn hardware_on_and_virtual_off_by_default() {
        let none = BTreeMap::new();
        assert!(enabled(&i("Wi-Fi", true), &none));
        assert!(!enabled(&i("ZeroTier", false), &none));
        let mut c = BTreeMap::new();
        c.insert("Wi-Fi".to_string(), false);
        c.insert("ZeroTier".to_string(), true);
        assert!(!enabled(&i("Wi-Fi", true), &c));
        assert!(enabled(&i("ZeroTier", false), &c));
    }

    #[test]
    fn lists_real_networks_only() {
        for n in list() {
            assert!(!n.ip.is_loopback() && !n.ip.is_link_local(), "{n:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn names_virtual_connections() {
        assert_eq!(imp::virtual_kind("ztnfaeulyi"), "ZeroTier");
        assert_eq!(imp::virtual_kind("wg0"), "VPN");
        assert_eq!(imp::virtual_kind("docker0"), "Containers / virtual machines");
        assert_eq!(imp::virtual_kind("weird0"), "Virtual connection");
    }
}
