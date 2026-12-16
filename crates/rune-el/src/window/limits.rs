//! Runtime window content size-limit normalization and native update ordering.

/// Normalized runtime content size limits requested via [`crate::Tx::set_window_size_limits`] or
/// [`crate::WindowHandle::set_size_limits`].
///
/// - Each axis of `min` is finite and `>= 0.0`; `None`, non-positive, or non-finite values clear
///   the floor on that axis to `0.0`.
/// - `max` is `Some((w, h))` only when both axes are finite and `> 0.0`; `None` or any non-finite
///   or non-positive axis leaves the maximum unconstrained (`None`).
/// - When `max` is `Some((mw, mh))`, `min` clamps to `(min.0.min(mw), min.1.min(mh))` so
///   `min <= max` always holds, matching `WindowOptions::size_limits`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct WindowSizeLimits {
    pub min: (f32, f32),
    #[doc(hidden)] pub max: Option<(f32, f32)>,
}

impl WindowSizeLimits {
    /// Normalizes caller-supplied minimum and maximum content sizes in logical points.
    #[doc(hidden)] pub fn new(min: Option<(f32, f32)>, max: Option<(f32, f32)>) -> Self {
        let clean_min = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
        let mut min = min.map_or((0.0, 0.0), |(w, h)| (clean_min(w), clean_min(h)));
        let max = max.filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0);
        if let Some((mw, mh)) = max {
            min = (min.0.min(mw), min.1.min(mh));
        }
        Self { min, max }
    }

    /// Returns `(min, max)` ready for `clamp_size` and headless/virtual-desktop hosts.
    #[doc(hidden)] pub const fn as_tuple(self) -> ((f32, f32), Option<(f32, f32)>) {
        (self.min, self.max)
    }

}

/// Ordered OS window size-limit update step emitted by [`plan_size_limit_ops`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum SizeLimitOp {
    Min((f32, f32)),
    Max(Option<(f32, f32)>),
}

/// Plans the minimal ordered sequence of `set_min_inner_size` / `set_max_inner_size` calls to
/// transition from `prev` to `next` without ever leaving `min > max` on any axis in between.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn plan_size_limit_ops(
    prev: ((f32, f32), Option<(f32, f32)>),
    next: ((f32, f32), Option<(f32, f32)>),
) -> (usize, [SizeLimitOp; 3]) {
    let (old_min, old_max) = prev;
    let (new_min, new_max) = next;
    let pad = SizeLimitOp::Max(None);
    if prev == next {
        return (0, [pad; 3]);
    }
    if old_max == new_max {
        return (1, [SizeLimitOp::Min(new_min), pad, pad]);
    }
    if old_min == new_min {
        return (1, [SizeLimitOp::Max(new_max), pad, pad]);
    }
    let new_min_exceeds_old_max = old_max.is_some_and(|om| new_min.0 > om.0 || new_min.1 > om.1);
    let new_max_below_old_min = new_max.is_some_and(|nm| nm.0 < old_min.0 || nm.1 < old_min.1);
    if new_min_exceeds_old_max && new_max_below_old_min {
        (3, [SizeLimitOp::Max(None), SizeLimitOp::Min(new_min), SizeLimitOp::Max(new_max)])
    } else if new_min_exceeds_old_max {
        (2, [SizeLimitOp::Max(new_max), SizeLimitOp::Min(new_min), pad])
    } else {
        (2, [SizeLimitOp::Min(new_min), SizeLimitOp::Max(new_max), pad])
    }
}


#[doc(hidden)]
pub fn sanitize_aspect_ratio(ratio: Option<(f32, f32)>) -> Option<(f32, f32)> {
    ratio.filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && (f64::from(w) / f64::from(h)).is_finite())
}

#[doc(hidden)]
pub fn normalize_represented_file(path: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    path.filter(|p| !p.as_os_str().is_empty())
}
