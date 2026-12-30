//! Lightweight frame-timing scanners for GIF, WebP and APNG.
//!
//! Each scanner walks only the container's block/chunk structure in O(bytes.len()) with no
//! pixel decompression, so streaming animations know their frame count and cumulative frame
//! end times without decoding frames 1.. up front.

/// Converts a frame delay in milliseconds to seconds using browser timing rules:
/// delays of 10 ms or less display for 100 ms so "as fast as possible" files do not spin.
#[cfg_attr(not(any(test, feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)), all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) fn frame_duration_secs(ms: f64) -> f64 {
    if !ms.is_finite() || ms <= 10.0 { 0.1 } else { ms / 1000.0 }
}

/// Scans a GIF's block structure for cumulative frame end times without LZW decompression.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(any(test, feature = "gif")), allow(dead_code))]
pub(super) fn scan_gif_ends(bytes: &[u8]) -> Option<Vec<f64>> {
    if bytes.len() < 13 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let packed = bytes[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        let gct_len = 3usize << ((packed & 0x07) + 1);
        pos = pos.checked_add(gct_len)?;
        if pos > bytes.len() {
            return None;
        }
    }
    let mut ends = Vec::new();
    let mut elapsed = 0.0;
    let mut pending_delay_ms: Option<f64> = None;
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break,
            0x21 => {
                pos += 1;
                let &label = bytes.get(pos)?;
                pos += 1;
                if label == 0xF9 {
                    let &block_size = bytes.get(pos)?;
                    if block_size >= 4 && pos + 1 + block_size as usize <= bytes.len() {
                        let delay_cs = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
                        pending_delay_ms = Some(f64::from(delay_cs) * 10.0);
                    }
                }
                pos = skip_gif_sub_blocks(bytes, pos);
            }
            0x2C => {
                if pos + 10 > bytes.len() {
                    break;
                }
                let img_packed = bytes[pos + 9];
                pos += 10;
                if img_packed & 0x80 != 0 {
                    let lct_len = 3usize << ((img_packed & 0x07) + 1);
                    pos = pos.saturating_add(lct_len);
                    if pos >= bytes.len() {
                        break;
                    }
                }
                if pos >= bytes.len() {
                    break;
                }
                pos += 1;
                pos = skip_gif_sub_blocks(bytes, pos);
                let ms = pending_delay_ms.take().unwrap_or(0.0);
                elapsed += frame_duration_secs(ms);
                ends.push(elapsed);
            }
            0x00 => pos += 1,
            _ => break,
        }
    }
    Some(ends)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(any(test, feature = "gif")), allow(dead_code))]
fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> usize {
    loop {
        let Some(&len) = bytes.get(pos) else {
            return bytes.len();
        };
        pos += 1;
        if len == 0 {
            return pos;
        }
        pos = pos.saturating_add(len as usize);
        if pos >= bytes.len() {
            return bytes.len();
        }
    }
}

/// Scans an animated WebP's RIFF `ANMF` chunks for cumulative frame end times without
/// decoding VP8/VP8L bitstreams.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(any(test, feature = "webp")), allow(dead_code))]
pub(super) fn scan_webp_ends(bytes: &[u8]) -> Option<Vec<f64>> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut pos = 12usize;
    let mut ends = Vec::new();
    let mut elapsed = 0.0;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else { break };
        if data_end > bytes.len() {
            break;
        }
        if fourcc == b"ANMF" && len >= 16 {
            let body = &bytes[data_start..data_end];
            let dur_ms = u32::from_le_bytes([body[12], body[13], body[14], 0]);
            elapsed += frame_duration_secs(f64::from(dur_ms));
            ends.push(elapsed);
        }
        let pad = len & 1;
        let Some(next) = data_end.checked_add(pad) else { break };
        pos = next;
    }
    Some(ends)
}

/// Scans an APNG's `fcTL` chunks for cumulative frame end times without decompressing IDAT/fdAT.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(any(test, feature = "png")), allow(dead_code))]
pub(super) fn scan_apng_ends(bytes: &[u8]) -> Option<Vec<f64>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut pos = 8usize;
    let mut ends = Vec::new();
    let mut elapsed = 0.0;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else { break };
        let Some(next) = data_end.checked_add(4) else { break };
        if next > bytes.len() {
            break;
        }
        if kind == b"fcTL" && len == 26 {
            let body = &bytes[data_start..data_end];
            let num = u16::from_be_bytes([body[20], body[21]]);
            let den = u16::from_be_bytes([body[22], body[23]]);
            let denom = if den == 0 { 100.0 } else { f64::from(den) };
            let ms = f64::from(num) * 1000.0 / denom;
            elapsed += frame_duration_secs(ms);
            ends.push(elapsed);
        } else if kind == b"IEND" {
            break;
        }
        pos = next;
    }
    Some(ends)
}

/// Scans an animated AVIF (`avis`) sequence's `moov` sample table for cumulative frame end times
/// without loading a decoder backend or decompressing AV1 samples.
#[cfg(all(
    feature = "avif",
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(super) fn scan_avif_ends(bytes: &[u8]) -> Option<Vec<f64>> {
    crate::avif::scan_sequence_ends(bytes)
}
