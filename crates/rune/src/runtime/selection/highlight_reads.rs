//! Batched post-layout geometry reads for keyed [`TextHighlight`](crate::TextHighlight) ranges
//! mounted inside a vertical scroll viewport ([`Tx::read_highlights_after_layout`],
//! [`Tx::read_highlights_after_layout_with`]).
use super::*;

mod types;

pub use types::*;

/// Maps a display-space [`TextHighlight`](crate::TextHighlight) range on node `n` back to its
/// authored/model UTF-8 byte range, inverting active `text_input` display transforms or IME
/// preedit and any static [`TextSpec`] display projection.
fn authored_highlight_range(
    n: &Node,
    spec: &TextSpec,
    h: &crate::text::TextHighlight,
) -> std::ops::Range<usize> {
    if let Some(inp) = n.input.as_deref()
        && (inp.edit.has_display_transforms() || inp.edit.preedit().is_some())
    {
        let map = inp.edit.display_map_cow();
        if h.is_caret() {
            let at = map.display_to_model(h.start as usize);
            return at..at;
        }
        let start = map.display_to_model(h.start as usize);
        let end = map.display_to_model_start(h.end as usize).max(start);
        return start..end;
    }
    if let Some(src) = spec.cold.source.as_deref() {
        if h.is_caret() {
            if let Some((a, _)) = src.inner_source_range(h.start, h.start) {
                let at = a as usize;
                return at..at;
            }
        } else if let Some((a, b)) = src.inner_source_range(h.start, h.end) {
            return a as usize..b as usize;
        }
    }
    h.start as usize..h.end as usize
}

/// Whether node `i` is inside scroll viewport `viewport` without crossing an `El::above` overlay
/// boundary.
fn in_viewport(nodes: &[Node], i: usize, viewport: usize) -> bool {
    let mut cur = Some(i);
    while let Some(p) = cur {
        if p == viewport {
            return true;
        }
        if nodes[p].above.is_some() {
            return false;
        }
        cur = nodes[p].parent();
    }
    false
}

impl RuntimeCore {
    fn is_live_vertical_viewport(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        n.scroll.is_some()
            && n.scroll_axes.y()
            && !self.subtree_exiting(i)
            && !self.subtree_unmounted(i)
    }

    fn live_vertical_scroll_viewport(
        &self,
        index: Option<&super::key_index::KeyIndex>,
        selector: &str,
    ) -> Option<usize> {
        if selector.is_empty() {
            return None;
        }
        if let Some(ix) = index
            && let Some(i) = ix.first_in(&self.tree.nodes, None, selector)
            && self.is_live_vertical_viewport(i)
        {
            return Some(i);
        }
        let has_slash = selector.contains('/');
        (0..self.tree.nodes.len()).find(|&i| {
            self.live_node_matches(i, selector, has_slash) && self.is_live_vertical_viewport(i)
        })
    }

    fn highlight_anchor_in(
        &self,
        index: Option<&super::key_index::KeyIndex>,
        viewport: usize,
        key: &str,
    ) -> Option<HighlightAnchor> {
        if key.is_empty() {
            return None;
        }
        let nodes = &self.tree.nodes;
        let check_node = |i: usize| -> Option<HighlightAnchor> {
            let n = &nodes[i];
            let spec = n.text_spec()?;
            if spec.cold.highlights.is_empty()
                || n.is_secure()
                || self.subtree_exiting(i)
                || self.subtree_unmounted(i)
                || !in_viewport(nodes, i, viewport)
            {
                return None;
            }
            let len = super::links::layout_len(n, spec);
            spec.cold.highlights.iter().find_map(|h| {
                if !h.is_caret() && h.start >= h.end {
                    return None;
                }
                let hkey = h.key.as_deref()?;
                if !crate::flight::selects_under(key, &n.path, hkey) {
                    return None;
                }
                if h.is_caret() {
                    let visible = if let Some(pt) = spec.positioned() {
                        pt.caret(h.start as usize).is_some()
                    } else {
                        let content = spec.display_str(n.input.as_deref());
                        let clamped = content.floor_char_boundary((h.start as usize).min(content.len()));
                        n.elided.is_none_or(|e| e.caret_byte(clamped, content.len()).is_some())
                    };
                    return visible.then(|| HighlightAnchor {
                        node: n.id,
                        range: authored_highlight_range(n, spec, h),
                    });
                }
                let (da, db) = super::links::drawn(n, h.start, h.end);
                ((da as usize).min(len) < (db as usize).min(len)).then(|| HighlightAnchor {
                    node: n.id,
                    range: authored_highlight_range(n, spec, h),
                })
            })
        };
        match index {
            Some(ix) => ix.marked(key).into_iter().find_map(check_node),
            None => (0..nodes.len()).find_map(check_node),
        }
    }

    /// Captures pre-commit `previous_key` anchors for any uncaptured post-layout highlight reads
    /// queued on `tx`, against the current (pre-commit) node tree.
    pub(in crate::runtime) fn capture_highlight_read_anchors(&mut self, tx: &mut Tx) {
        let Some(cold) = tx.cold() else { return };
        if cold.highlight_reads.is_empty() {
            return;
        }
        let mut uncaptured = 0usize;
        let mut anchor_lookups = 0usize;
        for read in &cold.highlight_reads {
            if matches!(read.anchor, AnchorState::Uncaptured) {
                uncaptured += 1;
                if read.query.previous_key.as_deref().is_some_and(|k| !k.is_empty()) {
                    anchor_lookups += 1;
                }
            }
        }
        if uncaptured == 0 {
            return;
        }
        if anchor_lookups > 0 && !self.tree.nodes.is_empty() {
            self.tree.prepare_key_index(self.commit.commit_gen(), anchor_lookups * 2);
        }
        let Some(cold) = tx.cold.as_deref_mut() else { return };
        let index = self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen());
        for read in &mut cold.highlight_reads {
            if !matches!(read.anchor, AnchorState::Uncaptured) {
                continue;
            }
            let captured = read
                .query
                .previous_key
                .as_deref()
                .filter(|k| !k.is_empty())
                .and_then(|prev_key| {
                    let vp = self.live_vertical_scroll_viewport(index, &read.query.viewport)?;
                    self.highlight_anchor_in(index, vp, prev_key)
                });
            read.anchor = AnchorState::Captured(captured);
        }
    }

    /// Resolves one batched highlight layout query against the current post-layout, post-scroll
    /// tree using `index` when available.
    pub(in crate::runtime) fn resolve_highlight_layout_batch(
        &self,
        index: Option<&super::key_index::KeyIndex>,
        query: &HighlightLayoutQuery,
        previous_anchor: Option<HighlightAnchor>,
    ) -> HighlightLayoutBatch {
        let Some(v) = self.live_vertical_scroll_viewport(index, &query.viewport) else {
            return HighlightLayoutBatch {
                viewport_rect: None,
                scroll_offset: [0.0, 0.0],
                scroll_max: [0.0, 0.0],
                previous_anchor,
                matched_previous: None,
                highlights: vec![None; query.keys.len()],
            };
        };
        let nodes = &self.tree.nodes;
        let vp_win = self.placed(nodes, v, true);
        let st = self.scroll.scrolls.get(&nodes[v].id);
        let scroll_offset = st.map_or([0.0, 0.0], |s| [s.x.shift() as f32, s.offset as f32]);
        let scroll_max = st.map_or([0.0, 0.0], |s| [s.x.max as f32, s.max as f32]);
        if query.keys.is_empty() {
            return HighlightLayoutBatch {
                viewport_rect: Some(vp_win),
                scroll_offset,
                scroll_max,
                previous_anchor,
                matched_previous: None,
                highlights: Vec::new(),
            };
        }

        let mut wanted_by_tail: HashMap<&str, Vec<usize>> = HashMap::default();
        for (q_idx, sel) in query.keys.iter().enumerate() {
            if sel.is_empty() {
                continue;
            }
            for tail in super::key_index::tails(sel) {
                wanted_by_tail.entry(tail).or_default().push(q_idx);
            }
        }
        if wanted_by_tail.is_empty() {
            return HighlightLayoutBatch {
                viewport_rect: Some(vp_win),
                scroll_offset,
                scroll_max,
                previous_anchor,
                matched_previous: None,
                highlights: vec![None; query.keys.len()],
            };
        }

        struct Accum {
            node: NodeId,
            range: std::ops::Range<usize>,
            win_union: [f32; 4],
            lines: Vec<[f32; 4]>,
            matched_anchor: bool,
        }
        struct NodeHit<'a> {
            highlight: &'a crate::text::TextHighlight,
            queries: Vec<usize>,
        }

        let mut accum: Vec<Option<Accum>> = (0..query.keys.len()).map(|_| None).collect();
        let mut visit = |i: usize| {
            let n = &nodes[i];
            let Some(spec) = n.text_spec() else { return };
            if spec.cold.highlights.is_empty()
                || n.is_secure()
                || self.subtree_exiting(i)
                || self.subtree_unmounted(i)
                || !in_viewport(nodes, i, v)
            {
                return;
            }
            let mut hits: Vec<NodeHit<'_>> = Vec::new();
            for h in &spec.cold.highlights {
                let Some(hkey) = h.key.as_deref() else { continue };
                let Some(q_indices) = wanted_by_tail.get(hkey) else { continue };
                let mut matched = Vec::new();
                for &q_idx in q_indices {
                    if crate::flight::selects_under(&query.keys[q_idx], &n.path, hkey) {
                        matched.push(q_idx);
                    }
                }
                if !matched.is_empty() {
                    hits.push(NodeHit { highlight: h, queries: matched });
                }
            }
            if hits.is_empty() {
                return;
            }
            let node_win = self.placed(nodes, i, true);
            let dx = node_win[0] - n.target[0];
            let dy = node_win[1] - n.target[1];
            let mut boxes = self.span_boxes_indexed(
                n,
                n.target,
                1.0,
                hits.iter().enumerate().filter_map(|(slot, hit)| {
                    (!hit.highlight.is_caret()).then_some((slot, hit.highlight.start, hit.highlight.end))
                }),
            );
            for (slot, hit) in hits.iter().enumerate() {
                if hit.highlight.is_caret()
                    && let Some(r) = self.highlight_caret_box(n, spec, n.target, 1.0, hit.highlight)
                {
                    boxes.push((slot, r));
                }
            }
            for (slot, r) in boxes {
                let hit = &hits[slot];
                let range = authored_highlight_range(n, spec, hit.highlight);
                let wx0 = r[0] + dx;
                let wy0 = r[1] + dy;
                let wx1 = r[2] + dx;
                let wy1 = r[3] + dy;
                let vp_line = [wx0 - vp_win[0], wy0 - vp_win[1], wx1 - wx0, wy1 - wy0];
                let is_anchor = previous_anchor
                    .as_ref()
                    .is_some_and(|a| a.node == n.id && a.range.start == range.start);
                for &q_idx in &hit.queries {
                    match &mut accum[q_idx] {
                        Some(acc) => {
                            acc.win_union = [
                                acc.win_union[0].min(wx0),
                                acc.win_union[1].min(wy0),
                                acc.win_union[2].max(wx1),
                                acc.win_union[3].max(wy1),
                            ];
                            acc.lines.push(vp_line);
                            acc.matched_anchor |= is_anchor;
                        }
                        slot_acc @ None => {
                            *slot_acc = Some(Accum {
                                node: n.id,
                                range: range.clone(),
                                win_union: [wx0, wy0, wx1, wy1],
                                lines: vec![vp_line],
                                matched_anchor: is_anchor,
                            });
                        }
                    }
                }
            }
        };

        match index {
            Some(ix) => {
                let mut candidates = Vec::new();
                for sel in &query.keys {
                    if !sel.is_empty() {
                        ix.extend_marked(sel, &mut candidates);
                    }
                }
                candidates.sort_unstable();
                candidates.dedup();
                for i in candidates {
                    visit(i);
                }
            }
            None => {
                for i in 0..nodes.len() {
                    visit(i);
                }
            }
        }

        let mut matched_previous = None;
        let highlights = accum
            .into_iter()
            .enumerate()
            .map(|(idx, acc)| {
                let acc = acc?;
                if matched_previous.is_none() && acc.matched_anchor {
                    matched_previous = Some(idx);
                }
                let [x0, y0, x1, y1] = acc.win_union;
                let (w, h) = (x1 - x0, y1 - y0);
                Some(HighlightLayout {
                    node: acc.node,
                    range: acc.range,
                    window_rect: [x0, y0, w, h],
                    viewport_rect: [x0 - vp_win[0], y0 - vp_win[1], w, h],
                    lines: acc.lines,
                })
            })
            .collect();

        HighlightLayoutBatch {
            viewport_rect: Some(vp_win),
            scroll_offset,
            scroll_max,
            previous_anchor,
            matched_previous,
            highlights,
        }
    }

    /// Resolves and delivers batched post-layout highlight reads queued on `tx` after the current
    /// frame's commit, layout, and scroll pass. Mutations and requests made by callbacks take
    /// effect on the next frame.
    pub(in crate::runtime) fn run_post_layout_highlight_reads(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
    ) {
        let reads = tx.take_cold(|cold| &mut cold.highlight_reads);
        if reads.is_empty() {
            return;
        }
        let active: Vec<(HighlightLayoutQuery, Option<HighlightAnchor>, HighlightReadFn)> = reads
            .into_iter()
            .filter_map(|r| {
                let f = r.f.take()?;
                let anchor = match r.anchor {
                    AnchorState::Captured(a) => a,
                    AnchorState::Uncaptured => None,
                };
                Some((r.query, anchor, f))
            })
            .collect();
        if active.is_empty() {
            return;
        }
        let lookups: usize = active.iter().map(|(q, _, _)| q.keys.len() + 1).sum();
        if !self.tree.nodes.is_empty() {
            self.tree.prepare_key_index(self.commit.commit_gen(), lookups);
        }
        let resolved: Vec<(HighlightReadFn, HighlightLayoutBatch)> = {
            let index = self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen());
            active
                .into_iter()
                .map(|(query, anchor, f)| {
                    let batch = self.resolve_highlight_layout_batch(index, &query, anchor);
                    (f, batch)
                })
                .collect()
        };
        let mut ran_shared = false;
        for (f, batch) in resolved {
            let mut one = self.transaction(app);
            let ok = self.run_guarded_handler(app, &mut one, |_this, app, out| {
                f(app.states(), batch, out);
            });
            if !ok {
                self.commit.dirty = true;
                ran_shared = true;
                break;
            }
            let live_only = std::mem::take(&mut one.live_only);
            let stayed_local = live_only || one.local_only;
            if live_only {
                one.commit = Commit::Animate;
                one.motion = None;
                one.follow_edge = false;
                one.color_motion = None;
            } else {
                self.commit.dirty = true;
            }
            if !stayed_local {
                ran_shared = true;
            }
            self.capture_highlight_read_anchors(&mut one);
            self.latch_after_picks(app, &mut one);
            if live_only && !self.commit.dirty && !one.frame_work() {
                let rechecks = one.take_cold(|cold| &mut cold.recheck_held_drag);
                if !rechecks.is_empty() {
                    self.arm_recheck_held_drags(rechecks);
                }
            }
            if std::mem::take(&mut one.request_poll) {
                one.wakes.push(std::time::Duration::ZERO);
            }
            self.schedule_tx_wakes(&mut one);
            merge(&mut self.frame.pending, one);
        }
        if ran_shared {
            app.notify_state_changed();
        }
    }
}

#[cfg(test)]
#[path = "highlight_reads_tests.rs"]
mod tests;
