#![forbid(unsafe_code)]

//! PNG encoding (both full `png` crate and minimal stored-block writer for `wasm32`).

pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))?;
    if width == 0 || height == 0 || rgba.len() != expected { return None; }
    #[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
    {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut w = enc.write_header().ok()?;
        w.write_image_data(rgba).ok()?;
        w.finish().ok()?;
        Some(out)
    }
    #[cfg(all(target_arch = "wasm32", not(feature = "png")))]
    {
        encode_png_stored(width, height, rgba)
    }
}

#[cfg(any(test, all(target_arch = "wasm32", not(feature = "png"))))]
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Minimal dependency-free RGBA8 PNG encoder (uncompressed RFC 1950/1951 stored deflate blocks
/// with an sRGB Perceptual chunk), used on `wasm32` when the `png` feature is off so
/// `ClipboardImage::from_rgba` and `DragImage::from_rgba` keep working without linking `png`,
/// `fdeflate`, or `miniz_oxide`.
#[cfg(any(test, all(target_arch = "wasm32", not(feature = "png"))))]
pub fn encode_png_stored(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let row_bytes = usize::try_from(width).ok()?.checked_mul(4)?;
    let h = usize::try_from(height).ok()?;
    let raw_len = row_bytes.checked_add(1)?.checked_mul(h)?;
    if width == 0 || height == 0 || rgba.len() != row_bytes.checked_mul(h)? {
        return None;
    }
    let crc32 = |data: &[u8]| -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc = CRC32_TABLE[((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
        }
        !crc
    };
    let push_chunk = |out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    };

    let mut filtered = Vec::with_capacity(raw_len);
    let (mut s1, mut s2) = (1u32, 0u32);
    for row in rgba.chunks_exact(row_bytes) {
        filtered.push(0);
        s2 += s1;
        if s2 >= 65521 { s2 -= 65521; }
        filtered.extend_from_slice(row);
        for &b in row {
            s1 += u32::from(b);
            if s1 >= 65521 { s1 -= 65521; }
            s2 += s1;
            if s2 >= 65521 { s2 -= 65521; }
        }
    }
    let blocks = filtered.len().div_ceil(65535).max(1);
    let mut zlib = Vec::with_capacity(2 + filtered.len() + blocks * 5 + 4);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut off = 0;
    while off < filtered.len() {
        let chunk = (filtered.len() - off).min(65535);
        let last = u8::from(off + chunk == filtered.len());
        let len = chunk as u16;
        zlib.push(last);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&filtered[off..off + chunk]);
        off += chunk;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut out = Vec::with_capacity(8 + 25 + 13 + 12 + zlib.len() + 12);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    push_chunk(&mut out, *b"IHDR", &ihdr);
    push_chunk(&mut out, *b"sRGB", &[0]); // Perceptual
    push_chunk(&mut out, *b"IDAT", &zlib);
    push_chunk(&mut out, *b"IEND", &[]);
    Some(out)
}

