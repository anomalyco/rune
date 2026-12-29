//! Continuous budgeted off-screen paragraph eviction with `<= RUN_LINES` waiting-run coalescing.

#![forbid(unsafe_code)]

use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use super::super::keying::{LazyMeta, RESIZE_PROTECT_MAX_BYTES, RESIZE_PROTECT_MAX_PARAS, count_newlines, next_line_start, run_key, run_key_with_digest};
use super::super::types::{ParagraphLayoutId, SAFE_F32_MONO_LIMIT, ShiftDelta, ShiftTable, Top2Width, spans_in};
use super::super::*;
use super::{
    AsciiLine, BreakGroupPlan, FixedWrapCache, FixedWrapCfg, GROUP_MIN_BYTES, Lazy, LazyContent,
    MonoCellSums, WrapCacheStamp, WrapStage, advance_paragraph_y, advance_waiting_y, encode_break_groups,
    finish_layout_wrap_cache, measure_break_groups,
};

struct EvictWrapStage<'a> {
    stage: &'a mut WrapStage,
    buf: Vec<u16>,
    mono: MonoCellSums,
}

struct OpenRun {
    orig_idx: usize, a: usize, b: usize, y: f64, line_offset: u32,
    widths: [f32; 2], lines: u32, src_lines: usize, flow: Flow,
    fixed_wrap: bool, has_evicted: bool, merged_count: usize,
}

impl OpenRun {
    #[inline]
    fn from_waiting(orig_idx: usize, p: &Paragraph, (a, b, py, line_offset): (usize, usize, f32, u32), src_lines: usize) -> Self {
        Self { orig_idx, a, b, y: f64::from(py) + f64::from(p.y_frac), line_offset, widths: p.widths, lines: p.lines, src_lines, flow: p.flow(), fixed_wrap: p.is_fixed_wrap(), has_evicted: false, merged_count: 1 }
    }

    #[inline]
    fn can_merge(&self, bytes: &[u8], ps: usize, flow: Flow, fixed_wrap: bool, add_src: usize) -> bool {
        self.src_lines + add_src <= RUN_LINES
            && self.fixed_wrap == fixed_wrap
            && !(self.flow == Flow::Rtl && fixed_wrap)
            && !(self.fixed_wrap && flow == Flow::Rtl)
            && self.b < bytes.len()
            && next_line_start(bytes, self.b) == ps
    }

    #[inline]
    fn merge(&mut self, pe: usize, widths: [f32; 2], lines: u32, add_src: usize, flow: Flow, fixed_wrap: bool, evicted: bool) {
        self.b = pe;
        self.widths = [self.widths[0].max(widths[0]), self.widths[1].max(widths[1])];
        self.lines = self.lines.saturating_add(lines);
        self.src_lines += add_src;
        self.flow = flow;
        self.fixed_wrap |= fixed_wrap;
        self.has_evicted |= evicted;
        self.merged_count += 1;
    }
}

struct EvictCtx<'a> {
    content: &'a str, ascii: &'a Rc<AsciiLine>, layout_spans: &'a [Span], disjoint_spans: bool,
    style_key: u64, by_line: bool, max_width: Option<f32>, fixed_wrap: Option<FixedWrapCfg>,
    floor_fw: Option<FixedWrapCfg>, group_plan: Option<BreakGroupPlan>, narrow_floor: Option<f32>,
    keep_rows: (f32, f32), pinned: &'a [(usize, usize)], budget: Duration, bounded: bool,
    started: rune_core::time::Instant,
}

struct EvictStats {
    inspected: usize, evicted_shaped: usize, evicted_bytes: usize, unclean_removed: u32,
    any_shared_evicted: bool, waiting_removed: usize, waiting_added: usize,
    protected_bytes: usize, protected_paras: usize,
    base_w: Top2Width, base_fw: Top2Width,
    old_hits_w: u32, old_sec_w: bool, old_hits_fw: u32, old_sec_fw: bool,
    new_w: Top2Width, new_fw: Top2Width, any_fixed_wrap_added: bool, exhausted: bool,
}

impl EvictStats {
    fn new(base_w: Top2Width, base_fw: Top2Width, protected_bytes: usize, protected_paras: usize) -> Self {
        Self { inspected: 0, evicted_shaped: 0, evicted_bytes: 0, unclean_removed: 0, any_shared_evicted: false, waiting_removed: 0, waiting_added: 0, protected_bytes, protected_paras, base_w, base_fw, old_hits_w: 0, old_sec_w: false, old_hits_fw: 0, old_sec_fw: false, new_w: Top2Width::default(), new_fw: Top2Width::default(), any_fixed_wrap_added: false, exhausted: false }
    }

    #[inline]
    fn note_removed_widths(&mut self, w: [f32; 2]) {
        if w[0] == self.base_w.max { self.old_hits_w = self.old_hits_w.saturating_add(1); } else if self.base_w.second > 0.0 && w[0] == self.base_w.second { self.old_sec_w = true; }
        if w[1] == self.base_fw.max { self.old_hits_fw = self.old_hits_fw.saturating_add(1); } else if self.base_fw.second > 0.0 && w[1] == self.base_fw.second { self.old_sec_fw = true; }
    }

    #[inline]
    fn begin_merge(&mut self, g: &OpenRun) {
        if g.merged_count == 1 && !g.has_evicted {
            self.waiting_removed += 1;
            self.note_removed_widths(g.widths);
        }
    }

    #[inline]
    fn note_added_waiting(&mut self, w: [f32; 2]) {
        self.waiting_added += 1;
        self.new_w.push(w[0]);
        self.new_fw.push(w[1]);
    }
}

fn normalize_pinned(pinned_bytes: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if pinned_bytes.is_empty() { return Vec::new(); }
    let mut out: Vec<(usize, usize)> = pinned_bytes.iter().map(|&(a, b)| if a <= b { (a, b) } else { (b, a) }).collect();
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
    let mut w = 0usize;
    for r in 1..out.len() {
        if out[r].0 <= out[w].1 { out[w].1 = out[w].1.max(out[r].1); } else { w += 1; out[w] = out[r]; }
    }
    out.truncate(w + 1);
    out
}

#[inline]
fn hash_pinned(pinned: &[(usize, usize)]) -> u64 {
    let mut h = hash::KeyHasher::default();
    pinned.hash(&mut h);
    h.finish()
}

#[inline]
fn overlaps_pinned(ps: usize, pe: usize, pinned: &[(usize, usize)]) -> bool {
    if pinned.is_empty() { return false; }
    let idx = pinned.partition_point(|&(_, b)| b < ps);
    pinned.get(idx).is_some_and(|&(a, _)| a <= pe)
}

#[inline]
fn is_outside(qy: f32, height: f32, keep_rows: (f32, f32)) -> bool {
    qy + height < keep_rows.0 || qy > keep_rows.1
}

#[inline]
fn layout_evict_eligible(laid: &ParagraphLayout, keep_rows: (f32, f32)) -> bool {
    laid.paragraphs.len() > 1
        && laid.line_widgets.is_empty()
        && laid.line_layouts.is_empty()
        && laid.text_indent == 0.0
        && laid.max_width != Some(0.0)
        && keep_rows.0.is_finite()
        && keep_rows.1.is_finite()
        && keep_rows.1 >= keep_rows.0
}

#[inline]
fn source_lines_of(p: &Paragraph, content: &str, ps: usize, pe: usize) -> usize {
    if !p.is_run() { 1 } else if !p.is_fixed_wrap() { (p.lines as usize).max(1) } else { content.as_bytes().get(ps..pe).map_or((p.lines as usize).max(1), |b| count_newlines(b) + 1) }
}

fn try_evict_info(ctx: &EvictCtx<'_>, p: &Paragraph, (ps, pe, qy): (usize, usize, f32), stats: &mut EvictStats, old_wc: Option<(&FixedWrapCache, &WrapCacheStamp)>, mut wrap_stage: Option<&mut EvictWrapStage<'_>>) -> Option<([f32; 2], u32, bool)> {
    if !p.is_shaped() || p.is_blank() || p.extra.is_some() || !is_outside(qy, p.height, ctx.keep_rows) || overlaps_pinned(ps, pe, ctx.pinned) || (ctx.by_line && p.flow() == Flow::Rtl) {
        return None;
    }
    let mut has_cell_span = false;
    if !ctx.layout_spans.is_empty() {
        for s in spans_in(ctx.layout_spans, ps, pe, &[], ctx.disjoint_spans) {
            if !ctx.disjoint_spans || p.flow() != Flow::Ltr || !ctx.ascii.span_keeps_cells(&s) {
                return None;
            }
            has_cell_span = true;
        }
    }
    let words = ctx.content.get(ps..pe)?;
    if p.visual_lines() == 1 && p.y_frac == 0.0
        && let Some((wh, ww)) = ctx.ascii.one_line_with_pairs_dir(words, ctx.max_width, 0.0, false, None, false, p.flow() == Flow::Ltr)
        && wh == p.height
    {
        if ctx.bounded
            && let Some(nw) = ctx.narrow_floor
            && !AsciiLine::fits_one_line(ww, Some(nw))
            && !(p.flow() == Flow::Ltr && ctx.floor_fw.is_some_and(|fw| fw.can_defer_printable(ctx.ascii, words.as_bytes())))
            && stats.protected_paras < RESIZE_PROTECT_MAX_PARAS
            && stats.protected_bytes.saturating_add(pe - ps) <= RESIZE_PROTECT_MAX_BYTES
        {
            stats.protected_paras += 1;
            stats.protected_bytes += pe - ps;
            return None;
        }
        if !has_cell_span && p.flow() == Flow::Ltr && words.len() >= GROUP_MIN_BYTES
            && let Some(fw) = ctx.fixed_wrap
            && !fw.wrap_anywhere
            && let Some(plan) = ctx.group_plan
            && let Some(ews) = wrap_stage.filter(|e| e.stage.can_stage_groups())
            && old_wc.is_none_or(|(wc, s)| wc.lookup_hit(s, ps, pe - ps, fw.max_width).is_none())
            && encode_break_groups(plan, fw, ctx.ascii, words.as_bytes(), Flow::Ltr, false, !fw.proportional, None, &mut ews.buf)
            && let Some(m) = measure_break_groups(plan, &ews.buf, fw.max_width, ctx.ascii.height, &mut ews.mono)
        {
            ews.stage.push_row_with_groups(ps, pe - ps, m, words.bytes().any(|b| b.is_ascii_alphabetic()), ctx.content.as_bytes().get(pe) == Some(&b'\r'), &ews.buf);
        }
        return Some(([ww, ww], 1, false));
    }
    if !has_cell_span && p.flow() == Flow::Ltr
        && let Some(fw) = ctx.fixed_wrap
    {
        let (widths, lines, fresh) = if let Some((w, l)) = old_wc.and_then(|(wc, s)| wc.lookup_hit(s, ps, pe - ps, fw.max_width)) {
            (w, l, None)
        } else if let Some(ews) = wrap_stage.as_deref_mut()
            && let Some((m, has_g)) = fw.measure_or_encode_groups(ctx.ascii, words, false, None, ctx.group_plan.filter(|_| ews.stage.can_stage_groups()), &mut ews.buf, &mut ews.mono)
        {
            (m.widths, m.lines, Some((m, has_g)))
        } else if wrap_stage.is_none() && let Some(m) = fw.measure_line(ctx.ascii, words, false) {
            (m.widths, m.lines, Some((m, false)))
        } else {
            return None;
        };
        if lines as usize == p.visual_lines() {
            let expected_h = advance_waiting_y(0.0, lines, ctx.ascii.height);
            if expected_h as f32 == p.height && expected_h.to_bits() == p.layout.exact_height().to_bits() {
                if let (Some(ews), Some((m, has_g))) = (wrap_stage, fresh) {
                    let (hl, crlf) = (words.bytes().any(|b| b.is_ascii_alphabetic()), ctx.content.as_bytes().get(pe) == Some(&b'\r'));
                    if has_g { ews.stage.push_row_with_groups(ps, pe - ps, m, hl, crlf, &ews.buf); }
                    else { ews.stage.push_row(ps, pe - ps, m, hl, crlf); }
                }
                return Some((widths, lines, true));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn flush_open(g: OpenRun, paragraphs: &[Paragraph], shifts: &ShiftTable, ctx: &EvictCtx<'_>, staged: &mut Vec<Paragraph>, stats: &mut EvictStats, wrap_stage: Option<&mut WrapStage>) {
    if g.merged_count == 1 && !g.has_evicted {
        let mut kept = paragraphs[g.orig_idx].clone();
        kept.apply_shift_with_add(shifts.delta_at(g.orig_idx), ShiftDelta::ZERO);
        staged.push(kept);
        return;
    }
    let (key, pre) = if g.fixed_wrap && g.src_lines >= 2 && ctx.layout_spans.is_empty() && wrap_stage.is_some() {
        run_key_with_digest(&ctx.content[g.a..g.b], g.a, g.b, ctx.style_key, g.flow, g.lines, ctx.layout_spans, ctx.disjoint_spans)
    } else {
        (run_key(ctx.content, g.a, g.b, ctx.style_key, g.flow, g.lines, ctx.layout_spans, ctx.disjoint_spans), None)
    };
    if let (Some(ws), Some(pre)) = (wrap_stage, pre) {
        ws.push_run(g.a, g.b, pre);
    }
    let height = advance_waiting_y(0.0, g.lines, ctx.ascii.height) as f32;
    let para = Paragraph::waiting_record(g.a, g.b, g.y, height, g.widths[0], key, None, Rc::clone(&ctx.ascii.empty), g.lines, g.line_offset, g.flow, true)
        .with_waiting_meta(g.widths[1], g.fixed_wrap);
    stats.any_fixed_wrap_added |= g.fixed_wrap;
    stats.note_added_waiting(g.widths);
    staged.push(para);
}

#[inline]
fn push_kept(p: &Paragraph, sh: ShiftDelta, staged: &mut Vec<Paragraph>, evicted_flags: &mut Vec<bool>) {
    evicted_flags.push(false);
    let mut kept = p.clone();
    kept.apply_shift_with_add(sh, ShiftDelta::ZERO);
    staged.push(kept);
}

#[allow(clippy::too_many_arguments)]
fn compact_region(
    paragraphs: &mut Vec<Paragraph>, shifts: &mut ShiftTable,
    region_start: usize, region_end: usize, ctx: &EvictCtx<'_>,
    retired: &mut Vec<Paragraph>, stats: &mut EvictStats,
    old_wc: Option<(&FixedWrapCache, &WrapCacheStamp)>, mut wrap_stage: Option<&mut EvictWrapStage<'_>>,
) -> usize {
    if region_start >= region_end { return region_start; }
    let shifts_snap = shifts.clone();
    let mut cur = shifts_snap.cursor_at(region_start);
    let bytes = ctx.content.as_bytes();
    let (mut first_changed, mut prev_partial, mut open) = (None::<usize>, None::<OpenRun>, None::<OpenRun>);
    let (mut staged, mut evicted_flags, mut scan_end) = (Vec::new(), Vec::new(), region_start);

    for read in region_start..region_end {
        if ctx.bounded {
            let check = if stats.evicted_shaped > 0 { stats.inspected & 31 == 0 } else { stats.inspected > 0 && stats.inspected & 63 == 0 };
            if check && ctx.started.elapsed() >= ctx.budget { stats.exhausted = true; break; }
        }
        stats.inspected += 1;
        scan_end = read + 1;
        let p = &paragraphs[read];
        let sh = cur.delta_at(read);
        let coords @ (ps, pe, qy, q_line_off) = p.resolved_coords(sh);

        if !p.is_shaped() {
            let mergeable = p.extra.is_none() && is_outside(qy, p.height, ctx.keep_rows);
            let src_lines = if mergeable { source_lines_of(p, ctx.content, ps, pe) } else { RUN_LINES };
            if let Some(mut g) = open.take() {
                if mergeable && g.can_merge(bytes, ps, p.flow(), p.is_fixed_wrap(), src_lines) {
                    stats.begin_merge(&g);
                    stats.waiting_removed += 1;
                    stats.note_removed_widths(p.widths);
                    g.merge(pe, p.widths, p.lines, src_lines, p.flow(), p.is_fixed_wrap(), false);
                    evicted_flags.push(false);
                    if g.src_lines >= RUN_LINES { flush_open(g, paragraphs, &shifts_snap, ctx, &mut staged, stats, wrap_stage.as_deref_mut().map(|e| &mut *e.stage)); } else { open = Some(g); }
                    continue;
                }
                flush_open(g, paragraphs, &shifts_snap, ctx, &mut staged, stats, wrap_stage.as_deref_mut().map(|e| &mut *e.stage));
            }
            if first_changed.is_none() {
                prev_partial = (mergeable && src_lines < RUN_LINES).then(|| OpenRun::from_waiting(read, p, coords, src_lines));
            } else if mergeable && src_lines < RUN_LINES {
                evicted_flags.push(false);
                open = Some(OpenRun::from_waiting(read, p, coords, src_lines));
            } else {
                push_kept(p, sh, &mut staged, &mut evicted_flags);
            }
            continue;
        }

        if let Some((widths, lines, fixed_wrap)) = try_evict_info(ctx, p, (ps, pe, qy), stats, old_wc, wrap_stage.as_deref_mut()) {
            if first_changed.is_none() {
                if let Some(pw) = prev_partial.take().filter(|pw| pw.orig_idx + 1 == read && pw.can_merge(bytes, ps, p.flow(), fixed_wrap, 1)) {
                    first_changed = Some(pw.orig_idx);
                    evicted_flags.push(false);
                    open = Some(pw);
                } else {
                    first_changed = Some(read);
                }
            }
            if let Some(g) = open.as_ref() && !g.can_merge(bytes, ps, p.flow(), fixed_wrap, 1) {
                let done = open.take().expect("checked Some");
                flush_open(done, paragraphs, &shifts_snap, ctx, &mut staged, stats, wrap_stage.as_deref_mut().map(|e| &mut *e.stage));
            }
            if let Some(g) = open.as_mut() {
                stats.begin_merge(g);
                g.merge(pe, widths, lines, 1, p.flow(), fixed_wrap, true);
            } else {
                open = Some(OpenRun { orig_idx: read, a: ps, b: pe, y: f64::from(qy) + f64::from(p.y_frac), line_offset: q_line_off, widths, lines, src_lines: 1, flow: p.flow(), fixed_wrap, has_evicted: true, merged_count: 1 });
            }
            stats.evicted_shaped += 1;
            stats.evicted_bytes += pe - ps;
            if !p.is_base_clean() { stats.unclean_removed = stats.unclean_removed.saturating_add(1); }
            if Rc::strong_count(&p.layout) > 1 { stats.any_shared_evicted = true; }
            stats.note_removed_widths(p.widths);
            evicted_flags.push(true);
            if open.as_ref().is_some_and(|g| g.src_lines >= RUN_LINES) {
                let done = open.take().expect("checked Some");
                flush_open(done, paragraphs, &shifts_snap, ctx, &mut staged, stats, wrap_stage.as_deref_mut().map(|e| &mut *e.stage));
            }
        } else {
            prev_partial = None;
            if let Some(g) = open.take() { flush_open(g, paragraphs, &shifts_snap, ctx, &mut staged, stats, wrap_stage.as_deref_mut().map(|e| &mut *e.stage)); }
            if first_changed.is_some() { push_kept(p, sh, &mut staged, &mut evicted_flags); }
        }
    }

    if let Some(g) = open.take() { flush_open(g, paragraphs, &shifts_snap, ctx, &mut staged, stats, wrap_stage.map(|e| &mut *e.stage)); }
    let Some(fc) = first_changed else { return scan_end };
    let (old_len, added) = (paragraphs.len(), staged.len());
    debug_assert_eq!(evicted_flags.len(), scan_end - fc);
    for (off, old_p) in paragraphs.splice(fc..scan_end, staged).enumerate() {
        if evicted_flags[off] && old_p.is_shaped() { retired.push(old_p); }
    }
    shifts.splice_or_materialize(paragraphs, old_len, fc, scan_end, added, ShiftDelta::ZERO);
    fc + added
}

const EVICT_DONE: usize = usize::MAX;

#[inline]
fn evict_stamp(id: ParagraphLayoutId, keep_rows: (f32, f32), pinned_hash: u64, sc: usize, shaped_epoch: u64) -> (u64, u32, u32, u64, u32) {
    (id.get().get(), keep_rows.0.to_bits(), keep_rows.1.to_bits(), pinned_hash ^ shaped_epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15), sc.min(u32::MAX as usize) as u32)
}

impl ParagraphLayout {
    /// Whether `laid` may contain an evictable shaped paragraph strictly outside `keep_rows`
    /// and disjoint from `pinned_bytes`, honoring the monotonic scan cursor / done watermark.
    #[doc(hidden)]
    pub fn has_evictable_offscreen(laid: &Rc<Self>, keep_rows: (f32, f32), pinned_bytes: &[(usize, usize)]) -> bool {
        let Some(k) = laid.keyed.as_ref() else { return false };
        if k.lazy_meta.is_none() || k.cache_key == 0 || !layout_evict_eligible(laid, keep_rows) || (keep_rows.0 <= 0.0 && keep_rows.1 >= laid.height) {
            return false;
        }
        let pinned = normalize_pinned(pinned_bytes);
        let stamp = evict_stamp(laid.id, keep_rows, hash_pinned(&pinned), Rc::strong_count(laid), laid.shaped_epoch.get());
        let resume_from = match k.evict_state.get() {
            Some((s, c, _, _)) if s == stamp && c >= laid.paragraphs.len() => return false,
            Some((s, c, _, _)) if s == stamp => c,
            _ => 0,
        };
        let ranges = if laid.height >= SAFE_F32_MONO_LIMIT || keep_rows.0.abs() >= SAFE_F32_MONO_LIMIT {
            [(0, laid.paragraphs.len()), (0, 0)]
        } else {
            [(0, laid.partition_point_bottom_lt(keep_rows.0)), (laid.partition_point_y_le(keep_rows.1), laid.paragraphs.len())]
        };
        for (rs, end) in ranges {
            let start = rs.max(resume_from);
            if start >= end { continue; }
            let mut cur = laid.shift_cursor_at(start);
            for (off, q) in laid.paragraphs[start..end].iter().enumerate() {
                if !q.is_shaped() || q.is_blank() || q.extra.is_some() { continue; }
                let (ps, pe, qy, _) = q.resolved_coords(cur.delta_at(start + off));
                if is_outside(qy, q.height, keep_rows) && !overlaps_pinned(ps, pe, &pinned) { return true; }
            }
        }
        k.evict_state.set(Some((stamp, EVICT_DONE, 0, 0)));
        false
    }
}

impl TextSystem {
    /// Evicts strictly off-screen shaped paragraphs of `laid` outside vertical device-pixel band
    /// `keep_rows` back to coalesced `<= RUN_LINES` packed waiting records within `budget`,
    /// preserving every paragraph overlapping `pinned_bytes`. Re-attaches `Rc<Lazy>` from
    /// `laid.keyed` when all paragraphs were previously shaped.
    #[doc(hidden)]
    pub fn evict_offscreen_paragraphs_in_place(
        &mut self, laid: &mut Rc<ParagraphLayout>, content: &str,
        keep_rows: (f32, f32), pinned_bytes: &[(usize, usize)], budget: Duration,
    ) -> bool {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        if !layout_evict_eligible(laid, keep_rows) {
            return false;
        }
        if laid.shaped_epoch.get() != self.shaped_epoch {
            if let Some(k) = laid.keyed.as_ref() {
                let pinned = normalize_pinned(pinned_bytes);
                let stamp = evict_stamp(laid.id, keep_rows, hash_pinned(&pinned), Rc::strong_count(laid), laid.shaped_epoch.get());
                k.evict_state.set(Some((stamp, EVICT_DONE, 0, 0)));
            }
            return false;
        }
        let (meta, cache_key): (Rc<LazyMeta>, u64) = {
            let Some(k) = laid.keyed.as_ref() else { return false };
            let Some(m) = k.lazy_meta.as_ref() else { return false };
            let ck = laid.lazy.as_deref().map_or(k.cache_key, |l| l.cache_key);
            if ck == 0 || k.doc_len != content.len() || laid.lazy.as_deref().is_some_and(|lz| lz.content.len() != content.len()) {
                let pinned = normalize_pinned(pinned_bytes);
                let stamp = evict_stamp(laid.id, keep_rows, hash_pinned(&pinned), Rc::strong_count(laid), laid.shaped_epoch.get());
                k.evict_state.set(Some((stamp, EVICT_DONE, 0, 0)));
                return false;
            }
            (Rc::clone(m), ck)
        };
        let pinned = normalize_pinned(pinned_bytes);
        let pinned_hash = hash_pinned(&pinned);
        let in_cache = self.paragraphs.get(&cache_key).is_some_and(|e| Rc::ptr_eq(&e.value, laid));
        let in_last = self.last_paragraphs.as_ref().is_some_and(|l| Rc::ptr_eq(l, laid));
        let expected_refs = 1 + usize::from(in_cache) + usize::from(in_last);
        let sc = Rc::strong_count(laid);
        let stamp = evict_stamp(laid.id, keep_rows, pinned_hash, sc, laid.shaped_epoch.get());
        let (started, bounded) = (rune_core::time::now(), budget != Duration::MAX);
        if !bounded
            && let Some(k) = laid.keyed.as_ref()
            && k.recent_narrow_width.replace(None).is_some()
        {
            k.evict_state.set(None);
        }
        if sc != expected_refs || Rc::weak_count(laid) != 0 {
            if let Some(k) = laid.keyed.as_ref() { k.evict_state.set(Some((stamp, EVICT_DONE, 0, 0))); }
            return false;
        }
        let (resume_from, init_pb, init_pp) = match laid.keyed.as_ref().and_then(|k| k.evict_state.get()) {
            Some((s, c, _, _)) if s == stamp && c >= laid.paragraphs.len() => return false,
            Some((s, c, pb, pp)) if s == stamp => (c, pb as usize, pp as usize),
            _ => (0, 0, 0),
        };
        let Some(ascii) = laid.lazy.as_deref().map(|lz| Rc::clone(&lz.ascii)).or_else(|| {
            self.ascii_line_with(meta.style, laid.scale, meta.wrap_anywhere, &meta.element_features).filter(|a| !meta.by_line || a.fixed_pitch)
        }) else {
            if let Some(k) = laid.keyed.as_ref() { k.evict_state.set(Some((stamp, EVICT_DONE, 0, 0))); }
            return false;
        };
        if let Some(k) = laid.keyed.as_ref() && let Some(spans) = k.spans.as_deref() {
            self.warm_ascii_span_cells(&ascii, meta.style, laid.scale, meta.wrap_anywhere, &meta.element_features, spans, k.disjoint_spans);
        }
        let (has_no_spans, narrow_floor) = {
            let k = laid.keyed.as_ref().expect("checked Some");
            let nf = bounded
                .then(|| k.recent_narrow_width.get())
                .flatten()
                .filter(|&w| w.is_finite() && w > 0.0 && laid.max_width.is_none_or(|mw| w < mw));
            (k.spans.is_none(), nf)
        };
        let fixed_wrap = (meta.allow_fixed_wrap && has_no_spans)
            .then(|| FixedWrapCfg::from_ascii(&ascii, meta.style.family, laid.scale, laid.max_width, meta.mono_tab_columns, meta.wrap_anywhere).and_then(|c| c.with_hanging(laid.hanging_indent)))
            .flatten();
        let floor_fw = fixed_wrap.or_else(|| {
            let nw = narrow_floor?;
            (meta.allow_fixed_wrap && has_no_spans)
                .then(|| FixedWrapCfg::from_ascii(&ascii, meta.style.family, laid.scale, Some(nw), meta.mono_tab_columns, meta.wrap_anywhere).and_then(|c| c.with_hanging(laid.hanging_indent)))
                .flatten()
        });
        let mut stats = {
            let k = laid.keyed.as_ref().expect("checked Some");
            EvictStats::new(k.width_top2, k.full_width_top2, init_pb, init_pp)
        };
        let scan_all = laid.height >= SAFE_F32_MONO_LIMIT || keep_rows.0.abs() >= SAFE_F32_MONO_LIMIT;
        let (first_cand, probe_cursor) = {
            let k = laid.keyed.as_ref().expect("checked Some");
            let wc_stamp = fixed_wrap.filter(|_| has_no_spans).map(|fw| WrapCacheStamp::from_ascii_cfg(content.len(), k.style_key, self.shaped_epoch, self.font_state.family_features_hash, &ascii, fw));
            let old_wc_ref = wc_stamp.as_ref().and_then(|_| laid.lazy.as_deref().and_then(|lz| lz.wrap_cache.as_ref()).and_then(|wc| wc.try_borrow().ok()));
            let old_wc = old_wc_ref.as_deref().zip(wc_stamp.as_ref());
            let ctx = EvictCtx { content, ascii: &ascii, layout_spans: k.spans.as_deref().unwrap_or(&[]), disjoint_spans: k.disjoint_spans, style_key: k.style_key, by_line: meta.by_line, max_width: laid.max_width, fixed_wrap, floor_fw, group_plan: None, narrow_floor, keep_rows, pinned: &pinned, budget, bounded, started };
            let ranges = if scan_all { [(0, laid.paragraphs.len()), (0, 0)] } else { [(0, laid.partition_point_bottom_lt(keep_rows.0)), (laid.partition_point_y_le(keep_rows.1), laid.paragraphs.len())] };
            let (mut found, mut cursor) = (None, resume_from);
            'probe: for (rs, re) in ranges {
                let start = rs.max(resume_from);
                if start >= re { continue; }
                let mut cur = laid.shift_cursor_at(start);
                for (off, p) in laid.paragraphs[start..re].iter().enumerate() {
                    let idx = start + off;
                    if bounded && stats.inspected > 0 && stats.inspected & 63 == 0 && started.elapsed() >= budget {
                        stats.exhausted = true;
                        cursor = idx;
                        break 'probe;
                    }
                    stats.inspected += 1;
                    if p.is_shaped() {
                        let (ps, pe, qy, _) = p.resolved_coords(cur.delta_at(idx));
                        if try_evict_info(&ctx, p, (ps, pe, qy), &mut stats, old_wc, None).is_some() { found = Some(idx); break 'probe; }
                    }
                    cursor = idx + 1;
                }
            }
            (found, cursor)
        };
        let Some(first_cand) = first_cand else {
            if let Some(k) = laid.keyed.as_ref() {
                let next = if !stats.exhausted || probe_cursor >= laid.paragraphs.len() { EVICT_DONE } else { probe_cursor };
                k.evict_state.set(Some((stamp, next, stats.protected_bytes as u32, stats.protected_paras as u16)));
            }
            return false;
        };
        if in_last { self.last_paragraphs = None; }
        let (promoted, old_entry_cost, old_entry_used) = if in_cache {
            self.paragraphs.remove_for_inplace(&cache_key).map_or((false, 0, self.generation), |e| (e.is_promoted(), e.cost as usize, e.used))
        } else {
            (self.paragraphs.get(&cache_key).is_some_and(Entry::is_promoted), 0, self.generation)
        };
        let pl = Rc::get_mut(laid).expect("verified sole Rc owner");
        let (old_id, old_lazy) = (pl.id, pl.lazy.take());
        let old_cost_stats = old_lazy.as_deref().filter(|lz| lz.cost_stats.0 == old_id).map(|lz| (lz.cost_stats.1, lz.cost_stats.2))
            .or_else(|| pl.keyed.as_ref().and_then(|k| k.cost_shaped.get()));
        let old_waiting = match old_lazy.as_deref() {
            None => Some(0usize),
            Some(lz) if lz.waiting_stats.0 == old_id => Some(lz.waiting_stats.1),
            Some(_) => None,
        };
        let (mut shifts, prev_exact_int_y, style_key, disjoint_spans, spans_rc) = {
            let k = pl.keyed.as_mut().expect("checked Some");
            (std::mem::take(&mut k.shifts), k.exact_int_y, k.style_key, k.disjoint_spans, k.spans.clone().unwrap_or_else(|| Rc::from(&[][..])))
        };
        let mut retired: Vec<Paragraph> = Vec::new();
        let wc_stamp = fixed_wrap.filter(|_| spans_rc.is_empty()).map(|fw| WrapCacheStamp::from_ascii_cfg(content.len(), style_key, self.shaped_epoch, self.font_state.family_features_hash, &ascii, fw));
        let mut wrap_stage = WrapStage::for_existing(old_lazy.as_deref().and_then(|lz| lz.wrap_cache.as_ref()), wc_stamp.as_ref());
        let group_plan = fixed_wrap.and_then(|fw| BreakGroupPlan::from_ascii_cfg(&ascii, fw));
        (stats.inspected, stats.exhausted) = (0, false);
        let next_cursor = {
            let old_wc_ref = wc_stamp.as_ref().and_then(|_| old_lazy.as_deref().and_then(|lz| lz.wrap_cache.as_ref()).and_then(|wc| wc.try_borrow().ok()));
            let old_wc = old_wc_ref.as_deref().zip(wc_stamp.as_ref());
            let mut stage_opt = wc_stamp.is_some().then(|| EvictWrapStage { stage: &mut wrap_stage, buf: Vec::new(), mono: MonoCellSums::default() });
            let ctx = EvictCtx { content, ascii: &ascii, layout_spans: &spans_rc, disjoint_spans, style_key, by_line: meta.by_line, max_width: pl.max_width, fixed_wrap, floor_fw, group_plan, narrow_floor, keep_rows, pinned: &pinned, budget, bounded, started };
            let paras = Rc::make_mut(&mut pl.paragraphs);
            let begin = if first_cand > 0 && !paras[first_cand - 1].is_shaped() { first_cand - 1 } else { first_cand };
            if scan_all {
                let len = paras.len();
                compact_region(paras, &mut shifts, begin, len, &ctx, &mut retired, &mut stats, old_wc, stage_opt.as_mut())
            } else {
                let above_end = shifts.partition_point(paras, |p, sh| p.y_shifted(sh) + p.height < keep_rows.0);
                let mut cur = if first_cand < above_end {
                    compact_region(paras, &mut shifts, begin, above_end, &ctx, &mut retired, &mut stats, old_wc, stage_opt.as_mut())
                } else {
                    above_end
                };
                if !stats.exhausted {
                    let below_start = shifts.partition_point(paras, |p, sh| p.y_shifted(sh) <= keep_rows.1);
                    let len = paras.len();
                    let b_start = if first_cand < above_end { below_start } else { below_start.max(begin) };
                    cur = compact_region(paras, &mut shifts, b_start.min(len), len, &ctx, &mut retired, &mut stats, old_wc, stage_opt.as_mut());
                }
                cur
            }
        };
        if stats.evicted_shaped == 0 {
            pl.lazy = old_lazy;
            let len = pl.paragraphs.len();
            if let Some(k) = pl.keyed.as_mut() {
                k.set_shifts(shifts);
                let next = if !stats.exhausted || next_cursor >= len { EVICT_DONE } else { next_cursor.max(resume_from.saturating_add(1)) };
                k.evict_state.set(Some((stamp, next, stats.protected_bytes as u32, stats.protected_paras as u16)));
            }
            if in_cache {
                let whole = pl.whole;
                self.paragraphs.insert(cache_key, Entry::new(laid.clone(), old_entry_used, old_entry_cost, whole).with_promoted(promoted));
            }
            if in_last { self.last_paragraphs = Some(laid.clone()); }
            return false;
        }
        let (height, width_top2, full_width_top2, exact_int_y) = if prev_exact_int_y && ascii.height.fract() == 0.0 {
            let (wt, fwt) = match (
                stats.base_w.try_update(stats.old_hits_w, stats.old_sec_w, stats.new_w),
                stats.base_fw.try_update(stats.old_hits_fw, stats.old_sec_fw, stats.new_fw),
            ) {
                (Some(wt), Some(fwt)) => (wt, fwt),
                _ => Top2Width::scan_paragraphs(&pl.paragraphs),
            };
            (pl.height, wt, fwt, true)
        } else {
            self.re_place_after_evict(pl, content, &meta, &ascii, &mut shifts)
        };
        let new_waiting = old_waiting
            .and_then(|ow| ow.checked_sub(stats.waiting_removed)?.checked_add(stats.waiting_added))
            .unwrap_or_else(|| pl.paragraphs.iter().filter(|p| !p.is_shaped()).count());
        let (cost, cost_shaped) = if !stats.any_shared_evicted
            && let Some((sb, sc)) = old_cost_stats
            && let (Some(nsb), Some(nsc)) = (sb.checked_sub(stats.evicted_bytes), sc.checked_sub(stats.evicted_shaped))
        {
            (ParagraphLayout::cache_cost_from_stats(pl.paragraphs.len(), nsb, nsc), Some((nsb, nsc)))
        } else {
            let (c, sb, sc, extra) = pl.cache_cost_parts();
            (c, (extra == 0).then_some((sb, sc)))
        };
        let new_id = ParagraphLayoutId::next();
        (pl.id, pl.width, pl.full_width, pl.height) = (new_id, width_top2.max, full_width_top2.max, height);
        let final_sc = 2 + usize::from(in_last);
        if let Some(k) = pl.keyed.as_mut() {
            k.set_metrics(width_top2, full_width_top2, exact_int_y);
            k.set_shifts(shifts);
            k.unclean_shaped = k.unclean_shaped.saturating_sub(stats.unclean_removed);
            k.cost_units.set(cost.min(u32::MAX as usize) as u32);
            k.cost_shaped.set(cost_shaped);
            k.tracked_bytes.set(0);
            let next = if !stats.exhausted || next_cursor >= pl.paragraphs.len() { EVICT_DONE } else { next_cursor };
            k.evict_state.set(Some((evict_stamp(new_id, keep_rows, pinned_hash, final_sc, self.shaped_epoch), next, stats.protected_bytes as u32, stats.protected_paras as u16)));
        }
        let cost_stats = cost_shaped.map_or_else(|| (ParagraphLayoutId::next(), 0, 0), |(sb, sc)| (new_id, sb, sc));
        let waiting_stats = if new_waiting > 0 { (new_id, new_waiting) } else { (ParagraphLayoutId::next(), 0) };
        pl.lazy = if new_waiting == 0 {
            None
        } else if let Some(mut lz) = old_lazy {
            let m = Rc::make_mut(&mut lz);
            (m.cost_stats, m.waiting_stats) = (cost_stats, waiting_stats);
            m.redacted |= meta.redacted;
            m.has_fixed_wrap_runs |= stats.any_fixed_wrap_added;
            let prev_wc = m.wrap_cache.take();
            m.wrap_cache = finish_layout_wrap_cache(prev_wc, wc_stamp.map(|s| (s, s)), None, wrap_stage);
            Some(lz)
        } else {
            let rc_str = pl.keyed.as_ref().and_then(|k| k.content.as_ref()).filter(|c| ***c == *content).cloned().unwrap_or_else(|| Rc::from(content));
            let start_flow = pl.keyed.as_ref().map_or(Flow::Ltr, |k| k.start_flow);
            let wrap_cache = finish_layout_wrap_cache(None, wc_stamp.map(|s| (s, s)), None, wrap_stage);
            Some(Rc::new(Lazy {
                content: LazyContent::whole(rc_str), spans: spans_rc, disjoint_spans,
                style: meta.style, scale: pl.scale, wrap_anywhere: meta.wrap_anywhere,
                cache_key, style_key, forced: meta.forced, start_flow,
                element_features: meta.element_features.clone(), mono_tab_columns: meta.mono_tab_columns,
                byte_order: meta.byte_order, redacted: meta.redacted, has_fixed_wrap_runs: stats.any_fixed_wrap_added, ascii, cost_stats, waiting_stats, wrap_cache,
            }))
        };
        #[cfg(debug_assertions)]
        if pl.paragraphs.len() <= 1024 {
            debug_assert_eq!(new_waiting, pl.paragraphs.iter().filter(|p| !p.is_shaped()).count());
            debug_assert_eq!((width_top2, full_width_top2), Top2Width::scan_paragraphs_uncounted(&pl.paragraphs));
            if let Some(k) = pl.keyed.as_ref() {
                debug_assert_eq!(k.unclean_shaped, pl.paragraphs.iter().filter(|p| p.is_shaped() && !p.is_base_clean()).count() as u32);
            }
            if let Some((sb, sc)) = cost_shaped { debug_assert_eq!((cost, sb, sc, 0), pl.cache_cost_parts_uncounted()); }
        }
        let (whole, g) = (pl.whole, self.generation);
        self.paragraphs.insert(cache_key, Entry::new(laid.clone(), g, cost, whole).with_promoted(promoted));
        if in_last { self.last_paragraphs = Some(laid.clone()); }
        if retired.len() > crate::layout::cache::RETIRE_SYNC_SHAPED_CAP {
            self.layouts.enqueue_retired_vec(retired, !meta.redacted);
        } else {
            for old_p in retired { self.layouts.recycle_owned_layout(old_p.layout); }
        }
        true
    }

    fn re_place_after_evict(&mut self, pl: &mut ParagraphLayout, content: &str, meta: &LazyMeta, ascii: &AsciiLine, shifts: &mut ShiftTable) -> (f32, Top2Width, Top2Width, bool) {
        let paras = Rc::make_mut(&mut pl.paragraphs);
        let (mut y, mut line_offset, mut exact_int) = (0.0f64, 0u32, true);
        let (mut wt, mut fwt) = (Top2Width::default(), Top2Width::default());
        let mut cur = shifts.cursor_at(0);
        for (k, p) in paras.iter_mut().enumerate() {
            let (ps, pe) = p.apply_byte_shift_and_get(cur.delta_at(k).d_byte);
            let shaped = p.is_shaped();
            let multi = shaped && p.has_multiple_visual_lines();
            let want_frac = if multi { (y - y.floor()) as f32 } else { 0.0 };
            if multi && (want_frac - p.y_frac).abs() > 1e-5 {
                let old_id = crate::layout::id::of(&p.layout);
                line_break::rebreak_rc_at_y_with_gaps(&mut self.engine_scratch, &mut self.layouts, &mut p.layout, &content[ps..pe], &[], crate::CodeBlockLayout::DEFAULT, 0.0, pl.hanging_indent, &[], meta.style.size, pl.scale, pl.max_width, meta.wrap_anywhere, false, pl.align, f64::from(want_frac), &[]);
                let new_id = crate::layout::id::stamp(&p.layout);
                if let Some(old_id) = old_id { self.rebind_incremental_layout_id(old_id, new_id); }
                (p.height, p.widths) = (p.layout.height(), [p.layout.width(), p.layout.full_width()]);
                p.refresh_visual_lines();
            }
            let (py, y_frac) = if !shaped { Paragraph::waiting_y_parts(y) } else { (if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 }, want_frac) };
            p.set_placement(py, y_frac, line_offset);
            line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
            y = advance_paragraph_y(y, p, Some(ascii.height));
            exact_int &= p.height.fract() == 0.0 && y.fract() == 0.0 && (shaped || ascii.height.fract() == 0.0);
            wt.push(p.widths[0]);
            fwt.push(p.widths[1]);
        }
        *shifts = ShiftTable::Empty;
        let total_h = y as f32;
        (total_h, wt, fwt, exact_int && total_h < 16_777_216.0)
    }
}
