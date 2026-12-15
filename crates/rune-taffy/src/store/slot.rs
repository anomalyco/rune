//! Compact per-node slot layout (`RetainedSlot`), geometry (`BoxLayout`), and child slice iterator.

#![forbid(unsafe_code)]

use taffy::geometry::Size;
use taffy::tree::{Layout, NodeId};

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::style::CompactStyle;

/// Direct index into [`super::LayoutStore`]'s dense slot array.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SlotId(pub u32);

impl SlotId {
    #[inline(always)]
    pub const fn to_taffy(self) -> NodeId {
        NodeId::new(self.0 as u64)
    }

    #[inline(always)]
    pub fn from_taffy(id: NodeId) -> Self {
        Self(u64::from(id) as u32)
    }
}

/// Unrounded box geometry and combined `padding + border` insets (32 bytes vs 92 bytes for `taffy::Layout`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BoxLayout {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// `[left, top, right, bottom]` = `padding + border`.
    pub inset: [f32; 4],
}

const _: () = assert!(core::mem::size_of::<BoxLayout>() == 32);

impl BoxLayout {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
        inset: [0.0; 4],
    };

    #[inline(always)]
    pub fn from_taffy(l: &Layout) -> Self {
        Self {
            x: l.location.x,
            y: l.location.y,
            w: l.size.width,
            h: l.size.height,
            inset: [
                l.padding.left + l.border.left,
                l.padding.top + l.border.top,
                l.padding.right + l.border.right,
                l.padding.bottom + l.border.bottom,
            ],
        }
    }

    #[inline(always)]
    pub const fn size(&self) -> Size<f32> {
        Size {
            width: self.w,
            height: self.h,
        }
    }
}

pub(super) const HAS_CTX_BIT: u32 = 1 << 31;
pub(super) const MUTATED_BIT: u32 = 1 << 30;
const INSET_MODE_SHIFT: u32 = 28;
pub(super) const INSET_MODE_MASK: u32 = 0b11 << INSET_MODE_SHIFT;
pub(super) const INSET_ZERO: u32 = 0 << INSET_MODE_SHIFT;
pub(super) const INSET_INLINE_PAD: u32 = 1 << INSET_MODE_SHIFT;
pub(super) const INSET_SIDE: u32 = 2 << INSET_MODE_SHIFT;
pub(super) const COMMIT_DIRTY_BIT: u32 = 1 << 27;
pub(super) const CHILD_LEN_MASK: u32 =
    !(HAS_CTX_BIT | MUTATED_BIT | INSET_MODE_MASK | COMMIT_DIRTY_BIT);

#[derive(Debug, Clone)]
pub(crate) struct RetainedSlot {
    pub(crate) style: CompactStyle,
    pub(crate) cache: CompactCache,
    pub(crate) box_rect: [f32; 4],
    pub(crate) measure_hash: u64,
    pub(crate) child_start: u32,
    pub(crate) child_len_and_flags: u32,
    pub(crate) cache_overflow: u32,
    /// Commit generation when this slot was allocated (`0` when freed or compacted); fills
    /// existing 4-byte alignment padding so `RetainedSlot` stays 144 B on 64-bit.
    pub(crate) born_commit: u32,
}

const _: () = assert!(core::mem::size_of::<RetainedSlot>() <= 144);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<RetainedSlot>() == 144);

impl RetainedSlot {
    #[inline(always)]
    pub(super) fn empty() -> Self {
        Self {
            style: CompactStyle::default(),
            cache: CompactCache::new(),
            box_rect: [0.0; 4],
            measure_hash: 0,
            child_start: 0,
            child_len_and_flags: 0,
            cache_overflow: NO_OVERFLOW,
            born_commit: 0,
        }
    }

    #[inline(always)]
    pub(crate) fn child_len(&self) -> u32 {
        self.child_len_and_flags & CHILD_LEN_MASK
    }

    #[inline(always)]
    pub(crate) fn has_context(&self) -> bool {
        (self.child_len_and_flags & HAS_CTX_BIT) != 0
    }

    #[inline(always)]
    pub(super) fn has_mutated(&self) -> bool {
        (self.child_len_and_flags & MUTATED_BIT) != 0
    }

    #[inline(always)]
    pub(super) fn is_commit_dirty(&self) -> bool {
        (self.child_len_and_flags & COMMIT_DIRTY_BIT) != 0
    }

    #[inline(always)]
    pub(super) fn inset_mode(&self) -> u32 {
        self.child_len_and_flags & INSET_MODE_MASK
    }

    #[inline(always)]
    pub(super) fn set_inset_mode(&mut self, mode: u32) {
        self.child_len_and_flags = (self.child_len_and_flags & !INSET_MODE_MASK) | mode;
    }
}

/// Contiguous slice iterator over a node's child [`SlotId`]s for the current commit.
#[derive(Debug, Clone)]
pub struct SlotChildIter<'a>(pub(crate) core::slice::Iter<'a, u32>);

impl Iterator for SlotChildIter<'_> {
    type Item = NodeId;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|&s| NodeId::new(s as u64))
    }

    #[inline(always)]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for SlotChildIter<'_> {
    #[inline(always)]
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

/// Reserves capacity for at least `additional` more elements, keeping standard doubling below
/// `128 KiB` and stepping by 3-bit quarter-octave increments (`1.25x` at power-of-two boundaries,
/// rounded to `4096 B` page multiples) above `128 KiB`.
#[inline(always)]
pub(super) fn reserve_quarter_octave<T>(v: &mut Vec<T>, additional: usize) {
    let elem_size = core::mem::size_of::<T>();
    if elem_size == 0 || additional == 0 {
        return;
    }
    if v.capacity().saturating_sub(v.len()) >= additional {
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
