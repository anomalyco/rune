//! WCAG contrast-floor helpers for holding text colours readable across one or many surfaces at
//! once (`legible`, `legible_on_all`).

use rune::Color;

use super::palette::contrast;

/// Headroom multiplier above the requested floor so rounding and sRGB quantization keep contrast
/// at or above `min`.
const GOAL_HEADROOM: f64 = 1.01;
/// Maximum achievable WCAG contrast ratio between opaque sRGB colours (`#ffffff` vs `#000000`).
const MAX_WCAG_CONTRAST: f64 = 21.0;
/// Linear-sRGB gamut tolerance when checking OKLab round-trips (absorbs `f32` matrix residue on
/// boundary primaries such as pure sRGB blue `(0, 0, 1)`).
const GAMUT_EPS: f32 = 1e-5;

/// `fg` as text on `fill` reading at no less than `min`:1 (WCAG contrast; 4.5 for body text, 7
/// under Increase Contrast). Translucent `fg` is laid over `fill` and comes back opaque. An
/// opaque colour that already reads at `min` comes back as it is; one that falls short moves in
/// OKLab toward black or white, whichever can reach `min`, keeping its hue as far as it can.
/// When neither black nor white reaches `min` on `fill`, the one with more contrast comes back.
/// Non-finite or `<= 1.0` floors return `fg` (composited opaque when translucent) without moving
/// its hue or lightness.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune::{Color, color::hex};
/// let grey = hex("#8a8a8a").unwrap();
/// let text = rune_kit::legible(grey, Color::WHITE, 4.5);
/// assert!(text.luminance() < grey.luminance());
/// assert_eq!(rune_kit::legible(Color::BLACK, Color::WHITE, 4.5), Color::BLACK);
/// ```
pub fn legible(fg: Color, fill: Color, min: f32) -> Color {
    let fill = Color { a: 1.0, ..fill };
    let fg = opaque_over(fg, fill);
    if !min.is_finite() || min <= 1.0 || contrast(fg, fill) >= min {
        return fg;
    }
    let pole = |dark: bool| if dark { Color::BLACK } else { Color::WHITE };
    let own_side = fg.luminance() <= fill.luminance();
    let dark = if contrast(pole(own_side), fill) >= min.min(contrast(pole(!own_side), fill)) {
        own_side
    } else {
        !own_side
    };
    let end = pole(dark);
    let end_contrast = contrast(end, fill);
    if end_contrast < min {
        return end;
    }
    let at = |t: f32| mix_oklab_in_gamut(fg, end, t);
    let mut low = 0.0_f32;
    if dark != own_side {
        let mut high = 1.0_f32;
        for _ in 0..24 {
            let mid = (low + high) * 0.5;
            if (at(mid).luminance() <= fill.luminance()) == dark {
                high = mid;
            } else {
                low = mid;
            }
        }
    }
    let goal = (min * GOAL_HEADROOM as f32).min(end_contrast);
    let mut high = 1.0_f32;
    for _ in 0..24 {
        let mid = (low + high) * 0.5;
        if contrast(at(mid), fill) >= goal {
            high = mid;
        } else {
            low = mid;
        }
    }
    at(high)
}

/// `fg` as text that reads at no less than `min`:1 on every one of `fills` at once: one colour
/// for text that sits on several surfaces, such as a page and the panes over it.
///
/// - A colour that already reads at `min` on all of them comes back as it is, translucent or not.
/// - One that falls short comes back opaque (laid over the first fill), moved in OKLab toward
///   black or white along its hue into whichever feasible luminance range requires the smaller
///   perceptual move.
/// - Translucent fills after the first are composited over `fills[0]` so overlay layers (such as
///   neutral `layer_02` or hover washes) evaluate at their painted luminance rather than their
///   unblended tint.
/// - When the fills mix light and dark, the floor can only be met between them, or not at all;
///   when no colour reaches `min` on every fill, the one whose lowest contrast is highest comes
///   back.
/// - An empty slice, or a non-finite / `<= 1.0` floor, returns `fg` unchanged.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune::{Color, color::hex};
/// let fills = [Color::BLACK, hex("#5a5a5a").unwrap()];
/// let text = rune_kit::legible_on_all(hex("#1e1e1e").unwrap(), &fills, 3.0);
/// assert!(text.luminance() > hex("#5a5a5a").unwrap().luminance());
/// ```
pub fn legible_on_all(fg: Color, fills: &[Color], min: f32) -> Color {
    let Some(&first) = fills.first() else {
        return fg;
    };
    if !min.is_finite() || min <= 1.0 || worst_contrast(fg, fills) >= min {
        return fg;
    }
    let base = Color { a: 1.0, ..first };
    let resolved: Vec<Color> = fills.iter().map(|&fill| opaque_over(fill, base)).collect();
    let start = opaque_over(fg, base);
    let mut lum: Vec<f64> = resolved.iter().map(|&fill| clamped_luminance(fill)).collect();
    rune_core::sort::small_sort_unstable_by(&mut lum, |a, b| a.total_cmp(b).is_lt());
    let goal = (f64::from(min) * GOAL_HEADROOM).min(MAX_WCAG_CONTRAST * GOAL_HEADROOM);
    let (reach, tight) = if !has_window(&lum, goal) {
        (highest_reach(&lum, goal), true)
    } else {
        (goal, false)
    };
    let open = windows_sorted(&lum, reach);
    if !tight {
        return step_once(start, &open, &resolved, false);
    }
    let mut cur = start;
    let mut cur_contrast = min_contrast_opaque(cur, &resolved);
    // Refine until `cur` enters `open` or stops gaining `f32` contrast so an unachievable floor
    // lands on an exact fixed point on the first call (bounded by finite `f32` contrast values).
    while !open.iter().any(|&(lo, hi)| (lo..=hi).contains(&clamped_luminance(cur))) {
        let next = step_once(cur, &open, &resolved, true);
        if next == cur {
            break;
        }
        let next_contrast = min_contrast_opaque(next, &resolved);
        if next_contrast > cur_contrast {
            cur = next;
            cur_contrast = next_contrast;
        } else {
            break;
        }
    }
    cur
}

fn step_once(cur: Color, open: &[(f64, f64)], resolved: &[Color], tight: bool) -> Color {
    let y = clamped_luminance(cur);
    if open.iter().any(|&(lo, hi)| (lo..=hi).contains(&y)) {
        return cur;
    }
    let darker = open.iter().map(|w| w.1).filter(|&hi| hi < y).reduce(f64::max);
    let lighter = open.iter().map(|w| w.0).filter(|&lo| lo > y).reduce(f64::min);
    let darker = darker.map(|hi| toward(cur, Color::BLACK, resolved, tight, |c| clamped_luminance(c) <= hi));
    let lighter = lighter.map(|lo| toward(cur, Color::WHITE, resolved, tight, |c| clamped_luminance(c) >= lo));
    match (darker, lighter) {
        (Some(d), Some(l)) => {
            if distance(cur, d) <= distance(cur, l) {
                d
            } else {
                l
            }
        }
        (Some(c), None) | (None, Some(c)) => c,
        (None, None) => cur,
    }
}

/// Composites `fg` over opaque `fill` in linear light, returning an opaque colour.
pub(crate) fn opaque_over(fg: Color, fill: Color) -> Color {
    let a = if fg.a.is_finite() { fg.a.clamp(0.0, 1.0) } else { 0.0 };
    if a < 1.0 {
        Color { a: 1.0, ..fill.mix(fg, a) }
    } else {
        Color { a: 1.0, ..fg }
    }
}

/// Linear-light WCAG contrast ratio of `fg` (composited when translucent) over opaque `fill`.
pub(crate) fn ratio_over(fg: Color, fill: Color) -> f32 {
    contrast(opaque_over(fg, fill), fill)
}

/// Lowest WCAG contrast ratio of `fg` across `fills`, compositing translucent fills after the
/// first over `fills[0]`. Returns `f32::INFINITY` for an empty slice.
pub(crate) fn worst_contrast(fg: Color, fills: &[Color]) -> f32 {
    let Some(&first) = fills.first() else {
        return f32::INFINITY;
    };
    let base = Color { a: 1.0, ..first };
    fills
        .iter()
        .map(|&fill| ratio_over(fg, opaque_over(fill, base)))
        .fold(f32::INFINITY, f32::min)
}

fn min_contrast_opaque(fg: Color, resolved: &[Color]) -> f32 {
    resolved.iter().map(|&fill| contrast(fg, fill)).fold(f32::INFINITY, f32::min)
}

fn clamped_luminance(c: Color) -> f64 {
    let y = f64::from(c.luminance());
    if y.is_finite() { y.clamp(0.0, 1.0) } else { 0.0 }
}

#[cfg(test)]
fn windows(lum: &[f64], min: f64) -> Vec<(f64, f64)> {
    let mut sorted = lum.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    windows_sorted(&sorted, min)
}

fn windows_sorted(sorted_lum: &[f64], min: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(sorted_lum.len() + 1);
    let mut lo = 0.0_f64;
    for &y in sorted_lum {
        let hi = ((y + 0.05) / min - 0.05).min(1.0);
        if lo <= hi {
            out.push((lo, hi));
        }
        lo = lo.max((y + 0.05) * min - 0.05);
    }
    if lo <= 1.0 {
        out.push((lo, 1.0));
    }
    out
}

fn has_window(sorted_lum: &[f64], min: f64) -> bool {
    let mut lo = 0.0_f64;
    for &y in sorted_lum {
        let hi = ((y + 0.05) / min - 0.05).min(1.0);
        if lo <= hi {
            return true;
        }
        lo = lo.max((y + 0.05) * min - 0.05);
    }
    lo <= 1.0
}

fn highest_reach(sorted_lum: &[f64], cap: f64) -> f64 {
    let (mut low, mut high) = (1.0_f64, cap.max(1.0));
    for _ in 0..36 {
        let mid = (low + high) * 0.5;
        if !has_window(sorted_lum, mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    low
}

/// `t` of the way from `a` to `b` in OKLab, keeping out-of-gamut points inside linear sRGB by
/// reducing chroma along the constant-(L, hue) ray instead of clamping individual RGB channels
/// (which rotates OKLab hue near white and black).
fn mix_oklab_in_gamut(a: Color, b: Color, t: f32) -> Color {
    let (oa, ob) = (a.to_oklab(), b.to_oklab());
    let l = (oa[0] + (ob[0] - oa[0]) * t).clamp(0.0, 1.0);
    let ca = oa[1] + (ob[1] - oa[1]) * t;
    let cb = oa[2] + (ob[2] - oa[2]) * t;
    let alpha = (oa[3] + (ob[3] - oa[3]) * t).clamp(0.0, 1.0);
    let candidate = Color::from_oklab_unclamped([l, ca, cb, alpha]);
    let (tol_lo, tol_hi) = (-GAMUT_EPS, 1.0 + GAMUT_EPS);
    if (tol_lo..=tol_hi).contains(&candidate.r)
        && (tol_lo..=tol_hi).contains(&candidate.g)
        && (tol_lo..=tol_hi).contains(&candidate.b)
    {
        return Color {
            r: candidate.r.clamp(0.0, 1.0),
            g: candidate.g.clamp(0.0, 1.0),
            b: candidate.b.clamp(0.0, 1.0),
            a: candidate.a,
        };
    }
    let in_gamut = |c: Color| {
        (0.0..=1.0).contains(&c.r) && (0.0..=1.0).contains(&c.g) && (0.0..=1.0).contains(&c.b)
    };
    let mut best = Color::from_oklab([l, 0.0, 0.0, alpha]);
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        let c = Color::from_oklab_unclamped([l, ca * mid, cb * mid, alpha]);
        if in_gamut(c) {
            lo = mid;
            best = c;
        } else {
            hi = mid;
        }
    }
    best
}

fn toward(
    from: Color,
    end: Color,
    resolved: &[Color],
    tight: bool,
    done: impl Fn(Color) -> bool,
) -> Color {
    let at = |t: f32| mix_oklab_in_gamut(from, end, t);
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let mid = (low + high) * 0.5;
        if done(at(mid)) {
            high = mid;
        } else {
            low = mid;
        }
    }
    let hi_c = at(high);
    if tight {
        let lo_c = at(low);
        if min_contrast_opaque(lo_c, resolved) > min_contrast_opaque(hi_c, resolved) {
            return lo_c;
        }
    }
    hi_c
}

fn distance(a: Color, b: Color) -> f32 {
    let (a, b) = (a.to_oklab(), b.to_oklab());
    let (dl, da, db) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dl * dl + da * da + db * db).sqrt()
}

#[cfg(test)]
#[path = "legible_tests.rs"]
mod tests;
