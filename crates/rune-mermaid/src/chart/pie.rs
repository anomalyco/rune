//! Pie charts (`pie`): slices from twelve o'clock clockwise in source order, percentages on the
//! slices wide enough to hold them, and a legend (with values under `showData`).

use rune::Align;

use super::{bold, hue, ink, small, solid};
use crate::canvas::model::sanitize_font;
use crate::canvas::{Canvas, Measured, Scene, arc, measure, room, rounded_rect};
use crate::error::{ParseFail, Skipped, SourceLine};
use crate::{DiagramStyle, clean_quoted, statements};

#[derive(Debug)]
pub(crate) struct Pie {
    pub title: Option<String>,
    pub show_data: bool,
    pub slices: Vec<(String, f64)>,
}

pub(crate) fn parse(header: SourceLine<'_>, body: &[SourceLine<'_>], max_items: usize) -> Result<Pie, ParseFail> {
    let mut p = Pie { title: None, show_data: false, slices: Vec::new() };
    let mut skipped = Skipped::default();
    for line in std::iter::once(header).chain(body.iter().copied()) {
        for stmt in statements(line.text) {
            let mut s = stmt;
            if let Some(rest) = s.strip_prefix("showData") {
                p.show_data = true;
                s = rest.trim();
            }
            if let Some(rest) = s.strip_prefix("title").filter(|r| r.is_empty() || r.starts_with(char::is_whitespace)) {
                p.title = Some(clean_quoted(rest)).filter(|t| !t.is_empty());
                continue;
            }
            if s.is_empty() || s.starts_with("accTitle") || s.starts_with("accDescr") {
                continue;
            }
            let Some((label, value)) = s.rsplit_once(':') else {
                skipped.record(line.line, stmt);
                continue;
            };
            let Ok(v) = value.trim().parse::<f64>() else {
                skipped.record(line.line, stmt);
                continue;
            };
            if !(v.is_finite() && v > 0.0) {
                skipped.record(line.line, stmt);
                continue;
            }
            if p.slices.len() >= max_items {
                return Err(ParseFail::ItemLimit { limit: max_items, kind: "items" });
            }
            p.slices.push((clean_quoted(label), v));
        }
    }
    if p.slices.is_empty() {
        return Err(skipped.into_no_items());
    }
    Ok(p)
}

/// `386`, `12.5`, `0.33`.
pub(crate) fn number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{v:.0}");
    }
    // Trimmed in place: one allocation, not a second copy of the trimmed prefix.
    let mut s = format!("{v:.2}");
    let keep = s.trim_end_matches('0').trim_end_matches('.').len();
    s.truncate(keep);
    s
}

const R: f32 = 100.0;
const SWATCH: f32 = 12.0;

pub(crate) fn draw(p: &Pie, paint: &DiagramStyle) -> Option<Scene> {
    let base_font = sanitize_font(paint.font);
    let small = small(paint);
    let pct_font = bold(small);
    let max_v = p.slices.iter().map(|s| s.1).fold(0.0_f64, f64::max);
    if !max_v.is_finite() || max_v <= 0.0 {
        return None;
    }
    let norm_total: f64 = p.slices.iter().map(|s| s.1 / max_v).sum();
    if !norm_total.is_finite() || norm_total <= 0.0 {
        return None;
    }
    let names: Vec<Measured> = p.slices.iter().map(|s| measure(&s.0, base_font)).collect();
    let values: Vec<Option<Measured>> = p.slices.iter().map(|s| p.show_data.then(|| measure(&number(s.1), base_font))).collect();
    let label_h = names
        .iter()
        .zip(&values)
        .map(|(n, v)| n.size[1].max(v.as_ref().map_or(0.0, |v| v.size[1])))
        .fold(0.0_f32, f32::max);
    let line_h = if base_font.line_height > 0.0 { base_font.line_height } else { base_font.size * 1.25 };
    let row_h = label_h.max(line_h).max(SWATCH) + 6.0;
    let legend_w = names
        .iter()
        .zip(&values)
        .map(|(n, v)| SWATCH + 8.0 + n.size[0] + v.as_ref().map_or(0.0, |v| v.size[0] + 8.0))
        .fold(0.0, f32::max);
    let legend_h = p.slices.len() as f32 * row_h - 6.0;
    let beside = 2.0 * R + 32.0 + legend_w <= room(paint);
    let (centre, legend) = if beside {
        let h = legend_h.max(2.0 * R);
        ([R, h / 2.0], [2.0 * R + 32.0, (h - legend_h) / 2.0])
    } else {
        ([R.max(legend_w / 2.0), R], [(R - legend_w / 2.0).max(0.0), 2.0 * R + 20.0])
    };

    let mut c = Canvas::default();
    let mut a = -90.0f32;
    let mut edges = Vec::with_capacity(p.slices.len());
    for (i, s) in p.slices.iter().enumerate() {
        let frac = (s.1 / max_v) / norm_total;
        let sweep = frac as f32 * 360.0;
        let steps = ((sweep / 4.0).ceil() as usize).max(2);
        let mut pts = arc(centre, R, R, a, a + sweep, steps);
        if p.slices.len() > 1 {
            pts.push(centre);
        }
        c.fill(pts, solid(paint, hue(i)));
        edges.push(a);
        a += sweep;
    }
    if p.slices.len() > 1 {
        for a in edges {
            let (sin, cos) = a.to_radians().sin_cos();
            c.stroke(vec![centre, [centre[0] + R * cos, centre[1] + R * sin]], false, 2.0, paint.surface);
        }
    }
    let mut a = -90.0f32;
    for (i, s) in p.slices.iter().enumerate() {
        let frac = (s.1 / max_v) / norm_total;
        let sweep = frac as f32 * 360.0;
        let m = measure(&format!("{:.0}%", frac * 100.0), pct_font);
        // Only where the slice is wide enough at that radius to hold it.
        let room_across = 2.0 * R * 0.66 * (sweep / 2.0).min(90.0).to_radians().sin();
        if p.slices.len() == 1 || m.size[0] + 6.0 <= room_across {
            let at = if p.slices.len() == 1 {
                centre
            } else {
                let (sin, cos) = (a + sweep / 2.0).to_radians().sin_cos();
                [centre[0] + R * 0.66 * cos, centre[1] + R * 0.66 * sin]
            };
            c.label(&m, at, pct_font, ink(solid(paint, hue(i))), Align::Center);
        }
        a += sweep;
    }
    for (i, (n, v)) in names.iter().zip(&values).enumerate() {
        let y = legend[1] + i as f32 * row_h;
        let mid = y + (row_h - 6.0) / 2.0;
        let x = legend[0];
        c.fill(rounded_rect(x, mid - SWATCH / 2.0, x + SWATCH, mid + SWATCH / 2.0, 3.0), solid(paint, hue(i)));
        c.label_at(n, [x + SWATCH + 8.0, mid - n.size[1] / 2.0], base_font, paint.text, Align::Start);
        if let Some(v) = v {
            c.label_at(v, [x + SWATCH + 16.0 + n.size[0], mid - v.size[1] / 2.0], base_font, paint.muted, Align::Start);
        }
    }
    c.finish(1.0, paint)
}

#[cfg(test)]
#[path = "pie_tests.rs"]
mod tests;
