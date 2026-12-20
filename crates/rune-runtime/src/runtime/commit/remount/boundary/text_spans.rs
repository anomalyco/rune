//! Scrollport text-layout walking and O(1) clean reused-span skipping for `LayoutBoundary` remounts.

use super::*;

/// Whether `n` (whose `local.w`, `local.h`, and `inset` were already matched bit-for-bit to `old`
/// inside `place_interior_subtree` with `!needs_inline_placement` on both `n` and its parent) is
/// guaranteed to keep its existing text layout without relayout. Returns `Some(true)` for a clean
/// text node, `Some(false)` for a non-text node, and `None` when the node must be visited.
#[inline]
#[doc(hidden)] pub fn remount_node_text_clean_in_span(
    n: &Node,
    old: &Node,
    geom: types::NodeGeom<'_>,
    text_epoch: u64,
    scale_bits: u32,
) -> Option<bool> {
    let Some(tn) = n.cold.text_ref() else {
        return Some(false);
    };
    let spec = &tn.spec;
    let layout_ok = tn.layout.as_ref().map_or(n.layout_released(), |l| {
        !matches!(l, crate::text::TextLayout::Paragraphs(p) if p.waiting())
    });
    let clean = old.is_moved_stub()
        && !n.deferred_offscreen()
        && layout_ok
        && tn.epoch == text_epoch
        && !n.is_secure()
        && !n.in_secure()
        && n.input.is_none()
        && !spec.redacted
        && spec.cold.live.is_none()
        && spec.cold.advance_in.is_none()
        && spec.shape().is_some_and(|(sb, _)| sb == scale_bits)
        && geom.w(n) > 0.0;
    clean.then_some(true)
}

impl Measurement<'_> {
    /// Walks `(new_scroll_idx + 1)..new_scroll_end`, jumping directly past each pre-validated
    /// `(start, end, has_text)` span in `clean_text_spans` in O(1) while `text.text_epoch()`
    /// stays at `start_text_epoch`, and visiting only newly mounted or dirty text nodes.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn layout_remount_scrollport_text(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
        clean_text_spans: &[(usize, usize, bool)],
        new_scroll_idx: usize,
        new_scroll_end: usize,
        start_text_epoch: u64,
        scale: f32,
        any_kept: &mut bool,
    ) -> usize {
        let mut text_visited = 0usize;
        let mut clean_idx = 0usize;
        let mut span_idx = 0usize;
        let mut i = new_scroll_idx + 1;
        while i < new_scroll_end {
            if !clean_text_spans.is_empty() && text.text_epoch() == start_text_epoch {
                while clean_idx < clean_text_spans.len() && clean_text_spans[clean_idx].1 <= i {
                    clean_idx += 1;
                }
                if let Some(&(cs, ce, has_text)) = clean_text_spans.get(clean_idx)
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
    #[doc(hidden)] pub fn layout_remount_text_at(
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
        let cur_g = self.curr_geom(taffy);
        let ins = cur_g.inset(&nodes[i]);
        let nw = cur_g.w(&nodes[i]);
        let detached_inline = nw == 0.0
            || nodes[i]
                .parent()
                .is_some_and(|p| nodes[p].text_spec().is_some_and(text_layout::needs_inline_placement));
        let raw_w = if detached_inline {
            taffy.box_layout(nodes[i].taffy).w
        } else {
            debug_assert_eq!(
                nw.to_bits(),
                taffy.box_layout(nodes[i].taffy).w.to_bits()
            );
            nw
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
                    self.prev_geom(taffy),
                    w,
                    epoch_stale,
                    reflow,
                )
            } else {
                text_layout::can_keep_reused_text_layout(
                    &nodes[i],
                    spec,
                    old,
                    self.prev_geom(taffy),
                    cur_g,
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
                inline::place_inline_children_with_glides(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, i, scale, self.departing_glides);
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
                relayout::lay_out_live_text(text, &mut nodes[i], self.tables, self.curr_geom(taffy), w, scale);
                nodes[i].epoch = crate::runtime::paint::state::next_epoch();
                if has_inline {
                    inline::place_inline_children_with_glides(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, i, scale, self.departing_glides);
                    if reflow_relaid {
                        inline::bump_inline_descendant_epochs(nodes, i);
                    }
                }
                return true;
            }
            if reused_old.is_some() {
                nodes[i].epoch = crate::runtime::paint::state::next_epoch();
                epoch_bumped = true;
            }
        } else {
            crate::runtime::motion::tracks::record_departing_glide(self.departing_glides, &nodes[i]);
            text_layout::release_non_paragraph_layout(&mut nodes[i]);
        }
        relayout::lay_out_text(text, &mut nodes[i], self.tables, self.curr_geom(taffy), w, scale);
        if !epoch_bumped && (reflow_relaid || had_waiting || nodes[i].text_epoch() != prev_text_epoch) {
            nodes[i].epoch = crate::runtime::paint::state::next_epoch();
        }
        if has_inline {
            inline::place_inline_children_with_glides(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, i, scale, self.departing_glides);
            if reflow_relaid {
                inline::bump_inline_descendant_epochs(nodes, i);
            }
        }
        true
    }
}
