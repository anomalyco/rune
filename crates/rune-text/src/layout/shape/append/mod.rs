//! Zero-`Weak` bounded [`StreamAppendCache`] for incremental tail-shaping and line-breaking of
//! streamed multi-run (styled or isolate-bearing) single paragraphs (`#12761`).
//!
//! When text (and optional trailing `Span` / `SpanStyle` entries) is purely appended to a long
//! LTR paragraph containing only printable ASCII and [`crate::engine::ascii_table::PUNCT_CHARS`]
//! (including Markdown inline-code `U+202F`, `U+200B`, `U+2066` LRI, and `U+2069` PDI), we pick a
//! `ShapedRun` boundary `seam_byte` near the old end and a guard start `cut_byte` at isolate depth
//! `0` strictly before `seam_byte`, shape only `&text[cut_byte..]`, verify the overlap
//! cluster-by-cluster at 0-ULP fidelity, splice `old[..seam]` with `tail[seam..]`, and re-break
//! only the trailing lines via [`rebreak_incremental_from`].
//!
//! Any non-append edit, prefix span/style mutation, RTL/bidi character, non-`PUNCT_CHARS` scalar,
//! newline/tab/control byte, font-epoch change, or overlap mismatch fails closed to full layout.
//!
//! Never stores `Rc<BrokenParagraph>` or `Weak<BrokenParagraph>`; binds strictly via
//! `(shape_key, last_key, LayoutId)` (or caller-borrowed `prev_hint`) and accounts retained heap
//! bytes to `rune.text.caches` (`CACHES_GAUGE`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use rune_core::zeroize::Zeroizing;

use crate::engine::breaker::splice::{
    IncrementalBreakDiff, rebreak_incremental_from, scan_broken_top2,
};
use crate::engine::shaped::ShapedParagraph;
use crate::engine::{Alignment, BaseDirection, BrokenParagraph};
use crate::layout::cache::CacheLease;
use crate::layout::id::LayoutId;
use crate::layout::shape_styles::ShapeScratch;
use crate::paragraphs::Top2Width;
use crate::{CodeBlockLayout, HangingIndent, Keep, LineHeightMode, SpanStyle, TextInput, TextSystem, WordBreak};

use super::incremental::{IncrementalConfigKey, build_incremental_break_params};
use super::line_break;
use super::prepare::TextScanFlags;

mod meta;
mod splice;

use meta::{ShapingSpan, collect_meta, span_mono_flags, verify_meta_append};
use splice::{choose_cut_and_seam, shaped_is_eligible, splice_shaped_tail};

const APPEND_SLOTS: usize = 2;
/// Minimum UTF-8 byte length eligible for streaming tail-append retention.
pub(crate) const MIN_APPEND_TEXT_BYTES: usize = 1024;
/// Maximum UTF-8 byte length retained per slot (`256 KiB`, `512 KiB` across 2 slots).
pub(crate) const MAX_APPEND_TEXT_BYTES: usize = 256 * 1024;
/// Extra headroom reserved when copying/growing a slot's text buffer.
const TEXT_HEADROOM: usize = 1024;

#[cfg(test)]
thread_local! {
    static APPEND_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static APPEND_SAME_COMMIT_REBREAK_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_stream_append_hits() -> (usize, usize) {
    (
        APPEND_HITS.with(|c| c.replace(0)),
        APPEND_SAME_COMMIT_REBREAK_HITS.with(|c| c.replace(0)),
    )
}

#[derive(Clone, Copy)]
struct SameCommitDiff {
    generation: u32,
    new_shape_key: u64,
    prev_definite_key: u64,
    prev_definite_layout_id: LayoutId,
    prev_top2: Option<[Top2Width; 2]>,
    diff: IncrementalBreakDiff,
}

struct AppendSlot {
    config: IncrementalConfigKey,
    shape_key: u64,
    last_key: u64,
    layout_id: LayoutId,
    text: Zeroizing<String>,
    spans: Vec<ShapingSpan>,
    span_styles: Vec<SpanStyle>,
    has_mono: bool,
    has_smaller_non_mono: bool,
    top2_width: Option<[Top2Width; 2]>,
    same_commit_diff: Option<SameCommitDiff>,
}

impl AppendSlot {
    fn heap_bytes(&self) -> usize {
        let style_extra: usize = self.span_styles.iter().map(SpanStyle::heap_bytes).sum();
        std::mem::size_of::<Self>()
            + self.text.capacity()
            + self.config.heap_bytes()
            + self.spans.capacity() * std::mem::size_of::<ShapingSpan>()
            + self.span_styles.capacity() * std::mem::size_of::<SpanStyle>()
            + style_extra
    }
}

/// 2-slot zero-`Weak`, zero-`Rc` cache backing incremental tail-shaping for streamed styled
/// paragraphs, accounted to `rune.text.caches` (`CACHES_GAUGE`).
#[derive(Default)]
pub(crate) struct StreamAppendCache {
    slots: [Option<Box<AppendSlot>>; APPEND_SLOTS],
    next_evict: usize,
    lease: CacheLease,
}

impl StreamAppendCache {
    pub(crate) fn clear(&mut self) {
        self.slots = [None, None];
        self.next_evict = 0;
        self.lease.set(0);
    }

    fn sync_gauge(&mut self) {
        let bytes: usize = self
            .slots
            .iter()
            .filter_map(Option::as_deref)
            .map(AppendSlot::heap_bytes)
            .sum();
        self.lease.set(bytes);
    }

    pub(super) fn rebind_moved(
        &mut self,
        old_key: u64,
        old_id: LayoutId,
        new_key: u64,
        new_id: LayoutId,
        eligible: bool,
    ) {
        for slot in self.slots.iter_mut().flatten() {
            let hit = slot.layout_id == old_id || slot.last_key == old_key;
            if hit
                || slot.same_commit_diff.is_some_and(|s| {
                    s.prev_definite_key == old_key || s.prev_definite_layout_id == old_id
                })
            {
                slot.same_commit_diff = None;
            }
            if eligible && old_id != 0 && new_id != 0 && slot.layout_id == old_id {
                slot.last_key = new_key;
                slot.layout_id = new_id;
                slot.top2_width = None;
            }
        }
    }

    pub(super) fn rebind_layout_id(&mut self, old: LayoutId, new: LayoutId) {
        if old == 0 || new == 0 || old == new {
            return;
        }
        for slot in self.slots.iter_mut().flatten() {
            if slot.layout_id == old {
                slot.layout_id = new;
            }
            if let Some(scd) = slot.same_commit_diff.as_mut()
                && scd.prev_definite_layout_id == old
            {
                scd.prev_definite_layout_id = new;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    #[cfg(test)]
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.iter().flatten().count()
    }
}

#[inline]
fn scan_is_eligible(scan: TextScanFlags) -> bool {
    scan.is_ascii_or_ext_punct && !scan.has_ctrl && scan.first_tab.is_none() && !scan.has_para_break
}

#[inline]
fn spec_is_eligible(
    spec: &TextInput<'_>,
    keep: Keep,
    stamp_id: bool,
    base: BaseDirection,
    has_script_fallbacks: bool,
) -> bool {
    keep != Keep::Secret
        && !spec.redacted
        && stamp_id
        && base != BaseDirection::Rtl
        && spec.word_break == WordBreak::Normal
        && !spec.wrap_trailing_spaces
        && !spec.balance
        && spec.text_box_trim == crate::TextBoxTrim::None && spec.has_default_font_extras()
        && spec.inline_boxes.is_empty()
        && spec.line_layouts.is_empty()
        && spec.code_block == CodeBlockLayout::DEFAULT
        && spec.style.size > 0.0
        && !has_script_fallbacks
        && (MIN_APPEND_TEXT_BYTES..=MAX_APPEND_TEXT_BYTES).contains(&spec.content.len())
}

impl TextSystem {
    /// Records an eligible non-secret multi-run styled/isolate layout in [`Self::stream_append`].
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_stream_append_slot(
        &mut self,
        spec: &TextInput<'_>,
        scan: TextScanFlags,
        scale: f32,
        max_width: Option<f32>,
        keep: Keep,
        stamp_id: bool,
        base: BaseDirection,
        byte_order: bool,
        no_wrap_analysis: bool,
        allow_keyboard_route: bool,
        shape_key: u64,
        key: u64,
        layout: &BrokenParagraph,
    ) {
        if !spec_is_eligible(spec, keep, stamp_id, base, !self.font_state.script_fallbacks.is_empty() || !self.font_state.family_size_adjust.is_empty())
            || !scan_is_eligible(scan)
            || layout.shaped.runs.len() < 2
            || (spec.spans.is_empty()
                && spec.span_styles.is_empty()
                && layout.shaped.isolate_events.is_empty())
            || !shaped_is_eligible(&layout.shaped)
        {
            return;
        }
        let Some(layout_id) = crate::layout::id::of(layout) else { return };
        let text = spec.content;
        let Some((spans, span_styles)) = collect_meta(text, spec.spans, spec.span_styles) else {
            return;
        };
        let (has_mono, has_smaller_non_mono) = span_mono_flags(spec.spans, spec.style.size);
        let config = IncrementalConfigKey::build(
            self.shaped_epoch,
            self.font_state.family_features_hash,
            spec,
            scale,
            base,
            byte_order,
            no_wrap_analysis,
            allow_keyboard_route,
            spec.language.or(self.font_state.language),
        );
        let top2_width = max_width
            .filter(|w| w.is_finite() && *w >= 0.0)
            .map(|_| scan_broken_top2(layout));
        let target_idx = self
            .stream_append
            .slots
            .iter()
            .position(|s| {
                s.as_deref().is_some_and(|sl| {
                    sl.config == config
                        && ((shape_key != 0 && sl.shape_key == shape_key)
                            || text.as_bytes().starts_with(sl.text.as_bytes())
                            || sl.text.as_bytes().starts_with(text.as_bytes()))
                })
            })
            .or_else(|| self.stream_append.slots.iter().position(Option::is_none))
            .unwrap_or_else(|| {
                let idx = self.stream_append.next_evict % APPEND_SLOTS;
                self.stream_append.next_evict = (idx + 1) % APPEND_SLOTS;
                idx
            });
        let mut owned = String::with_capacity(
            text.len().saturating_add(TEXT_HEADROOM).min(MAX_APPEND_TEXT_BYTES + TEXT_HEADROOM),
        );
        owned.push_str(text);
        self.stream_append.slots[target_idx] = Some(Box::new(AppendSlot {
            config,
            shape_key,
            last_key: key,
            layout_id,
            text: Zeroizing::new(owned),
            spans,
            span_styles,
            has_mono,
            has_smaller_non_mono,
            top2_width,
            same_commit_diff: None,
        }));
        self.stream_append.sync_gauge();
    }

    fn find_append_slot(
        &self,
        cfg: &IncrementalConfigKey,
        text: &str,
        cache: bool,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Option<(usize, Option<u64>)> {
        let tb = text.as_bytes();
        for (idx, slot_opt) in self.stream_append.slots.iter().enumerate() {
            let Some(slot) = slot_opt.as_deref() else { continue };
            let ob = slot.text.as_bytes();
            if slot.config != *cfg
                || tb.len() <= ob.len()
                || ob.is_empty()
                || tb[0] != ob[0]
                || tb[ob.len() - 1] != ob[ob.len() - 1]
                || !tb.starts_with(ob)
            {
                continue;
            }
            if let Some(prev_bp) = prev_hint {
                if crate::layout::id::of(prev_bp) == Some(slot.layout_id) {
                    return Some((idx, None));
                }
            } else if cache {
                let is_match = |e: &crate::Entry<Rc<BrokenParagraph>>| {
                    e.shape() == slot.shape_key
                        && crate::layout::id::of(&e.value) == Some(slot.layout_id)
                };
                if self.layouts.get(&slot.last_key).is_some_and(is_match) {
                    return Some((idx, Some(slot.last_key)));
                }
                if let Some(&sk_key) = self.shape_index.get(&slot.shape_key)
                    && self.layouts.get(&sk_key).is_some_and(is_match)
                {
                    return Some((idx, Some(sk_key)));
                }
            }
        }
        None
    }

    /// Attempts incremental tail-shaping and Stage-2 tail line-breaking for a pure append onto a
    /// previously cached long multi-run paragraph.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_layout_stream_append(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        keep: Keep,
        no_wrap_analysis: bool,
        stamp_id: bool,
        allow_keyboard_route: bool,
        byte_order: bool,
        base: BaseDirection,
        has_indented_blocks: bool,
        fit: bool,
        pretty: bool,
        cache: bool,
        no_inline_extras: bool,
        plain_single: bool,
        shape_key: u64,
        key: u64,
        g: u32,
        scratch: &mut ShapeScratch,
        prev_hint: Option<&BrokenParagraph>,
    ) -> Option<Rc<BrokenParagraph>> {
        if self.stream_append.slots.iter().all(Option::is_none)
            || !no_inline_extras
            || fit
            || has_indented_blocks
            || pretty
            || (!cache && prev_hint.is_none())
            || !spec_is_eligible(spec, keep, stamp_id, base, !self.font_state.script_fallbacks.is_empty() || !self.font_state.family_size_adjust.is_empty())
        {
            return None;
        }
        let text = spec.content;
        let cfg = IncrementalConfigKey::build(
            self.shaped_epoch,
            self.font_state.family_features_hash,
            spec,
            scale,
            base,
            byte_order,
            no_wrap_analysis,
            allow_keyboard_route,
            spec.language.or(self.font_state.language),
        );
        let (slot_idx, old_cache_key) = self.find_append_slot(&cfg, text, cache, prev_hint)?;
        let (new_has_mono, new_has_smaller_non_mono) = span_mono_flags(spec.spans, spec.style.size);

        let (old_len, old_layout_id, old_top2, old_was_definite, cut_byte, seam_ri, seam_byte) = {
            let slot = self.stream_append.slots[slot_idx].as_deref()?;
            let old_len = slot.text.len();
            if !scan_is_eligible(TextScanFlags::scan(&text[old_len..])) {
                return None;
            }
            if spec.line_height_mode == LineHeightMode::Relative
                && !slot.has_mono
                && new_has_mono
                && slot.has_smaller_non_mono
            {
                return None;
            }
            let old_len_u32 = u32::try_from(old_len).ok()?;
            if !verify_meta_append(
                text, old_len_u32, &slot.spans, &slot.span_styles, spec.spans, spec.span_styles,
            ) {
                return None;
            }
            let old_bp: &BrokenParagraph = match prev_hint {
                Some(bp) => bp,
                None => &self.layouts.get(&old_cache_key?)?.value,
            };
            if !shaped_is_eligible(&old_bp.shaped) {
                return None;
            }
            let (cut_byte, seam_ri, seam_byte) =
                choose_cut_and_seam(&old_bp.shaped, slot.text.as_str(), text.len())?;
            let old_was_definite =
                old_cache_key.is_some() && old_bp.max_width.is_some_and(|w| w > 0.0);
            (old_len, slot.layout_id, slot.top2_width, old_was_definite, cut_byte, seam_ri, seam_byte)
        };

        let cut_u32 = u32::try_from(cut_byte).ok()?;
        let mut tail_spans = Vec::new();
        let mut span_id_map = vec![0u32];
        let mut orig_ord = 0u32;
        for s in spec.spans {
            if !(s.start < s.end && s.affects_shaping()) {
                continue;
            }
            orig_ord = orig_ord.saturating_add(1);
            if s.end > cut_u32 {
                let mut ts = s.clone();
                ts.start = s.start.saturating_sub(cut_u32);
                ts.end = s.end - cut_u32;
                tail_spans.push(ts);
                span_id_map.push(orig_ord);
            }
        }
        if spec.line_height_mode == LineHeightMode::Relative && new_has_mono {
            let (tail_has_mono, tail_has_smaller) = span_mono_flags(&tail_spans, spec.style.size);
            if !tail_has_mono && tail_has_smaller {
                return None;
            }
        }
        let mut tail_styles = Vec::new();
        for ss in spec.span_styles {
            if ss.has_effect() && ss.end() > cut_u32 {
                tail_styles.push(ss.with_range(ss.start().saturating_sub(cut_u32), ss.end() - cut_u32));
            }
        }

        let mut tail_spec = TextInput::cut(
            spec, &text[cut_byte..], &tail_spans, &[], &[], &[], &[], &tail_styles,
        );
        tail_spec.text_indent = 0.0;
        tail_spec.hanging_indent = HangingIndent::None;
        tail_spec.total_fit = false;

        let saved_shaped = self.shaped;
        let epoch_before = self.shaped_epoch;
        let font_epoch_before = self.font_state.fonts.mutation_epoch();
        let tail_bp = self.layout_with_scratch(
            &tail_spec, scale, None, Alignment::Start, Keep::Owned, no_wrap_analysis, false,
            allow_keyboard_route, byte_order, base, false, false, false, false, true, 0, 0, g,
            scratch, None,
        );
        self.shaped = saved_shaped;
        scratch.clear_for_reuse();
        if self.shaped_epoch != epoch_before
            || self.font_state.fonts.mutation_epoch() != font_epoch_before
        {
            return None;
        }

        let (new_shaped, old_clusters, old_runs) = {
            let old_bp: &BrokenParagraph = match prev_hint {
                Some(bp) => bp,
                None => &self.layouts.get(&old_cache_key?)?.value,
            };
            if crate::layout::id::of(old_bp) != Some(old_layout_id) {
                return None;
            }
            let spliced = splice_shaped_tail(
                &old_bp.shaped, &tail_bp.shaped, cut_byte, seam_ri, seam_byte, text.len(),
                &span_id_map,
            )?;
            (spliced, old_bp.shaped.clusters.len(), old_bp.shaped.runs.len())
        };
        drop(tail_bp);

        let diff = IncrementalBreakDiff {
            diff_start_byte: seam_byte,
            diff_end_old_byte: old_len,
            diff_end_new_byte: text.len(),
            byte_delta: text.len() as isize - old_len as isize,
            cluster_delta: new_shaped.clusters.len() as isize - old_clusters as isize,
            run_delta: new_shaped.runs.len() as isize - old_runs as isize,
        };

        let (mut layout_rc, mut recycled_cap, _) =
            self.layouts.take_recycled(text.len(), keep == Keep::Owned);
        if Rc::get_mut(&mut layout_rc).is_none() {
            layout_rc = Rc::new(BrokenParagraph::default());
            recycled_cap = 0;
        }
        let target = Rc::get_mut(&mut layout_rc)?;
        let inc_break_out = if !(max_width == Some(0.0) && old_was_definite)
            && let Some(bp) =
                build_incremental_break_params(&new_shaped, text, spec, scale, max_width, align)
        {
            let old_bp_opt: Option<&BrokenParagraph> = match prev_hint {
                Some(b) => Some(b),
                None => old_cache_key.and_then(|k| self.layouts.get(&k).map(|e| &*e.value)),
            };
            old_bp_opt.and_then(|old_bp| {
                rebreak_incremental_from(
                    old_bp, target, &new_shaped, diff, &bp, old_top2,
                    &mut self.engine_scratch.breaker_scratch,
                )
            })
        } else {
            None
        };
        let new_top2 = if let Some(out) = inc_break_out {
            Some(out.top2)
        } else {
            line_break::break_new(
                &mut self.engine_scratch, target, Arc::clone(&new_shaped), text, spec.blocks,
                spec.code_block, spec.text_indent, spec.hanging_indent, spec.line_layouts, false,
                spec.style.size, scale, max_width, spec.wrap_anywhere, false, &[], None, align,
            );
            max_width.filter(|w| w.is_finite() && *w >= 0.0).map(|_| scan_broken_top2(target))
        };

        // Drop our `Arc<ShapedParagraph>` before caching so `strong_count == 1` and `layout_cost`
        // counts Stage-1 bytes.
        drop(new_shaped);
        let finished = self.finish_cold_layout(
            layout_rc, recycled_cap, text, max_width, keep, stamp_id, plain_single,
            plain_single && !pretty, spec.wrap_anywhere, cache, shape_key, key, g,
        );
        let new_layout_id = crate::layout::id::of(&finished).unwrap_or(0);

        match collect_meta(text, spec.spans, spec.span_styles) {
            Some((spans, span_styles)) if new_layout_id != 0 => {
                if let Some(slot) = self.stream_append.slots[slot_idx].as_deref_mut() {
                    if text.len() > slot.text.capacity() {
                        let want = text
                            .len()
                            .saturating_add(TEXT_HEADROOM)
                            .min(MAX_APPEND_TEXT_BYTES + TEXT_HEADROOM);
                        let extra = want.saturating_sub(slot.text.len());
                        slot.text.reserve_exact(extra);
                    }
                    slot.text.push_str(&text[old_len..]);
                    slot.spans = spans;
                    slot.span_styles = span_styles;
                    slot.has_mono = new_has_mono;
                    slot.has_smaller_non_mono = new_has_smaller_non_mono;
                    slot.shape_key = shape_key;
                    slot.last_key = key;
                    slot.layout_id = new_layout_id;
                    if cache && max_width == Some(0.0) && old_was_definite
                        && let Some(prev_def_key) = old_cache_key
                    {
                        slot.same_commit_diff = Some(SameCommitDiff {
                            generation: g,
                            new_shape_key: shape_key,
                            prev_definite_key: prev_def_key,
                            prev_definite_layout_id: old_layout_id,
                            prev_top2: old_top2,
                            diff,
                        });
                        slot.top2_width = None;
                    } else {
                        slot.same_commit_diff = None;
                        slot.top2_width = new_top2;
                    }
                }
            }
            _ => self.stream_append.slots[slot_idx] = None,
        }
        self.stream_append.sync_gauge();
        #[cfg(test)]
        APPEND_HITS.with(|c| c.set(c.get() + 1));
        Some(finished)
    }

    /// Attempts Stage-2 incremental line breaking inside `try_rebreak_cached` for two-pass
    /// `MinContent (Some(0.0)) -> Definite(w)` layouts after a streaming tail append.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_rebreak_append_same_commit(
        &mut self,
        g: u32,
        shape_key: u64,
        spec: &TextInput<'_>,
        scale: f32,
        max_width: Option<f32>,
        align: Alignment,
        shaped: &Arc<ShapedParagraph>,
        target: &mut BrokenParagraph,
    ) -> Option<(usize, [Top2Width; 2])> {
        let (slot_idx, scd) = self.stream_append.slots.iter().enumerate().find_map(|(i, s)| {
            let scd = s.as_deref()?.same_commit_diff?;
            (scd.generation == g && scd.new_shape_key == shape_key).then_some((i, scd))
        })?;
        let break_params =
            build_incremental_break_params(shaped, spec.content, spec, scale, max_width, align)?;
        let old_entry = self.layouts.get(&scd.prev_definite_key)?;
        if crate::layout::id::of(&old_entry.value) != Some(scd.prev_definite_layout_id) {
            return None;
        }
        let out = rebreak_incremental_from(
            &old_entry.value, target, shaped, scd.diff, &break_params, scd.prev_top2,
            &mut self.engine_scratch.breaker_scratch,
        )?;
        #[cfg(test)]
        APPEND_SAME_COMMIT_REBREAK_HITS.with(|c| c.set(c.get() + 1));
        Some((slot_idx, out.top2))
    }

    pub(super) fn finish_append_same_commit_rebreak(
        &mut self,
        slot_idx: usize,
        definite_key: u64,
        layout_id: LayoutId,
        top2: [Top2Width; 2],
    ) {
        if let Some(slot) = self.stream_append.slots[slot_idx].as_deref_mut() {
            slot.last_key = definite_key;
            slot.layout_id = layout_id;
            slot.top2_width = Some(top2);
            slot.same_commit_diff = None;
        }
    }
}

#[cfg(test)]
mod tests;
