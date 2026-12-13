//! Settings saved to `settings.json` next to the program.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Source key for "whatever Windows' default output device is".
pub const DEFAULT_LOOPBACK: &str = "loop:@default";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    pub enabled: bool,
    pub volume: f32,
    pub muted: bool,
    /// Extra delay for this output in ms, to line it up with slower ones.
    /// May be negative after a master switch (see `rebase`).
    pub delay_ms: f32,
    /// Secondary sources on this output, relative to the master source.
    pub extra: BTreeMap<String, LaneSettings>,
    /// Wi-Fi listeners only: keep it in sync with the room even when it's
    /// far away (everyone then waits for it, possibly several seconds).
    pub force_sync: bool,
    /// Its own lag (ms) as measured by automatic alignment (Bluetooth,
    /// TVs… are slow). See `auto_align`.
    pub measured_ms: Option<f32>,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self { enabled: false, volume: 1.0, muted: false, delay_ms: 0.0, extra: BTreeMap::new(), force_sync: false, measured_ms: None }
    }
}

/// A secondary source on one output: volume multiplier and delay relative to
/// the master source on that output.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaneSettings {
    pub volume: f32,
    pub delay_ms: f32,
}

impl Default for LaneSettings {
    fn default() -> Self {
        Self { volume: 1.0, delay_ms: 0.0 }
    }
}

impl OutputSettings {
    /// Relative settings of `key` when `master` is the master source.
    pub fn lane(&self, key: &str, master: &str) -> LaneSettings {
        if key == master {
            LaneSettings::default()
        } else {
            self.extra.get(key).copied().unwrap_or_default()
        }
    }

    /// Effective (volume, delay) of a source on this output.
    pub fn effective(&self, key: &str, master: &str) -> (f32, f32) {
        let l = self.lane(key, master);
        (self.volume * l.volume, self.delay_ms + l.delay_ms)
    }

    /// Make `new` the master source instead of `old`, re-expressing every
    /// number so each source keeps exactly the same loudness and timing.
    pub fn rebase(&mut self, old: &str, new: &str, max_volume: f32) {
        if old == new {
            return;
        }
        let nb = self.lane(new, old);
        // Old relative values of every source (the old master is 1.0 / 0 ms).
        let mut rel: Vec<(String, LaneSettings)> =
            self.extra.iter().map(|(k, l)| (k.clone(), *l)).collect();
        rel.push((old.to_string(), LaneSettings::default()));

        let v_old = self.volume;
        let v_new = (v_old * nb.volume).min(max_volume);
        let d_new = self.delay_ms + nb.delay_ms;

        self.volume = v_new;
        self.delay_ms = d_new;
        self.extra.clear();
        for (k, r) in rel {
            if k == new {
                continue;
            }
            // Keep effective volume v_old*r.volume = v_new*rel'; if that can't
            // be solved (a volume is 0) keep the ratio to the new master.
            let volume = if v_new > 1e-6 {
                v_old * r.volume / v_new
            } else if nb.volume > 1e-6 {
                r.volume / nb.volume
            } else {
                r.volume
            };
            // Keep effective delay: old D + r.delay = new D + rel'.
            self.extra.insert(k, LaneSettings { volume, delay_ms: r.delay_ms - nb.delay_ms });
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceSettings {
    pub enabled: bool,
    pub volume: f32,
    pub muted: bool,
}

impl Default for SourceSettings {
    fn default() -> Self {
        Self { enabled: false, volume: 1.0, muted: false }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Keyed `loop:<output device>` (what that device plays),
    /// `loop:@default` (the Windows default output) or `in:<input device>`.
    pub sources: BTreeMap<String, SourceSettings>,
    /// Chosen master source; secondary sources are set relative to it.
    pub master_source: Option<String>,
    pub outputs: BTreeMap<String, OutputSettings>,
    /// Applied on top of every output's own volume (0..1).
    pub master_volume: f32,
    pub master_muted: bool,
    /// Lets output and source volumes go above 100% (user confirmed the warning).
    pub allow_boost: bool,
    /// Second tier: volumes up to 400% (only while `allow_boost` is on).
    pub extra_boost: bool,
    /// Soft limiter on every output while boost is on.
    pub limiter: bool,
    /// High-quality (windowed-sinc) rate conversion; Standard = linear.
    pub high_quality: bool,
    /// Names of Wi-Fi listeners, by listener id (their outputs are `net:<id>`).
    pub listener_names: BTreeMap<String, String>,
    /// Networks the user switched on/off, by connection name. Missing =
    /// default (physical connections on, virtual ones like VPNs off).
    pub networks: BTreeMap<String, bool>,
    /// Use the measured lags: outputs wait for the slowest one that's
    /// connected right now, and go back to normal when it's gone.
    pub auto_align: bool,
    /// Show experimental features on the page.
    pub experimental: bool,
    /// Background microphone check (micsync.rs): "off", "measure" (report
    /// gaps over 5 ms) or "auto" (also correct them), and which microphone.
    pub mic_sync_mode: String,
    pub mic_sync_mic: String,
    /// Linux: keep this PC's own speakers in sync too (a virtual "SyncAudio"
    /// output becomes the default, see localsync.rs).
    pub local_sync: bool,
    /// The speaker it replaced (server name), to put back after a crash.
    pub local_sync_speaker: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sources: BTreeMap::new(),
            master_source: None,
            outputs: BTreeMap::new(),
            master_volume: 1.0,
            master_muted: false,
            allow_boost: false,
            extra_boost: false,
            limiter: true,
            high_quality: true,
            listener_names: BTreeMap::new(),
            networks: BTreeMap::new(),
            auto_align: true,
            experimental: false,
            mic_sync_mode: "off".into(),
            mic_sync_mic: String::new(),
            local_sync: false,
            local_sync_speaker: None,
        }
    }
}

fn path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("settings.json")))
        .unwrap_or_else(|| "settings.json".into())
}

impl Settings {
    pub fn load() -> Settings {
        let mut s: Settings = std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // Output delays used to allow negative values; an output can only wait.
        for o in s.outputs.values_mut() {
            o.delay_ms = o.delay_ms.max(0.0);
        }
        if s.sources.is_empty() {
            // First run: capture whatever Windows is playing.
            s.sources.insert(DEFAULT_LOOPBACK.into(), SourceSettings { enabled: true, ..Default::default() });
        }
        s
    }

    /// Bring every volume (outputs, their secondary-source rows, sources)
    /// down to at most `limit`.
    pub fn clamp_volumes(&mut self, limit: f32) {
        for o in self.outputs.values_mut() {
            o.volume = o.volume.min(limit);
            for l in o.extra.values_mut() {
                l.volume = l.volume.min(limit);
            }
        }
        for s in self.sources.values_mut() {
            s.volume = s.volume.min(limit);
        }
    }

    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string_pretty(self) {
            if let Err(e) = std::fs::write(path(), s) {
                eprintln!("could not save settings: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out() -> OutputSettings {
        let mut o = OutputSettings { volume: 0.8, delay_ms: 100.0, ..Default::default() };
        o.extra.insert("mic".into(), LaneSettings { volume: 0.5, delay_ms: 40.0 });
        o.extra.insert("line".into(), LaneSettings { volume: 1.0, delay_ms: -30.0 });
        o
    }

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-3
    }

    #[test]
    fn rebase_keeps_every_source_identical() {
        let before = out();
        let mut after = before.clone();
        after.rebase("spk", "mic", 1.5);
        for k in ["spk", "mic", "line"] {
            assert!(
                close(before.effective(k, "spk"), after.effective(k, "mic")),
                "{k}: {:?} vs {:?}",
                before.effective(k, "spk"),
                after.effective(k, "mic")
            );
        }
        // The new master's own row is gone, the old master got one.
        assert!(!after.extra.contains_key("mic"));
        assert_eq!(after.extra["spk"].delay_ms, -40.0);
        assert!((after.extra["spk"].volume - 2.0).abs() < 1e-5);
        // Switching back restores the original numbers.
        after.rebase("mic", "spk", 1.5);
        assert!((after.volume - before.volume).abs() < 1e-5);
        assert!((after.delay_ms - before.delay_ms).abs() < 1e-3);
        assert!((after.extra["mic"].volume - 0.5).abs() < 1e-5);
    }

    #[test]
    fn rebase_to_source_without_row_uses_defaults() {
        let mut o = out();
        let before = o.clone();
        o.rebase("spk", "new", 1.5); // "new" had no row: 100%, +0 ms
        for k in ["spk", "mic", "line"] {
            assert!(close(before.effective(k, "spk"), o.effective(k, "new")));
        }
    }

    #[test]
    fn rebase_with_silent_output_keeps_ratios() {
        let mut o = out();
        o.volume = 0.0;
        o.rebase("spk", "mic", 1.5);
        assert!((o.extra["spk"].volume - 2.0).abs() < 1e-5);
    }
}
