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
pub(super) const CHILD_LEN_MASK: u32 = !(HAS_CTX_BIT | MUTATED_BIT | INSET_MODE_MASK);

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
    /// existing 4-byte alignment padding so `RetainedSlot` stays 152 B on 64-bit.
    pub(crate) born_commit: u32,
}

const _: () = assert!(core::mem::size_of::<RetainedSlot>() <= 160);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<RetainedSlot>() == 152);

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
