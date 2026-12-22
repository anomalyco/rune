//! sRGB transfer lookup tables shared by mip building and area resampling.

use super::byte;

/// sRGB transfer tables, so mip generation runs no `powf` per pixel.
pub(crate) struct Srgb {
    /// Linear light of each sRGB byte in `[0.0, 1.0]`.
    pub(super) decode: [f32; 256],
    /// `up[k]`: the linear value at and above which the sRGB encoding rounds past byte `k`.
    up: [f32; 256],
    /// The byte at the low edge of each 1/`STEPS` of linear light. The curve's steepest
    /// slope (12.92) crosses under one byte per step, so one `up` comparison finishes it.
    coarse: [u8; STEPS + 1],
    /// Linear light of each sRGB byte quantized to `0..=65535`.
    pub(super) decode_u16: [u16; 256],
    /// `up_u16[k]`: the smallest `u16` linear value whose sRGB encoding rounds past byte `k`.
    up_u16: [u16; 256],
    /// The byte at the low edge of each 16-wide `u16` bin `(v >> 4)`, capped at 254 so
    /// `b + u8::from(v >= up_u16[b])` reaches 255 without overflowing `u8`.
    coarse_u16: [u8; STEPS],
}
const STEPS: usize = 4096;
pub(super) static SRGB: std::sync::LazyLock<Srgb> = std::sync::LazyLock::new(|| {
    let decode: [f32; 256] = std::array::from_fn(|i| rune_core::color::srgb_decode(i as f32 / 255.0));
    let mut up: [f32; 256] = std::array::from_fn(|k| rune_core::color::srgb_decode((k as f32 + 0.5) / 255.0));
    up[255] = f32::INFINITY;
    let decode_u16: [u16; 256] = std::array::from_fn(|i| (decode[i] * 65535.0).round() as u16);
    let mut up_u16 = [u16::MAX; 256];
    for k in 0..255usize {
        let mut t = (up[k] * 65535.0).floor().clamp(0.0, 65535.0) as u32;
        while t < 65535 && byte(rune_core::color::srgb_encode(t as f32 / 65535.0)) <= k as u8 {
            t += 1;
        }
        up_u16[k] = t as u16;
    }
    let coarse_u16: [u8; STEPS] = std::array::from_fn(|bin| {
        let low = (bin as u16) << 4;
        (up_u16.partition_point(|&t| t <= low) as u8).min(254)
    });
    Srgb {
        coarse: std::array::from_fn(|i| up.partition_point(|&t| t <= i as f32 / STEPS as f32) as u8),
        decode,
        up,
        decode_u16,
        up_u16,
        coarse_u16,
    }
});
impl Srgb {
    /// The sRGB byte of premultiplied linear `v`, capped by its quantized alpha `a` so a pixel
    /// whose alpha rounded to zero emits no light.
    #[inline(always)]
    pub(super) fn encode(&self, v: f32, a: u8) -> u8 {
        self.encode_clamped(v, a as f32 * (1.0 / 255.0))
    }

    /// The sRGB byte of opaque linear `v` (`a == 255`), skipping the alpha scaling multiply.
    #[inline(always)]
    pub(super) fn encode_opaque(&self, v: f32) -> u8 {
        self.encode_clamped(v, 1.0)
    }

    #[inline(always)]
    fn encode_clamped(&self, v: f32, max: f32) -> u8 {
        let v = v.clamp(0.0, max);
        let b = self.coarse[(v * STEPS as f32) as usize];
        b + u8::from(v >= self.up[b as usize])
    }

    /// The sRGB byte of linear `v`, mapping `NaN`, `-Inf`, and `<= 0.0` to `0`, and `>= 1.0`
    /// (including `+Inf`) to `255`.
    #[cfg(any(
        test,
        feature = "icc",
        all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))
    ))]
    #[inline(always)]
    pub(crate) fn encode_linear_clamped(&self, v: f32) -> u8 {
        if v > 0.0 {
            if v >= 1.0 {
                255
            } else {
                let b = self.coarse[(v * STEPS as f32) as usize];
                b + u8::from(v >= self.up[b as usize])
            }
        } else {
            0
        }
    }

    /// The sRGB byte of opaque linear `v` (`0..=65535`), using pure integer bit-shift + LUT.
    #[inline(always)]
    pub(super) fn encode_u16_opaque(&self, v: u16) -> u8 {
        let b = self.coarse_u16[(v >> 4) as usize];
        b + u8::from(v >= self.up_u16[b as usize])
    }

    /// The sRGB byte of premultiplied linear `v` (`0..=65535`), capped by its quantized alpha `a`
    /// (`a * 257` maps `0..=255` onto `0..=65535` identically to `a / 255.0`).
    #[inline(always)]
    pub(super) fn encode_u16(&self, v: u16, a: u8) -> u8 {
        self.encode_u16_opaque(v.min(u16::from(a) * 257))
    }
}
