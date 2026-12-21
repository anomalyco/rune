//! Lazy width-change re-deferral for large already-shaped paragraph layouts and shared
//! waiting-run re-keying helpers for `layout.rs` (`#7351`).

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use crate::layout::cache::Cache;
use crate::{Alignment, Family, Flow, LineLayout, LineWidgetRun, Span, TextInput, TextSystem};

use super::super::keying::{EditHint, Found, ReuseBounds, Runs, key_paragraphs_with_bounded};
use super::super::lazy::{
    AsciiLine, AsciiPairCache, FixedWrapCache, FixedWrapCfg, WrapCacheCursor, WrapCacheLookup,
    WrapCacheStamp, WrapStage, try_rebreak_fixed_wrap_run,
};
use super::super::types::{Paragraph, ParagraphLayout, ShiftCursor};

/// Minimum prior shaped-paragraph count at which a width change re-defers eligible interior
/// printable-ASCII paragraphs into packed `<= RUN_LINES` waiting runs instead of copying and
/// re-breaking every `BrokenParagraph` synchronously in one frame.
///
/// Kept at `2 * RESIZE_PROTECT_MAX_PARAS` (`2,048`) so smaller documents preserve warm shaped
/// layouts, shared templates, and protected `!can_shape` resize rows while multi-thousand-row
/// editors stay bounded to the eager edge rows plus on-demand visible/caret fills.
///
/// Both owned and borrowed width changes share this threshold so repeated resize frames populate
/// and hit `FixedWrapCache` rather than re-breaking every row synchronously. On a single isolated
/// uniquely owned resize, seeding `FixedWrapCache` and retiring old `BrokenParagraph`s can exceed
/// one in-place re-break pass (and a forced full drain later re-shapes deferred rows); preserving
/// existing shaped data behind a byte-bounded cache is left to a measured follow-up.
pub(in crate::paragraphs) const DEFER_SHAPED_REBREAK_MIN: usize = 2_048;

/// Maximum live entry count in `TextSystem::paragraphs` scanned when looking up a settled
/// other-width layout after `last_paragraphs` moved to a different document. Keeps cache-miss
/// probes strictly `O(1)` in L1 cache while covering typical multi-document editor working sets.
pub(in crate::paragraphs) const MAX_CACHED_OTHER_SCAN: usize = 256;

/// Verified lookup parameters for [`find_cached_other`].
pub(super) struct CachedOtherQuery<'a, 'b> {
    pub(super) paragraphs: &'a Cache<Rc<ParagraphLayout>>,
    pub(super) generation: u32,
    pub(super) shaped_epoch: u64,
    pub(super) whole: u64,
    pub(super) style_key: u64,
    pub(super) start_flow: Flow,
    pub(super) forced: Option<Flow>,
    pub(super) scale: f32,
    pub(super) max_width: Option<f32>,
    pub(super) align: Alignment,
    pub(super) input: bool,
    pub(super) no_pills_or_blocks: bool,
    pub(super) take_rebreak: bool,
    pub(super) prev: Option<&'a ParagraphLayout>,
    pub(super) spec: &'a TextInput<'b>,
    pub(super) layout_spans: &'a [Span],
    pub(super) trimmed_ll: &'a [LineLayout],
    pub(super) keyed_hint: Option<EditHint>,
}

/// Finds a settled, non-redacted, other-width [`ParagraphLayout`] in `q.paragraphs` for the same
/// unchanged plain document when `last_paragraphs` was overwritten by another document (e.g.
/// switching back to document B after resizing document A).
///
/// Skips when `q.prev` already carries `q.whole` (or `q.take_rebreak` is armed) so ordinary
/// same-document resizes never scan the cache or bump `prev`'s `Rc::strong_count`. Also skips
/// pending (`waiting()`) layouts, redacted requests, cached layouts with any redacted paragraph,
/// and both incoming and cached `pretty` line-breaking.
pub(super) fn find_cached_other(q: CachedOtherQuery<'_, '_>) -> Option<Rc<ParagraphLayout>> {
    let pretty_active = q.spec.by_line
        && q.spec.pretty
        && !q.input
        && q.max_width.is_some()
        && !matches!(q.spec.style.family, Family::Mono | Family::SystemMono);
    if !q.no_pills_or_blocks
        || q.spec.redacted
        || q.spec.content.is_empty()
        || pretty_active
        || q.take_rebreak
        || q.prev.is_some_and(|p| p.whole == q.whole)
    {
        return None;
    }
    q.paragraphs.find_paragraph_by_whole(q.whole, q.generation, MAX_CACHED_OTHER_SCAN, |cache_key, o| {
        if o.shaped_epoch.get() != q.shaped_epoch
            || o.whole != q.whole
            || o.waiting()
            || o.paragraphs.is_empty()
            || o.scale.to_bits() != q.scale.to_bits()
            || o.code_block != q.spec.code_block
        {
            return false;
        }
        if o.max_width == q.max_width
            && o.align == q.align
            && o.text_indent == q.spec.text_indent
            && o.hanging_indent == q.spec.hanging_indent
            && crate::layout::indent::same_line_layouts(&o.line_layouts, q.trimmed_ll)
        {
            return false;
        }
        let Some(k) = o.keyed.as_ref() else {
            return false;
        };
        if k.style_key != q.style_key
            || k.start_flow != q.start_flow
            || k.forced != q.forced
            || k.doc_len != q.spec.content.len()
            || k.lazy_meta.as_deref().is_some_and(|m| m.redacted)
        {
            return false;
        }
        // `ParagraphLayout` encodes `pretty` in the XORed cache key bit (`0x7072_6574_7479_0001`).
        // Since `k.is_some()` implies plain non-indented blocks, requiring the un-XORed key
        // rejects cached entries built with `pretty` active (and any mismatched key shape).
        let non_pretty_key = crate::layout::hash::mix_line_layouts(
            crate::layout::hash::mix_code_block(
                crate::layout::hash::break_key(
                    o.whole ^ super::super::PARAGRAPHS,
                    o.max_width,
                    o.align,
                    None,
                    o.text_indent,
                    o.hanging_indent,
                ),
                o.code_block,
                None,
            ),
            &o.line_layouts,
        );
        if cache_key != non_pretty_key {
            return false;
        }
        let old_spans = k.spans.as_deref().unwrap_or(&[]);
        if old_spans.len() != q.layout_spans.len()
            || (!std::ptr::eq(old_spans.as_ptr(), q.layout_spans.as_ptr())
                && old_spans != q.layout_spans)
        {
            return false;
        }
        let same_doc = match k.model_id {
            Some(prev_model) => {
                k.rev.get().is_some()
                    && q.keyed_hint.is_some_and(|h| {
                        h.model_id == prev_model
                            && h.text_hash == k.text_hash
                            && h.preedit == k.preedit
                    })
            }
            None => k.content.as_deref().is_some_and(|old| {
                old.len() == q.spec.content.len()
                    && (std::ptr::eq(old.as_ptr(), q.spec.content.as_ptr())
                        || old == q.spec.content)
            }),
        };
        same_doc && o.paragraphs.iter().all(|p| !p.is_shaped() || !p.layout.redacted.get())
    })
}

#[cfg(test)]
thread_local! {
    static REBREAK_RUN_RESCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static STAGED_FOUND_STATS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static MATCH_KEY_CMPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SHAPED_REBREAKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
pub(super) fn note_rebreak_run_rescan() {
    #[cfg(test)]
    REBREAK_RUN_RESCANS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_rebreak_run_rescans() -> usize {
    REBREAK_RUN_RESCANS.with(|c| c.replace(0))
}

#[inline]
pub(super) fn note_staged_found(_len: usize, _cap: usize) {
    #[cfg(test)]
    STAGED_FOUND_STATS.with(|c| {
        let (l, m) = c.get();
        c.set((l.saturating_add(_len), m.max(_cap)));
    });
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_staged_found_stats() -> (usize, usize) {
    STAGED_FOUND_STATS.with(|c| c.replace((0, 0)))
}

#[inline]
pub(super) fn note_match_key_cmp() {
    #[cfg(test)]
    MATCH_KEY_CMPS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_match_key_cmps() -> usize {
    MATCH_KEY_CMPS.with(|c| c.replace(0))
}

#[inline]
pub(super) fn note_shaped_rebreak() {
    #[cfg(test)]
    SHAPED_REBREAKS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(in crate::paragraphs) fn take_shaped_rebreaks() -> usize {
    SHAPED_REBREAKS.with(|c| c.replace(0))
}

/// Advances `w_cursor` across `sorted_widgets` to cover the paragraph spanning `a..b`.
#[inline]
pub(super) fn slice_para_widgets<'a>(
    sorted_widgets: &'a [LineWidgetRun],
    w_cursor: &mut usize,
    bytes: &[u8],
    a: usize,
    b: usize,
) -> &'a [LineWidgetRun] {
    let start = *w_cursor;
    if !sorted_widgets.is_empty() {
        while *w_cursor < sorted_widgets.len() && (sorted_widgets[*w_cursor].at as usize) < a {
            *w_cursor += 1;
        }
        let next_a = (b < bytes.len()).then(|| super::super::keying::next_line_start(bytes, b));
        while *w_cursor < sorted_widgets.len() {
            let at = sorted_widgets[*w_cursor].at as usize;
            if next_a.map_or(at <= b, |na| at < na) {
                *w_cursor += 1;
            } else {
                break;
            }
        }
    }
    &sorted_widgets[start..*w_cursor]
}

/// Contiguous slice of non-blank, plain, already-shaped retained records `start_idx..end_idx`
/// spanning document bytes `a..b` in an unchanged-content width-change pass.
#[derive(Clone, Copy)]
pub(super) struct ShapedBatch {
    pub(super) start_idx: usize,
    pub(super) end_idx: usize,
    pub(super) a: usize,
    pub(super) b: usize,
    pub(super) flow: Flow,
}

/// Either a single retained/new record or a batched contiguous slice of shaped rows to re-defer.
pub(super) enum RecordOp {
    Single(usize, Found, Option<(usize, usize, isize)>),
    DeferShaped(ShapedBatch),
}

/// Summary of a retained waiting record that must be re-broken or checked for reuse.
#[derive(Clone, Copy)]
pub(super) struct WaitingMeta {
    pub(super) is_run: bool,
    pub(super) is_fixed_wrap: bool,
    pub(super) width: f32,
    pub(super) lines: u32,
    pub(super) key: u64,
    pub(super) prev_from: Flow,
}

/// Returns `widgets` borrowed when already sorted by byte offset, or stably sorted otherwise.
#[inline]
pub(super) fn sort_line_widgets(widgets: &[LineWidgetRun]) -> Cow<'_, [LineWidgetRun]> {
    if widgets.is_sorted_by_key(|w| w.at) {
        Cow::Borrowed(widgets)
    } else {
        let mut v = widgets.to_vec();
        rune_core::sort::sort_by_u64_key_stable(&mut v, |w| u64::from(w.at));
        Cow::Owned(v)
    }
}

/// Whether this `lay_out_paragraphs` pass is an unchanged-content editable width change over at
/// least [`DEFER_SHAPED_REBREAK_MIN`] already-shaped paragraphs where eligible interior rows may
/// be re-deferred into packed waiting runs.
///
/// Callers must pass `prev_shaped_hint` captured via `RebreakSource::shaped_record_hint` before
/// ownership transfer, because `RebreakSource::Owned` replaces `prev.paragraphs` with an empty
/// `Vec`.
#[allow(clippy::too_many_arguments)]
pub(super) fn should_defer_shaped_rebreak(
    input: bool,
    rebreak: bool,
    rebreak_first: bool,
    prev_poisoned: bool,
    can_defer: bool,
    spec: &TextInput<'_>,
    layout_spans: &[Span],
    no_pills_or_blocks: bool,
    pretty_active: bool,
    max_width: Option<f32>,
    scale: f32,
    style_key: u64,
    forced: Option<Flow>,
    start_flow: Flow,
    shaped_epoch: u64,
    bounds: Option<ReuseBounds>,
    old_len: usize,
    prev_shaped_hint: usize,
    prev: Option<&ParagraphLayout>,
) -> bool {
    if !input
        || !rebreak
        || rebreak_first
        || prev_poisoned
        || !can_defer
        || spec.by_line
        || !layout_spans.is_empty()
        || !no_pills_or_blocks
        || pretty_active
        || spec.redacted
        || !spec.hanging_indent.is_none()
        || !max_width.is_none_or(|w| w.is_finite() && w > 0.0)
        || old_len < DEFER_SHAPED_REBREAK_MIN
        || prev_shaped_hint < DEFER_SHAPED_REBREAK_MIN
    {
        return false;
    }
    if !bounds
        .is_some_and(|b| b.byte_delta == 0 && b.head_len == old_len && b.tail_start == old_len)
    {
        return false;
    }
    prev.is_some_and(|p| {
        p.shaped_epoch.get() == shaped_epoch
            && p.scale.to_bits() == scale.to_bits()
            && p.max_width != max_width
            && p.max_width.is_none_or(|w| w.is_finite() && w > 0.0)
            && p.hanging_indent.is_none()
            && p.text_indent == 0.0
            && p.line_layouts.is_empty()
            && p.line_widgets.is_empty()
            && p.lazy
                .as_deref()
                .is_none_or(|l| l.has_config_parity(spec, scale, style_key, forced, start_flow))
    })
}

/// Resolves and caches `AsciiLine` for shaped-rebreak deferral, reusing `prev.lazy`'s matching
/// `Rc<AsciiLine>` when available. Returns `false` if no ASCII metrics exist or `shaped_epoch`
/// changed while measuring.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_defer_ascii(
    ts: &mut TextSystem,
    ascii: &mut Option<Option<Rc<AsciiLine>>>,
    prev: Option<&ParagraphLayout>,
    spec: &TextInput<'_>,
    scale: f32,
    style_key: u64,
    forced: Option<Flow>,
    start_flow: Flow,
) -> bool {
    let reused = prev
        .and_then(|p| p.lazy.as_deref())
        .filter(|l| l.has_config_parity(spec, scale, style_key, forced, start_flow))
        .map(|l| Rc::clone(&l.ascii));
    let has_m = ascii
        .get_or_insert_with(|| {
            reused.or_else(|| {
                ts.ascii_line_with(spec.style, scale, spec.wrap_anywhere, spec.element_features)
                    .filter(|a| !spec.by_line || a.fixed_pitch)
            })
        })
        .is_some();
    has_m && prev.is_some_and(|p| p.shaped_epoch.get() == ts.shaped_epoch)
}

#[inline]
fn resolve_fw_cfg(
    input: bool,
    can_fw_now: bool,
    m: &AsciiLine,
    spec: &TextInput<'_>,
    scale: f32,
    max_width: Option<f32>,
) -> Option<FixedWrapCfg> {
    can_fw_now
        .then(|| {
            FixedWrapCfg::from_ascii(
                m,
                spec.style.family,
                scale,
                max_width,
                spec.mono_tab_columns,
                spec.wrap_anywhere,
            )
            .and_then(|c| c.with_hanging(spec.hanging_indent))
            .filter(|c| input || !c.proportional)
        })
        .flatten()
}

/// Re-keys a contiguous batch of previously-shaped interior rows into packed waiting runs,
/// reusing any matching prior [`FixedWrapCache`] entries, staging fresh exact break intervals,
/// and allowing interval-certified `!can_shape` wrapping rows to defer only with exact widths
/// (`allow_bounded = true, require_exact_width = true`).
#[allow(clippy::too_many_arguments)]
pub(super) fn key_deferred_shaped_batch(
    spec: &TextInput<'_>,
    layout_spans: &[Span],
    layout_disjoint: bool,
    style_key: u64,
    forced: Option<Flow>,
    max_width: Option<f32>,
    scale: f32,
    can_fw_now: bool,
    m: &AsciiLine,
    pair_cache: &AsciiPairCache,
    prev_wrap_cache: Option<&RefCell<FixedWrapCache>>,
    prev_doc_len: usize,
    epoch_start: u64,
    family_features_hash: u64,
    wrap_cursor: &mut WrapCacheCursor,
    wrap_stage: &mut WrapStage,
    batch: ShapedBatch,
    from: Flow,
    out: &mut Vec<Found>,
) {
    debug_assert!(!spec.by_line, "should_defer_shaped_rebreak requires input && !spec.by_line");
    let fw = resolve_fw_cfg(true, can_fw_now, m, spec, scale, max_width);
    let wc_borrow = fw.and_then(|fw| {
        let wc = prev_wrap_cache?.try_borrow().ok()?;
        let stamp = WrapCacheStamp::from_ascii_cfg(
            prev_doc_len,
            style_key,
            epoch_start,
            family_features_hash,
            m,
            fw,
        );
        wc.matches_stamp(&stamp).then_some(wc)
    });
    let wrap_lookup = wc_borrow
        .as_deref()
        .map(|wc| WrapCacheLookup::new(wc, wrap_cursor, batch.a, batch.a));
    let runs = Runs {
        ascii: m,
        max_width,
        edit: false,
        eager: (0, 0),
        fixed_wrap: fw,
        pairs: Some(pair_cache),
        wrap_stage: fw.is_some().then_some(wrap_stage),
        wrap_lookup,
    };
    let mut no_scan = None;
    key_paragraphs_with_bounded(
        spec,
        layout_spans,
        style_key,
        layout_disjoint,
        batch.a,
        batch.b,
        from,
        forced,
        Some(runs),
        true,
        true,
        &mut no_scan,
        out,
    );
}

/// Advances `orig_i` (with cursor `orig_cur`) across `batch_end` to find the original shaped
/// paragraph matching a non-deferred `Found` entry emitted by [`key_deferred_shaped_batch`].
pub(super) fn match_deferred_kept(
    old: &[Paragraph],
    orig_cur: &mut ShiftCursor<'_>,
    orig_i: &mut usize,
    batch_end: usize,
    rf: &Found,
) -> Option<usize> {
    while *orig_i < batch_end {
        let (os, oe) = old[*orig_i].byte_range_shifted(orig_cur.delta_at(*orig_i));
        if oe > rf.0 || (os == rf.0 && oe == rf.1) {
            if os == rf.0
                && oe == rf.1
                && old[*orig_i].is_shaped()
                && old[*orig_i].key == rf.3
                && old[*orig_i].flow() == rf.2
            {
                let hit = *orig_i;
                *orig_i += 1;
                return Some(hit);
            }
            return None;
        }
        *orig_i += 1;
    }
    None
}

/// Re-breaks one retained waiting record into `out`, reusing `prev_wrap_cache` intervals/groups
/// when complete coverage holds and otherwise re-keying `a..b` via `key_paragraphs_with_bounded`.
#[allow(clippy::too_many_arguments)]
pub(super) fn rebreak_waiting_run(
    ts: &mut TextSystem,
    ascii: &mut Option<Option<Rc<AsciiLine>>>,
    spec: &TextInput<'_>,
    layout_spans: &[Span],
    layout_disjoint: bool,
    input: bool,
    scale: f32,
    max_width: Option<f32>,
    style_key: u64,
    forced: Option<Flow>,
    can_defer: bool,
    can_fw_now: bool,
    can_rebreak_fw_cached: bool,
    eager: (usize, usize),
    pair_cache: &AsciiPairCache,
    prev_wrap_cache: Option<&RefCell<FixedWrapCache>>,
    prev_doc_len: usize,
    epoch_start: u64,
    family_features_hash: u64,
    wrap_cursor: &mut WrapCacheCursor,
    wrap_stage: &mut WrapStage,
    a: usize,
    b: usize,
    old_span: Option<(usize, usize, isize)>,
    meta: WaitingMeta,
    from: Flow,
    out: &mut Vec<Found>,
) {
    out.clear();
    let style = spec.style;
    let (mut cached_ok, mut wc_borrow) = (false, None);
    if can_rebreak_fw_cached
        && let Some((old_a, old_b, delta)) = old_span
        && let Some(prev_wc) = prev_wrap_cache
        && let Some(m) = ascii
            .get_or_insert_with(|| {
                ts.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features)
                    .filter(|a| !spec.by_line || a.fixed_pitch)
            })
            .as_deref()
        && let Some(fw) = resolve_fw_cfg(input, can_fw_now, m, spec, scale, max_width)
        && let Ok(wc) = prev_wc.try_borrow()
    {
        let stamp = WrapCacheStamp::from_ascii_cfg(
            prev_doc_len,
            style_key,
            epoch_start,
            family_features_hash,
            m,
            fw,
        );
        if meta.is_run && (meta.is_fixed_wrap || from == meta.prev_from) {
            cached_ok = try_rebreak_fixed_wrap_run(
                &wc,
                &stamp,
                wrap_cursor,
                m,
                fw,
                spec.content,
                old_a,
                old_b,
                delta,
                meta.lines,
                meta.key,
                from,
                forced,
                style_key,
                Some(pair_cache),
                wrap_stage,
                out,
            );
        }
        if !cached_ok && wc.matches_stamp(&stamp) {
            wc_borrow = Some(wc);
        }
    }
    if !cached_ok {
        let m = if can_defer {
            ascii
                .get_or_insert_with(|| {
                    ts.ascii_line_with(style, scale, spec.wrap_anywhere, spec.element_features)
                        .filter(|a| !spec.by_line || a.fixed_pitch)
                })
                .as_deref()
        } else {
            None
        };
        let rebreak_runs = if let Some(m) = m {
            let fw = resolve_fw_cfg(input, can_fw_now, m, spec, scale, max_width);
            let wrap_lookup = wc_borrow
                .as_deref()
                .zip(old_span)
                .filter(|_| fw.is_some())
                .map(|(wc, (old_a, _, _))| WrapCacheLookup::new(wc, wrap_cursor, old_a, a));
            Some(Runs {
                ascii: m,
                max_width,
                edit: false,
                eager,
                fixed_wrap: fw,
                pairs: Some(pair_cache),
                wrap_stage: (fw.is_some() && (input || !spec.by_line)).then_some(wrap_stage),
                wrap_lookup,
            })
        } else {
            None
        };
        note_rebreak_run_rescan();
        key_paragraphs_with_bounded(
            spec,
            layout_spans,
            style_key,
            layout_disjoint,
            a,
            b,
            from,
            forced,
            rebreak_runs,
            input,
            false,
            &mut ts.line_scan,
            out,
        );
    }
}
