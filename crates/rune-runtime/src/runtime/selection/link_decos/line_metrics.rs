//! Per-line glyph-run metrics that size a link's background and underline rows.

use super::*;

/// Collects the line's default visible font size (device px) and any runs whose baseline or font
/// size differs from `(line_base, default_size)`. Uniform lines allocate nothing.
#[doc(hidden)] pub fn collect_underline_runs(
    line: &crate::text::LineView<'_>,
    line_base: f32,
) -> (f32, Vec<(f32, f32, f32, f32)>) {
    let mut default_size = 0.0f32;
    let mut out = Vec::new();
    for item in line.items() {
        let crate::text::PositionedItem::GlyphRun(gr) = item else { continue };
        let size = gr.run().font_size();
        if crate::text::is_hidden_size(size) { continue; }
        if default_size == 0.0 {
            default_size = size;
        }
        let base = gr.baseline();
        if (base != line_base || size != default_size) && gr.advance() > 0.0 {
            out.push((gr.offset(), gr.offset() + gr.advance(), base, size));
        }
    }
    (default_size, out)
}

/// Dominant `(baseline, font_size_px)` across `bx0..bx1` from [`collect_underline_runs`].
#[doc(hidden)] pub fn dominant_underline_run(
    runs: &[(f32, f32, f32, f32)],
    line_base: f32,
    default_size: f32,
    bx0: f32,
    bx1: f32,
) -> (f32, f32) {
    if runs.is_empty() || bx1 <= bx0 {
        return (line_base, default_size);
    }
    let mut total_var = 0.0f32;
    let mut best: Option<(f32, f32, f32)> = None;
    for &(rx0, rx1, base, size) in runs {
        let ov = rx1.min(bx1) - rx0.max(bx0);
        if ov > 0.0 {
            total_var += ov;
            if best.is_none_or(|(prev, _, _)| ov > prev) {
                best = Some((ov, base, size));
            }
        }
    }
    let rest = (bx1 - bx0 - total_var).max(0.0);
    match best {
        Some((ov, base, size)) if ov > rest => (base, size),
        _ => (line_base, default_size),
    }
}

#[doc(hidden)] pub fn scan_line_metrics(line: &crate::text::LineView<'_>, a: u32, b: u32, bx: (f32, f32)) -> Option<(f32, f32)> {
    let line_base = line.metrics().baseline;
    let mut has_shift = false;
    let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
    for item in line.items() {
        let crate::text::PositionedItem::GlyphRun(gr) = item else { continue };
        #[cfg(any(test, feature = "test-helpers"))]
        count_link_bg_run_visit();
        let run = gr.run();
        if crate::text::is_hidden_size(run.font_size()) { continue; }
        let base = gr.baseline();
        if base != line_base { has_shift = true; }
        let r = run.text_range();
        if r.start < b as usize && (a as usize) < r.end {
            let fm = run.font_metrics();
            let (ry0, ry1) = (base - fm.ascent, base + fm.descent.abs());
            y0 = y0.min(ry0);
            y1 = y1.max(ry1);
            if bx.1 <= bx.0 || gr.advance() <= 0.0 || (gr.offset() + gr.advance() > bx.0 + 1e-3 && gr.offset() < bx.1 - 1e-3) {
                xy0 = xy0.min(ry0);
                xy1 = xy1.max(ry1);
            }
        }
    }
    if has_shift && xy0 <= xy1 {
        Some((xy0, xy1))
    } else {
        (y0 <= y1).then_some((y0, y1))
    }
}

struct LineRun {
    start: usize,
    end: usize,
    max_end: usize,
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

#[derive(Default)]
#[doc(hidden)] pub struct LineMetricsCache {
    lines: HashMap<usize, (Vec<LineRun>, bool)>,
    ranges: HashMap<(usize, u32, u32), Option<(f32, f32)>>,
}

impl LineMetricsCache {
    #[doc(hidden)] pub fn metrics(&mut self, l: &crate::text::LineView<'_>, line: usize, a: u32, b: u32, bx: (f32, f32)) -> Option<(f32, f32)> {
        let (runs, has_shift) = self.lines.entry(line).or_insert_with(|| {
            let line_base = l.metrics().baseline;
            let mut shifted = false;
            let mut v: Vec<LineRun> = l.items().filter_map(|item| {
                let crate::text::PositionedItem::GlyphRun(gr) = item else { return None };
                #[cfg(any(test, feature = "test-helpers"))]
                count_link_bg_run_visit();
                let run = gr.run();
                if crate::text::is_hidden_size(run.font_size()) { return None; }
                let base = gr.baseline();
                if base != line_base { shifted = true; }
                let r = run.text_range();
                let fm = run.font_metrics();
                Some(LineRun {
                    start: r.start,
                    end: r.end,
                    max_end: r.end,
                    x0: gr.offset(),
                    x1: gr.offset() + gr.advance(),
                    y0: base - fm.ascent,
                    y1: base + fm.descent.abs(),
                })
            }).collect();
            rune_core::sort::small_sort_unstable_by(&mut v, |a, b| a.start < b.start);
            let mut max_end = 0;
            for r in &mut v {
                max_end = max_end.max(r.end);
                r.max_end = max_end;
            }
            (v, shifted)
        });
        if !*has_shift && let Some(&m) = self.ranges.get(&(line, a, b)) {
            return m;
        }
        let (a_us, b_us) = (a as usize, b as usize);
        let start = runs.partition_point(|r| r.max_end <= a_us);
        let (mut y0, mut y1) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut xy0, mut xy1) = (f32::INFINITY, f32::NEG_INFINITY);
        for r in &runs[start..] {
            if r.start >= b_us { break; }
            #[cfg(any(test, feature = "test-helpers"))]
            count_link_bg_run_visit();
            if r.end > a_us {
                y0 = y0.min(r.y0);
                y1 = y1.max(r.y1);
                if *has_shift && (bx.1 <= bx.0 || r.x1 <= r.x0 || (r.x1 > bx.0 + 1e-3 && r.x0 < bx.1 - 1e-3)) {
                    xy0 = xy0.min(r.y0);
                    xy1 = xy1.max(r.y1);
                }
            }
        }
        let out = if *has_shift && xy0 <= xy1 {
            Some((xy0, xy1))
        } else {
            (y0 <= y1).then_some((y0, y1))
        };
        if !*has_shift {
            self.ranges.insert((line, a, b), out);
        }
        out
    }
}
