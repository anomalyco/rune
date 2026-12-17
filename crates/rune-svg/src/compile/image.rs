//! Sandboxed `data:` URL decoding for `<image>` and `<feImage>` elements.
//!
//! Security policy:
//! - Only `data:` URLs are ever accepted (zero filesystem, HTTP, FIFO, device, or UNC access).
//! - `data:image/{png,jpeg,gif,webp}` ALWAYS run `raster_header_check` (even when decoding is off).
//! - `data:text/plain` sniffs PNG/JPEG/GIF/WebP magic bytes ONLY and strictly blocks SVG fall-through.
//! - `data:image/svg+xml` enforces `MAX_SUB_SVG_DEPTH` (2), `MAX_SUB_SVG_COUNT` (32), and
//!   `MAX_SUB_SVG_BYTES` (256 KiB).

use crate::blit::pixmap::Pixmap;
use crate::limits::{
    CompileBudget, MAX_SUB_SVG_BYTES, MAX_SUB_SVG_COUNT, MAX_SUB_SVG_DEPTH, SvgError, SvgOptions,
};

/// Decoded `<image>` payload ready for compilation/rendering.
#[derive(Clone, Debug)]
pub(crate) enum ResolvedImage {
    /// Decoded premultiplied raster pixmap.
    Raster(Pixmap),
    /// Validated embedded SVG bytes to compile iteratively at `sub_depth + 1`.
    SubSvg(Vec<u8>),
    /// Header-validated raster when raster decoding is disabled (draws nothing, but passed budget check).
    SkippedRaster,
}

/// Parses and validates an `<image>` / `<feImage>` `href` under the strict `data:` sandbox.
/// Returns `Ok(None)` for external/unsupported URLs or when `sub_depth >= MAX_SUB_SVG_DEPTH`.
pub(crate) fn resolve_image_href(
    href: &str,
    sub_depth: usize,
    options: &SvgOptions,
    budget: &mut CompileBudget,
) -> Result<Option<ResolvedImage>, SvgError> {
    let trimmed = href.trim();
    if trimmed.len() < 5 || !trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        // External file://, http(s)://, relative paths, UNC paths are strictly ignored.
        return Ok(None);
    }
    let rest = &trimmed[5..];
    let Some((meta, payload)) = rest.split_once(',') else {
        return Ok(None);
    };
    let mut is_base64 = false;
    let mut mime = "text/plain";
    for (idx, part) in meta.split(';').enumerate() {
        let p = part.trim();
        if idx == 0 && !p.is_empty() && !p.eq_ignore_ascii_case("base64") {
            mime = p;
        } else if p.eq_ignore_ascii_case("base64") {
            is_base64 = true;
        }
    }

    let max_decode = if mime.eq_ignore_ascii_case("image/svg+xml") {
        MAX_SUB_SVG_BYTES.min(budget.max_bytes)
    } else {
        budget.max_bytes
    };

    let bytes = if is_base64 {
        decode_base64_bounded(payload, max_decode)?
    } else {
        decode_percent_bounded(payload, max_decode)?
    };

    if mime.eq_ignore_ascii_case("image/svg+xml") {
        if sub_depth >= MAX_SUB_SVG_DEPTH.min(budget.max_sub_svg_depth) {
            return Ok(None);
        }
        budget.sub_svg_count_used = budget.sub_svg_count_used.saturating_add(1);
        let cap = MAX_SUB_SVG_COUNT.min(budget.max_sub_svg_count);
        if budget.sub_svg_count_used > cap {
            return Err(SvgError::new(format!(
                "SVG exceeds maximum embedded SVG count of {cap}"
            )));
        }
        if bytes.len() > MAX_SUB_SVG_BYTES {
            return Err(SvgError::new("SVG is too large"));
        }
        return Ok(Some(ResolvedImage::SubSvg(bytes)));
    }

    let effective_mime = if mime.eq_ignore_ascii_case("image/png") {
        "image/png"
    } else if mime.eq_ignore_ascii_case("image/jpeg") || mime.eq_ignore_ascii_case("image/jpg") {
        "image/jpeg"
    } else if mime.eq_ignore_ascii_case("image/gif") {
        "image/gif"
    } else if mime.eq_ignore_ascii_case("image/webp") {
        "image/webp"
    } else if mime.eq_ignore_ascii_case("text/plain") {
        // Sniff raster magic bytes ONLY; text/plain SVG fall-through is strictly refused.
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            "image/jpeg"
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            "image/gif"
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            "image/webp"
        } else {
            return Ok(None);
        }
    } else {
        return Ok(None);
    };

    // Always validate raster header dimensions (even when decoding is off).
    let (rw, rh) = if let Some(ref check) = options.raster_header_check {
        check(effective_mime, &bytes)?
    } else {
        probe_basic_raster_header(effective_mime, &bytes)?
    };
    if rw > budget.max_side || rh > budget.max_side {
        return Err(SvgError::new("SVG embedded image is too large"));
    }
    let probed_bytes = budget.charge_pixmap(rw, rh)?;

    if let Some(ref decode) = options.raster_decode {
        if let Some(dec) = decode(effective_mime, &bytes)? {
            if !budget.fits_surface(dec.width, dec.height) {
                return Err(SvgError::new("SVG exceeds decoded pixel budget"));
            }
            let decoded_bytes = u64::from(dec.width)
                .checked_mul(u64::from(dec.height))
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| SvgError::new("SVG exceeds decoded pixel budget"))?;
            let excess = decoded_bytes.saturating_sub(probed_bytes);
            if excess > 0 {
                budget.charge_bytes(excess)?;
            }
            if let Some(pm) = Pixmap::from_straight_rgba(dec.width, dec.height, &dec.rgba) {
                return Ok(Some(ResolvedImage::Raster(pm)));
            }
        }
    }
    Ok(Some(ResolvedImage::SkippedRaster))
}

fn probe_basic_raster_header(mime: &str, bytes: &[u8]) -> Result<(u32, u32), SvgError> {
    match mime {
        "image/png" if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") => {
            let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            if w == 0 || h == 0 {
                return Err(SvgError::new("SVG embedded PNG has zero dimensions"));
            }
            Ok((w, h))
        }
        "image/gif"
            if bytes.len() >= 10
                && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) =>
        {
            let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
            let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
            if w == 0 || h == 0 {
                return Err(SvgError::new("SVG embedded GIF has zero dimensions"));
            }
            Ok((w, h))
        }
        "image/jpeg" => probe_jpeg_dimensions(bytes),
        "image/webp" => probe_webp_dimensions(bytes),
        _ => Err(SvgError::new("SVG embedded raster header is malformed")),
    }
}

fn probe_jpeg_dimensions(bytes: &[u8]) -> Result<(u32, u32), SvgError> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(SvgError::new("SVG embedded JPEG header is malformed"));
    }
    let mut i = 2usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] != 0xFF {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            if marker == 0xD9 {
                break;
            }
            continue;
        }
        if i + 2 > bytes.len() {
            return Err(SvgError::new("SVG embedded JPEG header is truncated"));
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        if seg_len < 2 || i + seg_len > bytes.len() {
            return Err(SvgError::new("SVG embedded JPEG segment is malformed"));
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if seg_len < 7 || i + 7 > bytes.len() {
                return Err(SvgError::new("SVG embedded JPEG SOF marker is truncated"));
            }
            let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
            let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            if w == 0 || h == 0 {
                return Err(SvgError::new("SVG embedded JPEG has zero dimensions"));
            }
            return Ok((w, h));
        }
        i += seg_len;
    }
    Err(SvgError::new("SVG embedded JPEG missing SOF dimensions"))
}

fn probe_webp_dimensions(bytes: &[u8]) -> Result<(u32, u32), SvgError> {
    if bytes.len() < 20 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(SvgError::new("SVG embedded WebP header is malformed"));
    }
    let chunk = &bytes[12..16];
    let chunk_size = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let payload_start = 20usize;
    let payload_end = payload_start
        .checked_add(chunk_size)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| SvgError::new("SVG embedded WebP chunk is truncated"))?;
    let payload = &bytes[payload_start..payload_end];
    match chunk {
        b"VP8 " => {
            if payload.len() < 10 || payload[3..6] != [0x9D, 0x01, 0x2A] {
                return Err(SvgError::new("SVG embedded WebP VP8 header is malformed"));
            }
            let w = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
            if w == 0 || h == 0 {
                return Err(SvgError::new("SVG embedded WebP has zero dimensions"));
            }
            Ok((w, h))
        }
        b"VP8L" => {
            if payload.len() < 5 || payload[0] != 0x2F {
                return Err(SvgError::new("SVG embedded WebP VP8L header is malformed"));
            }
            let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Ok((w, h))
        }
        b"VP8X" => {
            if payload.len() < 10 {
                return Err(SvgError::new("SVG embedded WebP VP8X header is truncated"));
            }
            let w = (u32::from(payload[4])
                | (u32::from(payload[5]) << 8)
                | (u32::from(payload[6]) << 16))
                + 1;
            let h = (u32::from(payload[7])
                | (u32::from(payload[8]) << 8)
                | (u32::from(payload[9]) << 16))
                + 1;
            Ok((w, h))
        }
        _ => Err(SvgError::new("SVG embedded WebP chunk is unsupported")),
    }
}

fn decode_base64_bounded(input: &str, max_bytes: usize) -> Result<Vec<u8>, SvgError> {
    let mut out = Vec::with_capacity((input.len() / 4).saturating_mul(3).min(max_bytes).min(64 * 1024));
    let mut buf = [0u8; 4];
    let mut n = 0usize;
    let mut pad = 0usize;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad += 1;
            buf[n] = 0;
            n += 1;
        } else {
            if pad > 0 {
                return Err(SvgError::new("SVG: malformed base64 data URL"));
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return Err(SvgError::new("SVG: malformed base64 data URL")),
            };
            buf[n] = val;
            n += 1;
        }
        if n == 4 {
            let emit = 3usize.saturating_sub(pad);
            if out.len().saturating_add(emit) > max_bytes {
                return Err(SvgError::new("SVG is too large"));
            }
            let v = (u32::from(buf[0]) << 18)
                | (u32::from(buf[1]) << 12)
                | (u32::from(buf[2]) << 6)
                | u32::from(buf[3]);
            if emit >= 1 {
                out.push((v >> 16) as u8);
            }
            if emit >= 2 {
                out.push((v >> 8) as u8);
            }
            if emit >= 3 {
                out.push(v as u8);
            }
            n = 0;
            pad = 0;
        }
    }
    if n >= 2 {
        let v = (u32::from(buf[0]) << 18)
            | (u32::from(buf[1]) << 12)
            | (u32::from(buf[2]) << 6);
        let emit = if n == 2 { 1 } else { 2 };
        if out.len().saturating_add(emit) > max_bytes {
            return Err(SvgError::new("SVG is too large"));
        }
        out.push((v >> 16) as u8);
        if emit >= 2 {
            out.push((v >> 8) as u8);
        }
    }
    Ok(out)
}

fn decode_percent_bounded(input: &str, max_bytes: usize) -> Result<Vec<u8>, SvgError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len().min(max_bytes).min(64 * 1024));
    let mut i = 0usize;
    let hex = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    while i < bytes.len() {
        if out.len() >= max_bytes {
            return Err(SvgError::new("SVG is too large"));
        }
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}