//! `El::scroll_anchor`: a viewport keeps the row at the top of its view where it is when a
//! commit changes the content above it, as CSS `overflow-anchor: auto` does. Each commit
//! holds that row with the same `Keep` a `Tx::keep_on_screen` makes, so it follows growth and
//! layout springs too; a commit that changes nothing above the row moves nothing.
use super::*;

/// Returns `true` when every present node in `s`'s subtree matches its corresponding pre-splice
/// last-built node id (identity slot when `old_s == s`, else rigidly shifted by `old_s - s`).
#[inline]
pub(crate) fn subtree_matches_built_ids(
    tree: &types::TreeState,
    s: usize,
    old_s: usize,
) -> bool {
    if !tree.is_present(s) {
        return false;
    }
    let check = |j: usize| {
        let old_j = if old_s == s {
            j
        } else {
            let Some(shifted) = j.checked_sub(s).and_then(|d| old_s.checked_add(d)) else {
                return false;
            };
            shifted
        };
        tree.built_id_at(old_j) == Some(tree.node(j).id)
    };
    if tree.topo_is_synced() {
        tree.walk_present_from(s).all(check)
    } else {
        (0..tree.slot_cap())
            .all(|j| !tree.is_present(j) || !tree.contains_descendant(s, j) || check(j))
    }
}

impl requests::ScrollTables {
    /// Whether viewport `s` anchors now: scrolled off its top, not following its bottom, still
    /// (a hold would stop a fling or a glide where it is), and not already holding a row or
    /// revealing one.
    #[doc(hidden)] pub fn anchor_holds(&self, nodes: &[Node], s: usize) -> bool {
        self.anchor_holds_node(&nodes[s])
    }

    /// `TreeState` counterpart of [`Self::anchor_holds`].
    #[inline]
    #[doc(hidden)] pub fn anchor_holds_tree(&self, tree: &types::TreeState, s: usize) -> bool {
        self.anchor_holds_node(tree.node(s))
    }

    fn anchor_holds_node(&self, n: &Node) -> bool {
        if self.requests.owns(&n.path) { return false; }
        let maintain = n.maintain_visible;
        self.scrolls.get(&n.id).is_some_and(|st| {
            let in_follow_band = maintain
                .and_then(|m| m.threshold())
                .is_some_and(|t| !st.let_down && st.max - st.offset <= f64::from(t));
            (maintain.is_some() || st.offset > 0.5)
                && !in_follow_band
                && !st.pinned()
                && !st.scrolling()
                && !st.direct()
                && st.coast() == 0.0
                && !st.coast_elastic[1]
                && st.glide().is_none()
        })
    }

    /// Clears deferred anchor captures recorded by a scoped retained pass.
    #[inline]
    #[doc(hidden)] pub fn clear_scoped_anchor_skips(&mut self) {
        self.scoped_anchors_skipped = false;
        self.scoped_anchor_skips.clear();
    }

    /// Drops pending requests and any deferred scoped anchor skip for `viewport`.
    #[inline]
    #[doc(hidden)] pub fn cancel_viewport(
        &mut self,
        viewport: &str,
        id: Option<NodeId>,
    ) {
        self.requests.step(requests::Event::CancelViewport { viewport });
        if let Some(id) = id {
            let _ = self.requests.cancel_reveal_for_viewport(id, None);
            if self.scoped_anchors_skipped {
                self.scoped_anchor_skips.retain(|&(_, skip_id)| skip_id != id);
                if self.scoped_anchor_skips.is_empty() {
                    self.scoped_anchors_skipped = false;
                }
            }
        }
    }
}

/// Bounded fallback chain per `El::scroll_anchor` viewport so removing the primary candidate
/// promotes the next surviving visible sibling or descendant.
const MAX_ANCHOR_CANDIDATES: usize = 8;

/// Recursion depth cap for `collect_anchor_candidates` on deeply nested trees.
const MAX_ANCHOR_DEPTH: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum VirtualDepth {
    Outside,
    InList,
    InsideRow,
}

#[derive(Clone, Copy)]
struct AnchorWindow {
    s: usize,
    old_s: usize,
    limit: usize,
    top: f32,
    bottom: f32,
}

impl AnchorWindow {
    #[inline]
    fn drawn_idx(self, j: usize) -> usize {
        super::sticky::shifted_idx(self.old_s, self.s, j)
    }
}

/// Fixed-capacity stack scratch for `anchor_candidates_shifted` (bounded by `MAX_ANCHOR_CANDIDATES`).
struct AnchorCandidates {
    buf: [usize; MAX_ANCHOR_CANDIDATES],
    len: usize,
}

impl AnchorCandidates {
    #[inline] fn new() -> Self { Self { buf: [0; MAX_ANCHOR_CANDIDATES], len: 0 } }
    #[inline] fn clear(&mut self) { self.len = 0; }
    #[inline] fn len(&self) -> usize { self.len }
    #[inline] fn push(&mut self, idx: usize) {
        if self.len < MAX_ANCHOR_CANDIDATES {
            self.buf[self.len] = idx;
            self.len += 1;
        }
    }
    #[inline] fn as_slice(&self) -> &[usize] { &self.buf[..self.len] }
}

impl RuntimeCore {
    /// Before a commit: captures each anchored viewport's visible candidate chain so a surviving
    /// element stays put when content above it changes. Explicit `Tx::keep_on_screen` entries
    /// arrive right after in `capture_keeps` and replace these on the same viewport.
    #[doc(hidden)] pub fn capture_anchor_keeps(&mut self) {
        self.capture_anchor_keeps_scoped(false);
    }

    /// Like [`Self::capture_anchor_keeps`], skipping viewports that neither enclose nor descend
    /// from any `RetainedRegion` in a single snapshotted live batch when `scope_retained` holds
    /// alongside `!self.commit.relayout`. Later invalidations remain queued for the next frame;
    /// if any viewport is skipped, [`Self::restore_scoped_anchor_keeps`] recaptures it before any
    /// non-retained commit, fallback rebuild, or same-frame follow-up commit (including after a
    /// retained splice clears `tree.built`, mapping through `tree.built_id_at` into `paint.drawn`).
    #[doc(hidden)] pub fn capture_anchor_keeps_scoped(&mut self, scope_retained: bool) {
        if !self.tree.built {
            self.restore_scoped_anchor_keeps();
            return;
        }
        self.scroll.clear_scoped_anchor_skips();
        if self.paint.drawn.len() != self.tree.slot_cap() || self.scroll.scrolls.is_empty() {
            return;
        }
        let lists = self.node_lists();
        if lists.scrolls.is_empty() {
            return;
        }
        let scope_retained = scope_retained
            && !self.commit.relayout
            && self.commit.retained.snapshot_live_order();
        let limit = self.tree.slot_cap();
        let mut candidates = AnchorCandidates::new();
        for &s in &lists.scrolls {
            {
                let n = self.tree.node(s);
                if !n.scroll_edges.viewport_anchor() || n.scroll_edges.no_anchor || !n.scroll_axes.y() {
                    continue;
                }
                if !self.scroll.anchor_holds_tree(&self.tree, s) {
                    continue;
                }
                if scope_retained
                    && !self.commit.retained.path_overlaps_pending_batch(n.path.as_str())
                {
                    self.scroll.scoped_anchors_skipped = true;
                    self.scroll.scoped_anchor_skips.push((s, n.id));
                    continue;
                }
            }
            self.capture_viewport_anchor_keep(s, s, limit, &mut candidates);
        }
    }

    fn capture_viewport_anchor_keep(
        &mut self,
        s: usize,
        old_s: usize,
        limit: usize,
        candidates: &mut AnchorCandidates,
    ) {
        self.anchor_candidates_shifted(s, old_s, limit, candidates);
        let Some((&first, rest)) = candidates.as_slice().split_first() else {
            return;
        };
        let fallbacks = rest
            .iter()
            .map(|&i| self.build_keep_candidate_shifted(i, s, old_s))
            .collect();
        let keep = self.build_keep_shifted(first, s, old_s, fallbacks);
        self.scroll
            .requests
            .step(requests::Event::Arrive(requests::Request::Capture(keep)));
    }

    /// Captures any `El::scroll_anchor` viewports skipped by a scoped retained capture against
    /// the last built tree and drawn rects before a fallback rebuild or follow-up commit.
    #[inline]
    #[doc(hidden)] pub fn restore_scoped_anchor_keeps(&mut self) {
        if self.scroll.scoped_anchors_skipped {
            if self.tree.built {
                self.capture_anchor_keeps_scoped(false);
            } else {
                self.restore_scoped_anchor_keeps_from_built();
            }
        }
    }

    /// Recaptures skipped exterior viewports after a retained splice mutated `tree` and cleared
    /// `tree.built`, while `tree.built_id_at`, `paint.drawn`, and `scroll.stuck` still hold the
    /// pre-splice frame. Untouched exterior subtrees keep intact slots and ids.
    #[cold]
    #[inline(never)]
    fn restore_scoped_anchor_keeps_from_built(&mut self) {
        self.scroll.scoped_anchors_skipped = false;
        let mut skips = std::mem::take(&mut self.scroll.scoped_anchor_skips);
        let drawn_len = self.paint.drawn.len();
        if !skips.is_empty()
            && drawn_len > 0
            && !self.tree.built_compacted()
            && self.tree.built_slot_cap() == drawn_len
            && !self.scroll.scrolls.is_empty()
        {
            if !self.tree.topo_is_synced() {
                self.tree.sync_topo();
            }
            let slot_cap = self.tree.slot_cap();
            let mut candidates = AnchorCandidates::new();
            for &(old_s, id) in &skips {
                if self.tree.built_id_at(old_s) != Some(id) {
                    continue;
                }
                let Some(s) = self.tree.slot_of_id(id).filter(|&s| self.tree.is_present(s)) else {
                    continue;
                };
                let n = self.tree.node(s);
                if !n.scroll_edges.viewport_anchor()
                    || n.scroll_edges.no_anchor
                    || !n.scroll_axes.y()
                    || !self.scroll.anchor_holds_tree(&self.tree, s)
                {
                    continue;
                }
                if !subtree_matches_built_ids(&self.tree, s, old_s) {
                    continue;
                }
                let limit = if old_s == s { drawn_len } else { slot_cap };
                self.capture_viewport_anchor_keep(s, old_s, limit, &mut candidates);
            }
        }
        skips.clear();
        self.scroll.scoped_anchor_skips = skips;
    }

    fn anchor_candidate_ok(&self, j: usize, old_j: usize, top: f32, bottom: f32) -> bool {
        let raw = self.paint.drawn[old_j];
        if !(raw[2] > 0.0 && raw[3] > 0.0) { return false; }
        let [_, y, w, h] = self.spatial_offset_xywh(old_j, raw);
        w > 0.0
            && h > 0.0
            && y + h > top + 0.5
            && y < bottom
            && self.tree.node(j).sticky.is_none()
            && !self.tree.node(j).scroll_edges.no_anchor
            && !self.subtree_exiting(j)
    }

    /// Ordered visible anchor candidates inside viewport `s` (CSS Scroll Anchoring §2.2), reading
    /// drawn geometry from the contiguous pre-splice slice starting at `old_s`. Descends into
    /// partially scrolled containers, including tall mounted `virtual_rows` rows whose top lies
    /// above the viewport top, while leaving whole-row virtual lists to `VirtualList`'s own anchor.
    fn anchor_candidates_shifted(
        &self,
        s: usize,
        old_s: usize,
        limit: usize,
        out: &mut AnchorCandidates,
    ) {
        out.clear();
        if self.commit.virtuals.contains_key(self.tree.node(s).path.as_str()) {
            return;
        }
        let view = self.spatial_offset_xywh(old_s, self.paint.drawn[old_s]);
        let top = view[1];
        let win = AnchorWindow { s, old_s, limit, top, bottom: top + view[3] };
        self.collect_anchor_candidates(s, win, VirtualDepth::Outside, MAX_ANCHOR_DEPTH, out);
    }

    /// Walks `parent`'s direct children in tree order. Returns `true` when the first visible
    /// content is a virtual list or direct virtual row whose whole-row anchor should own the
    /// viewport (so callers do not skip past it to later siblings).
    fn collect_anchor_candidates(
        &self,
        parent: usize,
        win: AnchorWindow,
        depth: VirtualDepth,
        depth_left: usize,
        out: &mut AnchorCandidates,
    ) -> bool {
        let parent_present = self.tree.is_present(parent);
        for child in self.tree.children(parent) {
            if (win.old_s != win.s && child < win.s) || child >= win.limit || (parent_present && self.tree.is_exiting(child)) { continue; }
            let old_child = win.drawn_idx(child);
            if !self.anchor_candidate_ok(child, old_child, win.top, win.bottom) { continue; }

            let cn = self.tree.node(child);
            let is_virtual = self.commit.virtuals.contains_key(cn.path.as_str());
            let inner_scroller = cn.scroll.is_some() && cn.scroll_axes.y();
            let child_present = self.tree.is_present(child);
            let has_children = depth_left > 0
                && !inner_scroller
                && self.tree.children(child).any(|c| !(win.old_s != win.s && c < win.s) && c < win.limit && !(child_present && self.tree.is_exiting(c)));
            let starts_above = self.spatial_offset_xywh(old_child, self.paint.drawn[old_child])[1] < win.top - 0.5;

            if is_virtual {
                if starts_above && has_children {
                    let before = out.len();
                    let owned_by_virtual = self.collect_anchor_candidates(
                        child, win, VirtualDepth::InList, depth_left - 1, out,
                    );
                    if out.len() > before {
                        return false;
                    }
                    if owned_by_virtual {
                        return true;
                    }
                } else {
                    return true;
                }
                continue;
            }

            if depth == VirtualDepth::InList {
                if starts_above && has_children {
                    let before = out.len();
                    self.collect_anchor_candidates(
                        child, win, VirtualDepth::InsideRow, depth_left - 1, out,
                    );
                    if out.len() > before {
                        return false;
                    }
                }
                return true;
            }

            if starts_above && has_children {
                let before = out.len();
                let owned_by_virtual = self.collect_anchor_candidates(
                    child, win, depth, depth_left - 1, out,
                );
                if owned_by_virtual && out.len() == before {
                    return true;
                }
                if out.len() == before {
                    out.push(child);
                }
            } else {
                out.push(child);
            }

            if out.len() >= MAX_ANCHOR_CANDIDATES {
                return false;
            }
        }
        false
    }

    /// Resolves the scroll viewport `(viewport_idx, horizontal)` that owns anchored restoration of
    /// mounted node `i`. `Tx::scroll_key_to` and `Tx::scroll_key_center_at` stay strictly vertical
    /// (skipping nested horizontal-only scrollers); `Tx::scroll_to_anchor` targets the X axis only
    /// when `i` sits inside a horizontal `VirtualList` (`El::virtual_cols`).
    fn anchor_viewport_for(&self, i: usize, allow_horiz_virtual: bool) -> Option<(usize, bool)> {
        let mut in_horiz_virtual = false;
        for p in std::iter::successors(Some(i), |&p| self.tree.node(p).parent()) {
            let n = self.tree.node(p);
            if allow_horiz_virtual
                && n.virtual_list()
                && self.commit.virtuals.get(n.path.as_str()).is_some_and(|vl| vl.horizontal)
            {
                in_horiz_virtual = true;
            }
            if n.scroll.is_none() { continue; }
            if in_horiz_virtual {
                if n.scroll_axes.x() { return Some((p, true)); }
            } else if n.scroll_axes.y() {
                return Some((p, false));
            }
        }
        None
    }

    /// The scroll viewport around the element or `TextHighlight` `key`, whether it scrolls
    /// horizontally, and the offset that anchors it `at` points past the viewport's leading edge
    /// (by leading edge or device-pixel-snapped vertical midpoint), before clamping.
    /// A virtual item not mounted yet stands where its list's estimates put it: the jump there
    /// mounts it, and is placed again from its laid-out geometry once it has (`scroll_to_offsets`).
    /// Whether `key` matches a live mounted element or `TextHighlight` (which takes precedence
    /// over unmounted virtual rows in [`Self::anchor_offset`]).
    #[doc(hidden)] pub fn has_mounted_anchor_target(&self, key: &str, mode: offset::ScrollKeyAnchor) -> bool {
        let center = mode == offset::ScrollKeyAnchor::CenterSnapped;
        let found = |scope: Option<&str>, k: &str| {
            self.live_named(scope, k).is_some()
                || if center {
                    self.highlight_inline_target_in_tree(scope, k)
                } else {
                    self.highlight_target_in_tree(scope, k)
                }
                .is_some_and(|(i, _)| !self.subtree_exiting(i))
        };
        found(None, key)
            || key.rmatch_indices('/').any(|(at, _)| found(Some(&key[..at]), &key[at + 1..]))
    }

    #[doc(hidden)] pub fn anchor_offset(&self, key: &str, at: f64, mode: offset::ScrollKeyAnchor) -> Option<(usize, bool, f64)> {
        if !at.is_finite() { return None; }
        let center = mode == offset::ScrollKeyAnchor::CenterSnapped;
        let allow_horiz_virtual = mode == offset::ScrollKeyAnchor::Anchor;
        let found = |scope: Option<&str>, key: &str| {
            self.live_named(scope, key)
                .map(|i| {
                    let y0 = self.node_target(i)[1];
                    (i, false, if center { y0 + self.node_h(self.tree.node(i)) * 0.5 } else { y0 })
                })
                .or_else(|| {
                    let (i, [_, y0, _, y1]) = if center {
                        self.highlight_inline_target_in_tree(scope, key)?
                    } else {
                        self.highlight_target_in_tree(scope, key)?
                    };
                    (!self.subtree_exiting(i)).then_some((i, true, if center { (y0 + y1) * 0.5 } else { y0 }))
                })
        };
        // `"row/mark"`: element or highlight `mark` anywhere inside the element keyed `row`.
        let target = found(None, key).or_else(|| {
            key.rmatch_indices('/').find_map(|(at, _)| found(Some(&key[..at]), &key[at + 1..]))
        });
        if let Some((i, is_hl, y)) = target {
            let (v, horiz) = self.anchor_viewport_for(i, allow_horiz_virtual && !is_hl)?;
            if horiz {
                let (n, vn) = (self.tree.node(i), self.tree.node(v));
                let (nt, vt) = (self.node_target(i), self.node_target(v));
                let start = match vn.flow() {
                    crate::el::Flow::Ltr => nt[0] - vt[0],
                    crate::el::Flow::Rtl => vt[2] - (nt[0] + self.node_w(n)),
                };
                return Some((v, true, (f64::from(start) - at).max(0.0)));
            }
            let origin = self.virtual_layout_origin_between(i, v);
            let raw = (f64::from(y - self.node_target(v)[1]) + origin - at).max(0.0);
            let s = f64::from(self.env.scale);
            let s = if s.is_finite() { s.max(1.0) } else { 1.0 };
            let to = if center { (raw * s).round() / s } else { raw };
            return Some((v, false, to));
        }
        // A row or column that isn't mounted stands where the estimates put it; the jump mounts
        // it and `scroll_to_offsets` places the item or `mark` once it has.
        let (list, index) = self.resolve_virtual_row(None, key)?;
        if list.horizontal && !allow_horiz_virtual { return None; }
        let v = self.tree.slot_of_id(*self.tree.path_ids.get(list.scroll_path.as_str())?)?;
        let axes = self.tree.node(v).scroll_axes;
        if if list.horizontal { !axes.x() } else { !axes.y() } { return None; }
        let mid = if center { list.item_extent_f64(index) * 0.5 } else { 0.0 };
        Some((v, list.horizontal, (list.top + list.pad_start_f64() + list.prefix(list.row_of_item(index)) + mid - at).max(0.0)))
    }

    /// Drops pending keeps, holds, reveals and deferred scoped anchor skips only on the vertical
    /// scroll viewports targeted by queued `scroll_to_bottom` and `scroll_to*` offset requests,
    /// leaving sibling viewports untouched.
    pub(super) fn cancel_destination_viewports(
        &mut self,
        bottom: &[(String, bool)],
        offsets: &[offset::ScrollRequest],
    ) {
        if self.scroll.requests.is_empty() && !self.scroll.scoped_anchors_skipped {
            return;
        }
        for (key, _) in bottom {
            if let Some(i) = self.scroll_viewport(key) {
                let n = self.tree.node(i);
                self.scroll.cancel_viewport(n.path.as_str(), Some(n.id));
            }
        }
        for r in offsets {
            let target = if r.anchor != offset::ScrollKeyAnchor::None {
                self.anchor_offset(&r.key, r.y.unwrap_or(0.0), r.anchor)
                    .and_then(|(i, horiz, _)| (!horiz).then_some(i))
            } else {
                let (rx, ry) = (r.x.filter(|v| !v.is_nan()), r.y.filter(|v| !v.is_nan()));
                ry.and_then(|_| self.scroll_viewport_on(&r.key, rx.is_some(), true))
                    .filter(|&i| self.tree.node(i).scroll_axes.y())
            };
            if let Some(i) = target {
                let n = self.tree.node(i);
                self.scroll.cancel_viewport(n.path.as_str(), Some(n.id));
            }
        }
    }
}
