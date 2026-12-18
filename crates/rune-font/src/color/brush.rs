use alloc::vec::Vec;

use super::{ColorLine, ColorStop, Extend, Paint};
use crate::be::{F2Dot14, hypot_f32, tags, try_reserve};
use crate::error::FontError;

/// Two-dimensional point in y-up font units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point2D {
    pub x: f32,
    pub y: f32,
}

impl Point2D {
    /// Creates a new point from `(x, y)` coordinates.
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Resolved `COLR` fill brush delivered to [`super::ColorPainter::fill`] and
/// [`super::ColorPainter::fill_glyph`].
///
/// Gradient `color_stops` are sorted by offset and normalized to `0.0..=1.0`, with endpoints,
/// radii, and angles adjusted to match `skrifa::color::Brush`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Brush<'a> {
    /// Solid fill referencing `CPAL` `palette_index` (or [`super::FOREGROUND_PALETTE_INDEX`]).
    Solid { palette_index: u16, alpha: f32 },
    /// Linear gradient reduced from the `COLR` v1 `(P0, P1, P2)` basis to two points `(p0, p1)`.
    LinearGradient {
        p0: Point2D,
        p1: Point2D,
        color_stops: &'a [ColorStop],
        extend: Extend,
    },
    /// Two-point conical radial gradient with normalized `color_stops`.
    RadialGradient {
        c0: Point2D,
        r0: f32,
        c1: Point2D,
        r1: f32,
        color_stops: &'a [ColorStop],
        extend: Extend,
    },
    /// Sweep (conical) gradient whose `start_angle` and `end_angle` are in clockwise degrees in
    /// y-up font space (`start_angle <= end_angle`), matching `skrifa::color::Brush`.
    SweepGradient {
        c0: Point2D,
        start_angle: f32,
        end_angle: f32,
        color_stops: &'a [ColorStop],
        extend: Extend,
    },
}

pub(super) enum MaybeBrush<'a> {
    Some(Brush<'a>),
    NonRendering,
    None,
}

pub(super) fn resolve_brush<'s>(
    paint: Paint<'_>,
    coords: &[F2Dot14],
    stops_buf: &'s mut Vec<ColorStop>,
) -> Result<MaybeBrush<'s>, FontError> {
    match paint {
        Paint::Solid {
            palette_index,
            alpha,
        } => Ok(MaybeBrush::Some(Brush::Solid {
            palette_index,
            alpha,
        })),
        Paint::LinearGradient {
            color_line,
            x0,
            y0,
            x1,
            y1,
            x2,
            y2,
        } => {
            collect_sorted_stops(color_line, coords, stops_buf)?;
            let (dx1, dy1) = (x1 - x0, y1 - y0);
            let (dx2, dy2) = (x2 - x0, y2 - y0);
            let cross = dx1 * dy2 - dy1 * dx2;
            if (dx1 == 0.0 && dy1 == 0.0)
                || (dx2 == 0.0 && dy2 == 0.0)
                || cross == 0.0
                || !cross.is_finite()
            {
                return Ok(match stops_buf.first() {
                    Some(&stop) => MaybeBrush::Some(Brush::Solid {
                        palette_index: stop.palette_index,
                        alpha: stop.alpha,
                    }),
                    None => MaybeBrush::NonRendering,
                });
            }
            // Project (P1 - P0) orthogonally onto the normal of (P2 - P0) through P0.
            let (px, py) = (dy2, -dx2);
            let len = hypot_f32(px, py);
            if len == 0.0 || !len.is_finite() {
                return Ok(MaybeBrush::NonRendering);
            }
            let (ux, uy) = (px / len, py / len);
            let proj = dx1 * ux + dy1 * uy;
            let mut p0 = Point2D::new(x0, y0);
            let mut p3 = Point2D::new(x0 + ux * proj, y0 + uy * proj);
            let Some((first_off, last_off, range)) = prepare_stops(stops_buf, color_line.extend)
            else {
                return Ok(MaybeBrush::NonRendering);
            };
            if range != 1.0 || first_off != 0.0 {
                let (vx, vy) = (p3.x - p0.x, p3.y - p0.y);
                p3 = Point2D::new(p0.x + vx * last_off, p0.y + vy * last_off);
                p0 = Point2D::new(p0.x + vx * first_off, p0.y + vy * first_off);
                rescale_stops(stops_buf, first_off, range);
            }
            Ok(MaybeBrush::Some(Brush::LinearGradient {
                p0,
                p1: p3,
                color_stops: stops_buf.as_slice(),
                extend: color_line.extend,
            }))
        }
        Paint::RadialGradient {
            color_line,
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
        } => {
            collect_sorted_stops(color_line, coords, stops_buf)?;
            let Some((first_off, last_off, range)) = prepare_stops(stops_buf, color_line.extend)
            else {
                return Ok(MaybeBrush::NonRendering);
            };
            let mut c0 = Point2D::new(x0, y0);
            let mut c1 = Point2D::new(x1, y1);
            let (mut nr0, mut nr1) = (r0, r1);
            if range != 1.0 || first_off != 0.0 {
                let (dcx, dcy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                c1 = Point2D::new(x0 + dcx * last_off, y0 + dcy * last_off);
                c0 = Point2D::new(x0 + dcx * first_off, y0 + dcy * first_off);
                nr1 = r0 + dr * last_off;
                nr0 = r0 + dr * first_off;
                rescale_stops(stops_buf, first_off, range);
            }
            Ok(MaybeBrush::Some(Brush::RadialGradient {
                c0,
                r0: nr0,
                c1,
                r1: nr1,
                color_stops: stops_buf.as_slice(),
                extend: color_line.extend,
            }))
        }
        Paint::SweepGradient {
            color_line,
            cx,
            cy,
            start_angle,
            end_angle,
        } => {
            // OpenType 1.9.1 shifts F2DOT14 sweep angles by +180 degrees.
            let start_deg = start_angle * 180.0 + 180.0;
            let end_deg = end_angle * 180.0 + 180.0;
            let sector = end_deg - start_deg;
            collect_sorted_stops(color_line, coords, stops_buf)?;
            let Some((first_off, last_off, range)) = prepare_stops(stops_buf, color_line.extend)
            else {
                return Ok(MaybeBrush::NonRendering);
            };
            let mut sa = start_deg + sector * first_off;
            let mut ea = start_deg + sector * last_off;
            if !sa.is_finite() || !ea.is_finite() {
                return Ok(MaybeBrush::NonRendering);
            }
            rescale_stops(stops_buf, first_off, range);
            // Convert COLR v1 counter-clockwise angles (y-up) to clockwise degrees.
            sa = 360.0 - sa;
            ea = 360.0 - ea;
            if sa >= ea {
                core::mem::swap(&mut sa, &mut ea);
                stops_buf.reverse();
                for stop in stops_buf.iter_mut() {
                    stop.stop_offset = 1.0 - stop.stop_offset;
                }
            }
            if sa == ea && color_line.extend != Extend::Pad {
                return Ok(MaybeBrush::NonRendering);
            }
            Ok(MaybeBrush::Some(Brush::SweepGradient {
                c0: Point2D::new(cx, cy),
                start_angle: sa,
                end_angle: ea,
                color_stops: stops_buf.as_slice(),
                extend: color_line.extend,
            }))
        }
        _ => Ok(MaybeBrush::None),
    }
}

fn collect_sorted_stops(
    color_line: ColorLine<'_>,
    coords: &[F2Dot14],
    out: &mut Vec<ColorStop>,
) -> Result<(), FontError> {
    out.clear();
    let count = color_line.len();
    // Reserve one extra slot for the trailing stop appended on zero-range `Pad` gradients.
    let reserve = count.checked_add(1).ok_or(FontError::Overflow)?;
    try_reserve(out, reserve)?;
    for i in 0..count {
        let stop = color_line
            .get(i, coords)
            .ok_or(FontError::InvalidTable(tags::COLR))?;
        out.push(stop);
    }
    sort_stops(out);
    Ok(())
}

fn sort_stops(stops: &mut [ColorStop]) {
    rune_alloc::sort::sort_by_u64_key_stable(stops, |stop| {
        let offset = if stop.stop_offset == 0.0 {
            0.0
        } else {
            stop.stop_offset
        };
        u64::from(rune_alloc::sort::f32_sort_key(offset))
    });
}

fn prepare_stops(stops: &mut Vec<ColorStop>, extend: Extend) -> Option<(f32, f32, f32)> {
    let first = *stops.first()?;
    let last = *stops.last()?;
    let mut last_offset = last.stop_offset;
    let mut range = last_offset - first.stop_offset;
    if !first.stop_offset.is_finite() || !last_offset.is_finite() || !range.is_finite() {
        return None;
    }
    if range == 0.0 {
        if extend != Extend::Pad {
            return None;
        }
        let mut extra = last;
        extra.stop_offset += 1.0;
        last_offset = extra.stop_offset;
        range = last_offset - first.stop_offset;
        if !last_offset.is_finite() || !range.is_finite() || range == 0.0 {
            return None;
        }
        stops.push(extra);
    }
    Some((first.stop_offset, last_offset, range))
}

fn rescale_stops(stops: &mut [ColorStop], start_offset: f32, range: f32) {
    let inv = 1.0 / range;
    for stop in stops {
        stop.stop_offset = (stop.stop_offset - start_offset) * inv;
    }
}

/// Computes `(sin(pi * half_turns), cos(pi * half_turns))` in pure `#![no_std]` IEEE-754 math.
pub(super) fn sin_cos_pi(half_turns: f32) -> (f32, f32) {
    // Every finite `f32` with `|x| >= 2^25` is an even integer, so `pi * x` is a multiple of 2*pi.
    if !half_turns.is_finite() || half_turns.abs() >= 33_554_432.0 {
        return (0.0, 1.0);
    }
    let q_f = (half_turns as f64) * 2.0;
    let turns_trunc = ((q_f * 0.25) as i64) as f64;
    let q_mod = q_f - turns_trunc * 4.0;
    let q_i = if q_mod >= 0.0 {
        (q_mod + 0.5) as i32
    } else {
        (q_mod - 0.5) as i32
    };
    let r = (q_mod - q_i as f64) * core::f64::consts::FRAC_PI_2;
    let z = r * r;
    // Degree-11 sin and degree-12 cos Taylor polynomials on |r| <= pi/4 (max error < 1e-11).
    let s = r
        * (1.0
            - z * (1.0 / 6.0
                - z * (1.0 / 120.0
                    - z * (1.0 / 5_040.0 - z * (1.0 / 362_880.0 - z / 39_916_800.0)))));
    let c = 1.0
        - z * (0.5
            - z * (1.0 / 24.0
                - z * (1.0 / 720.0
                    - z * (1.0 / 40_320.0 - z * (1.0 / 3_628_800.0 - z / 479_001_600.0)))));
    match q_i.rem_euclid(4) {
        0 => (s as f32, c as f32),
        1 => (c as f32, (-s) as f32),
        2 => ((-s) as f32, (-c) as f32),
        _ => ((-c) as f32, s as f32),
    }
}

#[inline]
pub(super) fn tan_pi(half_turns: f32) -> f32 {
    let (s, c) = sin_cos_pi(half_turns);
    if c == 0.0 {
        return 0.0;
    }
    let t = s / c;
    if t.is_finite() { t } else { 0.0 }
}

#[cfg(test)]
#[path = "brush_tests.rs"]
mod tests;
