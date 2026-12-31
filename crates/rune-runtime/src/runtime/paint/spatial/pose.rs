//! Temporary flattened [`SpatialNode`] pose override for hit-testing queued pointer input against
//! a frame presented off-thread while the app thread was blocked.

#![forbid(unsafe_code)]

use rune_paint::SpatialNode;

use super::SPATIAL_COMPILED;
use crate::runtime::RuntimeCore;

/// Identity of the committed `SpatialTree` frame that a temporary hit-test pose was captured from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SpatialPoseStamp {
    pub build_gen: u64,
    pub hit_geom_gen: u64,
    pub content_hash: u64,
    pub nodes_len: usize,
    pub scale_bits: u32,
}

/// Committed `SpatialTree` node and logical-offset slices saved while a temporary pose is active.
#[doc(hidden)]
pub struct SavedSpatialPose {
    nodes: Vec<SpatialNode>,
    offsets_pt: Vec<[f32; 2]>,
    stamp: SpatialPoseStamp,
}

impl RuntimeCore {
    /// Returns the [`SpatialPoseStamp`] of the currently painted spatial tree when active.
    #[inline]
    #[doc(hidden)]
    pub fn spatial_pose_stamp(&self) -> Option<SpatialPoseStamp> {
        let sp = &self.paint.spatial;
        if !SPATIAL_COMPILED || !sp.is_active() {
            return None;
        }
        let scale = self.env.scale;
        if !(scale.is_finite() && scale > 0.0) {
            return None;
        }
        Some(SpatialPoseStamp {
            build_gen: self.tree.build_gen,
            hit_geom_gen: self.tree.hit_geom_gen,
            content_hash: sp.content_hash(),
            nodes_len: sp.nodes.len(),
            scale_bits: scale.to_bits(),
        })
    }

    /// Temporarily replaces flattened `SpatialTree` nodes (and shifted logical `offsets_pt`) with
    /// `nodes` so pointer hit-testing and `to_local` read the pose that was actually on screen.
    ///
    /// Returns `None` without allocating when `self` no longer matches `expected`, when lengths
    /// disagree, or when `nodes` is byte-identical to the committed pose. Callers must pass any
    /// returned [`SavedSpatialPose`] back to [`Self::restore_temp_spatial_pose`] before painting
    /// or stepping the runtime.
    #[doc(hidden)]
    pub fn apply_temp_spatial_pose(
        &mut self,
        expected: SpatialPoseStamp,
        nodes: &[SpatialNode],
    ) -> Option<SavedSpatialPose> {
        if !SPATIAL_COMPILED || self.spatial_pose_stamp() != Some(expected) {
            return None;
        }
        let scale = self.env.scale;
        let sp = &mut self.paint.spatial;
        if nodes.len() != expected.nodes_len || sp.offsets_pt.len() != nodes.len() {
            return None;
        }
        if bytemuck::cast_slice::<SpatialNode, u8>(&sp.nodes)
            == bytemuck::cast_slice::<SpatialNode, u8>(nodes)
        {
            return None;
        }
        let saved = SavedSpatialPose {
            nodes: sp.nodes.clone(),
            offsets_pt: sp.offsets_pt.clone(),
            stamp: expected,
        };
        for (sid, &next) in nodes.iter().enumerate().skip(1) {
            let prev_off = sp.nodes[sid].offset;
            sp.nodes[sid] = next;
            // Preserve exact unsnapped `offsets_pt` on stationary rows (such as unrelated
            // scrollports) while keeping shifted rows aligned with their presented device offset.
            if prev_off.map(f32::to_bits) != next.offset.map(f32::to_bits) {
                sp.offsets_pt[sid] = [next.offset[0] / scale + 0.0, next.offset[1] / scale + 0.0];
            }
        }
        self.pointer.clear_hover_cache();
        Some(saved)
    }

    /// Restores the committed `SpatialTree` pose saved by [`Self::apply_temp_spatial_pose`].
    ///
    /// Leaves the tree untouched if a newer paint replaced it in the meantime.
    #[doc(hidden)]
    pub fn restore_temp_spatial_pose(&mut self, saved: SavedSpatialPose) {
        if !SPATIAL_COMPILED || self.spatial_pose_stamp() != Some(saved.stamp) {
            return;
        }
        let sp = &mut self.paint.spatial;
        if sp.nodes.len() != saved.nodes.len() || sp.offsets_pt.len() != saved.offsets_pt.len() {
            return;
        }
        sp.nodes.copy_from_slice(&saved.nodes);
        sp.offsets_pt.copy_from_slice(&saved.offsets_pt);
        self.pointer.clear_hover_cache();
    }
}
