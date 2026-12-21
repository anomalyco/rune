//! Where a drag across a selection group's texts lands: texts whose boxes overlap vertically
//! form bands, and the point picks a text in the band it is in.

use super::virtual_selection::EndRef;
use crate::runtime::RuntimeCore;

/// Subpixel vertical overlap ignored when merging `selection_group` texts into a shared horizontal
/// band (covers the 1/64 px layout rounding grid plus float slack from separate `top` + `height`).
const BAND_OVERLAP_EPS: f32 = 1.0 / 64.0 + 1e-4;

/// Generation stamp validating [`GroupBandCache`] for one static `selection_group` layout.
#[derive(Clone, Copy, PartialEq, Eq)]
struct GroupBandStamp {
    group_id: crate::NodeId,
    group_slot: usize,
    nodes_gen: u64,
    commit_gen: u64,
    drawn_gen: u64,
    hit_geom_gen: u64,
    presence_gen: u64,
    mutation_gen: u64,
    frame_land_gen: u64,
    store_mut_gen: u64,
    any_touch_seq: u64,
    track_remove_gen: u64,
    focus_gen: u64,
    spatial_hash: u64,
    scale_bits: u32,
    focus_keyboard: bool,
}

/// Cached sorted visible text boxes and merged horizontal bands for `RuntimeCore::group_point`,
/// reused across static `selection_group` pointer moves and released on rest.
#[derive(Default)]
pub(crate) struct GroupBandCache {
    stamp: Option<GroupBandStamp>,
    boxes: Vec<(usize, [f32; 4])>,
    bands: Vec<(f32, f32, usize, usize)>,
}

impl GroupBandCache {
    /// Clears cached `selection_group` hit-band tables and releases their heap capacity.
    #[inline]
    pub(crate) fn rest(&mut self) {
        self.stamp = None;
        self.boxes.clear();
        self.boxes.shrink_to_fit();
        self.bands.clear();
        self.bands.shrink_to_fit();
    }
}

/// How far `v` is outside `[lo, hi]`.
fn dist_axis(lo: f32, hi: f32, v: f32) -> f32 { (lo - v).max(v - hi).max(0.0) }

/// Orders `selection_group` boxes by top edge (`f32::total_cmp`), then node index.
pub(super) fn group_box_lt(a: &(usize, [f32; 4]), b: &(usize, [f32; 4])) -> bool {
    (rune_core::sort::f32_sort_key(a.1[1]), a.0) < (rune_core::sort::f32_sort_key(b.1[1]), b.0)
}

/// Groups top-sorted `(node, [x0, y0, x1, y1])` boxes into horizontal bands `(top, bottom, from, to)`.
/// Hairline overlaps (`<= BAND_OVERLAP_EPS`) stay in separate bands so stacked texts don't merge.
#[doc(hidden)] pub fn group_bands(boxes: &[(usize, [f32; 4])]) -> Vec<(f32, f32, usize, usize)> {
    let mut bands = Vec::new();
    group_bands_into(boxes, &mut bands);
    bands
}

/// Clears `bands` and populates it with merged horizontal bands `(top, bottom, from, to)` for
/// top-sorted `boxes`, reusing `bands`'s existing heap capacity.
fn group_bands_into(boxes: &[(usize, [f32; 4])], bands: &mut Vec<(f32, f32, usize, usize)>) {
    bands.clear();
    for (k, &(_, r)) in boxes.iter().enumerate() {
        match bands.last_mut() {
            Some(b) if b.1 - r[1] > BAND_OVERLAP_EPS => { b.1 = b.1.max(r[3]); b.3 = k + 1; }
            _ => bands.push((r[1], r[3], k, k + 1)),
        }
    }
}

/// Picks the best candidate across bands covering `y`: prefers a box containing `(x, y)`, then
/// nearest in `x` (keeping table-row drags below a short cell in that cell), then nearest in `y`,
/// then `anchor` on exact overlap ties.
#[doc(hidden)] pub fn pick_band_text(
    boxes: &[(usize, [f32; 4])],
    bands: &[(f32, f32, usize, usize)],
    anchor: Option<usize>,
    x: f32,
    y: f32,
) -> Option<usize> {
    let rank = |&(j, r): &(usize, [f32; 4])| {
        let inside = x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        (!inside, dist_axis(r[0], r[2], x), dist_axis(r[1], r[3], y), Some(j) != anchor)
    };
    bands.iter()
        .filter(|b| y >= b.0 && y < b.1)
        .flat_map(|b| boxes[b.2..b.3].iter().copied())
        .min_by(|p, q| {
            let (a, b) = (rank(p), rank(q));
            a.0.cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        })
        .map(|(j, _)| j)
}

impl RuntimeCore {
    /// Visits group `g`'s selectable texts in tree order (matching [`Self::member`]), pruning
    /// nested `selection_group`, exiting, and `inert` subtrees via `PreorderCursor::skip_subtree`
    /// instead of calling `group_of` / `subtree_exiting` per node. (`skip_subtree` may still
    /// ascend via `next_skip_within` to reach the next unvisited branch, and `is_selectable`
    /// still calls `is_text_hidden`, which walks ancestors for inherited opacity and clipping.)
    /// Modal blocking is checked per selectable node rather than pruned because an active modal
    /// or modal-exempt descendant can sit inside a blocked ancestor.
    pub(super) fn visit_group_texts(&self, g: usize, mut visit: impl FnMut(usize)) {
        let Some(root) = self.tree.get_node(g) else { return };
        if !root.selection_group() || root.inert() {
            return;
        }
        let check_exit = !self.scene.exiting().is_empty();
        if check_exit && self.subtree_exiting(g) {
            return;
        }
        let has_modal = self.kbd.modal_scope.is_some();
        let mut cur = self.tree.walk_preorder_skip(g);
        if cur.next().is_none() {
            return;
        }
        while let Some(j) = cur.next() {
            let node = self.tree.node(j);
            if node.inert() || (check_exit && self.is_exiting(node.id)) {
                cur.skip_subtree(j);
                continue;
            }
            let is_group = node.selection_group();
            if self.is_selectable(j) && (!has_modal || self.selection_allowed(j)) {
                visit(j);
            }
            if is_group {
                cur.skip_subtree(j);
            }
        }
    }

    /// Returns a stamp when `group_point` can cache sorted boxes and bands for group `g` (`None`
    /// while retained layers, active tracks, pending scene updates, exiting nodes, or an active
    /// modal scope exist, or before `inh_scratch` matches `nodes`).
    fn group_band_stamp(&self, g: usize, group_id: crate::NodeId) -> Option<GroupBandStamp> {
        if !self.tree.built
            || self.paint.inh_scratch.len() != self.tree.nodes.len()
            || self.paint.has_active_retained_layers()
            || self.kbd.modal_scope.is_some()
            || self.scene.store().active_len() != 0
            || self.scene.has_pending_present()
            || !self.scene.exiting().is_empty()
        {
            return None;
        }
        let store = self.scene.store();
        Some(GroupBandStamp {
            group_id,
            group_slot: g,
            nodes_gen: self.tree.nodes_gen(),
            commit_gen: self.commit.commit_gen(),
            drawn_gen: self.paint.drawn_gen(),
            hit_geom_gen: self.tree.hit_geom_gen,
            presence_gen: self.scene.presence_gen(),
            mutation_gen: self.scene.mutation_gen(),
            frame_land_gen: self.scene.frame_land_gen(),
            store_mut_gen: self.scene.store_mut_gen(),
            any_touch_seq: store.any_touch_seq(),
            track_remove_gen: store.track_remove_gen(),
            focus_gen: self.kbd.focus_gen,
            spatial_hash: self.paint.spatial.content_hash(),
            scale_bits: self.env.scale.to_bits(),
            focus_keyboard: self.kbd.focus.keyboard(),
        })
    }

    /// Resolves `(node, byte)` when pointer `y` falls outside every horizontal band.
    fn pick_group_gap(
        &self,
        boxes: &[(usize, [f32; 4])],
        bands: &[(f32, f32, usize, usize)],
        anchor: EndRef,
        y: f32,
    ) -> Option<(usize, usize)> {
        let texts = |b: &(f32, f32, usize, usize)| boxes[b.2..b.3].iter().map(|t| t.0);
        let above = bands.iter().rev().find(|b| b.1 <= y);
        let below = bands.iter().find(|b| b.0 > y);
        match (above, below) {
            (a, Some(b))
                if a.is_none()
                    || self.tree_order(EndRef::Mounted(texts(b).min()?))
                        <= self.tree_order(anchor) =>
            {
                Some((texts(b).min()?, 0))
            }
            (Some(a), _) => texts(a).max().map(|j| (j, self.content_of(j).len())),
            _ => None,
        }
    }

    /// The text of group `g` a drag from `anchor` reaches at (x, y), and the byte there. Texts
    /// whose boxes overlap vertically past rounding (a table row's cells) form a band; in a band
    /// the point prefers a box containing it, then nearest across, then nearest vertically, then
    /// `anchor` on exact overlap ties. Between bands a drag down stops at the end of the band
    /// above, and a drag up at the start of the band below, so it reaches no further than the
    /// pointer has. On cache hits this skips the subtree walk, `shown_box`, sort, and band merge
    /// while still scanning the cached bands for `y`.
    #[doc(hidden)] pub fn group_point(
        &mut self,
        g: usize,
        anchor: EndRef,
        x: f32,
        y: f32,
    ) -> Option<(usize, usize)> {
        let root = self.tree.get_node(g)?;
        if !root.selection_group() || root.inert() {
            return None;
        }
        let stamp = self.group_band_stamp(g, root.id);
        let mut cache = std::mem::take(&mut self.edit.group_bands);
        if stamp.is_none() || cache.stamp != stamp {
            cache.boxes.clear();
            self.visit_group_texts(g, |j| {
                if let Some(r) = self.shown_box(j) {
                    cache.boxes.push((j, r));
                }
            });
            rune_core::sort::small_sort_unstable_by(&mut cache.boxes, group_box_lt);
            group_bands_into(&cache.boxes, &mut cache.bands);
            cache.stamp = stamp;
        }
        let anchor_node = match anchor {
            EndRef::Mounted(i) => Some(i),
            EndRef::Offscreen(..) => None,
        };
        let hit = pick_band_text(&cache.boxes, &cache.bands, anchor_node, x, y);
        let gap = if hit.is_none() {
            self.pick_group_gap(&cache.boxes, &cache.bands, anchor, y)
        } else {
            None
        };
        self.edit.group_bands = cache;
        if let Some(j) = hit {
            self.ensure_text_layout(j);
            return Some((j, self.text_index_at(j, x, y)?));
        }
        gap
    }

    /// The part of text `j` (x0, y0, x1, y1) that shows inside the clips around it, None when
    /// none does. Text clipped out of sight can lie under the words that show (a folded part
    /// above them, or the hidden lines of a long folded prompt), and a drag that reached it
    /// selected everything between it and the press.
    #[doc(hidden)] pub fn shown_box(&self, j: usize) -> Option<[f32; 4]> {
        if self.is_text_hidden(j) { return None; }
        let r = self.drawn_box(j);
        if !self.tree.built || self.paint.inh_scratch.len() != self.tree.nodes.len() {
            return Some(r);
        }
        if self.paint.drawn.get(j).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0) {
            return None;
        }
        let parent_clip = self.screen_clip_of_parent(Some(j)).map(|v| v / self.env.scale);
        let c = self.presented_clip_for(j, parent_clip, true);
        let v = [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[2]), r[3].min(c[3])];
        if v[0] < v[2] && v[1] < v[3] { Some(v) } else { None }
    }
}
