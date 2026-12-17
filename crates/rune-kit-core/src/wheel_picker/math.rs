//! Pure snapping, circular wrapping, fling projection, and row-look math for
//! [`WheelPicker`](super::WheelPicker).

use super::RowLook;

/// Exponential deceleration rate (`1/s`) used when projecting fling landing rows.
const FLING_DECEL_RATE: f64 = 5.5;
/// Velocity threshold (rows/s) below which a release snaps directly to the nearest row.
const MIN_FLING_VELOCITY: f64 = 0.6;
/// Safety cap on how many rows a single fling projection can advance.
const MAX_FLING_ROWS: f64 = 40.0;
/// Minimum outer row opacity under Increase Contrast.
const INCREASED_CONTRAST_MIN_OPACITY: f32 = 0.85;
/// Maximum cylinder half-angle in radians when `.tilt(true)` is active.
const TILT_MAX_ANGLE: f32 = std::f32::consts::FRAC_PI_3;

/// Wraps a continuous row offset into `[0.0, len as f64)`.
///
/// Returns `0.0` when `len == 0` or `offset` is non-finite.
pub fn wrap_offset(offset: f64, len: usize) -> f64 {
    if len == 0 || !offset.is_finite() {
        return 0.0;
    }
    let n = len as f64;
    let w = offset.rem_euclid(n);
    if w >= n { 0.0 } else { w }
}

/// Shortest signed circular delta from `from` to `to` on a ring of size `len`, in
/// `(-len/2, len/2]`.
///
/// Returns `0.0` when `len == 0` or either input is non-finite.
pub fn circular_delta(from: f64, to: f64, len: usize) -> f64 {
    if len == 0 || !from.is_finite() || !to.is_finite() {
        return 0.0;
    }
    let n = len as f64;
    let mut d = (to - from).rem_euclid(n);
    if d > n * 0.5 {
        d -= n;
    }
    d
}

/// Projects where an inertial fling from `offset` at `velocity_rows_per_sec` comes to rest.
pub fn project_landing_offset(offset: f64, velocity_rows_per_sec: f64) -> f64 {
    if !offset.is_finite() {
        return 0.0;
    }
    if !velocity_rows_per_sec.is_finite() || velocity_rows_per_sec.abs() < MIN_FLING_VELOCITY {
        return offset;
    }
    let delta = (velocity_rows_per_sec / FLING_DECEL_RATE).clamp(-MAX_FLING_ROWS, MAX_FLING_ROWS);
    offset + delta
}

/// Returns the nearest enabled row index to `offset`, wrapping modulo `len` when `looping` is
/// `true` or clamping within `0..len` otherwise.
///
/// Returns `None` if `len == 0` or every item is disabled. Exact distance ties resolve to the
/// lower index for deterministic snapshots.
#[inline]
pub fn snap_nearest_index(
    offset: f64,
    len: usize,
    looping: bool,
    is_disabled: impl Fn(usize) -> bool,
) -> Option<usize> {
    snap_nearest_index_inner(offset, len, looping, &is_disabled)
}

pub(super) fn snap_nearest_index_inner(
    offset: f64,
    len: usize,
    looping: bool,
    is_disabled: &dyn Fn(usize) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let safe_offset = if offset.is_finite() { offset } else { 0.0 };
    let norm = if looping {
        wrap_offset(safe_offset, len)
    } else {
        safe_offset.clamp(0.0, (len - 1) as f64)
    };

    let mut best: Option<(usize, f64)> = None;
    for i in 0..len {
        if is_disabled(i) {
            continue;
        }
        let dist = if looping {
            circular_delta(norm, i as f64, len).abs()
        } else {
            (i as f64 - norm).abs()
        };
        match best {
            None => best = Some((i, dist)),
            Some((_, best_dist)) if dist + 1e-9 < best_dist => best = Some((i, dist)),
            _ => {}
        }
    }
    best.map(|(i, _)| i)
}

/// Returns the first (`last == false`) or last (`last == true`) enabled row index in `0..len`.
pub fn edge_enabled_index(
    last: bool,
    len: usize,
    is_disabled: impl Fn(usize) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if last {
        (0..len).rfind(|&i| !is_disabled(i))
    } else {
        (0..len).find(|&i| !is_disabled(i))
    }
}

/// Steps from `current` by `delta` rows, skipping disabled options.
///
/// - When `looping` is `true`, wraps modulo `len` and scans in the movement direction for the next
///   enabled option.
/// - When `looping` is `false`, clamps at `0..len-1` and returns the last enabled item reachable
///   in that direction (staying on `current` if no enabled item lies further along `delta`).
#[inline]
pub fn step_enabled_index(
    current: Option<usize>,
    delta: i32,
    len: usize,
    looping: bool,
    is_disabled: impl Fn(usize) -> bool,
) -> Option<usize> {
    step_enabled_index_inner(current, delta, len, looping, &is_disabled)
}

fn step_enabled_index_inner(
    current: Option<usize>,
    delta: i32,
    len: usize,
    looping: bool,
    is_disabled: &dyn Fn(usize) -> bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if delta == 0 {
        if let Some(c) = current.filter(|&i| i < len && !is_disabled(i)) {
            return Some(c);
        }
        return snap_nearest_index_inner(current.unwrap_or(0) as f64, len, looping, is_disabled);
    }

    let dir: i128 = if delta > 0 { 1 } else { -1 };
    let steps = i128::from(delta.unsigned_abs());
    let base = match current {
        Some(c) if c < len => c as i128,
        _ => return edge_enabled_index(dir < 0, len, is_disabled),
    };

    if looping {
        let n = len as i128;
        let raw = (base + dir * steps).rem_euclid(n);
        for probe in 0..n {
            let idx = (raw + dir * probe).rem_euclid(n) as usize;
            if !is_disabled(idx) {
                return Some(idx);
            }
        }
        return None;
    }

    let max = (len - 1) as i128;
    let mut target = (base + dir * steps).clamp(0, max);
    // Scan outward in movement direction first when jumping onto a disabled row.
    while target >= 0 && target <= max {
        let idx = target as usize;
        if !is_disabled(idx) {
            return Some(idx);
        }
        target += dir;
    }
    // Past the end, fall back inward to the furthest enabled item (which may be `base`).
    if dir > 0 {
        (0..=max as usize).rfind(|&i| !is_disabled(i))
    } else {
        (0..=max as usize).find(|&i| !is_disabled(i))
    }
}

fn rubber_band(overshoot: f64) -> f64 {
    overshoot * 0.35 / (1.0 + overshoot.abs() * 0.25)
}

pub(crate) fn apply_bounds(offset: f64, len: usize, looping: bool, allow_rubber_band: bool) -> f64 {
    if len == 0 || !offset.is_finite() {
        return 0.0;
    }
    if looping {
        return wrap_offset(offset, len);
    }
    let max = (len - 1) as f64;
    if !allow_rubber_band {
        return offset.clamp(0.0, max);
    }
    if offset < 0.0 {
        rubber_band(offset)
    } else if offset > max {
        max + rubber_band(offset - max)
    } else {
        offset
    }
}

/// Computes visual distance metrics (`opacity`, `scale`, cosine `vertical_scale`, and vertical
/// slot position offset relative to viewport center) for one visible row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_row_look(
    distance: f32,
    half_visible: usize,
    selected: bool,
    disabled: bool,
    min_opacity: f32,
    min_scale: f32,
    tilt: bool,
    high_contrast: bool,
    forced_colors: bool,
) -> (RowLook, f32) {
    let abs_dist = distance.abs();
    let span = half_visible.max(1) as f32;
    let normalized = (abs_dist / span).clamp(0.0, 1.5);
    let t = normalized.min(1.0);

    let effective_min_opacity = if forced_colors {
        1.0
    } else if high_contrast {
        min_opacity.max(INCREASED_CONTRAST_MIN_OPACITY)
    } else {
        min_opacity
    };

    let base_opacity = if normalized <= 1.0 {
        1.0 - (1.0 - effective_min_opacity) * t
    } else {
        let extra = (normalized - 1.0) * 2.0;
        (effective_min_opacity * (1.0 - 0.3 * extra)).max(if forced_colors { 1.0 } else { 0.2 })
    };
    let opacity = if disabled {
        let cap = if forced_colors {
            0.8
        } else if high_contrast {
            0.65
        } else {
            0.42
        };
        (base_opacity * cap).clamp(0.15, 1.0)
    } else {
        base_opacity.clamp(0.0, 1.0)
    };

    let (scale, vertical_scale, y_factor) = if tilt {
        let angle = (distance / (span + 1.0)).clamp(-1.0, 1.0) * TILT_MAX_ANGLE;
        let (sin_a, cos_a) = angle.sin_cos();
        let cos_a = cos_a.max(0.35);
        let radius = (span + 1.0) / TILT_MAX_ANGLE.sin();
        let s = 1.0 - (1.0 - min_scale) * (1.0 - cos_a);
        (s, cos_a, sin_a * radius)
    } else {
        let s = 1.0 - (1.0 - min_scale) * t;
        (s, 1.0, distance)
    };

    let look = RowLook {
        distance,
        abs_distance: abs_dist,
        normalized,
        selected,
        disabled,
        opacity,
        scale,
        vertical_scale,
    };
    (look, y_factor)
}

