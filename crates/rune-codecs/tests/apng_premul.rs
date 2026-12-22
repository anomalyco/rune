//! Integration tests for in-place premultiplied RGBA8 PNG decoding and reusable APNG buffers.

use std::sync::Arc;

use rune_codecs::png::{
    ApngDecoder, BlendOp, DisposeOp, EncodeOptions, FilterStrategy, FrameControl,
    OwnedApngDecoder, PNG_SIGNATURE, PngStreamReader, decode_premultiplied_rgba8, decode_rgba8,
    encode_rgba8_with_options,
};
use rune_codecs::{AlphaMode, CodecError, DecodeLimits, premultiply_rgba8};
use rune_deflate::{Crc32, DeflateError, compress_zlib};

fn make_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 12);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let mut crc = Crc32::new();
    crc.update(&kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    out
}

fn ihdr_payload(w: u32, h: u32, depth: u8, ct: u8, interlace: u8) -> [u8; 13] {
    let mut d = [0u8; 13];
    d[0..4].copy_from_slice(&w.to_be_bytes());
    d[4..8].copy_from_slice(&h.to_be_bytes());
    d[8] = depth;
    d[9] = ct;
    d[12] = interlace;
    d
}

fn fctl_payload(seq: u32, w: u32, h: u32, x: u32, y: u32) -> [u8; 26] {
    let mut d = [0u8; 26];
    d[0..4].copy_from_slice(&seq.to_be_bytes());
    d[4..8].copy_from_slice(&w.to_be_bytes());
    d[8..12].copy_from_slice(&h.to_be_bytes());
    d[12..16].copy_from_slice(&x.to_be_bytes());
    d[16..20].copy_from_slice(&y.to_be_bytes());
    d[20..22].copy_from_slice(&10u16.to_be_bytes());
    d[22..24].copy_from_slice(&100u16.to_be_bytes());
    d
}

fn build_png(ihdr: [u8; 13], idats: &[&[u8]]) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
    for part in idats {
        out.extend_from_slice(&make_chunk(*b"IDAT", part));
    }
    out.extend_from_slice(&make_chunk(*b"IEND", &[]));
    out
}

fn split_idat(png: &[u8], chunk_size: usize) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    let mut pos = 8usize;
    let mut idat = Vec::new();
    let mut tail = Vec::new();
    let mut in_idat = false;
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let kind = [png[pos + 4], png[pos + 5], png[pos + 6], png[pos + 7]];
        if &kind == b"IDAT" {
            in_idat = true;
            idat.extend_from_slice(&png[pos + 8..pos + 8 + len]);
        } else if in_idat {
            tail.extend_from_slice(&png[pos..pos + 12 + len]);
        } else {
            out.extend_from_slice(&png[pos..pos + 12 + len]);
        }
        pos += 12 + len;
    }
    for part in idat.chunks(chunk_size.max(1)) {
        out.extend_from_slice(&make_chunk(*b"IDAT", part));
    }
    out.extend_from_slice(&tail);
    out
}

fn prng_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed | 1;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        out.push((s >> 56) as u8);
    }
    out
}

/// Encodes rows using `FilterStrategy::Up` (`2`) so row 0 reads the prior-row predictor directly.
fn filter_up_rows(raw: &[u8], row_bytes: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(h * (row_bytes + 1));
    for y in 0..h {
        out.push(2);
        let row = &raw[y * row_bytes..(y + 1) * row_bytes];
        if y == 0 {
            out.extend_from_slice(row);
        } else {
            let prev = &raw[(y - 1) * row_bytes..y * row_bytes];
            for (&c, &p) in row.iter().zip(prev) {
                out.push(c.wrapping_sub(p));
            }
        }
    }
    out
}

/// Encodes byte-aligned pixels (`bpp` bytes/px) into Adam7 passes filtered with `Up` (`2`).
fn filter_adam7_up(raw: &[u8], w: u32, h: u32, bpp: usize) -> Vec<u8> {
    const X0: [u32; 7] = [0, 4, 0, 2, 0, 1, 0];
    const Y0: [u32; 7] = [0, 0, 4, 0, 2, 0, 1];
    const DX: [u32; 7] = [8, 8, 4, 4, 2, 2, 1];
    const DY: [u32; 7] = [8, 8, 8, 4, 4, 2, 2];
    let mut out = Vec::new();
    for pass in 0..7 {
        if w <= X0[pass] || h <= Y0[pass] {
            continue;
        }
        let pw = (w - 1 - X0[pass]) / DX[pass] + 1;
        let ph = (h - 1 - Y0[pass]) / DY[pass] + 1;
        let prb = (pw as usize) * bpp;
        let mut pass_buf = Vec::with_capacity((ph as usize) * prb);
        for py in 0..ph {
            let sy = (Y0[pass] + py * DY[pass]) as usize;
            for px in 0..pw {
                let sx = (X0[pass] + px * DX[pass]) as usize;
                let off = (sy * (w as usize) + sx) * bpp;
                pass_buf.extend_from_slice(&raw[off..off + bpp]);
            }
        }
        out.extend_from_slice(&filter_up_rows(&pass_buf, prb, ph as usize));
    }
    out
}

fn push_fdat(apng: &mut Vec<u8>, seq: u32, payload: &[u8]) {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.extend_from_slice(&seq.to_be_bytes());
    body.extend_from_slice(payload);
    apng.extend_from_slice(&make_chunk(*b"fdAT", &body));
}

fn round_u16_to_u8(v: u16) -> u8 {
    ((u32::from(v) + 128) / 257) as u8
}

#[test]
fn premultiplied_rgba8_matches_straight_and_stream_across_window_boundary() {
    let limits = DecodeLimits::default();
    let cases: &[(u32, u32, &[FilterStrategy])] = &[
        (1, 1, &[FilterStrategy::None, FilterStrategy::Up, FilterStrategy::Paeth]),
        (1, 17, &[FilterStrategy::None, FilterStrategy::Sub, FilterStrategy::Up, FilterStrategy::Average, FilterStrategy::Paeth]),
        (7, 5, &[FilterStrategy::None, FilterStrategy::Sub, FilterStrategy::Up, FilterStrategy::Average, FilterStrategy::Paeth, FilterStrategy::Adaptive]),
        // 90x90 RGBA8: expected_raw = 32,490 <= 32,768 (just below the 32 KiB window).
        (90, 90, &[FilterStrategy::None, FilterStrategy::Up, FilterStrategy::Paeth]),
        // 64x128 RGBA8: expected_raw = 32,896 > 32,768 (just above the 32 KiB window).
        (64, 128, &[FilterStrategy::None, FilterStrategy::Sub, FilterStrategy::Up, FilterStrategy::Paeth, FilterStrategy::Adaptive]),
        (128, 128, &[FilterStrategy::Adaptive]),
    ];

    for &(w, h, filters) in cases {
        let mut rgba = prng_bytes(u64::from(w) * 131 + u64::from(h) * 17, (w * h * 4) as usize);
        // Pin edge alphas (0 with non-zero RGB, 1, 127, 128, 254, 255) on the first row/pixels.
        let edge_alphas = [0u8, 1, 127, 128, 254, 255];
        for (i, &a) in edge_alphas.iter().enumerate() {
            if i * 4 + 3 < rgba.len() {
                rgba[i * 4] = 255;
                rgba[i * 4 + 1] = 129;
                rgba[i * 4 + 2] = 1;
                rgba[i * 4 + 3] = a;
            }
        }
        let mut expected = rgba.clone();
        premultiply_rgba8(&mut expected);
        for &filter in filters {
            let opts = EncodeOptions { compression: 1, filter, ..EncodeOptions::default() };
            let png = encode_rgba8_with_options(w, h, &rgba, &opts).unwrap();
            assert_eq!(decode_rgba8(&png, limits).unwrap().pixels, rgba, "{w}x{h} {filter:?}");
            assert_eq!(decode_premultiplied_rgba8(&png, limits).unwrap().pixels, expected, "{w}x{h} {filter:?}");
        }
    }

    // Exhaustive 256x256 (c, a) coverage (expected_raw = 262,400 > 32 KiB), single and split IDAT.
    let mut full = Vec::with_capacity(256 * 256 * 4);
    for a in 0u16..256 {
        for c in 0u16..256 {
            let cb = c as u8;
            full.extend_from_slice(&[cb, cb ^ 0x55, cb.wrapping_mul(3), a as u8]);
        }
    }
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::Paeth, ..EncodeOptions::default() };
    let png = encode_rgba8_with_options(256, 256, &full, &opts).unwrap();
    let split = split_idat(&png, 1024);
    let mut expected = full;
    premultiply_rgba8(&mut expected);

    let mut sr = PngStreamReader::new(&png, limits).unwrap();
    let mut streamed = Vec::with_capacity(expected.len());
    let mut row = vec![0u8; 256 * 4];
    while sr.next_row_rgba8(AlphaMode::Premultiplied, &mut row).unwrap() {
        streamed.extend_from_slice(&row);
    }
    assert_eq!(streamed, expected);
    assert_eq!(decode_premultiplied_rgba8(&png, limits).unwrap().pixels, expected);
    assert_eq!(decode_premultiplied_rgba8(&split, limits).unwrap().pixels, expected);

    // Exact DecodeLimits::max_bytes boundary on the in-place premultiplied path (out_len + h).
    let expected_raw = 256 * 256 * 4 + 256;
    assert_eq!(
        decode_premultiplied_rgba8(&png, DecodeLimits::new(256, 256, 65_536, expected_raw - 1)).unwrap_err(),
        CodecError::MemoryLimitExceeded { needed: Some(expected_raw), max: expected_raw - 1 }
    );
    assert_eq!(
        decode_premultiplied_rgba8(&png, DecodeLimits::new(256, 256, 65_536, expected_raw)).unwrap().pixels,
        expected
    );
}

#[test]
fn premultiplied_rgba8_rejects_corrupt_streams_above_window() {
    let limits = DecodeLimits::default();
    let ihdr = ihdr_payload(64, 128, 8, 6, 0);
    let raw_len = 64 * 128 * 4 + 128;
    let ok_z = compress_zlib(&vec![0u8; raw_len], 1);
    let short_z = compress_zlib(&vec![0u8; raw_len - 1], 1);
    let over_z = compress_zlib(&vec![0u8; raw_len + 1], 0);
    let mut trail_z = ok_z.clone();
    trail_z.push(0x00);
    let mut bad_adler = ok_z.clone();
    *bad_adler.last_mut().unwrap() ^= 0xff;
    let over_err = CodecError::MemoryLimitExceeded { needed: Some(raw_len + 1), max: raw_len };
    for (z, expected) in [
        (&ok_z[..ok_z.len() - 1], CodecError::UnexpectedEof),
        (short_z.as_slice(), CodecError::UnexpectedEof),
        (over_z.as_slice(), over_err),
        (trail_z.as_slice(), CodecError::TrailingData),
        (bad_adler.as_slice(), CodecError::Deflate(DeflateError::ChecksumMismatch)),
    ] {
        let (a, b) = z.split_at(z.len() / 2);
        assert_eq!(decode_premultiplied_rgba8(&build_png(ihdr, &[z]), limits).unwrap_err(), expected);
        assert_eq!(decode_premultiplied_rgba8(&build_png(ihdr, &[a, b]), limits).unwrap_err(), expected);
    }
    assert_eq!(decode_premultiplied_rgba8(&build_png(ihdr, &[&[]]), limits).unwrap_err(), CodecError::UnexpectedEof);
    assert_eq!(decode_premultiplied_rgba8(&build_png(ihdr, &[&ok_z, &[0]]), limits).unwrap_err(), CodecError::TrailingData);
}

#[test]
fn apng_next_frame_into_reuses_allocation_and_matches_next_frame() {
    let limits = DecodeLimits::default();
    let f0 = prng_bytes(11, 16 * 16 * 4);
    let f1 = prng_bytes(22, 16 * 16 * 4);
    let f2 = prng_bytes(33, 6 * 7 * 4);
    let f3 = prng_bytes(44, 16 * 16 * 4);
    let z0 = compress_zlib(&filter_up_rows(&f0, 16 * 4, 16), 1);
    let z1 = compress_zlib(&filter_up_rows(&f1, 16 * 4, 16), 1);
    let z2 = compress_zlib(&filter_up_rows(&f2, 6 * 4, 7), 1);
    let z3 = compress_zlib(&filter_up_rows(&f3, 16 * 4, 16), 1);
    let mid = z3.len() / 2;

    let mut apng = PNG_SIGNATURE.to_vec();
    apng.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(16, 16, 8, 6, 0)));
    apng.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 4, 0, 0, 0, 2]));
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 16, 16, 0, 0)));
    apng.extend_from_slice(&make_chunk(*b"IDAT", &z0));
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(1, 16, 16, 0, 0)));
    push_fdat(&mut apng, 2, &z1);
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(3, 6, 7, 3, 4)));
    push_fdat(&mut apng, 4, &z2);
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(5, 16, 16, 0, 0)));
    push_fdat(&mut apng, 6, &z3[..mid]);
    push_fdat(&mut apng, 7, &[]);
    apng.extend_from_slice(&make_chunk(*b"tEXt", b"k\0v"));
    push_fdat(&mut apng, 8, &z3[mid..]);
    apng.extend_from_slice(&make_chunk(*b"IEND", &[]));

    let modes = [AlphaMode::Straight, AlphaMode::Premultiplied, AlphaMode::Premultiplied, AlphaMode::Premultiplied];
    let mut ref_dec = ApngDecoder::new(&apng, limits).unwrap();
    let expected_frames: Vec<_> = modes.iter().map(|&m| ref_dec.next_frame(m).unwrap().unwrap()).collect();
    assert!(ref_dec.next_frame(AlphaMode::Straight).unwrap().is_none());

    // Borrowed ApngDecoder: same allocation across equal-size and smaller sub-frames (no shrink).
    let mut dec = ApngDecoder::new(&apng, limits).unwrap();
    let mut out = Vec::new();
    let mut base_ptr = core::ptr::null();
    let mut base_cap = 0usize;
    for (i, (&mode, exp)) in modes.iter().zip(&expected_frames).enumerate() {
        let fc = dec.next_frame_into(mode, &mut out).unwrap().unwrap();
        assert_eq!(fc, exp.control);
        assert_eq!(out, exp.pixels);
        if i == 0 {
            base_ptr = out.as_ptr();
            base_cap = out.capacity();
            assert!(!base_ptr.is_null());
        } else {
            assert_eq!(out.as_ptr(), base_ptr, "frame {i} reallocated");
            assert_eq!(out.capacity(), base_cap, "frame {i} changed capacity");
        }
    }
    let final_snap = out.clone();
    assert!(dec.next_frame_into(AlphaMode::Straight, &mut out).unwrap().is_none());
    assert_eq!(out, final_snap);

    // OwnedApngDecoder<Arc<[u8]>> matches and reuses the same allocation across frames.
    let shared: Arc<[u8]> = Arc::from(apng.as_slice());
    let mut owned = OwnedApngDecoder::new(Arc::clone(&shared), limits).unwrap();
    assert!(!format!("{owned:?}").is_empty());
    let mut owned_out = Vec::new();
    for (i, (&mode, exp)) in modes.iter().zip(&expected_frames).enumerate() {
        let fc = owned.next_frame_into(mode, &mut owned_out).unwrap().unwrap();
        assert_eq!(fc, exp.control);
        assert_eq!(owned_out, exp.pixels);
        if i == 0 {
            base_ptr = owned_out.as_ptr();
            base_cap = owned_out.capacity();
        } else {
            assert_eq!(owned_out.as_ptr(), base_ptr);
            assert_eq!(owned_out.capacity(), base_cap);
        }
    }
    assert!(owned.next_frame_into(AlphaMode::Premultiplied, &mut owned_out).unwrap().is_none());

    // Thumbnail-only IDAT with small-then-large-then-large growth and steady reuse.
    let thumb = vec![0u8; 16 * 16 * 4];
    let small = prng_bytes(55, 4 * 4 * 4);
    let big0 = prng_bytes(66, 16 * 16 * 4);
    let big1 = prng_bytes(77, 16 * 16 * 4);
    let mut grow = PNG_SIGNATURE.to_vec();
    grow.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(16, 16, 8, 6, 0)));
    grow.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 3, 0, 0, 0, 0]));
    grow.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&filter_up_rows(&thumb, 64, 16), 1)));
    grow.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 4, 4, 1, 2)));
    push_fdat(&mut grow, 1, &compress_zlib(&filter_up_rows(&small, 16, 4), 1));
    grow.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(2, 16, 16, 0, 0)));
    push_fdat(&mut grow, 3, &compress_zlib(&filter_up_rows(&big0, 64, 16), 1));
    grow.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(4, 16, 16, 0, 0)));
    push_fdat(&mut grow, 5, &compress_zlib(&filter_up_rows(&big1, 64, 16), 1));
    grow.extend_from_slice(&make_chunk(*b"IEND", &[]));

    let mut gdec = OwnedApngDecoder::new(grow, limits).unwrap();
    let mut gout = Vec::new();
    let fc0 = gdec.next_frame_into(AlphaMode::Straight, &mut gout).unwrap().unwrap();
    assert_eq!(fc0, FrameControl {
        sequence_number: 0, width: 4, height: 4, x_offset: 1, y_offset: 2,
        delay_num: 10, delay_den: 100, dispose_op: DisposeOp::None, blend_op: BlendOp::Source,
    });
    assert_eq!(gout, small);
    assert!(gdec.next_frame_into(AlphaMode::Premultiplied, &mut gout).unwrap().is_some());
    let big_ptr = gout.as_ptr();
    let big_cap = gout.capacity();
    let mut exp_big1 = big1;
    premultiply_rgba8(&mut exp_big1);
    assert!(gdec.next_frame_into(AlphaMode::Premultiplied, &mut gout).unwrap().is_some());
    assert_eq!(gout.as_ptr(), big_ptr);
    assert_eq!(gout.capacity(), big_cap);
    assert_eq!(gout, exp_big1);

    // > 32 KiB non-interlaced RGBA8 APNG (100x100, expected_raw = 40,100) reuses allocation.
    let (h0, h1) = (prng_bytes(81, 100 * 100 * 4), prng_bytes(82, 100 * 100 * 4));
    let mut wide = PNG_SIGNATURE.to_vec();
    wide.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(100, 100, 8, 6, 0)));
    wide.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
    wide.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 100, 100, 0, 0)));
    wide.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&filter_up_rows(&h0, 400, 100), 1)));
    wide.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(1, 100, 100, 0, 0)));
    push_fdat(&mut wide, 2, &compress_zlib(&filter_up_rows(&h1, 400, 100), 1));
    wide.extend_from_slice(&make_chunk(*b"IEND", &[]));
    let mut wdec = OwnedApngDecoder::new(wide, limits).unwrap();
    let mut wout = Vec::new();
    let mut exp_h0 = h0;
    let mut exp_h1 = h1;
    premultiply_rgba8(&mut exp_h0);
    premultiply_rgba8(&mut exp_h1);
    assert!(wdec.next_frame_into(AlphaMode::Premultiplied, &mut wout).unwrap().is_some());
    assert_eq!(wout, exp_h0);
    let (wptr, wcap) = (wout.as_ptr(), wout.capacity());
    assert!(wdec.next_frame_into(AlphaMode::Premultiplied, &mut wout).unwrap().is_some());
    assert_eq!(wout.as_ptr(), wptr);
    assert_eq!(wout.capacity(), wcap);
    assert_eq!(wout, exp_h1);
}

#[test]
fn apng_next_frame_into_enforces_max_bytes_with_prereserved_buffer_and_clears_on_error() {
    let thumb = vec![0u8; 8 * 8 * 4];
    let f0 = prng_bytes(88, 4 * 4 * 4);
    let f1 = prng_bytes(99, 8 * 8 * 4);
    let mut apng = PNG_SIGNATURE.to_vec();
    apng.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(8, 8, 8, 6, 0)));
    apng.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
    apng.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&filter_up_rows(&thumb, 32, 8), 1)));
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 4, 4, 0, 0)));
    push_fdat(&mut apng, 1, &compress_zlib(&filter_up_rows(&f0, 16, 4), 1));
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(2, 8, 8, 0, 0)));
    push_fdat(&mut apng, 3, &compress_zlib(&filter_up_rows(&f1, 32, 8), 1));
    apng.extend_from_slice(&make_chunk(*b"IEND", &[]));

    // Pre-reserved buffer far exceeds max_bytes; both out_len (64) and expected_raw (68) must fail.
    for (max_bytes, needed) in [(63usize, 64usize), (67, 68)] {
        let limits = DecodeLimits::new(8, 8, 64, max_bytes);
        let mut out = vec![0xAAu8; 4096];
        let cap = out.capacity();
        let mut dec = ApngDecoder::new(&apng, limits).unwrap();
        assert_eq!(
            dec.next_frame_into(AlphaMode::Premultiplied, &mut out).unwrap_err(),
            CodecError::MemoryLimitExceeded { needed: Some(needed), max: max_bytes }
        );
        assert!(out.is_empty());
        assert_eq!(out.capacity(), cap);
        // Error stays latched and clears any caller-added sentinel bytes.
        out.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(
            dec.next_frame_into(AlphaMode::Straight, &mut out).unwrap_err(),
            CodecError::MemoryLimitExceeded { needed: Some(needed), max: max_bytes }
        );
        assert!(out.is_empty());

        let mut odec = OwnedApngDecoder::new(apng.as_slice(), limits).unwrap();
        out.extend_from_slice(&[9, 9, 9, 9]);
        assert_eq!(
            odec.next_frame_into(AlphaMode::Straight, &mut out).unwrap_err(),
            CodecError::MemoryLimitExceeded { needed: Some(needed), max: max_bytes }
        );
        assert!(out.is_empty());
    }

    // Frame 0 fits at max_bytes = 68; frame 1 (256 B) exceeds it and clears frame 0 bytes.
    let mut out = Vec::with_capacity(4096);
    let ptr = out.as_ptr();
    let mut dec = ApngDecoder::new(&apng, DecodeLimits::new(8, 8, 64, 68)).unwrap();
    assert!(dec.next_frame_into(AlphaMode::Straight, &mut out).unwrap().is_some());
    assert_eq!(out, f0);
    assert_eq!(out.as_ptr(), ptr);
    assert_eq!(
        dec.next_frame_into(AlphaMode::Straight, &mut out).unwrap_err(),
        CodecError::MemoryLimitExceeded { needed: Some(256), max: 68 }
    );
    assert!(out.is_empty());
    assert_eq!(out.as_ptr(), ptr);

    // Corrupt filter on frame 1 also clears stale frame 0 bytes and latches.
    let mut bad_raw = filter_up_rows(&f0, 16, 4);
    bad_raw[17] = 9;
    let mut bad = PNG_SIGNATURE.to_vec();
    bad.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(4, 4, 8, 6, 0)));
    bad.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
    bad.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 4, 4, 0, 0)));
    bad.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&filter_up_rows(&f0, 16, 4), 1)));
    bad.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(1, 4, 4, 0, 0)));
    push_fdat(&mut bad, 2, &compress_zlib(&bad_raw, 1));
    bad.extend_from_slice(&make_chunk(*b"IEND", &[]));

    let mut bdec = ApngDecoder::new(&bad, DecodeLimits::default()).unwrap();
    let mut bout = Vec::new();
    assert!(bdec.next_frame_into(AlphaMode::Premultiplied, &mut bout).unwrap().is_some());
    assert!(!bout.is_empty());
    assert_eq!(bdec.next_frame_into(AlphaMode::Premultiplied, &mut bout).unwrap_err(), CodecError::InvalidFilter(9));
    assert!(bout.is_empty());
    assert_eq!(bdec.next_frame_into(AlphaMode::Premultiplied, &mut bout).unwrap_err(), CodecError::InvalidFilter(9));
}

#[test]
fn apng_row_pump_scratch_isolates_prev_row_across_frames() {
    let limits = DecodeLimits::default();

    let build_two_frame = |ihdr: [u8; 13], z0: &[u8], z1: &[u8]| -> Vec<u8> {
        let w = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]);
        let h = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
        let mut d = PNG_SIGNATURE.to_vec();
        d.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
        d.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
        d.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, w, h, 0, 0)));
        d.extend_from_slice(&make_chunk(*b"IDAT", z0));
        d.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(1, w, h, 0, 0)));
        push_fdat(&mut d, 2, z1);
        d.extend_from_slice(&make_chunk(*b"IEND", &[]));
        d
    };

    // 1. Narrow RGB8 (expand_tail_rows path): frame 0 = 0xA5, frame 1 filtered with Up.
    let (r0, r1) = (vec![0xA5u8; 8 * 4 * 3], prng_bytes(201, 8 * 4 * 3));
    let rgb_apng = build_two_frame(
        ihdr_payload(8, 4, 8, 2, 0),
        &compress_zlib(&filter_up_rows(&r0, 24, 4), 1),
        &compress_zlib(&filter_up_rows(&r1, 24, 4), 1),
    );
    let mut out = Vec::new();
    let mut dec = ApngDecoder::new(&rgb_apng, limits).unwrap();
    assert!(dec.next_frame_into(AlphaMode::Straight, &mut out).unwrap().is_some());
    let ptr = out.as_ptr();
    assert!(dec.next_frame_into(AlphaMode::Straight, &mut out).unwrap().is_some());
    assert_eq!(out.as_ptr(), ptr);
    let exp_rgb: Vec<u8> = r1.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
    assert_eq!(out, exp_rgb);

    // 2. Wide RGBA16: both buffered (8x4 <= 32 KiB) and streamed (64x80 = 41,040 B > 32 KiB).
    for (w, h, seed) in [(8u32, 4u32, 301u64), (64, 80, 302)] {
        let len = (w as usize) * (h as usize) * 8;
        let a0 = vec![0xCCu8; len];
        let a1 = prng_bytes(seed, len);
        let apng = build_two_frame(
            ihdr_payload(w, h, 16, 6, 0),
            &compress_zlib(&filter_up_rows(&a0, (w as usize) * 8, h as usize), 1),
            &compress_zlib(&filter_up_rows(&a1, (w as usize) * 8, h as usize), 1),
        );
        let mut exp: Vec<u8> = a1
            .chunks_exact(2)
            .map(|c| round_u16_to_u8(u16::from_be_bytes([c[0], c[1]])))
            .collect();
        premultiply_rgba8(&mut exp);
        let mut buf = Vec::new();
        let mut odec = OwnedApngDecoder::new(apng, limits).unwrap();
        assert!(odec.next_frame_into(AlphaMode::Premultiplied, &mut buf).unwrap().is_some());
        let p0 = buf.as_ptr();
        assert!(odec.next_frame_into(AlphaMode::Premultiplied, &mut buf).unwrap().is_some());
        assert_eq!(buf.as_ptr(), p0);
        assert_eq!(buf, exp);
    }

    // 3. Adam7 RGBA8: both buffered (9x9 <= 32 KiB) and streamed (100x100 > 32 KiB).
    for (w, h, seed) in [(9u32, 9u32, 401u64), (100, 100, 402)] {
        let len = (w as usize) * (h as usize) * 4;
        let a0 = vec![0x7Eu8; len];
        let a1 = prng_bytes(seed, len);
        let apng = build_two_frame(
            ihdr_payload(w, h, 8, 6, 1),
            &compress_zlib(&filter_adam7_up(&a0, w, h, 4), 1),
            &compress_zlib(&filter_adam7_up(&a1, w, h, 4), 1),
        );
        let mut exp = a1;
        premultiply_rgba8(&mut exp);
        let mut buf = Vec::new();
        let mut d = ApngDecoder::new(&apng, limits).unwrap();
        assert!(d.next_frame_into(AlphaMode::Straight, &mut buf).unwrap().is_some());
        let p0 = buf.as_ptr();
        assert!(d.next_frame_into(AlphaMode::Premultiplied, &mut buf).unwrap().is_some());
        assert_eq!(buf.as_ptr(), p0);
        assert_eq!(buf, exp);
    }
}
