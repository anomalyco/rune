//! Compact geometry-only delta patches and single-slot recycled buffer handoff for
//! [`super::A11yCommitBatch`].

#![forbid(unsafe_code)]
#![cfg_attr(
    not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]

use rune_a11y::{Affine, NodeId as AkId, Rect as AkRect};

use super::BatchNode;

/// Maximum retained vector capacity in [`RecycledBatchBufs`] so a transient bulk spike is dropped
/// instead of pinned across idle frames.
#[doc(hidden)]
pub const MAX_RECYCLED_BATCH_CAP: usize = 512;

/// Compact in-place geometry patch queued inside [`super::A11yCommitBatch::Delta`] for a slot
/// proven strictly bounds/transform-only on the UI thread, avoiding `AkNode` construction and
/// cloning.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct BatchGeomPatch {
    #[doc(hidden)] pub id: AkId,
    #[doc(hidden)] pub print: u64,
    #[doc(hidden)] pub bounds: Option<AkRect>,
    #[doc(hidden)] pub transform: Option<Affine>,
}

/// Single-slot reusable `Vec<BatchNode>` and `Vec<BatchGeomPatch>` backing buffers returned from
/// the off-thread `rune-a11y` worker to eliminate repeated UI-thread allocations during
/// steady-state incremental updates.
#[derive(Default)]
#[doc(hidden)]
pub struct RecycledBatchBufs {
    #[doc(hidden)] pub nodes: Vec<BatchNode>,
    #[doc(hidden)] pub geom_patches: Vec<BatchGeomPatch>,
}

impl RecycledBatchBufs {
    /// Returns `true` when neither recycled slot holds heap capacity.
    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.nodes.capacity() == 0 && self.geom_patches.capacity() == 0
    }

    /// Clears both vectors and drops any allocation exceeding [`MAX_RECYCLED_BATCH_CAP`].
    #[inline]
    #[doc(hidden)]
    pub fn trim_oversized(&mut self) {
        self.nodes.clear();
        if self.nodes.capacity() > MAX_RECYCLED_BATCH_CAP {
            self.nodes = Vec::new();
        }
        self.geom_patches.clear();
        if self.geom_patches.capacity() > MAX_RECYCLED_BATCH_CAP {
            self.geom_patches = Vec::new();
        }
    }

    /// Clears `nodes` and `geom_patches` and retains whichever buffer has larger capacity within
    /// [`MAX_RECYCLED_BATCH_CAP`], dropping oversized spikes and preserving existing warm slots.
    #[inline]
    #[doc(hidden)]
    pub fn push(&mut self, mut nodes: Vec<BatchNode>, mut geom_patches: Vec<BatchGeomPatch>) {
        nodes.clear();
        if nodes.capacity() > self.nodes.capacity() && nodes.capacity() <= MAX_RECYCLED_BATCH_CAP {
            self.nodes = nodes;
        }
        geom_patches.clear();
        if geom_patches.capacity() > self.geom_patches.capacity()
            && geom_patches.capacity() <= MAX_RECYCLED_BATCH_CAP
        {
            self.geom_patches = geom_patches;
        }
    }

    /// Merges `other` into `self` via [`Self::push`].
    #[inline]
    #[doc(hidden)]
    pub fn merge(&mut self, other: Self) {
        self.push(other.nodes, other.geom_patches);
    }

    /// Takes the recycled `Vec<BatchNode>` and reserves at least `min_len` elements, returning an
    /// empty unallocated `Vec` (leaving any warm buffer in `self`) when `min_len == 0`.
    #[inline]
    #[doc(hidden)]
    pub fn take_nodes(&mut self, min_len: usize) -> Vec<BatchNode> {
        if min_len == 0 {
            return Vec::new();
        }
        let mut v = core::mem::take(&mut self.nodes);
        v.clear();
        v.reserve(min_len);
        v
    }
}
