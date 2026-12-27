//! What charts share: a series palette that themes with [`DiagramStyle`], text colour on a fill,
//! smaller and bolder type, an S-curve between two points, and a horizontal axis with grid lines.

mod date;
pub(crate) mod gantt;
pub(crate) mod git;
pub(crate) mod journey;
pub(crate) mod mindmap;
pub(crate) mod pie;
pub(crate) mod quadrant;
pub(crate) mod sankey;
pub(crate) mod timeline;
pub(crate) mod xychart;

use crate::compat::{Align, Color, TextStyle, oklch};

use crate::DiagramStyle;
use crate::canvas::model::sanitize_font;
use crate::canvas::{Canvas, Measured, bezier, room, rounded_rect};

/// Default drawing room when `paint.max_width` is non-finite (680 px card minus 34 px frame).
const DEFAULT_ROOM: f32 = 646.0;
/// Default card width paired with [`DEFAULT_ROOM`].
const DEFAULT_MAX_WIDTH: f32 = 680.0;
/// Upper bound on finite chart room so `f32::MAX` widths cannot overflow scene coordinates.
const MAX_ROOM: f32 = 1.0e6;
/// Minimum fit scale so `1.0 / scale` stays finite when `min_scale` is `0.0` or non-finite.
const MIN_FIT_SCALE: f32 = 1.0e-3;

/// Returns `room(paint)` clamped to `[min, MAX_ROOM]`, falling back to [`DEFAULT_ROOM`] when
/// non-finite so `NaN`, `±Inf`, and `f32::MAX` cannot overflow chart layout coordinates.
pub(crate) fn chart_room(paint: &DiagramStyle, min: f32) -> f32 {
    let raw = room(paint);
    if raw.is_finite() { raw.clamp(min, MAX_ROOM) } else { DEFAULT_ROOM.max(min) }
}

/// Returns a copy of `paint` whose `max_width` and `min_scale` keep [`Canvas::finish_fit`]
/// producing a strictly positive, finite scale (avoiding `1.0 / 0.0` when `min_scale` is `0.0`
/// and `max_width` is non-finite or too narrow for card padding).
pub(crate) fn sanitize_fit_paint(paint: &DiagramStyle) -> DiagramStyle {
    DiagramStyle {
        max_width: if paint.max_width.is_finite() {
            paint.max_width.clamp(36.0, MAX_ROOM + 34.0)
        } else if paint.max_width == f32::INFINITY {
            f32::INFINITY
        } else {
            DEFAULT_MAX_WIDTH
        },
        min_scale: if paint.min_scale.is_finite() {
            paint.min_scale.clamp(MIN_FIT_SCALE, 1.0)
        } else {
            0.75
        },
        ..*paint
    }
}

/// Series hues, spread so neighbours never look alike.
const HUES: [f32; 12] = [255.0, 25.0, 150.0, 70.0, 305.0, 195.0, 350.0, 110.0, 280.0, 170.0, 45.0, 225.0];

pub(crate) fn dark(paint: &DiagramStyle) -> bool {
    paint.surface.to_oklab()[0] < 0.5
}

/// The hue of series `i`.
pub(crate) fn hue(i: usize) -> f32 {
    HUES[i % HUES.len()]
}

/// A series' solid colour: pie slices, lines, swatches.
pub(crate) fn solid(paint: &DiagramStyle, h: f32) -> Color {
    if dark(paint) { oklch(0.62, 0.12, h) } else { oklch(0.72, 0.12, h) }
}

/// A series' quiet fill, for bars that carry text and bands behind rows.
pub(crate) fn soft(paint: &DiagramStyle, h: f32) -> Color {
    if dark(paint) { oklch(0.38, 0.07, h) } else { oklch(0.9, 0.05, h) }
}

/// A series' outline, for [`soft`] fills.
pub(crate) fn strong(paint: &DiagramStyle, h: f32) -> Color {
    if dark(paint) { oklch(0.7, 0.12, h) } else { oklch(0.56, 0.13, h) }
}

/// Text that reads on `fill`.
pub(crate) fn ink(fill: Color) -> Color {
    if fill.to_oklab()[0] > 0.6 { oklch(0.22, 0.01, 260.0) } else { oklch(0.97, 0.005, 260.0) }
}

/// The diagram's type a point smaller: axis ticks, legends, notes.
pub(crate) fn small(paint: &DiagramStyle) -> TextStyle {
    let base = sanitize_font(paint.font);
    TextStyle {
        size: (base.size - 1.0).max(0.5),
        line_height: if base.line_height > 0.0 {
            (base.line_height - 2.0).max(0.5)
        } else {
            0.0
        },
        ..base
    }
}

pub(crate) fn bold(font: TextStyle) -> TextStyle {
    TextStyle { weight: 600.0, ..font }
}

/// A curve from `a` to `b` that leaves and arrives level (or upright when `upright`).
pub(crate) fn s_curve(a: [f32; 2], b: [f32; 2], upright: bool) -> Vec<[f32; 2]> {
    let (c1, c2) = if upright {
        let m = (a[1] + b[1]) / 2.0;
        ([a[0], m], [b[0], m])
    } else {
        let m = (a[0] + b[0]) / 2.0;
        ([m, a[1]], [m, b[1]])
    };
    (0..=20).map(|i| bezier(a, c1, c2, b, i as f32 / 20.0)).collect()
}

/// One band per section behind `cols` columns: from the first to the last column whose
/// `section_of` is that section, with its title centred over the run, coloured by section.
///
/// Columns between two runs of one section stay inside its band, as Mermaid draws a section
/// that a task or period straddles. A section with no columns draws nothing.
#[allow(clippy::too_many_arguments, reason = "a chart's whole band strip")]
pub(crate) fn section_bands(
    c: &mut Canvas,
    titles: &[Measured],
    cols: usize,
    section_of: impl Fn(usize) -> Option<usize>,
    x_of: impl Fn(usize) -> f32,
    col_w: f32,
    y: f32,
    band_h: f32,
    font: TextStyle,
    paint: &DiagramStyle,
) {
    for (s, m) in titles.iter().enumerate() {
        let mut it = (0..cols).filter(|&i| section_of(i) == Some(s));
        let Some(a) = it.next() else { continue };
        let b = it.next_back().unwrap_or(a);
        let fill = solid(paint, hue(s));
        c.fill(rounded_rect(x_of(a), y, x_of(b) + col_w, y + band_h, 6.0), fill);
        c.label(m, [(x_of(a) + x_of(b) + col_w) / 2.0, y + band_h / 2.0], font, ink(fill), Align::Center);
    }
}

/// Grid lines from `top` to `bottom` at each tick's x, between `x0` and `x1`, with its label
/// centred under `bottom` and kept inside `[x0, x1]` (one that would overlap the last is dropped).
pub(crate) fn axis_x(c: &mut Canvas, ticks: &[(f32, Measured)], [x0, x1]: [f32; 2], [top, bottom]: [f32; 2], font: TextStyle, paint: &DiagramStyle) {
    let grid = paint.text.alpha(0.08);
    c.stroke(vec![[x0, bottom], [x1, bottom]], false, 1.0, paint.surface_border);
    let mut right = f32::MIN;
    for (x, m) in ticks {
        if *x < x0 - 0.5 || *x > x1 + 0.5 {
            continue;
        }
        c.stroke(vec![[*x, top], [*x, bottom]], false, 1.0, grid);
        c.stroke(vec![[*x, bottom], [*x, bottom + 4.0]], false, 1.0, paint.surface_border);
        let left = (x - m.size[0] / 2.0).clamp(x0, (x1 - m.size[0]).max(x0));
        if left < right + 8.0 {
            continue;
        }
        c.label_at(m, [left, bottom + 6.0], font, paint.muted, Align::Start);
        right = left + m.size[0];
    }
}

#[cfg(test)]
mod tests;
