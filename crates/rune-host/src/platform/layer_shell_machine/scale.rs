//! Wayland `wp_fractional_scale_v1` + `wp_viewporter` scale math and per-surface protocol state
//! machine for layer-shell overlays.
//!
//! Kept cross-platform (outside unix-only `platform/layer_shell.rs`) so every transition and
//! rounding edge case runs headless on every host.

use crate::machine::Effects;

/// Scale denominator defined by `wp_fractional_scale_v1`: `120` represents `1.0×`.
#[doc(hidden)] pub const FRACTIONAL_DENOMINATOR: u32 = 120;

/// Effective backing scale for a Wayland layer surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceScale {
    /// Whole integer scale (`wl_surface.set_buffer_scale`), used when either
    /// `wp_fractional_scale_manager_v1` or `wp_viewporter` is unavailable. Always `>= 1`.
    Integer(i32),
    /// Fractional scale in 120ths (`wp_fractional_scale_v1.preferred_scale` + `wp_viewport`),
    /// always `>= 1` (for example `120` = 1.0×, `150` = 1.25×, `180` = 1.5×, `210` = 1.75×).
    Fractional(u32),
}

impl Default for SurfaceScale {
    fn default() -> Self {
        Self::Integer(1)
    }
}

impl SurfaceScale {
    /// Whole scale clamped to at least `1`.
    #[doc(hidden)] pub fn integer(factor: i32) -> Self {
        Self::Integer(factor.max(1))
    }

    /// Fractional scale in 120ths, rejecting `0` as invalid wire input.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn fractional(scale_120: u32) -> Option<Self> {
        (scale_120 > 0).then_some(Self::Fractional(scale_120))
    }

    /// Normalizes a scale into a valid value (`>= 1`).
    #[doc(hidden)] pub fn normalized(self) -> Self {
        match self {
            Self::Integer(n) => Self::Integer(n.max(1)),
            Self::Fractional(n) => Self::Fractional(n.max(1)),
        }
    }

    /// Initial backing scale from winit's monitor `scale_factor()` before the compositor sends
    /// `preferred_scale` or `preferred_buffer_scale`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn from_monitor(scale_factor: f64, fractional_capable: bool) -> Self {
        if fractional_capable {
            if scale_factor.is_finite() && scale_factor > 0.0 {
                let scaled = (scale_factor * f64::from(FRACTIONAL_DENOMINATOR)).round();
                let n = scaled.clamp(1.0, f64::from(u32::MAX)) as u32;
                Self::Fractional(n)
            } else {
                Self::Fractional(FRACTIONAL_DENOMINATOR)
            }
        } else if scale_factor.is_finite() && scale_factor > 0.0 {
            let n = (scale_factor.ceil().clamp(1.0, f64::from(i32::MAX)) as i32).max(1);
            Self::Integer(n)
        } else {
            Self::Integer(1)
        }
    }

    /// Floating-point scale factor (`device_px / logical_pt`) for layout and rendering.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn as_f32(self) -> f32 {
        match self {
            Self::Integer(n) => n.max(1) as f32,
            Self::Fractional(n) => (f64::from(n.max(1)) / f64::from(FRACTIONAL_DENOMINATOR)) as f32,
        }
    }

    /// The `wl_surface.set_buffer_scale` factor to send on the wire (`1` whenever
    /// `wp_viewport.set_destination` maps the buffer to the logical size).
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn buffer_scale(self) -> i32 {
        match self {
            Self::Integer(n) => n.max(1),
            Self::Fractional(_) => 1,
        }
    }

    /// Converts `self` into a fractional scale (`n * 120` for integers) or an integer scale
    /// (`ceil(n / 120)` for fractions) to match the surface's active scaling mode.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn coerce_mode(self, fractional_mode: bool) -> Self {
        if fractional_mode {
            match self {
                Self::Fractional(n) => Self::Fractional(n.max(1)),
                Self::Integer(n) => Self::Fractional(
                    (n.max(1) as u32).saturating_mul(FRACTIONAL_DENOMINATOR),
                ),
            }
        } else {
            match self {
                Self::Integer(n) => Self::Integer(n.max(1)),
                Self::Fractional(n) => {
                    let ceil = n.max(1).saturating_add(FRACTIONAL_DENOMINATOR - 1)
                        / FRACTIONAL_DENOMINATOR;
                    Self::Integer((ceil.min(i32::MAX as u32) as i32).max(1))
                }
            }
        }
    }

    /// Positive integer logical destination size matching `zwlr_layer_surface_v1`'s surface-local
    /// coordinates (`ceil().max(1.0)`), valid for `wp_viewport.set_destination`.
    #[doc(hidden)] pub fn logical_destination(logical: (f32, f32)) -> (i32, i32) {
        fn to_int(v: f32) -> i32 {
            if !v.is_finite() || v <= 1.0 {
                1
            } else {
                (v.ceil() as i64).clamp(1, i64::from(i32::MAX)) as i32
            }
        }
        (to_int(logical.0), to_int(logical.1))
    }

    /// Exact pixel buffer dimensions for `logical` at `self`, clamped to `1..=max_dim`.
    ///
    /// - Fractional mode computes `round(logical * scale_120 / 120)` in exact integer arithmetic
    ///   (`(logical * scale_120 + 60) / 120`, halfway away from zero as specified by
    ///   `wp_fractional_scale_v1`), avoiding `f32` rounding drift on non-terminating scales like
    ///   `140/120` or `160/120`.
    /// - Integer fallback computes `logical * factor`, preserving divisibility by `factor` when
    ///   clamped to `max_dim >= factor` so `wl_surface.set_buffer_scale` never triggers
    ///   `wl_surface::error::invalid_size`.
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn buffer_size(self, logical: (f32, f32), max_dim: u32) -> (u32, u32) {
        let (lw, lh) = Self::logical_destination(logical);
        let max_dim = max_dim.max(1);
        let max_u64 = u64::from(max_dim);
        match self {
            Self::Fractional(scale_120) => {
                let s = u64::from(scale_120.max(1));
                let half = u64::from(FRACTIONAL_DENOMINATOR / 2);
                let denom = u64::from(FRACTIONAL_DENOMINATOR);
                let scale_dim = |d: i32| -> u32 {
                    let px = (d as u64).saturating_mul(s).saturating_add(half) / denom;
                    px.clamp(1, max_u64) as u32
                };
                (scale_dim(lw), scale_dim(lh))
            }
            Self::Integer(factor) => {
                let f = u64::from(factor.max(1) as u32);
                let scale_dim = |d: i32| -> u32 {
                    let raw = (d as u64).saturating_mul(f);
                    if raw <= max_u64 {
                        raw.max(1) as u32
                    } else if max_u64 >= f {
                        ((max_u64 / f) * f).max(1) as u32
                    } else {
                        max_dim
                    }
                };
                (scale_dim(lw), scale_dim(lh))
            }
        }
    }
}

/// Per-surface Wayland scaling protocol state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// Either `wp_fractional_scale_manager_v1` or `wp_viewporter` was absent when the surface was
    /// created: fall back to integer `wl_surface.set_buffer_scale`.
    Integer {
        /// Last `wl_surface.set_buffer_scale` factor sent on the wire, if any.
        sent_buffer_scale: Option<i32>,
    },
    /// Both `wp_fractional_scale_v1` and `wp_viewport` are attached to the surface.
    /// `wl_surface.set_buffer_scale` stays at `1` and `wp_viewport.set_destination` maps the
    /// pixel buffer to the logical surface size.
    Fractional {
        /// Last `preferred_scale` (in 120ths) received from `wp_fractional_scale_v1`, if any.
        preferred_120: Option<u32>,
        /// Whether `wl_surface.set_buffer_scale(1)` has been sent.
        buffer_scale_one_sent: bool,
        /// Last `(width, height)` sent via `wp_viewport.set_destination`, if any.
        sent_destination: Option<(i32, i32)>,
    },
}

impl Default for State {
    fn default() -> Self {
        Self::integer()
    }
}

impl State {
    #[doc(hidden)] pub fn integer() -> Self {
        Self::Integer { sent_buffer_scale: None }
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn fractional() -> Self {
        Self::Fractional {
            preferred_120: None,
            buffer_scale_one_sent: false,
            sent_destination: None,
        }
    }

    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn is_fractional(&self) -> bool {
        matches!(self, Self::Fractional { .. })
    }
}

/// Input to the per-surface scale state machine.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Event {
    /// `wp_fractional_scale_v1.preferred_scale(scale_120)` arrived.
    PreferredFractional(u32),
    /// `wl_surface.preferred_buffer_scale(factor)` arrived.
    PreferredInteger(i32),
    /// Caller is about to configure or present a buffer for `logical` at `scale`.
    Apply { logical: (f32, f32), scale: SurfaceScale },
}

/// Protocol or readiness action to perform in response to an [`Event`].
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// Forward a new effective scale to `readiness`.
    ReportScale(SurfaceScale),
    /// Call `wl_surface.set_buffer_scale(factor)`.
    SetBufferScale(i32),
    /// Call `wp_viewport.set_destination(width, height)`.
    SetDestination(i32, i32),
}

/// Advances `state` on `event` and returns the effects to carry out on the Wayland surface and
/// readiness machine.
#[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (state, event) {
        (State::Fractional { preferred_120, .. }, Event::PreferredFractional(raw)) => {
            if raw == 0 || *preferred_120 == Some(raw) {
                return Effects::none();
            }
            *preferred_120 = Some(raw);
            Effects::one(Effect::ReportScale(SurfaceScale::Fractional(raw)))
        }
        // When `wp_fractional_scale_v1` is active, it is the sole authority for scale;
        // `wl_surface.preferred_buffer_scale` is the rounded-up integer hint for legacy clients
        // and must not override or cause a transient rescale.
        (State::Fractional { .. }, Event::PreferredInteger(_)) => Effects::none(),
        (
            State::Fractional { buffer_scale_one_sent, sent_destination, .. },
            Event::Apply { logical, .. },
        ) => {
            let dst = SurfaceScale::logical_destination(logical);
            let send_scale = !*buffer_scale_one_sent;
            let send_dst = *sent_destination != Some(dst);
            if send_scale {
                *buffer_scale_one_sent = true;
            }
            if send_dst {
                *sent_destination = Some(dst);
            }
            match (send_scale, send_dst) {
                (true, true) => {
                    Effects::two(Effect::SetBufferScale(1), Effect::SetDestination(dst.0, dst.1))
                }
                (true, false) => Effects::one(Effect::SetBufferScale(1)),
                (false, true) => Effects::one(Effect::SetDestination(dst.0, dst.1)),
                (false, false) => Effects::none(),
            }
        }
        (State::Integer { .. }, Event::PreferredInteger(factor)) => {
            Effects::one(Effect::ReportScale(SurfaceScale::integer(factor)))
        }
        (State::Integer { .. }, Event::PreferredFractional(_)) => Effects::none(),
        (State::Integer { sent_buffer_scale }, Event::Apply { scale, .. }) => {
            let SurfaceScale::Integer(factor) = scale.coerce_mode(false) else {
                unreachable!("coerce_mode(false) always yields Integer")
            };
            if *sent_buffer_scale == Some(factor) {
                return Effects::none();
            }
            *sent_buffer_scale = Some(factor);
            Effects::one(Effect::SetBufferScale(factor))
        }
    }
}
