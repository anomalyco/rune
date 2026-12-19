//! Per-frame GPU spatial node table ABI shared by the uber shader, fast-path shaders, and
//! `rune-cpu-boot`.
//!
//! Each 48-byte [`SpatialNode`] holds a flattened content-local to window device-pixel offset,
//! cumulative opacity, packed flags / optional `fade_parent` index, flattened axis-aligned clip
//! rectangle, and packed soft clip-fade / signed clip-radius words. Slot `0` is always
//! [`SpatialNode::IDENTITY`]. The full 256-entry table is `12,288 B` (`12 KiB`), an exact multiple
//! of the 256-byte D3D12 CBV alignment and safely under the 16 KiB WebGPU / WebGL2
//! `max_uniform_buffer_binding_size` floor.

use std::mem::{align_of, offset_of, size_of};

use crate::instance::NO_CLIP;

/// Maximum number of entries in a frame's GPU spatial table (slot `0` = identity; slots `1..=255`
/// active).
pub const MAX_SPATIAL_NODES: usize = 256;

/// Byte size of one full `@group(0) @binding(7)` spatial node uniform table (`256 × 48 = 12,288 B`).
pub const SPATIAL_TABLE_BYTES: usize = MAX_SPATIAL_NODES * size_of::<SpatialNode>();

/// [`SpatialNode::meta`] bit: `fade[0..3] != 0` (soft clip-fade edges active).
pub const SPATIAL_FLAG_HAS_FADE: u32 = 1 << 0;
/// [`SpatialNode::meta`] bit: `fade[3] != 0` (rounded clip active).
pub const SPATIAL_FLAG_HAS_ROUND_CLIP: u32 = 1 << 1;
/// [`SpatialNode::meta`] bit: `opacity != 1.0`.
pub const SPATIAL_FLAG_HAS_OPACITY: u32 = 1 << 2;
/// [`SpatialNode::meta`] bit: `offset[0].fract() != 0.0 || offset[1].fract() != 0.0`.
pub const SPATIAL_FLAG_FRAC_OFFSET: u32 = 1 << 3;
/// [`SpatialNode::meta`] bit: at least one finite edge of `clip` has a non-zero fractional part.
pub const SPATIAL_FLAG_FRAC_CLIP: u32 = 1 << 4;
/// [`SpatialNode::meta`] bit: sticky node exempt from its owner's `clip_fade`.
pub const SPATIAL_FLAG_EXEMPT_FADE: u32 = 1 << 5;

/// One flattened entry in the `@group(0) @binding(7)` uniform spatial table (`48 B`, `3 × vec4`,
/// zero implicit padding).
///
/// WGSL layout (uniform struct alignment 16, stride 48):
/// `struct SpatialNode { offset: vec2<f32>, opacity: f32, meta: u32, clip: vec4<f32>, fade: vec4<u32> }`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialNode {
    /// Cumulative content-local to window device-pixel offset (`win = local + offset`).
    pub offset: [f32; 2],
    /// Cumulative opacity (`1.0` identity; `0.0` hidden).
    pub opacity: f32,
    /// Bits `0..8`: `SPATIAL_FLAG_*`; bits `8..16`: `fade_parent` (`0` = none, `1..=255` = nearest
    /// ancestor whose `fade != [0; 4]` could not fold into this node's `(clip, fade)`);
    /// bits `16..32`: `0`.
    pub meta: u32,
    /// Flattened axis-aligned clip in window device pixels `[x0, y0, x1, y1]`. Slot `0` =
    /// [`NO_CLIP`].
    pub clip: [f32; 4],
    /// Packed soft clip-fade and signed clip radii ([`crate::pack_fade`] /
    /// [`crate::pack_clip_radii`] ABI). Slot `0` = `[0; 4]`.
    pub fade: [u32; 4],
}

impl SpatialNode {
    /// Identity spatial node occupying slot `0` of every spatial table.
    pub const IDENTITY: Self = Self {
        offset: [0.0, 0.0],
        opacity: 1.0,
        meta: 0,
        clip: NO_CLIP,
        fade: [0; 4],
    };
}

impl Default for SpatialNode {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

const _: () = {
    assert!(size_of::<SpatialNode>() == 48);
    assert!(align_of::<SpatialNode>() == 4);
    assert!(offset_of!(SpatialNode, offset) == 0);
    assert!(offset_of!(SpatialNode, opacity) == 8);
    assert!(offset_of!(SpatialNode, meta) == 12);
    assert!(offset_of!(SpatialNode, clip) == 16);
    assert!(offset_of!(SpatialNode, fade) == 32);
    assert!(SPATIAL_TABLE_BYTES == 12_288);
    assert!(SPATIAL_TABLE_BYTES <= 16_384);
    assert!(SPATIAL_TABLE_BYTES % 256 == 0);
};

crate::instance::impl_pod_zeroable!(SpatialNode {
    offset: [f32; 2],
    opacity: f32,
    meta: u32,
    clip: [f32; 4],
    fade: [u32; 4],
});

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable;

    use super::*;

    #[test]
    fn identity_and_zeroed_layout() {
        assert_eq!(SpatialNode::default(), SpatialNode::IDENTITY);
        assert_eq!(SpatialNode::IDENTITY.offset, [0.0, 0.0]);
        assert_eq!(SpatialNode::IDENTITY.opacity, 1.0);
        assert_eq!(SpatialNode::IDENTITY.meta, 0);
        assert_eq!(SpatialNode::IDENTITY.clip, NO_CLIP);
        assert_eq!(SpatialNode::IDENTITY.fade, [0; 4]);
        let bytes = bytemuck::bytes_of(&SpatialNode::IDENTITY);
        assert_eq!(bytes.len(), 48);
        assert_eq!(
            *bytemuck::from_bytes::<SpatialNode>(bytes),
            SpatialNode::IDENTITY
        );
        assert_eq!(bytemuck::bytes_of(&SpatialNode::zeroed()), &[0u8; 48]);
    }

    #[test]
    fn flag_bits_are_distinct() {
        let flags = [
            SPATIAL_FLAG_HAS_FADE,
            SPATIAL_FLAG_HAS_ROUND_CLIP,
            SPATIAL_FLAG_HAS_OPACITY,
            SPATIAL_FLAG_FRAC_OFFSET,
            SPATIAL_FLAG_FRAC_CLIP,
            SPATIAL_FLAG_EXEMPT_FADE,
        ];
        let mut seen = 0u32;
        for f in flags {
            assert_eq!(f.count_ones(), 1);
            assert_eq!(seen & f, 0);
            assert!(f < (1 << 8));
            seen |= f;
        }
    }
}
