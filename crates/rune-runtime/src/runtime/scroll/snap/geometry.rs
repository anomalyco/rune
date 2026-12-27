//! Pure CSS Scroll Snap axis geometry (snapport, snap area, covering range, offsets, proximity,
//! fling distance) and the scroll-state helpers that apply a snapped offset.

use super::*;
#[cfg(any(test, feature = "test-helpers"))]
use crate::runtime::scroll_touch::DEFAULT_END_COAST_VEL;

/// Computes `(port_start, port_end)` in scroll-offset coordinates along one axis, collapsing to
/// their midpoint when `scroll_padding` exceeds the viewport extent.
#[inline]
#[doc(hidden)] pub fn axis_snapport(view_rect: [f32; 4], pad: [f32; 4], flow: Flow, h: bool) -> (f64, f64) {
    let (extent, pad_start, pad_end) = if h {
        let w = f64::from((view_rect[2] - view_rect[0]).max(0.0));
        match flow {
            Flow::Ltr => (w, f64::from(pad[3]), f64::from(pad[1])),
            Flow::Rtl => (w, f64::from(pad[1]), f64::from(pad[3])),
        }
    } else {
        (f64::from((view_rect[3] - view_rect[1]).max(0.0)), f64::from(pad[0]), f64::from(pad[2]))
    };
    let end = extent - pad_end;
    if end < pad_start { let mid = 0.5 * (pad_start + end); (mid, mid) } else { (pad_start, end) }
}

/// Computes `(area_start, area_end)` of `item_rect` outset by `margin` (`[top, right, bottom, left]`)
/// in `view_rect`'s scroll-offset coordinates along one axis.
#[inline]
#[doc(hidden)] pub fn axis_snap_area(view_rect: [f32; 4], item_rect: [f32; 4], m: [f32; 4], flow: Flow, h: bool) -> (f64, f64) {
    let (start, end) = if h {
        match flow {
            Flow::Ltr => (f64::from(item_rect[0] - view_rect[0]) - f64::from(m[3]), f64::from(item_rect[2] - view_rect[0]) + f64::from(m[1])),
            Flow::Rtl => (f64::from(view_rect[2] - item_rect[2]) - f64::from(m[1]), f64::from(view_rect[2] - item_rect[0]) + f64::from(m[3])),
        }
    } else {
        (f64::from(item_rect[1] - view_rect[1]) - f64::from(m[0]), f64::from(item_rect[3] - view_rect[1]) + f64::from(m[2]))
    };
    if end < start { let mid = 0.5 * (start + end); (mid, mid) } else { (start, end) }
}

#[inline]
#[doc(hidden)] pub fn axis_snap_area_shifted(view_rect: [f32; 4], item_rect: [f32; 4], m: [f32; 4], flow: Flow, h: bool, v_origin: f64) -> (f64, f64) {
    let (a0, a1) = axis_snap_area(view_rect, item_rect, m, flow, h);
    if h { (a0, a1) } else { (a0 + v_origin, a1 + v_origin) }
}

/// Whether snap area `area` overlaps snapport `port` shifted by scroll `offset` along the cross
/// axis (ignoring mere shared-edge contact within `TIE_EPS` between adjacent grid lanes, per CSS
/// Scroll Snap Level 1 §4.2).
#[inline]
#[doc(hidden)] pub fn cross_overlaps(port: (f64, f64), offset: f64, area: (f64, f64)) -> bool {
    let (ps, pe) = (offset + port.0, offset + port.1);
    if pe - ps > TIE_EPS && area.1 - area.0 > TIE_EPS {
        area.1 > ps + TIE_EPS && area.0 < pe - TIE_EPS
    } else if pe - ps > TIE_EPS {
        area.0 > ps + TIE_EPS && area.1 < pe - TIE_EPS
    } else {
        area.0 <= ps + TIE_EPS && area.1 >= pe - TIE_EPS
    }
}

/// Target scroll offset (clamped to `[0.0, max]`) that aligns `area` inside `port` per `align`.
#[inline]
#[doc(hidden)] pub fn align_offset(port: (f64, f64), area: (f64, f64), align: ScrollSnapAlign, max: f64) -> Option<f64> {
    let raw = match align {
        ScrollSnapAlign::None => return None,
        ScrollSnapAlign::Start => area.0 - port.0,
        ScrollSnapAlign::Center => 0.5 * (area.0 + area.1) - 0.5 * (port.0 + port.1),
        ScrollSnapAlign::End => area.1 - port.1,
    };
    Some(if raw.is_finite() { raw.clamp(0.0, max.max(0.0)) } else { 0.0 })
}

/// Valid covering scroll-offset range `(lo, hi)` in `[0.0, max]` when `area` exceeds `port`
/// along one axis (CSS Scroll Snap Level 1 §5.3).
#[inline]
#[doc(hidden)] pub fn covering_range(port: (f64, f64), area: (f64, f64), align: ScrollSnapAlign, max: f64) -> Option<(f64, f64)> {
    if align == ScrollSnapAlign::None { return None; }
    let (port_len, area_len) = (port.1 - port.0, area.1 - area.0);
    if !port_len.is_finite() || !area_len.is_finite() || port_len <= TIE_EPS || area_len <= port_len + TIE_EPS { return None; }
    let max = max.max(0.0);
    let (lo, hi) = ((area.0 - port.0).clamp(0.0, max), (area.1 - port.1).clamp(0.0, max));
    (lo.is_finite() && hi.is_finite() && hi > lo + TIE_EPS).then_some((lo, hi))
}

/// Resolves `(offset, covering)` for `intended`: inside `[lo, hi]` snaps in place for both
/// `Mandatory` and `Proximity`; outside clamps to `[lo, hi]` for `Mandatory` or uses `align`.
#[inline]
#[doc(hidden)] pub fn snap_target_offset(
    port: (f64, f64), area: (f64, f64), align: ScrollSnapAlign, max: f64, intended: f64, mandatory: bool,
) -> Option<(f64, Option<(f64, f64)>)> {
    let cov = covering_range(port, area, align, max);
    if let Some((lo, hi)) = cov && intended.is_finite() && (mandatory || (intended >= lo - TIE_EPS && intended <= hi + TIE_EPS)) {
        return Some((intended.clamp(lo, hi), cov));
    }
    Some((align_offset(port, area, align, max)?, cov))
}

/// Proximity capture distance (points) for a snapport extent, or `INFINITY` for mandatory.
#[inline]
#[doc(hidden)] pub fn proximity_threshold(snap_type: ScrollSnapType, port: (f64, f64)) -> f64 {
    match snap_type {
        ScrollSnapType::None => 0.0,
        ScrollSnapType::Mandatory(_) => f64::INFINITY,
        ScrollSnapType::Proximity(_) => ((port.1 - port.0).max(0.0) * PROXIMITY_RATIO).min(MAX_PROXIMITY),
    }
}

/// Exact natural coast distance (points) of Rune's exponential decay (`SCROLL_DECAY`, stopping at
/// `stop_vel` points/sec) for an initial offset velocity `v` (points/sec).
#[inline]
#[doc(hidden)] pub fn fling_distance_to(v: f32, stop_vel: f32) -> f64 {
    if !v.is_finite() || !stop_vel.is_finite() || stop_vel < 0.0 || v.abs() <= stop_vel {
        0.0
    } else {
        f64::from(v - v.signum() * stop_vel) / f64::from(SCROLL_DECAY)
    }
}

/// Exact natural coast distance (points) under constant linear deceleration `decel` (`pt/s²`)
/// to exact rest (`v == 0.0`): `v * |v| / (2 * decel)`.
#[inline]
#[doc(hidden)] pub fn fling_distance_decel(v: f32, decel: f32) -> f64 {
    if !v.is_finite() || !decel.is_finite() || decel <= 0.0 || v == 0.0 {
        0.0
    } else {
        let v64 = f64::from(v);
        v64 * v64.abs() / (2.0 * f64::from(decel))
    }
}

/// Exact natural coast distance (points) of Rune's exponential decay (`SCROLL_DECAY`, stopping at
/// `|v| <= DEFAULT_END_COAST_VEL`) for an initial offset velocity `v` (points/sec).
#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn fling_distance(v: f32) -> f64 {
    fling_distance_to(v, DEFAULT_END_COAST_VEL)
}

#[inline]
#[doc(hidden)] pub fn axis_cur_max(st: &ScrollState, h: bool) -> (f64, f64) {
    if h { (st.x.offset, st.x.max) } else { (st.offset, st.max) }
}

#[inline]
#[doc(hidden)] pub fn land_axis_snap(st: &mut ScrollState, h: bool, offset: f64, stick: bool) {
    if h { st.x.offset = offset; st.x.motion = XMotion::Rest; } else { st.offset = offset; st.land(stick); }
}

#[inline]
#[doc(hidden)] pub fn glide_axis_snap(st: &mut ScrollState, h: bool, v0: f32, aim: f64) {
    st.spring = Some(crate::tok::motion::GLIDE);
    if h {
        st.tween[0] = None;
        st.x.motion = XMotion::Glide { v: v0, aim, direct: false, snap: true };
    } else {
        st.tween[1] = None;
        st.mode = st.mode.to_glide_with(v0, GlideTo::Snap(aim), false);
    }
}

#[doc(hidden)] pub fn is_better(dist: f64, cross: f64, pref: bool, best: Option<(SnapHit, f64, f64, bool)>) -> bool {
    let Some((_, bd, bc, bp)) = best else { return true };
    if dist + TIE_EPS < bd { return true; }
    if (dist - bd).abs() > TIE_EPS { return false; }
    if cross + TIE_EPS < bc { return true; }
    (cross - bc).abs() <= TIE_EPS && pref && !bp
}
