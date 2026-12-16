use rune_motion::Spring;

/// How whole mouse-wheel notches ease to their target when
/// [`App::wheel_glide`](crate::App::wheel_glide) is enabled (default [`WheelCurve::Chromium`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WheelCurve {
    /// Chromium's `kInverseDelta` ease-in-out (`cubic-bezier(0.42, 0, 0.58, 1)` over 100–200 ms,
    /// shortening as distance grows). Matches Chrome on macOS, Windows, and Linux.
    #[default]
    Chromium,
    /// Fast-starting critically damped spring (`Spring::new(0.24, 0.0)`): reaches 10% of a
    /// notch in ~21 ms and halfway in ~65 ms while keeping peak per-frame steps near Chromium's.
    FastStart,
    /// Custom cubic Bézier timing function `cubic-bezier(x1, y1, x2, y2)` over Chromium's
    /// distance-scaled duration (100–200 ms). `x1` and `x2` are clamped to `[0, 1]`; non-finite
    /// parameters fall back to [`WheelCurve::Chromium`].
    CubicBezier(f32, f32, f32, f32),
    /// Custom analytic spring ([`Spring`]). Retargeted notches keep velocity without
    /// overshooting when sent nearer; invalid parameters fall back to [`WheelCurve::FastStart`].
    Spring(Spring),
}

impl WheelCurve {
    /// The critically damped spring backing [`WheelCurve::FastStart`].
    pub const FAST_START_SPRING: Spring = Spring::new(0.24, 0.0);
}
