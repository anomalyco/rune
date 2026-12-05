//! Batched post-layout geometry reads for keyed [`TextHighlight`](crate::TextHighlight) ranges
//! mounted inside a vertical scroll viewport ([`Tx::read_highlights_after_layout`],
//! [`Tx::read_highlights_after_layout_with`]).
use super::*;

/// Pre-commit identity of a mounted [`TextHighlight`](crate::TextHighlight): its owning text
/// element's stable [`NodeId`] and authored UTF-8 byte range `start..end`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HighlightAnchor {
    /// Stable runtime node id of the mounted text element owning the highlight.
    pub node: NodeId,
    /// Authored UTF-8 byte range (`start..end`) on that text element.
    pub range: std::ops::Range<usize>,
}

/// Post-layout geometry and identity of one mounted [`TextHighlight`](crate::TextHighlight)
/// resolved inside a vertical scroll viewport.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct HighlightLayout {
    /// Stable runtime node id of the first mounted text element owning this highlight.
    pub node: NodeId,
    /// Authored UTF-8 byte range (`start..end`) of the first matching
    /// [`TextHighlight`](crate::TextHighlight) on `node`.
    pub range: std::ops::Range<usize>,
    /// Union bounding rect `[x, y, w, h]` in window points, after all ancestor viewports'
    /// scrolling. Mounted offscreen highlights still report their scrolled rect.
    pub window_rect: [f32; 4],
    /// Union bounding rect `[x, y, w, h]` relative to the queried vertical scroll viewport's
    /// visible top-left corner (`[0.0, 0.0]` is the viewport top-left; negative `y` lies above
    /// the fold and `y >= viewport_rect[3]` lies below the fold).
    pub viewport_rect: [f32; 4],
    /// Per-line bounding rects `[x, y, w, h]` relative to the queried vertical scroll viewport's
    /// visible top-left corner, in tree and highlight order.
    pub lines: Vec<[f32; 4]>,
}

impl HighlightLayout {
    /// Vertical top edge relative to the queried scroll viewport's top, in points.
    #[inline]
    pub fn top(&self) -> f32 {
        self.viewport_rect[1]
    }

    /// Vertical bottom edge relative to the queried scroll viewport's top, in points.
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.viewport_rect[1] + self.viewport_rect[3]
    }

    /// Unscrolled scroll-content bounding rect `[x, y, w, h]` in points given the parent
    /// [`HighlightLayoutBatch::scroll_offset`].
    #[inline]
    pub fn content_rect(&self, scroll_offset: [f32; 2]) -> [f32; 4] {
        [
            self.viewport_rect[0] + scroll_offset[0],
            self.viewport_rect[1] + scroll_offset[1],
            self.viewport_rect[2],
            self.viewport_rect[3],
        ]
    }

    /// Per-line bounding rects `[x, y, w, h]` shifted into window points using the parent
    /// viewport's window origin `[x, y]`.
    pub fn window_lines(&self, viewport_origin: [f32; 2]) -> Vec<[f32; 4]> {
        self.lines
            .iter()
            .map(|&[x, y, w, h]| [x + viewport_origin[0], y + viewport_origin[1], w, h])
            .collect()
    }

    /// Whether this highlight starts at the same mounted text node and authored UTF-8 byte offset
    /// as `anchor`.
    #[inline]
    pub fn matches_anchor(&self, anchor: &HighlightAnchor) -> bool {
        self.node == anchor.node && self.range.start == anchor.range.start
    }
}

/// Result delivered by [`Tx::read_highlights_after_layout`] and
/// [`Tx::read_highlights_after_layout_with`] after the current frame's commit, layout, and
/// scroll pass finish.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct HighlightLayoutBatch {
    /// The queried vertical scroll viewport's laid-out rect `[x, y, w, h]` in window points
    /// (after any outer scroll viewports' scrolling), or `None` when no live vertical scroll
    /// viewport matched the query's viewport selector.
    pub viewport_rect: Option<[f32; 4]>,
    /// The queried scroll viewport's settled scroll shift `[x, y]` in points (`[0.0, 0.0]` when
    /// `viewport_rect` is `None`; `x` is negated for right-to-left horizontal scroll flows so
    /// adding it recovers unscrolled content coordinates).
    pub scroll_offset: [f32; 2],
    /// The queried scroll viewport's maximum scroll offset `[x, y]` in points (`[0.0, 0.0]` when
    /// `viewport_rect` is `None`).
    pub scroll_max: [f32; 2],
    /// Pre-commit `(node, range)` captured for [`HighlightLayoutQuery::previous_key`] before the
    /// frame's commit ran, when set and resolved to a live highlight inside the queried viewport.
    pub previous_anchor: Option<HighlightAnchor>,
    /// Index into `highlights` of the first resolved highlight containing a live match at the
    /// same `(node, range.start)` as `previous_anchor`, if any.
    pub matched_previous: Option<usize>,
    /// Resolved geometry for each requested key, in request order. Mounted offscreen highlights
    /// still report `Some(...)`; `None` means the key is unmounted, exiting, secure, outside the
    /// queried viewport, empty or fully elided, or `viewport_rect` is `None`.
    pub highlights: Vec<Option<HighlightLayout>>,
}

impl HighlightLayoutBatch {
    /// Unscrolled scroll-content bounding rect `[x, y, w, h]` in points for `highlight`.
    #[inline]
    pub fn content_rect(&self, highlight: &HighlightLayout) -> [f32; 4] {
        highlight.content_rect(self.scroll_offset)
    }

    /// Per-line bounding rects `[x, y, w, h]` in window points for `highlight`.
    pub fn window_lines(&self, highlight: &HighlightLayout) -> Vec<[f32; 4]> {
        let origin = self.viewport_rect.map_or([0.0, 0.0], |[x, y, _, _]| [x, y]);
        highlight.window_lines(origin)
    }
}

/// Specification for a batched post-layout query of mounted
/// [`TextHighlight`](crate::TextHighlight) ranges inside a vertical scroll viewport, passed to
/// [`Tx::read_highlights_after_layout_with`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightLayoutQuery {
    viewport: String,
    keys: Vec<String>,
    previous_key: Option<String>,
}

impl HighlightLayoutQuery {
    /// Queries the highlights named by `keys` inside the vertical scroll viewport named
    /// `viewport`. Both `viewport` and each key accept a plain key or a scoped key path (such as
    /// `"pane/scroll"` or `"row-4/match-0"`).
    pub fn new<K: Into<String>>(
        viewport: impl Into<String>,
        keys: impl IntoIterator<Item = K>,
    ) -> Self {
        Self {
            viewport: viewport.into(),
            keys: keys.into_iter().map(Into::into).collect(),
            previous_key: None,
        }
    }

    /// Captures the pre-commit `(node, range)` anchor of `key` inside `viewport` before the
    /// current commit's text update runs, populating [`HighlightLayoutBatch::previous_anchor`]
    /// and [`HighlightLayoutBatch::matched_previous`].
    pub fn previous_key(mut self, key: impl Into<String>) -> Self {
        self.previous_key = Some(key.into());
        self
    }

    /// Optional form of [`Self::previous_key`].
    pub fn previous_key_opt(mut self, key: Option<impl Into<String>>) -> Self {
        self.previous_key = key.map(Into::into);
        self
    }

    /// Target vertical scroll viewport selector.
    #[inline]
    pub fn viewport(&self) -> &str {
        &self.viewport
    }

    /// Requested highlight key selectors, in order.
    #[inline]
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    /// Optional pre-commit anchor highlight selector.
    #[inline]
    pub fn previous(&self) -> Option<&str> {
        self.previous_key.as_deref()
    }
}

pub(crate) type HighlightReadFn =
    Box<dyn FnOnce(crate::states::States<'_>, HighlightLayoutBatch, &mut Tx)>;

#[derive(Clone, Debug)]
enum AnchorState {
    Uncaptured,
    Captured(Option<HighlightAnchor>),
}

/// Queued post-layout highlight batch read stored inside `TxCold`.
#[derive(Clone)]
pub(crate) struct HighlightReadRequest {
    query: HighlightLayoutQuery,
    anchor: AnchorState,
    f: std::rc::Rc<std::cell::Cell<Option<HighlightReadFn>>>,
}

impl HighlightReadRequest {
    pub(crate) fn new(query: HighlightLayoutQuery, f: HighlightReadFn) -> Self {
        Self {
            query,
            anchor: AnchorState::Uncaptured,
            f: std::rc::Rc::new(std::cell::Cell::new(Some(f))),
        }
    }
}

impl std::fmt::Debug for HighlightReadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HighlightReadRequest")
            .field("viewport", &self.query.viewport)
            .field("keys", &self.query.keys.len())
            .field("previous_key", &self.query.previous_key)
            .finish_non_exhaustive()
    }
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
        cur = nodes[p].parent;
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
            let spec = n.text.as_deref()?;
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
                if h.start >= h.end {
                    return None;
                }
                let hkey = h.key.as_deref()?;
                if !crate::flight::selects_under(key, &n.path, hkey) {
                    return None;
                }
                let (da, db) = super::links::drawn(n, h.start, h.end);
                ((da as usize).min(len) < (db as usize).min(len)).then_some(HighlightAnchor {
                    node: n.id,
                    range: h.start as usize..h.end as usize,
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
        struct NodeHit {
            start: u32,
            end: u32,
            queries: Vec<usize>,
        }

        let mut accum: Vec<Option<Accum>> = (0..query.keys.len()).map(|_| None).collect();
        let mut visit = |i: usize| {
            let n = &nodes[i];
            let Some(spec) = n.text.as_deref() else { return };
            if spec.cold.highlights.is_empty()
                || n.is_secure()
                || self.subtree_exiting(i)
                || self.subtree_unmounted(i)
                || !in_viewport(nodes, i, v)
            {
                return;
            }
            let mut hits: Vec<NodeHit> = Vec::new();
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
                    hits.push(NodeHit { start: h.start, end: h.end, queries: matched });
                }
            }
            if hits.is_empty() {
                return;
            }
            let node_win = self.placed(nodes, i, true);
            let dx = node_win[0] - n.target[0];
            let dy = node_win[1] - n.target[1];
            let boxes = self.span_boxes_indexed(
                n,
                n.target,
                1.0,
                hits.iter().enumerate().map(|(slot, hit)| (slot, hit.start, hit.end)),
            );
            for (slot, r) in boxes {
                let hit = &hits[slot];
                let wx0 = r[0] + dx;
                let wy0 = r[1] + dy;
                let wx1 = r[2] + dx;
                let wy1 = r[3] + dy;
                let vp_line = [wx0 - vp_win[0], wy0 - vp_win[1], wx1 - wx0, wy1 - wy0];
                let is_anchor = previous_anchor
                    .as_ref()
                    .is_some_and(|a| a.node == n.id && a.range.start == hit.start as usize);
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
                                range: hit.start as usize..hit.end as usize,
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
            self.schedule_wakes(one.wakes.drain(..));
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
