//! Pixel-format decoding and high-depth (`rgba64le` / 16-bit PNG) encoding for headless readbacks.

use std::path::Path;

use crate::tooling::CaptureEncode;

/// Returns `true` when `format` carries more than 8 bits per color channel and should preserve
/// depth through `--video` (`rgba64le`) and `--out` (16-bit PNG).
#[inline]
#[doc(hidden)] pub const fn is_high_depth_format(format: rune_gpu::TextureFormat) -> bool {
    matches!(format, rune_gpu::TextureFormat::Rgb10a2Unorm | rune_gpu::TextureFormat::Rgba16Float)
}

/// Bit-exact 10-bit unsigned (`0..=1023`) to 16-bit unsigned (`0..=65535`) expansion via top-bit
/// replication: `(v << 6) | (v >> 4)`.
///
/// Maps `0 -> 0`, `1023 -> 65535`, and round-trips losslessly under `>> 6` for every 10-bit code.
#[inline]
#[doc(hidden)] pub const fn expand_10_to_16(v: u16) -> u16 {
    let v = v & 0x3ff;
    (v << 6) | (v >> 4)
}

/// Bit-exact 2-bit unsigned (`0..=3`) to 16-bit unsigned (`0..=65535`) expansion via bit
/// replication: `0 -> 0`, `1 -> 21845`, `2 -> 43690`, `3 -> 65535`.
#[inline]
#[doc(hidden)] pub const fn expand_2_to_16(v: u16) -> u16 {
    (v & 0x3) * 0x5555
}

/// Bit-exact 8-bit unsigned (`0..=255`) to 16-bit unsigned (`0..=65535`) expansion: `(v << 8) | v`.
#[inline]
#[doc(hidden)] pub const fn expand_8_to_16(v: u8) -> u16 {
    ((v as u16) << 8) | (v as u16)
}

/// Symmetric nearest-integer 16-bit unsigned (`0..=65535`) to 8-bit unsigned (`0..=255`) rounding.
#[inline]
#[doc(hidden)] pub const fn u16_to_u8(v: u16) -> u8 {
    (((v as u32) * 255 + 32_768) / 65_535) as u8
}

/// Quantizes a normalized `[0.0, 1.0]` signal to 16-bit unsigned integer (`0..=65535`), clamping
/// NaN and negative inputs to `0` and values `>= 1.0` to `65535`.
#[inline]
#[doc(hidden)] pub fn norm_to_u16(v: f32) -> u16 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= 1.0 {
        u16::MAX
    } else {
        (v * 65_535.0).round() as u16
    }
}

/// Encodes straight linear-light RGB (`1.0 == SDR white`) to 16-bit unsigned integer channels
/// using the sRGB OETF for [`CaptureEncode::Native`] or BT.2020 PQ / HLG for HDR modes.
#[inline]
#[doc(hidden)] pub fn encode_linear_rgb_to_u16(rgb: [f32; 3], encode: CaptureEncode) -> [u16; 3] {
    match encode {
        CaptureEncode::Native => {
            rgb.map(|c| norm_to_u16(crate::color::srgb_encode(c.clamp(0.0, 1.0))))
        }
        CaptureEncode::Pq { .. } | CaptureEncode::Hlg => {
            crate::tooling::headless::hdr_encode::encode_hdr_bt2020_cpu(rgb, encode)
                .map(norm_to_u16)
        }
    }
}

/// Unpacks already transfer-encoded `Rgb10a2Unorm` pixels (little-endian `u32` words:
/// R[9:0], G[19:10], B[29:20], A[31:30]) into tightly packed 16-bit LE `rgba64le` via exact
/// bit replication (`(v << 6) | (v >> 4)` for RGB, `a * 0x5555` for alpha).
#[doc(hidden)] pub fn unpack_rgb10a2_to_rgba64le(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len().saturating_mul(2));
    for px in raw.as_chunks::<4>().0 {
        let word = u32::from_le_bytes(*px);
        let r = expand_10_to_16((word & 0x3ff) as u16);
        let g = expand_10_to_16(((word >> 10) & 0x3ff) as u16);
        let b = expand_10_to_16(((word >> 20) & 0x3ff) as u16);
        let a = expand_2_to_16(((word >> 30) & 0x3) as u16);
        out.extend_from_slice(&r.to_le_bytes());
        out.extend_from_slice(&g.to_le_bytes());
        out.extend_from_slice(&b.to_le_bytes());
        out.extend_from_slice(&a.to_le_bytes());
    }
    out
}

/// Expands tightly packed straight RGBA8 (`4` bytes/px) into tightly packed `rgba64le` (`8` bytes/px)
/// via bit-exact 8→16-bit replication.
#[doc(hidden)] pub fn expand_rgba8_to_rgba64le(rgba8: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba8.len().saturating_mul(2));
    for &c in rgba8 {
        out.extend_from_slice(&expand_8_to_16(c).to_le_bytes());
    }
    out
}

/// Converts tightly packed `rgba64le` (`8` bytes/px) into tightly packed RGBA8 (`4` bytes/px) via
/// symmetric nearest-integer rounding.
#[doc(hidden)] pub fn rgba16le_to_rgba8(rgba64le: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba64le.len() / 2);
    for ch in rgba64le.as_chunks::<2>().0 {
        out.push(u16_to_u8(u16::from_le_bytes(*ch)));
    }
    out
}

/// Converts raw tightly packed readback bytes from `format` into tightly packed sRGB RGBA8.
///
/// Leaves `Rgba8Unorm` and `Rgba8UnormSrgb` bytes unchanged for zero-overhead default readback.
/// Swaps R/B for `Bgra8Unorm*`, and sRGB-encodes linear `Rgb10a2Unorm` and `Rgba16Float` pixels
/// (un-premultiplying when `premultiplied` is `true`, i.e. when `AlphaSurface` did not already
/// output straight alpha).
#[doc(hidden)] pub fn decode_readback_to_srgb_rgba8(
    mut raw: Vec<u8>,
    format: rune_gpu::TextureFormat,
    premultiplied: bool,
) -> Vec<u8> {
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm | rune_gpu::TextureFormat::Rgba8UnormSrgb => raw,
        rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
            for px in raw.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
            raw
        }
        rune_gpu::TextureFormat::Rgb10a2Unorm => {
            for px in raw.as_chunks_mut::<4>().0 {
                let v = u32::from_le_bytes(*px);
                let r = (v & 0x3ff) as f32 / 1023.0;
                let g = ((v >> 10) & 0x3ff) as f32 / 1023.0;
                let b = ((v >> 20) & 0x3ff) as f32 / 1023.0;
                let a = ((v >> 30) & 0x3) as f32 / 3.0;
                if a <= 0.0 {
                    *px = [0, 0, 0, 0];
                } else {
                    let to_u8 = |c: f32| {
                        let lin = if premultiplied { c / a } else { c }.clamp(0.0, 1.0);
                        (crate::color::srgb_encode(lin) * 255.0).round().clamp(0.0, 255.0) as u8
                    };
                    *px = [to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8];
                }
            }
            raw
        }
        rune_gpu::TextureFormat::Rgba16Float => {
            let mut out = Vec::with_capacity(raw.len() / 2);
            for px in raw.as_chunks::<8>().0 {
                let r = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]]));
                let g = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]]));
                let b = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]]));
                let a = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]])).clamp(0.0, 1.0);
                if a <= 0.0 || !a.is_finite() {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let to_u8 = |c: f32| {
                        let lin = if premultiplied { c / a } else { c }.clamp(0.0, 1.0);
                        (crate::color::srgb_encode(lin) * 255.0).round().clamp(0.0, 255.0) as u8
                    };
                    out.extend_from_slice(&[to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8]);
                }
            }
            out
        }
        _ => raw,
    }
}

/// Converts raw tightly packed GPU readback bytes from `format` into tightly packed 16-bit LE
/// straight RGBA (`rgba64le`), preserving full 10-bit and float precision.
///
/// - For `Rgb10a2Unorm` when already transfer-encoded (`srgb_blend && !encode.is_hdr()`), unpacks
///   with exact 10→16-bit bit replication `(v << 6) | (v >> 4)`.
/// - For linear `Rgb10a2Unorm` and `Rgba16Float`, un-premultiplies when `premultiplied` is `true`,
///   applies the requested transfer encoding (`sRGB` for `CaptureEncode::Native`, BT.2020 PQ or HLG
///   for HDR modes), and quantizes cleanly to 16-bit unsigned LE integers.
#[doc(hidden)] pub fn decode_readback_to_rgba64le(
    raw: &[u8],
    format: rune_gpu::TextureFormat,
    premultiplied: bool,
    srgb_blend: bool,
    encode: CaptureEncode,
) -> Vec<u8> {
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm | rune_gpu::TextureFormat::Rgba8UnormSrgb => {
            expand_rgba8_to_rgba64le(raw)
        }
        rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
            let mut out = Vec::with_capacity(raw.len().saturating_mul(2));
            for px in raw.as_chunks::<4>().0 {
                for c in [px[2], px[1], px[0], px[3]] {
                    out.extend_from_slice(&expand_8_to_16(c).to_le_bytes());
                }
            }
            out
        }
        rune_gpu::TextureFormat::Rgb10a2Unorm => {
            if srgb_blend && !encode.is_hdr() {
                if !premultiplied {
                    return unpack_rgb10a2_to_rgba64le(raw);
                }
                let mut out = Vec::with_capacity(raw.len().saturating_mul(2));
                for px in raw.as_chunks::<4>().0 {
                    let word = u32::from_le_bytes(*px);
                    let r10 = (word & 0x3ff) as u16;
                    let g10 = ((word >> 10) & 0x3ff) as u16;
                    let b10 = ((word >> 20) & 0x3ff) as u16;
                    let a2 = ((word >> 30) & 0x3) as u16;
                    let [ru, gu, bu, au] = if a2 == 0 {
                        [0; 4]
                    } else if a2 == 3 {
                        [expand_10_to_16(r10), expand_10_to_16(g10), expand_10_to_16(b10), u16::MAX]
                    } else {
                        let a = a2 as f32 / 3.0;
                        [
                            norm_to_u16((r10 as f32 / 1023.0) / a),
                            norm_to_u16((g10 as f32 / 1023.0) / a),
                            norm_to_u16((b10 as f32 / 1023.0) / a),
                            expand_2_to_16(a2),
                        ]
                    };
                    for c in [ru, gu, bu, au] {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
                return out;
            }
            let mut out = Vec::with_capacity(raw.len().saturating_mul(2));
            for px in raw.as_chunks::<4>().0 {
                let word = u32::from_le_bytes(*px);
                let a2 = ((word >> 30) & 0x3) as u16;
                if a2 == 0 {
                    out.extend_from_slice(&[0u8; 8]);
                } else {
                    let r = (word & 0x3ff) as f32 / 1023.0;
                    let g = ((word >> 10) & 0x3ff) as f32 / 1023.0;
                    let b = ((word >> 20) & 0x3ff) as f32 / 1023.0;
                    let a = a2 as f32 / 3.0;
                    let lin = if premultiplied && a2 < 3 {
                        [r / a, g / a, b / a]
                    } else {
                        [r, g, b]
                    };
                    let [ru, gu, bu] = encode_linear_rgb_to_u16(lin, encode);
                    let au = expand_2_to_16(a2);
                    for c in [ru, gu, bu, au] {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
            }
            out
        }
        rune_gpu::TextureFormat::Rgba16Float => {
            let mut out = Vec::with_capacity(raw.len());
            for px in raw.as_chunks::<8>().0 {
                let r = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]]));
                let g = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]]));
                let b = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]]));
                let a = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]])).clamp(0.0, 1.0);
                if a <= 0.0 || !a.is_finite() {
                    out.extend_from_slice(&[0u8; 8]);
                } else {
                    let lin = if premultiplied && a < 1.0 {
                        [r / a, g / a, b / a]
                    } else {
                        [r, g, b]
                    };
                    let [ru, gu, bu] = encode_linear_rgb_to_u16(lin, encode);
                    let au = norm_to_u16(a);
                    for c in [ru, gu, bu, au] {
                        out.extend_from_slice(&c.to_le_bytes());
                    }
                }
            }
            out
        }
        _ => expand_rgba8_to_rgba64le(raw),
    }
}

/// Decoded frame pixels delivered from headless GPU readbacks or shutter accumulation to
/// [`crate::tooling::headless::capture::OutputSink`].
#[doc(hidden)] pub struct DecodedFrame {
    /// 8-bit straight sRGB RGBA8 (`width * height * 4`), present when needed by 8-bit sinks
    /// (`--snap`, `--strip`, `FrameSink`, or 8-bit `--video`/`--out`).
    #[doc(hidden)] pub rgba8: Option<Vec<u8>>,
    /// 16-bit LE straight RGBA (`width * height * 8`, `rgba64le`), present when the capture
    /// format exceeds 8 bits (`Rgb10a2Unorm` or `Rgba16Float`) and `--video` or `--out` is active.
    #[doc(hidden)] pub rgba16le: Option<Vec<u8>>,
    /// Output color metadata describing the encoded frame.
    #[doc(hidden)] pub color: crate::image::ColorInfo,
}

impl DecodedFrame {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn rgba8_only(px: Vec<u8>) -> Self {
        Self {
            rgba8: Some(px),
            rgba16le: None,
            color: crate::image::ColorInfo::default(),
        }
    }

    #[doc(hidden)] pub fn byte_len(&self) -> usize {
        self.rgba16le.as_ref().or(self.rgba8.as_ref()).map_or(0, Vec::len)
    }

    #[doc(hidden)] pub fn decode_raw(
        raw: Vec<u8>,
        format: rune_gpu::TextureFormat,
        premultiplied: bool,
        srgb_blend: bool,
        encode: CaptureEncode,
        need_rgba8: bool,
        need_rgba16: bool,
    ) -> Self {
        let color = encode.color_info(format, srgb_blend);
        if !need_rgba16 || !is_high_depth_format(format) {
            let px = decode_readback_to_srgb_rgba8(raw, format, premultiplied);
            return Self { rgba8: Some(px), rgba16le: None, color };
        }
        let rgba16 = decode_readback_to_rgba64le(&raw, format, premultiplied, srgb_blend, encode);
        let rgba8 = if need_rgba8 {
            if encode.is_hdr() {
                Some(decode_readback_to_srgb_rgba8(raw, format, premultiplied))
            } else {
                Some(rgba16le_to_rgba8(&rgba16))
            }
        } else {
            None
        };
        Self { rgba8, rgba16le: Some(rgba16), color }
    }
}

/// Returns the 4-byte PNG Third Edition `cICP` payload
/// (`[colour_primaries, transfer_function, matrix_coefficients, video_full_range_flag]`, ITU-T H.273)
/// for HDR 16-bit PNGs, or `None` for SDR (which emits an `sRGB` chunk).
///
/// - BT.2020 PQ (`SMPTE ST 2084`): `[9, 16, 0, 1]`
/// - BT.2020 HLG (`ARIB STD-B67`): `[9, 18, 0, 1]`
#[cfg_attr(not(feature = "png"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn hdr_png_cicp(color: crate::image::ColorInfo) -> Option<[u8; 4]> {
    let transfer = match color.transfer {
        crate::image::Transfer::Pq => 16,
        crate::image::Transfer::Hlg => 18,
        crate::image::Transfer::Srgb
        | crate::image::Transfer::Bt709
        | crate::image::Transfer::Linear => return None,
    };
    let primaries = match color.gamut {
        crate::image::ColorGamut::Bt2020 => 9,
        crate::image::ColorGamut::DisplayP3 => 12,
        _ => 1,
    };
    // Matrix coefficients = 0 (Identity / RGB), full_range = 1 (0..=65535).
    Some([primaries, transfer, 0, 1])
}

/// Writes tightly packed `rgba64le` (little-endian 16-bit straight RGBA) as a 16-bit RGBA PNG
/// (converting each 16-bit sample to big-endian as required by the PNG specification).
///
/// Tags SDR outputs with an `sRGB` chunk and HDR outputs (PQ / HLG) with a PNG Third Edition
/// `cICP` chunk (ISO/IEC 23091-2) before `IDAT`.
#[doc(hidden)] pub fn write_png_rgba16le(
    path: &Path,
    width: u32,
    height: u32,
    rgba64le: &[u8],
    color: crate::image::ColorInfo,
) -> std::io::Result<()> {
    #[cfg(feature = "png")]
    {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let mut be = Vec::with_capacity(rgba64le.len());
        for ch in rgba64le.as_chunks::<2>().0 {
            be.push(ch[1]);
            be.push(ch[0]);
        }
        let cicp = hdr_png_cicp(color).map(|[color_primaries, transfer_characteristics, matrix_coefficients, full_range]| {
            rune_codecs::png::Cicp {
                color_primaries,
                transfer_characteristics,
                matrix_coefficients,
                video_full_range: full_range != 0,
            }
        });
        let opts = rune_codecs::png::EncodeOptions {
            srgb: cicp.is_none().then_some(rune_codecs::png::SrgbIntent::Perceptual),
            cicp,
            ..rune_codecs::png::EncodeOptions::default()
        };
        let bytes = rune_codecs::png::encode_rgba16_with_options(width, height, &be, &opts)
            .map_err(std::io::Error::other)?;
        std::fs::write(path, bytes)
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (path, width, height, rgba64le, color);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "write_png_rgba16le requires rune's `png` feature",
        ))
    }
}
