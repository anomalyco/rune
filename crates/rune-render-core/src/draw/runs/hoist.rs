#![forbid(unsafe_code)]
//! Bounded-lookahead, 0-LSB disjoint `Rect`/`Glyph` draw-run hoisting within flat depth-0 spans.
//!
//! When a barrier-free depth-0 visible span alternates between `Rect` (`RectOpaque` / `RectFast` /
//! `Rect` / pure `Rect`/`Glyph` uber `General`) and `Glyph` (`GlyphCompact*` / `GlyphLcdAtlas` /
//! wide `PinnedGlyph*`) draws whose expanded device-pixel screen bounding boxes (`+1.0 px` AA
//! apron) are strictly pairwise disjoint, consecutive same-pipeline draws are scheduled
//! back-to-back within a fixed 8-run stack lookahead window and contiguous post-hoist runs are
//! coalesced — cutting `SetPipelineState`, vertex-buffer, style-block, and `draw` calls without
//! rewriting any vertex or instance buffer and preserving exact 0-LSB GPU output.
//!
//! Any overlapping pair, non-finite coordinate, rotated glyph, slanted rect, negative feather,
//! non-`Rect`/`Glyph` primitive (`Shadow`, `Image`, `Triangle`, `Other`, `Unknown`), or absent
//! bounds fails closed and preserves exact painter order.

use std::ops::Range;

use super::{RunKind, RunPipeline};
use crate::upload::occlude::all_instance_floats_finite;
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
    General,
    CompactGray,
    CompactGrayUnfaded,
    CompactLcd,
    CompactLcdUnfaded,
    CompactLcdGray,
}

impl HoistKey {
    /// Resolves the hoist key for a wide-buffer draw `(slot, range)` against `kinds`, or `None`
    /// if the draw is a non-`Rect`/`Glyph` barrier (`Shadow`, `Image`, `Triangle`, `Other`,
    /// `Unknown`, or mixed/unknown LCD fallback).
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
            RunPipeline::General => {
                slice.iter().all(|k| k.is_rect() || k.is_glyph()).then_some(Self::General)
            }
            RunPipeline::PinnedShadow
            | RunPipeline::PinnedImage
            | RunPipeline::PinnedImageFast
            | RunPipeline::PinnedTriangle
            | RunPipeline::PinnedGradient => None,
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
/// (24 B/run), shared across both `Baseline::Shadow` and `Baseline::Hashes`.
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
        | RunKind::Gradient
        | RunKind::GradientLarge
        | RunKind::Other
        | RunKind::Unknown => None,
    }
}

/// Returns `true` when `kinds` contains at least two maximal contiguous `Rect`/`Glyph`
/// hoist-group runs (so draw-time hoisting could compare or reorder runs).
#[inline]
pub fn has_multiple_hoist_runs(kinds: &[RunKind]) -> bool {
    let Some((&first, rest)) = kinds.split_first() else {
        return false;
    };
    let Some(diff) = rest.iter().position(|&k| k != first) else {
        return false;
    };
    let mut prev = hoist_group(first);
    let mut runs = u8::from(prev.is_some());
    for &kind in &rest[diff..] {
        let g = hoist_group(kind);
        if g != prev {
            prev = g;
            if g.is_some() {
                runs += 1;
                if runs > 1 {
                    return true;
                }
            }
        }
    }
    false
}

/// Conservative expanded device-pixel screen bounds `[x0, y0, x1, y1]` enclosing every pixel that
/// a `Kind::Rect` or `Kind::Glyph` instance may touch (with [`HOIST_AA_APRON_PX`] on all four
/// sides), or `None` to fail closed on any non-finite, rotated, slanted, negative-size,
/// negative-gamma, malformed-`radii` glyph, or non-`Rect`/`Glyph` instance.
#[inline]
pub fn hoist_instance_bounds(inst: &Instance) -> Option<[f32; 4]> {
    let kind = inst.kind()?;
    if !all_instance_floats_finite(inst) || inst.rect[2] < 0.0 || inst.rect[3] < 0.0 {
        return None;
    }
    match kind {
        Kind::Rect => {
            if inst.params[2] < 0.0 || (inst.uv[2] == 0.0 && inst.uv[3] < 0.0) {
                return None;
            }
        }
        Kind::Glyph => {
            // Finiteness of every `Instance` field (including `radii` and `params`) is verified
            // above; keep comparisons positive so any `NaN` still fails closed.
            if !(inst.params[0] == 0.0 && inst.params[3] >= 0.0 && inst.radii[3] >= 0.0) {
                return None;
            }
            let valid_radii = if inst.radii[3] > 0.0 {
                // Windfoil outline (`radii = [pen.x, pen.y, scale, zoom]`): allow any finite pen
                // (`pen.x` routinely exceeds `FLAG_ON_THRESHOLD`) and non-negative scale.
                inst.radii[2] >= 0.0
            } else {
                // Atlas glyph (`radii[3] == 0.0`): plain grayscale (`0.0`) or subpixel LCD mask
                // (`> FLAG_ON_THRESHOLD`) matching `outline.wgsl` `lcd_mask`, zeroed unused lanes.
                (inst.radii[0] == 0.0 || inst.radii[0] > shader_consts::FLAG_ON_THRESHOLD)
                    && inst.radii[1] == 0.0
                    && inst.radii[2] == 0.0
            };
            if !valid_radii {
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

#[inline]
fn scan_hoist_group(
    kinds: &[RunKind],
    instances: &[Instance],
    i: &mut usize,
    group: u8,
    mut acc: [f32; 4],
    mut valid: bool,
) -> ([f32; 4], bool) {
    while *i < kinds.len() && hoist_group(kinds[*i]) == Some(group) {
        if valid {
            if let Some(b) = hoist_instance_bounds(&instances[*i]) {
                acc = union_boxes(acc, b);
            } else {
                valid = false;
            }
        }
        *i += 1;
    }
    (acc, valid)
}

fn build_run_bounds_tail(
    kinds: &[RunKind],
    instances: &[Instance],
    mut i: usize,
    out: &mut Vec<RunBound>,
) {
    while i < kinds.len() {
        let Some(g) = hoist_group(kinds[i]) else {
            i += 1;
            continue;
        };
        let start = i;
        let (acc, valid) = scan_hoist_group(kinds, instances, &mut i, g, [0.0f32; 4], true);
        out.push(RunBound {
            start: start as u32,
            end: i as u32,
            bounds: if valid { acc } else { [f32::NAN; 4] },
        });
    }
}

/// Populates `out` with one [`RunBound`] per maximal contiguous `Rect`/`Glyph` hoist group.
pub fn build_run_bounds(kinds: &[RunKind], instances: &[Instance], out: &mut Vec<RunBound>) {
    out.clear();
    let n = kinds.len().min(instances.len());
    build_run_bounds_tail(&kinds[..n], &instances[..n], 0, out);
}

/// Incrementally updates `out` from `first_changed..kinds.len().min(instances.len())`, reusing
/// maximal [`RunBound`]s covering the unchanged prefix `[0..first_changed)` when `out` matches
/// `prev_len` prior instances. Falls back to [`build_run_bounds`] when `first_changed == 0` or
/// bounds cannot be reconciled, and produces the exact same output as [`build_run_bounds`].
pub fn build_run_bounds_from(
    kinds: &[RunKind],
    instances: &[Instance],
    first_changed: usize,
    prev_len: usize,
    out: &mut Vec<RunBound>,
) {
    let n = kinds.len().min(instances.len());
    let Ok(fc) = u32::try_from(first_changed) else {
        build_run_bounds(kinds, instances, out);
        return;
    };
    if first_changed == 0
        || first_changed > prev_len
        || first_changed > n
        || out.last().is_some_and(|rb| rb.end as usize > prev_len)
    {
        build_run_bounds(kinds, instances, out);
        return;
    }
    let (kinds, instances) = (&kinds[..n], &instances[..n]);
    let keep = out.partition_point(|rb| rb.end <= fc);
    let mut i = match out.get(keep) {
        Some(rb) if rb.start < fc => rb.start as usize,
        _ => first_changed,
    };
    out.truncate(keep);
    if out
        .last()
        .is_some_and(|prev| prev.start >= prev.end || prev.end as usize > i)
    {
        build_run_bounds(kinds, instances, out);
        return;
    }
    if i > 0
        && i < n
        && let Some(prev) = out.last_mut()
        && prev.end as usize == i
        && let Some(g) = hoist_group(kinds[i])
        && hoist_group(kinds[i - 1]) == Some(g)
    {
        let (acc, valid) = scan_hoist_group(
            kinds,
            instances,
            &mut i,
            g,
            prev.bounds,
            !prev.bounds[0].is_nan(),
        );
        prev.end = i as u32;
        prev.bounds = if valid { acc } else { [f32::NAN; 4] };
    }
    build_run_bounds_tail(kinds, instances, i, out);
}

/// Read-only bounding-box provider for draw-time hoisting: prefers compact precomputed
/// [`RunBound`]s whenever valid for the current instances (both `Baseline::Shadow` and
/// `Baseline::Hashes`), falling back to exact shadow `Instance`s when [`RunBound`]s are absent.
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

/// Deferred-resolution state for [`DisjointHoistScheduler::push_lazy`] /
/// [`DisjointHoistScheduler::finish_lazy`].
#[derive(Clone, Copy, Debug)]
enum LazyBuffer {
    Empty,
    One(ScheduledDrawPayload),
    Two(ScheduledDrawPayload, ScheduledDrawPayload),
    Materialized,
}

/// Fixed-size stack lookahead scheduler that reorders strictly pairwise-disjoint same-pipeline
/// `Rect`/`Glyph` runs consecutively within [`HOIST_LOOKAHEAD`] runs, failing closed on any
/// overlap or barrier.
pub struct DisjointHoistScheduler {
    window: [ScheduledDraw; HOIST_LOOKAHEAD],
    len: usize,
    last_key: Option<HoistKey>,
    last_style_block: Option<u32>,
    lazy: LazyBuffer,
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
            lazy: LazyBuffer::Empty,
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

    /// Feeds one painter-order draw into the scheduler while deferring `resolve` (key and bounds
    /// scanning) until a third draw arrives in the current interval.
    ///
    /// Starting from an empty window with `last_key == None`, any 1- or 2-draw sequence emits in
    /// exact painter order regardless of barrier/hoist pairing, overlap, or `style_block`. On the
    /// third draw, all three payloads resolve in painter order and replay through [`Self::push`],
    /// and subsequent draws resolve immediately until [`Self::finish_lazy`].
    ///
    /// Do not interleave eager [`Self::push`] or [`Self::finish`] before [`Self::finish_lazy`].
    /// If the scheduler already holds buffered items or a carried `last_key` from an earlier eager
    /// call, `push_lazy` materializes and resolves immediately instead of deferring.
    #[inline]
    pub fn push_lazy(
        &mut self,
        payload: ScheduledDrawPayload,
        resolve: &mut impl FnMut(ScheduledDrawPayload) -> ScheduledDraw,
        emit: &mut impl FnMut(ScheduledDrawPayload),
    ) {
        match self.lazy {
            LazyBuffer::Empty if self.len == 0 && self.last_key.is_none() => {
                self.lazy = LazyBuffer::One(payload);
            }
            LazyBuffer::One(first) => {
                debug_assert!(self.len == 0 && self.last_key.is_none());
                self.lazy = LazyBuffer::Two(first, payload);
            }
            LazyBuffer::Two(first, second) => {
                debug_assert!(self.len == 0 && self.last_key.is_none());
                self.lazy = LazyBuffer::Materialized;
                self.push(resolve(first), emit);
                self.push(resolve(second), emit);
                self.push(resolve(payload), emit);
            }
            LazyBuffer::Empty | LazyBuffer::Materialized => {
                self.lazy = LazyBuffer::Materialized;
                self.push(resolve(payload), emit);
            }
        }
    }

    /// Emits all remaining draws from a [`Self::push_lazy`] interval and resets the deferred
    /// buffer and `last_key`/`last_style_block` carry-over for clean scheduler reuse.
    #[inline]
    pub fn finish_lazy(&mut self, emit: &mut impl FnMut(ScheduledDrawPayload)) {
        let lazy = self.lazy;
        self.lazy = LazyBuffer::Empty;
        match lazy {
            LazyBuffer::One(first) => {
                debug_assert!(self.len == 0 && self.last_key.is_none());
                emit(first);
            }
            LazyBuffer::Two(first, second) => {
                debug_assert!(self.len == 0 && self.last_key.is_none());
                emit(first);
                emit(second);
            }
            LazyBuffer::Empty | LazyBuffer::Materialized => {
                self.finish(emit);
            }
        }
        self.last_key = None;
        self.last_style_block = None;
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

/// Merges two adjacent post-hoist [`ScheduledDrawPayload`] items when they share the exact same
/// GPU pipeline, vertex buffer, and style block with strictly contiguous vertex-instance ranges.
///
/// - `Compact`: merges iff `a.compact_end == b.compact_start`, `style_block`, `is_lcd`, and
///   `unfaded` all match. The merged `wide_start..wide_end` is only the bounding span and may
///   cross interleaved non-glyph wide indices, so callers must record per-logical-segment
///   telemetry before coalescing.
/// - `Wide`: merges iff `a.end == b.start`, `slot == b.slot`, and `slot != RunPipeline::Lcd`
///   (preventing mismatched `LcdAtlas` vs `LcdUber` pipelines under `RunPipeline::Lcd`).
#[inline]
pub fn try_merge_contiguous(
    a: ScheduledDrawPayload,
    b: ScheduledDrawPayload,
) -> Option<ScheduledDrawPayload> {
    match (a, b) {
        (
            ScheduledDrawPayload::Compact {
                wide_start,
                compact_start,
                compact_end,
                style_block,
                is_lcd,
                unfaded,
                ..
            },
            ScheduledDrawPayload::Compact {
                wide_end,
                compact_start: next_start,
                compact_end: next_end,
                style_block: next_style_block,
                is_lcd: next_is_lcd,
                unfaded: next_unfaded,
                ..
            },
        ) if compact_end == next_start
            && style_block == next_style_block
            && is_lcd == next_is_lcd
            && unfaded == next_unfaded =>
        {
            Some(ScheduledDrawPayload::Compact {
                wide_start,
                wide_end,
                compact_start,
                compact_end: next_end,
                style_block,
                is_lcd,
                unfaded,
            })
        }
        (
            ScheduledDrawPayload::Wide { start, end, slot },
            ScheduledDrawPayload::Wide { start: next_start, end: next_end, slot: next_slot },
        ) if end == next_start && slot == next_slot && slot != RunPipeline::Lcd => {
            Some(ScheduledDrawPayload::Wide { start, end: next_end, slot })
        }
        _ => None,
    }
}

/// Zero-allocation 1-slot post-hoist coalescer that folds adjacent contiguous same-pipeline draws
/// into a single GPU `draw` call without rewriting any vertex or instance buffer.
#[derive(Clone, Copy, Debug, Default)]
pub struct ContiguousDrawCoalescer {
    pending: Option<ScheduledDrawPayload>,
}

impl ContiguousDrawCoalescer {
    #[inline]
    pub const fn new() -> Self {
        Self { pending: None }
    }

    /// Feeds one scheduled draw into the 1-slot coalescer. Returns the previous pending draw when
    /// `next` cannot merge into it, or `None` when `next` was buffered or folded into `pending`.
    #[inline]
    pub fn push(&mut self, next: ScheduledDrawPayload) -> Option<ScheduledDrawPayload> {
        match self.pending {
            Some(prev) => match try_merge_contiguous(prev, next) {
                Some(merged) => {
                    self.pending = Some(merged);
                    None
                }
                None => self.pending.replace(next),
            },
            None => {
                self.pending = Some(next);
                None
            }
        }
    }

    /// Drains the final pending draw, if any.
    #[inline]
    pub fn finish(&mut self) -> Option<ScheduledDrawPayload> {
        self.pending.take()
    }
}

#[cfg(test)]
#[path = "hoist_tests.rs"]
mod tests;
