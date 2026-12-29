//! Pure-Rust NV12/P010/BGRA/Rgba16Float to upright sRGB RGBA8 conversion for video thumbnails.
//!
//! Colour equations (8-bit NV12 and 10-bit left-aligned P010 limited/full range,
//! BT.601/BT.709/BT.2020 NCL matrix, sRGB/BT.709/Linear/PQ/HLG transfer, sRGB/Display P3/BT.2020
//! gamut) match `native_surface::nv12_reference` / `p010_reference` (with PQ and HLG tone-mapped
//! to SDR via ITU-R BT.2390 at `DEFAULT_HDR_PEAK_NITS`, matching `video.wgsl` on SDR targets).

use crate::native_surface::{
    ByteFrame, ColorGamut, DEFAULT_HDR_PEAK_NITS, Format, Orient, Transfer, gamut_to_linear_srgb,
    hlg_to_linear_edr_rgb, matrix_kr_kb, tone_map_bt2390, validate_orient,
};
use std::sync::LazyLock;

const LUT_STEPS: usize = 4096;

/// IEC 61966-2-1 sRGB linear segment cutoff (matches `rune_core::color::srgb_encode`).
const SRGB_TOE_LIMIT: f32 = 0.003_130_8;

fn build_decode_lut(transfer: Transfer) -> [f32; LUT_STEPS + 1] {
    std::array::from_fn(|i| crate::native_surface::linear(i as f32 / LUT_STEPS as f32, transfer))
}

/// Precomputed BT.709 optical transfer -> sRGB 8-bit encoding LUT (matches `video.wgsl`).
static BT709_TO_SRGB: LazyLock<[u8; LUT_STEPS + 1]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let x = i as f32 / LUT_STEPS as f32;
        let linear = crate::native_surface::linear(x, Transfer::Bt709);
        let srgb = rune_core::color::srgb_encode(linear.clamp(0.0, 1.0));
        (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
    })
});

/// Precomputed linear light -> sRGB 8-bit encoding LUT (matches `rune_core::color::srgb_encode`).
static LINEAR_TO_SRGB_U8: LazyLock<[u8; LUT_STEPS + 1]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let x = i as f32 / LUT_STEPS as f32;
        (clamp_unit(rune_core::color::srgb_encode(x)) * 255.0).round() as u8
    })
});

/// Precomputed sRGB transfer -> linear light LUT (matches `native_surface::linear`).
static SRGB_TO_LINEAR: LazyLock<[f32; LUT_STEPS + 1]> =
    LazyLock::new(|| build_decode_lut(Transfer::Srgb));

/// Precomputed BT.709 transfer -> linear light LUT (matches `native_surface::linear`).
static BT709_TO_LINEAR: LazyLock<[f32; LUT_STEPS + 1]> =
    LazyLock::new(|| build_decode_lut(Transfer::Bt709));

/// Precomputed SMPTE ST 2084 (PQ) -> linear EDR LUT (`1.0 == 203 cd/m²`).
static PQ_TO_LINEAR: LazyLock<[f32; LUT_STEPS + 1]> =
    LazyLock::new(|| build_decode_lut(Transfer::Pq));

/// Precomputed achromatic HLG -> linear EDR LUT (`1.0 == 203 cd/m²`).
static HLG_TO_LINEAR: LazyLock<[f32; LUT_STEPS + 1]> =
    LazyLock::new(|| build_decode_lut(Transfer::Hlg));

#[inline]
fn f16_to_f32(h: u16) -> f32 {
    let h = u32::from(h);
    let sign = (h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x03ff;
    let bits = if exp == 0 {
        sign | (mant as f32 * (1.0 / 16_777_216.0)).to_bits()
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13) | if mant != 0 { 0x0040_0000 } else { 0 }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    sanitize_f16_decoded(f32::from_bits(bits))
}

#[inline]
fn clamp_unit(v: f32) -> f32 {
    if v.is_nan() || v <= 0.0 { 0.0 } else { v.min(1.0) }
}

#[inline]
fn sanitize_f16_decoded(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-65_504.0, 65_504.0) }
}

#[inline]
fn linear_to_srgb_u8(v: f32, lut: &[u8; LUT_STEPS + 1]) -> u8 {
    let x = clamp_unit(v);
    if x <= SRGB_TOE_LIMIT {
        return (x * 12.92 * 255.0).round() as u8;
    }
    lut[((x * LUT_STEPS as f32).round() as usize).min(LUT_STEPS)]
}

#[inline]
fn sample_linear_lut(v: f32, lut: &[f32; LUT_STEPS + 1]) -> f32 {
    let pos = clamp_unit(v) * LUT_STEPS as f32;
    let idx = pos as usize;
    if idx >= LUT_STEPS {
        return lut[LUT_STEPS];
    }
    let lo = lut[idx];
    lo + (lut[idx + 1] - lo) * (pos - idx as f32)
}

#[inline]
fn decode_transfer_lut(transfer: Transfer) -> &'static [f32; LUT_STEPS + 1] {
    match transfer {
        Transfer::Srgb => &SRGB_TO_LINEAR,
        Transfer::Bt709 => &BT709_TO_LINEAR,
        Transfer::Pq => &PQ_TO_LINEAR,
        Transfer::Hlg => &HLG_TO_LINEAR,
        Transfer::Linear => unreachable!("linear transfer does not use a decode LUT"),
    }
}

/// Per-frame transfer plan resolved once outside pixel loops so untouched `LazyLock` LUTs stay
/// uninitialized and inner loops avoid repeating `LazyLock` initialization checks.
#[derive(Clone, Copy)]
enum TransferPlan {
    SrgbIdentity,
    Bt709ToSrgb(&'static [u8; LUT_STEPS + 1]),
    LinearToSrgb(&'static [u8; LUT_STEPS + 1]),
    LinearWide { gamut: ColorGamut, encode: &'static [u8; LUT_STEPS + 1] },
    SdrWide { decode: &'static [f32; LUT_STEPS + 1], gamut: ColorGamut, encode: &'static [u8; LUT_STEPS + 1] },
    Pq { decode: &'static [f32; LUT_STEPS + 1], gamut: ColorGamut, encode: &'static [u8; LUT_STEPS + 1] },
    Hlg { gamut: ColorGamut, encode: &'static [u8; LUT_STEPS + 1] },
}

impl TransferPlan {
    #[inline]
    fn new(transfer: Transfer, gamut: ColorGamut) -> Self {
        match (transfer, gamut) {
            (Transfer::Pq, _) => {
                Self::Pq { decode: decode_transfer_lut(Transfer::Pq), gamut, encode: &LINEAR_TO_SRGB_U8 }
            }
            (Transfer::Hlg, _) => Self::Hlg { gamut, encode: &LINEAR_TO_SRGB_U8 },
            (Transfer::Srgb, ColorGamut::Srgb) => Self::SrgbIdentity,
            (Transfer::Bt709, ColorGamut::Srgb) => Self::Bt709ToSrgb(&BT709_TO_SRGB),
            (Transfer::Linear, ColorGamut::Srgb) => Self::LinearToSrgb(&LINEAR_TO_SRGB_U8),
            (Transfer::Linear, _) => Self::LinearWide { gamut, encode: &LINEAR_TO_SRGB_U8 },
            (Transfer::Srgb | Transfer::Bt709, _) => {
                Self::SdrWide { decode: decode_transfer_lut(transfer), gamut, encode: &LINEAR_TO_SRGB_U8 }
            }
        }
    }

    #[inline]
    fn encode_rgb(self, rgb: [f32; 3]) -> [u8; 3] {
        match self {
            Self::SrgbIdentity => rgb.map(|c| (clamp_unit(c) * 255.0).round() as u8),
            Self::Bt709ToSrgb(lut) => {
                rgb.map(|c| lut[((clamp_unit(c) * LUT_STEPS as f32).round() as usize).min(LUT_STEPS)])
            }
            Self::LinearToSrgb(encode) => rgb.map(|c| linear_to_srgb_u8(c, encode)),
            Self::LinearWide { gamut, encode } => {
                gamut_to_linear_srgb(rgb.map(sanitize_f16_decoded), gamut)
                    .map(|c| linear_to_srgb_u8(c, encode))
            }
            Self::SdrWide { decode, gamut, encode } => {
                let lin = rgb.map(|c| sample_linear_lut(c, decode));
                gamut_to_linear_srgb(lin, gamut).map(|c| linear_to_srgb_u8(c, encode))
            }
            Self::Pq { decode, gamut, encode } => {
                let lin = rgb.map(|c| sample_linear_lut(c, decode));
                let mapped = tone_map_bt2390(lin, DEFAULT_HDR_PEAK_NITS, 1.0);
                gamut_to_linear_srgb(mapped, gamut).map(|c| linear_to_srgb_u8(c, encode))
            }
            Self::Hlg { gamut, encode } => {
                let lin = hlg_to_linear_edr_rgb(rgb.map(clamp_unit), gamut);
                let mapped = tone_map_bt2390(lin, DEFAULT_HDR_PEAK_NITS, 1.0);
                gamut_to_linear_srgb(mapped, gamut).map(|c| linear_to_srgb_u8(c, encode))
            }
        }
    }
}

#[cfg(test)]
fn encode_channel(v: f32, transfer: Transfer, lut: &[u8; LUT_STEPS + 1]) -> u8 {
    let x = clamp_unit(v);
    match transfer {
        Transfer::Srgb => (x * 255.0).round() as u8,
        Transfer::Bt709 => lut[((x * LUT_STEPS as f32).round() as usize).min(LUT_STEPS)],
        Transfer::Linear => linear_to_srgb_u8(x, &LINEAR_TO_SRGB_U8),
        Transfer::Pq | Transfer::Hlg => {
            let lin = sample_linear_lut(x, decode_transfer_lut(transfer));
            let mapped = tone_map_bt2390([lin; 3], DEFAULT_HDR_PEAK_NITS, 1.0)[0];
            linear_to_srgb_u8(mapped, &LINEAR_TO_SRGB_U8)
        }
    }
}

#[cfg(test)]
fn encode_rgb(rgb: [f32; 3], transfer: Transfer, gamut: ColorGamut, _lut: &[u8; LUT_STEPS + 1]) -> [u8; 3] {
    TransferPlan::new(transfer, gamut).encode_rgb(rgb)
}

const PIXEL_BATCH_LEN: usize = 64;
const TILE_SIDE: usize = 32;

/// Small 256-byte stack staging buffer for sequential RGBA appends into an unzeroed `Vec<u8>`.
struct PixelBatch {
    buf: [[u8; 4]; PIXEL_BATCH_LEN],
    len: usize,
}

impl PixelBatch {
    #[inline]
    fn new() -> Self {
        Self { buf: [[0; 4]; PIXEL_BATCH_LEN], len: 0 }
    }

    #[inline]
    fn push(&mut self, out: &mut Vec<u8>, px: [u8; 4]) {
        self.buf[self.len] = px;
        self.len += 1;
        if self.len == self.buf.len() {
            out.extend_from_slice(self.buf.as_flattened());
            self.len = 0;
        }
    }

    #[inline]
    fn flush(&mut self, out: &mut Vec<u8>) {
        if self.len > 0 {
            out.extend_from_slice(self.buf[..self.len].as_flattened());
            self.len = 0;
        }
    }
}

/// Precomputed `5 × [f32; 256]` (5.00 KiB) per-code NV12 terms built with the exact scalar `f32`
/// expressions so callers avoid per-pixel divisions while remaining bit-identical (`0` LSB drift).
struct Nv12Luts {
    y: [f32; 256],
    r_cr: [f32; 256],
    g_cb: [f32; 256],
    g_cr: [f32; 256],
    b_cb: [f32; 256],
}

impl Nv12Luts {
    fn new(kr: f32, kb: f32, limited: bool) -> Self {
        let kg = 1.0 - kr - kb;
        let r_cr = 2.0 * (1.0 - kr);
        let b_cb = 2.0 * (1.0 - kb);
        let g_cr = -kr * r_cr / kg;
        let g_cb = -kb * b_cb / kg;
        let mut y = [0.0_f32; 256];
        let mut r_cr_lut = [0.0_f32; 256];
        let mut g_cb_lut = [0.0_f32; 256];
        let mut g_cr_lut = [0.0_f32; 256];
        let mut b_cb_lut = [0.0_f32; 256];
        for i in 0..256 {
            let mut yv = i as f32 / 255.0;
            let mut c = i as f32 / 255.0 - 128.0 / 255.0;
            if limited {
                yv = (yv - 16.0 / 255.0) * (255.0 / 219.0);
                c *= 255.0 / 224.0;
            }
            y[i] = yv;
            r_cr_lut[i] = r_cr * c;
            g_cb_lut[i] = g_cb * c;
            g_cr_lut[i] = g_cr * c;
            b_cb_lut[i] = b_cb * c;
        }
        Self { y, r_cr: r_cr_lut, g_cb: g_cb_lut, g_cr: g_cr_lut, b_cb: b_cb_lut }
    }

    #[inline]
    fn decode_chroma(&self, cb: u8, cr: u8) -> [f32; 3] {
        [self.r_cr[usize::from(cr)], self.g_cb[usize::from(cb)] + self.g_cr[usize::from(cr)], self.b_cb[usize::from(cb)]]
    }

    #[inline]
    fn encode_ycbcr(&self, plan: TransferPlan, y: u8, [r, g, b]: [f32; 3]) -> [u8; 4] {
        let yv = self.y[usize::from(y)];
        let [er, eg, eb] = plan.encode_rgb([yv + r, yv + g, yv + b]);
        [er, eg, eb, 255]
    }
}

/// Reusable NV12 -> upright (`Orient::UP`) sRGB RGBA8 row-strip decoder that builds
/// `TransferPlan` and `Nv12Luts` once across repeated strips.
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(crate) struct Nv12RowDecoder {
    plan: TransferPlan,
    luts: Nv12Luts,
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
impl Nv12RowDecoder {
    pub(crate) fn new(color: crate::native_surface::ColorInfo, limited: bool) -> Self {
        let (kr, kb) = matrix_kr_kb(color.matrix);
        Self { plan: TransferPlan::new(color.transfer, color.gamut), luts: Nv12Luts::new(kr, kb, limited) }
    }

    /// Decodes `rows` strided NV12 rows into `out` (reusing its capacity) as opaque sRGB RGBA8.
    /// Row `r` pairs with chroma row `r / 2`, so multi-row strips must start on an even source
    /// row; single-row strips (`rows == 1`) may start on any row with its matching chroma row.
    pub(crate) fn decode_strided_rows_up(
        &self, luma: &[u8], luma_stride: usize, chroma: &[u8], chroma_stride: usize,
        width: usize, rows: usize, out: &mut Vec<u8>,
    ) -> Result<(), String> {
        out.clear();
        if width == 0 || rows == 0 {
            return Ok(());
        }
        let uv_row = width.div_ceil(2).checked_mul(2).ok_or("NV12 chroma row size overflow")?;
        let y_need = (rows - 1).checked_mul(luma_stride).and_then(|o| o.checked_add(width))
            .ok_or("NV12 luma buffer size overflow")?;
        let uv_need = (rows.div_ceil(2) - 1).checked_mul(chroma_stride).and_then(|o| o.checked_add(uv_row))
            .ok_or("NV12 chroma buffer size overflow")?;
        if luma_stride < width || chroma_stride < uv_row || luma.len() < y_need || chroma.len() < uv_need {
            return Err("decoded NV12 buffer is truncated".into());
        }
        let out_len = width.checked_mul(rows).and_then(|px| px.checked_mul(4))
            .ok_or("decoded RGBA frame dimensions overflow")?;
        out.try_reserve_exact(out_len).map_err(|_| "decoded RGBA frame allocation failed")?;
        let mut batch = PixelBatch::new();
        for r in 0..rows {
            let (y_off, uv_off) = (r * luma_stride, (r / 2) * chroma_stride);
            let chroma_pairs = chroma[uv_off..uv_off + uv_row].as_chunks::<2>().0;
            for (y_pair, &[cb_u8, cr_u8]) in luma[y_off..y_off + width].chunks(2).zip(chroma_pairs) {
                let offsets = self.luts.decode_chroma(cb_u8, cr_u8);
                for &y_u8 in y_pair {
                    batch.push(out, self.luts.encode_ycbcr(self.plan, y_u8, offsets));
                }
            }
        }
        batch.flush(out);
        Ok(())
    }
}

fn alloc_rgba_out(uw: usize, uh: usize) -> Result<Vec<u8>, String> {
    let len = uw
        .checked_mul(uh)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "decoded RGBA frame dimensions overflow".to_string())?;
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| "decoded RGBA frame allocation failed".to_string())?;
    Ok(out)
}

fn alloc_tile_band(uw: usize, uh: usize) -> Result<Vec<[u8; 4]>, String> {
    let len = TILE_SIDE
        .min(uh)
        .checked_mul(uw)
        .ok_or_else(|| "decoded RGBA frame dimensions overflow".to_string())?;
    let mut band = Vec::new();
    band.try_reserve_exact(len)
        .map_err(|_| "decoded RGBA frame allocation failed".to_string())?;
    band.resize(len, [0; 4]);
    Ok(band)
}

/// Emits all pixels for a validated non-identity `orient` sequentially into unzeroed `out`.
///
/// Non-swapping flips/180° turns stream directly through a 256-byte stack batch with zero
/// scratch heap buffer. Axis-swapping turns (`ROTATE_90_CW`, `ROTATE_270_CW`, `TRANSPOSE`,
/// `TRANSVERSE`) transpose into a reusable `32×32` (4.00 KiB) stack tile in source-row-major
/// order and copy rows into a single `min(32, uh) × uw` output band before appending each band.
#[inline]
fn write_oriented(
    out: &mut Vec<u8>,
    orient: Orient,
    bw: usize,
    bh: usize,
    mut sample: impl FnMut(usize, usize) -> [u8; 4],
) -> Result<(), String> {
    if !orient.swaps() {
        let flip_x = orient.0[0] == -1;
        let flip_y = orient.0[3] == -1;
        let mut batch = PixelBatch::new();
        for y in 0..bh {
            let sy = if flip_y { bh - 1 - y } else { y };
            for x in 0..bw {
                let sx = if flip_x { bw - 1 - x } else { x };
                batch.push(out, sample(sx, sy));
            }
        }
        batch.flush(out);
        return Ok(());
    }
    let (uw, uh) = (bh, bw);
    let flip_sx = orient.0[1] == -1;
    let flip_sy = orient.0[2] == -1;
    let mut band = alloc_tile_band(uw, uh)?;
    let mut tile = [[[0u8; 4]; TILE_SIDE]; TILE_SIDE];
    for by in (0..uh).step_by(TILE_SIDE) {
        let rows = (uh - by).min(TILE_SIDE);
        for bx in (0..uw).step_by(TILE_SIDE) {
            let cols = (uw - bx).min(TILE_SIDE);
            // Output `x` selects `sy` and output `y` selects `sx`, so walking `lx` outer and `ly`
            // inner streams contiguous source pixels into the L1-resident tile.
            for lx in 0..cols {
                let sy = if flip_sy { bh - 1 - (bx + lx) } else { bx + lx };
                for (ly, tile_row) in tile[..rows].iter_mut().enumerate() {
                    let sx = if flip_sx { bw - 1 - (by + ly) } else { by + ly };
                    tile_row[lx] = sample(sx, sy);
                }
            }
            for (ly, tile_row) in tile[..rows].iter().enumerate() {
                band[ly * uw + bx..ly * uw + bx + cols].copy_from_slice(&tile_row[..cols]);
            }
        }
        out.extend_from_slice(band[..rows * uw].as_flattened());
    }
    Ok(())
}

/// Converts `frame` (NV12/P010 limited/full, BGRA, or Rgba16Float) into upright opaque sRGB RGBA8,
/// applying `orient` (quarter-turns and flips) in one pass.
pub(crate) fn byte_frame_to_rgba(frame: &ByteFrame, orient: Orient) -> Result<(u32, u32, Vec<u8>), String> {
    validate_orient(orient)?;
    if frame.width == 0 || frame.height == 0 {
        return Err("decoded an empty frame".into());
    }
    let bw = frame.width as usize;
    let bh = frame.height as usize;
    let [uw_u32, uh_u32] = orient.upright([frame.width, frame.height]);
    let (uw, uh) = (uw_u32 as usize, uh_u32 as usize);
    let transfer = frame.color.transfer;
    let gamut = frame.color.gamut;
    let plan = TransferPlan::new(transfer, gamut);

    match frame.format {
        Format::Nv12Video | Format::Nv12Full => {
            let chroma_w = bw.div_ceil(2);
            let chroma_h = bh.div_ceil(2);
            let chroma_stride = chroma_w.saturating_mul(2);
            let (Some(luma), Some(chroma)) = (
                frame.planes[0].get(..bw.saturating_mul(bh)),
                frame.planes[1].get(..chroma_stride.saturating_mul(chroma_h)),
            ) else {
                return Err("decoded NV12 buffer is truncated".into());
            };
            let limited = frame.format == Format::Nv12Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let luts = Nv12Luts::new(kr, kb, limited);
            let chroma_pairs = chroma.as_chunks::<2>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                let mut batch = PixelBatch::new();
                for (y, luma_row) in luma.chunks_exact(bw).enumerate() {
                    let chroma_row = &chroma_pairs[(y / 2) * chroma_w..(y / 2 + 1) * chroma_w];
                    for (y_pair, &[cb_u8, cr_u8]) in luma_row.chunks(2).zip(chroma_row) {
                        let offsets = luts.decode_chroma(cb_u8, cr_u8);
                        for &y_u8 in y_pair {
                            batch.push(&mut out, luts.encode_ycbcr(plan, y_u8, offsets));
                        }
                    }
                }
                batch.flush(&mut out);
            } else {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| {
                    let [cb_u8, cr_u8] = chroma_pairs[(sy / 2) * chroma_w + (sx / 2)];
                    luts.encode_ycbcr(plan, luma[sy * bw + sx], luts.decode_chroma(cb_u8, cr_u8))
                })?;
            }
            debug_assert_eq!(out.len(), uw * uh * 4);
            Ok((uw_u32, uh_u32, out))
        }
        Format::P010Video | Format::P010Full => {
            let luma_stride = bw.saturating_mul(2);
            let chroma_w = bw.div_ceil(2);
            let chroma_h = bh.div_ceil(2);
            let chroma_stride = chroma_w.saturating_mul(4);
            let (Some(luma), Some(chroma)) = (
                frame.planes[0].get(..luma_stride.saturating_mul(bh)),
                frame.planes[1].get(..chroma_stride.saturating_mul(chroma_h)),
            ) else {
                return Err("decoded P010 buffer is truncated".into());
            };
            let limited = frame.format == Format::P010Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let kg = 1.0 - kr - kb;
            let r_cr = 2.0 * (1.0 - kr);
            let b_cb = 2.0 * (1.0 - kb);
            let g_cr = -kr * r_cr / kg;
            let g_cb = -kb * b_cb / kg;
            let decode_chroma = |cb_bytes: [u8; 2], cr_bytes: [u8; 2]| -> [f32; 3] {
                let cb_raw = u16::from_le_bytes(cb_bytes) as f32;
                let cr_raw = u16::from_le_bytes(cr_bytes) as f32;
                let (cb, cr) = if limited {
                    (
                        (cb_raw - 32_768.0) / 57_344.0,
                        (cr_raw - 32_768.0) / 57_344.0,
                    )
                } else {
                    (
                        (cb_raw - 32_768.0) / 65_472.0,
                        (cr_raw - 32_768.0) / 65_472.0,
                    )
                };
                [r_cr * cr, g_cb * cb + g_cr * cr, b_cb * cb]
            };
            let encode_ycbcr = |y_bytes: [u8; 2], [r_off, g_off, b_off]: [f32; 3]| -> [u8; 4] {
                let y_raw = u16::from_le_bytes(y_bytes) as f32;
                let yv = if limited {
                    (y_raw - 4096.0) / 56_064.0
                } else {
                    y_raw / 65_472.0
                };
                let [er, eg, eb] = plan.encode_rgb([yv + r_off, yv + g_off, yv + b_off]);
                [er, eg, eb, 255]
            };

            let luma_words = luma.as_chunks::<2>().0;
            let chroma_quads = chroma.as_chunks::<4>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                let mut batch = PixelBatch::new();
                for (y, luma_row) in luma_words.chunks_exact(bw).enumerate() {
                    let chroma_row = &chroma_quads[(y / 2) * chroma_w..(y / 2 + 1) * chroma_w];
                    for (y_pair, &[cb0, cb1, cr0, cr1]) in luma_row.chunks(2).zip(chroma_row) {
                        let offsets = decode_chroma([cb0, cb1], [cr0, cr1]);
                        for &y_bytes in y_pair {
                            batch.push(&mut out, encode_ycbcr(y_bytes, offsets));
                        }
                    }
                }
                batch.flush(&mut out);
            } else {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| {
                    let [cb0, cb1, cr0, cr1] = chroma_quads[(sy / 2) * chroma_w + (sx / 2)];
                    encode_ycbcr(luma_words[sy * bw + sx], decode_chroma([cb0, cb1], [cr0, cr1]))
                })?;
            }
            debug_assert_eq!(out.len(), uw * uh * 4);
            Ok((uw_u32, uh_u32, out))
        }
        Format::Bgra | Format::Bgrx | Format::Rgbx => {
            let Some(src) = frame.planes[0].get(..bw.saturating_mul(bh).saturating_mul(4)) else {
                return Err(match frame.format {
                    Format::Rgbx => "decoded RGBX buffer is truncated",
                    Format::Bgrx => "decoded BGRX buffer is truncated",
                    _ => "decoded BGRA buffer is truncated",
                }
                .into());
            };
            let is_bgr = !matches!(frame.format, Format::Rgbx);
            let unpack = |[c0, c1, c2, _]: [u8; 4]| if is_bgr { [c2, c1, c0] } else { [c0, c1, c2] };
            let src_px = src.as_chunks::<4>().0;
            let is_srgb = transfer == Transfer::Srgb && gamut == ColorGamut::Srgb;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP && is_srgb {
                let mut batch = PixelBatch::new();
                for &px in src_px {
                    let [r, g, b] = unpack(px);
                    batch.push(&mut out, [r, g, b, 255]);
                }
                batch.flush(&mut out);
            } else if orient == Orient::UP {
                let mut batch = PixelBatch::new();
                for &px in src_px {
                    let [r, g, b] = unpack(px);
                    let [er, eg, eb] = plan.encode_rgb([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]);
                    batch.push(&mut out, [er, eg, eb, 255]);
                }
                batch.flush(&mut out);
            } else if is_srgb {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| {
                    let [r, g, b] = unpack(src_px[sy * bw + sx]);
                    [r, g, b, 255]
                })?;
            } else {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| {
                    let [r, g, b] = unpack(src_px[sy * bw + sx]);
                    let [er, eg, eb] = plan.encode_rgb([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]);
                    [er, eg, eb, 255]
                })?;
            }
            debug_assert_eq!(out.len(), uw * uh * 4);
            Ok((uw_u32, uh_u32, out))
        }
        Format::AyuvVideo | Format::AyuvFull => {
            let Some(src) = frame.planes[0].get(..bw.saturating_mul(bh).saturating_mul(4)) else {
                return Err("decoded AYUV buffer is truncated".into());
            };
            let limited = frame.format == Format::AyuvVideo;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let luts = Nv12Luts::new(kr, kb, limited);
            let src_px = src.as_chunks::<4>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                let mut batch = PixelBatch::new();
                for &[cr_u8, cb_u8, y_u8, _] in src_px {
                    batch.push(&mut out, luts.encode_ycbcr(plan, y_u8, luts.decode_chroma(cb_u8, cr_u8)));
                }
                batch.flush(&mut out);
            } else {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| {
                    let [cr_u8, cb_u8, y_u8, _] = src_px[sy * bw + sx];
                    luts.encode_ycbcr(plan, y_u8, luts.decode_chroma(cb_u8, cr_u8))
                })?;
            }
            debug_assert_eq!(out.len(), uw * uh * 4);
            Ok((uw_u32, uh_u32, out))
        }
        Format::Y410Video | Format::Y410Full => {
            let Some(src) = frame.planes[0].get(..bw.saturating_mul(bh).saturating_mul(4)) else {
                return Err("decoded Y410 buffer is truncated".into());
            };
            let limited = frame.format == Format::Y410Video;
            let (kr, kb) = matrix_kr_kb(frame.color.matrix);
            let kg = 1.0 - kr - kb;
            let r_cr = 2.0 * (1.0 - kr);
            let b_cb = 2.0 * (1.0 - kb);
            let g_cr = -kr * r_cr / kg;
            let g_cb = -kb * b_cb / kg;
            let decode_px = |bytes: [u8; 4]| -> [u8; 4] {
                let word = u32::from_le_bytes(bytes);
                let cb_raw = (word & 0x3ff) as f32;
                let y_raw = ((word >> 10) & 0x3ff) as f32;
                let cr_raw = ((word >> 20) & 0x3ff) as f32;
                let (yv, cb, cr) = if limited {
                    ((y_raw - 64.0) / 876.0, (cb_raw - 512.0) / 896.0, (cr_raw - 512.0) / 896.0)
                } else {
                    (y_raw / 1023.0, (cb_raw - 512.0) / 1023.0, (cr_raw - 512.0) / 1023.0)
                };
                let [er, eg, eb] = plan.encode_rgb([yv + r_cr * cr, yv + g_cb * cb + g_cr * cr, yv + b_cb * cb]);
                [er, eg, eb, 255]
            };
            let src_px = src.as_chunks::<4>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                let mut batch = PixelBatch::new();
                for &px in src_px {
                    batch.push(&mut out, decode_px(px));
                }
                batch.flush(&mut out);
            } else {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| decode_px(src_px[sy * bw + sx]))?;
            }
            debug_assert_eq!(out.len(), uw * uh * 4);
            Ok((uw_u32, uh_u32, out))
        }
        Format::Rgba16Float => {
            let Some(src) = frame.planes[0].get(..bw.saturating_mul(bh).saturating_mul(8)) else {
                return Err("decoded Rgba16Float buffer is truncated".into());
            };
            let src_px = src.as_chunks::<8>().0;
            let mut out = alloc_rgba_out(uw, uh)?;
            if orient == Orient::UP {
                let mut batch = PixelBatch::new();
                for &[r0, r1, g0, g1, b0, b1, _, _] in src_px {
                    let r = f16_to_f32(u16::from_le_bytes([r0, r1]));
                    let g = f16_to_f32(u16::from_le_bytes([g0, g1]));
                    let b = f16_to_f32(u16::from_le_bytes([b0, b1]));
                    let [er, eg, eb] = plan.encode_rgb([r, g, b]);
                    batch.push(&mut out, [er, eg, eb, 255]);
                }
                batch.flush(&mut out);
            } else {
                write_oriented(&mut out, orient, bw, bh, |sx, sy| {
                    let [r0, r1, g0, g1, b0, b1, _, _] = src_px[sy * bw + sx];
                    let r = f16_to_f32(u16::from_le_bytes([r0, r1]));
                    let g = f16_to_f32(u16::from_le_bytes([g0, g1]));
                    let b = f16_to_f32(u16::from_le_bytes([b0, b1]));
                    let [er, eg, eb] = plan.encode_rgb([r, g, b]);
                    [er, eg, eb, 255]
                })?;
            }
            debug_assert_eq!(out.len(), uw * uh * 4);
            Ok((uw_u32, uh_u32, out))
        }
        other => Err(format!("unsupported decoded frame format {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_surface::{ColorInfo, Matrix, PQ_PEAK_NITS, pq_inv_eotf};

    #[test]
    fn upright_fast_paths_match_oriented_paths_across_formats_and_odd_sizes() {
        // Verify upright `Orient::UP` fast paths equal `FLIP_H` applied twice across all formats.
        let flip_h_rgba = |w: u32, h: u32, rgba: &[u8]| -> Vec<u8> {
            let (wu, hu) = (w as usize, h as usize);
            let mut out = vec![0u8; wu * hu * 4];
            for y in 0..hu {
                for x in 0..wu {
                    let s = (y * wu + (wu - 1 - x)) * 4;
                    let d = (y * wu + x) * 4;
                    out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
                }
            }
            out
        };

        // 1. Odd-sized NV12 (3x3) in BT.709 transfer.
        let nv12 = ByteFrame {
            width: 3,
            height: 3,
            format: Format::Nv12Video,
            color: ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Bt709,
                gamut: ColorGamut::Srgb,
            },
            planes: [
                vec![20, 80, 140, 50, 110, 190, 90, 160, 230],
                vec![90, 150, 110, 170, 130, 120, 140, 100],
            ],
        };
        let (_, _, up_nv12) = byte_frame_to_rgba(&nv12, Orient::UP).unwrap();
        let (_, _, fh_nv12) = byte_frame_to_rgba(&nv12, Orient::FLIP_H).unwrap();
        assert_eq!(up_nv12, flip_h_rgba(3, 3, &fh_nv12));

        // 2. Odd-sized P010 (3x3).
        let p010 = ByteFrame {
            width: 3,
            height: 3,
            format: Format::P010Video,
            color: ColorInfo::default(),
            planes: [
                (0..9u16)
                    .flat_map(|i| ((64 + i * 96) << 6).to_le_bytes())
                    .collect(),
                (0..8u16)
                    .flat_map(|i| ((400 + i * 40) << 6).to_le_bytes())
                    .collect(),
            ],
        };
        let (_, _, up_p010) = byte_frame_to_rgba(&p010, Orient::UP).unwrap();
        let (_, _, fh_p010) = byte_frame_to_rgba(&p010, Orient::FLIP_H).unwrap();
        assert_eq!(up_p010, flip_h_rgba(3, 3, &fh_p010));

        // 3. BGRA (sRGB fast swizzle + BT.709 transfer).
        for transfer in [Transfer::Srgb, Transfer::Bt709] {
            let bgra = ByteFrame {
                width: 3,
                height: 2,
                format: Format::Bgra,
                color: ColorInfo {
                    matrix: Matrix::Bt709,
                    transfer,
                    gamut: ColorGamut::Srgb,
                },
                planes: [(0..24u8).map(|i| i.wrapping_mul(37)).collect(), Vec::new()],
            };
            let (_, _, up) = byte_frame_to_rgba(&bgra, Orient::UP).unwrap();
            let (_, _, fh) = byte_frame_to_rgba(&bgra, Orient::FLIP_H).unwrap();
            assert_eq!(up, flip_h_rgba(3, 2, &fh));
        }

        // 4. Rgba16Float (3x2).
        let f16_frame = ByteFrame {
            width: 3,
            height: 2,
            format: Format::Rgba16Float,
            color: ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Linear,
                gamut: ColorGamut::Srgb,
            },
            planes: [
                (0..24u16)
                    .flat_map(|i| (0x3400u16 + i * 64).to_le_bytes())
                    .collect(),
                Vec::new(),
            ],
        };
        let (_, _, up_f16) = byte_frame_to_rgba(&f16_frame, Orient::UP).unwrap();
        let (_, _, fh_f16) = byte_frame_to_rgba(&f16_frame, Orient::FLIP_H).unwrap();
        assert_eq!(up_f16, flip_h_rgba(3, 2, &fh_f16));
    }

    #[test]
    fn rejects_invalid_orient_and_overflowing_rgba_dimensions() {
        let valid_frame = ByteFrame {
            width: 2,
            height: 2,
            format: Format::Nv12Video,
            color: ColorInfo::default(),
            planes: [vec![128; 4], vec![128; 2]],
        };
        for invalid in [Orient([0, 0, 0, 0]), Orient([1, 1, 0, 1]), Orient([2, 0, 0, 1])] {
            assert!(
                byte_frame_to_rgba(&valid_frame, invalid).is_err(),
                "expected invalid orient {invalid:?} to be rejected",
            );
        }

        assert!(matches!(alloc_rgba_out(2, 3), Ok(buf) if buf.is_empty() && buf.capacity() >= 24));
        assert!(alloc_rgba_out(usize::MAX / 2, 4).is_err());
        assert!(alloc_rgba_out(usize::MAX, 1).is_err());
        assert!(alloc_rgba_out(usize::MAX / 4 + 1, 1).is_err());
    }

    #[test]
    fn tone_map_bt2390_and_rgba16f_handle_inf_and_nan_without_black_inversion() {
        const POS_INF: u16 = 0x7c00;
        const NEG_INF: u16 = 0xfc00;
        const QNAN: u16 = 0x7e00;
        const ONE: u16 = 0x3c00;
        const ZERO: u16 = 0x0000;

        let pixels = [
            [POS_INF, POS_INF, POS_INF, ONE],
            [QNAN, QNAN, QNAN, ONE],
            [NEG_INF, NEG_INF, NEG_INF, ONE],
            [POS_INF, ZERO, QNAN, ONE],
        ];
        let payload: Vec<u8> = pixels
            .iter()
            .flatten()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let expected = [
            255, 255, 255, 255,
            0, 0, 0, 255,
            0, 0, 0, 255,
            255, 0, 0, 255,
        ];

        for (transfer, gamut) in [
            (Transfer::Linear, ColorGamut::Srgb),
            (Transfer::Linear, ColorGamut::DisplayP3),
            (Transfer::Linear, ColorGamut::Bt2020),
            (Transfer::Pq, ColorGamut::Bt2020),
            (Transfer::Hlg, ColorGamut::Bt2020),
            (Transfer::Srgb, ColorGamut::Srgb),
            (Transfer::Bt709, ColorGamut::Srgb),
        ] {
            let frame = ByteFrame {
                width: 4,
                height: 1,
                format: Format::Rgba16Float,
                color: ColorInfo { matrix: Matrix::Bt2020, transfer, gamut },
                planes: [payload.clone(), Vec::new()],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!(rgba, expected, "transfer={transfer:?} gamut={gamut:?}");
        }

        // Verify the oriented path also sanitizes decoded float16 channels.
        let p3_frame = ByteFrame {
            width: 4,
            height: 1,
            format: Format::Rgba16Float,
            color: ColorInfo {
                matrix: Matrix::Bt709,
                transfer: Transfer::Linear,
                gamut: ColorGamut::DisplayP3,
            },
            planes: [payload, Vec::new()],
        };
        let (_, _, flipped) = byte_frame_to_rgba(&p3_frame, Orient::FLIP_H).unwrap();
        assert_eq!(&flipped[0..4], &[255, 0, 0, 255]);
        assert_eq!(&flipped[12..16], &[255, 255, 255, 255]);

        // Direct `encode_rgb` and `encode_channel` handle non-finite `f32` values cleanly.
        let lut = &*BT709_TO_SRGB;
        assert_eq!(encode_rgb([f32::INFINITY; 3], Transfer::Linear, ColorGamut::DisplayP3, lut), [255, 255, 255]);
        assert_eq!(encode_rgb([f32::INFINITY; 3], Transfer::Linear, ColorGamut::Bt2020, lut), [255, 255, 255]);
        assert_eq!(encode_channel(f32::NAN, Transfer::Srgb, lut), 0);
        assert_eq!(encode_channel(f32::INFINITY, Transfer::Srgb, lut), 255);
    }

    #[test]
    fn pq_and_hlg_p010_thumbnails_tone_map_monotonically_to_sdr() {
        let pack = |words: &[u16]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let pq_color =
            ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
        let mut prev = 0u8;
        for nits in [0.0f32, 100.0, 203.0, 1000.0] {
            let code10 = (64.0 + pq_inv_eotf(nits / PQ_PEAK_NITS) * 876.0).round() as u16;
            let frame = ByteFrame {
                width: 2,
                height: 2,
                format: Format::P010Video,
                color: pq_color,
                planes: [pack(&[code10 << 6; 4]), pack(&[512 << 6, 512 << 6])],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!(rgba[3], 255);
            assert!(rgba[0] >= prev, "PQ thumbnail non-monotonic at {nits}: {} < {prev}", rgba[0]);
            if nits == 0.0 {
                assert_eq!(rgba[0], 0);
            } else if nits == 1000.0 {
                assert_eq!(rgba[0], 255);
            } else {
                assert!(
                    rgba[0] > prev && rgba[0] < 255,
                    "PQ {nits} nit clipped prematurely: {}",
                    rgba[0]
                );
            }
            prev = rgba[0];
        }

        let hlg_color = ColorInfo {
            matrix: Matrix::Bt2020,
            transfer: Transfer::Hlg,
            gamut: ColorGamut::Bt2020,
        };
        let mut prev_hlg = 0u8;
        for code10 in [64u16, 502, 721, 940] {
            let frame = ByteFrame {
                width: 2,
                height: 2,
                format: Format::P010Video,
                color: hlg_color,
                planes: [pack(&[code10 << 6; 4]), pack(&[512 << 6, 512 << 6])],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert!(
                rgba[0] >= prev_hlg,
                "HLG thumbnail non-monotonic at {code10}: {} < {prev_hlg}",
                rgba[0]
            );
            prev_hlg = rgba[0];
        }
        assert_eq!(prev_hlg, 255);
    }

    #[test]
    fn rgba16f_pos_inf_1x1_wide_gamut_converts_to_white() {
        let pos_inf = 0x7c00_u16;
        let one = 0x3c00_u16;
        let payload: Vec<u8> = [pos_inf, pos_inf, pos_inf, one]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        for gamut in [ColorGamut::DisplayP3, ColorGamut::Bt2020] {
            let frame = ByteFrame {
                width: 1,
                height: 1,
                format: Format::Rgba16Float,
                color: ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Linear, gamut },
                planes: [payload.clone(), Vec::new()],
            };
            let (_, _, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!(rgba, [255, 255, 255, 255], "gamut={gamut:?}");
        }
    }

    #[test]
    fn rgbx_and_bgrx_convert_to_opaque_rgba_ignoring_x_byte() {
        let rgbx = ByteFrame {
            width: 2,
            height: 1,
            format: Format::Rgbx,
            color: ColorInfo::default(),
            planes: [vec![255, 10, 20, 0x00, 30, 40, 250, 0x42], Vec::new()],
        };
        assert_eq!(
            byte_frame_to_rgba(&rgbx, Orient::UP).unwrap(),
            (2, 1, vec![255, 10, 20, 255, 30, 40, 250, 255])
        );

        let bgrx = ByteFrame {
            width: 2,
            height: 1,
            format: Format::Bgrx,
            color: ColorInfo::default(),
            planes: [vec![20, 10, 255, 0x00, 250, 40, 30, 0x42], Vec::new()],
        };
        assert_eq!(
            byte_frame_to_rgba(&bgrx, Orient::UP).unwrap(),
            (2, 1, vec![255, 10, 20, 255, 30, 40, 250, 255])
        );
    }

    #[test]
    fn transfer_luts_match_scalar_reference_within_one_lsb() {
        let ref_srgb_u8 = |v: f32| -> u8 {
            (clamp_unit(rune_core::color::srgb_encode(clamp_unit(v))) * 255.0).round() as u8
        };
        let srgb_lut = &*LINEAR_TO_SRGB_U8;
        for (input, want) in [
            (0.0, 0),
            (-0.5, 0),
            (f32::NEG_INFINITY, 0),
            (f32::NAN, 0),
            (1.0, 255),
            (4.0, 255),
            (f32::INFINITY, 255),
        ] {
            assert_eq!(linear_to_srgb_u8(input, srgb_lut), want, "input={input}");
        }
        for i in 0..=1000u32 {
            let x = (i as f32 / 1000.0) * SRGB_TOE_LIMIT;
            assert_eq!(linear_to_srgb_u8(x, srgb_lut), ref_srgb_u8(x), "toe x={x}");
        }
        let mut prev_enc = 0u8;
        for i in 0..=8192u32 {
            let x = i as f32 / 8192.0;
            let got = linear_to_srgb_u8(x, srgb_lut);
            let want = ref_srgb_u8(x);
            assert!(got.abs_diff(want) <= 1, "encode x={x}: got {got} != {want}");
            assert!(got >= prev_enc, "encode non-monotonic at x={x}: {got} < {prev_enc}");
            prev_enc = got;
        }

        let bt709_lut = &*BT709_TO_SRGB;
        for transfer in [Transfer::Srgb, Transfer::Bt709, Transfer::Linear, Transfer::Pq, Transfer::Hlg] {
            assert_eq!(encode_channel(0.0, transfer, bt709_lut), 0, "zero {transfer:?}");
            assert_eq!(encode_channel(1.0, transfer, bt709_lut), 255, "one {transfer:?}");
            assert_eq!(encode_channel(f32::NAN, transfer, bt709_lut), 0, "nan {transfer:?}");
            assert_eq!(encode_channel(f32::NEG_INFINITY, transfer, bt709_lut), 0, "-inf {transfer:?}");
            assert_eq!(encode_channel(f32::INFINITY, transfer, bt709_lut), 255, "+inf {transfer:?}");
            let mut prev_ch = 0u8;
            for code in 0..=1023u32 {
                let x = code as f32 / 1023.0;
                let got = encode_channel(x, transfer, bt709_lut);
                let want = match transfer {
                    Transfer::Srgb => (x * 255.0).round() as u8,
                    Transfer::Bt709 | Transfer::Linear => {
                        ref_srgb_u8(crate::native_surface::linear(x, transfer))
                    }
                    Transfer::Pq | Transfer::Hlg => ref_srgb_u8(
                        tone_map_bt2390(
                            [crate::native_surface::linear(x, transfer); 3],
                            DEFAULT_HDR_PEAK_NITS,
                            1.0,
                        )[0],
                    ),
                };
                assert!(got.abs_diff(want) <= 1, "channel {transfer:?} {code}: got {got} != {want}");
                assert!(got >= prev_ch, "channel {transfer:?} non-monotonic at {code}: {got} < {prev_ch}");
                prev_ch = got;
            }
            for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
                let plan = TransferPlan::new(transfer, gamut);
                assert_eq!(plan.encode_rgb([0.0; 3]), [0, 0, 0], "zero {transfer:?} {gamut:?}");
                assert_eq!(plan.encode_rgb([1.0; 3]), [255, 255, 255], "one {transfer:?} {gamut:?}");
                assert_eq!(plan.encode_rgb([f32::NAN; 3]), [0, 0, 0], "nan {transfer:?} {gamut:?}");
                assert_eq!(plan.encode_rgb([f32::INFINITY; 3]), [255, 255, 255], "+inf {transfer:?} {gamut:?}");
                let mut prev_rgb = [0u8; 3];
                for code in 0..=1023u32 {
                    let x = code as f32 / 1023.0;
                    let got = plan.encode_rgb([x; 3]);
                    let lin = match transfer {
                        Transfer::Hlg => hlg_to_linear_edr_rgb([x; 3], gamut),
                        _ => [crate::native_surface::linear(x, transfer); 3],
                    };
                    let mapped = if matches!(transfer, Transfer::Pq | Transfer::Hlg) {
                        tone_map_bt2390(lin, DEFAULT_HDR_PEAK_NITS, 1.0)
                    } else {
                        lin
                    };
                    let want = gamut_to_linear_srgb(mapped, gamut).map(ref_srgb_u8);
                    for c in 0..3 {
                        let (g, w, p) = (got[c], want[c], prev_rgb[c]);
                        assert!(g.abs_diff(w) <= 1, "rgb {transfer:?} {gamut:?} {code} ch {c}: got {g} != {w}");
                        assert!(g >= p, "rgb {transfer:?} {gamut:?} {code} ch {c}: {g} < {p}");
                    }
                    prev_rgb = got;
                }
            }
        }
        for gamut in [ColorGamut::DisplayP3, ColorGamut::Bt2020] {
            let ext = [-0.25f32, 0.25, 4.0];
            let got = encode_rgb(ext, Transfer::Linear, gamut, bt709_lut);
            let want = gamut_to_linear_srgb(ext, gamut).map(ref_srgb_u8);
            for c in 0..3 {
                let (g, w) = (got[c], want[c]);
                assert!(g.abs_diff(w) <= 1, "ext {gamut:?} ch {c}: got {g} != {w}");
            }
        }
    }

    #[test]
    fn ayuv_and_y410_cpu_decode_preserves_444_chroma_and_ignores_alpha() {
        let ref_srgb_u8 = |x: f32| {
            let v = x.clamp(0.0, 1.0);
            let e = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            (e.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb };
        let ayuv_cols = [(128u8, 80u8, 200u8), (128u8, 200u8, 80u8), (180u8, 128u8, 128u8)];
        let ayuv_plane: Vec<u8> = ayuv_cols.iter().flat_map(|&(y, u, v)| [v, u, y, 0]).collect();
        for format in [Format::AyuvVideo, Format::AyuvFull] {
            let frame = ByteFrame { width: 3, height: 1, format, color, planes: [ayuv_plane.clone(), Vec::new()] };
            let (w, h, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!((w, h), (3, 1));
            for (i, &(y, u, v)) in ayuv_cols.iter().enumerate() {
                let want = crate::native_surface::nv12_reference(y, u, v, format, color).map(ref_srgb_u8);
                let got = &rgba[i * 4..i * 4 + 4];
                assert_eq!(got[3], 255);
                for c in 0..3 {
                    assert!(got[c].abs_diff(want[c]) <= 1, "{format:?} px {i} ch {c}: {got:?} vs {want:?}");
                }
            }
            let (rw, rh, rot) = byte_frame_to_rgba(&frame, Orient([-1, 0, 0, 1])).unwrap();
            assert_eq!((rw, rh), (3, 1));
            assert_eq!(&rot[0..4], &rgba[8..12]);
        }

        let y410_cols = [(512u16, 320u16, 800u16), (512u16, 800u16, 320u16), (720u16, 512u16, 512u16)];
        let y410_plane: Vec<u8> = y410_cols
            .iter()
            .flat_map(|&(y, u, v)| (u32::from(u) | (u32::from(y) << 10) | (u32::from(v) << 20)).to_le_bytes())
            .collect();
        for (format, ref_fmt) in [(Format::Y410Video, Format::P010Video), (Format::Y410Full, Format::P010Full)] {
            let frame = ByteFrame { width: 3, height: 1, format, color, planes: [y410_plane.clone(), Vec::new()] };
            let (w, h, rgba) = byte_frame_to_rgba(&frame, Orient::UP).unwrap();
            assert_eq!((w, h), (3, 1));
            for (i, &(y, u, v)) in y410_cols.iter().enumerate() {
                let want = crate::native_surface::p010_reference(y << 6, u << 6, v << 6, ref_fmt, color).map(ref_srgb_u8);
                let got = &rgba[i * 4..i * 4 + 4];
                assert_eq!(got[3], 255);
                for c in 0..3 {
                    assert!(got[c].abs_diff(want[c]) <= 1, "{format:?} px {i} ch {c}: {got:?} vs {want:?}");
                }
            }
            let (rw, rh, rot) = byte_frame_to_rgba(&frame, Orient([-1, 0, 0, 1])).unwrap();
            assert_eq!((rw, rh), (3, 1));
            assert_eq!(&rot[0..4], &rgba[8..12]);
        }
    }
}
