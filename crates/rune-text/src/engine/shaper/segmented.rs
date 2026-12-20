//! Incremental dirty-span shaping, reuse, and fail-closed boundary verification for mixed
//! plain-ASCII runs ([`SegmentedAsciiScratch`]).

#![forbid(unsafe_code)]

#[path = "span_cache.rs"]
mod span_cache;

use std::ops::Range;

use rune_core::zeroize::{Zeroize, Zeroizing};
use rune_font::{
    BufferClusterLevel, Direction, Feature, GlyphInfo, GlyphPosition, Language, ShapeOptions,
    ShapePlan, Shaper as FontShaper, Tag, UnicodeBuffer,
};

use self::span_cache::{DirtySpanCache, ShapedSpan, verify_closed_span_guards};
use super::super::ascii_table::segment::{INLINE_DIRTY_SPANS, MAX_CLOSED_SPAN_LEN, MAX_DIRTY_SPANS};
use super::super::ascii_table::{ASCII_START, AsciiShapeTable, SegmentPlan, reserve_ascii_edit_headroom};
use super::cache::{LookupKey as _, PlanKey, PlanKeyRef};

/// Retained-capacity ceiling for segmented ASCII dirty-glyph scratch once oversized work subsides.
pub(super) const SEG_SCRATCH_SHRINK_CAP: usize = 4_096;

/// Consecutive `<= SEG_SCRATCH_SHRINK_CAP`-char shaping calls before shrinking oversized scratch.
pub(super) const SEG_OVERSIZED_QUIET_LIMIT: u8 = 32;
#[cfg(test)] pub(super) const CACHED_SPAN_BYTES: usize = std::mem::size_of::<CachedDirtySpan>();

const MAX_RETAINED_DIRTY_BYTES: usize = 256 * 1024;
const MAX_MID_SPLICE_SPANS: usize = 32;
const SHORT_LABEL_MAX_DIRTY_BYTES: usize = 512;
const CONTEXT_LEN: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq)]
struct SpanContext {
    pre: [u32; CONTEXT_LEN],
    post: [u32; CONTEXT_LEN],
    pre_len: u8,
    post_len: u8,
    has_left_guard: bool,
    right_seam_byte: Option<u8>,
}

impl Zeroize for SpanContext {
    fn zeroize(&mut self) {
        self.pre.zeroize();
        self.post.zeroize();
        self.pre_len.zeroize();
        self.post_len.zeroize();
        self.has_left_guard = false;
        if let Some(b) = &mut self.right_seam_byte {
            b.zeroize();
        }
        self.right_seam_byte = None;
    }
}

fn fill_codepoints(iter: impl Iterator<Item = char>, dst: &mut [u32; CONTEXT_LEN]) -> u8 {
    let mut len = 0_u8;
    for (i, ch) in iter.take(CONTEXT_LEN).enumerate() {
        dst[i] = u32::from(ch);
        len = (i + 1) as u8;
    }
    len
}

impl SpanContext {
    fn compute(ctx: &SegmentedShapeCtx<'_, '_>, d_start: usize, d_end: usize) -> Self {
        let run_bytes = ctx.run_bytes();
        let base = ctx.byte_range.start;
        let (abs_start, abs_end) = (base + d_start, base + d_end);
        let (mut pre, mut post) = ([0_u32; CONTEXT_LEN], [0_u32; CONTEXT_LEN]);
        let (pre_len, post_len) = if ctx.text_is_plain_ascii {
            let all = ctx.text.as_bytes();
            let pre_n = abs_start.min(CONTEXT_LEN);
            let post_n = (all.len() - abs_end).min(CONTEXT_LEN);
            for (i, slot) in pre.iter_mut().take(pre_n).enumerate() {
                *slot = u32::from(all[abs_start - 1 - i]);
            }
            for (i, slot) in post.iter_mut().take(post_n).enumerate() {
                *slot = u32::from(all[abs_end + i]);
            }
            (pre_n as u8, post_n as u8)
        } else {
            (
                fill_codepoints(ctx.text[..abs_start].chars().rev(), &mut pre),
                fill_codepoints(ctx.text[abs_end..].chars(), &mut post),
            )
        };
        Self {
            pre,
            post,
            pre_len,
            post_len,
            has_left_guard: d_start > 0,
            right_seam_byte: (d_end < run_bytes.len()).then(|| run_bytes[d_end]),
        }
    }
}

#[derive(Clone, Copy)]
struct CachedDirtySpan {
    text_end: u32,
    glyph_end: u32,
    ctx: SpanContext,
}

impl Zeroize for CachedDirtySpan {
    fn zeroize(&mut self) {
        self.text_end.zeroize();
        self.glyph_end.zeroize();
        self.ctx.zeroize();
    }
}

struct RetainedSegmentedRun {
    plan_key: PlanKey,
    font_size_bits: u32,
    segment_guard: u8,
}

/// Borrowed per-run inputs for [`SegmentedAsciiScratch::try_shape`].
pub(super) struct SegmentedShapeCtx<'a, 'f> {
    pub(super) text: &'a str,
    pub(super) text_is_plain_ascii: bool,
    pub(super) byte_range: Range<usize>,
    pub(super) font_size: f32,
    pub(super) direction: Direction,
    pub(super) hb_script: Tag,
    pub(super) language: Option<&'a Language>,
    pub(super) features: &'a [Feature],
    pub(super) harf_shaper: &'a FontShaper<'f>,
    pub(super) shaper_plan: &'a ShapePlan,
    pub(super) table: &'a AsciiShapeTable,
}

impl<'a> SegmentedShapeCtx<'a, '_> {
    #[inline]
    fn run_bytes(&self) -> &'a [u8] {
        &self.text.as_bytes()[self.byte_range.clone()]
    }
}

type RetainedTarget<'a> = (&'a mut Vec<u8>, &'a mut Vec<CachedDirtySpan>, usize, usize);

struct SplicePayload<'a> {
    infos: &'a [GlyphInfo],
    positions: &'a [GlyphPosition],
    bytes: &'a [u8],
    spans: &'a [CachedDirtySpan],
}

struct ShapeRunner<'r, 'a, 'f> {
    ctx: &'r SegmentedShapeCtx<'a, 'f>,
    guard: usize,
    buffer: Option<UnicodeBuffer>,
    peak_buffer_chars: &'r mut usize,
    shaper_grew: &'r mut bool,
    harf_calls: usize,
    harf_bytes: usize,
    cache_hits: usize,
}

impl ShapeRunner<'_, '_, '_> {
    fn into_buffer(self) -> UnicodeBuffer {
        self.buffer.unwrap_or_default()
    }

    fn shape_one(
        &mut self, d_start: usize, d_end: usize, is_closed: bool, need_ctx: bool,
        mut span_cache: Option<&mut DirtySpanCache>,
    ) -> Option<(SpanContext, ShapedSpan)> {
        let run_bytes = self.ctx.run_bytes();
        let span_bytes = &run_bytes[d_start..d_end];
        let d_len = span_bytes.len();
        let ctx = if !is_closed || need_ctx {
            SpanContext::compute(self.ctx, d_start, d_end)
        } else {
            SpanContext {
                pre: [0; CONTEXT_LEN], post: [0; CONTEXT_LEN], pre_len: 0, post_len: 0,
                has_left_guard: d_start > 0, right_seam_byte: (d_end < run_bytes.len()).then(|| run_bytes[d_end]),
            }
        };
        let fs_bits = self.ctx.font_size.to_bits();
        let cache_tid = (is_closed && d_len <= MAX_CLOSED_SPAN_LEN).then(|| self.ctx.table.id()).flatten();
        if let Some(tid) = cache_tid && let Some(sc) = span_cache.as_deref_mut()
            && let Some(hit) = sc.get(tid, fs_bits, span_bytes)
        {
            self.cache_hits = self.cache_hits.saturating_add(1);
            return Some((ctx, ShapedSpan::Cached(hit)));
        }
        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.clear();
        buffer.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        buffer.reserve(d_len);
        if d_len > *self.peak_buffer_chars {
            *self.peak_buffer_chars = d_len;
            *self.shaper_grew = true;
        }
        for (i, &b) in span_bytes.iter().enumerate() { buffer.add(char::from(b), i as u32); }
        // Must run after `buffer.add(...)` because `UnicodeBuffer::add` resets post-context.
        if !is_closed {
            buffer.set_pre_context_codepoints(&ctx.pre[..usize::from(ctx.pre_len)]);
            buffer.set_post_context_codepoints(&ctx.post[..usize::from(ctx.post_len)]);
        }
        buffer.set_direction(self.ctx.direction);
        buffer.set_script(self.ctx.hb_script);
        if let Some(&lang) = self.ctx.language { buffer.set_language(lang); }
        self.harf_calls = self.harf_calls.saturating_add(1);
        self.harf_bytes = self.harf_bytes.saturating_add(d_len);
        let gbuf = self.ctx.harf_shaper.shape(
            buffer,
            ShapeOptions::new().plan(Some(self.ctx.shaper_plan)).features(self.ctx.features).point_size(Some(self.ctx.font_size)),
        );
        let ok = if is_closed {
            verify_closed_span_guards(gbuf.glyph_infos(), gbuf.glyph_positions(), span_bytes, self.ctx.table)
        } else {
            verify_span_guards(gbuf.glyph_infos(), gbuf.glyph_positions(), run_bytes, d_start, d_end, self.ctx.table, self.guard)
        };
        if !ok { self.buffer = Some(gbuf.clear()); return None; }
        if let Some(tid) = cache_tid && let Some(sc) = span_cache {
            sc.insert(tid, fs_bits, span_bytes, gbuf.glyph_infos(), gbuf.glyph_positions());
        }
        Some((ctx, ShapedSpan::Fresh(gbuf)))
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_spans_into(
        &mut self, spans: &[(u32, u32)], closed_mask: u64, mut span_cache: Option<&mut DirtySpanCache>,
        dst_infos: &mut Vec<GlyphInfo>, dst_positions: &mut Vec<GlyphPosition>,
        mut dst_span_glyphs: Option<&mut Vec<(u32, u32, u32)>>, mut dst_retained: Option<RetainedTarget<'_>>,
    ) -> bool {
        let run_bytes = self.ctx.run_bytes();
        for (idx, &(s_u32, e_u32)) in spans.iter().enumerate() {
            let (d_start, d_end) = (s_u32 as usize, e_u32 as usize);
            let is_closed = idx < 64 && (closed_mask & (1_u64 << idx)) != 0;
            let Some((mut ctx, shaped)) = self.shape_one(d_start, d_end, is_closed, dst_retained.is_some(), span_cache.as_deref_mut()) else { return false; };
            let (infos, positions) = shaped.slices();
            let Some(local_end) = checked_u32_sum(dst_infos.len(), infos.len()) else {
                ctx.zeroize(); shaped.finish(&mut self.buffer); return false;
            };
            dst_infos.extend_from_slice(infos);
            dst_positions.extend_from_slice(positions);
            if let Some(last_pos) = dst_positions.last_mut() {
                apply_right_seam_delta(last_pos, run_bytes[d_end - 1], ctx.right_seam_byte, self.ctx.table);
            }
            if let Some(sg) = dst_span_glyphs.as_deref_mut() { sg.push((s_u32, e_u32, local_end)); }
            if let Some((bytes, cached, glyph_base, text_base)) = dst_retained.as_mut() {
                bytes.extend_from_slice(&run_bytes[d_start..d_end]);
                let (Some(glyph_end), Some(text_end)) = (
                    checked_u32_sum(*glyph_base, dst_infos.len()), checked_u32_sum(*text_base, bytes.len()),
                ) else {
                    ctx.zeroize(); shaped.finish(&mut self.buffer); return false;
                };
                cached.push(CachedDirtySpan { text_end, glyph_end, ctx });
            } else {
                ctx.zeroize();
            }
            shaped.finish(&mut self.buffer);
        }
        true
    }
}

/// Outcome of [`SegmentedAsciiScratch::try_shape`].
pub(super) enum SegmentedShapeResult {
    Retained,
    Transient {
        span_glyphs: Vec<(u32, u32, u32)>,
        glyph_infos: Vec<GlyphInfo>,
        glyph_positions: Vec<GlyphPosition>,
    },
    Fallback,
}

/// Reusable scratch and retained dirty-span cache for segmented plain-ASCII shaping.
pub(super) struct SegmentedAsciiScratch {
    glyph_infos: Vec<GlyphInfo>,
    glyph_positions: Vec<GlyphPosition>,
    span_glyphs: Vec<(u32, u32, u32)>,
    retained: Option<RetainedSegmentedRun>,
    cached_spans: Vec<CachedDirtySpan>,
    cached_bytes: Vec<u8>,
    span_cache: DirtySpanCache,
    oversized_quiet_runs: u8,
    reuse_enabled: bool,
    harf_calls: usize,
    harf_bytes: usize,
    reused_spans: usize,
}

impl Drop for SegmentedAsciiScratch {
    fn drop(&mut self) {
        self.clear_retained();
    }
}

impl SegmentedAsciiScratch {
    pub(super) const fn new() -> Self {
        Self {
            glyph_infos: Vec::new(),
            glyph_positions: Vec::new(),
            span_glyphs: Vec::new(),
            retained: None,
            cached_spans: Vec::new(),
            cached_bytes: Vec::new(),
            span_cache: DirtySpanCache::new(),
            oversized_quiet_runs: 0,
            reuse_enabled: true,
            harf_calls: 0,
            harf_bytes: 0,
            reused_spans: 0,
        }
    }

    pub(super) fn output(&self) -> (&[(u32, u32, u32)], &[GlyphInfo], &[GlyphPosition]) {
        (&self.span_glyphs, &self.glyph_infos, &self.glyph_positions)
    }
    pub(super) const fn harf_calls(&self) -> usize { self.harf_calls }
    pub(super) const fn harf_bytes(&self) -> usize { self.harf_bytes }
    pub(super) const fn reused_spans(&self) -> usize { self.reused_spans }
    #[cfg(test)] pub(super) fn dirty_caps(&self) -> (usize, usize, usize) { (self.glyph_infos.capacity(), self.glyph_positions.capacity(), self.cached_bytes.capacity()) }
    pub(super) fn set_reuse_enabled(&mut self, enabled: bool) {
        self.reuse_enabled = enabled;
        if !enabled { self.clear_retained(); self.span_cache.clear_and_shrink(); }
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.glyph_infos.capacity() * std::mem::size_of::<GlyphInfo>()
            + self.glyph_positions.capacity() * std::mem::size_of::<GlyphPosition>()
            + self.span_glyphs.capacity() * std::mem::size_of::<(u32, u32, u32)>()
            + self.cached_spans.capacity() * std::mem::size_of::<CachedDirtySpan>()
            + self.cached_bytes.capacity()
            + self.span_cache.retained_bytes()
            + self.retained.as_ref().map_or(0, |r| r.plan_key.heap_bytes())
    }

    pub(super) fn on_shape_text_start(&mut self, char_count: usize) {
        if char_count > SEG_SCRATCH_SHRINK_CAP {
            self.oversized_quiet_runs = 0;
        }
    }

    pub(super) fn on_shape_text_end(&mut self, char_count: usize) -> bool {
        if char_count <= SEG_SCRATCH_SHRINK_CAP && self.is_oversized() {
            self.oversized_quiet_runs = self.oversized_quiet_runs.saturating_add(1);
            if self.oversized_quiet_runs >= SEG_OVERSIZED_QUIET_LIMIT {
                return self.shrink_oversized();
            }
        }
        false
    }

    fn clear_retained_run(&mut self) {
        self.retained = None;
        self.cached_spans.zeroize();
        self.cached_bytes.zeroize();
    }

    pub(super) fn clear_retained(&mut self) {
        self.clear_retained_run();
        self.span_cache.clear_zeroize();
    }

    pub(super) fn clear_and_shrink(&mut self) {
        self.clear_retained();
        self.glyph_infos.clear(); self.glyph_infos.shrink_to(0);
        self.glyph_positions.clear(); self.glyph_positions.shrink_to(0);
        self.span_glyphs.clear(); self.span_glyphs.shrink_to(0);
        self.cached_spans.shrink_to(0); self.cached_bytes.shrink_to(0);
        self.span_cache.clear_and_shrink();
        self.oversized_quiet_runs = 0;
    }

    fn is_oversized(&self) -> bool {
        self.glyph_infos.capacity() > SEG_SCRATCH_SHRINK_CAP
            || self.glyph_positions.capacity() > SEG_SCRATCH_SHRINK_CAP
            || self.cached_bytes.capacity() > SEG_SCRATCH_SHRINK_CAP
            || self.cached_spans.capacity() > MAX_DIRTY_SPANS
            || self.span_glyphs.capacity() > MAX_DIRTY_SPANS
    }

    pub(super) fn shrink_oversized(&mut self) -> bool {
        if !self.is_oversized() {
            return false;
        }
        self.clear_retained();
        self.glyph_infos.clear();
        self.glyph_positions.clear();
        self.span_glyphs.clear();
        self.glyph_infos.shrink_to(SEG_SCRATCH_SHRINK_CAP);
        self.glyph_positions.shrink_to(SEG_SCRATCH_SHRINK_CAP);
        self.span_glyphs.shrink_to(MAX_DIRTY_SPANS);
        self.cached_spans.shrink_to(0); self.cached_bytes.shrink_to(0);
        self.span_cache.clear_and_shrink();
        self.oversized_quiet_runs = 0;
        true
    }

    fn is_retained_consistent(&self) -> bool {
        self.retained.is_some()
            && self.glyph_infos.len() == self.glyph_positions.len()
            && self.cached_spans.len() == self.span_glyphs.len()
            && self.cached_bytes.len() <= MAX_RETAINED_DIRTY_BYTES
            && self.cached_spans.last().is_some_and(|last| {
                last.text_end as usize == self.cached_bytes.len()
                    && last.glyph_end as usize == self.glyph_infos.len()
            })
    }

    fn cached_span_text_start(&self, idx: usize) -> usize {
        if idx == 0 { 0 } else { self.cached_spans[idx - 1].text_end as usize }
    }

    fn cached_span_glyph_start(&self, idx: usize) -> usize {
        if idx == 0 { 0 } else { self.cached_spans[idx - 1].glyph_end as usize }
    }

    fn span_matches(&self, prev_idx: usize, ctx_in: &SegmentedShapeCtx<'_, '_>, span: (u32, u32)) -> bool {
        let (d_start, d_end) = (span.0 as usize, span.1 as usize);
        let prev_start = self.cached_span_text_start(prev_idx);
        let prev_end = self.cached_spans[prev_idx].text_end as usize;
        self.cached_bytes[prev_start..prev_end] == ctx_in.run_bytes()[d_start..d_end]
            && self.cached_spans[prev_idx].ctx == SpanContext::compute(ctx_in, d_start, d_end)
    }

    fn rebuild_span_glyphs(&mut self, dirty_spans: &[(u32, u32)]) {
        self.span_glyphs.clear();
        self.span_glyphs.reserve(dirty_spans.len());
        for (&(s, e), cached) in dirty_spans.iter().zip(&self.cached_spans) {
            self.span_glyphs.push((s, e, cached.glyph_end));
        }
    }

    fn splice_retained(
        &mut self,
        dirty_spans: &[(u32, u32)],
        prefix: usize,
        suffix: usize,
        reused: usize,
        p: SplicePayload<'_>,
    ) -> Option<usize> {
        let m_prev = self.cached_spans.len();
        let (gs, ge) = (self.cached_span_glyph_start(prefix), self.cached_span_glyph_start(m_prev - suffix));
        let (ts, te) = (self.cached_span_text_start(prefix), self.cached_span_text_start(m_prev - suffix));
        let (old_mg, old_mt, new_mg, new_mt) = (ge - gs, te - ts, p.infos.len(), p.bytes.len());
        if checked_u32_sum(self.glyph_infos.len() - old_mg, new_mg).is_none()
            || checked_u32_sum(self.cached_bytes.len() - old_mt, new_mt).is_none()
        {
            return None;
        }
        replace_slice(&mut self.glyph_infos, gs, ge, p.infos);
        replace_slice(&mut self.glyph_positions, gs, ge, p.positions);
        replace_slice_zeroize(&mut self.cached_bytes, ts, te, p.bytes);
        replace_slice_zeroize(&mut self.cached_spans, prefix, m_prev - suffix, p.spans);
        if old_mt != new_mt || old_mg != new_mg {
            for span in &mut self.cached_spans[prefix + p.spans.len()..] {
                span.text_end = shift_u32(span.text_end, old_mt, new_mt);
                span.glyph_end = shift_u32(span.glyph_end, old_mg, new_mg);
            }
        }
        self.rebuild_span_glyphs(dirty_spans);
        self.reused_spans = self.reused_spans.saturating_add(reused);
        Some(gs)
    }

    fn finish_ok(&mut self, runner: ShapeRunner<'_, '_, '_>) -> (SegmentedShapeResult, UnicodeBuffer) {
        self.harf_calls = self.harf_calls.saturating_add(runner.harf_calls);
        self.harf_bytes = self.harf_bytes.saturating_add(runner.harf_bytes);
        self.reused_spans = self.reused_spans.saturating_add(runner.cache_hits);
        (SegmentedShapeResult::Retained, runner.into_buffer())
    }

    fn fail_and_clear(&mut self, runner: ShapeRunner<'_, '_, '_>) -> (SegmentedShapeResult, UnicodeBuffer) {
        self.harf_calls = self.harf_calls.saturating_add(runner.harf_calls);
        self.harf_bytes = self.harf_bytes.saturating_add(runner.harf_bytes);
        self.clear_retained();
        self.shrink_oversized();
        (SegmentedShapeResult::Fallback, runner.into_buffer())
    }

    fn shape_transient(&mut self, mut runner: ShapeRunner<'_, '_, '_>, plan: &SegmentPlan) -> (SegmentedShapeResult, UnicodeBuffer) {
        let dirty_spans = plan.dirty_spans();
        let mut glyph_infos = Vec::with_capacity(plan.dirty_bytes());
        let mut glyph_positions = Vec::with_capacity(plan.dirty_bytes());
        let mut span_glyphs = Vec::with_capacity(dirty_spans.len());
        let ok = runner.shape_spans_into(dirty_spans, plan.closed_mask_from(0), self.reuse_enabled.then_some(&mut self.span_cache), &mut glyph_infos, &mut glyph_positions, Some(&mut span_glyphs), None);
        self.harf_calls = self.harf_calls.saturating_add(runner.harf_calls);
        self.harf_bytes = self.harf_bytes.saturating_add(runner.harf_bytes);
        let hits = runner.cache_hits;
        let buf = runner.into_buffer();
        if !ok { return (SegmentedShapeResult::Fallback, buf); }
        self.reused_spans = self.reused_spans.saturating_add(hits);
        (SegmentedShapeResult::Transient { span_glyphs, glyph_infos, glyph_positions }, buf)
    }

    /// Shapes dirty spans in `plan`, reusing unchanged retained prefix/suffix spans whenever the
    /// run-level key and per-span context match.
    pub(super) fn try_shape(
        &mut self,
        ctx_in: &SegmentedShapeCtx<'_, '_>,
        plan_key: PlanKeyRef<'_>,
        plan: &SegmentPlan,
        buffer: UnicodeBuffer,
        peak_buffer_chars: &mut usize,
        shaper_grew: &mut bool,
    ) -> (SegmentedShapeResult, UnicodeBuffer) {
        let guard_u8 = ctx_in.table.segment_guard();
        let guard = usize::from(guard_u8);
        if guard == 0 {
            return (SegmentedShapeResult::Fallback, buffer);
        }
        if plan.dirty_bytes() > SEG_SCRATCH_SHRINK_CAP {
            self.oversized_quiet_runs = 0;
        }
        let dirty_spans = plan.dirty_spans();
        let m_new = dirty_spans.len();
        let font_size_bits = ctx_in.font_size.to_bits();
        let retain_after = self.reuse_enabled && plan.dirty_bytes() <= MAX_RETAINED_DIRTY_BYTES;
        let has_consistent = self.reuse_enabled && self.is_retained_consistent();
        let run_key_matches = has_consistent
            && self.retained.as_ref().is_some_and(|ret| {
                plan_key.matches(&ret.plan_key)
                    && font_size_bits == ret.font_size_bits
                    && guard_u8 == ret.segment_guard
            });
        let protect_hot = has_consistent
            && self.cached_spans.len() > INLINE_DIRTY_SPANS
            && m_new <= INLINE_DIRTY_SPANS
            && plan.dirty_bytes() <= SHORT_LABEL_MAX_DIRTY_BYTES;
        let mut runner = ShapeRunner {
            ctx: ctx_in,
            guard,
            buffer: Some(buffer),
            peak_buffer_chars,
            shaper_grew,
            harf_calls: 0,
            harf_bytes: 0,
            cache_hits: 0,
        };
        if protect_hot {
            return self.shape_transient(runner, plan);
        }
        if run_key_matches && retain_after {
            let m_prev = self.cached_spans.len();
            let min_len = m_prev.min(m_new);
            let mut prefix = 0_usize;
            while prefix < min_len && self.span_matches(prefix, ctx_in, dirty_spans[prefix]) {
                prefix += 1;
            }
            let mut suffix = 0_usize;
            while suffix < min_len - prefix
                && self.span_matches(m_prev - 1 - suffix, ctx_in, dirty_spans[m_new - 1 - suffix])
            {
                suffix += 1;
            }
            let reused = prefix + suffix;
            if reused > 0 && (suffix == 0 || m_new - reused <= MAX_MID_SPLICE_SPANS) {
                return self.apply_incremental(runner, plan, prefix, suffix);
            }
        }
        self.clear_retained_run();
        self.glyph_infos.clear(); self.glyph_positions.clear(); self.span_glyphs.clear();
        if retain_after {
            reserve_ascii_edit_headroom(&mut self.glyph_infos, plan.dirty_bytes());
            reserve_ascii_edit_headroom(&mut self.glyph_positions, plan.dirty_bytes());
            reserve_ascii_edit_headroom(&mut self.cached_bytes, plan.dirty_bytes());
            self.cached_spans.reserve(m_new);
        } else {
            self.glyph_infos.reserve(plan.dirty_bytes());
            self.glyph_positions.reserve(plan.dirty_bytes());
        }
        self.span_glyphs.reserve(m_new);
        let targets = retain_after.then_some((&mut self.cached_bytes, &mut self.cached_spans, 0, 0));
        if !runner.shape_spans_into(
            dirty_spans, plan.closed_mask_from(0), self.reuse_enabled.then_some(&mut self.span_cache),
            &mut self.glyph_infos, &mut self.glyph_positions, Some(&mut self.span_glyphs), targets,
        ) {
            return self.fail_and_clear(runner);
        }
        if retain_after {
            self.retained = Some(RetainedSegmentedRun {
                plan_key: plan_key.to_owned_key(),
                font_size_bits,
                segment_guard: guard_u8,
            });
        }
        self.finish_ok(runner)
    }

    fn apply_incremental(
        &mut self,
        mut runner: ShapeRunner<'_, '_, '_>,
        plan: &SegmentPlan,
        prefix: usize,
        suffix: usize,
    ) -> (SegmentedShapeResult, UnicodeBuffer) {
        let dirty_spans = plan.dirty_spans();
        let (m_prev, m_new) = (self.cached_spans.len(), dirty_spans.len());
        let reused = prefix + suffix;
        let (mid_prev, mid_new) = (m_prev - reused, m_new - reused);

        if mid_new == 0 {
            if mid_prev > 0 {
                let empty = SplicePayload { infos: &[], positions: &[], bytes: &[], spans: &[] };
                self.splice_retained(dirty_spans, prefix, suffix, reused, empty);
            } else {
                self.rebuild_span_glyphs(dirty_spans);
                self.reused_spans = self.reused_spans.saturating_add(reused);
            }
            return self.finish_ok(runner);
        }

        let old_glyph_start = self.cached_span_glyph_start(prefix);
        let old_text_start = self.cached_span_text_start(prefix);
        let (run_bytes, table) = (runner.ctx.run_bytes(), runner.ctx.table);

        if mid_new == 1 {
            let (d_start, d_end) = (dirty_spans[prefix].0 as usize, dirty_spans[prefix].1 as usize);
            let Some((ctx, shaped)) = runner.shape_one(d_start, d_end, plan.is_closed(prefix), true, self.reuse_enabled.then_some(&mut self.span_cache)) else { return self.fail_and_clear(runner); };
            let (infos, positions) = shaped.slices();
            let span_bytes = &run_bytes[d_start..d_end];
            let (Some(glyph_end), Some(text_end)) = (
                checked_u32_sum(old_glyph_start, infos.len()),
                checked_u32_sum(old_text_start, span_bytes.len()),
            ) else {
                shaped.finish(&mut runner.buffer);
                return self.fail_and_clear(runner);
            };
            let new_cached = CachedDirtySpan { text_end, glyph_end, ctx };
            let payload = SplicePayload { infos, positions, bytes: span_bytes, spans: &[new_cached] };
            let Some(insert_at) = self.splice_retained(dirty_spans, prefix, suffix, reused, payload) else {
                shaped.finish(&mut runner.buffer);
                return self.fail_and_clear(runner);
            };
            if !infos.is_empty() {
                apply_right_seam_delta(
                    &mut self.glyph_positions[insert_at + infos.len() - 1],
                    run_bytes[d_end - 1], ctx.right_seam_byte, table,
                );
            }
            shaped.finish(&mut runner.buffer);
            return self.finish_ok(runner);
        }

        // Stage all replacement spans locally (both `suffix == 0` and `suffix > 0`) and verify
        // every boundary guard before mutating retained buffers; zeroize staging buffers on drop.
        let extra = if suffix == 0 { plan.dirty_bytes().saturating_sub(old_text_start) } else { 0 };
        let mut s_infos = Vec::with_capacity(extra);
        let mut s_pos = Vec::with_capacity(extra);
        let mut s_bytes = Zeroizing::new(Vec::with_capacity(extra));
        let mut s_spans = Zeroizing::new(Vec::with_capacity(mid_new));
        let targets = Some((&mut *s_bytes, &mut *s_spans, old_glyph_start, old_text_start));
        if !runner.shape_spans_into(&dirty_spans[prefix..(m_new - suffix)], plan.closed_mask_from(prefix), self.reuse_enabled.then_some(&mut self.span_cache), &mut s_infos, &mut s_pos, None, targets) {
            return self.fail_and_clear(runner);
        }
        let payload = SplicePayload { infos: &s_infos, positions: &s_pos, bytes: s_bytes.as_slice(), spans: s_spans.as_slice() };
        if self.splice_retained(dirty_spans, prefix, suffix, reused, payload).is_none() {
            return self.fail_and_clear(runner);
        }
        self.finish_ok(runner)
    }
}

#[inline]
fn checked_u32_sum(base: usize, delta: usize) -> Option<u32> {
    base.checked_add(delta).and_then(|v| u32::try_from(v).ok())
}

#[inline]
fn shift_u32(val: u32, old_len: usize, new_len: usize) -> u32 {
    let shifted = if new_len >= old_len {
        (val as usize) + (new_len - old_len)
    } else {
        (val as usize) - (old_len - new_len)
    };
    shifted as u32
}

fn verify_guard_slice(
    infos: &[GlyphInfo],
    positions: &[GlyphPosition],
    run_bytes: &[u8],
    table: &AsciiShapeTable,
    (byte_base, glyph_base, cluster_base, guard, pair_on_last): (usize, usize, usize, usize, bool),
) -> bool {
    for k in 0..guard {
        let pos = byte_base + k;
        let b = run_bytes[pos];
        if b < ASCII_START {
            return false;
        }
        let delta = if (pair_on_last || k + 1 < guard)
            && run_bytes.get(pos + 1).is_some_and(|&next| next >= ASCII_START)
        {
            table.pair_delta(b, run_bytes[pos + 1])
        } else {
            0
        };
        let adv = table.base_x_advance(b).saturating_add(delta);
        let (info, gp) = (&infos[glyph_base + k], &positions[glyph_base + k]);
        if info.cluster != (cluster_base + k) as u32
            || info.glyph_id != u32::from(table.glyph_id(b))
            || gp.x_offset != 0
            || gp.y_offset != 0
            || gp.y_advance != 0
            || gp.x_advance != adv
        {
            return false;
        }
    }
    true
}

fn verify_span_guards(
    infos: &[GlyphInfo],
    positions: &[GlyphPosition],
    run_bytes: &[u8],
    d_start: usize,
    d_end: usize,
    table: &AsciiShapeTable,
    guard: usize,
) -> bool {
    let (n, d_len) = (run_bytes.len(), d_end - d_start);
    let min_needed = usize::from(d_start > 0) * guard + usize::from(d_end < n) * guard;
    if infos.len() != positions.len() || infos.len() < min_needed {
        return false;
    }
    let left_ok = d_start == 0
        || verify_guard_slice(infos, positions, run_bytes, table, (d_start, 0, 0, guard, true));
    let right_ok = d_end == n
        || verify_guard_slice(
            infos,
            positions,
            run_bytes,
            table,
            (d_end - guard, infos.len() - guard, d_len - guard, guard, false),
        );
    left_ok && right_ok
}

#[inline]
fn apply_right_seam_delta(
    pos: &mut GlyphPosition,
    last_b: u8,
    right_seam_byte: Option<u8>,
    table: &AsciiShapeTable,
) {
    if let Some(next_b) = right_seam_byte
        && next_b >= ASCII_START
    {
        pos.x_advance = pos.x_advance.saturating_add(table.pair_delta(last_b, next_b));
    }
}

fn replace_slice<T: Copy>(vec: &mut Vec<T>, start: usize, end: usize, replacement: &[T]) {
    let (old_len, new_len, tail_len) = (end - start, replacement.len(), vec.len() - end);
    if new_len == old_len {
        vec[start..end].copy_from_slice(replacement);
    } else if new_len < old_len {
        let new_total = vec.len() - (old_len - new_len);
        vec[start..start + new_len].copy_from_slice(replacement);
        if tail_len > 0 { vec.copy_within(end.., start + new_len); }
        vec.truncate(new_total);
    } else {
        let (diff, old_total) = (new_len - old_len, vec.len());
        reserve_ascii_edit_headroom(vec, diff);
        vec.resize(old_total + diff, replacement[0]);
        if tail_len > 0 { vec.copy_within(end..old_total, start + new_len); }
        vec[start..start + new_len].copy_from_slice(replacement);
    }
}

fn replace_slice_zeroize<T: Copy + Zeroize>(vec: &mut Vec<T>, start: usize, end: usize, replacement: &[T]) {
    let (old_len, new_len, tail_len) = (end - start, replacement.len(), vec.len() - end);
    if new_len == old_len {
        vec[start..end].copy_from_slice(replacement);
    } else if new_len < old_len {
        let new_total = vec.len() - (old_len - new_len);
        vec[start..start + new_len].copy_from_slice(replacement);
        if tail_len > 0 { vec.copy_within(end.., start + new_len); }
        for item in &mut vec[new_total..] { item.zeroize(); }
        vec.truncate(new_total);
    } else {
        let (diff, old_total) = (new_len - old_len, vec.len());
        reserve_ascii_edit_headroom(vec, diff);
        vec.resize(old_total + diff, replacement[0]);
        if tail_len > 0 { vec.copy_within(end..old_total, start + new_len); }
        vec[start..start + new_len].copy_from_slice(replacement);
    }
}
