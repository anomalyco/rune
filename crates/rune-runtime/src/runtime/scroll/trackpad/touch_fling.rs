//! `UIScrollView`-matched release velocity estimator for direct touch-scroll flings.

use super::{MAX_COAST_VELOCITY, MIN_COAST_VELOCITY, VELOCITY_WINDOW, VelocityTrack};

/// Minimum per-step interval (seconds) for the three-step weighted touch-fling estimator so
/// sub-millisecond burst timestamps fall back to OLS instead of amplifying noise.
const MIN_TOUCH_STEP_DT: f64 = 0.001;

impl VelocityTrack {
    /// Release speed (points per second) for direct touch-scroll flings.
    ///
    /// Weighs the last three steps `0.60 * v[-3] + 0.35 * v[-2] + 0.05 * v[-1]` (matching
    /// `UIScrollView`) when at least four samples fit inside `VELOCITY_WINDOW` and the two
    /// dominant steps plus the weighted result agree in direction with [`Self::release_velocity`].
    /// Otherwise falls back to OLS so short flicks, sub-millisecond bursts, and brief finger-lift
    /// pullbacks cannot invert or drop momentum.
    #[doc(hidden)]
    pub fn touch_fling_velocity(&self, now: f64) -> f32 {
        let ols = self.release_velocity(now);
        if ols == 0.0 || self.len < 4 {
            return ols;
        }
        let i0 = self.back_idx(0);
        let i1 = self.back_idx(1);
        let i2 = self.back_idx(2);
        let i3 = self.back_idx(3);
        let (t0, t1, t2, t3) = (self.t[i0], self.t[i1], self.t[i2], self.t[i3]);
        if t0 - t3 > VELOCITY_WINDOW {
            return ols;
        }
        let (dt1, dt2, dt3) = (t0 - t1, t1 - t2, t2 - t3);
        if dt1 <= MIN_TOUCH_STEP_DT || dt2 <= MIN_TOUCH_STEP_DT || dt3 <= MIN_TOUCH_STEP_DT {
            return ols;
        }
        let v1 = (f64::from(self.x[i0]) - f64::from(self.x[i1])) / dt1;
        let v2 = (f64::from(self.x[i1]) - f64::from(self.x[i2])) / dt2;
        let v3 = (f64::from(self.x[i2]) - f64::from(self.x[i3])) / dt3;
        let ols64 = f64::from(ols);
        if v3 * ols64 < 0.0 || v2 * ols64 < 0.0 {
            return ols;
        }
        let weighted = 0.60 * v3 + 0.35 * v2 + 0.05 * v1;
        if !weighted.is_finite() || weighted * ols64 <= 0.0 {
            return ols;
        }
        if weighted.abs() < f64::from(MIN_COAST_VELOCITY) {
            0.0
        } else {
            weighted.clamp(f64::from(-MAX_COAST_VELOCITY), f64::from(MAX_COAST_VELOCITY)) as f32
        }
    }
}
