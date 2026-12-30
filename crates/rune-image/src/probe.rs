//! Bounded raster image metadata probing without decoding pixels, allocating mipmaps, or touching
//! [`ImageCache`](crate::ImageCache).

use crate::header::{self, read_riff_chunk};
use crate::{ImageError, ImageLimits};

/// Maximum PNG chunks or JPEG/RIFF segments inspected while looking for EXIF orientation metadata,
/// keeping probing strictly O(1) bounded even on hostile containers.
const MAX_ORIENTATION_SCAN_ITEMS: usize = 4_096;

/// Maximum TIFF IFD0 entries inspected when searching for EXIF tag `0x0112` (Orientation).
const MAX_EXIF_IFD_ENTRIES: usize = 256;

/// Raster container format family detected from bounded headers by [`probe_raster_with_format`].
///
/// Variants represent outer container families recognized by Rune's bounded header probe rather
/// than codec or animation sub-variants: APNG reports [`RasterFormat::Png`], animated WebP
/// reports [`RasterFormat::Webp`], Windows cursor (`CUR`) containers report [`RasterFormat::Ico`],
/// and AVIF image sequences (`avis`) report [`RasterFormat::Avif`].
///
/// Format detection comes from the same bounded header check as [`probe_raster`] and does **not**
/// decode or validate the full pixel payload. Marked `#[non_exhaustive]` so new raster container
/// families can be added in future releases without breaking callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RasterFormat {
    /// PNG container, including animated PNG (APNG).
    Png,
    /// JPEG image stream.
    Jpeg,
    /// GIF (`GIF87a` or `GIF89a`), still or animated.
    Gif,
    /// WebP RIFF container (`VP8 `, `VP8L`, or `VP8X`), still or animated.
    Webp,
    /// Windows or OS/2 BMP bitmap.
    Bmp,
    /// Windows icon (ICO) or cursor (CUR) container.
    Ico,
    /// AVIF ISO-BMFF container (still `avif` or image sequence `avis`).
    Avif,
    /// JPEG XL bare codestream or ISO-BMFF container.
    Jxl,
    /// OpenEXR image container.
    Exr,
    /// KTX2 block-compressed texture container.
    Ktx2,
    /// HEIF/HEIC ISO-BMFF container (excluding AVIF).
    Heif,
    /// WebM EBML container with a `V_VP9` video track (probed on native targets).
    Webm,
}

/// Bounded raster header metadata returned by [`probe_raster`] and [`probe_raster_with_format`]
/// without decoding pixels or allocating mipmaps.
///
/// `encoded_size` is the declared `[width, height]` stored in the image header before orientation
/// transforms. `upright_size` is the `[width, height]` Rune's decoder will produce after applying
/// orientation metadata when Rune can determine orientation from bounded headers alone, or `None`
/// when orientation is container-dependent or cannot be determined without full decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RasterInfo {
    /// Declared pixel dimensions `[width, height]` in the encoded raster header.
    pub encoded_size: [u32; 2],
    /// Upright display pixel dimensions `[width, height]` after orientation transforms (including
    /// swapped axes for quarter-turn EXIF or AVIF/HEIF `irot` rotations), or `None` when
    /// orientation cannot be determined from bounded headers alone.
    pub upright_size: Option<[u32; 2]>,
}

/// Probes bounded raster header metadata from `bytes` under `limits` without decoding pixels,
/// allocating mipmaps, or inserting into any [`ImageCache`](crate::ImageCache).
///
/// Validates encoded dimensions against the source limits in `limits` (`max_source_side`,
/// `max_source_pixels`, and `max_source_alloc`, each inheriting the corresponding output limit
/// when unset, except that setting `max_source_pixels` without tightening `max_alloc` or setting
/// `max_source_alloc` lifts the default 256 MiB allocation cap to match streaming and DCT-scaled
/// decoders). Supports PNG (including APNG), JPEG, WebP, GIF, BMP, ICO/CUR, AVIF, JPEG XL,
/// HEIF/HEIC, OpenEXR, and KTX2; returns an error for malformed, truncated, oversized, zero-sized,
/// or unsupported headers (including SVG). Use [`probe_raster_with_format`] when you also need the
/// detected [`RasterFormat`].
///
/// Success validates only bounded container and codec headers and does not decode or verify the
/// pixel payload.
///
/// # Example
/// ```
/// use rune_image::{ImageLimits, RasterInfo, probe_raster};
///
/// let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
/// png.extend_from_slice(&13u32.to_be_bytes());
/// png.extend_from_slice(b"IHDR");
/// png.extend_from_slice(&320u32.to_be_bytes());
/// png.extend_from_slice(&180u32.to_be_bytes());
/// png.extend_from_slice(&[8, 6, 0, 0, 0]);
///
/// let info = probe_raster(&png, ImageLimits::new()).unwrap();
/// assert_eq!(info, RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) });
/// ```
pub fn probe_raster(bytes: &[u8], limits: ImageLimits) -> Result<RasterInfo, ImageError> {
    probe_raster_with_format(bytes, limits).map(|(info, _)| info)
}

/// Probes bounded raster header metadata and container format from `bytes` under `limits` without
/// decoding pixels, allocating mipmaps, or inserting into any [`ImageCache`](crate::ImageCache).
///
/// Enforces the exact same header validation and source limits as [`probe_raster`]
/// (`max_source_side`, `max_source_pixels`, and `max_source_alloc`, each inheriting the
/// corresponding output limit when unset, except that setting `max_source_pixels` without
/// tightening `max_alloc` or setting `max_source_alloc` lifts the default 256 MiB allocation cap
/// to match streaming and DCT-scaled decoders) and returns the same [`ImageError`] on malformed,
/// truncated, oversized, zero-sized, or unsupported inputs (including SVG). Supports PNG
/// (including APNG as [`RasterFormat::Png`]), JPEG, WebP (including animated WebP as
/// [`RasterFormat::Webp`]), GIF, BMP, ICO/CUR (as [`RasterFormat::Ico`]), AVIF (stills and `avis`
/// sequences as [`RasterFormat::Avif`]), JPEG XL, HEIF/HEIC (as [`RasterFormat::Heif`]),
/// OpenEXR, and KTX2.
///
/// Format detection comes from the bounded header check and does **not** decode or validate the
/// full pixel payload.
///
/// # Example
/// ```
/// use rune_image::{ImageLimits, RasterFormat, RasterInfo, probe_raster_with_format};
///
/// let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
/// png.extend_from_slice(&13u32.to_be_bytes());
/// png.extend_from_slice(b"IHDR");
/// png.extend_from_slice(&320u32.to_be_bytes());
/// png.extend_from_slice(&180u32.to_be_bytes());
/// png.extend_from_slice(&[8, 6, 0, 0, 0]);
///
/// let (info, format) = probe_raster_with_format(&png, ImageLimits::new()).unwrap();
/// assert_eq!(info, RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) });
/// assert_eq!(format, RasterFormat::Png);
/// ```
pub fn probe_raster_with_format(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(RasterInfo, RasterFormat), ImageError> {
    let (format, (w, h)) = header::probe_with_limits(bytes, limits.for_probe())?;
    let upright_size = upright_size_for_validated(format, bytes, w, h);
    Ok((
        RasterInfo {
            encoded_size: [w, h],
            upright_size,
        },
        format,
    ))
}

/// Returns upright `[width, height]` for formats whose dimensions and EXIF orientation are cheaply
/// readable from the file header without decoding pixels or applying source-size caps, matching
/// `scaled::web_resize_target`'s preflight contract (PNG, JPEG, BMP `BITMAPINFOHEADER+`, and GIF).
///
/// Container-dependent formats (WebP, including animated WebP, ICO/CUR, AVIF, and JPEG XL) return
/// `None` so web scaled loads fall back to browser sizing instead of forcing a resize box.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) fn web_upright_dimensions(bytes: &[u8]) -> Option<[u32; 2]> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let head = bytes.get(..24)?;
        if &head[12..16] != b"IHDR" {
            return None;
        }
        let w = u32::from_be_bytes(head[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(head[20..24].try_into().ok()?);
        return png_upright_size(bytes, w, h);
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let (dims, orient) = scan_jpeg_header(bytes)?;
        let (w, h) = dims?;
        return apply_exif_orientation(orient, w, h);
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let dib_size = u32::from_le_bytes(bytes[14..18].try_into().ok()?);
        if dib_size >= 40 {
            let w = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
            let h = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
            if w > 0 && h != 0 && h != i32::MIN {
                return Some([w as u32, h.unsigned_abs()]);
            }
        }
    }
    if (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) && bytes.len() >= 10 {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some([w, h]);
    }
    None
}

fn upright_size_for_validated(format: RasterFormat, bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    match format {
        RasterFormat::Png => png_upright_size(bytes, w, h),
        RasterFormat::Jpeg => jpeg_upright_size(bytes, w, h),
        RasterFormat::Webp => webp_upright_size(bytes, w, h),
        RasterFormat::Gif | RasterFormat::Bmp | RasterFormat::Ico | RasterFormat::Exr | RasterFormat::Webm => {
            Some([w, h])
        }
        RasterFormat::Avif | RasterFormat::Heif => header::bmff::upright_size(bytes, w, h),
        // JPEG XL (ImageMetadata orientation) and KTX2 require deeper codestream inspection that
        // can vary by decoder; omit upright_size.
        RasterFormat::Jxl | RasterFormat::Ktx2 => None,
    }
}

fn png_upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    let mut pos = 8usize;
    let mut chunks = 0usize;
    while pos + 12 <= bytes.len() {
        if chunks >= MAX_ORIENTATION_SCAN_ITEMS {
            return None;
        }
        chunks += 1;
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let end = pos.checked_add(12).and_then(|n| n.checked_add(len))?;
        if end > bytes.len() {
            break;
        }
        if kind == b"eXIf" {
            return apply_exif_orientation(exif_orientation(&bytes[pos + 8..pos + 8 + len]), w, h);
        }
        if kind == b"IEND" {
            break;
        }
        pos = end;
    }
    Some([w, h])
}

fn jpeg_upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    let (_, orient) = scan_jpeg_header(bytes)?;
    apply_exif_orientation(orient, w, h)
}

fn scan_jpeg_header(bytes: &[u8]) -> Option<(Option<(u32, u32)>, Option<ExifOrientation>)> {
    let mut i = 2usize;
    let mut segments = 0usize;
    let mut dims: Option<(u32, u32)> = None;
    let mut found: Option<ExifOrientation> = None;
    while i < bytes.len() {
        if segments >= MAX_ORIENTATION_SCAN_ITEMS {
            return None;
        }
        if bytes[i] != 0xff {
            break;
        }
        while i < bytes.len() && bytes[i] == 0xff {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        segments += 1;
        match marker {
            // Standalone markers with no length payload.
            0x01 | 0xd0..=0xd8 => continue,
            // Byte stuffing outside entropy data, EOI, or SOS (entropy data follows; no APP1).
            0x00 | 0xd9 | 0xda => break,
            _ => {}
        }
        let len_bytes = i.checked_add(2).and_then(|end| bytes.get(i..end))?;
        let seg_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        if seg_len < 2 {
            break;
        }
        let seg_end = i.checked_add(seg_len)?;
        let payload = bytes.get(i + 2..seg_end)?;
        if marker == 0xe1 {
            if let Some(tiff) = payload.strip_prefix(b"Exif\0\0") {
                if let Some(orient) = exif_orientation(tiff) {
                    found = Some(orient);
                }
            }
        } else if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf)
            && payload.len() >= 5
        {
            let h = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
            let w = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
            dims = Some((w, h));
        }
        i = seg_end;
    }
    Some((dims, found))
}

fn webp_upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    let (first_fourcc, first_payload, mut pos) = read_riff_chunk(bytes, 12)?;
    match &first_fourcc {
        b"VP8 " | b"VP8L" => Some([w, h]),
        b"VP8X" => {
            let flags = *first_payload.first()?;
            let has_anim = (flags & 0x02) != 0;
            let has_exif = (flags & 0x08) != 0;
            if has_anim && has_exif {
                return None;
            }
            let mut chunks = 0usize;
            let mut saw_anmf = false;
            while let Some((fourcc, payload, next)) = read_riff_chunk(bytes, pos) {
                if chunks >= MAX_ORIENTATION_SCAN_ITEMS {
                    return None;
                }
                chunks += 1;
                if &fourcc == b"EXIF" {
                    if has_anim || saw_anmf {
                        return None;
                    }
                    let declared_bytes: [u8; 4] = bytes.get(pos + 4..pos + 8)?.try_into().ok()?;
                    let declared = u32::from_le_bytes(declared_bytes) as usize;
                    if payload.len() < declared {
                        return None;
                    }
                    let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
                    return apply_exif_orientation(exif_orientation(tiff), w, h);
                }
                if &fourcc == b"ANMF" {
                    saw_anmf = true;
                    if has_exif {
                        return None;
                    }
                }
                pos = next;
            }
            if has_exif {
                // VP8X declared EXIF metadata, but the EXIF chunk is absent (e.g. truncated prefix).
                None
            } else {
                Some([w, h])
            }
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExifOrientation {
    /// Orientation tag swaps width and height (EXIF values 5..=8: 90°/270° rotations).
    Swapped,
    /// Orientation tag preserves width and height (EXIF values 1..=4 or absent tag).
    Unchanged,
    /// IFD0 exceeded [`MAX_EXIF_IFD_ENTRIES`] before encountering tag `0x0112`.
    Unknown,
}

fn apply_exif_orientation(orient: Option<ExifOrientation>, w: u32, h: u32) -> Option<[u32; 2]> {
    match orient {
        Some(ExifOrientation::Swapped) => Some([h, w]),
        Some(ExifOrientation::Unchanged) | None => Some([w, h]),
        Some(ExifOrientation::Unknown) => None,
    }
}

/// Parses TIFF IFD0 tag `0x0112` (EXIF Orientation) in a strictly bounded scan.
///
/// Returns `None` if `tiff` is malformed or truncated (matching decoders that fall back to
/// `NoTransforms`), `Some(ExifOrientation::Swapped)` for orientations 5..=8,
/// `Some(ExifOrientation::Unchanged)` for orientations 1..=4 or absent tag, and
/// `Some(ExifOrientation::Unknown)` if IFD0 has more than [`MAX_EXIF_IFD_ENTRIES`] entries without
/// finding tag `0x0112` in the scanned prefix.
fn exif_orientation(tiff: &[u8]) -> Option<ExifOrientation> {
    let le = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let ifd = usize::try_from(read_u32(4)?).ok()?;
    let count = usize::from(read_u16(ifd)?);
    for idx in 0..count.min(MAX_EXIF_IFD_ENTRIES) {
        let entry = ifd.checked_add(2)?.checked_add(idx.checked_mul(12)?)?;
        if entry.checked_add(12).is_none_or(|end| end > tiff.len()) {
            return None;
        }
        if read_u16(entry)? == 0x0112 {
            let field_type = read_u16(entry.checked_add(2)?)?;
            let value_count = read_u32(entry.checked_add(4)?)?;
            if field_type != 3 || value_count != 1 {
                return None;
            }
            let orient = read_u16(entry.checked_add(8)?)?;
            return match orient {
                1..=4 => Some(ExifOrientation::Unchanged),
                5..=8 => Some(ExifOrientation::Swapped),
                _ => None,
            };
        }
    }
    if count > MAX_EXIF_IFD_ENTRIES {
        Some(ExifOrientation::Unknown)
    } else {
        Some(ExifOrientation::Unchanged)
    }
}

#[cfg(all(test, feature = "png", feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico"))]
#[path = "probe_tests.rs"]
mod tests;
