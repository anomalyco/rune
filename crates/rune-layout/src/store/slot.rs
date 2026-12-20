//! Slot handles, 8-byte hot topology metadata, 32-byte resolved box geometry, and growth helpers.

use crate::geom::Size;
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
pub(super) const CHILD_LEN_MASK: u32 = !(HAS_CTX_BIT
    | MUTATED_BIT
    | COMMIT_DIRTY_BIT
    | ANCESTORS_STALE_BIT
    | OOF_ONLY_DIRTY_BIT
    | HIDDEN_CLEARED_BIT);

/// 8-byte hot topology and dirty metadata (8 nodes per 64-byte cache line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct SlotMeta {
    pub(crate) child_start: u32,
    /// Bits `0..26`: `child_len`. Bit `26`: `HIDDEN_CLEARED`. Bit `27`: `OOF_ONLY_DIRTY`. Bit `28`: `ANCESTORS_STALE`. Bit `29`: `COMMIT_DIRTY`. Bit `30`: `MUTATED`. Bit `31`: `HAS_CTX`.
    pub(crate) len_and_flags: u32,
}

const _: () = assert!(core::mem::size_of::<SlotMeta>() == 8);

impl SlotMeta {
    pub(crate) const EMPTY: Self = Self { child_start: 0, len_and_flags: 0 };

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
fn finite_inset_side(padding: f32, border: f32) -> f32 {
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