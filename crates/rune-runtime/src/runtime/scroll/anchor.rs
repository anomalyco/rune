//! `El::scroll_anchor`: a viewport keeps the row at the top of its view where it is when a
//! commit changes the content above it, as CSS `overflow-anchor: auto` does. Each commit
//! holds that row with the same `Keep` a `Tx::keep_on_screen` makes, so it follows growth and
//! layout springs too; a commit that changes nothing above the row moves nothing.
use super::*;

impl requests::ScrollTables {
    /// Whether viewport `s` anchors now: scrolled off its top, not following its bottom, still
    /// (a hold would stop a fling or a glide where it is), and not already holding a row or
    /// revealing one.
    #[doc(hidden)] pub fn anchor_holds(&self, nodes: &[Node], s: usize) -> bool {
        let path = &nodes[s].path;
        if self.requests.owns(path) { return false; }
        self.scrolls.get(&nodes[s].id).is_some_and(|st| {
            st.offset > 0.5 && !st.pinned() && !st.scrolling() && !st.direct() && st.coast() == 0.0 && !st.coast_elastic[1] && st.glide().is_none()
        })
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

/// Fixed-capacity stack scratch for `anchor_candidates` (bounded by `MAX_ANCHOR_CANDIDATES`).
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
    /// non-retained commit or fallback rebuild.
    #[doc(hidden)] pub fn capture_anchor_keeps_scoped(&mut self, scope_retained: bool) {
        self.scroll.scoped_anchors_skipped = false;
        if !self.tree.built
            || self.paint.drawn.len() != self.tree.nodes.len()
            || self.scroll.scrolls.is_empty()
        {
            return;
        }
        let lists = self.node_lists();
        if lists.scrolls.is_empty() {
            return;
        }
        let scope_retained = scope_retained
            && !self.commit.relayout
            && self.commit.retained.snapshot_live_order();
        let mut candidates = AnchorCandidates::new();
        for &s in &lists.scrolls {
            {
                let n = &self.tree.nodes[s];
                if !n.scroll_edges.viewport_anchor() || n.scroll_edges.no_anchor || !n.scroll_axes.y() {
                    continue;
                }
                if !self.scroll.anchor_holds(&self.tree.nodes, s) {
                    continue;
                }
                if scope_retained
                    && !self.commit.retained.path_overlaps_pending_batch(n.path.as_str())
                {
                    self.scroll.scoped_anchors_skipped = true;
                    continue;
                }
            }
            self.anchor_candidates(s, &mut candidates);
            let Some((&first, rest)) = candidates.as_slice().split_first() else {
                continue;
            };
            let fallbacks = rest
                .iter()
                .map(|&i| self.build_keep_candidate(i, s))
                .collect();
            let keep = self.build_keep(first, s, fallbacks);
            self.scroll
                .requests
                .step(requests::Event::Arrive(requests::Request::Capture(keep)));
        }
    }

    /// Captures any `El::scroll_anchor` viewports skipped by a scoped retained capture against
    /// the intact pre-commit tree and drawn rects before a fallback rebuild or non-retained pass.
    #[inline]
    #[doc(hidden)] pub fn restore_scoped_anchor_keeps(&mut self) {
        if self.scroll.scoped_anchors_skipped {
            self.capture_anchor_keeps_scoped(false);
        }
    }

    fn anchor_candidate_ok(&self, j: usize, top: f32, bottom: f32) -> bool {
        let [_, y, w, h] = self.paint.drawn[j];
        w > 0.0
            && h > 0.0
            && y + h > top + 0.5
            && y < bottom
            && self.tree.nodes[j].sticky.is_none()
            && !self.tree.nodes[j].scroll_edges.no_anchor
            && !self.subtree_exiting(j)
    }

    /// Ordered visible anchor candidates inside viewport `s` (CSS Scroll Anchoring §2.2).
    /// Descends into partially scrolled containers, including tall mounted `virtual_rows` rows
    /// whose top lies above the viewport top, while leaving whole-row virtual lists to
    /// `VirtualList`'s own anchor path.
    fn anchor_candidates(&self, s: usize, out: &mut AnchorCandidates) {
        out.clear();
        if self.commit.virtuals.contains_key(self.tree.nodes[s].path.as_str()) {
            return;
        }
        let top = self.paint.drawn[s][1];
        let bottom = top + self.paint.drawn[s][3];
        self.collect_anchor_candidates(s, top, bottom, VirtualDepth::Outside, MAX_ANCHOR_DEPTH, out);
    }

    /// Walks `parent`'s direct children in tree order. Returns `true` when the first visible
    /// content is a virtual list or direct virtual row whose whole-row anchor should own the
    /// viewport (so callers do not skip past it to later siblings).
    fn collect_anchor_candidates(
        &self,
        parent: usize,
        top: f32,
        bottom: f32,
        depth: VirtualDepth,
        depth_left: usize,
        out: &mut AnchorCandidates,
    ) -> bool {
        let mut j = parent + 1;
        while j < self.tree.nodes.len() && self.tree.nodes[j].parent().is_some_and(|p| p >= parent) {
            let child = j;
            j += 1;
            while j < self.tree.nodes.len() && self.tree.nodes[j].parent().is_some_and(|p| p >= child) {
                j += 1;
            }
            if self.tree.nodes[child].parent() != Some(parent) { continue; }
            if !self.anchor_candidate_ok(child, top, bottom) { continue; }

            let is_virtual = self.commit.virtuals.contains_key(self.tree.nodes[child].path.as_str());
            let inner_scroller = self.tree.nodes[child].scroll.is_some() && self.tree.nodes[child].scroll_axes.y();
            let has_children = depth_left > 0 && !inner_scroller && child + 1 < j;
            let starts_above = self.paint.drawn[child][1] < top - 0.5;

            if is_virtual {
                if starts_above && has_children {
                    let before = out.len();
                    let owned_by_virtual = self.collect_anchor_candidates(
                        child, top, bottom, VirtualDepth::InList, depth_left - 1, out,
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
                        child, top, bottom, VirtualDepth::InsideRow, depth_left - 1, out,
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
                    child, top, bottom, depth, depth_left - 1, out,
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
        for p in std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent()) {
            let n = &self.tree.nodes[p];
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
    #[doc(hidden)] pub fn anchor_offset(&self, key: &str, at: f64, mode: offset::ScrollKeyAnchor) -> Option<(usize, bool, f64)> {
        if !at.is_finite() { return None; }
        let center = mode == offset::ScrollKeyAnchor::CenterSnapped;
        let allow_horiz_virtual = mode == offset::ScrollKeyAnchor::Anchor;
        let found = |scope: Option<&str>, key: &str| {
            self.live_named(scope, key)
                .map(|i| {
                    let y0 = self.tree.nodes[i].target[1];
                    (i, false, if center { y0 + self.tree.nodes[i].local.h * 0.5 } else { y0 })
                })
                .or_else(|| {
                    let (i, [_, y0, _, y1]) = if center {
                        self.highlight_inline_target_in(&self.tree.nodes, scope, key)?
                    } else {
                        self.highlight_target_in(&self.tree.nodes, scope, key)?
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
                let (n, vn) = (&self.tree.nodes[i], &self.tree.nodes[v]);
                let start = match vn.flow() {
                    crate::el::Flow::Ltr => n.target[0] - vn.target[0],
                    crate::el::Flow::Rtl => vn.target[2] - (n.target[0] + n.local.w),
                };
                return Some((v, true, (f64::from(start) - at).max(0.0)));
            }
            let origin = self.virtual_layout_origin_between(i, v);
            let raw = (f64::from(y - self.tree.nodes[v].target[1]) + origin - at).max(0.0);
            let s = f64::from(self.env.scale);
            let s = if s.is_finite() { s.max(1.0) } else { 1.0 };
            let to = if center { (raw * s).round() / s } else { raw };
            return Some((v, false, to));
        }
        // A row or column that isn't mounted stands where the estimates put it; the jump mounts
        // it and `scroll_to_offsets` places the item or `mark` once it has.
        let (list, index) = self.resolve_virtual_row(None, key)?;
        if list.horizontal && !allow_horiz_virtual { return None; }
        let v = *self.tree.node_index.get(self.tree.path_ids.get(list.scroll_path.as_str())?)?;
        let axes = self.tree.nodes[v].scroll_axes;
        if if list.horizontal { !axes.x() } else { !axes.y() } { return None; }
        let mid = if center { list.item_extent_f64(index) * 0.5 } else { 0.0 };
        Some((v, list.horizontal, (list.top + list.pad_start_f64() + list.prefix(list.row_of_item(index)) + mid - at).max(0.0)))
    }
}
