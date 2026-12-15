//! Temporal supersampling (motion blur) shutter configuration and linear-light subframe
//! accumulator for headless capture and [`super::HeadlessStepper`].

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
use std::sync::LazyLock;

// This module is loaded via `#[path]`, so child modules resolve relative to `headless/`.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[path = "shutter/driver.rs"]
mod driver;

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub(super) use driver::try_run_shuttered_frame;

/// Maximum number of temporal subframes per captured frame for `--shutter` / [`Shutter`].
pub const MAX_SHUTTER_SAMPLES: u32 = 64;

/// Default film-style shutter angle in degrees (`180°`, half the frame interval).
pub const DEFAULT_SHUTTER_ANGLE: f64 = 180.0;

/// Temporal supersampling (motion blur) shutter configuration for headless capture and
/// [`super::HeadlessStepper`].
///
/// When `samples == 1` (the default), headless capture takes the single-sample path with zero
/// overhead and identical output. When `samples > 1`, each captured frame renders `samples`
/// subframes spread across its exposure window `(angle / 360.0) / fps`, accumulates them in
/// linear light (`f32`), divides by `samples`, and delivers only the averaged frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shutter {
    /// Number of temporal subframes rendered per captured frame (`1..=64`).
    pub samples: u32,
    /// Shutter angle in degrees (`(0.0, 360.0]`; default `180.0`, film-style half-frame exposure).
    pub angle: f64,
}

// `Shutter::parse` error messages, outlined off the parse path; `spec_shape_err` serves both
// malformed-shape branches.
#[cold]
#[inline(never)]
fn spec_shape_err(spec: &str) -> String {
    format!(
        "--shutter expects N or N:ANGLE (samples in 1..={MAX_SHUTTER_SAMPLES}, angle in (0, 360]): {spec}"
    )
}

#[cold]
#[inline(never)]
fn samples_parse_err(spec: &str) -> String {
    format!("--shutter expects an integer sample count in 1..={MAX_SHUTTER_SAMPLES}, got {spec:?}")
}

#[cold]
#[inline(never)]
fn angle_parse_err(spec: &str) -> String {
    format!("--shutter angle must be a number in (0, 360] degrees, got {spec:?}")
}

impl Default for Shutter {
    fn default() -> Self {
        Self { samples: 1, angle: DEFAULT_SHUTTER_ANGLE }
    }
}

impl Shutter {
    /// Creates a [`Shutter`] with explicit `samples` (`1..=64`) and `angle` in degrees
    /// (`(0.0, 360.0]`).
    #[inline]
    pub const fn new(samples: u32, angle: f64) -> Self {
        Self { samples, angle }
    }

    /// Creates a [`Shutter`] with `samples` (`1..=64`) and the default `180°` film shutter angle.
    #[inline]
    pub const fn samples(samples: u32) -> Self {
        Self { samples, angle: DEFAULT_SHUTTER_ANGLE }
    }

    /// Returns `true` when temporal supersampling is active (`samples > 1`).
    #[inline]
    pub const fn is_active(self) -> bool {
        self.samples > 1
    }

    /// Fraction of the frame interval during which the shutter stays open (`angle / 360.0`).
    #[inline]
    pub const fn exposure_fraction(self) -> f64 {
        self.angle / 360.0
    }

    /// Validates that `samples` is in `1..=MAX_SHUTTER_SAMPLES` and `angle` is finite in
    /// `(0.0, 360.0]`.
    pub fn validate(self) -> Result<(), String> {
        if self.samples == 0 || self.samples > MAX_SHUTTER_SAMPLES {
            return Err(format!(
                "--shutter samples must be an integer in 1..={MAX_SHUTTER_SAMPLES}, got {}",
                self.samples
            ));
        }
        if !self.angle.is_finite() || self.angle <= 0.0 || self.angle > 360.0 {
            return Err(format!(
                "--shutter angle must be finite in (0, 360] degrees, got {}",
                self.angle
            ));
        }
        Ok(())
    }

    /// Parses a `--shutter` CLI value in the form `N` or `N:ANGLE` (for example `8` or `8:360`).
    pub fn parse(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        let (samples_str, angle_str) = match trimmed.split_once(':') {
            Some((n, a)) => (n.trim(), Some(a.trim())),
            None => (trimmed, None),
        };
        if samples_str.is_empty() {
            return Err(spec_shape_err(spec));
        }
        let samples = samples_str.parse::<u32>().map_err(|_| samples_parse_err(spec))?;
        let angle = match angle_str {
            None => DEFAULT_SHUTTER_ANGLE,
            Some(a) if a.is_empty() || a.contains(':') => {
                return Err(spec_shape_err(spec));
            }
            Some(a) => a.parse::<f64>().map_err(|_| angle_parse_err(spec))?,
        };
        let shutter = Self { samples, angle };
        shutter.validate()?;
        Ok(shutter)
    }

    /// Exact virtual timestamp (in seconds) for subframe `sample_index` (`0..self.samples`) of
    /// integer frame `frame_index` at `fps`, computed directly from integer indices for zero drift.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[inline]
    pub(crate) fn sample_time(self, frame_index: u64, sample_index: u32, fps: f64) -> f64 {
        let offset =
            (f64::from(sample_index) + 0.5) / f64::from(self.samples) * self.exposure_fraction();
        (frame_index as f64 + offset) / fps
    }

    /// Exact virtual timestamp (in seconds) for subframe `sample_index` (`0..self.samples`)
    /// starting at nominal frame time `frame_start_s` at `fps`.
    #[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn sample_time_from(self, frame_start_s: f64, sample_index: u32, fps: f64) -> f64 {
        let offset =
            (f64::from(sample_index) + 0.5) / f64::from(self.samples) * self.exposure_fraction();
        frame_start_s + offset / fps
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
static SRGB_U8_TO_LINEAR: LazyLock<[f32; 256]> =
    LazyLock::new(|| std::array::from_fn(|i| crate::color::srgb_decode(i as f32 / 255.0)));

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
fn srgb_u8_to_linear(b: u8) -> f32 {
    SRGB_U8_TO_LINEAR[usize::from(b)]
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[inline]
fn linear_to_srgb_u8(v: f32) -> u8 {
    (crate::color::srgb_encode(v.clamp(0.0, 1.0)) * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[inline]
fn norm_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Pure-integer IEEE-754 binary32 -> binary16 conversion (round-to-nearest-even), safe on all
/// architectures including emulators without `F16C`.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[inline]
pub(super) fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        return if mant == 0 {
            sign | 0x7c00
        } else {
            sign | 0x7e00 | ((mant >> 13) as u16)
        };
    }
    let h_exp = exp - 112;
    if h_exp >= 31 {
        return sign | 0x7c00;
    }
    if h_exp <= 0 {
        if h_exp < -10 {
            return sign;
        }
        let sig = mant | 0x0080_0000;
        let shift = (14 - h_exp) as u32;
        let q = sig >> shift;
        let rem = sig & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let rounded = q + u32::from(rem > half || (rem == half && (q & 1) != 0));
        return sign | (rounded as u16);
    }
    let q = mant >> 13;
    let rem = mant & 0x1fff;
    let mut rounded_mant = q + u32::from(rem > 0x1000 || (rem == 0x1000 && (q & 1) != 0));
    let mut out_exp = h_exp as u32;
    if rounded_mant == 0x0400 {
        rounded_mant = 0;
        out_exp += 1;
        if out_exp >= 31 {
            return sign | 0x7c00;
        }
    }
    sign | ((out_exp << 10) as u16) | (rounded_mant as u16)
}

/// Reusable linear-light premultiplied `f32` RGBA accumulator for temporal supersampling.
///
/// Allocates one `Vec<f32>` (`width * height * 4` floats) and reuses its capacity across every
/// captured frame so memory stays strictly bounded over arbitrarily long videos.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
pub(crate) struct ShutterAccumulator {
    width: u32,
    height: u32,
    samples: u32,
    rgba: Vec<f32>,
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test))]
impl ShutterAccumulator {
    pub(crate) const fn new() -> Self {
        Self { width: 0, height: 0, samples: 0, rgba: Vec::new() }
    }

    /// Marks the accumulator empty while preserving its backing `Vec<f32>` allocation for reuse.
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.samples = 0;
    }

    /// Resets the accumulator to zero for a new `(width, height)` frame, reusing capacity.
    pub(crate) fn begin(&mut self, width: u32, height: u32) {
        let len = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        self.width = width;
        self.height = height;
        self.samples = 0;
        self.rgba.clear();
        self.rgba.resize(len, 0.0);
    }

    #[inline]
    pub(crate) const fn sample_count(&self) -> u32 {
        self.samples
    }

    #[inline]
    pub(crate) const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.rgba.capacity()
    }

    /// Accumulates one raw GPU offscreen readback buffer in premultiplied linear light (`f32`).
    ///
    /// - 8-bit sRGB inputs (`Rgba8Unorm*`, `Bgra8Unorm*`) are decoded through the exact sRGB EOTF.
    /// - 16-bit half-float (`Rgba16Float`) and 10-bit (`Rgb10a2Unorm`) linear inputs are
    ///   accumulated directly in linear light without clamping wide-gamut or HDR values.
    /// - Straight-alpha inputs (`premultiplied == false`, after `AlphaSurface`) are premultiplied
    ///   by alpha before summing so semi-transparent moving edges average without dark fringes.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn accumulate_raw(
        &mut self,
        raw: &[u8],
        format: rune_gpu::TextureFormat,
        premultiplied: bool,
        srgb_blend: bool,
    ) {
        match format {
            rune_gpu::TextureFormat::Rgba16Float => {
                for (dst, px) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(raw.as_chunks::<8>().0) {
                    let r = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]]));
                    let g = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]]));
                    let b = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]]));
                    let a = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]]));
                    if premultiplied {
                        dst[0] += r;
                        dst[1] += g;
                        dst[2] += b;
                        dst[3] += a;
                    } else {
                        dst[0] += r * a;
                        dst[1] += g * a;
                        dst[2] += b * a;
                        dst[3] += a;
                    }
                }
            }
            rune_gpu::TextureFormat::Rgb10a2Unorm => {
                for (dst, px) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(raw.as_chunks::<4>().0) {
                    let v = u32::from_le_bytes(*px);
                    let r = (v & 0x3ff) as f32 / 1023.0;
                    let g = ((v >> 10) & 0x3ff) as f32 / 1023.0;
                    let b = ((v >> 20) & 0x3ff) as f32 / 1023.0;
                    let a = ((v >> 30) & 0x3) as f32 / 3.0;
                    if premultiplied {
                        dst[0] += r;
                        dst[1] += g;
                        dst[2] += b;
                        dst[3] += a;
                    } else {
                        dst[0] += r * a;
                        dst[1] += g * a;
                        dst[2] += b * a;
                        dst[3] += a;
                    }
                }
            }
            rune_gpu::TextureFormat::Rgba8UnormSrgb | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
                let bgra = matches!(format, rune_gpu::TextureFormat::Bgra8UnormSrgb);
                for (dst, px) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(raw.as_chunks::<4>().0) {
                    let (rb, gb, bb, ab) = if bgra { (px[2], px[1], px[0], px[3]) } else { (px[0], px[1], px[2], px[3]) };
                    let a = f32::from(ab) / 255.0;
                    if premultiplied {
                        // Hardware `*Srgb` target holds `srgb_encode(linear_rgb * a)`.
                        dst[0] += srgb_u8_to_linear(rb);
                        dst[1] += srgb_u8_to_linear(gb);
                        dst[2] += srgb_u8_to_linear(bb);
                        dst[3] += a;
                    } else {
                        dst[0] += srgb_u8_to_linear(rb) * a;
                        dst[1] += srgb_u8_to_linear(gb) * a;
                        dst[2] += srgb_u8_to_linear(bb) * a;
                        dst[3] += a;
                    }
                }
            }
            _ => {
                let bgra = matches!(format, rune_gpu::TextureFormat::Bgra8Unorm);
                for (dst, px) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(raw.as_chunks::<4>().0) {
                    let (rb, gb, bb, ab) = if bgra { (px[2], px[1], px[0], px[3]) } else { (px[0], px[1], px[2], px[3]) };
                    let a = f32::from(ab) / 255.0;
                    if !srgb_blend {
                        let r = f32::from(rb) / 255.0;
                        let g = f32::from(gb) / 255.0;
                        let b = f32::from(bb) / 255.0;
                        if premultiplied {
                            dst[0] += r;
                            dst[1] += g;
                            dst[2] += b;
                            dst[3] += a;
                        } else {
                            dst[0] += r * a;
                            dst[1] += g * a;
                            dst[2] += b * a;
                            dst[3] += a;
                        }
                    } else if !premultiplied {
                        dst[0] += srgb_u8_to_linear(rb) * a;
                        dst[1] += srgb_u8_to_linear(gb) * a;
                        dst[2] += srgb_u8_to_linear(bb) * a;
                        dst[3] += a;
                    } else if ab == 255 {
                        dst[0] += srgb_u8_to_linear(rb);
                        dst[1] += srgb_u8_to_linear(gb);
                        dst[2] += srgb_u8_to_linear(bb);
                        dst[3] += 1.0;
                    } else if ab > 0 {
                        let inv_ab = 1.0 / f32::from(ab);
                        dst[0] += crate::color::srgb_decode((f32::from(rb) * inv_ab).clamp(0.0, 1.0)) * a;
                        dst[1] += crate::color::srgb_decode((f32::from(gb) * inv_ab).clamp(0.0, 1.0)) * a;
                        dst[2] += crate::color::srgb_decode((f32::from(bb) * inv_ab).clamp(0.0, 1.0)) * a;
                        dst[3] += a;
                    }
                }
            }
        }
        self.samples = self.samples.saturating_add(1);
    }

    /// Resolves accumulated subframes into tightly packed straight 16-bit LE RGBA (`rgba64le`),
    /// applying the sRGB OETF for [`crate::tooling::CaptureEncode::Native`] or BT.2020 PQ/HLG for
    /// HDR modes.
    pub(crate) fn resolve_rgba64le(&self, encode: crate::tooling::CaptureEncode) -> Vec<u8> {
        let mut out = vec![0u8; self.rgba.len().saturating_mul(2)];
        if self.samples == 0 {
            return out;
        }
        let inv = 1.0 / self.samples as f32;
        for (dst, src) in out.as_chunks_mut::<8>().0.iter_mut().zip(self.rgba.as_chunks::<4>().0) {
            let a = (src[3] * inv).clamp(0.0, 1.0);
            if a <= 0.0 || !a.is_finite() {
                *dst = [0; 8];
            } else {
                let scale = inv / a;
                let [r, g, b] = crate::tooling::record::encode_linear_rgb_to_u16(
                    [src[0] * scale, src[1] * scale, src[2] * scale],
                    encode,
                );
                let au = crate::tooling::record::norm_to_u16(a);
                let [r0, r1] = r.to_le_bytes();
                let [g0, g1] = g.to_le_bytes();
                let [b0, b1] = b.to_le_bytes();
                let [a0, a1] = au.to_le_bytes();
                *dst = [r0, r1, g0, g1, b0, b1, a0, a1];
            }
        }
        out
    }

    /// Resolves accumulated subframes into tightly packed straight sRGB RGBA8 bytes using the exact
    /// sRGB OETF with nearest-integer rounding and premultiplied-to-straight alpha recovery.
    pub(crate) fn resolve_srgb_rgba8(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.rgba.len()];
        if self.samples == 0 {
            return out;
        }
        let inv = 1.0 / self.samples as f32;
        for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.rgba.as_chunks::<4>().0) {
            let a = (src[3] * inv).clamp(0.0, 1.0);
            if a <= 0.0 || !a.is_finite() {
                *dst = [0, 0, 0, 0];
            } else {
                let scale = inv / a;
                *dst = [
                    linear_to_srgb_u8(src[0] * scale),
                    linear_to_srgb_u8(src[1] * scale),
                    linear_to_srgb_u8(src[2] * scale),
                    norm_to_u8(a),
                ];
            }
        }
        out
    }

    /// Resolves accumulated subframes into linear-light `f32` RGBA channels (`premultiplied_output`
    /// keeps premultiplied values unclamped for HDR/wide-gamut targets; `false` un-premultiplies to
    /// straight alpha).
    pub(crate) fn resolve_linear_f32(&self, premultiplied_output: bool) -> Vec<f32> {
        let mut out = vec![0.0f32; self.rgba.len()];
        if self.samples == 0 {
            return out;
        }
        let inv = 1.0 / self.samples as f32;
        for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.rgba.as_chunks::<4>().0) {
            if premultiplied_output {
                *dst = [src[0] * inv, src[1] * inv, src[2] * inv, src[3] * inv];
            } else {
                let a = src[3] * inv;
                if a <= 0.0 || !a.is_finite() {
                    *dst = [0.0, 0.0, 0.0, 0.0];
                } else {
                    let scale = inv / a;
                    *dst = [src[0] * scale, src[1] * scale, src[2] * scale, a];
                }
            }
        }
        out
    }

    /// Encodes accumulated subframes back into tightly packed bytes matching `format` (for
    /// [`super::LinearRgbaFrame::raw_bytes`] and [`crate::tooling::GpuFrameSink`] upload).
    pub(crate) fn resolve_target_bytes(
        &self,
        format: rune_gpu::TextureFormat,
        premultiplied_output: bool,
        srgb_blend: bool,
    ) -> Vec<u8> {
        let pixels = (self.width as usize).saturating_mul(self.height as usize);
        if self.samples == 0 {
            let bpp = format.block_copy_size(None).unwrap_or(4) as usize;
            return vec![0u8; pixels.saturating_mul(bpp)];
        }
        let inv = 1.0 / self.samples as f32;
        match format {
            rune_gpu::TextureFormat::Rgba16Float => {
                let linear = self.resolve_linear_f32(premultiplied_output);
                let mut out = Vec::with_capacity(pixels.saturating_mul(8));
                for c in linear {
                    out.extend_from_slice(&f32_to_f16_bits(c).to_le_bytes());
                }
                out
            }
            rune_gpu::TextureFormat::Rgb10a2Unorm => {
                let linear = self.resolve_linear_f32(premultiplied_output);
                let mut out = Vec::with_capacity(pixels.saturating_mul(4));
                for px in linear.as_chunks::<4>().0 {
                    let r = (px[0].clamp(0.0, 1.0) * 1023.0).round() as u32;
                    let g = (px[1].clamp(0.0, 1.0) * 1023.0).round() as u32;
                    let b = (px[2].clamp(0.0, 1.0) * 1023.0).round() as u32;
                    let a = (px[3].clamp(0.0, 1.0) * 3.0).round() as u32;
                    let packed = (r & 0x3ff) | ((g & 0x3ff) << 10) | ((b & 0x3ff) << 20) | ((a & 0x3) << 30);
                    out.extend_from_slice(&packed.to_le_bytes());
                }
                out
            }
            rune_gpu::TextureFormat::Rgba8UnormSrgb | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
                let bgra = matches!(format, rune_gpu::TextureFormat::Bgra8UnormSrgb);
                let mut out = Vec::with_capacity(pixels.saturating_mul(4));
                for src in self.rgba.as_chunks::<4>().0 {
                    let (r, g, b, a) = if premultiplied_output {
                        (
                            linear_to_srgb_u8(src[0] * inv),
                            linear_to_srgb_u8(src[1] * inv),
                            linear_to_srgb_u8(src[2] * inv),
                            norm_to_u8(src[3] * inv),
                        )
                    } else {
                        let a = (src[3] * inv).clamp(0.0, 1.0);
                        if a <= 0.0 || !a.is_finite() {
                            (0, 0, 0, 0)
                        } else {
                            let scale = inv / a;
                            (
                                linear_to_srgb_u8(src[0] * scale),
                                linear_to_srgb_u8(src[1] * scale),
                                linear_to_srgb_u8(src[2] * scale),
                                norm_to_u8(a),
                            )
                        }
                    };
                    let bytes = if bgra { [b, g, r, a] } else { [r, g, b, a] };
                    out.extend_from_slice(&bytes);
                }
                out
            }
            _ => {
                let bgra = matches!(format, rune_gpu::TextureFormat::Bgra8Unorm);
                let mut out = Vec::with_capacity(pixels.saturating_mul(4));
                for src in self.rgba.as_chunks::<4>().0 {
                    let a = (src[3] * inv).clamp(0.0, 1.0);
                    let (r, g, b, au) = if !srgb_blend {
                        if premultiplied_output {
                            (norm_to_u8(src[0] * inv), norm_to_u8(src[1] * inv), norm_to_u8(src[2] * inv), norm_to_u8(a))
                        } else if a <= 0.0 || !a.is_finite() {
                            (0, 0, 0, 0)
                        } else {
                            let scale = inv / a;
                            (norm_to_u8(src[0] * scale), norm_to_u8(src[1] * scale), norm_to_u8(src[2] * scale), norm_to_u8(a))
                        }
                    } else if a <= 0.0 || !a.is_finite() {
                        (0, 0, 0, 0)
                    } else {
                        let scale = inv / a;
                        let enc = |v: f32| {
                            let srgb = crate::color::srgb_encode(v.clamp(0.0, 1.0));
                            let out_c = if premultiplied_output { srgb * a } else { srgb };
                            norm_to_u8(out_c)
                        };
                        (enc(src[0] * scale), enc(src[1] * scale), enc(src[2] * scale), norm_to_u8(a))
                    };
                    let bytes = if bgra { [b, g, r, au] } else { [r, g, b, au] };
                    out.extend_from_slice(&bytes);
                }
                out
            }
        }
    }
}

#[cfg(test)]
#[path = "shutter/tests.rs"]
mod tests;