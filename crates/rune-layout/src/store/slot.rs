//! Slot handles, 8-byte hot topology metadata, 32-byte resolved box geometry, and growth helpers.

use crate::geom::Size;
use crate::style::{
    CACHE_IGNORE_PH, CACHE_IGNORE_PW, CACHE_MAY_CLAMP_PW, DEFAULT_STYLE_FLAGS_U8, STYLE_SIMPLE_BOX,
};
use crate::types::{Layout, NodeId};

/// Direct index into [`super::LayoutStore`]'s parallel SoA arrays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct SlotId(pub u32);

impl SlotId {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn to_node(self) -> NodeId {
        NodeId::new(self.0 as u64)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn from_node(id: NodeId) -> Self {
        Self(u64::from(id) as u32)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn to_taffy(self) -> NodeId {
        self.to_node()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn from_taffy(id: NodeId) -> Self {
        Self::from_node(id)
    }
}

pub(super) const HAS_CTX_BIT: u32 = 1 << 31;
pub(super) const MUTATED_BIT: u32 = 1 << 30;
pub(super) const COMMIT_DIRTY_BIT: u32 = 1 << 29;
pub(super) const ANCESTORS_STALE_BIT: u32 = 1 << 28;
pub(super) const OOF_ONLY_DIRTY_BIT: u32 = 1 << 27;
pub(super) const HIDDEN_CLEARED_BIT: u32 = 1 << 26;
pub(super) const STYLE_FLAGS_SHIFT: u32 = 22;
const _: () = assert!(((CACHE_IGNORE_PW as u32) << STYLE_FLAGS_SHIFT) & (0b1111 << STYLE_FLAGS_SHIFT) != 0);
pub(super) const STYLE_IGNORES_PH_BIT: u32 = (CACHE_IGNORE_PH as u32) << STYLE_FLAGS_SHIFT;
pub(super) const STYLE_SIMPLE_BOX_BIT: u32 = (STYLE_SIMPLE_BOX as u32) << STYLE_FLAGS_SHIFT;
pub(super) const STYLE_FLAGS_MASK: u32 = 0b1111 << STYLE_FLAGS_SHIFT;
pub(super) const DEFAULT_STYLE_FLAGS: u32 = (DEFAULT_STYLE_FLAGS_U8 as u32) << STYLE_FLAGS_SHIFT;
pub(super) const CHILD_LEN_MASK: u32 = !(HAS_CTX_BIT
    | MUTATED_BIT
    | COMMIT_DIRTY_BIT
    | ANCESTORS_STALE_BIT
    | OOF_ONLY_DIRTY_BIT
    | HIDDEN_CLEARED_BIT
    | STYLE_FLAGS_MASK);

const _: () = assert!(STYLE_FLAGS_MASK == 0x03C0_0000);
const _: () = assert!(CHILD_LEN_MASK == (1 << 22) - 1);
const _: () = assert!(((CACHE_MAY_CLAMP_PW as u32) << STYLE_FLAGS_SHIFT) & STYLE_FLAGS_MASK != 0);

/// Encodes the 4-bit `LayoutStyle::compute_style_flags` mask into `SlotMeta` bits `22..26`.
#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) const fn encode_style_flags(flags: u8) -> u32 {
    ((flags as u32) << STYLE_FLAGS_SHIFT) & STYLE_FLAGS_MASK
}

/// 8-byte hot topology, precomputed style, and dirty metadata (8 nodes per 64-byte cache line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct SlotMeta {
    pub(crate) child_start: u32,
    /// Bits `0..22`: `child_len`. Bits `22..26`: precomputed `STYLE_*` flags. Bit `26`: `HIDDEN_CLEARED`. Bit `27`: `OOF_ONLY_DIRTY`. Bit `28`: `ANCESTORS_STALE`. Bit `29`: `COMMIT_DIRTY`. Bit `30`: `MUTATED`. Bit `31`: `HAS_CTX`.
    pub(crate) len_and_flags: u32,
}

const _: () = assert!(core::mem::size_of::<SlotMeta>() == 8);

impl Default for SlotMeta {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self { Self::EMPTY }
}

impl SlotMeta {
    pub(crate) const EMPTY: Self = Self { child_start: 0, len_and_flags: DEFAULT_STYLE_FLAGS };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) const fn child_len(self) -> u32 {
        self.len_and_flags & CHILD_LEN_MASK
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) const fn has_context(self) -> bool {
        (self.len_and_flags & HAS_CTX_BIT) != 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn has_mutated(self) -> bool {
        (self.len_and_flags & MUTATED_BIT) != 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn is_commit_dirty(self) -> bool {
        (self.len_and_flags & COMMIT_DIRTY_BIT) != 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn has_ancestors_stale(self) -> bool {
        (self.len_and_flags & ANCESTORS_STALE_BIT) != 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn is_oof_only_dirty(self) -> bool {
        (self.len_and_flags & OOF_ONLY_DIRTY_BIT) != 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) const fn is_hidden_cleared(self) -> bool {
        (self.len_and_flags & HIDDEN_CLEARED_BIT) != 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn clear_hidden_cleared(&mut self) {
        self.len_and_flags &= !HIDDEN_CLEARED_BIT;
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn style_flags(self) -> u32 {
        self.len_and_flags & STYLE_FLAGS_MASK
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn cache_flags(self) -> u8 {
        ((self.len_and_flags >> STYLE_FLAGS_SHIFT) & 0b111) as u8
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn ignores_parent_height(self) -> bool {
        (self.len_and_flags & STYLE_IGNORES_PH_BIT) != 0
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn is_simple_box(self) -> bool {
        (self.len_and_flags & STYLE_SIMPLE_BOX_BIT) != 0
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(super) fn set_style_flags(&mut self, flags: u32) {
        debug_assert_eq!(flags & !STYLE_FLAGS_MASK, 0);
        self.len_and_flags = (self.len_and_flags & !STYLE_FLAGS_MASK) | flags;
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn debug_assert_style_flags(self, style: &crate::style::LayoutStyle) {
        debug_assert_eq!(self.style_flags(), encode_style_flags(style.compute_style_flags()));
    }
}

/// 32-byte resolved unrounded box geometry (2 nodes per 64-byte cache line).
///
/// Stores `inset` (`[left, top, right, bottom] = padding + border`) directly inline so geometry
/// reads touch only `LayoutStore::boxes` without touching `styles` or a side table.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[repr(C)]
pub struct BoxLayout {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// `[left, top, right, bottom]` = `padding + border`.
    pub inset: [f32; 4],
}

const _: () = assert!(core::mem::size_of::<BoxLayout>() == 32);

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) fn finite_inset_side(padding: f32, border: f32) -> f32 {
    let p = if padding.is_finite() { padding.max(0.0) } else { 0.0 };
    let b = if border.is_finite() { border.max(0.0) } else { 0.0 };
    let sum = p + b;
    if sum.is_finite() { sum } else { f32::MAX }
}

impl BoxLayout {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, w: 0.0, h: 0.0, inset: [0.0; 4] };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn from_layout(l: &Layout) -> Self {
        Self {
            x: l.location.x,
            y: l.location.y,
            w: l.size.width,
            h: l.size.height,
            inset: [
                finite_inset_side(l.padding.left, l.border.left),
                finite_inset_side(l.padding.top, l.border.top),
                finite_inset_side(l.padding.right, l.border.right),
                finite_inset_side(l.padding.bottom, l.border.bottom),
            ],
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn size(&self) -> Size<f32> {
        Size { width: self.w, height: self.h }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.x.to_bits() == other.x.to_bits()
            && self.y.to_bits() == other.y.to_bits()
            && self.w.to_bits() == other.w.to_bits()
            && self.h.to_bits() == other.h.to_bits()
            && self.inset.map(f32::to_bits) == other.inset.map(f32::to_bits)
    }
}

/// Contiguous slice iterator over a node's child [`NodeId`]s for the current commit.
#[derive(Debug, Clone)]
pub struct SlotChildIter<'a>(pub(crate) core::slice::Iter<'a, u32>);

impl Iterator for SlotChildIter<'_> {
    type Item = NodeId;

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|&s| NodeId::new(s as u64))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for SlotChildIter<'_> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn len(&self) -> usize {
        self.0.len()
    }
}

const QUARTER_OCTAVE_THRESHOLD_BYTES: usize = 128 * 1024;
const QUARTER_OCTAVE_PAGE_BYTES: usize = 4096;

#[inline]
fn ceil_quarter_octave(n: usize) -> usize {
    if n <= 4 {
        return n;
    }
    let msb = (usize::BITS - 1) - n.leading_zeros();
    let step = 1usize << (msb - 2);
    let mask = step - 1;
    n.checked_add(mask).map_or(usize::MAX, |v| v & !mask)
}

/// Reserves capacity for at least `additional` elements using doubling below `128 KiB` and
/// 3-bit quarter-octave increments (`1.25x` at power-of-two boundaries, page-aligned) above.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn reserve_quarter_octave<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = core::mem::size_of::<T>();
    if elem_size == 0 || additional == 0 || v.capacity().saturating_sub(v.len()) >= additional {
        return;
    }
    reserve_quarter_octave_slow(v, additional);
}

#[cold]
#[inline(never)]
fn reserve_quarter_octave_slow<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = core::mem::size_of::<T>();
    let len = v.len();
    let Some(needed) = len.checked_add(additional) else {
        v.reserve(additional);
        return;
    };
    let Some(needed_bytes) = needed.checked_mul(elem_size) else {
        v.reserve(additional);
        return;
    };
    if needed_bytes < QUARTER_OCTAVE_THRESHOLD_BYTES {
        v.reserve(additional);
        return;
    }
    let mut target = ceil_quarter_octave(needed);
    if let Some(raw_bytes) = target.checked_mul(elem_size)
        && let Some(aligned_bytes) = raw_bytes
            .checked_add(QUARTER_OCTAVE_PAGE_BYTES - 1)
            .map(|b| b & !(QUARTER_OCTAVE_PAGE_BYTES - 1))
    {
        let aligned_elems = aligned_bytes / elem_size;
        if aligned_elems > target {
            target = aligned_elems;
        }
    }
    let target = target.max(needed);
    let extra = target - len;
    if v.try_reserve_exact(extra).is_err() {
        v.reserve_exact(additional);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::length::{Dimension, LengthPercentageAuto};
    use crate::store::LayoutStore;
    use crate::style::LayoutStyle;
    use crate::types::{Display, Position};

    fn assert_all_flags_synced(st: &LayoutStore, ctx: &str) {
        assert_eq!(st.meta.len(), st.styles.len(), "{ctx}: len mismatch");
        for (i, (m, s)) in st.meta.iter().zip(&st.styles).enumerate() {
            assert_eq!(
                m.style_flags(),
                encode_style_flags(s.compute_style_flags()),
                "{ctx}: slot {i} meta flags desynced (meta={:#010x}, style={:?})",
                m.len_and_flags,
                s,
            );
        }
    }

    fn add_leaf(st: &mut LayoutStore, key: u64, idx: u32, s: LayoutStyle) -> SlotId {
        let mark = st.begin_children();
        st.sync_node(key, idx, s, None, false, mark, false).0
    }

    #[test]
    fn default_style_flags_and_bit_budget() {
        assert_eq!(core::mem::size_of::<SlotMeta>(), 8);
        assert_eq!(CHILD_LEN_MASK, 4_194_303);
        assert_eq!(encode_style_flags(LayoutStyle::default().compute_style_flags()), DEFAULT_STYLE_FLAGS);
        assert_eq!(SlotMeta::EMPTY.style_flags(), DEFAULT_STYLE_FLAGS);
        assert!(SlotMeta::EMPTY.is_simple_box());
        assert!(SlotMeta::EMPTY.ignores_parent_height());
        assert_eq!(SlotMeta::EMPTY.cache_flags(), CACHE_IGNORE_PW | CACHE_IGNORE_PH);
        let mut pct_w = LayoutStyle::default();
        pct_w.set_width(Dimension::percent(0.5));
        pct_w.set_max_width(LengthPercentageAuto::length(200.0));
        pct_w.set_margin_top(8.0);
        let f = pct_w.compute_style_flags();
        assert_ne!(f & CACHE_MAY_CLAMP_PW, 0);
        assert_eq!(f & CACHE_IGNORE_PW, 0);
        assert_ne!(f & CACHE_IGNORE_PH, 0);
        assert_ne!(f & STYLE_SIMPLE_BOX, 0);
        pct_w.set_margin_top(-1.0);
        assert_eq!(pct_w.compute_style_flags() & STYLE_SIMPLE_BOX, 0);
        let mut hidden = LayoutStyle::default();
        hidden.set_display(Display::None);
        assert_eq!(hidden.compute_style_flags() & STYLE_SIMPLE_BOX, 0);
        let mut abs = LayoutStyle::default();
        abs.set_position(Position::Absolute);
        assert_eq!(abs.compute_style_flags() & STYLE_SIMPLE_BOX, 0);
        let mut neg_pad = LayoutStyle::default();
        neg_pad.set_pad_left(-2.0);
        assert_eq!(neg_pad.compute_style_flags() & STYLE_SIMPLE_BOX, 0);
        let mut pct_h = LayoutStyle::default();
        pct_h.set_max_height(LengthPercentageAuto::percent(0.5));
        assert_eq!(pct_h.compute_style_flags() & CACHE_IGNORE_PH, 0);
        let mut len_h = LayoutStyle::default();
        len_h.set_max_height(LengthPercentageAuto::length(50.0));
        assert_ne!(len_h.compute_style_flags() & CACHE_IGNORE_PH, 0);
        let mut extreme_m = LayoutStyle::default();
        extreme_m.set_margin_left(crate::style::EXTREME_LAYOUT_COORD);
        extreme_m.set_margin_right(crate::style::EXTREME_LAYOUT_COORD);
        assert_eq!(extreme_m.compute_style_flags() & STYLE_SIMPLE_BOX, 0);
    }

    #[test]
    fn style_flags_stay_synced_across_mutations_aborts_and_compaction() {
        let mut st = LayoutStore::new();
        let mut pct_w = LayoutStyle::default();
        pct_w.set_width(Dimension::percent(1.0));
        pct_w.set_margin_top(4.0);
        let mut abs_pct_h = LayoutStyle::default();
        abs_pct_h.set_position(Position::Absolute);
        abs_pct_h.set_height(Dimension::percent(0.5));
        let mut bordered = LayoutStyle::default();
        bordered.set_border([0.0, 0.0, 0.0, 1.0]);

        st.begin_commit();
        let a = add_leaf(&mut st, 1, 0, LayoutStyle::default());
        let b = add_leaf(&mut st, 2, 1, pct_w.clone());
        let c = add_leaf(&mut st, 3, 2, abs_pct_h.clone());
        let m = st.begin_children();
        st.push_child(a);
        st.push_child(b);
        st.push_child(c);
        let _root = st.sync_node(4, 3, LayoutStyle::default(), None, false, m, false).0;
        st.finish_flatten();
        assert_all_flags_synced(&st, "initial commit");

        // Direct set_style_and_mark_ancestors & restore_style_after_subtree.
        st.set_style_and_mark_ancestors(a, abs_pct_h.clone(), []);
        assert_all_flags_synced(&st, "set_style_and_mark_ancestors");
        st.restore_style_after_subtree(a, bordered.clone());
        assert_all_flags_synced(&st, "restore_style_after_subtree");

        // Full commit abort (both sync_node and direct set_style_and_mark_ancestors).
        st.begin_commit();
        let _ = add_leaf(&mut st, 1, 0, LayoutStyle::default());
        let _ = add_leaf(&mut st, 5, 4, pct_w.clone());
        st.set_style_and_mark_ancestors(b, abs_pct_h.clone(), []);
        st.abort_full_commit();
        assert_all_flags_synced(&st, "abort_full_commit");

        // Partial commit abort (sync_node + unjournaled direct set_style_and_mark_ancestors).
        st.begin_partial_commit([a, b]);
        let _ = add_leaf(&mut st, 1, 0, LayoutStyle::default());
        st.set_style_and_mark_ancestors(b, bordered.clone(), []);
        st.abort_partial_commit();
        assert_all_flags_synced(&st, "abort_partial_commit");

        // Compaction with holes preserves flags.
        st.begin_commit();
        let _ = add_leaf(&mut st, 3, 0, abs_pct_h.clone());
        st.finish_flatten();
        st.compact_slots_with_remap(|_, _| {});
        assert_all_flags_synced(&st, "compact_slots_with_remap");
    }
}