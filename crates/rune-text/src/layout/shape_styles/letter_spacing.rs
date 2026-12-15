//! Per-span letter-spacing overrides and the exact-spacing retry after shaping.

use std::ops::Range;

use crate::layout::span_map::SpanMap;

/// Precomputed per-`SpanStyle` letter-spacing overrides and the exact first-pass `LetterSpacing`
/// values pushed onto Parley's `RangedBuilder` (override + predicted `trak` correction).
pub(crate) struct SpanLetterSpacings {
    pub(crate) pushed: Vec<(Range<usize>, f32)>,
    /// `(override_ls, pushed_ls)` per byte range.
    map: SpanMap<(f32, f32)>,
}

impl SpanLetterSpacings {
    pub(crate) fn new(overrides: &[(Range<usize>, f32)], predicted_trak: impl Fn(usize) -> f32) -> Self {
        if overrides.is_empty() { return Self { pushed: Vec::new(), map: SpanMap::empty() }; }
        let (mut pushed, mut entries) = (Vec::with_capacity(overrides.len()), Vec::with_capacity(overrides.len()));
        for (r, ls) in overrides {
            let ls = *ls;
            let p = ls + predicted_trak(r.start);
            pushed.push((r.clone(), p));
            entries.push((r.clone(), (ls, p)));
        }
        Self { pushed, map: SpanMap::new(entries) }
    }

    pub(crate) fn is_empty(&self) -> bool { self.pushed.is_empty() }
    pub(crate) fn given_at(&self, at: usize, fallback: f32) -> f32 { self.map.get(at).map_or(fallback, |v| v.1) }
    pub(crate) fn override_at(&self, at: usize) -> Option<f32> { self.map.get(at).map(|v| v.0) }

    /// Visits maximal non-empty subranges of `range` outside `zero_spacing` and split at override
    /// boundaries, yielding `(subrange, Option<(override_ls, pushed_ls)>)`.
    pub(crate) fn visit_run_subranges(&self, range: Range<usize>, zero_spacing: &[Range<usize>], mut f: impl FnMut(Range<usize>, Option<(f32, f32)>)) {
        if range.is_empty() { return; }
        if zero_spacing.is_empty() && self.map.is_empty() { f(range, None); return; }
        let mut pos = range.start;
        let mut zi = zero_spacing.partition_point(|z| z.end <= pos);
        while pos < range.end {
            while zi < zero_spacing.len() && zero_spacing[zi].end <= pos { zi += 1; }
            let Some(z) = zero_spacing.get(zi) else { self.map.for_each_in(pos..range.end, &mut f); break; };
            if z.start <= pos { pos = z.end.min(range.end); continue; }
            self.map.for_each_in(pos..z.start.min(range.end), &mut f);
            pos = z.end.min(range.end);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_spaced_runs(&self, layout: &crate::BrokenParagraph, zero_spacing: &[Range<usize>], style_tracking: f32, scale: f32, given: &impl Fn(usize) -> f32, run_trak: &mut impl FnMut(&crate::engine::ShapedFace, f32) -> f32, mut on_sub: impl FnMut(Range<usize>, f32, f32) -> bool) {
        for line in layout.lines() {
            for run in line.runs() {
                let run_size = run.font_size() / scale;
                let default_tracking = if run_size <= 0.0 { 0.0 } else { style_tracking };
                let (mut rt, mut stop) = (None, false);
                self.visit_run_subranges(run.text_range(), zero_spacing, |sub, entry| {
                    if stop { return; }
                    let trak = *rt.get_or_insert_with(|| run_trak(run.font(), run_size));
                    let (needed, actual) = match entry {
                        Some((ov, pushed)) => (ov + trak, pushed),
                        None => (default_tracking + trak, given(sub.start)),
                    };
                    stop = on_sub(sub, needed, actual);
                });
                if stop { return; }
            }
        }
    }

    /// Checks each shaped run's non-control subranges against `given` and returns coalesced
    /// `(range, exact_letter_spacing)` overrides when any resolved font `trak` or override
    /// differs from the first pass (empty when no retry is needed).
    pub(crate) fn exact_spacings(&self, layout: &crate::BrokenParagraph, zero_spacing: &[Range<usize>], style_tracking: f32, scale: f32, given: impl Fn(usize) -> f32, mut run_trak: impl FnMut(&crate::engine::ShapedFace, f32) -> f32) -> Vec<(Range<usize>, f32)> {
        let mut mismatch = false;
        self.walk_spaced_runs(layout, zero_spacing, style_tracking, scale, &given, &mut run_trak, |_, needed, actual| {
            mismatch = (needed - actual).abs() > 1e-4;
            mismatch
        });
        if !mismatch { return Vec::new(); }
        let mut exact: Vec<(Range<usize>, f32)> = Vec::new();
        self.walk_spaced_runs(layout, zero_spacing, style_tracking, scale, &given, &mut run_trak, |sub, needed, _| {
            match exact.last_mut() {
                Some((last, v)) if last.end == sub.start && *v == needed => last.end = sub.end,
                _ => exact.push((sub, needed)),
            }
            false
        });
        exact
    }
}
