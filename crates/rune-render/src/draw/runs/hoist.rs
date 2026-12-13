#![forbid(unsafe_code)]
//! Bounded-lookahead, 0-LSB disjoint `Rect`/`Glyph` draw-run hoisting within flat depth-0 spans.
//!
//! When a barrier-free depth-0 visible span alternates between `Rect` (`RectOpaque` / `RectFast` /
//! `Rect`) and `Glyph` (`GlyphCompact*` / `GlyphLcdAtlas` / wide `PinnedGlyph*`) draws whose
//! expanded device-pixel screen bounding boxes (`+1.0 px` AA apron) are strictly pairwise
//! disjoint, consecutive same-pipeline draws are scheduled back-to-back within a fixed 8-run
//! stack lookahead window — cutting `SetPipelineState` (and vertex-buffer / style-block) switches
//! without rewriting any vertex or instance buffer and preserving exact 0-LSB GPU output.
//!
//! Any overlapping pair, non-finite coordinate, rotated glyph, slanted rect, negative feather,
//! non-`Rect`/`Glyph` pipeline (`Shadow`, `Image`, `Triangle`, `General`), or absent bounds fails
//! closed and preserves exact painter order.

use std::ops::Range;

use super::{RunKind, RunPipeline};
use crate::{Instance, Kind, NO_CLIP, shader_consts};

/// Maximum lookahead window (in emitted draw runs) inspected for disjoint same-pipeline hoisting.
pub const HOIST_LOOKAHEAD: usize = 8;

/// Conservative anti-aliasing apron (`px`) added to all four edges of every hoist candidate box
/// before pairwise disjointness testing.
pub const HOIST_AA_APRON_PX: f32 = 1.0;

/// Concrete pipeline equivalence key for hoist-eligible `Rect` and `Glyph` draws.
/// Two draws share a `HoistKey` iff they execute under the exact same `wgpu::RenderPipeline`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoistKey {
    RectOpaque,
    RectFast,
    Rect,
    GlyphAtlas,
    Glyph,
    LcdAtlas,
    LcdUber,
    CompactGray,
    CompactGrayUnfaded,
    CompactLcd,
    CompactLcdUnfaded,
    CompactLcdGray,
}

impl HoistKey {
    /// Resolves the hoist key for a wide-buffer draw `(slot, range)` against `kinds`, or `None`
    /// if the draw is a non-`Rect`/`Glyph` barrier (`Shadow`, `Image`, `Triangle`, `General`, or
    /// mixed/unknown LCD fallback).
    #[inline]
    pub fn for_wide_run(
        slot: RunPipeline,
        kinds: &[RunKind],
        range: Range<u32>,
        has_lcd_atlas: bool,
    ) -> Option<Self> {
        let slice = kinds.get(range.start as usize..range.end as usize)?;
        if slice.is_empty() {
            return None;
        }
        match slot {
            RunPipeline::PinnedRectOpaque => slice.iter().all(|k| k.is_rect()).then_some(Self::RectOpaque),
            RunPipeline::PinnedRectFast => slice.iter().all(|k| k.is_rect()).then_some(Self::RectFast),
            RunPipeline::PinnedRect => slice.iter().all(|k| k.is_rect()).then_some(Self::Rect),
            RunPipeline::PinnedGlyphAtlas => slice.iter().all(|k| k.is_glyph()).then_some(Self::GlyphAtlas),
            RunPipeline::PinnedGlyph => slice.iter().all(|k| k.is_glyph()).then_some(Self::Glyph),
            RunPipeline::Lcd => {
                if !slice.iter().all(|k| k.is_glyph()) {
                    return None;
                }
                if has_lcd_atlas && slice.iter().all(|&k| k == RunKind::LcdGlyph) {
                    Some(Self::LcdAtlas)
                } else {
                    Some(Self::LcdUber)
                }
            }
            RunPipeline::PinnedShadow
            | RunPipeline::PinnedImage
            | RunPipeline::PinnedImageFast
            | RunPipeline::PinnedTriangle
            | RunPipeline::General => None,
        }
    }

    /// Resolves the hoist key for a `24 B` compact glyph draw segment.
    #[inline]
    pub const fn for_compact(is_lcd: bool, is_lcd_pass: bool, unfaded: bool) -> Self {
        match (is_lcd, is_lcd_pass, unfaded) {
            (true, true, true) => Self::CompactLcdUnfaded,
            (true, true, false) => Self::CompactLcd,
            (true, false, _) => Self::CompactLcdGray,
            (false, _, true) => Self::CompactGrayUnfaded,
            (false, _, false) => Self::CompactGray,
        }
    }
}

/// Exact draw payload scheduled by [`DisjointHoistScheduler`], preserving all original vertex
/// buffer ranges and `CompactGlyphRun` style-block indices verbatim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduledDrawPayload {
    Wide {
        start: u32,
        end: u32,
        slot: RunPipeline,
    },
    Compact {
        wide_start: u32,
        wide_end: u32,
        compact_start: u32,
        compact_end: u32,
        style_block: u32,
        is_lcd: bool,
        unfaded: bool,
    },
}

impl ScheduledDrawPayload {
    #[inline]
    pub const fn style_block(self) -> Option<u32> {
        match self {
            Self::Wide { .. } => None,
            Self::Compact { style_block, .. } => Some(style_block),
        }
    }
}

/// One draw item entering [`DisjointHoistScheduler`].
#[derive(Clone, Copy, Debug)]
pub struct ScheduledDraw {
    pub payload: ScheduledDrawPayload,
    /// `Some(key)` when this draw is a hoist-eligible `Rect`/`Glyph` run with valid finite bounds;
    /// `None` when it is a hard barrier that flushes the window and emits in exact painter order.
    pub hoist_key: Option<HoistKey>,
    /// Expanded device-pixel bounding box `[x0, y0, x1, y1]` when `hoist_key.is_some()`.
    pub bounds: [f32; 4],
}

impl ScheduledDraw {
    const EMPTY: Self = Self {
        payload: ScheduledDrawPayload::Wide { start: 0, end: 0, slot: RunPipeline::General },
        hoist_key: None,
        bounds: [0.0; 4],
    };

    #[inline]
    pub const fn new(
        payload: ScheduledDrawPayload,
        hoist_key: Option<HoistKey>,
        bounds: Option<[f32; 4]>,
    ) -> Self {
        match (hoist_key, bounds) {
            (Some(k), Some(b)) => Self { payload, hoist_key: Some(k), bounds: b },
            _ => Self { payload, hoist_key: None, bounds: [0.0; 4] },
        }
    }

    #[inline]
    const fn style_block(&self) -> Option<u32> {
        self.payload.style_block()
    }
}

/// Compact precomputed union bounding box for one maximal contiguous hoist-group run
/// (24 B/run), used only when `Uploads::baseline` is `Baseline::Hashes` (zero shadow copy).
#[derive(Clone, Copy, Debug)]
pub struct RunBound {
    pub start: u32,
    pub end: u32,
    /// Expanded union box `[x0, y0, x1, y1]`, or `[f32::NAN; 4]` when any instance in `start..end`
    /// failed closed.
    pub bounds: [f32; 4],
}

#[inline]
const fn hoist_group(kind: RunKind) -> Option<u8> {
    match kind {
        RunKind::RectOpaqueFlat | RunKind::RectOpaqueFlatLarge => Some(0),
        RunKind::RectFast | RunKind::RectFastLarge => Some(1),
        RunKind::Rect | RunKind::RectLarge => Some(2),
        RunKind::AtlasGlyph => Some(3),
        RunKind::OutlineGlyph => Some(4),
        RunKind::LcdGlyph => Some(5),
        RunKind::LcdOutlineGlyph => Some(6),
        RunKind::Shadow
        | RunKind::FastImage
        | RunKind::FastImageLarge
        | RunKind::Image
        | RunKind::ImageLarge
        | RunKind::Triangle
        | RunKind::Other
        | RunKind::Unknown => None,
    }
}

/// Conservative expanded device-pixel screen bounds `[x0, y0, x1, y1]` enclosing every pixel that
/// a `Kind::Rect` or `Kind::Glyph` instance may touch (with [`HOIST_AA_APRON_PX`] on all four
/// sides), or `None` to fail closed on any non-finite, rotated, slanted, negative-size, or
/// non-`Rect`/`Glyph` instance.
#[inline]
pub fn hoist_instance_bounds(inst: &Instance) -> Option<[f32; 4]> {
    let kind = inst.kind()?;
    if !inst.rect.iter().all(|v| v.is_finite())
        || inst.rect[2] < 0.0
        || inst.rect[3] < 0.0
        || !inst.radii.iter().all(|v| v.is_finite())
        || !inst.fill.iter().all(|v| v.is_finite())
        || !inst.border.iter().all(|v| v.is_finite())
        || !inst.params.iter().all(|v| v.is_finite())
        || !inst.uv.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
    {
        return None;
    }
    match kind {
        Kind::Rect => {
            if inst.params[2] < 0.0 || (inst.uv[2] == 0.0 && inst.uv[3] < 0.0) {
                return None;
            }
        }
        Kind::Glyph => {
            if inst.params[0] != 0.0
                || inst.params[3] < 0.0
                || inst.radii[0] > shader_consts::FLAG_ON_THRESHOLD
            {
                return None;
            }
        }
        _ => return None,
    }
    let [x0, y0, x1, y1] = inst.quad_bounds()?;
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) || x1 < x0 || y1 < y0 {
        return None;
    }
    let mut lo_x = x0 - HOIST_AA_APRON_PX;
    let mut lo_y = y0 - HOIST_AA_APRON_PX;
    let mut hi_x = x1 + HOIST_AA_APRON_PX;
    let mut hi_y = y1 + HOIST_AA_APRON_PX;
    if inst.clip != NO_CLIP {
        if inst.clip[2] <= inst.clip[0] || inst.clip[3] <= inst.clip[1] {
            return Some([0.0; 4]);
        }
        let clip_pad = 1.0 + HOIST_AA_APRON_PX;
        lo_x = lo_x.max(inst.clip[0] - clip_pad);
        lo_y = lo_y.max(inst.clip[1] - clip_pad);
        hi_x = hi_x.min(inst.clip[2] + clip_pad);
        hi_y = hi_y.min(inst.clip[3] + clip_pad);
        if hi_x <= lo_x || hi_y <= lo_y {
            return Some([0.0; 4]);
        }
    }
    (lo_x.is_finite() && lo_y.is_finite() && hi_x.is_finite() && hi_y.is_finite())
        .then_some([lo_x, lo_y, hi_x, hi_y])
}

#[inline]
fn union_boxes(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    if a[2] <= a[0] || a[3] <= a[1] {
        return b;
    }
    if b[2] <= b[0] || b[3] <= b[1] {
        return a;
    }
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Returns `true` iff expanded boxes `a` and `b` cannot share any rasterized pixel.
#[inline]
pub fn boxes_strictly_disjoint(a: [f32; 4], b: [f32; 4]) -> bool {
    if a[2] <= a[0] || a[3] <= a[1] || b[2] <= b[0] || b[3] <= b[1] {
        return true;
    }
    a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]
}

/// Populates `out` with one [`RunBound`] per maximal contiguous `Rect`/`Glyph` hoist group.
pub fn build_run_bounds(kinds: &[RunKind], instances: &[Instance], out: &mut Vec<RunBound>) {
    out.clear();
    let n = kinds.len().min(instances.len());
    let mut i = 0;
    while i < n {
        let Some(g) = hoist_group(kinds[i]) else {
            i += 1;
            continue;
        };
        let start = i;
        let mut acc = [0.0f32; 4];
        let mut valid = true;
        while i < n && hoist_group(kinds[i]) == Some(g) {
            if valid {
                if let Some(b) = hoist_instance_bounds(&instances[i]) {
                    acc = union_boxes(acc, b);
                } else {
                    valid = false;
                }
            }
            i += 1;
        }
        out.push(RunBound {
            start: start as u32,
            end: i as u32,
            bounds: if valid { acc } else { [f32::NAN; 4] },
        });
    }
}

/// Read-only bounding-box provider for draw-time hoisting: reads exact `Instance`s directly when
/// `Baseline::Shadow` is live (`0 B` extra memory), or falls back to compact [`RunBound`]s on
/// `Baseline::Hashes`.
#[derive(Clone, Copy)]
pub enum BoundsSource<'a> {
    Instances(&'a [Instance]),
    RunBounds(&'a [RunBound]),
    Unavailable,
}

impl<'a> BoundsSource<'a> {
    /// Computes the conservative expanded union bounds for `range`, failing closed (`None`) if any
    /// instance in `range` is non-hoistable, out of bounds, or missing valid coverage.
    pub fn range_bounds(self, range: Range<u32>) -> Option<[f32; 4]> {
        if range.is_empty() {
            return Some([0.0; 4]);
        }
        match self {
            Self::Unavailable => None,
            Self::Instances(instances) => {
                let slice = instances.get(range.start as usize..range.end as usize)?;
                let mut acc = [0.0f32; 4];
                for inst in slice {
                    acc = union_boxes(acc, hoist_instance_bounds(inst)?);
                }
                Some(acc)
            }
            Self::RunBounds(rbs) => {
                let mut idx = rbs.partition_point(|rb| rb.end <= range.start);
                let mut cursor = range.start;
                let mut acc = [0.0f32; 4];
                while let Some(rb) = rbs.get(idx) {
                    if rb.start >= range.end {
                        break;
                    }
                    if rb.start > cursor || rb.bounds[0].is_nan() {
                        return None;
                    }
                    acc = union_boxes(acc, rb.bounds);
                    cursor = rb.end;
                    idx += 1;
                }
                (cursor >= range.end).then_some(acc)
            }
        }
    }
}

/// Fixed-size stack lookahead scheduler that reorders strictly pairwise-disjoint same-pipeline
/// `Rect`/`Glyph` runs consecutively within [`HOIST_LOOKAHEAD`] runs, failing closed on any
/// overlap or barrier.
pub struct DisjointHoistScheduler {
    window: [ScheduledDraw; HOIST_LOOKAHEAD],
    len: usize,
    last_key: Option<HoistKey>,
    last_style_block: Option<u32>,
}

impl Default for DisjointHoistScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl DisjointHoistScheduler {
    #[inline]
    pub const fn new() -> Self {
        Self {
            window: [ScheduledDraw::EMPTY; HOIST_LOOKAHEAD],
            len: 0,
            last_key: None,
            last_style_block: None,
        }
    }

    /// Feeds one painter-order draw into the lookahead window. Any barrier (`hoist_key.is_none()`)
    /// drains the window first and emits in exact painter order.
    #[inline]
    pub fn push(&mut self, item: ScheduledDraw, emit: &mut impl FnMut(ScheduledDrawPayload)) {
        if item.hoist_key.is_none() {
            self.finish(emit);
            emit(item.payload);
            self.last_key = None;
            self.last_style_block = None;
            return;
        }
        if self.len == HOIST_LOOKAHEAD {
            self.emit_one(emit);
        }
        self.window[self.len] = item;
        self.len += 1;
    }

    /// Emits all remaining draws in the window.
    #[inline]
    pub fn finish(&mut self, emit: &mut impl FnMut(ScheduledDrawPayload)) {
        while self.len > 0 {
            self.emit_one(emit);
        }
    }

    fn emit_one(&mut self, emit: &mut impl FnMut(ScheduledDrawPayload)) {
        debug_assert!(self.len > 0);
        let mut pick = 0usize;
        if let Some(target) = self.last_key {
            let mut best: Option<usize> = None;
            for j in 0..self.len {
                if self.window[j].hoist_key != Some(target) {
                    continue;
                }
                let cand = self.window[j].bounds;
                let disjoint = (0..j).all(|k| boxes_strictly_disjoint(self.window[k].bounds, cand));
                if !disjoint {
                    continue;
                }
                if self.last_style_block.is_some()
                    && self.window[j].style_block() == self.last_style_block
                {
                    best = Some(j);
                    break;
                }
                if best.is_none() {
                    best = Some(j);
                    if self.last_style_block.is_none() {
                        break;
                    }
                }
            }
            if let Some(b) = best {
                pick = b;
            }
        }
        let chosen = self.window[pick];
        self.len -= 1;
        for k in pick..self.len {
            self.window[k] = self.window[k + 1];
        }
        self.last_key = chosen.hoist_key;
        self.last_style_block = chosen.style_block();
        emit(chosen.payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SHADOW};

    fn make_rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
        Instance {
            rect: [x, y, w, h],
            radii: [0.0; 4],
            fill: [0.2, 0.4, 0.8, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn make_glyph(x: f32, y: f32, w: f32, h: f32) -> Instance {
        Instance {
            rect: [x, y, w, h],
            radii: [0.0; 4],
            fill: [1.0, 1.0, 1.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_GLYPH, 0.0, 1.0],
            uv: [0.0, 0.0, w, h],
            clip: NO_CLIP,
            fade: [0; 4],
        }
    }

    fn count_switches(items: &[ScheduledDrawPayload], is_lcd_pass: bool) -> usize {
        let mut prev = None;
        let mut switches = 0;
        for &p in items {
            let tag = match p {
                ScheduledDrawPayload::Wide { slot, .. } => (0u8, slot as u8, 0u8),
                ScheduledDrawPayload::Compact { is_lcd, unfaded, .. } => {
                    (1u8, HoistKey::for_compact(is_lcd, is_lcd_pass, unfaded) as u8, 0u8)
                }
            };
            if prev != Some(tag) {
                switches += 1;
                prev = Some(tag);
            }
        }
        switches
    }

    #[test]
    fn disjoint_alternating_rect_and_compact_glyph_hoists_and_cuts_switches() {
        let mut sched = DisjointHoistScheduler::new();
        let mut out = Vec::new();
        // 8 pairwise-disjoint columns: [RectOpaque, CompactGrayUnfaded] * 8 = 16 draws.
        for i in 0..8u32 {
            let x = (i as f32) * 100.0;
            let rect_box = hoist_instance_bounds(&make_rect(x, 0.0, 30.0, 20.0));
            let glyph_box = hoist_instance_bounds(&make_glyph(x + 40.0, 0.0, 30.0, 20.0));
            sched.push(
                ScheduledDraw::new(
                    ScheduledDrawPayload::Wide { start: i * 10, end: i * 10 + 1, slot: RunPipeline::PinnedRectOpaque },
                    Some(HoistKey::RectOpaque),
                    rect_box,
                ),
                &mut |p| out.push(p),
            );
            sched.push(
                ScheduledDraw::new(
                    ScheduledDrawPayload::Compact {
                        wide_start: i * 10 + 1,
                        wide_end: i * 10 + 10,
                        compact_start: i * 9,
                        compact_end: (i + 1) * 9,
                        style_block: 0,
                        is_lcd: false,
                        unfaded: true,
                    },
                    Some(HoistKey::CompactGrayUnfaded),
                    glyph_box,
                ),
                &mut |p| out.push(p),
            );
        }
        sched.finish(&mut |p| out.push(p));

        assert_eq!(out.len(), 16, "must emit every single draw without skipping or duplicating");
        assert_eq!(count_switches(&out, false), 2, "16 alternating disjoint draws collapse to 2 pipeline binds");
        // Verify first 8 are all RectOpaque, last 8 are all Compact with intact compact ranges.
        for (idx, &p) in out[..8].iter().enumerate() {
            assert_eq!(
                p,
                ScheduledDrawPayload::Wide {
                    start: (idx as u32) * 10,
                    end: (idx as u32) * 10 + 1,
                    slot: RunPipeline::PinnedRectOpaque,
                }
            );
        }
        for (idx, &p) in out[8..].iter().enumerate() {
            let i = idx as u32;
            assert_eq!(
                p,
                ScheduledDrawPayload::Compact {
                    wide_start: i * 10 + 1,
                    wide_end: i * 10 + 10,
                    compact_start: i * 9,
                    compact_end: (i + 1) * 9,
                    style_block: 0,
                    is_lcd: false,
                    unfaded: true,
                }
            );
        }
    }

    #[test]
    fn side_by_side_chips_hoist_rects_while_keeping_every_text_over_its_badge() {
        let mut sched = DisjointHoistScheduler::new();
        let mut out = Vec::new();
        // 4 chips side-by-side: within each chip, glyph overlaps its own badge rect;
        // across chips, chip i and chip j are strictly disjoint.
        for i in 0..4u32 {
            let x = (i as f32) * 120.0;
            let badge = hoist_instance_bounds(&make_rect(x, 10.0, 80.0, 24.0));
            let label = hoist_instance_bounds(&make_glyph(x + 8.0, 14.0, 64.0, 16.0));
            sched.push(
                ScheduledDraw::new(
                    ScheduledDrawPayload::Wide { start: i * 2, end: i * 2 + 1, slot: RunPipeline::PinnedRectFast },
                    Some(HoistKey::RectFast),
                    badge,
                ),
                &mut |p| out.push(p),
            );
            sched.push(
                ScheduledDraw::new(
                    ScheduledDrawPayload::Wide { start: i * 2 + 1, end: i * 2 + 2, slot: RunPipeline::PinnedGlyphAtlas },
                    Some(HoistKey::GlyphAtlas),
                    label,
                ),
                &mut |p| out.push(p),
            );
        }
        sched.finish(&mut |p| out.push(p));

        assert_eq!(out.len(), 8);
        assert_eq!(count_switches(&out, false), 2);
        // Every chip's badge (2*i) must still precede its label (2*i + 1).
        for i in 0..4u32 {
            let badge_pos = out.iter().position(|p| matches!(p, ScheduledDrawPayload::Wide { start, .. } if *start == i * 2)).unwrap();
            let label_pos = out.iter().position(|p| matches!(p, ScheduledDrawPayload::Wide { start, .. } if *start == i * 2 + 1)).unwrap();
            assert!(badge_pos < label_pos, "chip {i} badge must paint before its overlapping label");
        }
    }

    #[test]
    fn directly_overlapping_rect_glyph_rect_never_reorders() {
        let mut sched = DisjointHoistScheduler::new();
        let mut out = Vec::new();
        let badge = hoist_instance_bounds(&make_rect(10.0, 10.0, 100.0, 30.0));
        let label = hoist_instance_bounds(&make_glyph(20.0, 16.0, 80.0, 18.0));
        let overlay = hoist_instance_bounds(&make_rect(50.0, 12.0, 40.0, 24.0));
        let draws = [
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectFast },
                Some(HoistKey::RectFast),
                badge,
            ),
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide { start: 1, end: 9, slot: RunPipeline::PinnedGlyphAtlas },
                Some(HoistKey::GlyphAtlas),
                label,
            ),
            ScheduledDraw::new(
                ScheduledDrawPayload::Wide { start: 9, end: 10, slot: RunPipeline::PinnedRectFast },
                Some(HoistKey::RectFast),
                overlay,
            ),
        ];
        for d in draws {
            sched.push(d, &mut |p| out.push(p));
        }
        sched.finish(&mut |p| out.push(p));
        assert_eq!(out, vec![draws[0].payload, draws[1].payload, draws[2].payload]);
    }

    #[test]
    fn same_pipeline_overlap_prevents_hoisting_past_blocked_earlier_rect() {
        // R0 -> G0 -> R1 -> R2 where R1 overlaps G0 and R2 overlaps R1 (even though R2 is disjoint from G0).
        let mut sched = DisjointHoistScheduler::new();
        let mut out = Vec::new();
        let r0 = hoist_instance_bounds(&make_rect(0.0, 0.0, 20.0, 20.0));
        let g0 = hoist_instance_bounds(&make_glyph(100.0, 0.0, 40.0, 20.0));
        let r1 = hoist_instance_bounds(&make_rect(110.0, 0.0, 60.0, 20.0)); // overlaps g0 AND r2
        let r2 = hoist_instance_bounds(&make_rect(160.0, 0.0, 40.0, 20.0)); // disjoint from g0, overlaps r1
        assert!(boxes_strictly_disjoint(g0.unwrap(), r2.unwrap()));
        assert!(!boxes_strictly_disjoint(r1.unwrap(), r2.unwrap()));
        let draws = [
            ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque }, Some(HoistKey::RectOpaque), r0),
            ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::PinnedGlyphAtlas }, Some(HoistKey::GlyphAtlas), g0),
            ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque }, Some(HoistKey::RectOpaque), r1),
            ScheduledDraw::new(ScheduledDrawPayload::Wide { start: 3, end: 4, slot: RunPipeline::PinnedRectOpaque }, Some(HoistKey::RectOpaque), r2),
        ];
        for d in draws {
            sched.push(d, &mut |p| out.push(p));
        }
        sched.finish(&mut |p| out.push(p));
        assert_eq!(out, vec![draws[0].payload, draws[1].payload, draws[2].payload, draws[3].payload]);
    }

    #[test]
    fn invalid_rotated_slanted_and_barrier_kinds_fail_closed() {
        let mut rotated = make_glyph(10.0, 10.0, 12.0, 16.0);
        rotated.params[0] = 0.5;
        assert!(hoist_instance_bounds(&rotated).is_none());

        let mut slanted = make_rect(10.0, 10.0, 40.0, 20.0);
        slanted.uv = [0.0, 0.0, 0.0, -4.0];
        assert!(hoist_instance_bounds(&slanted).is_none());

        let mut nan_rect = make_rect(f32::NAN, 10.0, 40.0, 20.0);
        assert!(hoist_instance_bounds(&nan_rect).is_none());
        nan_rect.rect[0] = 10.0;
        nan_rect.params[2] = -1.0;
        assert!(hoist_instance_bounds(&nan_rect).is_none());

        // Non-finite uv (glyph), fill, and border (rect & glyph) must fail closed and act as barriers.
        let mut bad_uv_glyph = make_glyph(10.0, 10.0, 12.0, 16.0);
        bad_uv_glyph.uv[0] = f32::NAN;
        assert!(hoist_instance_bounds(&bad_uv_glyph).is_none());
        bad_uv_glyph.uv[0] = 0.0;
        bad_uv_glyph.fill[0] = f32::INFINITY;
        assert!(hoist_instance_bounds(&bad_uv_glyph).is_none());
        bad_uv_glyph.fill[0] = 1.0;
        bad_uv_glyph.border[3] = f32::NEG_INFINITY;
        assert!(hoist_instance_bounds(&bad_uv_glyph).is_none());

        let mut bad_style_rect = make_rect(10.0, 10.0, 40.0, 20.0);
        bad_style_rect.fill[3] = f32::NAN;
        assert!(hoist_instance_bounds(&bad_style_rect).is_none());
        bad_style_rect.fill[3] = 1.0;
        bad_style_rect.border[0] = f32::INFINITY;
        assert!(hoist_instance_bounds(&bad_style_rect).is_none());

        // Non-finite glyph UV in the middle of disjoint rects disables hoisting across it.
        let mut bad_sched = DisjointHoistScheduler::new();
        let mut bad_out = Vec::new();
        let mut bad_mid = make_glyph(100.0, 0.0, 16.0, 16.0);
        bad_mid.uv[1] = f32::NAN;
        let bad_stream = [
            make_rect(0.0, 0.0, 20.0, 20.0),
            bad_mid,
            make_rect(200.0, 0.0, 20.0, 20.0),
        ];
        let src = BoundsSource::Instances(&bad_stream);
        let b0 = ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque },
            Some(HoistKey::RectOpaque),
            src.range_bounds(0..1),
        );
        let b1 = ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::PinnedGlyphAtlas },
            Some(HoistKey::GlyphAtlas),
            src.range_bounds(1..2),
        );
        let b2 = ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque },
            Some(HoistKey::RectOpaque),
            src.range_bounds(2..3),
        );
        assert!(b1.hoist_key.is_none(), "non-finite UV must downgrade to barrier");
        for d in [b0, b1, b2] {
            bad_sched.push(d, &mut |p| bad_out.push(p));
        }
        bad_sched.finish(&mut |p| bad_out.push(p));
        assert_eq!(bad_out, vec![b0.payload, b1.payload, b2.payload]);

        let mut shadow = make_rect(10.0, 10.0, 40.0, 20.0);
        shadow.params[1] = KIND_SHADOW;
        assert!(hoist_instance_bounds(&shadow).is_none());

        let mut img = make_rect(10.0, 10.0, 40.0, 20.0);
        img.params[1] = KIND_IMAGE;
        assert!(hoist_instance_bounds(&img).is_none());

        // Touching edges (gap = 0 px) must NOT be treated as disjoint because of +1 px AA apron.
        let left = hoist_instance_bounds(&make_rect(0.0, 0.0, 50.0, 20.0)).unwrap();
        let right = hoist_instance_bounds(&make_glyph(50.0, 0.0, 20.0, 20.0)).unwrap();
        assert!(!boxes_strictly_disjoint(left, right));

        // Barrier between disjoint rects flushes the window and blocks hoisting across it.
        let mut sched = DisjointHoistScheduler::new();
        let mut out = Vec::new();
        let d0 = ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 0, end: 1, slot: RunPipeline::PinnedRectOpaque },
            Some(HoistKey::RectOpaque),
            hoist_instance_bounds(&make_rect(0.0, 0.0, 20.0, 20.0)),
        );
        let barrier = ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 1, end: 2, slot: RunPipeline::PinnedShadow },
            None,
            None,
        );
        let d2 = ScheduledDraw::new(
            ScheduledDrawPayload::Wide { start: 2, end: 3, slot: RunPipeline::PinnedRectOpaque },
            Some(HoistKey::RectOpaque),
            hoist_instance_bounds(&make_rect(200.0, 0.0, 20.0, 20.0)),
        );
        for d in [d0, barrier, d2] {
            sched.push(d, &mut |p| out.push(p));
        }
        sched.finish(&mut |p| out.push(p));
        assert_eq!(out, vec![d0.payload, barrier.payload, d2.payload]);
    }

    #[test]
    fn run_bounds_fallback_matches_shadow_and_fails_closed_on_invalid_instance() {
        let instances = vec![
            make_rect(0.0, 0.0, 30.0, 20.0),
            make_glyph(80.0, 0.0, 20.0, 16.0),
            make_rect(160.0, 0.0, 30.0, 20.0),
        ];
        let kinds: Vec<RunKind> = instances.iter().map(RunKind::of).collect();
        let mut rbs = Vec::new();
        build_run_bounds(&kinds, &instances, &mut rbs);
        assert_eq!(rbs.len(), 3);
        for idx in 0..3u32 {
            assert_eq!(
                BoundsSource::RunBounds(&rbs).range_bounds(idx..idx + 1),
                BoundsSource::Instances(&instances).range_bounds(idx..idx + 1),
            );
        }

        // Invalid rotated glyph in a run fails closed.
        let mut bad = instances.clone();
        bad[1].params[0] = 0.25;
        build_run_bounds(&kinds, &bad, &mut rbs);
        assert!(BoundsSource::RunBounds(&rbs).range_bounds(1..2).is_none());
        assert!(BoundsSource::RunBounds(&rbs).range_bounds(0..1).is_some());
    }
}