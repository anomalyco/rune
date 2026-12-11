//! Inline `data:image/<type>;base64,<payload>` image asset decoding and UTF-8 BOM stripping
//! shared by dotLottie manifest parsing and Bodymovin JSON lowering.

use std::sync::Arc;

use super::super::limits::LottieError;

/// Strips a leading UTF-8 BOM (`0xEF 0xBB 0xBF`) if present.
#[inline]
pub(in crate::vector::lottie) fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes)
}

/// Decodes a `data:image/<type>;base64,<payload>` URI under `max_bytes`.
///
/// Returns:
/// - `Ok(Some((mime, bytes)))` for a valid supported image data URI within `max_bytes`
/// - `Ok(None)` for non-`data:` strings or unsupported/non-base64 MIME types
/// - `Err(LottieError::ImageAssetLimitExceeded)` when the decoded payload exceeds `max_bytes`
pub(in crate::vector::lottie) fn decode_data_uri_image(
    uri: &str,
    max_bytes: usize,
) -> Result<Option<(String, Arc<[u8]>)>, LottieError> {
    let trimmed = uri.trim();
    if !trimmed.as_bytes().get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"data:")) {
        return Ok(None);
    }
    let rest = &trimmed[5..];
    let Some((header, payload)) = rest.split_once(',') else {
        return Ok(None);
    };
    const SUPPORTED_MIMES: [&str; 9] = [
        "image/png",
        "image/jpeg",
        "image/jpg",
        "image/webp",
        "image/gif",
        "image/bmp",
        "image/avif",
        "image/jxl",
        "image/svg+xml",
    ];
    let mut parts = header.split(';');
    let raw_mime = parts.next().unwrap_or("").trim();
    let Some(mime) = SUPPORTED_MIMES.into_iter().find(|&m| raw_mime.eq_ignore_ascii_case(m)) else {
        return Ok(None);
    };
    if !parts.any(|p| p.trim().eq_ignore_ascii_case("base64")) {
        return Ok(None);
    }
    let decoded = decode_base64_bounded(payload, max_bytes)?;
    Ok(decoded.map(|bytes| (mime.to_owned(), Arc::from(bytes))))
}

/// Bounded RFC 4648 standard base64 decoder (ignores ASCII whitespace, rejects invalid chars).
fn decode_base64_bounded(input: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, LottieError> {
    let mut non_ws = 0usize;
    for &b in input.as_bytes() {
        if !b.is_ascii_whitespace() {
            non_ws += 1;
        }
    }
    if non_ws == 0 {
        return Ok(Some(Vec::new()));
    }
    if !non_ws.is_multiple_of(4) {
        return Ok(None);
    }
    let upper_bound = (non_ws / 4).saturating_mul(3);
    if upper_bound > max_bytes.saturating_add(2) {
        return Err(LottieError::ImageAssetLimitExceeded { max: max_bytes });
    }

    let mut out = Vec::with_capacity(upper_bound.min(max_bytes));
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut seen_pad = false;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        quad[qlen] = b;
        qlen += 1;
        if qlen < 4 {
            continue;
        }
        qlen = 0;
        if seen_pad {
            return Ok(None);
        }
        let Some(v0) = b64_val(quad[0]) else { return Ok(None) };
        let Some(v1) = b64_val(quad[1]) else { return Ok(None) };
        let pad2 = quad[2] == b'=';
        let pad3 = quad[3] == b'=';
        if pad2 && !pad3 {
            return Ok(None);
        }
        let add = if pad2 { 1 } else if pad3 { 2 } else { 3 };
        if out.len().saturating_add(add) > max_bytes {
            return Err(LottieError::ImageAssetLimitExceeded { max: max_bytes });
        }
        out.push((v0 << 2) | (v1 >> 4));
        if pad2 {
            seen_pad = true;
            continue;
        }
        let Some(v2) = b64_val(quad[2]) else { return Ok(None) };
        out.push((v1 << 4) | (v2 >> 2));
        if pad3 {
            seen_pad = true;
            continue;
        }
        let Some(v3) = b64_val(quad[3]) else { return Ok(None) };
        out.push((v2 << 6) | v3);
    }

    Ok(Some(out))
}

#[inline]
fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
