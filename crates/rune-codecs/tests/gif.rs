use std::collections::HashMap;

use rune_codecs::gif::{
    DisposalMethod, GifDecoder, GifVersion, Repeat, decode_first_frame_rgba8,
};
use rune_codecs::{CodecError, DecodeLimits};

fn prng_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

// --- Pure-Rust GIF test encoder (supports deferred clear & custom sub-block chunking) ---

struct LsbWriter {
    bytes: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl LsbWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), buf: 0, bits: 0 }
    }
    fn write(&mut self, code: u16, width: u8) {
        self.buf |= u32::from(code) << self.bits;
        self.bits += width;
        while self.bits >= 8 {
            self.bytes.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.buf & 0xFF) as u8);
        }
        self.bytes
    }
}

fn lzw_encode_gif(indices: &[u8], min_code_size: u8, defer_clear: bool, emit_eoi: bool) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let eoi = clear + 1;
    let mut code_size = min_code_size + 1;
    let mut next_code = eoi + 1;
    let mut dict: HashMap<(u16, u8), u16> = HashMap::new();
    let mut w = LsbWriter::new();
    w.write(clear, code_size);
    if indices.is_empty() {
        if emit_eoi {
            w.write(eoi, code_size);
        }
        return w.finish();
    }
    let mut prefix = u16::from(indices[0]);
    for &k in &indices[1..] {
        if let Some(&c) = dict.get(&(prefix, k)) {
            prefix = c;
        } else {
            w.write(prefix, code_size);
            if next_code < 4096 {
                dict.insert((prefix, k), next_code);
                if next_code == (1u16 << code_size) && code_size < 12 {
                    code_size += 1;
                }
                next_code += 1;
            } else if !defer_clear {
                w.write(clear, code_size);
                dict.clear();
                code_size = min_code_size + 1;
                next_code = eoi + 1;
            }
            prefix = u16::from(k);
        }
    }
    w.write(prefix, code_size);
    if emit_eoi {
        w.write(eoi, code_size);
    }
    w.finish()
}

fn push_sub_blocks(out: &mut Vec<u8>, data: &[u8], chunk: usize) {
    for part in data.chunks(chunk.clamp(1, 255)) {
        out.push(part.len() as u8);
        out.extend_from_slice(part);
    }
    out.push(0);
}

fn interlace_indices(w: usize, h: usize, linear: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(linear.len());
    for &(start, step) in &[(0, 8), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < h {
            out.extend_from_slice(&linear[y * w..(y + 1) * w]);
            y += step;
        }
    }
    out
}

fn push_gif_header(out: &mut Vec<u8>, ver: &[u8; 6], w: u16, h: u16, gct: Option<&[[u8; 3]]>) {
    out.extend_from_slice(ver);
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    if let Some(pal) = gct {
        let bits = (pal.len().trailing_zeros() as u8) - 1;
        out.push(0x80 | bits);
        out.push(0);
        out.push(0);
        for rgb in pal {
            out.extend_from_slice(rgb);
        }
    } else {
        out.extend_from_slice(&[0, 0, 0]);
    }
}

fn push_gce(out: &mut Vec<u8>, dispose: u8, delay: u16, transparent: Option<u8>) {
    let packed = (dispose << 2) | u8::from(transparent.is_some());
    out.extend_from_slice(&[0x21, 0xF9, 0x04, packed]);
    out.extend_from_slice(&delay.to_le_bytes());
    out.push(transparent.unwrap_or(0));
    out.push(0x00);
}

fn push_app_ext(out: &mut Vec<u8>, id: &[u8; 11], payload: &[u8], chunk: usize) {
    out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    out.extend_from_slice(id);
    push_sub_blocks(out, payload, chunk);
}

fn push_gif_frame(
    out: &mut Vec<u8>,
    left: u16,
    top: u16,
    w: u16,
    h: u16,
    interlaced: bool,
    lct: Option<&[[u8; 3]]>,
    min_code_size: u8,
    encoded: &[u8],
    chunk: usize,
) {
    out.push(0x2C);
    out.extend_from_slice(&left.to_le_bytes());
    out.extend_from_slice(&top.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    let mut packed = if interlaced { 0x40 } else { 0 };
    if let Some(pal) = lct {
        packed |= 0x80 | ((pal.len().trailing_zeros() as u8) - 1);
    }
    out.push(packed);
    if let Some(pal) = lct {
        for rgb in pal {
            out.extend_from_slice(rgb);
        }
    }
    out.push(min_code_size);
    push_sub_blocks(out, encoded, chunk);
}

#[test]
fn gif87a_and_gif89a_multiframe_extensions_and_interlace() {
    let limits = DecodeLimits::default();
    let gct = [[10, 20, 30], [200, 10, 20], [10, 200, 30], [250, 250, 0]];
    let lct = [[1, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12]];

    // GIF87a single frame.
    let mut g87 = Vec::new();
    push_gif_header(&mut g87, b"GIF87a", 2, 2, Some(&gct));
    let enc0 = lzw_encode_gif(&[0, 1, 2, 3], 2, false, true);
    push_gif_frame(&mut g87, 0, 0, 2, 2, false, None, 2, &enc0, 255);
    g87.push(0x3B);
    let (info87, fr87) = decode_first_frame_rgba8(&g87, limits).unwrap();
    assert_eq!(info87.version, GifVersion::Gif87a);
    assert_eq!(info87.repeat, Repeat::Finite(0));
    assert_eq!(fr87.pixels, vec![10, 20, 30, 255, 200, 10, 20, 255, 10, 200, 30, 255, 250, 250, 0, 255]);

    // GIF89a with NETSCAPE2.0 infinite, ICCRGBG1012 multi-sub-block, comment, plain-text GCE
    // reset, local color table, transparency, all 4 disposal modes, and interlace.
    let icc = prng_bytes(303, 700);
    let mut g89 = Vec::new();
    push_gif_header(&mut g89, b"GIF89a", 4, 4, Some(&gct));
    push_app_ext(&mut g89, b"NETSCAPE2.0", &[0x01, 0x00, 0x00], 3);
    push_app_ext(&mut g89, b"ICCRGBG1012", &icc, 200);
    // Comment extension
    g89.extend_from_slice(&[0x21, 0xFE]);
    push_sub_blocks(&mut g89, b"hello gif", 4);
    // GCE swallowed by Plain Text Extension (must NOT leak to frame 0).
    push_gce(&mut g89, 2, 99, Some(1));
    g89.extend_from_slice(&[0x21, 0x01, 12]);
    g89.extend_from_slice(&[0u8; 12]);
    push_sub_blocks(&mut g89, b"txt", 3);

    // Frame 0: no GCE (defaults), GCT.
    let mut f0_enc = lzw_encode_gif(&[1, 2, 3, 0], 2, false, true);
    f0_enc.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // extra trailing bytes after EOI
    push_gif_frame(&mut g89, 0, 0, 2, 2, false, None, 2, &f0_enc, 2);

    // Frame 1: LCT, transparent=2, dispose=Keep, delay=12 (120ms), missing trailing EOI.
    push_gce(&mut g89, 1, 12, Some(2));
    let f1_enc = lzw_encode_gif(&[0, 1, 2, 3], 2, false, false);
    push_gif_frame(&mut g89, 1, 2, 2, 2, false, Some(&lct), 2, &f1_enc, 1);

    // Frame 2: GCT again, dispose=Background, delay=5.
    push_gce(&mut g89, 2, 5, None);
    push_gif_frame(&mut g89, 0, 0, 1, 1, false, None, 2, &lzw_encode_gif(&[3], 2, false, true), 5);

    // Frame 3: dispose=Previous, transparent=0.
    push_gce(&mut g89, 3, 8, Some(0));
    push_gif_frame(&mut g89, 0, 0, 1, 1, false, None, 2, &lzw_encode_gif(&[0], 2, false, true), 5);
    g89.push(0x3B);

    let mut dec = GifDecoder::new(&g89, limits).unwrap();
    assert_eq!(dec.repeat(), Repeat::Infinite);
    assert_eq!(dec.icc_profile(), Some(icc.as_slice()));

    let mut reuse = Vec::new();
    let fi0 = dec.next_frame_into(&mut reuse).unwrap().unwrap();
    assert_eq!((fi0.dispose, fi0.delay, fi0.transparent), (DisposalMethod::None, 0, None));
    assert_eq!(reuse[0..4], [200, 10, 20, 255]);

    let fi1 = dec.next_frame_into(&mut reuse).unwrap().unwrap();
    assert_eq!((fi1.left, fi1.top, fi1.delay_ms(), fi1.dispose, fi1.transparent), (1, 2, 120, DisposalMethod::Keep, Some(2)));
    assert!(fi1.has_local_color_table);
    assert_eq!(reuse, vec![1, 2, 3, 255, 4, 5, 6, 255, 0, 0, 0, 0, 10, 11, 12, 255]);

    let fi2 = dec.next_frame_into(&mut reuse).unwrap().unwrap();
    assert_eq!(fi2.dispose, DisposalMethod::Background);
    assert_eq!(reuse, vec![250, 250, 0, 255]);

    let fi3 = dec.next_frame_into(&mut reuse).unwrap().unwrap();
    assert_eq!(fi3.dispose, DisposalMethod::Previous);
    assert_eq!(reuse, vec![0, 0, 0, 0]);
    assert!(dec.next_frame_into(&mut reuse).unwrap().is_none());

    // ANIMEXTS1.0 and ANIMEXTS2.0 finite repeat counts.
    for &(id, count) in &[(b"ANIMEXTS1.0", 3u16), (b"ANIMEXTS2.0", 9u16)] {
        let mut g = Vec::new();
        push_gif_header(&mut g, b"GIF89a", 1, 1, Some(&gct));
        let le = count.to_le_bytes();
        push_app_ext(&mut g, id, &[0x01, le[0], le[1]], 3);
        g.push(0x3B);
        assert_eq!(GifDecoder::new(&g, limits).unwrap().repeat(), Repeat::Finite(count));
    }

    // 4-pass interlacing across heights 1..=25.
    let pal256: Vec<[u8; 3]> = (0..256).map(|i| [i as u8, (255 - i) as u8, (i * 3) as u8]).collect();
    for h in [1u16, 2, 3, 4, 5, 7, 8, 9, 17, 25] {
        let w = 11u16;
        let linear = prng_bytes(u64::from(h) * 17, usize::from(w) * usize::from(h));
        let inter = interlace_indices(usize::from(w), usize::from(h), &linear);
        let mut g = Vec::new();
        push_gif_header(&mut g, b"GIF89a", w, h, Some(&pal256));
        let enc = lzw_encode_gif(&inter, 8, false, true);
        push_gif_frame(&mut g, 0, 0, w, h, true, None, 8, &enc, 19);
        g.push(0x3B);
        let (_, fr) = decode_first_frame_rgba8(&g, limits).unwrap();
        assert!(fr.info.interlaced);
        let expected: Vec<u8> = linear.iter().flat_map(|&i| {
            let [r, g, b] = pal256[usize::from(i)];
            [r, g, b, 255]
        }).collect();
        assert_eq!(fr.pixels, expected, "gif interlace {w}x{h}");
    }
}

#[test]
fn gif_lzw_full_table_kwkwk_clear_and_deferred_clear() {
    let limits = DecodeLimits::default();
    let pal256: Vec<[u8; 3]> = (0..256).map(|i| [i as u8, i as u8, i as u8]).collect();
    // Large incompressible stream easily exceeds 4096 LZW codes -> tests 9..=12 bit growth,
    // dictionary-full clear reset (defer_clear=false), AND deferred clear (defer_clear=true).
    let (w, h) = (120u16, 100u16);
    let mut data = prng_bytes(0xBEEF, usize::from(w) * usize::from(h));
    // Splice long constant runs to heavily trigger the KwKwK (`code == next_code`) case.
    for b in &mut data[500..900] {
        *b = 7;
    }
    for &defer_clear in &[false, true] {
        for &mcs in &[2u8, 4, 8] {
            let mask = ((1u16 << mcs) - 1) as u8;
            let masked: Vec<u8> = data.iter().map(|&b| b & mask).collect();
            let mut g = Vec::new();
            push_gif_header(&mut g, b"GIF89a", w, h, Some(&pal256));
            let enc = lzw_encode_gif(&masked, mcs, defer_clear, true);
            push_gif_frame(&mut g, 0, 0, w, h, false, None, mcs, &enc, 255);
            g.push(0x3B);
            let (_, fr) = decode_first_frame_rgba8(&g, limits).unwrap();
            for (i, &idx) in masked.iter().enumerate() {
                assert_eq!(fr.pixels[i * 4], idx, "defer={defer_clear} mcs={mcs} px={i}");
            }
        }
    }
}


#[test]
fn adversarial_gif_truncation_limits_and_bad_lzw() {
    let limits = DecodeLimits::default();
    let gct = [[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0]];

    assert_eq!(GifDecoder::new(b"GIF99a\x01\x00\x01\x00\x00\x00\x00", limits).unwrap_err(), CodecError::InvalidSignature);
    assert_eq!(GifDecoder::new(b"GIF89a\x00\x00\x01\x00\x00\x00\x00", limits).unwrap_err(), CodecError::InvalidDimensions);

    // Dimension & ICC limits.
    let mut bomb = Vec::new();
    push_gif_header(&mut bomb, b"GIF89a", 65535, 65535, Some(&gct));
    bomb.push(0x3B);
    assert!(matches!(GifDecoder::new(&bomb, limits), Err(CodecError::DimensionsExceeded { .. })));

    let mut icc_g = Vec::new();
    push_gif_header(&mut icc_g, b"GIF89a", 1, 1, Some(&gct));
    push_app_ext(&mut icc_g, b"ICCRGBG1012", &[1u8; 500], 200);
    icc_g.push(0x3B);
    assert!(matches!(
        GifDecoder::new(&icc_g, DecodeLimits::new(16, 16, 256, 128)),
        Err(CodecError::MemoryLimitExceeded { .. })
    ));

    // Missing both GCT and LCT.
    let mut no_pal = Vec::new();
    push_gif_header(&mut no_pal, b"GIF89a", 1, 1, None);
    push_gif_frame(&mut no_pal, 0, 0, 1, 1, false, None, 2, &lzw_encode_gif(&[0], 2, false, true), 5);
    no_pal.push(0x3B);
    assert_eq!(decode_first_frame_rgba8(&no_pal, limits).unwrap_err(), CodecError::InvalidPalette);

    // Invalid LZW min_code_size (0, 1, 9, 255).
    for mcs in [0u8, 1, 9, 255] {
        let mut g = Vec::new();
        push_gif_header(&mut g, b"GIF89a", 1, 1, Some(&gct));
        push_gif_frame(&mut g, 0, 0, 1, 1, false, None, mcs, &[0], 1);
        g.push(0x3B);
        assert_eq!(decode_first_frame_rgba8(&g, limits).unwrap_err(), CodecError::InvalidLzwCode);
    }

    // Corrupt LZW: `code == next_code` (6) immediately after `clear` (4) with no `prev_code`,
    // and out-of-range `code == 7 > next_code (6)`.
    for bad_code in [6u16, 7] {
        let mut bw = LsbWriter::new();
        bw.write(4, 3); // clear
        bw.write(bad_code, 3);
        let mut g = Vec::new();
        push_gif_header(&mut g, b"GIF89a", 2, 2, Some(&gct));
        push_gif_frame(&mut g, 0, 0, 2, 2, false, None, 2, &bw.finish(), 10);
        g.push(0x3B);
        assert_eq!(decode_first_frame_rgba8(&g, limits).unwrap_err(), CodecError::InvalidLzwCode);
    }

    // Truncated GIF at every byte prefix.
    let mut valid = Vec::new();
    push_gif_header(&mut valid, b"GIF89a", 2, 2, Some(&gct));
    push_gce(&mut valid, 1, 10, Some(0));
    push_gif_frame(&mut valid, 0, 0, 2, 2, false, None, 2, &lzw_encode_gif(&[0, 1, 2, 3], 2, false, true), 2);
    valid.push(0x3B);
    for cut in 0..valid.len() {
        let res = (|| -> Result<(), CodecError> {
            let mut d = GifDecoder::new(&valid[..cut], limits)?;
            while d.next_frame()?.is_some() {}
            Ok(())
        })();
        assert!(res.is_err(), "gif prefix {cut} must fail");
    }

    // Error Display / Error::source / std::io::Error conversion smoke check.
    #[cfg(feature = "std")]
    {
        let io_eof: std::io::Error = CodecError::UnexpectedEof.into();
        assert_eq!(io_eof.kind(), std::io::ErrorKind::UnexpectedEof);
        let io_oom: std::io::Error = CodecError::OutOfMemory.into();
        assert_eq!(io_oom.kind(), std::io::ErrorKind::OutOfMemory);
    }
    let def = CodecError::Deflate(rune_deflate::DeflateError::InvalidHeader);
    assert!(std::error::Error::source(&def).is_some());
    assert!(!def.to_string().is_empty());
}

#[test]
fn gif_frame_bounds_limits_and_lzw_exact_count_regressions() {
    let gct = [[0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255]];
    let lct8 = [[1, 2, 3]; 8];
    let limits = DecodeLimits::default();

    // P1 #1: Out-of-bounds and zero-sized GIF frame rects rejected before allocation.
    for (sw, sh, left, top, fw, fh) in [
        (4u16, 4u16, 3u16, 0u16, 2u16, 2u16),
        (4, 4, 0, 3, 2, 2),
        (4, 4, 4, 0, 1, 1),
        (4, 4, 0, 4, 1, 1),
        (4, 4, 0, 0, 0, 1),
        (4, 4, 0, 0, 1, 0),
        (u16::MAX, u16::MAX, u16::MAX, 0, 2, 1),
        (u16::MAX, u16::MAX, 0, u16::MAX, 1, 2),
    ] {
        let mut g = Vec::new();
        push_gif_header(&mut g, b"GIF89a", sw, sh, Some(&gct));
        let enc = lzw_encode_gif(&[0, 1], 2, false, true);
        push_gif_frame(&mut g, left, top, fw, fh, false, None, 2, &enc, 10);
        g.push(0x3B);
        let wide = DecodeLimits::new(u32::MAX, u32::MAX, u64::MAX, usize::MAX);
        assert_eq!(
            decode_first_frame_rgba8(&g, wide).unwrap_err(),
            CodecError::InvalidDimensions,
            "{sw}x{sh} rect ({left},{top}) {fw}x{fh}"
        );
    }

    // P2 #1: max_bytes strictly enforced on GCT, LCT, and LZW scratch (24 KiB).
    let mut g_gct = Vec::new();
    push_gif_header(&mut g_gct, b"GIF89a", 1, 1, Some(&gct)); // 12-byte GCT
    g_gct.push(0x3B);
    assert!(matches!(
        GifDecoder::new(&g_gct, DecodeLimits::new(16, 16, 256, 11)),
        Err(CodecError::MemoryLimitExceeded { needed: Some(12), max: 11 })
    ));

    let mut g_lct = Vec::new();
    push_gif_header(&mut g_lct, b"GIF89a", 1, 1, Some(&gct)); // 12-byte GCT
    push_gif_frame(&mut g_lct, 0, 0, 1, 1, false, Some(&lct8), 2, &lzw_encode_gif(&[0], 2, false, true), 10);
    g_lct.push(0x3B);
    assert!(matches!(
        decode_first_frame_rgba8(&g_lct, DecodeLimits::new(16, 16, 256, 20)),
        Err(CodecError::MemoryLimitExceeded { needed: Some(24), max: 20 })
    ));

    let mut g_1x1 = Vec::new();
    push_gif_header(&mut g_1x1, b"GIF89a", 1, 1, Some(&gct));
    push_gif_frame(&mut g_1x1, 0, 0, 1, 1, false, None, 2, &lzw_encode_gif(&[0], 2, false, true), 10);
    g_1x1.push(0x3B);
    assert!(matches!(
        decode_first_frame_rgba8(&g_1x1, DecodeLimits::new(16, 16, 256, 1024)),
        Err(CodecError::MemoryLimitExceeded { .. })
    ));

    // P2 #4: Truncated LZW (early EOI and omitted EOI) and excess decoded pixels (push_slice & KwKwK).
    // Use mcs=8 (9-bit codes) so byte-padding zero bits cannot synthesize an extra code when EOI is omitted.
    for emit_eoi in [true, false] {
        let mut g_short = Vec::new();
        push_gif_header(&mut g_short, b"GIF89a", 2, 2, Some(&gct));
        push_gif_frame(&mut g_short, 0, 0, 2, 2, false, None, 8, &lzw_encode_gif(&[0, 1, 2], 8, false, emit_eoi), 10);
        g_short.push(0x3B);
        assert_eq!(decode_first_frame_rgba8(&g_short, limits).unwrap_err(), CodecError::UnexpectedEof);
    }

    let mut g_over = Vec::new();
    push_gif_header(&mut g_over, b"GIF89a", 2, 2, Some(&gct));
    push_gif_frame(&mut g_over, 0, 0, 2, 2, false, None, 2, &lzw_encode_gif(&[0, 1, 2, 3, 0], 2, false, true), 10);
    g_over.push(0x3B);
    assert_eq!(decode_first_frame_rgba8(&g_over, limits).unwrap_err(), CodecError::TrailingData);

    // Excess pixel via KwKwK (`[0, 0, 0]` decodes to 3 pixels into a 2x1 frame).
    let mut g_kwkwk = Vec::new();
    push_gif_header(&mut g_kwkwk, b"GIF89a", 2, 1, Some(&gct));
    push_gif_frame(&mut g_kwkwk, 0, 0, 2, 1, false, None, 2, &lzw_encode_gif(&[0, 0, 0], 2, false, true), 10);
    g_kwkwk.push(0x3B);
    assert_eq!(decode_first_frame_rgba8(&g_kwkwk, limits).unwrap_err(), CodecError::TrailingData);
}

#[test]
fn gif_decoder_latches_frame_errors_and_skips_duplicate_icc_allocations() {
    let limits = DecodeLimits::default();
    let gct = [[0, 0, 0], [255, 0, 0]];

    // Invalid LZW min_code_size immediately before a trailer (0x3B) must latch instead of
    // returning Ok(None) on retry.
    let mut bad_lzw = Vec::new();
    push_gif_header(&mut bad_lzw, b"GIF89a", 1, 1, Some(&gct));
    bad_lzw.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 9, 0x3B]);
    let mut dec = GifDecoder::new(&bad_lzw, limits).unwrap();
    let mut buf = Vec::new();
    assert_eq!(dec.next_frame_into(&mut buf).unwrap_err(), CodecError::InvalidLzwCode);
    buf.extend_from_slice(&[7, 8]);
    let saved = buf.clone();
    assert_eq!(dec.next_frame_into(&mut buf).unwrap_err(), CodecError::InvalidLzwCode);
    assert_eq!(buf, saved);
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidLzwCode);

    // Out-of-bounds frame descriptor immediately before a trailer byte latches InvalidDimensions.
    let mut bad_dim = Vec::new();
    push_gif_header(&mut bad_dim, b"GIF89a", 1, 1, Some(&gct));
    bad_dim.extend_from_slice(&[0x2C, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0x3B]);
    let mut dec = GifDecoder::new(&bad_dim, limits).unwrap();
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidDimensions);
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidDimensions);

    // Missing palette latches InvalidPalette across retries.
    let mut no_pal = Vec::new();
    push_gif_header(&mut no_pal, b"GIF89a", 1, 1, None);
    push_gif_frame(&mut no_pal, 0, 0, 1, 1, false, None, 2, &lzw_encode_gif(&[0], 2, false, true), 5);
    no_pal.push(0x3B);
    let mut dec = GifDecoder::new(&no_pal, limits).unwrap();
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidPalette);
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidPalette);

    // Malformed GCE after a valid frame whose block-size byte is 0x3B latches InvalidChunk.
    let mut bad_gce = Vec::new();
    push_gif_header(&mut bad_gce, b"GIF89a", 1, 1, Some(&gct));
    push_gif_frame(&mut bad_gce, 0, 0, 1, 1, false, None, 2, &lzw_encode_gif(&[1], 2, false, true), 5);
    bad_gce.extend_from_slice(&[0x21, 0xF9, 0x3B, 0, 0, 0, 0, 0]);
    let mut dec = GifDecoder::new(&bad_gce, limits).unwrap();
    let frame = dec.next_frame().unwrap().unwrap();
    assert_eq!(frame.pixels, [255, 0, 0, 255]);
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidChunk);
    assert_eq!(dec.next_frame().unwrap_err(), CodecError::InvalidChunk);

    // Duplicate ICCRGBG1012 is skipped without allocating or charging max_bytes, keeping the first
    // non-empty profile (while an earlier empty ICCRGBG1012 still yields to it).
    let first_icc = prng_bytes(707, 16);
    let dup_icc = vec![0xAAu8; 512];
    let mut dup_g = Vec::new();
    push_gif_header(&mut dup_g, b"GIF89a", 1, 1, Some(&gct));
    push_app_ext(&mut dup_g, b"ICCRGBG1012", &[], 1);
    push_app_ext(&mut dup_g, b"ICCRGBG1012", &first_icc, 16);
    push_app_ext(&mut dup_g, b"ICCRGBG1012", &dup_icc, 200);
    dup_g.push(0x3B);
    let tight = DecodeLimits::new(16, 16, 256, 64);
    let mut dec = GifDecoder::new(&dup_g, tight).unwrap();
    assert_eq!(dec.icc_profile(), Some(first_icc.as_slice()));
    assert!(dec.next_frame().unwrap().is_none());

    // Duplicate ICCRGBG1012 still validates sub-block framing and terminator bytes.
    let mut trunc_dup = Vec::new();
    push_gif_header(&mut trunc_dup, b"GIF89a", 1, 1, Some(&gct));
    push_app_ext(&mut trunc_dup, b"ICCRGBG1012", &first_icc, 16);
    trunc_dup.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    trunc_dup.extend_from_slice(b"ICCRGBG1012");
    trunc_dup.extend_from_slice(&[4, 1, 2]);
    assert_eq!(GifDecoder::new(&trunc_dup, tight).unwrap_err(), CodecError::UnexpectedEof);
    trunc_dup.extend_from_slice(&[3, 4]);
    assert_eq!(GifDecoder::new(&trunc_dup, tight).unwrap_err(), CodecError::UnexpectedEof);
}
