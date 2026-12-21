//! Packed 24-byte hit entries for L1-resident branchless upright hit testing, plus the lazy
//! screen-space [`PickGrid`] accelerating [`RuntimeCore::element_at`] / `elements_at`.
use std::cell::Ref;
use std::ops::ControlFlow;

use rune_paint::SpatialNode;

use super::grid::{GRID_THRESHOLD, SpatialGrid, find_rev_query};
use super::*;
use crate::runtime::paint::spatial::SpatialTree;

/// `!node.inert()` at bake time (combined with dynamic `exiting` / `modal_scope` fast checks).
#[doc(hidden)] pub const HIT_LIVE_ALLOWED: u16 = 1 << 0;
/// Node satisfies unconditional static primary-target criteria (excluding live `is_selectable`).
#[doc(hidden)] pub const HIT_PRIMARY_TARGET: u16 = 1 << 1;
/// Node sets `El::hover_passes_below`.
#[doc(hidden)] pub const HIT_HOVER_BELOW: u16 = 1 << 2;
/// Node has non-zero `VisualCold::slant`.
#[doc(hidden)] pub const HIT_HAS_SLANT: u16 = 1 << 3;
/// Node paints inside a turned (`El::rotate`) layer (`turn_plus_one != 0`).
#[doc(hidden)] pub const HIT_HAS_TURN: u16 = 1 << 4;
/// Node itself sets an unconditional explicit `El::cursor` (not gated on `SELECTABLE_CURSOR`).
#[doc(hidden)] pub const HIT_EXPLICIT_CURSOR: u16 = 1 << 5;
/// Node sets a non-`None` `El::window_drag`.
#[doc(hidden)] pub const HIT_WINDOW_DRAG: u16 = 1 << 6;
/// Node is selectable non-input text without another primary handler; recheck `is_selectable` live.
#[doc(hidden)] pub const HIT_MAY_BE_SELECTABLE: u16 = 1 << 7;
/// Node carries `TextFlags::SELECTABLE_CURSOR`; recheck `explicit_cursor` live in `cursor_target`.
#[doc(hidden)] pub const HIT_CHECK_CURSOR: u16 = 1 << 8;
/// Full-box hit registered for `El::on_hover_offset` on non-selectable linked static text without
/// its own primary press/drag handler: primary press/hover targeting applies only on `link_at`.
#[doc(hidden)] pub const HIT_LINK_ONLY_PRIMARY: u16 = 1 << 9;
/// Node draws upright (`turn == 0`) at unit drawn scale (`drawn_scale == 1.0`) with a live `drawn` rect.
#[doc(hidden)] pub const HIT_UNIT_AXIS_ALIGNED: u16 = 1 << 10;
/// `HitEntry::rect` reconstructs `paint.drawn[node_idx]` bit-for-bit as `[x0, y0, x1 - x0, y1 - y0]`.
#[doc(hidden)] pub const HIT_RECT_IS_DRAWN: u16 = 1 << 11;
/// Node lies in `0..present_len` and the tree is proven to hold no `El::data` payloads.
#[doc(hidden)] pub const HIT_NO_EL_DATA: u16 = 1 << 12;
#[doc(hidden)] pub const HIT_HAS_SPATIAL: u16 = 1 << 13;

/// Resolved pick hit returned by packed interactive and `PickGrid` queries for `RuntimeCore::picked_fast`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PackedPick {
    #[doc(hidden)] pub node_idx: usize,
    #[doc(hidden)] pub drawn_rect: Option<[f32; 4]>,
    #[doc(hidden)] pub unit_axis_aligned: bool,
    #[doc(hidden)] pub no_el_data: bool,
}

#[inline(always)]
#[doc(hidden)] pub fn rect_matches_drawn_bits(r: [f32; 4], d: [f32; 4]) -> bool {
    r[0].to_bits() == d[0].to_bits() && r[1].to_bits() == d[1].to_bits()
        && (r[2] - r[0]).to_bits() == d[2].to_bits() && (r[3] - r[1]).to_bits() == d[3].to_bits()
}

/// Packed `24 B` hit-test entry carrying screen-space rect, resolved node index, baked flags,
/// and 1-based turn index so upright unslanted point hit queries execute with zero `NodeIndex`
/// lookups and zero `Node`/`Cold` pointer chases.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct HitEntry {
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub node_idx: u32,
    #[doc(hidden)] pub flags: u16,
    #[doc(hidden)] pub turn_plus_one: u16,
}

const _: () = assert!(std::mem::size_of::<HitEntry>() == 24);

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct PackedStamp {
    #[doc(hidden)] pub seq: u64,
    #[doc(hidden)] pub len: usize,
    #[doc(hidden)] pub ptr: *const (),
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub commit_gen: u64,
    #[doc(hidden)] pub turn_len: usize,
}

#[derive(Default)]
#[doc(hidden)] pub struct PackedHits {
    #[doc(hidden)] pub stamp: Option<PackedStamp>,
    #[doc(hidden)] pub entries: Vec<HitEntry>,
    /// Previous frame's packed hit entries aligned 1:1 with `PaintKeep::hits` so `PaintKeep`
    /// copies (including scroll-shifted copies) preserve `HitEntry` records directly with zero
    /// `NodeIndex` lookups or fallback rebuilds.
    #[doc(hidden)] pub prev_entries: Vec<HitEntry>,
    /// `(nodes_gen, commit_gen, turn_len, hits_len)` of `prev_entries` when snapshotted at
    /// `clear_frame_hits`, validating 1:1 alignment with `PaintKeep::hits` before copying.
    #[doc(hidden)] pub prev_meta: Option<(u64, u64, usize, usize)>,
    #[doc(hidden)] pub recording: bool,
    #[doc(hidden)] pub recording_pending: bool,
    #[doc(hidden)] pub recorded_seq: u64,
    #[doc(hidden)] pub recorded_nodes_gen: u64,
    #[doc(hidden)] pub recorded_commit_gen: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub rebuilds: usize,
}

impl PackedHits {
    #[inline]
    #[doc(hidden)] pub fn begin_frame(&mut self, prev_seq: u64, cur_seq: u64, retry: bool) {
        // On a normal (non-retry) paint frame, snapshot the previous frame's complete packed
        // entries into `prev_entries` so `PaintKeep` copies (including scroll shifts) can
        // splice/translate `HitEntry` slices in place without falling back to a full `NodeIndex`
        // rebuild. On a same-frame retry pass (`retry == true`), `keep_swap()` did not run so
        // `PaintKeep::hits` still holds the prior frame's hits; preserve `prev_entries`/`prev_meta`.
        if !retry {
            if self.recording && self.recorded_seq == prev_seq {
                let meta = (
                    self.recorded_nodes_gen,
                    self.recorded_commit_gen,
                    0usize,
                    self.entries.len(),
                );
                std::mem::swap(&mut self.entries, &mut self.prev_entries);
                self.prev_meta = Some(meta);
            } else if let Some(s) = self.stamp
                && s.seq == prev_seq
                && self.entries.len() == s.len
            {
                let meta = (s.nodes_gen, s.commit_gen, s.turn_len, s.len);
                std::mem::swap(&mut self.entries, &mut self.prev_entries);
                self.prev_meta = Some(meta);
            } else {
                self.prev_meta = None;
            }
        }
        self.recording = false;
        self.recording_pending = true;
        self.recorded_seq = cur_seq;
    }

    #[inline]
    #[doc(hidden)] pub fn carry_unchanged(
        &mut self,
        prev_seq: u64,
        cur_seq: u64,
        len: usize,
        prev_ptr: *const (),
        cur_ptr: *const (),
        nodes_gen: u64,
    ) {
        if let Some(s) = &mut self.stamp
            && s.seq == prev_seq
            && s.len == len
            && s.ptr == prev_ptr
            && s.nodes_gen == nodes_gen
            && s.turn_len == 0
        {
            // `begin_frame` swapped `entries` into `prev_entries`; swap back only when this
            // frame did not already record a fresh matching `entries` slice.
            if !(self.recording && self.recorded_seq == cur_seq && self.entries.len() == len)
                && self.prev_entries.len() == len
            {
                std::mem::swap(&mut self.entries, &mut self.prev_entries);
            }
            if self.entries.len() == len {
                s.seq = cur_seq;
                s.ptr = cur_ptr;
                self.recording = false;
                self.recording_pending = false;
            } else {
                self.stamp = None;
            }
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.stamp = None;
        self.prev_meta = None;
        self.recording = false;
        self.recording_pending = false;
        self.entries = Vec::new();
        self.prev_entries = Vec::new();
    }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_add(self.prev_entries.capacity())
            .saturating_mul(std::mem::size_of::<HitEntry>())
    }
}

#[doc(hidden)] pub const PICK_OPAQUE: u32 = 1 << 0;
#[doc(hidden)] pub const PICK_EXACT: u32 = 1 << 1;
#[doc(hidden)] pub const PICK_UNIT_AXIS_ALIGNED: u32 = 1 << 2;
#[doc(hidden)] pub const PICK_RECT_IS_DRAWN: u32 = 1 << 3;
#[doc(hidden)] pub const PICK_NO_EL_DATA: u32 = 1 << 4;

/// Packed `24 B` element-pick entry in ascending paint order for [`PickGrid`].
#[repr(C)]
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PickEntry {
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub node_idx: u32,
    #[doc(hidden)] pub flags: u32,
}

const _: () = assert!(std::mem::size_of::<PickEntry>() == 24);

/// Bit-exact `(offset, clip, exact_offset_pt, fade_parent)` snapshot for one active `SpatialNode`.
type SpatialNodeBits = ([u32; 2], [u32; 4], [u32; 2], u32);

#[inline(always)]
fn spatial_node_bits(spatial: &SpatialTree, sid: usize, sn: &SpatialNode) -> SpatialNodeBits {
    (sn.offset.map(f32::to_bits), sn.clip.map(f32::to_bits), spatial.exact_offset_pt(sid as u16).map(f32::to_bits), sn.meta & 0xFF00)
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct PickGridStamp {
    nodes_gen: u64,
    node_count: usize,
    grid_seq: u64,
    live_layout_gen: u64,
    hit_geom_gen: u64,
    scale_bits: u32,
    viewport: [u32; 2],
    turn_len: usize,
    order_len: usize,
    order_ptr: *const (),
    has_hover_scale: bool,
    has_group_scale: bool,
    spatial_nodes_len: usize,
    spatial_sid_len: usize,
    spatial_nodes_ptr: *const (),
}

/// Lazy screen-space spatial index over drawn nodes with pre-clipped bounding rects, avoiding
/// full-tree scans on repeated `Runtime::element_at` (`Pick::default()` / `Pick::transparent`).
#[derive(Default)]
#[doc(hidden)] pub struct PickGrid {
    stamp: Option<PickGridStamp>,
    entries: Vec<PickEntry>,
    /// Live `(node_idx, P_HOVER_SCALE bits, P_GROUP_SCALE bits)` snapshot for nodes carrying
    /// hover/group scale so live scale changes between paint and query always refresh `PickGrid`.
    scale_snapshot: Vec<(u32, u32, u32)>,
    /// Active `SpatialTree` transform/clip snapshot (`0 B` heap when inactive) so scroll or
    /// clip-chain changes between paint and query always refresh `PickGrid`.
    spatial_snapshot: Vec<SpatialNodeBits>,
    grid: SpatialGrid,
    has_any_data: bool,
    data_nodes_gen: u64,
    data_known: bool,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub rebuilds: usize,
}

impl PickGrid {
    #[inline]
    #[doc(hidden)] pub fn knows_no_data(&self, nodes_gen: u64) -> bool {
        self.data_known && self.data_nodes_gen == nodes_gen && !self.has_any_data
    }

    #[inline]
    fn is_fresh(&self, stamp: PickGridStamp, nodes: &[Node], scene: &Scene, spatial: &SpatialTree) -> bool {
        if self.stamp != Some(stamp) { return false; }
        let sp_nodes = spatial.nodes();
        if self.spatial_snapshot.len() != sp_nodes.len()
            || !self.spatial_snapshot.iter().zip(sp_nodes).enumerate().all(|(sid, (&snap, sn))| snap == spatial_node_bits(spatial, sid, sn))
        {
            return false;
        }
        self.scale_snapshot.iter().all(|&(idx, hb, gb)| {
            let Some(n) = nodes.get(idx as usize) else { return false; };
            scene.get(n.id, P_HOVER_SCALE).unwrap_or(1.0).to_bits() == hb
                && scene.get(n.id, P_GROUP_SCALE).unwrap_or(1.0).to_bits() == gb
        })
    }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
        std::mem::size_of::<Self>()
            .saturating_add(vb(&self.entries))
            .saturating_add(vb(&self.scale_snapshot))
            .saturating_add(vb(&self.spatial_snapshot))
            .saturating_add(self.grid.retained_bytes())
    }
}

impl RuntimeCore {
    /// Non-selectable static text whose full box was registered for `El::on_hover_offset` while
    /// carrying inline `Link` spans and no primary press/drag handler of its own: its full box
    /// receives hover (`top_hover_hit` -> `on_hover_offset`), while primary press/hover targeting
    /// applies only over its actual links (`link_at`).
    #[inline]
    #[doc(hidden)] pub fn is_link_only_primary_text(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        n.input.is_none()
            && n.role() != "textbox"
            && !n.has_primary_handler()
            && !(n.role() == "button" && n.vis_flags.hit())
            && n.window_drag() == crate::el::WindowDrag::None
            && n.handlers.modal.is_none()
            && !self.is_line_widget_child(i)
            && n.text().is_some_and(|t| {
                !t.selectable && !t.cold.links.is_empty() && t.cold.on_hover_offset.is_some()
            })
    }

    /// Bakes `(node_idx, flags, turn_plus_one)` for node `i` while `self.tree.nodes[i]` is hot.
    #[inline]
    #[doc(hidden)] pub fn bake_hit_entry_meta(&self, i: usize) -> (u32, u16, u16) {
        let Some(n) = self.tree.get_node(i) else {
            return (u32::MAX, 0, 0);
        };
        let Ok(node_idx) = u32::try_from(i) else {
            return (u32::MAX, 0, 0);
        };
        let raw_turn = self.paint.inh_scratch.get(i).map_or(0u32, |h| self.paint.inh_mod_of(h).turn);
        let turn_plus_one = if raw_turn == 0 {
            0u16
        } else if raw_turn < u16::MAX as u32 {
            raw_turn as u16
        } else {
            u16::MAX
        };
        let mut flags = 0u16;
        if !n.inert() {
            flags |= HIT_LIVE_ALLOWED;
        }
        if self.is_link_only_primary_text(i) {
            if !self.node_disabled(i) {
                flags |= HIT_LINK_ONLY_PRIMARY;
            }
        } else if self.is_primary_target_without_selectable(i) {
            flags |= HIT_PRIMARY_TARGET;
        } else if n.input.is_none() && n.text().is_some_and(|t| t.selectable && !t.redacted) {
            flags |= HIT_MAY_BE_SELECTABLE;
        }
        if n.focus.hover_below {
            flags |= HIT_HOVER_BELOW;
        }
        if n.vis.cold.get().is_some_and(|c| c.slant != 0.0) {
            flags |= HIT_HAS_SLANT;
        }
        if turn_plus_one != 0 {
            flags |= HIT_HAS_TURN;
        }
        let has_selectable_cursor = n
            .text()
            .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR));
        if has_selectable_cursor {
            flags |= HIT_CHECK_CURSOR;
        } else if n.handlers.cursor.is_some() {
            flags |= HIT_EXPLICIT_CURSOR;
        }
        if n.window_drag() != crate::el::WindowDrag::None {
            flags |= HIT_WINDOW_DRAG;
        }
        if turn_plus_one == 0
            && i < self.paint.drawn.len()
            && self.paint.drawn_scale.get(i).copied().unwrap_or(1.0) == 1.0
        {
            flags |= HIT_UNIT_AXIS_ALIGNED;
        }
        if self.tree.is_present(i) && self.knows_no_el_data() {
            flags |= HIT_NO_EL_DATA;
        }
        if self.paint.spatial.cur_sid_of(i) != 0 { flags |= HIT_HAS_SPATIAL; }
        (node_idx, flags, turn_plus_one)
    }

    #[inline]
    fn packed_stamp(&self) -> PackedStamp {
        PackedStamp {
            seq: self.hit.grid_seq(),
            len: self.hit.hits.len(),
            ptr: self.hit.hits.as_ptr().cast(),
            nodes_gen: self.tree.nodes_gen(),
            commit_gen: self.commit.commit_gen(),
            turn_len: self.paint.turn_scratch.len(),
        }
    }

    #[cold]
    #[inline(never)]
    fn rebuild_packed_hits(&self, stamp: PackedStamp) {
        let mut packed = self.hit.packed_hits.borrow_mut();
        if packed.recording
            && packed.recorded_seq == stamp.seq
            && packed.recorded_nodes_gen == stamp.nodes_gen
            && packed.recorded_commit_gen == stamp.commit_gen
            && packed.entries.len() == stamp.len
        {
            packed.stamp = Some(stamp);
            packed.recording = false;
            packed.recording_pending = false;
            return;
        }
        packed.entries.clear();
        packed.entries.reserve(self.hit.hits.len());
        let mut last_id = None;
        let mut last_meta = (u32::MAX, 0u16, 0u16);
        let mut last_drawn: Option<[f32; 4]> = None;
        for &(id, rect) in &self.hit.hits {
            let (meta, drawn) = if last_id == Some(id) {
                (last_meta, last_drawn)
            } else {
                let (m, d) = self.tree.node_index.get(&id).map_or(
                    ((u32::MAX, 0, 0), None),
                    |&i| (self.bake_hit_entry_meta(i), self.paint.drawn.get(i).copied()),
                );
                last_id = Some(id);
                last_meta = m;
                last_drawn = d;
                (m, d)
            };
            let mut flags = meta.1;
            if (flags & HIT_UNIT_AXIS_ALIGNED) != 0
                && drawn.is_some_and(|d| rect_matches_drawn_bits(rect, d))
            {
                flags |= HIT_RECT_IS_DRAWN;
            }
            packed.entries.push(HitEntry {
                rect,
                node_idx: meta.0,
                flags,
                turn_plus_one: meta.2,
            });
        }
        packed.recording = false;
        packed.recording_pending = false;
        packed.stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        {
            packed.rebuilds += 1;
        }
    }

    /// Queries packed `24 B` [`HitEntry`]s at `(x, y)` in reverse paint order, using the
    /// division-free single-slice `SpatialGrid` when `len >= GRID_THRESHOLD` or a tight reverse
    /// scan over `&[HitEntry]` when `len < GRID_THRESHOLD`.
    #[inline]
    #[doc(hidden)] pub fn find_packed_hit_at<T>(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(HitEntry, f32, f32) -> Option<T>,
    ) -> Option<T> {
        let len = self.hit.hits.len();
        if len == 0 {
            return None;
        }
        let stamp = self.packed_stamp();
        let packed_borrow = {
            let b = self.hit.packed_hits.borrow();
            if b.stamp == Some(stamp) {
                b
            } else {
                drop(b);
                self.rebuild_packed_hits(stamp);
                self.hit.packed_hits.borrow()
            }
        };
        let entries = packed_borrow.entries.as_slice();
        if !self.hit.spatial_runs.is_empty() && self.paint.spatial.is_active() { return self.find_packed_hit_spatial_at(entries, x, y, f); }
        if !self.should_use_grid(len, x, y) {
            for &entry in entries.iter().rev() {
                if let Some(out) = f(entry, x, y) {
                    return Some(out);
                }
            }
            return None;
        }
        let grid_stamp = self.grid_stamp(&self.hit.hits);
        let grid_borrow = {
            let b = self.hit.grids.borrow();
            if b.as_deref().is_some_and(|g| g.hits.is_fresh(grid_stamp)) {
                b
            } else {
                drop(b);
                self.rebuild_grid(grid::GridKind::Hits, grid_stamp, &self.hit.hits, |&e| e);
                self.hit.grids.borrow()
            }
        };
        let Some(query) = grid_borrow.as_deref().and_then(|g| g.hits.query_fast(x, y)) else {
            drop(grid_borrow);
            for &entry in entries.iter().rev() {
                if let Some(out) = f(entry, x, y) {
                    return Some(out);
                }
            }
            return None;
        };
        find_rev_query(query, |idx| f(entries[idx], x, y))
    }

    /// Fast packed interactive hit lookup for `Pick::interactive(true)` (`!drop_targets`,
    /// non-retained): uses `HitEntry.node_idx` and `HIT_LIVE_ALLOWED` directly, eliminating two
    /// `NodeIndex` `HashMap` probes and `Node`/`VisualCold` pointer chases per candidate while
    /// preserving exact `drawn`, exiting, modal, scope, slant, and turn parity with `find_hit_at`.
    #[inline]
    #[doc(hidden)] pub fn find_packed_interactive_hit_at(
        &self,
        x: f32,
        y: f32,
        scope: Option<usize>,
    ) -> Option<PackedPick> {
        let drawn_len = self.paint.drawn.len();
        let check_exit = !self.scene.exiting().is_empty();
        let check_modal = self.kbd.modal_scope.is_some();
        self.find_packed_hit_at(x, y, |e, qx, qy| {
            if (e.flags & HIT_LIVE_ALLOWED) == 0
                || e.node_idx == u32::MAX
                || !self.hit_entry_contains(e, qx, qy)
            {
                return None;
            }
            let i = e.node_idx as usize;
            if i >= drawn_len
                || (check_exit && self.subtree_exiting(i))
                || (check_modal && !self.kbd.modal_member(i))
                || scope.is_some_and(|sc| !self.tree.contains_descendant(sc, i))
            {
                return None;
            }
            let unit_axis_aligned = (e.flags & HIT_UNIT_AXIS_ALIGNED) != 0;
            let drawn_rect = ((e.flags & HIT_RECT_IS_DRAWN) != 0).then(|| {
                [
                    e.rect[0],
                    e.rect[1],
                    e.rect[2] - e.rect[0],
                    e.rect[3] - e.rect[1],
                ]
            });
            Some(PackedPick {
                node_idx: i,
                drawn_rect,
                unit_axis_aligned,
                no_el_data: (e.flags & HIT_NO_EL_DATA) != 0,
            })
        })
    }

    /// Visits packed `24 B` [`HitEntry`]s at `(x, y)` in reverse paint order until `Break`.
    #[inline]
    #[doc(hidden)] pub fn for_each_packed_hit_rev_at(
        &self,
        x: f32,
        y: f32,
        mut f: impl FnMut(HitEntry, f32, f32) -> ControlFlow<()>,
    ) {
        let _ = self.find_packed_hit_at(x, y, |e, qx, qy| match f(e, qx, qy) {
            ControlFlow::Continue(()) => None,
            ControlFlow::Break(()) => Some(()),
        });
    }

    #[inline]
    fn pick_grid_stamp(&self, order: &[u32]) -> Option<PickGridStamp> {
        let n = self.tree.nodes.len();
        let sp_nodes = self.paint.spatial.nodes();
        (self.tree.built
            && !self.paint.has_active_retained_layers()
            && self.paint.drawn.len() == n
            && self.paint.inh_scratch.len() == n
            && (self.paint.drawn_scale.is_empty() || self.paint.drawn_scale.len() == n))
            .then_some(PickGridStamp {
                nodes_gen: self.tree.nodes_gen(),
                node_count: n,
                grid_seq: self.hit.grid_seq(),
                live_layout_gen: self.frame.live_layout_gen,
                hit_geom_gen: self.tree.hit_geom_gen,
                scale_bits: self.env.scale.to_bits(),
                viewport: [self.viewport.0.to_bits(), self.viewport.1.to_bits()],
                turn_len: self.paint.turn_scratch.len(),
                order_len: order.len(),
                order_ptr: order.as_ptr().cast(),
                has_hover_scale: self.tree.has_hover_scale,
                has_group_scale: self.tree.has_group_scale,
                spatial_nodes_len: sp_nodes.len(),
                spatial_sid_len: if sp_nodes.is_empty() { 0 } else { self.paint.spatial.cur_node_sid.len() },
                spatial_nodes_ptr: sp_nodes.as_ptr().cast(),
            })
    }

    #[cold]
    #[inline(never)]
    fn rebuild_pick_grid(&self, stamp: PickGridStamp, order: &[u32]) {
        let n = self.tree.nodes.len();
        let count = if order.is_empty() { n } else { order.len() };
        let has_any_data = if self.knows_no_el_data() {
            self.tree.exiting_slots()
                .any(|i| self.tree.node(i).cold.get().is_some_and(|c| !c.data.is_empty()))
        } else {
            self.tree
                .nodes
                .iter()
                .any(|node| node.cold.get().is_some_and(|c| !c.data.is_empty()))
        };
        let mut slot = self.hit.pick_grid.borrow_mut();
        let pg = slot.get_or_insert_with(|| Box::new(PickGrid::default()));
        pg.scale_snapshot.clear();
        if stamp.has_hover_scale || stamp.has_group_scale {
            for (idx, node) in self.tree.nodes.iter().enumerate() {
                if let Some(vc) = node.vis.cold.get()
                    && (vc.hover_scale.is_some() || vc.group_scale.is_some())
                    && let Ok(i32_idx) = u32::try_from(idx)
                {
                    let hb = self.scene.get(node.id, P_HOVER_SCALE).unwrap_or(1.0).to_bits();
                    let gb = self.scene.get(node.id, P_GROUP_SCALE).unwrap_or(1.0).to_bits();
                    pg.scale_snapshot.push((i32_idx, hb, gb));
                }
            }
        }
        let sp_nodes = self.paint.spatial.nodes();
        let spatial_active = !sp_nodes.is_empty();
        pg.spatial_snapshot.clear();
        if spatial_active {
            pg.spatial_snapshot.extend(
                sp_nodes.iter().enumerate().map(|(sid, sn)| spatial_node_bits(&self.paint.spatial, sid, sn)),
            );
        }
        pg.entries.clear();
        pg.entries.reserve(count.min(256));
        let mut push_entry = |i: usize| {
            let Some(h) = self.paint.inh_scratch.get(i) else { return };
            let Some((rect, exact)) = self.node_conservative_screen_rect(i) else { return };
            let Ok(node_idx) = u32::try_from(i) else { return };
            let mut flags = 0u32;
            if h.opacity > 0.0 { flags |= PICK_OPAQUE; }
            if exact { flags |= PICK_EXACT; }
            if !has_any_data { flags |= PICK_NO_EL_DATA; }
            let unit_aligned = self.paint.inh_mod_of(h).turn == 0
                && self.paint.drawn_scale.get(i).copied().unwrap_or(1.0) == 1.0;
            if unit_aligned {
                flags |= PICK_UNIT_AXIS_ALIGNED;
                // Keep `drawn_rect` unset under active `SpatialTree` so `picked_fast` reads
                // content-local `paint.drawn[i]` and applies `spatial_offset_xywh` once.
                if !spatial_active && self.paint.drawn.get(i).is_some_and(|&d| rect_matches_drawn_bits(rect, d)) {
                    flags |= PICK_RECT_IS_DRAWN;
                }
            }
            pg.entries.push(PickEntry { rect, node_idx, flags });
        };
        if !order.is_empty() {
            for &k in order { push_entry(k as usize); }
        } else if self.tree.fresh_input_indices().is_some() {
            for i in self.tree.walk_present().chain(self.tree.exiting_slots()) { push_entry(i); }
        } else {
            for i in 0..count { push_entry(i); }
        }
        let (vw, vh) = self.viewport;
        if pg.entries.len() >= GRID_THRESHOLD {
            let entries = &pg.entries;
            pg.grid
                .rebuild_raw(vw, vh, entries.len(), |idx| entries[idx].rect);
        } else {
            pg.grid.deactivate();
        }
        pg.has_any_data = has_any_data;
        pg.data_nodes_gen = stamp.nodes_gen;
        pg.data_known = true;
        pg.stamp = Some(stamp);
        #[cfg(any(test, feature = "test-helpers"))]
        {
            pg.rebuilds += 1;
        }
    }

    #[inline]
    fn ensure_pick_grid(&self, stamp: PickGridStamp, order: &[u32]) -> Ref<'_, Option<Box<PickGrid>>> {
        let b = self.hit.pick_grid.borrow();
        if b.as_deref().is_some_and(|pg| pg.is_fresh(stamp, &self.tree.nodes, &self.scene, &self.paint.spatial)) {
            return b;
        }
        drop(b);
        self.rebuild_pick_grid(stamp, order);
        self.hit.pick_grid.borrow()
    }

    /// Queries the lazy screen-space [`PickGrid`] for `element_at` (`!interactive && !drop_targets`).
    /// Returns `Some(result)` when handled by the grid, or `None` when falling back to linear scan.
    #[doc(hidden)] pub fn pick_top_in_grid(
        &self,
        x: f32,
        y: f32,
        transparent: bool,
        scope: Option<usize>,
    ) -> Option<Option<PackedPick>> {
        let order = self.paint.layer_paint_order();
        let count = if order.is_empty() { self.tree.nodes.len() } else { order.len() };
        if (self.paint.spatial.is_active() && !self.paint.turn_scratch.is_empty()) || !self.should_use_grid(count, x, y) {
            return None;
        }
        let borrow = self.ensure_pick_grid(self.pick_grid_stamp(order)?, order);
        let pg = borrow.as_deref()?;
        let check_exit = !self.scene.exiting().is_empty();
        let check = |e: PickEntry| -> Option<PackedPick> {
            if !transparent && (e.flags & PICK_OPAQUE) == 0 {
                return None;
            }
            let i = e.node_idx as usize;
            if scope.is_some_and(|sc| !self.tree.contains_descendant(sc, i)) {
                return None;
            }
            if check_exit && self.subtree_exiting(i) {
                return None;
            }
            let hit = if (e.flags & PICK_EXACT) != 0 {
                contains(e.rect, x, y)
            } else {
                self.node_contains(i, x, y)
            };
            if !hit {
                return None;
            }
            let drawn_rect = ((e.flags & PICK_RECT_IS_DRAWN) != 0).then(|| {
                [
                    e.rect[0],
                    e.rect[1],
                    e.rect[2] - e.rect[0],
                    e.rect[3] - e.rect[1],
                ]
            });
            Some(PackedPick {
                node_idx: i,
                drawn_rect,
                unit_axis_aligned: (e.flags & PICK_UNIT_AXIS_ALIGNED) != 0,
                no_el_data: (e.flags & PICK_NO_EL_DATA) != 0,
            })
        };
        let found = match pg.grid.query_fast(x, y) {
            Some(query) => find_rev_query(query, |idx| check(pg.entries[idx])),
            None => pg.entries.iter().rev().find_map(|&e| check(e)),
        };
        Some(found)
    }

    /// Queries the lazy screen-space [`PickGrid`] for `elements_at` (`!interactive && !drop_targets`).
    /// Returns `true` when handled by the grid, or `false` to fall back to linear scan.
    #[doc(hidden)] pub fn collect_pick_in_grid(
        &self,
        x: f32,
        y: f32,
        transparent: bool,
        scope: Option<usize>,
        out: &mut Vec<usize>,
    ) -> bool {
        let order = self.paint.layer_paint_order();
        let count = if order.is_empty() { self.tree.nodes.len() } else { order.len() };
        if (self.paint.spatial.is_active() && !self.paint.turn_scratch.is_empty()) || !self.should_use_grid(count, x, y) {
            return false;
        }
        let Some(stamp) = self.pick_grid_stamp(order) else { return false; };
        let borrow = self.ensure_pick_grid(stamp, order);
        let Some(pg) = borrow.as_deref() else {
            return false;
        };
        let check_exit = !self.scene.exiting().is_empty();
        let mut push_if = |e: PickEntry| {
            if !transparent && (e.flags & PICK_OPAQUE) == 0 {
                return;
            }
            let i = e.node_idx as usize;
            if scope.is_some_and(|sc| !self.tree.contains_descendant(sc, i)) {
                return;
            }
            if check_exit && self.subtree_exiting(i) {
                return;
            }
            let hit = if (e.flags & PICK_EXACT) != 0 {
                contains(e.rect, x, y)
            } else {
                self.node_contains(i, x, y)
            };
            if hit {
                out.push(i);
            }
        };
        match pg.grid.query_fast(x, y) {
            Some(query) => {
                let _ = find_rev_query(query, |idx| {
                    push_if(pg.entries[idx]);
                    None::<()>
                });
            }
            None => {
                for &e in pg.entries.iter().rev() {
                    push_if(e);
                }
            }
        }
        true
    }
}
