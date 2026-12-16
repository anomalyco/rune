//! Exact IEEE-754 binary16 (`f16`) bit packing for [`LayoutStyle`](super::LayoutStyle).
//!
//! Encodes `±0.0` and normal `f16` values (`2^-14 ..= 65504.0`, 10-bit mantissa) bit-exactly:
//! every integer pixel in `0..=2048`, every half-pixel up to `1024.0`, and every quarter-pixel
//! up to `512.0` packs without precision loss. Values that cannot round-trip bit-exactly return
//! `None` and spill to cold `f32` storage.

/// IEEE-754 `f16` bit pattern for `1.0f32`.
pub(crate) const ONE_F16: u16 = 0x3C00;

/// Packs raw `f32` bits into an IEEE-754 `f16` iff [`unpack_f16_bits`] recovers the exact same bits.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn pack_f16_bits_exact(bits: u32) -> Option<u16> {
    let sign = ((bits >> 16) & 0x8000) as u16;
    let abs = bits & 0x7FFF_FFFF;
    if abs == 0 {
        return Some(sign);
    }
    let exp = abs >> 23;
    if exp.wrapping_sub(113) <= 29 && (abs & 0x1FFF) == 0 {
        let e16 = (exp - 112) as u16;
        let m16 = ((abs >> 13) & 0x03FF) as u16;
        Some(sign | (e16 << 10) | m16)
    } else {
        None
    }
}

/// Packs an `f32` into an IEEE-754 `f16` iff it round-trips bit-exactly.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn pack_f16_exact(v: f32) -> Option<u16> {
    pack_f16_bits_exact(v.to_bits())
}

/// Unpacks a `u16` produced by [`pack_f16_bits_exact`] back to exact raw `f32` bits.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn unpack_f16_bits(h: u16) -> u32 {
    let sign = ((h as u32) & 0x8000) << 16;
    let abs = (h & 0x7FFF) as u32;
    if abs == 0 {
        sign
    } else {
        sign | ((abs << 13) + (112 << 23))
    }
}

/// Unpacks a `u16` produced by [`pack_f16_exact`] back to its exact `f32` value.
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) const fn unpack_f16(h: u16) -> f32 {
    f32::from_bits(unpack_f16_bits(h))
}