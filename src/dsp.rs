//! Small signal helpers: a soft limiter for outputs and a peak-hold meter for
//! sources (used to show how much clean boost a source has left).

/// Output ceiling the limiter holds peaks under (≈ -0.2 dBFS).
pub const CEILING: f32 = 0.977;

/// Fast-attack, smooth-release peak limiter. Instead of chopping loud peaks off
/// (harsh clipping), it briefly turns the whole output down just enough.
pub struct Limiter {
    env: f32,
    release: f32,
}

impl Limiter {
    pub fn new(rate: u32) -> Self {
        // Recover from gain reduction over ~150 ms.
        let release = 1.0 - (-1.0 / (0.15 * rate.max(1) as f32)).exp();
        Self { env: 1.0, release }
    }

    /// Process interleaved audio in place. Returns the deepest gain used in
    /// this block (1.0 = no limiting).
    pub fn process(&mut self, buf: &mut [f32], channels: usize) -> f32 {
        let mut min_env = 1.0f32;
        for frame in buf.chunks_mut(channels.max(1)) {
            let peak = frame.iter().fold(0f32, |m, s| m.max(s.abs()));
            // Recover a little, then make sure this frame still fits.
            self.env += (1.0 - self.env) * self.release;
            if peak * self.env > CEILING {
                self.env = CEILING / peak; // instant attack
            }
            for s in frame.iter_mut() {
                *s *= self.env;
            }
            min_env = min_env.min(self.env);
        }
        min_env
    }
}

/// Peak meter whose held value halves every `half_life` seconds.
pub struct PeakHold {
    held: f32,
    decay_per_frame: f64,
}

impl PeakHold {
    pub fn new(rate: u32, half_life: f64) -> Self {
        Self { held: 0.0, decay_per_frame: 0.5f64.powf(1.0 / (half_life * rate.max(1) as f64)) }
    }

    pub fn update(&mut self, block_peak: f32, frames: usize) -> f32 {
        let decayed = self.held * self.decay_per_frame.powi(frames as i32) as f32;
        self.held = decayed.max(block_peak);
        self.held
    }
}

/// How many times louder a source can be made before its peaks clip
/// (`None` while it's practically silent).
pub fn headroom(peak: f32) -> Option<f32> {
    if peak < 0.003 {
        None
    } else {
        Some((1.0 / peak).min(100.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_keeps_peaks_under_ceiling() {
        let mut l = Limiter::new(48_000);
        let mut buf: Vec<f32> = (0..9600).map(|i| 3.0 * ((i as f32) * 0.05).sin()).collect();
        let g = l.process(&mut buf, 2);
        assert!(buf.iter().all(|s| s.abs() <= CEILING + 1e-6));
        assert!(g < 0.4, "should have reduced gain, got {g}");
    }

    #[test]
    fn limiter_leaves_quiet_audio_alone_and_recovers() {
        let mut l = Limiter::new(48_000);
        let mut loud = vec![2.0f32; 960];
        l.process(&mut loud, 2);
        // 1 s of quiet audio afterwards: gain must come back to ~1.
        let mut quiet = vec![0.3f32; 96_000];
        l.process(&mut quiet, 2);
        assert!((quiet[quiet.len() - 1] - 0.3).abs() < 1e-3);
    }

    #[test]
    fn peak_hold_decays() {
        let mut p = PeakHold::new(48_000, 1.0);
        assert_eq!(p.update(0.8, 480), 0.8);
        let after = p.update(0.0, 48_000); // one half-life later
        assert!((after - 0.4).abs() < 1e-3, "{after}");
    }

    #[test]
    fn headroom_values() {
        assert_eq!(headroom(0.0), None);
        assert!((headroom(0.25).unwrap() - 4.0).abs() < 1e-6);
    }
}
