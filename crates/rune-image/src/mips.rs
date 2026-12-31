//! Linear-light mip chains, built whole on a cache worker or a slice at a time where the
//! same thread also draws frames (the browser's main thread), so it can stop between slices.
use super::{ColorGamut, Decoded, ImageError, Mip, MipChain};

mod area;
mod convert;
mod halve;
mod precise;
mod srgb;

pub use area::downsample_rgba;
pub(crate) use convert::{
    convert_straight_bt2020_to_srgb, convert_straight_p3_to_srgb, downsample_premul_to_srgb,
    straight_rgba_for_gamut, straight_rgba_native,
};
#[cfg(feature = "png")]
pub(crate) use convert::{convert_rgb_bt2020_to_srgb, convert_rgb_p3_to_srgb};
use area::{alloc_rgba_out, downsample_area_alive, downsample_rgba_alive};
#[allow(unused_imports)]
pub(crate) use area::{
    AxisWeights, accum_vert_opaque, accum_vert_rgba, emit_opaque_row, emit_rgba_row,
    horiz_opaque_rgb, horiz_opaque_rgba, horiz_rgba, validate_downsample_rgba,
};
use halve::downsample_mip_rows;
use srgb::SRGB;

/// Target physical pixel box and fit mode for scaled or resized image decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResizeTarget {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fit: crate::place::SurfaceFit,
    /// When `true` (`load_resized` / `file_resized`), preserve the oriented source dimensions on
    /// `Image::intrinsic_size`. When `false` (`load_scaled` / `file_scaled`), keep raster
    /// `intrinsic_size` equal to decoded mip 0 dimensions.
    pub(crate) preserve_intrinsic: bool,
}

impl ResizeTarget {
    #[inline]
    pub(crate) const fn max_square(max_px: u32) -> Self {
        Self {
            width: max_px,
            height: max_px,
            fit: crate::place::SurfaceFit::Fit,
            preserve_intrinsic: false,
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) const fn contain(width: u32, height: u32) -> Self {
        Self { width, height, fit: crate::place::SurfaceFit::Fit, preserve_intrinsic: false }
    }

    #[inline]
    pub(crate) const fn exact(width: u32, height: u32, fit: crate::place::SurfaceFit) -> Self {
        Self { width, height, fit, preserve_intrinsic: true }
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) const fn for_sensor_orientation(self, swaps_axes: bool) -> Self {
        if swaps_axes {
            Self { width: self.height, height: self.width, ..self }
        } else {
            self
        }
    }

    #[inline]
    pub(crate) fn dimensions(self, w: u32, h: u32) -> (u32, u32) {
        resized_dimensions(w, h, self.width, self.height, self.fit)
    }

    #[inline]
    pub(crate) const fn max_px(self) -> u32 {
        if self.width >= self.height { self.width } else { self.height }
    }
}

#[cfg(test)]
pub(super) fn mip_chain(width: u32, height: u32, bytes: &[u8]) -> Result<Decoded, ImageError> {
    mip_chain_with_options(width, height, bytes, None, ColorGamut::Srgb, true)
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    static SUB_MIP_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Returns and resets how many times `build_sub_mips` ran on the calling thread.
#[cfg(any(test, feature = "test-hooks"))]
pub fn take_sub_mip_builds_on_current_thread() -> u64 {
    SUB_MIP_BUILDS.with(|c| c.replace(0))
}

#[cfg(all(test, any(feature = "svg", all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))))]
pub(super) fn mip_chain_with_intrinsic(
    width: u32,
    height: u32,
    bytes: &[u8],
    intrinsic: Option<[f32; 2]>,
) -> Result<Decoded, ImageError> {
    mip_chain_with_options(width, height, bytes, intrinsic, ColorGamut::Srgb, true)
}

#[cfg(test)]
pub(crate) fn mip_chain_with_options(
    width: u32,
    height: u32,
    bytes: &[u8],
    intrinsic: Option<[f32; 2]>,
    gamut: ColorGamut,
    with_mips: bool,
) -> Result<Decoded, ImageError> {
    mip_chain_with_options_alive(width, height, bytes, intrinsic, gamut, with_mips, &|| true)
        .expect("always alive")
}

/// Like `mip_chain_with_options`, polling `alive` every 32–64 rows so cancelled decodes abort
/// mid-build without finishing mip generation.
pub(crate) fn mip_chain_with_options_alive(
    width: u32,
    height: u32,
    bytes: &[u8],
    intrinsic: Option<[f32; 2]>,
    gamut: ColorGamut,
    with_mips: bool,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    let (mip0, has_alpha) = match build_mip0_alive(width, height, bytes, alive)? {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let mips = finish_mips_from_straight(width, height, bytes, mip0, has_alpha, with_mips, alive)?;
    Some(Ok(Decoded { mips, blocks: None, motion: None, intrinsic, gamut, opaque: !has_alpha }))
}

/// Like [`mip_chain_with_options_alive`], taking ownership of decoded straight-alpha `bytes` to
/// premultiply mip 0 in place (zero full-frame `bytes.to_vec()` copy on 4K/8K decodes).
pub(crate) fn mip_chain_from_owned_alive(
    width: u32,
    height: u32,
    mut bytes: Vec<u8>,
    intrinsic: Option<[f32; 2]>,
    gamut: ColorGamut,
    with_mips: bool,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    if let Err(e) = validate_mip0_bytes(width, height, bytes.len()) { return Some(Err(e)); }
    let chunk_bytes = rgba_chunk_bytes(width);
    let (prebuilt_mip1, has_alpha) = if with_mips && (width > 1 || height > 1) {
        match find_non_opaque_chunk(&bytes, chunk_bytes, alive)? {
            None => (None, false),
            Some(alpha_offset) => {
                // Build mip 1 from straight-alpha bytes BEFORE premultiplying the tail in place.
                let mip1 = build_mip1_straight_alive(width, height, &bytes, alive)?;
                let has_alpha = premul_rgba_in_place(&mut bytes[alpha_offset..], chunk_bytes, alive)?;
                (Some(mip1), has_alpha)
            }
        }
    } else {
        (None, premul_rgba_in_place(&mut bytes, chunk_bytes, alive)?)
    };
    let mip0 = Mip { width, height, pixels: bytes.into_boxed_slice() };
    let mips = if !with_mips {
        MipChain::from_mip0_only(mip0)
    } else if let Some(mip1) = prebuilt_mip1 {
        MipChain::from_mip0_and_mip1(mip0, mip1)
    } else {
        MipChain::from_mip0(mip0)
    };
    Some(Ok(Decoded { mips, blocks: None, motion: None, intrinsic, gamut, opaque: !has_alpha }))
}

/// Builds a `Decoded` mip chain directly from a premultiplied [`rune_svg::Pixmap`] in place
/// (zero straight-alpha intermediate buffer and zero `to_vec()` copy).
#[cfg(feature = "svg")]
pub(crate) fn mip_chain_from_pixmap_alive(
    width: u32,
    height: u32,
    pm: rune_svg::Pixmap,
    intrinsic: Option<[f32; 2]>,
    with_mips: bool,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    if let Err(e) = validate_mip0_bytes(width, height, pm.data().len()) { return Some(Err(e)); }
    let (top, has_alpha) = pm.into_linear_premul();
    if !alive() { return None; }
    let mip0 = Mip { width, height, pixels: top.into_boxed_slice() };
    let mips = if !with_mips {
        MipChain::from_mip0_only(mip0)
    } else {
        MipChain::from_mip0(mip0)
    };
    Some(Ok(Decoded { mips, blocks: None, motion: None, intrinsic, gamut: ColorGamut::Srgb, opaque: !has_alpha }))
}

fn finish_mips_from_straight(
    width: u32, height: u32, bytes: &[u8], mip0: Mip, has_alpha: bool, with_mips: bool, alive: &dyn Fn() -> bool,
) -> Option<MipChain> {
    Some(if !with_mips {
        MipChain::from_mip0_only(mip0)
    } else if (width > 1 || height > 1) && has_alpha {
        MipChain::from_mip0_and_mip1(mip0, build_mip1_straight_alive(width, height, bytes, alive)?)
    } else {
        MipChain::from_mip0(mip0)
    })
}

/// Eagerly builds every mip level down to `1 × 1` into a flat `Vec<Mip>` (used by bounded
/// streaming animation workers that store `Arc<[Mip]>`).
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))),
    any(feature = "animated", test)
))]
pub(crate) fn mip_chain_eager(width: u32, height: u32, bytes: &[u8]) -> Result<Vec<Mip>, ImageError> {
    let (mip0, _) = build_mip0(width, height, bytes)?;
    if width == 1 && height == 1 {
        return Ok(vec![mip0]);
    }
    let mip1 = build_mip1_straight(width, height, bytes);
    let tail = build_sub_mips(&mip1);
    let mut out = Vec::with_capacity(2 + tail.len());
    out.push(mip0);
    out.push(mip1);
    out.extend(tail);
    Ok(out)
}

/// Number of mip levels from `w × h` down to `1 × 1` inclusive (0 when either side is 0).
#[inline]
pub(crate) fn mip_count_for(mut w: u32, mut h: u32) -> usize {
    if w == 0 || h == 0 {
        return 0;
    }
    let mut count = 1;
    while w > 1 || h > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        count += 1;
    }
    count
}

/// Dimensions of mip `level` for a base image of `w × h`.
#[inline]
pub(crate) fn mip_dimensions(mut w: u32, mut h: u32, level: usize) -> (u32, u32) {
    for _ in 0..level {
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    (w, h)
}

/// Chooses the smallest prefiltered mip level for a `w × h` base image whose dimensions still
/// cover both axes of `drawn` (in target device pixels, clamped to `[1, base_side]`; `NaN`
/// behaves as `1.0`). Returns `None` when either side is 0.
pub(crate) fn select_mip_level_for_size(mut w: u32, mut h: u32, drawn: [f32; 2]) -> Option<usize> {
    if w == 0 || h == 0 {
        return None;
    }
    let target_w = if drawn[0].is_nan() { 1.0 } else { drawn[0].clamp(1.0, w as f32) };
    let target_h = if drawn[1].is_nan() { 1.0 } else { drawn[1].clamp(1.0, h as f32) };
    let mut level = 0;
    while w > 1 || h > 1 {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        if (nw as f32) < target_w || (nh as f32) < target_h {
            break;
        }
        w = nw;
        h = nh;
        level += 1;
    }
    Some(level)
}

/// Exact CPU byte length of an RGBA8 mip chain from `w × h` down to `1 × 1`.
///
/// Returns `0` when either dimension is `0`, halving each side down to `1` per level with
/// saturating arithmetic (`4` bytes per pixel).
pub fn mip_chain_bytes(mut w: u32, mut h: u32) -> usize {
    if w == 0 || h == 0 {
        return 0;
    }
    let mut total = 0usize;
    loop {
        let level = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        total = total.saturating_add(level);
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    total
}

/// Target dimensions fitting `(w, h)` inside `max_px` square while preserving aspect ratio.
/// Never upscales and never rounds either side below 1.
pub fn scaled_dimensions(w: u32, h: u32, max_px: u32) -> (u32, u32) {
    let longest = w.max(h);
    if max_px == 0 || longest <= max_px {
        return (w, h);
    }
    if w >= h {
        let nh = ((f64::from(h) * f64::from(max_px)) / f64::from(w)).round().clamp(1.0, f64::from(max_px)) as u32;
        (max_px, nh)
    } else {
        let nw = ((f64::from(w) * f64::from(max_px)) / f64::from(h)).round().clamp(1.0, f64::from(max_px)) as u32;
        (nw, max_px)
    }
}

/// Target dimensions fitting `(w, h)` inside `(target_w, target_h)` according to `fit` while
/// never upscaling and never rounding either side below 1.
pub(crate) fn resized_dimensions(
    w: u32,
    h: u32,
    target_w: u32,
    target_h: u32,
    fit: crate::place::SurfaceFit,
) -> (u32, u32) {
    if w == 0 || h == 0 || target_w == 0 || target_h == 0 {
        return (w, h);
    }
    match fit {
        crate::place::SurfaceFit::Fit | crate::place::SurfaceFit::ScaleDown => {
            if w <= target_w && h <= target_h {
                return (w, h);
            }
            if u64::from(target_w) * u64::from(h) <= u64::from(target_h) * u64::from(w) {
                let nh = ((f64::from(h) * f64::from(target_w)) / f64::from(w))
                    .round()
                    .clamp(1.0, f64::from(target_h)) as u32;
                (target_w, nh)
            } else {
                let nw = ((f64::from(w) * f64::from(target_h)) / f64::from(h))
                    .round()
                    .clamp(1.0, f64::from(target_w)) as u32;
                (nw, target_h)
            }
        }
        crate::place::SurfaceFit::Fill => {
            if w <= target_w || h <= target_h {
                return (w, h);
            }
            if u64::from(target_w) * u64::from(h) >= u64::from(target_h) * u64::from(w) {
                let nh = ((f64::from(h) * f64::from(target_w)) / f64::from(w))
                    .round()
                    .clamp(f64::from(target_h), f64::from(h)) as u32;
                (target_w, nh)
            } else {
                let nw = ((f64::from(w) * f64::from(target_h)) / f64::from(h))
                    .round()
                    .clamp(f64::from(target_w), f64::from(w)) as u32;
                (nw, target_h)
            }
        }
        crate::place::SurfaceFit::Stretch => (w.min(target_w), h.min(target_h)),
    }
}

/// Validates straight-alpha RGBA8 `bytes` and resamples them in linear-premultiplied light to
/// `(nw, nh)`. Returns `bytes` unchanged when `(nw, nh) == (w, h)`.
#[cfg(test)]
pub(crate) fn downsample_rgba_to(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    nw: u32,
    nh: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    downsample_rgba_to_with_max_source(w, h, bytes, nw, nh, super::MAX_SIDE)
}

/// Like [`downsample_rgba_to`], allowing source sides up to `max_source_side` while keeping
/// output sides within [`super::MAX_SIDE`].
pub(super) fn downsample_rgba_to_with_max_source(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    nw: u32,
    nh: u32,
    max_source_side: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    downsample_rgba_to_with_max_source_alive(w, h, bytes, nw, nh, max_source_side, &|| true)
        .expect("always alive")
}

/// Like [`downsample_rgba_to_with_max_source`], returning `None` if `alive` becomes false
/// mid-resample.
pub(crate) fn downsample_rgba_to_with_max_source_alive(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    nw: u32,
    nh: u32,
    max_source_side: u32,
    alive: &dyn Fn() -> bool,
) -> Option<Result<(u32, u32, Vec<u8>), ImageError>> {
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || nw == 0 || nh == 0
        || w > max_source_side || h > max_source_side
        || nw > super::MAX_SIDE || nh > super::MAX_SIDE
        || expected != Some(bytes.len())
    {
        return Some(Err(ImageError("RGBA image dimensions or byte length are invalid".into())));
    }
    if (nw, nh) == (w, h) {
        return Some(Ok((w, h, bytes)));
    }
    downsample_rgba_alive(w, h, &bytes, nw, nh, alive).map(|res| res.map(|out| (nw, nh, out)))
}

/// Validates opaque sRGB RGB8 `bytes` and resamples them in linear light directly into opaque
/// sRGB RGBA8 (`a = 255`) at `(nw, nh)`, avoiding a full-size RGBA8 intermediate buffer.
#[cfg(test)]
#[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")))), allow(dead_code))]
pub(super) fn downsample_rgb_to_rgba(
    w: u32,
    h: u32,
    bytes: &[u8],
    nw: u32,
    nh: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    downsample_rgb_to_rgba_with_max_source_alive(w, h, bytes, nw, nh, super::MAX_SIDE, &|| true)
        .expect("always alive")
}

/// Like `downsample_rgb_to_rgba`, allowing source sides up to `max_source_side` while keeping
/// output sides within [`super::MAX_SIDE`] and returning `None` if `alive` becomes false.
#[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")))), allow(dead_code))]
pub(crate) fn downsample_rgb_to_rgba_with_max_source_alive(
    w: u32,
    h: u32,
    bytes: &[u8],
    nw: u32,
    nh: u32,
    max_source_side: u32,
    alive: &dyn Fn() -> bool,
) -> Option<Result<(u32, u32, Vec<u8>), ImageError>> {
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(3));
    if w == 0 || h == 0 || nw == 0 || nh == 0
        || w > max_source_side || h > max_source_side
        || nw > super::MAX_SIDE || nh > super::MAX_SIDE
        || expected != Some(bytes.len())
    {
        return Some(Err(ImageError("RGB image dimensions or byte length are invalid".into())));
    }
    if !alive() {
        return None;
    }
    if (nw, nh) == (w, h) {
        let mut out = match alloc_rgba_out(w, h) {
            Ok(out) => out,
            Err(e) => return Some(Err(e)),
        };
        let chunk_bytes = (w as usize).saturating_mul(64).max(1).saturating_mul(3);
        for (idx, src_chunk) in bytes.chunks(chunk_bytes).enumerate() {
            if idx > 0 && !alive() {
                return None;
            }
            let start = out.len();
            out.resize(start + (src_chunk.len() / 3) * 4, 0);
            let (src_quads, src_rem) = src_chunk.as_chunks::<12>();
            let (dst_quads, dst_rem) = out[start..].as_chunks_mut::<16>();
            for (s, d) in src_quads.iter().zip(dst_quads.iter_mut()) {
                *d = [
                    s[0], s[1], s[2], 255, s[3], s[4], s[5], 255,
                    s[6], s[7], s[8], 255, s[9], s[10], s[11], 255,
                ];
            }
            for (s, d) in src_rem.as_chunks::<3>().0.iter().zip(dst_rem.as_chunks_mut::<4>().0.iter_mut()) {
                *d = [s[0], s[1], s[2], 255];
            }
        }
        return Some(Ok((w, h, out)));
    }
    downsample_area_alive(w, h, bytes.as_chunks::<3>().0, nw, nh, alive).map(|res| res.map(|out| (nw, nh, out)))
}

/// Validates straight-alpha RGBA8 `bytes` and, when `max_px` is `Some` and smaller than the
/// longest side, downsamples them in linear-premultiplied light to fit `max_px`.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(super) fn maybe_downsample_rgba(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    max_px: Option<u32>,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    maybe_downsample_rgba_with_max_source(w, h, bytes, max_px, super::MAX_SIDE)
}

/// Like [`maybe_downsample_rgba`], allowing source sides up to `max_source_side`.
pub(super) fn maybe_downsample_rgba_with_max_source(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    max_px: Option<u32>,
    max_source_side: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (nw, nh) = match max_px {
        Some(max_px) => scaled_dimensions(w, h, max_px),
        None => (w, h),
    };
    downsample_rgba_to_with_max_source(w, h, bytes, nw, nh, max_source_side)
}

/// Builds mip level 0 (linear-premultiplied sRGB RGBA8) from straight-alpha `bytes`, returning
/// `(mip0, has_alpha)` where `has_alpha` is true if any pixel had `alpha < 255`.
#[cfg_attr(
    not(any(
        test,
        all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"),
        all(
            feature = "animated",
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))
        )
    )),
    allow(dead_code)
)]
pub(crate) fn build_mip0(width: u32, height: u32, bytes: &[u8]) -> Result<(Mip, bool), ImageError> {
    build_mip0_alive(width, height, bytes, &|| true).expect("always alive")
}

#[inline]
fn validate_mip0_bytes(width: u32, height: u32, len: usize) -> Result<(), ImageError> {
    if width == 0 || height == 0 || width > super::MAX_SIDE || height > super::MAX_SIDE
        || len != width as usize * height as usize * 4
    {
        return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
    }
    Ok(())
}

/// Little-endian mask covering both alpha lanes (`b[3]` and `b[7]`) of two adjacent RGBA8 pixels.
const ALPHA_PAIR_OPAQUE: u64 = 0xff00_0000_ff00_0000;

#[inline]
fn rgba_chunk_bytes(width: u32) -> usize {
    (width as usize).saturating_mul(64).max(1).saturating_mul(4)
}

#[inline]
fn is_opaque_swar(bytes: &[u8]) -> bool {
    let (quads, rem) = bytes.as_chunks::<16>();
    for c in quads {
        let w0 = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let w1 = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        if (w0 & w1 & ALPHA_PAIR_OPAQUE) != ALPHA_PAIR_OPAQUE {
            return false;
        }
    }
    rem.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
}

fn find_non_opaque_chunk(bytes: &[u8], chunk_bytes: usize, alive: &dyn Fn() -> bool) -> Option<Option<usize>> {
    for (idx, chunk) in bytes.chunks(chunk_bytes).enumerate() {
        if !alive() { return None; }
        if !is_opaque_swar(chunk) {
            return Some(Some(idx * chunk_bytes));
        }
    }
    Some(None)
}

#[inline]
fn premul_rgba_pixel(p: &mut [u8; 4], srgb: &srgb::Srgb) {
    let a = p[3];
    if a == 255 { return; }
    if a == 0 { *p = [0; 4]; return; }
    let a32 = u32::from(a);
    let dec = &srgb.decode_u16;
    for c in 0..3 {
        let lin = ((u32::from(dec[p[c] as usize]) * a32 + 127) / 255) as u16;
        p[c] = srgb.encode_u16(lin, a);
    }
}

fn premul_rgba_in_place(bytes: &mut [u8], chunk_bytes: usize, alive: &dyn Fn() -> bool) -> Option<bool> {
    if !alive() { return None; }
    let srgb = &*SRGB;
    let mut has_alpha = false;
    for (chunk_idx, chunk) in bytes.chunks_mut(chunk_bytes).enumerate() {
        if chunk_idx > 0 && !alive() { return None; }
        let (pairs, rem) = chunk.as_chunks_mut::<8>();
        for pair in pairs {
            let alpha = u64::from_le_bytes(*pair) & ALPHA_PAIR_OPAQUE;
            if alpha == ALPHA_PAIR_OPAQUE { continue; }
            has_alpha = true;
            if alpha == 0 { *pair = [0; 8]; continue; }
            for p in pair.as_chunks_mut::<4>().0 {
                premul_rgba_pixel(p, srgb);
            }
        }
        for p in rem.as_chunks_mut::<4>().0 {
            if p[3] != 255 {
                has_alpha = true;
                premul_rgba_pixel(p, srgb);
            }
        }
    }
    Some(has_alpha)
}

/// Premultiplies owned straight-alpha `top` into mip level 0 in place (zero copy).
pub(crate) fn build_mip0_owned_alive(
    width: u32,
    height: u32,
    mut top: Vec<u8>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<(Mip, bool), ImageError>> {
    if let Err(e) = validate_mip0_bytes(width, height, top.len()) { return Some(Err(e)); }
    let has_alpha = premul_rgba_in_place(&mut top, rgba_chunk_bytes(width), alive)?;
    Some(Ok((Mip { width, height, pixels: top.into_boxed_slice() }, has_alpha)))
}

fn build_mip0_alive(width: u32, height: u32, bytes: &[u8], alive: &dyn Fn() -> bool) -> Option<Result<(Mip, bool), ImageError>> {
    if let Err(e) = validate_mip0_bytes(width, height, bytes.len()) { return Some(Err(e)); }
    if !alive() { return None; }
    build_mip0_owned_alive(width, height, bytes.to_vec(), alive)
}

/// Builds mip 1 directly from straight-alpha `src` so translucent edges premultiply once.
#[cfg_attr(not(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))), any(feature = "animated", test))), allow(dead_code))]
fn build_mip1_straight(w: u32, h: u32, src: &[u8]) -> Mip {
    build_mip1_straight_alive(w, h, src, &|| true).expect("always alive")
}

fn build_mip1_straight_alive(w: u32, h: u32, src: &[u8], alive: &dyn Fn() -> bool) -> Option<Mip> {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    let srgb = &*SRGB;
    let mut y = 0u32;
    while y < nh {
        if !alive() {
            return None;
        }
        let end = (y + 32).min(nh);
        downsample_mip_rows(w, h, src, true, y..end, &mut out, srgb);
        y = end;
    }
    Some(Mip { width: nw, height: nh, pixels: out.into_boxed_slice() })
}

/// Lazily builds every remaining sub-mip strictly below `base` down to `1 × 1`.
pub(crate) fn build_sub_mips(base: &Mip) -> Box<[Mip]> {
    build_sub_mips_alive(base, &|| true).expect("always alive")
}

fn build_sub_mips_alive(base: &Mip, alive: &dyn Fn() -> bool) -> Option<Box<[Mip]>> {
    let count = mip_count_for(base.width, base.height).saturating_sub(1);
    if count == 0 {
        return Some(Box::new([]));
    }
    if !alive() {
        return None;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    SUB_MIP_BUILDS.with(|c| c.set(c.get().saturating_add(1)));
    let srgb = &*SRGB;
    let mut out: Vec<Mip> = Vec::with_capacity(count);
    let mut next = Vec::new();
    for _ in 0..count {
        if !alive() {
            return None;
        }
        let last = out.last().unwrap_or(base);
        let (w, h) = (last.width, last.height);
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        next.reserve_exact(nw as usize * nh as usize * 4);
        let mut y = 0u32;
        while y < nh {
            if y > 0 && !alive() {
                return None;
            }
            let end = (y + 32).min(nh);
            downsample_mip_rows(w, h, &last.pixels, false, y..end, &mut next, srgb);
            y = end;
        }
        out.push(Mip { width: nw, height: nh, pixels: std::mem::take(&mut next).into_boxed_slice() });
    }
    Some(out.into_boxed_slice())
}

/// A mip chain under construction: mip 0 at once, then the smaller levels a slice of rows at a time.
#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
pub(super) struct MipSteps<'a> {
    source: &'a [u8],
    mips: Vec<Mip>,
    next: Vec<u8>,
    row: u32,
    opaque: bool,
}

#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
impl<'a> MipSteps<'a> {
    pub(super) fn new(width: u32, height: u32, bytes: &'a [u8]) -> Result<Self, ImageError> {
        let (mip0, has_alpha) = build_mip0(width, height, bytes)?;
        Ok(MipSteps { source: bytes, mips: vec![mip0], next: Vec::new(), row: 0, opaque: !has_alpha })
    }

    pub(super) fn step(&mut self, mut budget: usize) -> bool {
        let srgb = &*SRGB;
        loop {
            let last = self.mips.last().expect("mip 0 is built first");
            let (w, h) = (last.width, last.height);
            if w == 1 && h == 1 { return true; }
            if budget == 0 { return false; }
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            if self.row == 0 { self.next.reserve_exact(nw as usize * nh as usize * 4); }
            let rows = (budget / nw as usize).clamp(1, (nh - self.row) as usize) as u32;
            let straight = self.mips.len() == 1;
            let src = if straight { self.source } else { &last.pixels };
            downsample_mip_rows(w, h, src, straight, self.row..self.row + rows, &mut self.next, srgb);
            self.row += rows;
            budget = budget.saturating_sub(rows as usize * nw as usize);
            if self.row == nh {
                self.mips.push(Mip { width: nw, height: nh, pixels: std::mem::take(&mut self.next).into_boxed_slice() });
                self.row = 0;
            }
        }
    }

    pub(super) fn finish(self) -> Decoded {
        Decoded { mips: MipChain::from_eager(self.mips), blocks: None, motion: None, intrinsic: None, gamut: ColorGamut::Srgb, opaque: self.opaque }
    }
}

/// Chooses the mip level and dimensions for a `w × h` base image drawn at `drawn` under
/// `filter`, stepping down until both sides fit `limit` (or reaching `1 × 1`), without
/// materializing sub-mip pixel buffers.
pub(crate) fn pick_mip_level_for_size(
    w: u32,
    h: u32,
    drawn: [f32; 2],
    filter: crate::place::ImageFilter,
    limit: u32,
) -> (usize, u32, u32) {
    let mut level = if filter == crate::place::ImageFilter::Linear {
        select_mip_level_for_size(w, h, drawn).unwrap_or(0)
    } else {
        0
    };
    let (mut mw, mut mh) = mip_dimensions(w, h, level);
    while mw.max(mh) > limit && (mw > 1 || mh > 1) {
        mw = (mw / 2).max(1);
        mh = (mh / 2).max(1);
        level += 1;
    }
    (level, mw, mh)
}

pub(super) fn byte(v: f32) -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 }

/// Borrows the precomputed sRGB-byte-to-linear-`f32` LUT (`[0.0, 1.0]`).
#[inline(always)]
pub(crate) fn srgb_decode_lut() -> &'static [f32; 256] {
    &SRGB.decode
}

/// Encodes a straight-alpha linear-light sample in `[0.0, 1.0]` to its nearest sRGB byte.
#[inline(always)]
pub(crate) fn srgb_encode_straight(v: f32) -> u8 {
    SRGB.encode(v, 255)
}

/// Borrows the precomputed sRGB transfer LUTs once for batched per-pixel encoding.
#[cfg(any(test, feature = "icc", all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))))]
#[inline(always)]
pub(crate) fn srgb_table() -> &'static srgb::Srgb {
    &SRGB
}

/// Encodes a linear-light sample in `[0.0, 1.0]` to its nearest sRGB byte using the precomputed
/// transfer LUT, clamping finite values and mapping non-finite (`NaN`/`±Inf`) samples to `0`.
#[cfg(any(test, feature = "icc"))]
#[inline]
pub(crate) fn srgb_encode_linear(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    srgb_table().encode_linear_clamped(v)
}

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn srgb_encode_u16(v: u16, a: u8) -> u8 { SRGB.encode_u16(v, a) }

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn srgb_decode_u16(b: u8) -> u16 { SRGB.decode_u16[b as usize] }

#[cfg(test)]
#[path = "mips_fast_tests.rs"]
mod fast_tests;
