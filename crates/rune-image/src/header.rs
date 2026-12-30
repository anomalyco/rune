//! Pre-decode image header validation for the web path, where the browser's `createImageBitmap`
//! otherwise decodes the full raster before Rune sees its dimensions. Compiles on every
//! platform so the same limits (`MAX_SIDE`, `MAX_ALLOC`) and format validators run everywhere and
//! are unit-tested natively.
//!
//! Product rule: on the web, Rune accepts and refuses the same raster formats as Google Chrome
//! (checked against Chrome 158): PNG (including APNG), JPEG, GIF, WebP (including animated
//! WebP), BMP, ICO/CUR, AVIF (stills and `avis` image sequences), and JPEG XL (bare codestream
//! and ISOBMFF container). SVG is handled separately before this check. The same Chrome list
//! applies in Safari and Firefox so an app accepts and refuses the same formats in every
//! browser instead of relying on browser-specific decoders such as TIFF, HEIC/HEIF or JPEG 2000.
use super::{ImageError, ImageLimits, RasterFormat};

pub(crate) mod av1;
pub(crate) mod bmff;
pub(crate) mod exr_probe;
pub(crate) mod heif_seq;
pub(crate) mod jxl_probe;
pub(crate) mod ktx2_probe;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod webm_probe;
/// Maximum file prefix (in bytes) scanned for AVIF sequence (`avis`) container metadata.
pub(super) const MAX_AVIS_SCAN_BYTES: usize = 256 * 1024;
/// Maximum number of frames accepted in a web AVIF sequence (`avis`).
pub(super) const MAX_AVIS_FRAMES: u32 = 3_600;
/// Maximum single-play duration (in seconds) accepted in a web AVIF sequence (`avis`).
pub(super) const MAX_AVIS_DURATION_SECS: u64 = 300;

// Image headers are untrusted, so every fixed-width read goes through a checked slice.
pub(crate) fn bytes_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> { bytes.get(at..at.checked_add(N)?)?.try_into().ok() }
pub(crate) fn be_u32(bytes: &[u8], at: usize) -> Option<u32> { Some(u32::from_be_bytes(bytes_at(bytes, at)?)) }
pub(crate) fn be_u64(bytes: &[u8], at: usize) -> Option<u64> { Some(u64::from_be_bytes(bytes_at(bytes, at)?)) }
fn le_u32(bytes: &[u8], at: usize) -> Option<u32> { Some(u32::from_le_bytes(bytes_at(bytes, at)?)) }

/// Checks the declared dimensions in `bytes` against [`MAX_SIDE`] and [`MAX_ALLOC`] before
/// handing encoded image bytes to the browser's decoder.
///
/// Web accepts what Chrome decodes (PNG, JPEG, GIF, WebP, BMP, ICO/CUR, AVIF stills and
/// sequences, and JPEG XL) in every browser, including Safari and Firefox, so format support is
/// uniform across browsers. Animated GIF, WebP, APNG and AVIF (`avis`) decode every frame via
/// WebCodecs `ImageDecoder` where available and fall back to their first frame via
/// `createImageBitmap` otherwise; animated JPEG XL shows its first frame on the web. Rejects
/// oversized, zero-sized, malformed and non-Chrome formats so no unvalidated raster reaches
/// `ImageDecoder` or `createImageBitmap`.
#[cfg(test)]
pub(super) fn check(bytes: &[u8]) -> Result<(), ImageError> {
    check_with_limits(bytes, ImageLimits::new())
}

#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(super) fn check_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(), ImageError> {
    probe_web_with_limits(bytes, limits)
        .unwrap_or_else(|| Err(unsupported_web_format()))
        .map(|_| ())
}

fn unsupported_web_format() -> ImageError {
    ImageError("unsupported image format (web accepts only formats Chrome decodes)".into())
}

/// Validates headers for the eight Chrome-supported web raster formats without referencing the
/// HEIF, OpenEXR, or KTX2 header probes so browser `wasm32` builds that only call
/// `check_with_limits` can dead-strip those probes under LTO.
fn probe_web_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Option<Result<(RasterFormat, (u32, u32)), ImageError>> {
    Some(if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        check_png(bytes, limits).map(|dims| (RasterFormat::Png, dims))
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        check_jpeg(bytes, limits).map(|dims| (RasterFormat::Jpeg, dims))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        check_gif(bytes, limits).map(|dims| (RasterFormat::Gif, dims))
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        check_webp(bytes, limits).map(|dims| (RasterFormat::Webp, dims))
    } else if bytes.starts_with(b"BM") {
        check_bmp(bytes, limits).map(|dims| (RasterFormat::Bmp, dims))
    } else if is_ico(bytes) {
        check_ico(bytes, limits).map(|dims| (RasterFormat::Ico, dims))
    } else if let Some(kind) = avif_kind(bytes) {
        match kind {
            AvifKind::Still => bmff::avif_dimensions_with_limits(bytes, limits),
            AvifKind::Sequence => check_avis(bytes, limits),
        }
        .map(|dims| (RasterFormat::Avif, dims))
    } else if jxl_probe::is_jxl(bytes) {
        jxl_probe::dimensions_with_limits(bytes, limits).map(|dims| (RasterFormat::Jxl, dims))
    } else {
        return None;
    })
}

/// Validates encoded raster image headers against `limits` and returns the detected container
/// format family and declared `(width, height)` without decoding pixel buffers.
pub(crate) fn probe_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(RasterFormat, (u32, u32)), ImageError> {
    if let Some(res) = probe_web_with_limits(bytes, limits) {
        res
    } else if bmff::is_heif(bytes) {
        heif_seq::dimensions_with_limits(bytes, limits).map(|dims| (RasterFormat::Heif, dims)).map_err(Into::into)
    } else if exr_probe::is_exr(bytes) {
        exr_probe::dimensions_with_limits(bytes, limits).map(|dims| (RasterFormat::Exr, dims))
    } else if ktx2_probe::is_ktx2(bytes) {
        ktx2_probe::probe_ktx2_dimensions(bytes, limits).map(|dims| (RasterFormat::Ktx2, dims))
    } else {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if webm_probe::is_webm(bytes) {
            return webm_probe::dimensions_with_limits(bytes, limits).map(|dims| (RasterFormat::Webm, dims)).map_err(Into::into);
        }
        Err(unsupported_web_format())
    }
}

/// Validates encoded raster image headers against `limits` and returns the declared `(width, height)`
/// without decoding pixel buffers.
#[cfg(any(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "svg", feature = "lottie"))]
pub(crate) fn probe_dimensions_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    probe_with_limits(bytes, limits).map(|(_, dims)| dims)
}

#[inline]
fn max_dims(a: (u32, u32), b: (u32, u32)) -> (u32, u32) {
    if u64::from(b.0) * u64::from(b.1) > u64::from(a.0) * u64::from(a.1) { b } else { a }
}

pub(crate) fn check_dimensions(w: u32, h: u32, limits: ImageLimits) -> Result<(), ImageError> {
    if w == 0 || h == 0 {
        return Err(dims_err_cold(w, h, "has zero dimension"));
    }
    if w > limits.max_side() || h > limits.max_side() {
        return Err(over_side_err_cold(w, h, limits.max_side()));
    }
    if !limits.fits(w, h, 4) {
        return Err(dims_err_cold(w, h, "exceeds maximum decoded size"));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn dims_err_cold(w: u32, h: u32, what: &str) -> ImageError {
    ImageError(format!("{w}×{h} {what}"))
}

#[cold]
#[inline(never)]
fn over_side_err_cold(w: u32, h: u32, max_side: u32) -> ImageError {
    ImageError(format!("{w}×{h} is over {max_side} pixels a side"))
}

#[cold]
#[inline(never)]
fn avis_frames_err_cold() -> ImageError {
    ImageError(format!("AVIF sequence exceeds {MAX_AVIS_FRAMES} frame limit"))
}

#[cold]
#[inline(never)]
fn avis_duration_err_cold() -> ImageError {
    ImageError(format!("AVIF sequence duration exceeds {MAX_AVIS_DURATION_SECS}s limit"))
}

fn check_png(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid PNG header".into());
    let head = bytes.get(..24).ok_or_else(invalid)?;
    let ihdr_len = be_u32(head, 8).ok_or_else(invalid)?;
    if ihdr_len != 13 || &head[12..16] != b"IHDR" {
        return Err(invalid());
    }
    let w = be_u32(head, 16).ok_or_else(invalid)?;
    let h = be_u32(head, 20).ok_or_else(invalid)?;
    check_dimensions(w, h, limits)?;
    Ok((w, h))
}

fn check_jpeg(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid JPEG header".into());
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xff { return Err(invalid()); }
        while i < bytes.len() && bytes[i] == 0xff { i += 1; }
        if i >= bytes.len() { return Err(invalid()); }
        let marker = bytes[i];
        i += 1;
        match marker {
            // Standalone markers with no length payload.
            0x01 | 0xd0..=0xd8 => continue,
            // Byte stuffing outside entropy data, EOI, or SOS before any SOF.
            0x00 | 0xd9 | 0xda => return Err(invalid()),
            // Start of Frame markers (excluding 0xC4 DHT, 0xC8 JPG, 0xCC DAC).
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                let seg = i.checked_add(7).and_then(|end| bytes.get(i..end)).ok_or_else(invalid)?;
                let len = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                if len < 8 { return Err(invalid()); }
                let h = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
                let w = u32::from(u16::from_be_bytes([seg[5], seg[6]]));
                check_dimensions(w, h, limits)?;
                return Ok((w, h));
            }
            // All other markers carry a 2-byte big-endian length (including the 2 length bytes).
            _ => {
                let len_bytes = i.checked_add(2).and_then(|end| bytes.get(i..end)).ok_or_else(invalid)?;
                let len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
                if len < 2 { return Err(invalid()); }
                i = i.checked_add(len).filter(|&end| end <= bytes.len()).ok_or_else(invalid)?;
            }
        }
    }
    Err(invalid())
}

fn skip_gif_sub_blocks(bytes: &[u8], mut i: usize) -> Option<usize> {
    while let Some(&n) = bytes.get(i) {
        i = i.checked_add(1)?;
        if n == 0 {
            return Some(i);
        }
        i = i.checked_add(usize::from(n)).filter(|&end| end <= bytes.len())?;
    }
    None
}

fn check_gif(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid GIF header".into());
    let head = bytes.get(..10).ok_or_else(invalid)?;
    let w = u32::from(u16::from_le_bytes([head[6], head[7]]));
    let h = u32::from(u16::from_le_bytes([head[8], head[9]]));
    check_dimensions(w, h, limits)?;
    let mut dims = (w, h);
    // Walk all reachable blocks past the Logical Screen Descriptor so a small logical screen or
    // first frame cannot hide an oversized later frame.
    if bytes.len() < 13 { return Ok(dims); }
    let packed = bytes[10];
    let mut i = 13usize;
    if packed & 0x80 != 0 {
        let gct = 3usize << ((packed & 0x07) + 1);
        let Some(next) = i.checked_add(gct).filter(|&end| end <= bytes.len()) else {
            return Ok(dims);
        };
        i = next;
    }
    while let Some(&introducer) = bytes.get(i) {
        match introducer {
            0x00 => i += 1,
            0x21 => {
                let Some(next) = i.checked_add(2).and_then(|start| skip_gif_sub_blocks(bytes, start)) else {
                    break;
                };
                i = next;
            }
            0x2c => {
                let desc = i.checked_add(10).and_then(|end| bytes.get(i + 1..end)).ok_or_else(invalid)?;
                let fw = u32::from(u16::from_le_bytes([desc[4], desc[5]]));
                let fh = u32::from(u16::from_le_bytes([desc[6], desc[7]]));
                check_dimensions(fw, fh, limits)?;
                dims = max_dims(dims, (fw, fh));
                let frame_packed = desc[8];
                i += 10;
                if frame_packed & 0x80 != 0 {
                    let lct = 3usize << ((frame_packed & 0x07) + 1);
                    let Some(next) = i.checked_add(lct).filter(|&end| end <= bytes.len()) else {
                        break;
                    };
                    i = next;
                }
                let Some(next) = i
                    .checked_add(1)
                    .filter(|&start| start <= bytes.len())
                    .and_then(|start| skip_gif_sub_blocks(bytes, start))
                else {
                    break;
                };
                i = next;
            }
            // Stop on the GIF trailer (0x3b) or any unknown block introducer.
            _ => break,
        }
    }
    Ok(dims)
}

fn check_webp(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid WebP header".into());
    let (first_fourcc, first_payload, mut pos) = read_riff_chunk(bytes, 12).ok_or_else(invalid)?;
    match &first_fourcc {
        b"VP8 " => check_vp8(first_payload, limits),
        b"VP8L" => check_vp8l(first_payload, limits),
        b"VP8X" => {
            let mut dims = check_vp8x(first_payload, limits)?;
            // Also bound any bitstream or animation frame chunks inside the extended container.
            while let Some((fourcc, payload, next)) = read_riff_chunk(bytes, pos) {
                match &fourcc {
                    b"VP8 " => dims = max_dims(dims, check_vp8(payload, limits)?),
                    b"VP8L" => dims = max_dims(dims, check_vp8l(payload, limits)?),
                    b"ANMF" => dims = max_dims(dims, check_webp_anmf(payload, limits)?),
                    _ => {}
                }
                pos = next;
            }
            Ok(dims)
        }
        _ => Err(invalid()),
    }
}

pub(crate) fn read_riff_chunk(bytes: &[u8], pos: usize) -> Option<([u8; 4], &[u8], usize)> {
    let header = bytes.get(pos..pos.checked_add(8)?)?;
    let fourcc: [u8; 4] = bytes_at(header, 0)?;
    let size = usize::try_from(le_u32(header, 4)?).ok()?;
    let start = pos + 8;
    let avail = bytes.len() - start;
    let payload = &bytes[start..start + size.min(avail)];
    let next = start.saturating_add(size).saturating_add(size & 1).min(bytes.len());
    Some((fourcc, payload, next))
}

fn check_vp8(data: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid WebP VP8 header".into());
    if data.len() < 10 || data[0] & 1 != 0 || data[3..6] != [0x9d, 0x01, 0x2a] {
        return Err(invalid());
    }
    let w = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3fff);
    let h = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3fff);
    check_dimensions(w, h, limits)?;
    Ok((w, h))
}

fn check_vp8l(data: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid WebP VP8L header".into());
    if data.len() < 5 || data[0] != 0x2f {
        return Err(invalid());
    }
    let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
    let w = (bits & 0x3fff) + 1;
    let h = ((bits >> 14) & 0x3fff) + 1;
    check_dimensions(w, h, limits)?;
    Ok((w, h))
}

fn check_vp8x(data: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    if data.len() < 10 { return Err(ImageError("invalid WebP VP8X header".into())); }
    let w = 1 + u24_le(&data[4..7]);
    let h = 1 + u24_le(&data[7..10]);
    check_dimensions(w, h, limits)?;
    Ok((w, h))
}

fn check_webp_anmf(data: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    if data.len() < 16 { return Err(ImageError("invalid WebP ANMF chunk".into())); }
    let w = 1 + u24_le(&data[6..9]);
    let h = 1 + u24_le(&data[9..12]);
    check_dimensions(w, h, limits)?;
    let mut dims = (w, h);
    let mut pos = 16usize;
    while let Some((fourcc, payload, next)) = read_riff_chunk(data, pos) {
        match &fourcc {
            b"VP8 " => dims = max_dims(dims, check_vp8(payload, limits)?),
            b"VP8L" => dims = max_dims(dims, check_vp8l(payload, limits)?),
            _ => {}
        }
        pos = next;
    }
    Ok(dims)
}

fn u24_le(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn check_bmp(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let dib = bytes.get(14..).ok_or_else(|| ImageError("invalid BMP header".into()))?;
    check_bmp_dib(dib, false, limits)
}

fn check_bmp_dib(dib: &[u8], ico_halved_height: bool, limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid BMP header".into());
    let size = le_u32(dib, 0).ok_or_else(invalid)?;
    let (w, mut h) = if size == 12 {
        let head = dib.get(4..8).ok_or_else(invalid)?;
        (u32::from(u16::from_le_bytes([head[0], head[1]])), u32::from(u16::from_le_bytes([head[2], head[3]])))
    } else if size >= 16 {
        let head = dib.get(4..12).ok_or_else(invalid)?;
        let w = i32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        if w <= 0 { return Err(invalid()); }
        let h = i32::from_le_bytes([head[4], head[5], head[6], head[7]]).unsigned_abs();
        (w as u32, h)
    } else {
        return Err(invalid());
    };
    if ico_halved_height { h /= 2; }
    check_dimensions(w, h, limits)?;
    Ok((w, h))
}

fn is_ico(bytes: &[u8]) -> bool {
    bytes.len() >= 6 && bytes[0] == 0 && bytes[1] == 0 && matches!(bytes[2], 1 | 2) && bytes[3] == 0
}

fn check_ico(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid ICO header".into());
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if count == 0 { return Err(invalid()); }
    let dir_end = count.checked_mul(16).and_then(|n| n.checked_add(6)).ok_or_else(invalid)?;
    if dir_end > bytes.len() { return Err(invalid()); }
    let mut dims = (1u32, 1u32);
    for idx in 0..count {
        let entry = &bytes[6 + idx * 16..6 + (idx + 1) * 16];
        let size = usize::try_from(le_u32(entry, 8).ok_or_else(invalid)?).map_err(|_| invalid())?;
        let offset = usize::try_from(le_u32(entry, 12).ok_or_else(invalid)?).map_err(|_| invalid())?;
        if size == 0 { return Err(invalid()); }
        let end = offset.checked_add(size).filter(|&end| end <= bytes.len()).ok_or_else(invalid)?;
        let payload = &bytes[offset..end];
        let entry_dims = if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
            check_png(payload, limits)?
        } else {
            check_bmp_dib(payload, true, limits)?
        };
        dims = max_dims(dims, entry_dims);
    }
    Ok(dims)
}

enum AvifKind {
    Still,
    Sequence,
}

fn avif_kind(bytes: &[u8]) -> Option<AvifKind> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size32 = be_u32(bytes, 0)?;
    let (hdr, end) = match size32 {
        0 => (8usize, bytes.len()),
        1 => {
            let wide = bytes.get(8..16)?;
            let size = usize::try_from(be_u64(wide, 0)?).ok()?;
            if size < 16 { return None; }
            (16, size.min(bytes.len()))
        }
        s if s < 8 => return None,
        s => (8, (s as usize).min(bytes.len())),
    };
    let payload = bytes.get(hdr..end)?;
    let major = payload.get(0..4)?;
    // Check up to 32 compatible brands, matching Chromium's AVIF sniffer; `avis` wins over `avif`
    // (consistent with `bmff::avif_ftyp_brand`) so mixed-brand sequences route through `check_avis`.
    let has_compat_avis = payload
        .get(8..)
        .is_some_and(|c| c.as_chunks::<4>().0.iter().take(32).any(|brand| brand == b"avis"));
    if major == b"avis" || has_compat_avis {
        return Some(AvifKind::Sequence);
    }
    if major == b"avif" {
        return Some(AvifKind::Still);
    }
    None
}

pub(crate) type BmffBox<'a> = ([u8; 4], &'a [u8], usize); // kind, payload and the position after it

pub(crate) fn read_bmff_box(
    bytes: &[u8],
    pos: usize,
    invalid: impl Fn() -> ImageError,
) -> Result<Option<BmffBox<'_>>, ImageError> {
    if pos >= bytes.len() {
        return Ok(None);
    }
    let header = pos.checked_add(8).and_then(|end| bytes.get(pos..end)).ok_or_else(&invalid)?;
    let size32 = be_u32(header, 0).ok_or_else(&invalid)?;
    let kind: [u8; 4] = bytes_at(header, 4).ok_or_else(&invalid)?;
    let (payload_start, end) = match size32 {
        0 => (pos + 8, bytes.len()),
        1 => {
            let wide = pos.checked_add(16).and_then(|end| bytes.get(pos + 8..end)).ok_or_else(&invalid)?;
            let size64 = be_u64(wide, 0).ok_or_else(&invalid)?;
            if size64 < 16 { return Err(invalid()); }
            let size = usize::try_from(size64).map_err(|_| invalid())?;
            let end = pos.checked_add(size).filter(|&end| end <= bytes.len()).ok_or_else(&invalid)?;
            (pos + 16, end)
        }
        s if s < 8 => return Err(invalid()),
        s => {
            let end = pos.checked_add(s as usize).filter(|&end| end <= bytes.len()).ok_or_else(&invalid)?;
            (pos + 8, end)
        }
    };
    Ok(Some((kind, &bytes[payload_start..end], end)))
}

fn check_avis(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid AVIF sequence header".into());
    let mut pos = 0usize;
    let mut saw_ftyp = false;
    let mut saw_meta = false;
    let mut saw_moov = false;
    let mut valid_av01_tracks = 0usize;
    let mut dims = (1u32, 1u32);

    while pos < bytes.len() && pos < MAX_AVIS_SCAN_BYTES {
        let Some((kind, payload, next)) = read_bmff_box(bytes, pos, invalid)? else { break };
        pos = next;
        if !saw_ftyp {
            if &kind != b"ftyp" || next > MAX_AVIS_SCAN_BYTES { return Err(invalid()); }
            saw_ftyp = true;
            continue;
        }
        match &kind {
            b"meta" => {
                if saw_meta { return Err(invalid()); }
                if next > MAX_AVIS_SCAN_BYTES {
                    return Err(ImageError("AVIF sequence metadata exceeds header scan limit".into()));
                }
                saw_meta = true;
                dims = max_dims(dims, check_avis_meta(payload, limits)?);
            }
            b"moov" => {
                if saw_moov { return Err(invalid()); }
                if next > MAX_AVIS_SCAN_BYTES {
                    return Err(ImageError("AVIF sequence metadata exceeds header scan limit".into()));
                }
                saw_moov = true;
                let (tracks, moov_dims) = check_avis_moov(payload, limits)?;
                valid_av01_tracks = tracks;
                dims = max_dims(dims, moov_dims);
            }
            // Skip media data and auxiliary boxes without scanning their payload.
            _ => {}
        }
    }
    if !saw_moov || valid_av01_tracks == 0 {
        return Err(ImageError("AVIF sequence metadata missing or beyond header scan limit".into()));
    }
    Ok(dims)
}

fn check_avis_meta(data: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let invalid = || ImageError("invalid AVIF sequence meta box".into());
    let head = data.get(..4).ok_or_else(invalid)?;
    if head != [0, 0, 0, 0] { return Err(invalid()); }
    let mut dims = (1u32, 1u32);
    let mut pos = 4usize;
    while let Some((kind, payload, next)) = read_bmff_box(data, pos, invalid)? {
        pos = next;
        if &kind == b"iprp" {
            let mut p = 0usize;
            while let Some((ckind, cpayload, cnext)) = read_bmff_box(payload, p, invalid)? {
                p = cnext;
                if &ckind == b"ipco" {
                    let mut q = 0usize;
                    while let Some((pkind, ppayload, pnext)) = read_bmff_box(cpayload, q, invalid)? {
                        q = pnext;
                        if &pkind == b"ispe" {
                            let ispe = ppayload.get(..12).ok_or_else(invalid)?;
                            if ispe[..4] != [0, 0, 0, 0] { return Err(invalid()); }
                            let w = be_u32(ispe, 4).ok_or_else(invalid)?;
                            let h = be_u32(ispe, 8).ok_or_else(invalid)?;
                            check_dimensions(w, h, limits)?;
                            dims = max_dims(dims, (w, h));
                        }
                    }
                }
            }
        }
    }
    Ok(dims)
}

fn check_avis_duration(timescale: u32, duration: u64) -> Result<(), ImageError> {
    if timescale == 0 {
        return Err(ImageError("AVIF sequence has zero timescale".into()));
    }
    let max_ticks = u128::from(timescale) * u128::from(MAX_AVIS_DURATION_SECS);
    if u128::from(duration) > max_ticks {
        return Err(avis_duration_err_cold());
    }
    Ok(())
}

/// Parses `(timescale, finite_duration)` from an ISO-BMFF v0 or v1 `mvhd`/`mdhd` FullBox.
fn read_bmff_timescale_duration(
    payload: &[u8],
    invalid: impl Fn() -> ImageError,
) -> Result<(u32, Option<u64>), ImageError> {
    let (ts, dur, unknown) = match *payload.first().ok_or_else(&invalid)? {
        0 => {
            let d = payload.get(..20).ok_or_else(&invalid)?;
            (
                be_u32(d, 12).ok_or_else(&invalid)?,
                u64::from(be_u32(d, 16).ok_or_else(&invalid)?),
                u64::from(u32::MAX),
            )
        }
        1 => {
            let d = payload.get(..32).ok_or_else(&invalid)?;
            (
                be_u32(d, 20).ok_or_else(&invalid)?,
                be_u64(d, 24).ok_or_else(&invalid)?,
                u64::MAX,
            )
        }
        _ => return Err(invalid()),
    };
    let finite = (dur > 0 && dur != unknown && dur != i64::MAX as u64).then_some(dur);
    Ok((ts, finite))
}

fn check_avis_moov(data: &[u8], limits: ImageLimits) -> Result<(usize, (u32, u32)), ImageError> {
    let invalid = || ImageError("invalid AVIF sequence moov box".into());
    let mut pos = 0usize;
    let mut valid_av01_tracks = 0usize;
    let mut dims = (1u32, 1u32);
    while let Some((kind, payload, next)) = read_bmff_box(data, pos, invalid)? {
        pos = next;
        match &kind {
            b"mvhd" => {
                let (ts, finite) = read_bmff_timescale_duration(payload, invalid)?;
                if let Some(dur) = finite { check_avis_duration(ts, dur)?; }
            }
            b"trak" => {
                if let Some(tdims) = check_avis_track(payload, limits)? {
                    valid_av01_tracks += 1;
                    dims = max_dims(dims, tdims);
                }
            }
            _ => {}
        }
    }
    Ok((valid_av01_tracks, dims))
}

fn check_avis_track(data: &[u8], limits: ImageLimits) -> Result<Option<(u32, u32)>, ImageError> {
    let invalid = || ImageError("invalid AVIF sequence track".into());
    let mut pos = 0usize;
    let mut timescale: Option<u32> = None;
    let mut has_av01 = false;
    let mut stsz_frames: Option<u32> = None;
    let mut stts: Option<(u32, u128)> = None;
    let mut dims = (1u32, 1u32);

    while let Some((kind, payload, next)) = read_bmff_box(data, pos, invalid)? {
        pos = next;
        match &kind {
            b"tkhd" => {
                let (off, need) = match *payload.first().ok_or_else(invalid)? {
                    0 => (76usize, 84usize),
                    1 => (88, 96),
                    _ => return Err(invalid()),
                };
                let d = payload.get(..need).ok_or_else(invalid)?;
                let w_fp = be_u32(d, off).ok_or_else(invalid)?;
                let h_fp = be_u32(d, off + 4).ok_or_else(invalid)?;
                if w_fp != 0 || h_fp != 0 {
                    let tw = w_fp.saturating_add(0xffff) >> 16;
                    let th = h_fp.saturating_add(0xffff) >> 16;
                    check_dimensions(tw, th, limits)?;
                    dims = max_dims(dims, (tw, th));
                }
            }
            b"mdia" => {
                let mut mp = 0usize;
                while let Some((mkind, mpayload, mnext)) = read_bmff_box(payload, mp, invalid)? {
                    mp = mnext;
                    match &mkind {
                        b"mdhd" => {
                            let (ts, finite) = read_bmff_timescale_duration(mpayload, invalid)?;
                            if ts == 0 { return Err(ImageError("AVIF sequence has zero timescale".into())); }
                            if let Some(dur) = finite { check_avis_duration(ts, dur)?; }
                            timescale = Some(ts);
                        }
                        b"minf" => {
                            let mut np = 0usize;
                            while let Some((nkind, npayload, nnext)) = read_bmff_box(mpayload, np, invalid)? {
                                np = nnext;
                                if &nkind == b"stbl" {
                                    check_avis_stbl(npayload, &mut has_av01, &mut dims, &mut stsz_frames, &mut stts, limits)?;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    if !has_av01 {
        return Ok(None);
    }
    let ts = timescale.ok_or_else(invalid)?;
    let frames = stsz_frames.ok_or_else(invalid)?;
    let (stts_frames, total_ticks) = stts.ok_or_else(invalid)?;
    if frames == 0 || frames > MAX_AVIS_FRAMES || stts_frames == 0 || stts_frames > MAX_AVIS_FRAMES {
        return Err(avis_frames_err_cold());
    }
    let max_ticks = u128::from(ts) * u128::from(MAX_AVIS_DURATION_SECS);
    if total_ticks > max_ticks {
        return Err(avis_duration_err_cold());
    }
    Ok(Some(dims))
}

fn check_avis_stbl(
    data: &[u8],
    has_av01: &mut bool,
    track_dims: &mut (u32, u32),
    stsz_frames: &mut Option<u32>,
    stts: &mut Option<(u32, u128)>,
    limits: ImageLimits,
) -> Result<(), ImageError> {
    let invalid = || ImageError("invalid AVIF sequence sample table".into());
    let mut pos = 0usize;
    while let Some((kind, payload, next)) = read_bmff_box(data, pos, invalid)? {
        pos = next;
        match &kind {
            b"stsd" => {
                let entries = payload.get(8..).ok_or_else(invalid)?;
                let mut ep = 0usize;
                while let Some((ekind, epayload, enext)) = read_bmff_box(entries, ep, invalid)? {
                    ep = enext;
                    if &ekind == b"av01" {
                        let dims = epayload.get(24..28).ok_or_else(invalid)?;
                        let w = u32::from(u16::from_be_bytes([dims[0], dims[1]]));
                        let h = u32::from(u16::from_be_bytes([dims[2], dims[3]]));
                        check_dimensions(w, h, limits)?;
                        *track_dims = max_dims(*track_dims, (w, h));
                        *has_av01 = true;
                    }
                }
            }
            b"stsz" => {
                let head = payload.get(..12).ok_or_else(invalid)?;
                let sample_size = be_u32(head, 4).ok_or_else(invalid)?;
                let sample_count = be_u32(head, 8).ok_or_else(invalid)?;
                if sample_count == 0 || sample_count > MAX_AVIS_FRAMES {
                    return Err(avis_frames_err_cold());
                }
                if sample_size == 0 {
                    let needed = (sample_count as usize).checked_mul(4)
                        .and_then(|n| n.checked_add(12))
                        .ok_or_else(invalid)?;
                    if payload.len() < needed { return Err(invalid()); }
                }
                *stsz_frames = Some(sample_count);
            }
            b"stts" => {
                let head = payload.get(..8).ok_or_else(invalid)?;
                let entry_count = be_u32(head, 4).ok_or_else(invalid)?;
                if entry_count == 0 || entry_count > MAX_AVIS_FRAMES {
                    return Err(avis_frames_err_cold());
                }
                let table = payload.get(8..).ok_or_else(invalid)?;
                let needed = (entry_count as usize).checked_mul(8).ok_or_else(invalid)?;
                if table.len() < needed { return Err(invalid()); }
                let mut total_frames = 0u32;
                let mut total_ticks = 0u128;
                for chunk in table[..needed].as_chunks::<8>().0 {
                    let count = be_u32(chunk, 0).ok_or_else(invalid)?;
                    let delta = be_u32(chunk, 4).ok_or_else(invalid)?;
                    total_frames = total_frames.saturating_add(count);
                    if total_frames > MAX_AVIS_FRAMES {
                        return Err(avis_frames_err_cold());
                    }
                    total_ticks = total_ticks.saturating_add(u128::from(count) * u128::from(delta));
                }
                *stts = Some((total_frames, total_ticks));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod web_preflight_tests {
    use super::{ImageLimits, check_with_limits, ktx2_probe};

    #[test]
    fn check_with_limits_rejects_ktx2_for_chrome_parity() {
        let err = check_with_limits(&ktx2_probe::KTX2_IDENTIFIER, ImageLimits::new())
            .expect_err("web header check must reject KTX2");
        assert!(err.0.contains("Chrome"), "unexpected error: {err}");
    }
}

#[cfg(all(test, feature = "png", feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico"))]
#[path = "header_tests.rs"]
mod tests;
