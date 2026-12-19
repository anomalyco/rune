//! Quantized waterfall memo hashing and passive `El::shape_with_rev` state for
//! [`super::render_stage_section`]'s 3 vector shape kinds (stage segments, unattributed hatch,
//! and budget hairline).

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, el};
use rune_perf::live::CacheCounts;

use super::rows::rank_host_spans;
use crate::ui::format::format_cache_pct_key;
use crate::ui::theme::PerfTheme;
use crate::ui::waterfall::{
    WaterfallData, build_budget_hairline_shape, build_waterfall_hatch_shape,
    build_waterfall_segment_shape,
};
use crate::ui::{PerfSpanEntry, f32_canon_bits};

/// Quantizes a millisecond duration to displayed `0.01 ms` integer hundredths (`format_2`).
#[inline]
pub(crate) fn quantize_hundredth_ms(ms: f64) -> u32 {
    if ms.is_finite() && ms > 0.0 {
        (ms * 100.0).round().clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Quantizes a logical-point width or offset to half-pixel buckets (`0.5 pt`).
#[inline]
pub(crate) fn quantize_half_px(w: f32) -> u32 {
    if w.is_finite() && w > 0.0 {
        (w * 2.0).round().clamp(0.0, u32::MAX as f32) as u32
    } else {
        0
    }
}

/// Canonical bit representation of a [`Color`] for quantized shape-change detection.
#[inline]
pub(crate) fn color_bits(c: Color) -> [u32; 4] {
    [
        f32_canon_bits(c.r),
        f32_canon_bits(c.g),
        f32_canon_bits(c.b),
        f32_canon_bits(c.a),
    ]
}

/// Quantized `0.01 ms` waterfall model shared by memo key hashing, displayed strings/tooltips,
/// and passive `El::shape_with_rev` geometry updates so sub-`0.1 ms` stages (such as `0.04 ms`)
/// retain exact `format_2` readouts, tooltip entries, peak classification, and bar advance while
/// sub-`0.01 ms` rolling-mean jitter still hits `rune::memo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct QuantizedWaterfall {
    pub has_data: bool,
    pub budget_hundredths: u32,
    pub total_hundredths: u32,
    pub unattr_hundredths: u32,
    pub stages_hundredths: [u32; 6],
    pub nonzero_mask: u8,
    pub budget_pct: u32,
    pub culprit_mask: [bool; 7],
}

impl QuantizedWaterfall {
    /// Quantizes a resolved [`WaterfallData`] snapshot to displayed `0.01 ms` hundredths.
    pub(crate) fn from_waterfall(wf: &WaterfallData) -> Self {
        let mut nonzero_mask = 0u8;
        let mut stages_hundredths = [0u32; 6];
        for (idx, (&ms, dst)) in wf
            .stages
            .iter()
            .zip(stages_hundredths.iter_mut())
            .enumerate()
        {
            if ms.is_finite() && ms > 0.0 {
                nonzero_mask |= 1 << idx;
            }
            *dst = quantize_hundredth_ms(ms);
        }
        if wf.unattr_ms.is_finite() && wf.unattr_ms > 0.0 {
            nonzero_mask |= 1 << 6;
        }
        Self {
            has_data: wf.has_data,
            budget_hundredths: quantize_hundredth_ms(wf.budget_ms),
            total_hundredths: quantize_hundredth_ms(wf.total_ms),
            unattr_hundredths: quantize_hundredth_ms(wf.unattr_ms),
            stages_hundredths,
            nonzero_mask,
            budget_pct: wf.budget_pct,
            culprit_mask: wf.culprit_mask,
        }
    }

    #[inline]
    pub(crate) fn has_unattr(&self) -> bool {
        (self.nonzero_mask & (1 << 6)) != 0
    }

    #[inline]
    pub(crate) fn stage_nonzero(&self, idx: usize) -> bool {
        (self.nonzero_mask & (1 << idx)) != 0
    }

    #[inline]
    pub(crate) fn max_stage_hundredths(&self) -> u32 {
        self.stages_hundredths.into_iter().max().unwrap_or(0)
    }

    /// Reconstructs a quantized [`WaterfallData`] whose durations derive solely from `0.01 ms`
    /// hundredths so memoized text, tooltips, and [`WaterfallData`] geometry helpers stay
    /// bit-identical on every memo hit.
    pub(crate) fn to_display_waterfall(&self) -> WaterfallData {
        WaterfallData {
            stages: self.stages_hundredths.map(|c| f64::from(c) / 100.0),
            unattr_ms: f64::from(self.unattr_hundredths) / 100.0,
            total_ms: f64::from(self.total_hundredths) / 100.0,
            budget_ms: f64::from(self.budget_hundredths) / 100.0,
            budget_pct: self.budget_pct,
            culprit_mask: self.culprit_mask,
            has_data: self.has_data,
        }
    }

    #[inline]
    pub(crate) fn digest(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

/// Quantized `0.01 ms` digest of a [`WaterfallData`] for `rune::memo` versioning.
#[cfg(test)]
pub(crate) fn hash_waterfall(wf: &WaterfallData) -> u64 {
    QuantizedWaterfall::from_waterfall(wf).digest()
}

/// Quantized cache-footer memo key hashing only displayed percentage buckets and emptiness
/// (zero dependency on raw monotonic `hits`/`misses` counters).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub pct_key: (u64, bool),
    pub whole_pct: Option<u8>,
    pub empty: bool,
}

#[inline]
pub(crate) fn cache_key(c: CacheCounts) -> CacheKey {
    let whole_pct = c
        .hit_rate()
        .filter(|r| r.is_finite())
        .map(|r| (r * 100.0).clamp(0.0, 100.0).round_ties_even() as u8);
    CacheKey {
        pct_key: format_cache_pct_key(c),
        whole_pct,
        empty: c.total() == 0,
    }
}

/// Ranks the top 5 non-empty host spans and quantizes durations to displayed `0.01 ms` hundredths
/// (`hundredths * 10` us) and shares to whole integer percent so sub-`0.01 ms` drift never busts
/// `StageColKey` while preserving sub-`0.1 ms` span precision (`0.04 ms`, `0.09 ms`, `0.42 ms`).
pub(crate) fn quantize_top_spans<'a>(
    spans: &'a [PerfSpanEntry<'a>],
) -> ([PerfSpanEntry<'a>; 5], usize) {
    let mut out = [PerfSpanEntry::new("", 0); 5];
    let ranked = rank_host_spans(spans, 5);
    let len = ranked.len().min(5);
    for (dst, sp) in out[..len].iter_mut().zip(ranked.into_iter().take(len)) {
        let q_hundredths = quantize_hundredth_ms(sp.duration_ms());
        *dst = PerfSpanEntry {
            name: sp.name,
            stage: sp.stage,
            duration_us: u64::from(q_hundredths).saturating_mul(10),
            share_pct: sp
                .share_pct
                .filter(|v| v.is_finite())
                .map(|v| v.round().clamp(0.0, 100.0)),
        };
    }
    (out, len)
}

struct PassiveCell<T: Copy> {
    rev: Rc<Cell<u64>>,
    spec: Cell<Option<T>>,
}

impl<T: Copy> PassiveCell<T> {
    fn new() -> Self {
        Self {
            rev: Rc::new(Cell::new(0)),
            spec: Cell::new(None),
        }
    }

    #[inline]
    fn rev(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.rev)
    }

    #[cfg(test)]
    #[inline]
    fn rev_value(&self) -> u64 {
        self.rev.get()
    }

    #[inline]
    fn get(&self) -> Option<T> {
        self.spec.get()
    }

    #[inline]
    fn update(&self, next: T, changed: impl FnOnce(&T, &T) -> bool) {
        let dirty = match self.spec.get() {
            Some(prev) => changed(&prev, &next),
            None => true,
        };
        if dirty {
            self.spec.set(Some(next));
            self.rev.set(self.rev.get().wrapping_add(1));
        }
    }
}

#[derive(Clone, Copy)]
struct WaterfallSegmentSpec {
    left_frac: f32,
    width_frac: f32,
    fill: Color,
    /// Includes `track_w_half_px` alongside pixel bounds so resizing to a different track width
    /// with the same pixel width still refreshes stored normalized fractions.
    quant_key: (u32, u32, u32, [u32; 4]),
}

#[derive(Clone, Copy)]
struct WaterfallHatchSpec {
    left_frac: f32,
    width_frac: f32,
    bg: Color,
    stroke: Color,
    quant_key: (u32, u32, u32, [u32; 4], [u32; 4]),
}

#[derive(Clone, Copy)]
struct WaterfallHairlineSpec {
    line_frac: f32,
    color: Color,
    quant_key: (u32, u32, [u32; 4]),
}

/// Observer-owned passive `El::shape_with_rev` state backing all 3 waterfall vector shape kinds
/// (6 sequential stage bars, optional hatched `Unattr` bar, and continuous vertical budget line).
pub(crate) struct StageShapes {
    segments: [Rc<PassiveCell<WaterfallSegmentSpec>>; 6],
    unattr: Rc<PassiveCell<WaterfallHatchSpec>>,
    hairline: Rc<PassiveCell<WaterfallHairlineSpec>>,
}

impl StageShapes {
    pub(crate) fn new() -> Self {
        Self {
            segments: core::array::from_fn(|_| Rc::new(PassiveCell::new())),
            unattr: Rc::new(PassiveCell::new()),
            hairline: Rc::new(PassiveCell::new()),
        }
    }

    /// Updates quantized geometry for all waterfall shapes, bumping each leaf's passive revision
    /// cell only when its quantized track width, half-pixel bounds, or color actually change.
    pub(crate) fn sync(
        &self,
        wf: &WaterfallData,
        qwf: &QuantizedWaterfall,
        q_wf: &WaterfallData,
        track_w_half_px: u32,
        theme: &PerfTheme,
    ) {
        let track_w = (track_w_half_px as f32) * 0.5;
        let scale_max = q_wf.scale_max();
        let raw_scale_max = wf.scale_max();
        let has_culprits = q_wf.has_culprits();
        let max_stage_hundredths = qwf.max_stage_hundredths();

        let mut cursor_ms = 0.0f64;
        for (idx, (&c, slot)) in qwf
            .stages_hundredths
            .iter()
            .zip(self.segments.iter())
            .enumerate()
        {
            let active = qwf.stage_nonzero(idx);
            let ms = if c > 0 {
                q_wf.stages[idx]
            } else if active {
                wf.stages[idx]
            } else {
                0.0
            };
            let left_frac = (cursor_ms / scale_max) as f32;
            let width_frac = if c > 0 {
                (ms / scale_max) as f32
            } else if active {
                (ms / raw_scale_max) as f32
            } else {
                0.0
            };
            cursor_ms += ms;

            let is_culprit = qwf.culprit_mask[idx];
            let is_calm_peak = !has_culprits && active && c == max_stage_hundredths;
            let fill = if is_culprit {
                theme.vermilion
            } else if is_calm_peak {
                theme.stage_peak()
            } else if c > 25 {
                theme.stage_mid()
            } else {
                theme.stage_low()
            };
            let left_q = if width_frac > 0.0 {
                quantize_half_px(left_frac.clamp(0.0, 1.0) * track_w)
            } else {
                0
            };
            let width_q = if width_frac > 0.0 {
                quantize_half_px(width_frac.clamp(0.0, 1.0) * track_w).max(1)
            } else {
                0
            };
            let spec = WaterfallSegmentSpec {
                left_frac,
                width_frac,
                fill,
                quant_key: (track_w_half_px, left_q, width_q, color_bits(fill)),
            };
            slot.update(spec, |a, b| a.quant_key != b.quant_key);
        }

        if qwf.has_unattr() {
            let left_frac = (cursor_ms / scale_max) as f32;
            let width_frac = if qwf.unattr_hundredths > 0 {
                (q_wf.unattr_ms / scale_max) as f32
            } else {
                (wf.unattr_ms / raw_scale_max) as f32
            };
            let is_culprit = qwf.culprit_mask[6];
            let (bg, stroke) = if is_culprit {
                (theme.vermilion_soft(), theme.vermilion)
            } else {
                (theme.surface_2(), theme.hatch_stroke())
            };
            let left_q = quantize_half_px(left_frac.clamp(0.0, 1.0) * track_w);
            let width_q = quantize_half_px(width_frac.clamp(0.0, 1.0) * track_w).max(1);
            let spec = WaterfallHatchSpec {
                left_frac,
                width_frac,
                bg,
                stroke,
                quant_key: (
                    track_w_half_px,
                    left_q,
                    width_q,
                    color_bits(bg),
                    color_bits(stroke),
                ),
            };
            self.unattr.update(spec, |a, b| a.quant_key != b.quant_key);
        }

        let line_frac = q_wf.budget_line_frac();
        let hairline_color = theme.border_strong();
        let line_q = quantize_half_px(line_frac * track_w);
        let hairline_spec = WaterfallHairlineSpec {
            line_frac,
            color: hairline_color,
            quant_key: (track_w_half_px, line_q, color_bits(hairline_color)),
        };
        self.hairline
            .update(hairline_spec, |a, b| a.quant_key != b.quant_key);
    }

    /// Builds a passive `El::shape_with_rev` track element for stage `idx`.
    pub(crate) fn segment_track_el(&self, idx: usize, track_fill: Color) -> El {
        let slot = Rc::clone(&self.segments[idx]);
        let rev = slot.rev();
        el().grow(1.0)
            .min_w(0.0)
            .h(6.5)
            .radius(2.0)
            .fill(track_fill)
            .shape_with_rev(rev, move |size, _, shape| match slot.get() {
                Some(spec) => build_waterfall_segment_shape(
                    shape,
                    size,
                    spec.left_frac,
                    spec.width_frac,
                    spec.fill,
                ),
                None => shape,
            })
    }

    /// Builds the passive `El::shape_with_rev` track element for the hatched `Unattr` row.
    pub(crate) fn unattr_track_el(&self, track_fill: Color) -> El {
        let slot = Rc::clone(&self.unattr);
        let rev = slot.rev();
        el().grow(1.0)
            .min_w(0.0)
            .h(6.5)
            .radius(2.0)
            .fill(track_fill)
            .shape_with_rev(rev, move |size, _, shape| match slot.get() {
                Some(spec) => build_waterfall_hatch_shape(
                    shape,
                    size,
                    spec.left_frac,
                    spec.width_frac,
                    spec.bg,
                    spec.stroke,
                ),
                None => shape,
            })
    }

    /// Builds the passive `El::shape_with_rev` vertical dashed vsync budget hairline overlay.
    pub(crate) fn hairline_overlay_el(
        &self,
        key_prefix: &str,
        left_inset: f32,
        right_inset: f32,
        bottom_inset: f32,
    ) -> El {
        let slot = Rc::clone(&self.hairline);
        let rev = slot.rev();
        el().key([key_prefix, "-wf-hairline"].concat())
            .pin(
                Some(left_inset),
                Some(-1.0),
                Some(right_inset),
                Some(bottom_inset),
            )
            .shape_with_rev(rev, move |size, scale, shape| match slot.get() {
                Some(spec) => {
                    build_budget_hairline_shape(shape, size, scale, spec.line_frac, spec.color)
                }
                None => shape,
            })
    }

    #[cfg(test)]
    pub(crate) fn revs(&self) -> ([u64; 6], u64, u64) {
        (
            core::array::from_fn(|i| self.segments[i].rev_value()),
            self.unattr.rev_value(),
            self.hairline.rev_value(),
        )
    }

    #[cfg(test)]
    pub(crate) fn segment_fracs(&self, idx: usize) -> Option<(f32, f32)> {
        self.segments[idx]
            .get()
            .map(|s| (s.left_frac, s.width_frac))
    }

    #[cfg(test)]
    pub(crate) fn hairline_frac(&self) -> Option<f32> {
        self.hairline.get().map(|s| s.line_frac)
    }
}
