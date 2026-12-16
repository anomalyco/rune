//! Regression tests covering review findings (P1 & P2) for `rune-webp`.

use rune_webp::{
    AlphaMode, AnimDecoder, DecodeLimits, WebpError, decode_info, decode_premul_rgba8,
    decode_rgb8, decode_rgb8_into, decode_rgba8,
};

use super::{
    BitWriter, encode_vp8l_flat_rgba, encode_vp8l_solid_payload, make_anmf, make_vp8l_chunk,
    make_vp8x, unhex, vectors::VEC_VP8_SOLID, wrap_riff, write_subimage_single,
};

/// P1-3: `SubtractGreen` on `0xFFFF_FFFF` must wrap per channel without debug-mode `u32` overflow.
#[test]
fn vp8l_subtract_green_0xffffffff_wraps_without_overflow() {
    let mut bw = BitWriter::default();
    bw.write_bit(true); // transform
    bw.write(2, 2); // SubtractGreen
    bw.write_bit(false); // end transforms
    bw.write_bit(false); // no cache
    bw.write_bit(false); // no meta
    bw.write_simple_1(255); // green
    bw.write_simple_1(255); // red
    bw.write_simple_1(255); // blue
    bw.write_simple_1(255); // alpha
    bw.write_simple_1(0); // dist
    let webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(1, 1, true, &bw.finish()))]);
    let dec = decode_rgba8(&webp, DecodeLimits::default()).unwrap();
    assert_eq!(dec.pixels, [254, 255, 254, 255]);
}

/// P2-2: `max_chunks` is enforced container-wide across `VP8X`, top-level chunks, and `ANMF` sub-chunks.
#[test]
fn container_wide_chunk_budget_counts_vp8x_and_anmf_subchunks() {
    let px = make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(1, 2, 3, 255));
    // Still extended: VP8X (1) + JUNK (2) + JUNK (3) + VP8L (4) = 4 chunks.
    let still = wrap_riff(&[
        (b"VP8X", &make_vp8x(0, 2, 2)),
        (b"JUNK", b"aa"),
        (b"JUNK", b"bb"),
        (b"VP8L", &px),
    ]);
    assert_eq!(
        decode_info(&still, DecodeLimits::default().with_max_chunks(3)),
        Err(WebpError::TooManyChunks { max: 3 })
    );
    assert!(decode_info(&still, DecodeLimits::default().with_max_chunks(4)).is_ok());

    // Animated: VP8X (1) + ANIM (2) + ANMF (3) + sub-chunks JUNK (4), JUNK (5), VP8L (6) = 6 chunks.
    let frame = make_anmf(0, 0, 2, 2, 50, true, false, &[
        (b"JUNK", b"aa"),
        (b"JUNK", b"bb"),
        (b"VP8L", &px),
    ]);
    let anim = wrap_riff(&[
        (b"VP8X", &make_vp8x(1 << 1, 2, 2)),
        (b"ANIM", &[0; 6]),
        (b"ANMF", &frame),
    ]);
    let lim5 = DecodeLimits::default().with_max_chunks(5);
    let mut dec5 = AnimDecoder::new(&anim, lim5).unwrap();
    assert_eq!(dec5.next_frame(), Some(Err(WebpError::TooManyChunks { max: 5 })));
    assert_eq!(decode_rgba8(&anim, lim5), Err(WebpError::TooManyChunks { max: 5 }));

    let lim6 = DecodeLimits::default().with_max_chunks(6);
    let mut dec6 = AnimDecoder::new(&anim, lim6).unwrap();
    assert!(dec6.next_frame().unwrap().is_ok());
    assert!(decode_rgba8(&anim, lim6).is_ok());
}

/// P2-3: Odd-length RIFF chunks require a trailing `0x00` pad byte (missing or nonzero rejected).
#[test]
fn odd_length_chunk_padding_is_strictly_validated() {
    let lim = DecodeLimits::default();
    let mut px = make_vp8l_chunk(1, 1, false, &encode_vp8l_solid_payload(9, 8, 7, 255));
    if px.len() % 2 == 0 {
        px.push(0); // make VP8L payload odd
    }
    // Missing trailing pad byte inside RIFF size.
    let mut missing = b"RIFF".to_vec();
    let body_len = 4 + 8 + px.len();
    missing.extend_from_slice(&(body_len as u32).to_le_bytes());
    missing.extend_from_slice(b"WEBP");
    missing.extend_from_slice(b"VP8L");
    missing.extend_from_slice(&(px.len() as u32).to_le_bytes());
    missing.extend_from_slice(&px);
    assert_eq!(decode_info(&missing, lim), Err(WebpError::UnexpectedEof));

    // Non-zero trailing pad byte.
    let mut nonzero = wrap_riff(&[(b"VP8L", &px)]);
    *nonzero.last_mut().unwrap() = 0x01;
    assert_eq!(decode_info(&nonzero, lim), Err(WebpError::InvalidChunk));

    // Valid zero trailing pad byte.
    let valid = wrap_riff(&[(b"VP8L", &px)]);
    assert_eq!(decode_rgba8(&valid, lim).unwrap().pixels, [9, 8, 7, 255]);
}

/// P2-4: `VP8X` accepts chunks of length `>= 10` (ignoring trailing extension bytes) and rejects `< 10`.
#[test]
fn vp8x_accepts_trailing_extension_bytes() {
    let lim = DecodeLimits::default();
    let px = make_vp8l_chunk(1, 1, false, &encode_vp8l_solid_payload(11, 22, 33, 255));
    let mut vp8x12 = make_vp8x(0, 1, 1).to_vec();
    vp8x12.extend_from_slice(&[0xaa, 0xbb]);
    let webp = wrap_riff(&[(b"VP8X", &vp8x12), (b"VP8L", &px)]);
    assert_eq!(decode_rgba8(&webp, lim).unwrap().pixels, [11, 22, 33, 255]);
}

/// P2-5: Invisible VP8 keyframes (`show_frame == 0`) are rejected cleanly.
#[test]
fn vp8_invisible_keyframe_is_rejected() {
    let mut solid = unhex(VEC_VP8_SOLID);
    let vp8_len = u32::from_le_bytes(solid[16..20].try_into().unwrap()) as usize;
    let payload = &mut solid[20..20 + vp8_len];
    assert_ne!(payload[0] & (1 << 4), 0);
    payload[0] &= !(1 << 4); // clear show_frame
    let webp = wrap_riff(&[(b"VP8 ", payload)]);
    assert_eq!(decode_info(&webp, DecodeLimits::default()), Err(WebpError::UnsupportedFormat));
}

/// P2-1 & P2-8: `read_frame_into` preserves state on `InvalidBufferLength` and transitions to `Done`
/// after a decode error; `decode_rgba8` on animated WebP with metadata returns frame 0 and metadata.
#[test]
fn anim_read_frame_into_error_transitions_to_done_and_no_clone_first_frame() {
    let lim = DecodeLimits::default();
    let bad_vp8l = make_vp8l_chunk(2, 2, true, &[]); // truncated payload (header valid, body empty)
    let good_vp8l = make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(10, 200, 30, 255));
    let f0 = make_anmf(0, 0, 2, 2, 100, true, false, &[(b"VP8L", &bad_vp8l)]);
    let f1 = make_anmf(0, 0, 2, 2, 100, true, false, &[(b"VP8L", &good_vp8l)]);
    let webp = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 2, 2)),
        (b"ANIM", &[0, 0, 0, 255, 0, 0]),
        (b"ANMF", &f0),
        (b"ANMF", &f1),
    ]);

    let mut dec = AnimDecoder::new(&webp, lim).unwrap();
    // Caller-provided short buffer must NOT poison decoder state.
    let mut short = [0u8; 4];
    assert_eq!(
        dec.read_frame_into(&mut short, AlphaMode::Straight),
        Err(WebpError::InvalidBufferLength { expected: 16, actual: 4 })
    );
    // Corrupt frame 0 fails and enters terminal Done state.
    let mut dst = [0u8; 16];
    assert!(dec.read_frame_into(&mut dst, AlphaMode::Straight).is_err());
    // Subsequent call must return Ok(None), NOT skip to frame 1.
    assert_eq!(dec.read_frame_into(&mut dst, AlphaMode::Straight), Ok(None));

    // P2-1: animated WebP with ICCP + EXIF and partial sub-frame 0 over background.
    let sub = make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(200, 0, 0, 128));
    let pf0 = make_anmf(2, 0, 2, 2, 50, false, false, &[(b"VP8L", &sub)]);
    let with_meta = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 5) | (1 << 4) | (1 << 3) | (1 << 1), 4, 2)),
        (b"ICCP", b"ICCPDATA"),
        (b"ANIM", &[0, 0, 0, 255, 1, 0]),
        (b"ANMF", &pf0),
        (b"EXIF", b"EXIFDATA"),
    ]);
    let got = decode_rgba8(&with_meta, lim).unwrap();
    assert_eq!(got.info.icc_profile.as_deref(), Some(b"ICCPDATA".as_slice()));
    assert_eq!(got.info.exif.as_deref(), Some(b"EXIFDATA".as_slice()));
    assert_eq!(&got.pixels[0..4], &[0, 0, 0, 255]); // untouched background
    assert!((got.pixels[2 * 4] as i32 - 100).abs() <= 1); // blended over black background
}

/// Large headers with truncated payloads or under-supplied meta-prefix group tables fail during
/// header validation before allocating large pixel buffers or canvases, while preserving
/// `MemoryLimitExceeded` and `InvalidBufferLength` precedence.
#[test]
fn truncated_large_headers_and_meta_groups_fail_before_large_allocations() {
    let def = DecodeLimits::default();
    let unlim = DecodeLimits::unlimited();

    // 1. Truncated large VP8L payloads (empty and 1-byte) fail before allocating output pixels.
    let vp8l_empty_8k = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(8_192, 8_192, true, &[]))]);
    let vp8l_short_16k = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(16_384, 16_384, false, &[0]))]);
    assert_eq!(decode_info(&vp8l_empty_8k, def).unwrap().dimensions(), (8_192, 8_192));
    assert_eq!(decode_rgba8(&vp8l_empty_8k, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_premul_rgba8(&vp8l_empty_8k, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgb8(&vp8l_empty_8k, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgba8(&vp8l_short_16k, unlim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgb8(&vp8l_short_16k, unlim), Err(WebpError::UnexpectedEof));

    // Tight byte budgets keep MemoryLimitExceeded precedence over truncated payloads.
    let tight = DecodeLimits::new(16_384, 16_384, 16_384 * 16_384, 1_024);
    assert!(matches!(decode_rgba8(&vp8l_empty_8k, tight), Err(WebpError::MemoryLimitExceeded { .. })));
    assert!(matches!(decode_rgb8(&vp8l_empty_8k, tight), Err(WebpError::MemoryLimitExceeded { .. })));

    // 2. Truncated predictor and meta-prefix sub-image headers on a large VP8L image.
    let mut bw_pred = BitWriter::default();
    bw_pred.write_bit(true); // transform present
    bw_pred.write(0, 2); // Predictor
    bw_pred.write(0, 3); // size_bits = 2 (4096x4096 sub-image)
    let vp8l_pred = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(16_384, 16_384, false, &bw_pred.finish()))]);
    assert_eq!(decode_rgba8(&vp8l_pred, unlim), Err(WebpError::UnexpectedEof));

    let mut bw_meta_sub = BitWriter::default();
    bw_meta_sub.write_bit(false); // no transforms
    bw_meta_sub.write_bit(false); // no color cache
    bw_meta_sub.write_bit(true); // meta-prefix image present
    bw_meta_sub.write(0, 3); // huffman_bits = 2 (4096x4096 meta-image)
    let vp8l_meta_sub =
        wrap_riff(&[(b"VP8L", &make_vp8l_chunk(16_384, 16_384, false, &bw_meta_sub.finish()))]);
    assert_eq!(decode_rgba8(&vp8l_meta_sub, unlim), Err(WebpError::UnexpectedEof));

    // 3. Meta-prefix image requesting 65,536 groups with no group payload:
    //    tight budget reports MemoryLimitExceeded; sufficient budget reports UnexpectedEof.
    let mut bw_groups = BitWriter::default();
    bw_groups.write_bit(false); // no transforms
    bw_groups.write_bit(false); // no color cache
    bw_groups.write_bit(true); // meta-prefix image present
    bw_groups.write(0, 3); // huffman_bits = 2 (1x1 meta-image for 4x4)
    write_subimage_single(&mut bw_groups, 0xff, 0xff, 0, 255); // max group index = 65,535
    let vp8l_groups = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(4, 4, false, &bw_groups.finish()))]);
    assert!(matches!(
        decode_rgba8(&vp8l_groups, DecodeLimits::new(64, 64, 4_096, 65_536)),
        Err(WebpError::MemoryLimitExceeded { .. })
    ));
    assert_eq!(decode_rgba8(&vp8l_groups, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgba8(&vp8l_groups, unlim), Err(WebpError::UnexpectedEof));

    // 4. Truncated large VP8 keyframe (valid 10-byte header + 2-byte first partition, no token data).
    let make_trunc_vp8 = |w: u16, h: u16| -> Vec<u8> {
        let mut chunk = [0u8; 12];
        chunk[0] = (2 << 5) | (1 << 4); // keyframe, version 0, show_frame = 1, first_part_size = 2
        chunk[3..6].copy_from_slice(&[0x9d, 0x01, 0x2a]);
        chunk[6..8].copy_from_slice(&w.to_le_bytes());
        chunk[8..10].copy_from_slice(&h.to_le_bytes());
        wrap_riff(&[(b"VP8 ", &chunk)])
    };
    let vp8_8k = make_trunc_vp8(8_192, 8_192);
    let vp8_16k = make_trunc_vp8(16_383, 16_383);
    assert_eq!(decode_info(&vp8_8k, def).unwrap().dimensions(), (8_192, 8_192));
    assert_eq!(decode_rgba8(&vp8_8k, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgb8(&vp8_8k, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgba8(&vp8_16k, unlim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgb8(&vp8_16k, unlim), Err(WebpError::UnexpectedEof));

    // 5. Large animated canvases with truncated frame 0 (full-canvas and 1x1 partial sub-frame).
    let bad_full = make_vp8l_chunk(8_192, 8_192, true, &[]);
    let anim_full = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 8_192, 8_192)),
        (b"ANIM", &[0, 0, 0, 255, 0, 0]),
        (b"ANMF", &make_anmf(0, 0, 8_192, 8_192, 40, true, false, &[(b"VP8L", &bad_full)])),
    ]);
    assert_eq!(decode_rgba8(&anim_full, def), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgb8(&anim_full, def), Err(WebpError::UnexpectedEof));
    let mut dec_raw = AnimDecoder::new(&anim_full, def).unwrap();
    assert_eq!(dec_raw.next_frame(), Some(Err(WebpError::UnexpectedEof)));
    assert_eq!(dec_raw.next_frame(), None);

    let bad_tiny = make_vp8l_chunk(1, 1, true, &[]);
    let anim_tiny = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 16_384, 16_384)),
        (b"ANIM", &[0, 0, 0, 255, 0, 0]),
        (b"ANMF", &make_anmf(0, 0, 1, 1, 40, false, false, &[(b"VP8L", &bad_tiny)])),
    ]);
    assert_eq!(decode_rgba8(&anim_tiny, unlim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgb8(&anim_tiny, unlim), Err(WebpError::UnexpectedEof));
    let mut dec_comp = AnimDecoder::new(&anim_tiny, unlim).unwrap();
    assert_eq!(
        dec_comp.read_frame_into(&mut [0u8; 4], AlphaMode::Straight),
        Err(WebpError::InvalidBufferLength { expected: 16_384 * 16_384 * 4, actual: 4 })
    );
    assert_eq!(dec_comp.next_composited(AlphaMode::Premultiplied), Some(Err(WebpError::UnexpectedEof)));
    assert_eq!(dec_comp.next_composited(AlphaMode::Straight), None);

    // 6. Direct VP8L RGB8 unpacking and growing ANMF sub-frame reuse (2x2 -> 4x4).
    let solid_vp8l =
        wrap_riff(&[(b"VP8L", &make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(12, 34, 56, 200)))]);
    assert_eq!(decode_rgb8(&solid_vp8l, def).unwrap().pixels, [12, 34, 56].repeat(4));
    let mut rgb_dst = [0u8; 12];
    decode_rgb8_into(&solid_vp8l, &mut rgb_dst, def).unwrap();
    assert_eq!(rgb_dst, [12, 34, 56, 12, 34, 56, 12, 34, 56, 12, 34, 56]);
    assert!(matches!(
        decode_rgb8(&solid_vp8l, DecodeLimits::new(16, 16, 256, 12)),
        Err(WebpError::MemoryLimitExceeded { .. })
    ));

    // 16x16 multi-color direct VP8L RGB8 decode under a tight 8 KiB budget (allocating and into).
    let mut rgba16 = Vec::with_capacity(16 * 16 * 4);
    let mut expected_rgb16 = Vec::with_capacity(16 * 16 * 3);
    for i in 0u32..(16 * 16) {
        let r = (i * 17) as u8;
        let g = (i * 43 + 11) as u8;
        let b = (i * 97 + 200) as u8;
        let a = (i * 13) as u8;
        rgba16.extend_from_slice(&[r, g, b, a]);
        expected_rgb16.extend_from_slice(&[r, g, b]);
    }
    let vp8l_16 = encode_vp8l_flat_rgba(16, 16, &rgba16);
    let lim_rgb16 = DecodeLimits::new(16, 16, 256, 8 * 1024);
    let dec_rgb16 = decode_rgb8(&vp8l_16, lim_rgb16).unwrap();
    assert_eq!(dec_rgb16.info.dimensions(), (16, 16));
    assert_eq!(dec_rgb16.pixels, expected_rgb16);
    let mut rgb16_dst = [0u8; 16 * 16 * 3];
    decode_rgb8_into(&vp8l_16, &mut rgb16_dst, lim_rgb16).unwrap();
    assert_eq!(rgb16_dst.as_slice(), expected_rgb16.as_slice());

    let f0 = make_anmf(
        0,
        0,
        2,
        2,
        20,
        true,
        false,
        &[(b"VP8L", &make_vp8l_chunk(2, 2, true, &encode_vp8l_solid_payload(255, 0, 0, 255)))],
    );
    let f1 = make_anmf(
        0,
        0,
        4,
        4,
        20,
        true,
        false,
        &[(b"VP8L", &make_vp8l_chunk(4, 4, true, &encode_vp8l_solid_payload(0, 0, 255, 255)))],
    );
    let anim_grow = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 4, 4)),
        (b"ANIM", &[0, 0, 0, 255, 0, 0]),
        (b"ANMF", &f0),
        (b"ANMF", &f1),
    ]);
    let rgb_anim = decode_rgb8(&anim_grow, def).unwrap();
    assert_eq!(&rgb_anim.pixels[0..6], &[255, 0, 0, 255, 0, 0]);
    assert_eq!(&rgb_anim.pixels[6..12], &[0, 0, 0, 0, 0, 0]);
    let mut dec_grow = AnimDecoder::new(&anim_grow, def).unwrap();
    assert_eq!(
        dec_grow.read_frame_into(&mut [0u8; 8], AlphaMode::Straight),
        Err(WebpError::InvalidBufferLength { expected: 64, actual: 8 })
    );
    assert_eq!(&dec_grow.next_composited(AlphaMode::Straight).unwrap().unwrap().pixels[0..4], &[255, 0, 0, 255]);
    assert_eq!(dec_grow.next_composited(AlphaMode::Straight).unwrap().unwrap().pixels, [0, 0, 255, 255].repeat(16));
    assert!(dec_grow.next_composited(AlphaMode::Straight).is_none());

    // Canvas byte-limit failure in read_frame_into transitions to terminal Done state.
    let mut dec_lim = AnimDecoder::new(&anim_grow, DecodeLimits::new(4, 4, 16, 63)).unwrap();
    let mut dst_lim = [0u8; 64];
    assert_eq!(
        dec_lim.read_frame_into(&mut dst_lim, AlphaMode::Straight),
        Err(WebpError::MemoryLimitExceeded { needed: Some(64), max: 63 })
    );
    assert_eq!(dec_lim.read_frame_into(&mut dst_lim, AlphaMode::Straight), Ok(None));
    assert_eq!(dec_lim.next_composited(AlphaMode::Straight), None);
    assert_eq!(dec_lim.next_frame(), None);
}