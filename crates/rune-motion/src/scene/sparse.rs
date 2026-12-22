//! Packed per-node boolean / sparse-map presence flags and sparse side-table accessors for rare
//! [`Node`] fields (`reveal`, non-default `anchor`, non-zero `ride_vertical`).
//!
//! Common resting nodes store all boolean flags in `Node::node_flags: u16` and gate sparse map
//! lookups behind a single bit test so unchanged/common nodes do zero hash lookups.

use super::*;

pub(super) const FLAG_ALIVE: u16 = 1 << 0;
const FLAG_HAS_PATH: u16 = 1 << 1;
const FLAG_RIDE_TRAILING: u16 = 1 << 2;
const FLAG_DIRTY: u16 = 1 << 3;
const FLAG_PAINT_DIRTY: u16 = 1 << 4;
const FLAG_CASCADES: u16 = 1 << 5;
const FLAG_RETIRING: u16 = 1 << 6;
const FLAG_HAS_REVEAL: u16 = 1 << 7;
const FLAG_HAS_ANCHOR: u16 = 1 << 8;
const FLAG_HAS_RIDE_VERTICAL: u16 = 1 << 9;
const FLAG_HAS_RESTING_CHILDREN: u16 = 1 << 10;
const FLAG_EDGE_FRAME: u16 = 1 << 11;
pub(super) const FLAG_PARKED: u16 = 1 << 12;

/// Default normalized transform anchor `(0.5, 0.5)` matching [`Effect::IDENTITY`].
const DEFAULT_ANCHOR: Vec2 = Vec2::new(0.5, 0.5);

#[inline]
pub(super) fn is_default_anchor(a: Vec2) -> bool {
    a.x.to_bits() == DEFAULT_ANCHOR.x.to_bits() && a.y.to_bits() == DEFAULT_ANCHOR.y.to_bits()
}

/// Computes `Rect::read_lanes(&r.edges())` once, returning `(display_frame, is_edge_frame)`.
#[inline]
pub(super) fn resolve_edge_frame(r: Rect) -> (Rect, bool) {
    let rt = Rect::read_lanes(&r.edges());
    let exact = rt.x.to_bits() == r.x.to_bits()
        && rt.y.to_bits() == r.y.to_bits()
        && rt.w.to_bits() == r.w.to_bits()
        && rt.h.to_bits() == r.h.to_bits();
    if exact { (r, false) } else { (rt, true) }
}

/// True when `r` survives `Rect::edges()` -> `Rect::read_lanes()` without any ULP loss in `w`/`h`.
#[inline]
pub(super) fn rect_edges_roundtrip_exact(r: Rect) -> bool {
    !resolve_edge_frame(r).1
}

impl Node {
    #[inline]
    const fn flag(&self, bit: u16) -> bool {
        (self.node_flags & bit) != 0
    }

    #[inline]
    fn set_flag(&mut self, bit: u16, on: bool) {
        if on {
            self.node_flags |= bit;
        } else {
            self.node_flags &= !bit;
        }
    }

    #[inline]
    pub(super) const fn is_alive(&self) -> bool {
        self.flag(FLAG_ALIVE)
    }

    #[inline]
    pub(super) const fn has_path(&self) -> bool {
        self.flag(FLAG_HAS_PATH)
    }

    #[inline]
    pub(super) fn set_has_path(&mut self, on: bool) {
        self.set_flag(FLAG_HAS_PATH, on);
    }

    #[inline]
    pub(super) const fn ride_trailing(&self) -> bool {
        self.flag(FLAG_RIDE_TRAILING)
    }

    #[inline]
    pub(super) fn set_ride_trailing(&mut self, on: bool) {
        self.set_flag(FLAG_RIDE_TRAILING, on);
    }

    #[inline]
    pub(super) const fn is_dirty(&self) -> bool {
        self.flag(FLAG_DIRTY)
    }

    #[inline]
    pub(super) fn set_dirty(&mut self, on: bool) {
        self.set_flag(FLAG_DIRTY, on);
    }

    #[inline]
    pub(super) const fn is_paint_dirty(&self) -> bool {
        self.flag(FLAG_PAINT_DIRTY)
    }

    #[inline]
    pub(super) fn set_paint_dirty(&mut self, on: bool) {
        self.set_flag(FLAG_PAINT_DIRTY, on);
    }

    #[inline]
    pub(super) const fn cascades(&self) -> bool {
        self.flag(FLAG_CASCADES)
    }

    #[inline]
    pub(super) fn set_cascades(&mut self, on: bool) {
        self.set_flag(FLAG_CASCADES, on);
    }

    #[inline]
    pub(super) const fn is_retiring(&self) -> bool {
        self.flag(FLAG_RETIRING)
    }

    #[inline]
    pub(super) fn set_retiring(&mut self, on: bool) {
        self.set_flag(FLAG_RETIRING, on);
    }

    #[inline]
    pub(super) const fn has_reveal(&self) -> bool {
        self.flag(FLAG_HAS_REVEAL)
    }

    #[inline]
    pub(super) fn set_has_reveal(&mut self, on: bool) {
        self.set_flag(FLAG_HAS_REVEAL, on);
    }

    #[inline]
    pub(super) const fn has_anchor(&self) -> bool {
        self.flag(FLAG_HAS_ANCHOR)
    }

    #[inline]
    pub(super) fn set_has_anchor(&mut self, on: bool) {
        self.set_flag(FLAG_HAS_ANCHOR, on);
    }

    #[inline]
    pub(super) const fn has_ride_vertical(&self) -> bool {
        self.flag(FLAG_HAS_RIDE_VERTICAL)
    }

    #[inline]
    pub(super) fn set_has_ride_vertical(&mut self, on: bool) {
        self.set_flag(FLAG_HAS_RIDE_VERTICAL, on);
    }

    #[inline]
    pub(super) const fn has_resting_children(&self) -> bool {
        self.flag(FLAG_HAS_RESTING_CHILDREN)
    }

    #[inline]
    pub(super) fn set_has_resting_children(&mut self, on: bool) {
        self.set_flag(FLAG_HAS_RESTING_CHILDREN, on);
    }

    #[inline]
    pub(super) const fn edge_frame(&self) -> bool {
        self.flag(FLAG_EDGE_FRAME)
    }

    #[inline]
    pub(super) fn set_edge_frame(&mut self, on: bool) {
        self.set_flag(FLAG_EDGE_FRAME, on);
    }

    #[inline]
    pub(super) const fn is_parked(&self) -> bool {
        self.flag(FLAG_PARKED)
    }

    #[inline]
    pub(super) fn set_parked(&mut self, on: bool) {
        self.set_flag(FLAG_PARKED, on);
    }

    /// Presented local frame when no `prop::FRAME` track is allocated, matching edge-lane
    /// reconstruction (`(x + w) - x`, `(y + h) - y`) after instant frame updates.
    #[inline]
    pub(super) fn display_frame(&self) -> Rect {
        if self.edge_frame() {
            Rect::read_lanes(&self.frame.edges())
        } else {
            self.frame
        }
    }

    #[inline]
    pub(super) fn clear_present_dirty(&mut self) {
        self.node_flags &= !(FLAG_DIRTY | FLAG_PAINT_DIRTY | FLAG_CASCADES);
    }
}

impl Scene {
    #[inline]
    pub(super) fn node_reveal(&self, i: usize) -> Option<Reveal> {
        if self.nodes[i].has_reveal() {
            self.reveals.get(&(i as u32)).copied()
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn set_node_reveal(&mut self, i: usize, reveal: Option<Reveal>) {
        if let Some(r) = reveal {
            self.nodes[i].set_has_reveal(true);
            self.reveals.insert(i as u32, r);
        } else if self.nodes[i].has_reveal() {
            self.nodes[i].set_has_reveal(false);
            self.reveals.remove(&(i as u32));
        }
    }

    #[inline]
    pub(super) fn node_anchor(&self, i: usize) -> Vec2 {
        if self.nodes[i].has_anchor() {
            self.anchors
                .get(&(i as u32))
                .copied()
                .unwrap_or(DEFAULT_ANCHOR)
        } else {
            DEFAULT_ANCHOR
        }
    }

    #[inline]
    pub(super) fn set_node_anchor(&mut self, i: usize, anchor: Vec2) {
        if !is_default_anchor(anchor) {
            self.nodes[i].set_has_anchor(true);
            self.anchors.insert(i as u32, anchor);
        } else if self.nodes[i].has_anchor() {
            self.nodes[i].set_has_anchor(false);
            self.anchors.remove(&(i as u32));
        }
    }

    #[inline]
    pub(super) fn node_ride_vertical(&self, i: usize) -> f32 {
        if self.nodes[i].has_ride_vertical() {
            self.ride_verticals.get(&(i as u32)).copied().unwrap_or(0.0)
        } else {
            0.0
        }
    }

    #[inline]
    pub(super) fn set_node_ride_vertical(&mut self, i: usize, factor: f32) {
        if factor != 0.0 {
            self.nodes[i].set_has_ride_vertical(true);
            self.ride_verticals.insert(i as u32, factor);
        } else if self.nodes[i].has_ride_vertical() {
            self.nodes[i].set_has_ride_vertical(false);
            self.ride_verticals.remove(&(i as u32));
        }
    }
}

/// Routes unsorted `u32` slices through the workspace-shared [`rune_alloc::sort::sort_u32`]
/// helper, skipping the out-of-line call when already ascending.
#[inline]
pub(in crate::scene) fn sort_u32(slice: &mut [u32]) {
    if !slice.is_sorted() {
        rune_alloc::sort::sort_u32(slice);
    }
}

/// Routes `(u64, u32)` sorts through the workspace-shared [`rune_alloc::sort::sort_u64_u32_pairs`]
/// helper.
#[inline]
fn sort_u64_u32_pairs(slice: &mut [(u64, u32)]) {
    rune_alloc::sort::sort_u64_u32_pairs(slice);
}

/// Sorts active slot indices in place by ascending `order_pos[slot]` via the `order` /
/// `order_pos` bijection (`order[order_pos[slot]] == slot`), avoiding heap allocation and
/// closure-monomorphized `ipnsort` copies.
pub(in crate::scene) fn sort_slots_by_order(slots: &mut [u32], order_pos: &[u32], order: &[u32]) {
    if slots.len() < 2 {
        return;
    }
    if slots.is_sorted_by_key(|&slot| order_pos[slot as usize]) {
        debug_assert!(
            slots.iter().all(|&slot| order[order_pos[slot as usize] as usize] == slot)
        );
        return;
    }
    let mut identity = true;
    for slot in slots.iter_mut() {
        let s = *slot;
        let pos = order_pos[s as usize];
        debug_assert_eq!(order[pos as usize], s);
        identity &= pos == s;
        *slot = pos;
    }
    rune_alloc::sort::sort_u32(slots);
    if !identity {
        for pos in slots.iter_mut() {
            *pos = order[*pos as usize];
        }
    }
}

/// Sorts `slots` in place by ascending `(keys[slot], slot)` via [`sort_u64_u32_pairs`],
/// skipping already-sorted runs and keeping small unsorted sibling runs on the stack without
/// allocating.
pub(in crate::scene) fn sort_slots_by_u64_keys(slots: &mut [u32], keys: &[u64]) {
    const INLINE: usize = 32;
    let len = slots.len();
    if len < 2 || slots.is_sorted_by_key(|&slot| (keys[slot as usize], slot)) {
        return;
    }
    if len <= INLINE {
        let mut buf = [(0u64, 0u32); INLINE];
        for (dst, &slot) in buf[..len].iter_mut().zip(slots.iter()) {
            *dst = (keys[slot as usize], slot);
        }
        sort_u64_u32_pairs(&mut buf[..len]);
        for (dst, &(_, slot)) in slots.iter_mut().zip(buf[..len].iter()) {
            *dst = slot;
        }
        return;
    }
    let mut buf: Vec<(u64, u32)> = slots
        .iter()
        .map(|&slot| (keys[slot as usize], slot))
        .collect();
    sort_u64_u32_pairs(&mut buf);
    for (dst, &(_, slot)) in slots.iter_mut().zip(buf.iter()) {
        *dst = slot;
    }
}
