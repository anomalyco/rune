//! Width-only horizontal `MinContent` width computation and `O(changed clusters)` incremental
//! maintenance over Stage-1 [`ShapedParagraph`] (`#9373`).
//!
//! Avoids materializing a full width-0 [`BrokenParagraph`](crate::BrokenParagraph) (thousands of
//! single-word lines) when the layout solver requests a horizontal `ComputeSize` minimum width
//! without collapsible vertical margins. Reuses the exact line-break priority, ligature atom
//! grouping, and trailing hanging-whitespace formulas of `engine::breaker::{step, align}` for
//! bit-exact parity with `layout_rich(..., Some(0.0)).width()`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::engine::breaker::splice::IncrementalBreakDiff;
use crate::engine::shaped::{LogicalItem, ShapedParagraph};
use crate::engine::unicode::Whitespace;
use crate::paragraphs::keying::hints::lookup_edit_hint;
use crate::{Alignment, Block, Direction, Flow, Keep, TextDir, TextInput, TextSystem};

use super::incremental::{IncrementalConfigKey, MIN_INCR_TEXT_BYTES};

/// Maximum changed-window cluster count for `O(changed)` incremental min-content updates before
/// falling back to a single-pass width-only scan of the whole [`ShapedParagraph`].
const MAX_MIN_UPDATE_CLUSTERS: usize = 1_024;

#[cfg(test)]
thread_local! {
    static MIN_WIDTH_CACHE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MIN_WIDTH_INC_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MIN_WIDTH_SCAN_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn note_cache_hit() {
    #[cfg(test)]
    MIN_WIDTH_CACHE_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn note_inc_hit() {
    #[cfg(test)]
    MIN_WIDTH_INC_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn note_scan_hit() {
    #[cfg(test)]
    MIN_WIDTH_SCAN_HITS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(crate) fn take_min_width_hits() -> (usize, usize, usize) {
    (
        MIN_WIDTH_CACHE_HITS.with(|c| c.replace(0)),
        MIN_WIDTH_INC_HITS.with(|c| c.replace(0)),
        MIN_WIDTH_SCAN_HITS.with(|c| c.replace(0)),
    )
}

/// Top-two distinct visible line advances at width 0 with exact multiplicities, so splitting or
/// shortening the sole widest word promotes a surviving runner-up without rescanning the paragraph.
///
/// Invariant when `max_count > 0`:
/// - `max` is the exact maximum across all lines, occurring `max_count` times (or saturated at
///   `u32::MAX`, in which case removal fails closed to `None`).
/// - When `second_known` is `true`, no line lies strictly between `second` and `max`; if
///   `second_count > 0`, `second < max` occurs `second_count` times; if `second_count == 0`,
///   no line is strictly smaller than `max`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::layout) struct MinTop2 {
    max: f32,
    max_count: u32,
    second: f32,
    second_count: u32,
    second_known: bool,
}

impl MinTop2 {
    pub(super) const EMPTY: Self = Self {
        max: 0.0,
        max_count: 0,
        second: 0.0,
        second_count: 0,
        second_known: true,
    };

    #[inline]
    pub(in crate::layout) const fn max(self) -> f32 {
        self.max
    }

    #[inline]
    pub(super) fn push(&mut self, lw: f32) {
        if self.max_count == 0 {
            self.max = lw;
            self.max_count = 1;
        } else if lw > self.max {
            self.second = self.max;
            self.second_count = self.max_count;
            self.second_known = true;
            self.max = lw;
            self.max_count = 1;
        } else if lw == self.max {
            self.max_count = self.max_count.saturating_add(1);
        } else if self.second_known {
            if self.second_count == 0 || lw > self.second {
                self.second = lw;
                self.second_count = 1;
            } else if lw == self.second {
                self.second_count = self.second_count.saturating_add(1);
            }
        }
    }

    #[inline]
    pub(super) fn remove(&mut self, lw: f32) -> Option<()> {
        if lw == self.max {
            if self.max_count == 0 || self.max_count == u32::MAX {
                return None;
            }
            self.max_count -= 1;
            return Some(());
        }
        if lw > self.max {
            return None;
        }
        if self.second_known {
            if self.second_count > 0 && lw == self.second {
                if self.second_count == u32::MAX {
                    return None;
                }
                self.second_count -= 1;
                if self.second_count == 0 {
                    self.second = 0.0;
                    self.second_known = false;
                }
            } else if self.second_count == 0 || lw > self.second {
                return None;
            }
        }
        Some(())
    }

    #[inline]
    pub(super) fn promote_if_empty(&mut self) -> Option<()> {
        if self.max_count > 0 {
            return Some(());
        }
        if !self.second_known {
            return None;
        }
        if self.second_count > 0 {
            self.max = self.second;
            self.max_count = self.second_count;
            self.second = 0.0;
            self.second_count = 0;
            self.second_known = false;
        } else {
            *self = Self::EMPTY;
        }
        Some(())
    }
}

#[inline]
const fn is_hanging_ws(ws: Whitespace) -> bool {
    matches!(
        ws,
        Whitespace::Space
            | Whitespace::Tab
            | Whitespace::IdeographicSpace
            | Whitespace::OtherSpaceSeparator
    )
}

#[inline]
fn atom_adv(shaped: &ShapedParagraph, start: usize, end: usize) -> f32 {
    if end == start + 1 {
        shaped.clusters[start].advance
    } else {
        shaped.atom_raw_advance(start, end)
    }
}

#[inline]
fn single_ltr_run_flags(
    shaped: &ShapedParagraph,
    wrap_anywhere: bool,
) -> Option<(usize, usize, bool, bool)> {
    if !shaped.inline_boxes.is_empty()
        || !shaped.para_base_levels.is_empty()
        || !shaped.isolate_events.is_empty()
        || shaped.base_level.is_rtl()
        || shaped.logical_item_count() != 1
        || shaped.runs.len() != 1
        || !matches!(shaped.logical_item(0), LogicalItem::TextRun(0))
        || !shaped.cluster_style_indices().is_empty()
    {
        return None;
    }
    let run = &shaped.runs[0];
    if run.has_multi_span() || run.bidi_level != shaped.base_level {
        return None;
    }
    let style_idx = shaped.run_style_indices.first().copied().unwrap_or(0);
    if !shaped.span_text_wrap(style_idx) {
        return None;
    }
    let (start, end) = (run.cluster_start as usize, run.cluster_end as usize);
    if start > end || end > shaped.clusters.len() {
        return None;
    }
    Some((
        start,
        end,
        wrap_anywhere || shaped.span_overflow_wrap(style_idx),
        shaped.span_preserve_ws(style_idx),
    ))
}

#[inline]
fn is_unconditional_line_start(shaped: &ShapedParagraph, ci: usize) -> bool {
    let clusters = &shaped.clusters;
    let c = clusters[ci];
    if c.is_ligature_cont()
        || !c.is_soft_wrap_before()
        || is_hanging_ws(c.whitespace())
        || c.whitespace() == Whitespace::Newline
    {
        return false;
    }
    let mut a_end = ci + 1;
    while a_end < clusters.len() && clusters[a_end].is_ligature_cont() {
        a_end += 1;
    }
    let adv = atom_adv(shaped, ci, a_end);
    if !(adv.is_finite() && adv > 0.0) {
        return false;
    }
    let mut prev = ci - 1;
    while prev > 0 && clusters[prev].is_ligature_cont() {
        prev -= 1;
    }
    let prev_adv = atom_adv(shaped, prev, ci);
    prev_adv.is_finite() && prev_adv > 0.0
}

#[inline]
fn emit_min_line(
    shaped: &ShapedParagraph,
    line_start: usize,
    bp_ci: usize,
    bp_x: f32,
    preserve_ws: bool,
    is_eof: bool,
    on_line: &mut impl FnMut(f32) -> Option<()>,
) -> Option<()> {
    let clusters = &shaped.clusters;
    let mut raw_hang = 0.0_f32;
    let mut j = bp_ci;
    while j > line_start {
        let a_end = j;
        j -= 1;
        while j > line_start && clusters[j].is_ligature_cont() {
            j -= 1;
        }
        if !is_hanging_ws(clusters[j].whitespace()) {
            break;
        }
        raw_hang += atom_adv(shaped, j, a_end);
    }
    let hanging = if is_eof && preserve_ws {
        raw_hang - (raw_hang - raw_hang.min(bp_x).max(0.0))
    } else {
        raw_hang
    };
    let lw = bp_x - hanging;
    if !lw.is_finite() {
        return None;
    }
    on_line(if lw <= 0.0 { 0.0 } else { lw })
}

fn scan_min_content_range(
    shaped: &ShapedParagraph,
    start: usize,
    end: usize,
    overflow_wrap: bool,
    preserve_ws: bool,
    is_eof: bool,
    mut on_line: impl FnMut(f32) -> Option<()>,
) -> Option<()> {
    if start == end {
        return Some(());
    }
    let clusters = &shaped.clusters;
    if clusters[start].is_ligature_cont() {
        return None;
    }
    let mut line_start = start;
    let mut ci = start;
    let mut x = 0.0_f32;
    let mut soft_break: Option<(usize, f32)> = None;
    let mut emerg_break: Option<(usize, f32)> = None;
    while ci < end {
        let c = clusters[ci];
        let ws = c.whitespace();
        if ws == Whitespace::Newline {
            return None;
        }
        let mut atom_end = ci + 1;
        while atom_end < end && clusters[atom_end].is_ligature_cont() {
            atom_end += 1;
        }
        let adv = atom_adv(shaped, ci, atom_end);
        if !(adv.is_finite() && adv >= 0.0) {
            return None;
        }
        if x != 0.0 {
            if c.is_soft_wrap_before() {
                soft_break = Some((ci, x));
            } else if overflow_wrap {
                emerg_break = Some((ci, x));
            }
        }
        let next_x = x + adv;
        if !next_x.is_finite() {
            return None;
        }
        if next_x <= 0.0 || is_hanging_ws(ws) {
            x = next_x;
            ci = atom_end;
        } else if let Some((bp_ci, bp_x)) = soft_break.take() {
            emerg_break = None;
            emit_min_line(
                shaped,
                line_start,
                bp_ci,
                bp_x,
                preserve_ws,
                false,
                &mut on_line,
            )?;
            line_start = bp_ci;
            ci = bp_ci;
            x = 0.0;
        } else if let Some((bp_ci, bp_x)) = emerg_break.take() {
            emit_min_line(
                shaped,
                line_start,
                bp_ci,
                bp_x,
                preserve_ws,
                false,
                &mut on_line,
            )?;
            line_start = bp_ci;
            ci = bp_ci;
            x = 0.0;
        } else {
            x = next_x;
            ci = atom_end;
        }
    }
    if line_start < end {
        emit_min_line(
            shaped,
            line_start,
            end,
            x,
            preserve_ws,
            is_eof,
            &mut on_line,
        )?;
    }
    Some(())
}

/// Computes the exact width-0 [`MinTop2`] of a plain single-run LTR [`ShapedParagraph`] without
/// constructing a [`BrokenParagraph`](crate::BrokenParagraph). Returns `None` for ineligible input.
pub(in crate::layout) fn scan_min_content_width(
    shaped: &ShapedParagraph,
    wrap_anywhere: bool,
) -> Option<MinTop2> {
    let (start, end, overflow_wrap, preserve_ws) = single_ltr_run_flags(shaped, wrap_anywhere)?;
    let mut top2 = MinTop2::EMPTY;
    scan_min_content_range(shaped, start, end, overflow_wrap, preserve_ws, true, |lw| {
        top2.push(lw);
        Some(())
    })?;
    Some(top2)
}

/// Updates `top2` across a Stage-1 incremental splice `old -> new` by expanding `diff` to matching
/// unconditional width-0 line starts (at most [`MAX_MIN_UPDATE_CLUSTERS`] clusters per window).
pub(super) fn update_min_content_width(
    old: &ShapedParagraph,
    new: &ShapedParagraph,
    diff: IncrementalBreakDiff,
    wrap_anywhere: bool,
    mut top2: MinTop2,
) -> Option<MinTop2> {
    if diff.run_delta != 0 {
        return None;
    }
    let (old_start, old_end, old_ow, old_pw) = single_ltr_run_flags(old, wrap_anywhere)?;
    let (new_start, new_end, new_ow, new_pw) = single_ltr_run_flags(new, wrap_anywhere)?;
    if old_start != 0
        || new_start != 0
        || old_end != old.clusters.len()
        || new_end != new.clusters.len()
        || old_ow != new_ow
        || old_pw != new_pw
    {
        return None;
    }
    let old_diff_lo = old
        .clusters
        .partition_point(|c| (c.byte_start as usize) < diff.diff_start_byte);
    let mut old_diff_hi = old
        .clusters
        .partition_point(|c| (c.byte_start as usize) < diff.diff_end_old_byte);
    while old_diff_hi + 1 < old_end
        && old.clusters[old_diff_hi + 1].byte_start as usize == diff.diff_end_old_byte
    {
        old_diff_hi += 1;
    }
    let new_diff_hi = usize::try_from(old_diff_hi as isize + diff.cluster_delta).ok()?;
    if old_diff_lo > old_diff_hi || old_diff_hi > old_end || new_diff_hi > new_end {
        return None;
    }
    let mut left_ci = old_diff_lo.min(old_end).min(new_end).min(new_diff_hi);
    let mut back_steps = 0usize;
    while left_ci > 0 {
        if left_ci < old_end
            && left_ci < new_end
            && old.clusters[left_ci].byte_start == new.clusters[left_ci].byte_start
            && is_unconditional_line_start(old, left_ci)
            && is_unconditional_line_start(new, left_ci)
        {
            break;
        }
        back_steps += 1;
        if back_steps > MAX_MIN_UPDATE_CLUSTERS {
            return None;
        }
        left_ci -= 1;
    }
    if old_diff_hi - left_ci > MAX_MIN_UPDATE_CLUSTERS
        || new_diff_hi - left_ci > MAX_MIN_UPDATE_CLUSTERS
    {
        return None;
    }
    let mut right_old = old_diff_hi;
    let mut right_new = new_diff_hi;
    while !(right_old == old_end && right_new == new_end) {
        if right_old < old_end
            && right_new < new_end
            && i64::from(old.clusters[right_old].byte_start) + diff.byte_delta as i64
                == i64::from(new.clusters[right_new].byte_start)
            && old.clusters[right_old].flags == new.clusters[right_new].flags
            && old.clusters[right_old].advance.to_bits()
                == new.clusters[right_new].advance.to_bits()
            && is_unconditional_line_start(old, right_old)
            && is_unconditional_line_start(new, right_new)
        {
            break;
        }
        if right_old == old_end || right_new == new_end {
            return None;
        }
        right_old += 1;
        right_new += 1;
        if right_old - left_ci > MAX_MIN_UPDATE_CLUSTERS
            || right_new - left_ci > MAX_MIN_UPDATE_CLUSTERS
        {
            return None;
        }
    }
    scan_min_content_range(
        old,
        left_ci,
        right_old,
        old_ow,
        old_pw,
        right_old == old_end,
        |lw| top2.remove(lw),
    )?;
    top2.promote_if_empty()?;
    scan_min_content_range(
        new,
        left_ci,
        right_new,
        new_ow,
        new_pw,
        right_new == new_end,
        |lw| {
            top2.push(lw);
            Some(())
        },
    )?;
    Some(top2)
}

impl TextSystem {
    fn store_min_top2(
        &mut self,
        shape_key: u64,
        cfg: &IncrementalConfigKey,
        text_len: usize,
        top2: MinTop2,
    ) {
        let epoch = self.shaped_epoch;
        for slot in self.incremental_edit.slots.iter_mut().flatten() {
            if slot.shape_key == shape_key
                && slot.text.len() == text_len
                && slot.config.shaped_epoch == epoch
                && slot.config == *cfg
            {
                slot.min_content_top2 = Some(top2);
                break;
            }
        }
    }

    /// Computes the exact horizontal min-content width (device px, matching
    /// `layout_rich(..., Some(0.0)).width()`) for a plain single-paragraph `spec` without
    /// constructing a width-0 [`BrokenParagraph`](crate::BrokenParagraph).
    ///
    /// When `spec` is not yet cached, prepares it via the normal incremental/cold layout path at
    /// `predicted_width` (or `None` when unknown, so the subsequent `Definite` pass moves it in
    /// place or hits the cache directly) and updates the cached [`MinTop2`] in `O(changed clusters)`
    /// whenever a Stage-1 incremental splice succeeded. Returns `None` on ineligible inputs so the
    /// caller falls back to full width-0 layout.
    #[doc(hidden)]
    pub fn try_measure_min_content_width_only(
        &mut self,
        spec: &TextInput<'_>,
        scale: f32,
        predicted_width: Option<f32>,
    ) -> Option<f32> {
        if !spec.spans.is_empty()
            || !spec.span_styles.is_empty()
            || !spec.pills.is_empty()
            || !spec.span_boxes.is_empty()
            || !spec.inline_boxes.is_empty()
            || !spec.no_wrap_ranges.is_empty()
            || !spec.line_layouts.is_empty()
            || !spec.line_widgets.is_empty()
            || spec.text_indent != 0.0
            || !spec.hanging_indent.is_none()
            || !spec.code_block.is_default()
            || spec.blocks.iter().any(|&b| b != Block::Paragraph)
            || spec.redacted
            || spec.total_fit
            || spec.wrap_trailing_spaces
            || spec.style.size <= 0.0
            || !(scale.is_finite() && scale > 0.0)
            || spec.content.len() < MIN_INCR_TEXT_BYTES
            || spec.content.contains('\n')
        {
            return None;
        }
        let normalized;
        let spec = if spec.by_paragraph {
            if spec.by_line {
                return None;
            }
            let flow = spec
                .paragraphs_flow()
                .or_else(|| {
                    Direction::of(spec.content)
                        .map(|d| if d.is_rtl() { Flow::Rtl } else { Flow::Ltr })
                })
                .unwrap_or_else(|| spec.plaintext_flow());
            if flow == Flow::Rtl {
                return None;
            }
            let shape = spec
                .shape_key
                .map(|k| crate::layout::hash::directed(k, flow.base()));
            normalized = TextInput {
                spans: &[],
                shape_key: shape,
                pills: &[],
                span_boxes: &[],
                inline_boxes: &[],
                pretty: false,
                balance: false,
                dir: TextDir::Fixed(flow),
                ..*spec
            };
            &normalized
        } else {
            spec
        };
        let (has_indented_blocks, fit, pretty) =
            Self::layout_mode_flags(spec, Some(0.0), Alignment::Start);
        if has_indented_blocks || fit || pretty || spec.balance || spec.text_box_trim != crate::TextBoxTrim::None {
            return None;
        }
        self.follow_global_epochs();
        let (shape_key, min_key) = self.compute_layout_keys(
            spec,
            scale,
            Some(0.0),
            Alignment::Start,
            false,
            false,
            false,
        );
        let g = self.generation;
        if let Some(hit) = self.layouts.get_hit_rc(min_key, g) {
            note_cache_hit();
            return Some(hit.width());
        }
        let cfg = IncrementalConfigKey::build(
            self.shaped_epoch,
            self.font_state.family_features_hash,
            spec,
            scale,
            spec.base(),
            spec.is_byte_order(),
            false,
            true,
            spec.language.or(self.font_state.language),
        );
        if let Some(mt) = self
            .incremental_edit
            .slots
            .iter()
            .flatten()
            .find_map(|slot| {
                (slot.shape_key == shape_key
                    && slot.text.len() == spec.content.len()
                    && slot.config == cfg)
                    .then_some(slot.min_content_top2)
                    .flatten()
            })
        {
            note_cache_hit();
            return Some(mt.max());
        }
        if let Some(&prev_key) = self.shape_index.get(&shape_key)
            && let Some(entry) = self.layouts.get(&prev_key)
        {
            let shaped = Arc::clone(&entry.value.shaped);
            let mt = scan_min_content_width(&shaped, spec.wrap_anywhere)?;
            self.store_min_top2(shape_key, &cfg, spec.content.len(), mt);
            note_scan_hit();
            return Some(mt.max());
        }
        let hint_model = lookup_edit_hint(spec.content).map(|h| h.model_id);
        let (slot_def_width, prev_snap) = if let Some((slot_idx, Some(old_key))) =
            self.find_matching_incremental_slot(&cfg, hint_model, true, None)
            && let Some(slot) = self.incremental_edit.slots[slot_idx].as_ref()
            && let Some(entry) = self.layouts.get(&old_key)
        {
            let def_w = entry.value.max_width.filter(|w| w.is_finite() && *w > 0.0);
            let snap = slot.min_content_top2.map(|mt| {
                (
                    slot.shape_key,
                    slot.layout_id,
                    Arc::clone(&entry.value.shaped),
                    mt,
                )
            });
            (def_w, snap)
        } else {
            (None, None)
        };
        let target_w = predicted_width
            .filter(|w| w.is_finite() && *w > 0.0)
            .or(slot_def_width);
        self.incremental_edit.last_diff = None;
        let laid = self.layout_input(spec, scale, target_w, Alignment::Start, Keep::Cached);
        let last_diff = self.incremental_edit.last_diff.take();
        let mt = if let Some((old_sk, old_lid, old_shaped, old_mt)) = prev_snap
            && let Some(ld) = last_diff
            && ld.generation == g
            && ld.old_shape_key == old_sk
            && ld.old_layout_id == old_lid
            && ld.new_shape_key == shape_key
            && let Some(updated) = update_min_content_width(
                &old_shaped,
                &laid.shaped,
                ld.diff,
                spec.wrap_anywhere,
                old_mt,
            ) {
            note_inc_hit();
            updated
        } else {
            let scanned = scan_min_content_width(&laid.shaped, spec.wrap_anywhere)?;
            note_scan_hit();
            scanned
        };
        if self.shaped_epoch == cfg.shaped_epoch
            && self.font_state.family_features_hash == cfg.family_features_hash
        {
            self.store_min_top2(shape_key, &cfg, spec.content.len(), mt);
        }
        Some(mt.max())
    }
}

#[cfg(test)]
#[path = "min_content_tests.rs"]
mod tests;
