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

use crate::instance::{Kind, NO_CLIP};

/// IEEE-754 `f32` bit mask for tagged `(spatial_id: u16, kind: 0..=13)` values in
/// `Instance::params[1]`.
pub const SPATIAL_PARAMS_MASK: u32 = 0xFFF0_0000;

/// IEEE-754 `f32` bit prefix for tagged `(spatial_id: u16, kind: 0..=13)` values:
/// integer range `0x00A0_0000..=0x00AF_FFFF` (`10_485_760.0..=11_534_335.0`, exponent `150 = 0x96`,
/// exact unit spacing `1.0`, disjoint from `0.0..=13.0`, `99.0`, subnormals, `Inf`, and `NaN`).
pub const SPATIAL_PARAMS_TAG: u32 = 0x4B20_0000;

const SPATIAL_ID_PAYLOAD_MASK: u32 = 0x000F_FFF0;

/// Encodes `(kind, spatial_id)` into `Instance::params[1]`.
///
/// `spatial_id == 0` stays bit-identical to `kind.as_f32()` (`0.0..=13.0`).
#[inline(always)]
pub const fn pack_kind_spatial(kind: Kind, spatial_id: u16) -> f32 {
    if spatial_id == 0 {
        kind.as_f32()
    } else {
        f32::from_bits(SPATIAL_PARAMS_TAG | ((spatial_id as u32) << 4) | kind.as_u32())
    }
}

/// Decodes a tagged `(spatial_id, kind)` bit pattern on the cold path after `KIND_SLOT_LUT` misses.
#[inline(always)]
pub(crate) const fn unpack_tagged_kind(bits: u32) -> Option<Kind> {
    if (bits & SPATIAL_PARAMS_MASK) == SPATIAL_PARAMS_TAG && (bits & SPATIAL_ID_PAYLOAD_MASK) != 0 {
        Kind::from_u8((bits & 0xF) as u8)
    } else {
        None
    }
}

/// Extracts the `spatial_id` tagged into `Instance::params[1]` (`0` when untagged or when `v` does
/// not carry a valid tagged [`Kind`]).
#[inline(always)]
pub const fn unpack_spatial_id(v: f32) -> u16 {
    let bits = v.to_bits();
    if unpack_tagged_kind(bits).is_some() {
        ((bits >> 4) & 0xFFFF) as u16
    } else {
        0
    }
}

/// Decodes `(kind, spatial_id)` from `Instance::params[1]` in a single pass.
///
/// Equivalent to `(Kind::from_f32(v), unpack_spatial_id(v))`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub const fn unpack_kind_spatial(v: f32) -> (Option<Kind>, u16) {
    let bits = v.to_bits();
    if (bits << 1) == 0 {
        return (Some(Kind::Rect), 0);
    }
    if let Some(kind) = unpack_tagged_kind(bits) {
        return (Some(kind), ((bits >> 4) & 0xFFFF) as u16);
    }
    let slot = crate::instance::kind_slot(bits);
    let kind = if slot < crate::instance::KIND_SLOT_LUT.len() as u32 {
        crate::instance::KIND_SLOT_LUT[slot as usize]
    } else {
        None
    };
    (kind, 0)
}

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

    /// Returns `true` when every byte of `self` equals [`Self::IDENTITY`] (conservatively
    /// treating `-0.0` as non-identity, matching GPU spatial upload dirty tracking).
    #[inline]
    pub fn is_identity(&self) -> bool {
        bytemuck::bytes_of(self) == bytemuck::bytes_of(&Self::IDENTITY)
    }

    /// Returns [`Self::meta`] with bits `0..=4` (`HAS_FADE`, `HAS_ROUND_CLIP`, `HAS_OPACITY`,
    /// `FRAC_OFFSET`, `FRAC_CLIP`) ORed with the flags derived directly from `self`'s fields,
    /// preserving `SPATIAL_FLAG_EXEMPT_FADE` (bit 5) and `fade_parent` (bits `8..=15`).
    #[inline]
    pub fn effective_meta(self) -> u32 {
        const PRESERVE: u32 = SPATIAL_FLAG_HAS_FADE
            | SPATIAL_FLAG_HAS_ROUND_CLIP
            | SPATIAL_FLAG_HAS_OPACITY
            | SPATIAL_FLAG_FRAC_OFFSET
            | SPATIAL_FLAG_FRAC_CLIP
            | SPATIAL_FLAG_EXEMPT_FADE
            | 0xFF00;
        let mut m = self.meta & PRESERVE;
        if (self.fade[0] | self.fade[1] | self.fade[2]) != 0 {
            m |= SPATIAL_FLAG_HAS_FADE;
        }
        if self.fade[3] != 0 {
            m |= SPATIAL_FLAG_HAS_ROUND_CLIP;
        }
        if self.opacity != 1.0 {
            m |= SPATIAL_FLAG_HAS_OPACITY;
        }
        if !(self.offset[0].is_finite() && self.offset[0].fract() == 0.0)
            || !(self.offset[1].is_finite() && self.offset[1].fract() == 0.0)
        {
            m |= SPATIAL_FLAG_FRAC_OFFSET;
        }
        if self
            .clip
            .iter()
            .any(|&e| !e.is_finite() || e.fract() != 0.0)
        {
            m |= SPATIAL_FLAG_FRAC_CLIP;
        }
        m
    }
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

    #[test]
    fn pack_unpack_kind_spatial_round_trips_and_preserves_unknowns() {
        assert_eq!(pack_kind_spatial(Kind::Rect, 1).to_bits(), 0x4B20_0010);
        assert_eq!(pack_kind_spatial(Kind::Glyph, 255).to_bits(), 0x4B20_0FF2);
        assert_eq!(
            pack_kind_spatial(Kind::BackdropBlur, u16::MAX).to_bits(),
            0x4B2F_FFFD
        );

        for k in 0..Kind::COUNT as u8 {
            let kind = Kind::from_u8(k).expect("dense kind");
            let plain = pack_kind_spatial(kind, 0);
            assert_eq!(plain.to_bits(), kind.as_f32().to_bits());
            assert_eq!(Kind::from_f32(plain), Some(kind));
            assert_eq!(unpack_spatial_id(plain), 0);

            for sid in [1u16, 2, 17, 255, 256, 1024, u16::MAX] {
                let tagged = pack_kind_spatial(kind, sid);
                assert!(tagged.is_finite());
                assert_eq!(Kind::from_f32(tagged), Some(kind));
                assert_eq!(unpack_spatial_id(tagged), sid);
            }
        }

        for bad in [
            99.0_f32,
            -1.0,
            14.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::from_bits(SPATIAL_PARAMS_TAG),
            f32::from_bits(SPATIAL_PARAMS_TAG | (1 << 4) | 14),
            f32::from_bits(SPATIAL_PARAMS_TAG | (1 << 4) | 15),
        ] {
            assert_eq!(Kind::from_f32(bad), None, "bad={:#010x}", bad.to_bits());
            assert_eq!(unpack_spatial_id(bad), 0, "bad={:#010x}", bad.to_bits());
        }
    }

    #[test]
    fn instance_spatial_id_and_tagged_bounds_match_untagged() {
        use crate::instance::Instance;

        let mut rect = Instance {
            rect: [10.0, 20.0, 100.0, 40.0],
            params: [0.0, Kind::Rect.as_f32(), 0.0, 1.0],
            uv: [4.0, 6.0, -40.0, 30.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        let tagged_rect = rect.with_spatial_id(7);
        assert_eq!(tagged_rect.kind(), Some(Kind::Rect));
        assert_eq!(tagged_rect.spatial_id(), 7);
        assert_eq!(tagged_rect.quad_bounds(), rect.quad_bounds());
        assert_eq!(tagged_rect.layer_bounds(), rect.layer_bounds());
        assert_eq!(
            tagged_rect.pixel_bounds(200, 200),
            rect.pixel_bounds(200, 200)
        );
        assert_eq!(
            tagged_rect.with_spatial_id(0).params[1].to_bits(),
            rect.params[1].to_bits()
        );

        let rot_glyph = Instance {
            rect: [16.0, 24.0, 12.0, 20.0],
            params: [0.5, Kind::Glyph.as_f32(), 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        let tagged_glyph = rot_glyph.with_spatial_id(42);
        assert_eq!(tagged_glyph.quad_bounds(), rot_glyph.quad_bounds());
        assert_eq!(tagged_glyph.layer_bounds(), rot_glyph.layer_bounds());
        assert_eq!(
            tagged_glyph.pixel_bounds(200, 200),
            rot_glyph.pixel_bounds(200, 200)
        );

        rect.params[1] = 99.0;
        let still_bad = rect.with_spatial_id(3);
        assert_eq!(still_bad.params[1].to_bits(), 99.0_f32.to_bits());
        assert_eq!(still_bad.kind(), None);
        assert_eq!(still_bad.spatial_id(), 0);
        assert_eq!(still_bad.quad_bounds(), None);
    }

    #[test]
    fn effective_meta_derives_flags_and_preserves_parent() {
        assert_eq!(SpatialNode::IDENTITY.effective_meta(), 0);
        let node = SpatialNode {
            offset: [10.25, -4.0],
            opacity: 0.5,
            meta: SPATIAL_FLAG_EXEMPT_FADE | (3 << 8),
            clip: [1.5, 0.0, 100.0, 80.0],
            fade: [0x4000, 0, 0, 0x4100_0000],
        };
        assert_eq!(
            node.effective_meta(),
            SPATIAL_FLAG_HAS_FADE
                | SPATIAL_FLAG_HAS_ROUND_CLIP
                | SPATIAL_FLAG_HAS_OPACITY
                | SPATIAL_FLAG_FRAC_OFFSET
                | SPATIAL_FLAG_FRAC_CLIP
                | SPATIAL_FLAG_EXEMPT_FADE
                | (3 << 8),
        );
        let nan_clip = SpatialNode {
            clip: [f32::NAN, 0.0, 10.0, 10.0],
            ..SpatialNode::IDENTITY
        };
        assert_ne!(nan_clip.effective_meta() & SPATIAL_FLAG_FRAC_CLIP, 0);
    }

    #[test]
    fn is_identity_matches_exact_identity_bytes() {
        assert!(SpatialNode::IDENTITY.is_identity());
        assert!(!SpatialNode { offset: [-0.0, 0.0], ..SpatialNode::IDENTITY }.is_identity());
        assert!(!SpatialNode { offset: [1.0, 0.0], ..SpatialNode::IDENTITY }.is_identity());
        assert!(!SpatialNode { opacity: 0.5, ..SpatialNode::IDENTITY }.is_identity());
        assert!(!SpatialNode { opacity: f32::NAN, ..SpatialNode::IDENTITY }.is_identity());
        assert!(!SpatialNode { meta: 1, ..SpatialNode::IDENTITY }.is_identity());
        assert!(!SpatialNode { clip: [0.0, 0.0, 10.0, 10.0], ..SpatialNode::IDENTITY }.is_identity());
        assert!(!SpatialNode { fade: [0, 0, 0, 1], ..SpatialNode::IDENTITY }.is_identity());
    }
}
