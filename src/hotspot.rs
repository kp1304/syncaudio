//! Windows Mobile Hotspot: lets the host turn this PC into a Wi-Fi network
//! that phones join directly (no router needed). Driven through Windows'
//! own tethering API (via PowerShell, like the firewall module), so the
//! name and password are the ones set in Windows Settings → Mobile hotspot.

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
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Status,
    Start,
    Stop,
}

impl Action {
    fn word(self) -> &'static str {
        match self {
            Action::Status => "status",
            Action::Start => "start",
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

#[cfg(not(windows))]
pub fn run(_a: Action) -> HotspotInfo {
    HotspotInfo { state: "unknown".into(), error: Some("only on Windows".into()), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_running_hotspot() {
        let h = parse(br#"{"ok":true,"state":1,"ssid":"NOVA 1234","pass":"secret12","clients":2,"status":0,"error":""}"#);
        assert_eq!(h, HotspotInfo { supported: true, state: "on".into(), ssid: "NOVA 1234".into(), passphrase: "secret12".into(), clients: 2, error: None });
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
}
