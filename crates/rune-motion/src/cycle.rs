//! Wall-clock opacity curve used by `LoopSpec::cycle` and Rune's `.cycle()` sugar.

/// A looping opacity curve sampled from the wall clock: `stops` are (loop fraction 0–1, opacity)
/// pairs interpolated linearly; this element is at `frac(t / period - phase)`. Every cycle with
/// the same period stays in phase. Reduced motion holds `still`. Use [`Cycle::DISPLAY_RATE`]
/// for a continuous sweep, or a positive `fps` for an intentionally stepped indicator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cycle {
    pub period: f32,
    pub phase: f32,
    pub stops: &'static [(f32, f32)],
    pub still: f32,
    pub fps: f32,
}

impl Cycle {
    /// Sample on the host's display frames, without arming an independent timer.
    pub const DISPLAY_RATE: f32 = 0.0;

    pub(crate) fn frame_interval(self) -> Option<f64> {
        (self.fps.is_finite() && self.fps > 0.0).then(|| 1.0 / f64::from(self.fps.max(1.0)))
    }

    pub fn sample(&self, t: f64) -> f32 {
        let fallback = if self.still.is_finite() { self.still } else { 1.0 };
        if !t.is_finite() || !self.period.is_finite() || self.period <= 0.0 || !self.phase.is_finite() {
            return fallback;
        }
        let raw = t / f64::from(self.period) - f64::from(self.phase);
        if !raw.is_finite() {
            return fallback;
        }
        let x = raw.rem_euclid(1.0) as f32;
        let s = self.stops;
        let Some(k) = s.iter().position(|&(at, _)| at >= x) else {
            return s.last().map_or(1.0, |p| if p.1.is_finite() { p.1 } else { fallback });
        };
        if k == 0 {
            return if s[0].1.is_finite() { s[0].1 } else { fallback };
        }
        let ((x0, v0), (x1, v1)) = (s[k - 1], s[k]);
        if !x0.is_finite() || !x1.is_finite() || !v0.is_finite() || !v1.is_finite() {
            return fallback;
        }
        let dx = (x1 - x0).max(1e-6);
        if dx <= 0.0 || !dx.is_finite() {
            return v1;
        }
        let y = v0 + (v1 - v0) * (x - x0) / dx;
        if y.is_finite() { y } else { v1 }
    }
}
