//! Scrollport text-layout walking and clean reused-span skipping for `LayoutBoundary` remounts.

use super::*;

/// Whether `nodes[ni]` (matched to `old` inside a `same_path` reused span with no active reflow
/// widths) is guaranteed to keep its existing text layout without inline placement or relayout.
#[inline]
fn remount_node_text_clean(
    nodes: &[Node],
    ni: usize,
    old: &Node,
    text_epoch: u64,
    scale_bits: u32,
) -> Option<bool> {
    let n = &nodes[ni];
    let Some(tn) = n.cold.text_ref() else {
        return Some(false);
    };
    let spec = &tn.spec;
    let layout = tn.layout.as_ref()?;
    let clean = old.is_moved_stub()
        && !n.deferred_offscreen()
        && !matches!(layout, crate::text::TextLayout::Paragraphs(p) if p.waiting())
        && tn.epoch == text_epoch
        && !n.is_secure()
        && !n.in_secure()
        && n.input.is_none()
        && !spec.redacted
        && spec.cold.live.is_none()
        && spec.cold.advance_in.is_none()
        && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
        && !text_layout::needs_inline_placement(spec)
        && n.local.w > 0.0
        && !n.parent().is_some_and(|p| {
            nodes[p]
                .text_spec()
                .is_some_and(text_layout::needs_inline_placement)
        })
        && n.local.w.to_bits() == old.local.w.to_bits()
        && n.local.h.to_bits() == old.local.h.to_bits()
        && n.same_inset_bits(old);
    clean.then_some(true)
}

/// Collects sorted, non-overlapping clean reused spans `(start, end, has_text)` strictly inside
/// `(new_scroll_idx + 1)..new_scroll_end` so scrollport text layout visits only newly mounted or
/// dirty text nodes (mirroring `solve_inner`'s `clean_text_spans` fast-skip).
fn collect_clean_scrollport_text_spans(
    old_nodes: &[Node],
    nodes: &[Node],
    reused: &[memo_reuse::ReusedSpan],
    new_scroll_idx: usize,
    new_scroll_end: usize,
    text_epoch: u64,
    scale_bits: u32,
) -> Vec<(usize, usize, bool)> {
    debug_assert!(reused.windows(2).all(|w| w[0].new_start + w[0].len <= w[1].new_start));
    let mut out = Vec::new();
    let lo_bound = new_scroll_idx + 1;
    for span in reused {
        if !span.same_path
            || span.old_start + span.len > old_nodes.len()
            || span.new_start + span.len > nodes.len()
        {
            continue;
        }
        let start = span.new_start.max(lo_bound);
        let end = (span.new_start + span.len).min(new_scroll_end);
        if start >= end {
            continue;
        }
        let mut run_start = None::<usize>;
        let mut run_has_text = false;
        for ni in start..end {
            let oi = span.old_start + (ni - span.new_start);
            if let Some(has_text) = remount_node_text_clean(nodes, ni, &old_nodes[oi], text_epoch, scale_bits) {
                if run_start.is_none() {
                    run_start = Some(ni);
                    run_has_text = has_text;
                } else {
                    run_has_text |= has_text;
                }
            } else if let Some(rs) = run_start.take() {
                out.push((rs, ni, run_has_text));
                run_has_text = false;
            }
        }
        if let Some(rs) = run_start {
            out.push((rs, end, run_has_text));
        }
    }
    out
}

impl Measurement<'_> {
    /// Walks `(new_scroll_idx + 1)..new_scroll_end`, skipping clean reused text spans while
    /// `text.text_epoch() == start_text_epoch` and `self.reflow_widths` is empty, and running
    /// [`Self::layout_remount_text_at`] only on newly mounted or dirty text nodes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn layout_remount_scrollport_text(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
        new_scroll_idx: usize,
        new_scroll_end: usize,
        start_text_epoch: u64,
        scale: f32,
        any_kept: &mut bool,
    ) -> usize {
        let clean_text = if text.text_epoch() == start_text_epoch
            && self.reflow_widths.is_none_or(|m| m.is_empty())
        {
            collect_clean_scrollport_text_spans(
                self.nodes,
                nodes,
                reused,
                new_scroll_idx,
                new_scroll_end,
                start_text_epoch,
                scale.to_bits(),
            )
        } else {
            Vec::new()
        };
        let mut text_visited = 0usize;
        let mut clean_idx = 0usize;
        let mut span_idx = 0usize;
        let mut i = new_scroll_idx + 1;
        while i < new_scroll_end {
            if !clean_text.is_empty() && text.text_epoch() == start_text_epoch {
                while clean_idx < clean_text.len() && clean_text[clean_idx].1 <= i {
                    clean_idx += 1;
                }
                if let Some(&(cs, ce, has_text)) = clean_text.get(clean_idx)
                    && cs == i
                {
                    if has_text {
                        *any_kept = true;
                    }
                    i = ce;
                    continue;
                }
            }
            if self.layout_remount_text_at(
                taffy,
                text,
                nodes,
                reused,
                &mut span_idx,
                i,
                scale,
                any_kept,
            ) {
                text_visited += 1;
            }
            i += 1;
        }
        text_visited
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::commit::remount) fn layout_remount_text_at(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
        span_idx: &mut usize,
        i: usize,
        scale: f32,
        any_kept: &mut bool,
    ) -> bool {
        let Some(spec) = nodes[i].text_spec() else {
            return false;
        };
        let ins = self.tables.node_inset(&nodes[i]);
        let detached_inline = nodes[i].local.w == 0.0
            || nodes[i]
                .parent()
                .is_some_and(|p| nodes[p].text_spec().is_some_and(text_layout::needs_inline_placement));
        let raw_w = if detached_inline {
            taffy.box_layout(nodes[i].taffy).w
        } else {
            debug_assert_eq!(
                nodes[i].local.w.to_bits(),
                taffy.box_layout(nodes[i].taffy).w.to_bits()
            );
            nodes[i].local.w
        };
        let w = (raw_w - ins[0] - ins[2]).max(0.0);
        let prev_text_epoch = nodes[i].text_epoch();
        let epoch_stale = prev_text_epoch != text.text_epoch();
        let mut epoch_bumped = false;
        while *span_idx < reused.len() && reused[*span_idx].new_start + reused[*span_idx].len <= i {
            *span_idx += 1;
        }
        let reused_old = reused
            .get(*span_idx)
            .filter(|s| i >= s.new_start && i < s.new_start + s.len)
            .and_then(|s| self.nodes.get(s.old_start + (i - s.new_start)));
        let has_inline = text_layout::needs_inline_placement(spec);
        let is_live = spec.cold.live.is_some();
        let reflow = reused_old.and_then(|old| {
            self.reflow_widths
                .filter(|m| !m.is_empty())
                .and_then(|m| m.get(&old.id).copied())
        });
        let kept_valid = reused_old.is_some_and(|old| {
            if is_live {
                text_layout::can_keep_live_text_layout(
                    &nodes[i],
                    spec,
                    old,
                    self.tables,
                    w,
                    epoch_stale,
                    reflow,
                )
            } else {
                text_layout::can_keep_reused_text_layout(
                    &nodes[i],
                    spec,
                    old,
                    self.tables,
                    w,
                    scale,
                    epoch_stale,
                    reflow,
                )
            }
        });
        if kept_valid {
            *any_kept = true;
            if has_inline {
                inline::place_inline_children(taffy, text, nodes, self.tables, i, scale);
            }
            return true;
        }
        let reflow_relaid = reflow.is_some();
        let had_waiting = matches!(nodes[i].text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting());
        if is_live {
            if nodes[i]
                .cold
                .get()
                .is_some_and(|c| c.live_text_seen.is_some())
            {
                relayout::lay_out_live_text(text, &mut nodes[i], self.tables, w, scale);
                nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
                if has_inline {
                    inline::place_inline_children(taffy, text, nodes, self.tables, i, scale);
                    if reflow_relaid {
                        inline::bump_inline_descendant_epochs(nodes, i);
                    }
                }
                return true;
            }
            if reused_old.is_some() {
                nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
                epoch_bumped = true;
            }
        } else {
            text_layout::release_non_paragraph_layout(&mut nodes[i]);
        }
        relayout::lay_out_text(text, &mut nodes[i], self.tables, w, scale);
        if !epoch_bumped && (reflow_relaid || had_waiting || nodes[i].text_epoch() != prev_text_epoch) {
            nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
        }
        if has_inline {
            inline::place_inline_children(taffy, text, nodes, self.tables, i, scale);
            if reflow_relaid {
                inline::bump_inline_descendant_epochs(nodes, i);
            }
        }
        true
    }
}
