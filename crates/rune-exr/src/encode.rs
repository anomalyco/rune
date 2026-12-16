//! Single-part scanline OpenEXR v2 encoding entrypoints.

use alloc::vec::Vec;

use rune_deflate::{DEFAULT_LEVEL, DeflateScratch};

use crate::compress::compress_chunk;
use crate::error::{ExrError, oom, try_alloc_cap};
use crate::types::{Box2i, Chromaticities, Compression, LineOrder, PixelType};
use crate::{EXR_MAGIC, EXR_VERSION};

/// Optional metadata and encoding settings for single-part scanline OpenEXR writers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EncodeOptions {
    /// Scanline compression mode (`None`, `Rle`, `Zips`, or `Zip`; defaults to [`Compression::Zip`]).
    pub compression: Compression,
    /// Zlib compression level (`0..=9`; defaults to `6`).
    pub zlib_level: u8,
    /// Physical storage order of scanline blocks (`IncreasingY` or `DecreasingY`).
    pub line_order: LineOrder,
    /// Inclusive top-left `(x_min, y_min)` origin of `dataWindow` (defaults to `[0, 0]`).
    pub data_window_origin: [i32; 2],
    /// Optional explicit `displayWindow` (defaults to matching `dataWindow`).
    pub display_window: Option<Box2i>,
    /// Pixel width-to-height ratio (must be finite and `> 0.0`; defaults to `1.0`).
    pub pixel_aspect_ratio: f32,
    /// Perspective projection center (must be finite; defaults to `[0.0, 0.0]`).
    pub screen_window_center: [f32; 2],
    /// Perspective projection width (must be finite and `>= 0.0`; defaults to `1.0`).
    pub screen_window_width: f32,
    /// Optional CIE primary chromaticities (`chromaticities` attribute).
    pub chromaticities: Option<Chromaticities>,
    /// Optional adopted neutral white point (`adoptedNeutral` attribute).
    pub adopted_neutral: Option<[f32; 2]>,
    /// Optional white luminance in candelas per square meter (`whiteLuminance` attribute).
    pub white_luminance: Option<f32>,
}

impl Default for EncodeOptions {
    #[inline]
    fn default() -> Self {
        Self {
            compression: Compression::Zip,
            zlib_level: DEFAULT_LEVEL,
            line_order: LineOrder::IncreasingY,
            data_window_origin: [0, 0],
            display_window: None,
            pixel_aspect_ratio: 1.0,
            screen_window_center: [0.0, 0.0],
            screen_window_width: 1.0,
            chromaticities: None,
            adopted_neutral: None,
            white_luminance: None,
        }
    }
}

/// Maps sorted OpenEXR wire channels to interleaved input sample indices.
#[derive(Clone, Copy)]
enum ChannelSpec {
    /// `A, B, G, R` from `[r, g, b, a]`.
    Rgba,
    /// `B, G, R` from `[r, g, b]`.
    Rgb,
    /// `Y` from `[y]`.
    Gray,
}

impl ChannelSpec {
    fn count(self) -> usize {
        match self {
            Self::Rgba => 4,
            Self::Rgb => 3,
            Self::Gray => 1,
        }
    }

    fn wire_order(self) -> &'static [(&'static str, usize)] {
        match self {
            Self::Rgba => &[("A", 3), ("B", 2), ("G", 1), ("R", 0)],
            Self::Rgb => &[("B", 2), ("G", 1), ("R", 0)],
            Self::Gray => &[("Y", 0)],
        }
    }
}

fn push_attr(out: &mut Vec<u8>, name: &str, kind: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(kind.as_bytes());
    out.push(0);
    out.extend_from_slice(&(value.len() as i32).to_le_bytes());
    out.extend_from_slice(value);
}

fn push_box2i(out: &mut Vec<u8>, name: &str, bx: Box2i) {
    let mut val = [0u8; 16];
    val[0..4].copy_from_slice(&bx.x_min.to_le_bytes());
    val[4..8].copy_from_slice(&bx.y_min.to_le_bytes());
    val[8..12].copy_from_slice(&bx.x_max.to_le_bytes());
    val[12..16].copy_from_slice(&bx.y_max.to_le_bytes());
    push_attr(out, name, "box2i", &val);
}

fn push_v2f(out: &mut Vec<u8>, name: &str, v: [f32; 2]) {
    let mut val = [0u8; 8];
    val[0..4].copy_from_slice(&v[0].to_le_bytes());
    val[4..8].copy_from_slice(&v[1].to_le_bytes());
    push_attr(out, name, "v2f", &val);
}

fn push_chromaticities(out: &mut Vec<u8>, c: Chromaticities) {
    let mut val = [0u8; 32];
    let fields = [
        c.red_x, c.red_y, c.green_x, c.green_y, c.blue_x, c.blue_y, c.white_x, c.white_y,
    ];
    for (i, f) in fields.iter().enumerate() {
        val[i * 4..i * 4 + 4].copy_from_slice(&f.to_le_bytes());
    }
    push_attr(out, "chromaticities", "chromaticities", &val);
}

fn validate_options(
    width: u32,
    height: u32,
    options: &EncodeOptions,
) -> Result<(Box2i, Box2i), ExrError> {
    if !matches!(
        options.compression,
        Compression::None | Compression::Rle | Compression::Zips | Compression::Zip
    ) {
        return Err(ExrError::UnsupportedCompression(options.compression.to_byte()));
    }
    if options.line_order == LineOrder::RandomY {
        return Err(ExrError::InvalidEncodeOptions);
    }
    if !options.pixel_aspect_ratio.is_finite() || options.pixel_aspect_ratio <= 0.0 {
        return Err(ExrError::InvalidEncodeOptions);
    }
    if !options.screen_window_center[0].is_finite() || !options.screen_window_center[1].is_finite() {
        return Err(ExrError::InvalidEncodeOptions);
    }
    if !options.screen_window_width.is_finite() || options.screen_window_width < 0.0 {
        return Err(ExrError::InvalidEncodeOptions);
    }
    if let Some(chr) = options.chromaticities {
        if !chr.is_finite() {
            return Err(ExrError::InvalidEncodeOptions);
        }
    }
    if let Some(an) = options.adopted_neutral {
        if !an[0].is_finite() || !an[1].is_finite() {
            return Err(ExrError::InvalidEncodeOptions);
        }
    }
    if let Some(wl) = options.white_luminance {
        if !wl.is_finite() {
            return Err(ExrError::InvalidEncodeOptions);
        }
    }
    let data_window = Box2i::from_origin_and_size(
        options.data_window_origin[0],
        options.data_window_origin[1],
        width,
        height,
    )?;
    let display_window = match options.display_window {
        Some(dw) => {
            let _ = dw.dimensions()?;
            dw
        }
        None => data_window,
    };
    Ok((data_window, display_window))
}

fn encode_scanline_exr(
    width: u32,
    height: u32,
    sample_count: usize,
    spec: ChannelSpec,
    pixel_type: PixelType,
    options: &EncodeOptions,
    mut pack_row: impl FnMut(usize, &mut Vec<u8>),
) -> Result<Vec<u8>, ExrError> {
    let (data_window, display_window) = validate_options(width, height, options)?;
    let w = width as usize;
    let h = height as usize;
    let expected = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(spec.count()))
        .ok_or(ExrError::InvalidDimensions)?;
    if sample_count != expected {
        return Err(ExrError::InvalidBufferLength { expected, actual: sample_count });
    }

    let row_bytes = w
        .checked_mul(spec.count())
        .and_then(|n| n.checked_mul(pixel_type.byte_size()))
        .ok_or(ExrError::InvalidDimensions)?;
    let lines_per_block = options.compression.scanlines_per_block();
    let max_chunk_bytes = row_bytes
        .checked_mul(lines_per_block.min(h))
        .ok_or(ExrError::InvalidDimensions)?;
    if max_chunk_bytes > i32::MAX as usize {
        return Err(ExrError::InvalidDimensions);
    }

    let num_chunks = h.div_ceil(lines_per_block);
    let table_bytes = num_chunks.checked_mul(8).ok_or(ExrError::InvalidDimensions)?;

    let init_cap = 512usize.checked_add(table_bytes).ok_or(ExrError::InvalidDimensions)?;
    let mut out = Vec::new();
    out.try_reserve(init_cap).map_err(|_| oom())?;
    out.extend_from_slice(&EXR_MAGIC);
    out.extend_from_slice(&u32::from(EXR_VERSION).to_le_bytes());

    // Emit attributes in ascending alphabetical order.
    if let Some(an) = options.adopted_neutral {
        push_v2f(&mut out, "adoptedNeutral", an);
    }
    let mut chlist = Vec::with_capacity(spec.count() * 18 + 1);
    for &(name, _) in spec.wire_order() {
        chlist.extend_from_slice(name.as_bytes());
        chlist.push(0);
        chlist.extend_from_slice(&(pixel_type as i32).to_le_bytes());
        chlist.extend_from_slice(&[0u8; 4]); // p_linear = 0, reserved = 0
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.extend_from_slice(&1i32.to_le_bytes());
    }
    chlist.push(0);
    push_attr(&mut out, "channels", "chlist", &chlist);
    if let Some(chr) = options.chromaticities {
        push_chromaticities(&mut out, chr);
    }
    push_attr(&mut out, "compression", "compression", &[options.compression.to_byte()]);
    push_box2i(&mut out, "dataWindow", data_window);
    push_box2i(&mut out, "displayWindow", display_window);
    push_attr(&mut out, "lineOrder", "lineOrder", &[options.line_order.to_byte()]);
    push_attr(&mut out, "pixelAspectRatio", "float", &options.pixel_aspect_ratio.to_le_bytes());
    push_v2f(&mut out, "screenWindowCenter", options.screen_window_center);
    push_attr(&mut out, "screenWindowWidth", "float", &options.screen_window_width.to_le_bytes());
    if let Some(wl) = options.white_luminance {
        push_attr(&mut out, "whiteLuminance", "float", &wl.to_le_bytes());
    }
    out.push(0); // End of header.

    let table_pos = out.len();
    out.resize(table_pos + table_bytes, 0);

    let max_cap = isize::MAX as usize;
    let mut raw: Vec<u8> = try_alloc_cap(max_chunk_bytes, max_cap)?;
    let mut tmp: Vec<u8> = Vec::new();
    let mut compressed: Vec<u8> = Vec::new();
    if options.compression != Compression::None {
        tmp = try_alloc_cap(max_chunk_bytes, max_cap)?;
        compressed = try_alloc_cap(max_chunk_bytes, max_cap)?;
    }
    let mut deflate = DeflateScratch::new();

    for step in 0..num_chunks {
        let chunk_idx = match options.line_order {
            LineOrder::IncreasingY => step,
            LineOrder::DecreasingY => num_chunks - 1 - step,
            LineOrder::RandomY => return Err(ExrError::InvalidEncodeOptions),
        };
        let first_row = chunk_idx * lines_per_block;
        let lines_in_chunk = lines_per_block.min(h - first_row);
        raw.clear();
        for rel_y in 0..lines_in_chunk {
            pack_row(first_row + rel_y, &mut raw);
        }

        let used_compressed = compress_chunk(
            options.compression,
            options.zlib_level,
            &raw,
            &mut tmp,
            &mut compressed,
            &mut deflate,
        )?;
        let payload: &[u8] = if used_compressed { &compressed } else { &raw };
        let chunk_offset = out.len() as u64;
        let entry_pos = table_pos + chunk_idx * 8;
        out[entry_pos..entry_pos + 8].copy_from_slice(&chunk_offset.to_le_bytes());

        let chunk_y = (i64::from(data_window.y_min) + (first_row as i64)) as i32;
        let need = 8usize.checked_add(payload.len()).ok_or(ExrError::InvalidDimensions)?;
        out.try_reserve(need).map_err(|_| oom())?;
        out.extend_from_slice(&chunk_y.to_le_bytes());
        out.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        out.extend_from_slice(payload);
    }

    Ok(out)
}

fn encode_f32(
    width: u32,
    height: u32,
    samples: &[f32],
    spec: ChannelSpec,
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    let w = width as usize;
    let stride = spec.count();
    let order = spec.wire_order();
    encode_scanline_exr(width, height, samples.len(), spec, PixelType::Float, options, |y, raw| {
        let row = &samples[y * w * stride..(y + 1) * w * stride];
        for &(_, ch_idx) in order {
            for px in row.chunks_exact(stride) {
                raw.extend_from_slice(&px[ch_idx].to_le_bytes());
            }
        }
    })
}

fn encode_f16(
    width: u32,
    height: u32,
    samples: &[u16],
    spec: ChannelSpec,
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    let w = width as usize;
    let stride = spec.count();
    let order = spec.wire_order();
    encode_scanline_exr(width, height, samples.len(), spec, PixelType::Half, options, |y, raw| {
        let row = &samples[y * w * stride..(y + 1) * w * stride];
        for &(_, ch_idx) in order {
            for px in row.chunks_exact(stride) {
                raw.extend_from_slice(&px[ch_idx].to_le_bytes());
            }
        }
    })
}

/// Encodes interleaved linear `f32` RGBA samples into a single-part scanline OpenEXR v2 file.
pub fn encode_rgba_f32(
    width: u32,
    height: u32,
    rgba: &[f32],
    compression: Compression,
) -> Result<Vec<u8>, ExrError> {
    let opts = EncodeOptions { compression, ..EncodeOptions::default() };
    encode_f32(width, height, rgba, ChannelSpec::Rgba, &opts)
}

/// Encodes interleaved linear `f32` RGBA samples with explicit [`EncodeOptions`].
pub fn encode_rgba_f32_with_options(
    width: u32,
    height: u32,
    rgba: &[f32],
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    encode_f32(width, height, rgba, ChannelSpec::Rgba, options)
}

/// Encodes interleaved IEEE 754 binary16 (`u16`) RGBA samples into a single-part scanline OpenEXR
/// v2 file.
pub fn encode_rgba_f16(
    width: u32,
    height: u32,
    rgba: &[u16],
    compression: Compression,
) -> Result<Vec<u8>, ExrError> {
    let opts = EncodeOptions { compression, ..EncodeOptions::default() };
    encode_f16(width, height, rgba, ChannelSpec::Rgba, &opts)
}

/// Encodes interleaved IEEE 754 binary16 (`u16`) RGBA samples with explicit [`EncodeOptions`].
pub fn encode_rgba_f16_with_options(
    width: u32,
    height: u32,
    rgba: &[u16],
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    encode_f16(width, height, rgba, ChannelSpec::Rgba, options)
}

/// Encodes interleaved linear `f32` RGB samples (no alpha channel) with explicit [`EncodeOptions`].
pub fn encode_rgb_f32_with_options(
    width: u32,
    height: u32,
    rgb: &[f32],
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    encode_f32(width, height, rgb, ChannelSpec::Rgb, options)
}

/// Encodes interleaved IEEE 754 binary16 (`u16`) RGB samples (no alpha channel) with explicit
/// [`EncodeOptions`].
pub fn encode_rgb_f16_with_options(
    width: u32,
    height: u32,
    rgb: &[u16],
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    encode_f16(width, height, rgb, ChannelSpec::Rgb, options)
}

/// Encodes linear `f32` grayscale (`Y`) samples with explicit [`EncodeOptions`].
pub fn encode_gray_f32_with_options(
    width: u32,
    height: u32,
    gray: &[f32],
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    encode_f32(width, height, gray, ChannelSpec::Gray, options)
}

/// Encodes IEEE 754 binary16 (`u16`) grayscale (`Y`) samples with explicit [`EncodeOptions`].
pub fn encode_gray_f16_with_options(
    width: u32,
    height: u32,
    gray: &[u16],
    options: &EncodeOptions,
) -> Result<Vec<u8>, ExrError> {
    encode_f16(width, height, gray, ChannelSpec::Gray, options)
}
