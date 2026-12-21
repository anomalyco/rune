//! Regression tests covering review findings (P1 & P2) for `rune-webp`.

use rune_webp::{
    AlphaMode, AnimDecoder, DecodeLimits, WebpError, decode_first_frame_rgba8, decode_info,
    decode_premul_rgba8, decode_premul_rgba8_into, decode_rgb8, decode_rgb8_into,
    decode_rgb8_pixels, decode_rgba8, decode_rgba8_into, decode_rgba8_pixels, premultiply_channel,
};

use super::{
    BitWriter, encode_vp8l_flat_rgba, encode_vp8l_solid_payload, make_anmf, make_vp8l_chunk,
    make_vp8l_flat_payload_from_rgba, make_vp8x, unhex,
    vectors::{VEC_VP8_GRAD_ODD, VEC_VP8_SOLID},
    wrap_riff, write_subimage_flat, write_subimage_single,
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

/// Multi-partition `VP8 ` keyframes ignore empty partitions past `mb_h` and defer empty active
/// partitions when `mb_no_skip_coeff` is set, while still rejecting empty active partitions before
/// plane allocation when `mb_no_skip_coeff` is clear or when a non-skipped macroblock reads one.
#[test]
fn vp8_multipartition_unused_and_all_skipped_empty_partitions_decode() {
    let def = DecodeLimits::default();
    let unlim = DecodeLimits::unlimited();
    // Minimal 2-partition (log2_parts = 1) VP8 partition-0 payloads: seg = 0, lf_level = 0,
    // lf_delta = 0, y_ac_qi = 0, no quant deltas, no coeff-prob updates, DC_PRED for Y/UV.
    // 1 MB, mb_no_skip_coeff = false:
    let p0_no_skip: &[u8] = &[0, 1, 0, 0, 0, 13, 192];
    // 2 MBs, mb_no_skip_coeff = true (prob_skip_false = 128), skip flags per row:
    let p0_skip_ft: &[u8] = &[0, 1, 0, 0, 0, 36, 71, 174, 0];
    let p0_skip_tf: &[u8] = &[0, 1, 0, 0, 0, 36, 83, 32, 0];
    let p0_skip_tt: &[u8] = &[0, 1, 0, 0, 0, 36, 83, 174, 0];
    // All-EOB token partition for one DC_PRED macroblock (Y2 + 16 Y + 4 U + 4 V).
    let eob: &[u8] = &[0, 0, 0, 0];

    let make_vp8_2part = |w: u16, h: u16, part0: &[u8], tok0: &[u8], tok1: &[u8]| -> Vec<u8> {
        let mut chunk = Vec::with_capacity(10 + part0.len() + 3 + tok0.len() + tok1.len());
        let tag = ((part0.len() as u32) << 5) | (1 << 4);
        chunk.extend_from_slice(&tag.to_le_bytes()[..3]);
        chunk.extend_from_slice(&[0x9d, 0x01, 0x2a]);
        chunk.extend_from_slice(&w.to_le_bytes());
        chunk.extend_from_slice(&h.to_le_bytes());
        chunk.extend_from_slice(part0);
        chunk.extend_from_slice(&(tok0.len() as u32).to_le_bytes()[..3]);
        chunk.extend_from_slice(tok0);
        chunk.extend_from_slice(tok1);
        wrap_riff(&[(b"VP8 ", &chunk)])
    };

    // DC_PRED with no borders or residuals yields Y=U=V=128 -> BT.601 RGB = 130.
    let gray_16x16 = [130u8, 130, 130, 255].repeat(16 * 16);
    let gray_16x32 = [130u8, 130, 130, 255].repeat(16 * 32);

    // 16x16 (mb_h = 1): partition 1 is unused and may be empty even without mb_no_skip_coeff.
    let unused = decode_rgba8(&make_vp8_2part(16, 16, p0_no_skip, eob, &[]), def).unwrap();
    assert_eq!(unused.info.dimensions(), (16, 16));
    assert_eq!(unused.pixels, gray_16x16);

    // Empty active partition without mb_no_skip_coeff fails immediately (including huge frames).
    assert_eq!(
        decode_rgba8(&make_vp8_2part(16, 16, p0_no_skip, &[], eob), def),
        Err(WebpError::UnexpectedEof)
    );
    assert_eq!(
        decode_rgba8(&make_vp8_2part(16, 32, p0_no_skip, eob, &[]), def),
        Err(WebpError::UnexpectedEof)
    );
    assert_eq!(
        decode_rgba8(&make_vp8_2part(16_383, 16_383, p0_no_skip, eob, &[]), unlim),
        Err(WebpError::UnexpectedEof)
    );
    assert_eq!(
        decode_rgba8(&make_vp8_2part(16_383, 16_383, p0_no_skip, &[], &[]), unlim),
        Err(WebpError::UnexpectedEof)
    );

    // 16x32 (mb_h = 2) with mb_no_skip_coeff = true: all-skipped partitions may be empty.
    let empty: &[u8] = &[];
    for (part0, tok0, tok1) in [
        (p0_skip_ft, eob, empty),
        (p0_skip_tf, empty, eob),
        (p0_skip_tt, empty, empty),
    ] {
        let dec = decode_rgba8(&make_vp8_2part(16, 32, part0, tok0, tok1), def).unwrap();
        assert_eq!(dec.info.dimensions(), (16, 32));
        assert_eq!(dec.pixels, gray_16x32);
    }

    // Reading a non-skipped macroblock from an empty partition returns UnexpectedEof.
    assert_eq!(
        decode_rgba8(&make_vp8_2part(16, 32, p0_skip_ft, &[], &[]), def),
        Err(WebpError::UnexpectedEof)
    );
    assert_eq!(
        decode_rgba8(&make_vp8_2part(16, 32, p0_skip_tf, &[], &[]), def),
        Err(WebpError::UnexpectedEof)
    );
}

/// Simple `VP8 ` and `VP8L` containers drain trailing RIFF chunks through the shared chunk
/// budget, skipping unknown chunks while rejecting truncated chunks, bad odd padding, and
/// duplicate or extended/animation WebP chunks.
#[test]
fn simple_webp_validates_trailing_chunks_budget_padding_and_duplicates() {
    let lim = DecodeLimits::default();
    let solid_vp8 = unhex(VEC_VP8_SOLID);
    let vp8_len = u32::from_le_bytes(solid_vp8[16..20].try_into().unwrap()) as usize;
    let vp8_payload = &solid_vp8[20..20 + vp8_len];
    let vp8l_payload = make_vp8l_chunk(1, 1, false, &encode_vp8l_solid_payload(5, 6, 7, 255));

    let build_raw_tail = |first_cc: &[u8; 4], first_pay: &[u8], tail: &[u8]| -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        body.extend_from_slice(first_cc);
        body.extend_from_slice(&(first_pay.len() as u32).to_le_bytes());
        body.extend_from_slice(first_pay);
        if first_pay.len() & 1 == 1 {
            body.push(0);
        }
        body.extend_from_slice(tail);
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    };

    for (first_cc, first_pay) in [(b"VP8 ", vp8_payload), (b"VP8L", vp8l_payload.as_slice())] {
        let with_unknown = wrap_riff(&[(first_cc, first_pay), (b"JUNK", b"ab"), (b"SKIP", b"xyz")]);
        let info = decode_info(&with_unknown, lim.with_max_chunks(3)).unwrap();
        assert!(info.icc_profile.is_none());
        assert!(info.exif.is_none());
        assert!(decode_rgba8(&with_unknown, lim.with_max_chunks(3)).is_ok());

        // Trailing chunks count toward max_chunks (1 image chunk + 2 unknown chunks = 3).
        assert_eq!(
            decode_info(&with_unknown, lim.with_max_chunks(2)),
            Err(WebpError::TooManyChunks { max: 2 })
        );
        assert_eq!(
            decode_rgba8(&with_unknown, lim.with_max_chunks(2)),
            Err(WebpError::TooManyChunks { max: 2 })
        );

        let bad_tails: [(&[u8], WebpError); 4] = [
            (b"JUNK\x01\x00\x00\x00x", WebpError::UnexpectedEof),
            (b"JUNK\x01\x00\x00\x00x\x01", WebpError::InvalidChunk),
            (b"JUNK\x00\x00", WebpError::UnexpectedEof),
            (b"JUNK\x04\x00\x00\x00ab", WebpError::UnexpectedEof),
        ];
        for (tail, expected) in bad_tails {
            let raw = build_raw_tail(first_cc, first_pay, tail);
            assert_eq!(decode_info(&raw, lim), Err(expected));
            assert_eq!(decode_rgba8(&raw, lim), Err(expected));
        }

        for forbidden in [b"VP8 ", b"VP8L", b"VP8X", b"ALPH", b"ANIM", b"ANMF"] {
            let dup = wrap_riff(&[(first_cc, first_pay), (forbidden, b"abcd")]);
            assert_eq!(decode_info(&dup, lim), Err(WebpError::InvalidChunk));
            assert_eq!(decode_rgba8(&dup, lim), Err(WebpError::InvalidChunk));
        }

        // Forbidden chunks appearing after a valid unknown chunk are still rejected.
        let after_junk = wrap_riff(&[(first_cc, first_pay), (b"JUNK", b"ab"), (b"ALPH", b"abcd")]);
        assert_eq!(decode_info(&after_junk, lim), Err(WebpError::InvalidChunk));
    }

    let with_junk_vp8l = wrap_riff(&[(b"VP8L", &vp8l_payload), (b"JUNK", b"z")]);
    assert_eq!(decode_rgba8(&with_junk_vp8l, lim).unwrap().pixels, [5, 6, 7, 255]);
}

/// `ALPH` rejects non-zero reserved bits (7..=6) and preprocessing values above 1 with
/// `InvalidAlpha`, while continuing to accept preprocessing 0 and 1.
#[test]
fn alph_rejects_reserved_and_invalid_preprocessing_bits() {
    let lim = DecodeLimits::default();
    let solid_vp8 = unhex(VEC_VP8_SOLID);
    let vp8_len = u32::from_le_bytes(solid_vp8[16..20].try_into().unwrap()) as usize;
    let vp8_payload = &solid_vp8[20..20 + vp8_len];
    let vp8x = make_vp8x(1 << 4, 16, 16);

    for rsv in 0..=3u8 {
        for prep in 0..=3u8 {
            let mut alph = [200u8; 257];
            alph[0] = (rsv << 6) | (prep << 4);
            let webp = wrap_riff(&[(b"VP8X", &vp8x), (b"ALPH", &alph), (b"VP8 ", vp8_payload)]);
            if rsv != 0 || prep > 1 {
                assert_eq!(
                    decode_rgba8(&webp, lim),
                    Err(WebpError::InvalidAlpha),
                    "rsv={rsv} prep={prep}"
                );
            } else {
                let dec = decode_rgba8(&webp, lim).unwrap();
                assert!(dec.pixels.chunks_exact(4).all(|px| px[3] == 200), "rsv={rsv} prep={prep}");
            }
        }
    }

    // Invalid header flags fail with InvalidAlpha before unsupported compression or truncation.
    for bad in [&[0x22u8; 257][..], &[0x42u8; 257][..], &[0x40u8][..], &[0x30u8][..]] {
        let webp = wrap_riff(&[(b"VP8X", &vp8x), (b"ALPH", bad), (b"VP8 ", vp8_payload)]);
        assert_eq!(decode_rgba8(&webp, lim), Err(WebpError::InvalidAlpha));
    }
}

fn write_normal_2sym(bw: &mut BitWriter, alphabet_size: usize, s0: usize, s1: usize) {
    bw.write_bit(false); // normal canonical prefix code
    bw.write(0, 4); // num_cl = 4 (slots 17, 18, 0, 1)
    bw.write(0, 3); // cl[17] = 0
    bw.write(0, 3); // cl[18] = 0
    bw.write(1, 3); // cl[0] = 1 -> code 0
    bw.write(1, 3); // cl[1] = 1 -> code 1
    bw.write_bit(false); // use_max_symbol = false
    for sym in 0..alphabet_size {
        bw.write_bit(sym == s0 || sym == s1);
    }
}

/// Verifies direct-RGBA8 `VP8L` decoding across `ColorIndexing` (`bits = 0..=3`) with dirty output
/// buffers, overlapping and non-overlapping LZ77 backward copies (with and without a color cache),
/// `RGB8` chunk-boundary unpacking, in-place lossless `ALPH` green extraction, and error paths.
#[test]
fn vp8l_direct_rgba_color_indexing_dirty_dst_and_lz77_overlap() {
    let lim = DecodeLimits::default();

    // 1. ColorIndexing for all four bundling widths (bits = 3, 2, 1, 0), odd widths, multi-row,
    //    semi-transparent alpha, and out-of-range palette indices (-> [0, 0, 0, 0]).
    for &(w, h, table_size, width_bits) in
        &[(9u32, 3u32, 2usize, 3u32), (7, 3, 3, 2), (5, 3, 5, 1), (5, 3, 17, 0)]
    {
        let mut pal = Vec::with_capacity(table_size);
        for i in 0..table_size {
            pal.push([
                (i * 37 + 11) as u8,
                (i * 73 + 29) as u8,
                (i * 19 + 140) as u8,
                if i == 0 { 0 } else if i == 1 { 255 } else { (i * 53 + 40) as u8 },
            ]);
        }
        let mut delta = Vec::with_capacity(table_size * 4);
        delta.extend_from_slice(&pal[0]);
        for i in 1..table_size {
            for c in 0..4 {
                delta.push(pal[i][c].wrapping_sub(pal[i - 1][c]));
            }
        }
        let wu = w as usize;
        let hu = h as usize;
        let packed_w = wu.div_ceil(1usize << width_bits);
        let bpp = 8u32 >> width_bits;
        let mut packed_rgba = Vec::with_capacity(packed_w * hu * 4);
        let mut expected_rgba = Vec::with_capacity(wu * hu * 4);
        let mut expected_rgb = Vec::with_capacity(wu * hu * 3);
        let mut expected_premul = Vec::with_capacity(wu * hu * 4);
        let modulus = if width_bits == 3 { table_size } else { table_size + 1 };
        for y in 0..hu {
            let mut row_bytes = vec![0u8; packed_w];
            for x in 0..wu {
                let idx = (y * wu + x * 3 + 1) % modulus;
                let shift = ((x & ((1usize << width_bits) - 1)) as u32) * bpp;
                row_bytes[x >> width_bits] |= (idx as u8) << shift;
                let px = pal.get(idx).copied().unwrap_or([0; 4]);
                expected_rgba.extend_from_slice(&px);
                expected_rgb.extend_from_slice(&px[..3]);
                expected_premul.extend_from_slice(&[
                    premultiply_channel(px[0], px[3]),
                    premultiply_channel(px[1], px[3]),
                    premultiply_channel(px[2], px[3]),
                    px[3],
                ]);
            }
            for &g in &row_bytes {
                // Non-zero decoy R/B/A confirm only the green channel supplies palette indices.
                packed_rgba.extend_from_slice(&[0xfe, g, 0x01, 0x7f]);
            }
        }
        let mut bw = BitWriter::default();
        bw.write_bit(true); // transform present
        bw.write(3, 2); // ColorIndexing
        bw.write((table_size - 1) as u32, 8);
        write_subimage_flat(&mut bw, &delta);
        bw.write_bit(false); // end transforms
        bw.write_bit(false); // no cache
        bw.write_bit(false); // no meta
        bw.write_flat_group(280);
        for px in packed_rgba.chunks_exact(4) {
            bw.write_rev_u8(px[1]);
            bw.write_rev_u8(px[0]);
            bw.write_rev_u8(px[2]);
            bw.write_rev_u8(px[3]);
        }
        let webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(w, h, true, &bw.finish()))]);

        assert_eq!(decode_rgba8(&webp, lim).unwrap().pixels, expected_rgba, "bits={width_bits}");
        let mut dirty_rgba = vec![0xaau8; wu * hu * 4];
        decode_rgba8_into(&webp, &mut dirty_rgba, lim).unwrap();
        assert_eq!(dirty_rgba, expected_rgba, "dirty bits={width_bits}");
        let mut dirty_premul = vec![0xaau8; wu * hu * 4];
        decode_premul_rgba8_into(&webp, &mut dirty_premul, lim).unwrap();
        assert_eq!(dirty_premul, expected_premul, "premul bits={width_bits}");
        assert_eq!(decode_rgb8(&webp, lim).unwrap().pixels, expected_rgb, "rgb bits={width_bits}");
        let mut dirty_rgb = vec![0x55u8; wu * hu * 3];
        decode_rgb8_into(&webp, &mut dirty_rgb, lim).unwrap();
        assert_eq!(dirty_rgb, expected_rgb, "rgb_into bits={width_bits}");
    }

    // 2. RGB8 alloc unpacking across the 64-pixel stack-chunk boundary (70x2 = 140 pixels).
    let mut wide_rgba = Vec::with_capacity(140 * 4);
    let mut wide_rgb = Vec::with_capacity(140 * 3);
    for i in 0..140u32 {
        let px = [(i * 11) as u8, (i * 23 + 7) as u8, (i * 41 + 99) as u8, (i * 5) as u8];
        wide_rgba.extend_from_slice(&px);
        wide_rgb.extend_from_slice(&px[..3]);
    }
    let wide_webp = encode_vp8l_flat_rgba(70, 2, &wide_rgba);
    assert_eq!(decode_rgb8(&wide_webp, lim).unwrap().pixels, wide_rgb);

    // 3. LZ77 backward copies (dist = 1, 2, 3, 4, width - 1, width overlapping, plus non-overlapping)
    //    with both `cache_bits = 0` and `cache_bits = 2` on a 6x4 (24-pixel) frame.
    let lz_cases = [
        (1u8, 0u32, 0u32, 1usize, 262usize, 2u32, 3u32, 12usize),
        (4, 1, 1, 2, 262, 2, 3, 12),
        (7, 2, 1, 3, 262, 2, 3, 12),
        (8, 3, 7, 4, 262, 2, 3, 12),
        (3, 0, 0, 5, 262, 2, 3, 12),
        (0, 0, 0, 6, 262, 2, 3, 12),
        (0, 0, 0, 6, 259, 0, 0, 4),
    ];
    for &cache_bits in &[0u32, 2] {
        let green_size = 280 + if cache_bits > 0 { 1usize << cache_bits } else { 0 };
        for &(dist_sym, dist_eb, dist_extra, dist, len_sym, len_eb, len_extra, length) in &lz_cases
        {
            let lit_count = 24 - length;
            let mut expected = Vec::with_capacity(24);
            for i in 0..lit_count {
                expected.push([(i * 19 + 3) as u8, 10, (i * 29 + 5) as u8, (i * 17 + 200) as u8]);
            }
            for _ in 0..length {
                let px = expected[expected.len() - dist];
                expected.push(px);
            }
            let expected_bytes: Vec<u8> = expected.iter().copied().flatten().collect();

            let mut bw = BitWriter::default();
            bw.write_bit(false); // no transforms
            if cache_bits > 0 {
                bw.write_bit(true);
                bw.write(cache_bits, 4);
            } else {
                bw.write_bit(false);
            }
            bw.write_bit(false); // no meta
            write_normal_2sym(&mut bw, green_size, 10, len_sym);
            bw.write_normal_flat_256(256); // red
            bw.write_normal_flat_256(256); // blue
            bw.write_normal_flat_256(256); // alpha
            bw.write_simple_1(dist_sym);
            for &px in &expected[..lit_count] {
                bw.write_bit(false); // green literal 10
                bw.write_rev_u8(px[0]);
                bw.write_rev_u8(px[2]);
                bw.write_rev_u8(px[3]);
            }
            bw.write_bit(true); // length symbol
            if len_eb > 0 {
                bw.write(len_extra, len_eb);
            }
            if dist_eb > 0 {
                bw.write(dist_extra, dist_eb);
            }
            let webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(6, 4, true, &bw.finish()))]);
            assert_eq!(
                decode_rgba8(&webp, lim).unwrap().pixels,
                expected_bytes,
                "cache={cache_bits} dist={dist} len={length}"
            );
            let mut dirty = vec![0x99u8; 24 * 4];
            decode_rgba8_into(&webp, &mut dirty, lim).unwrap();
            assert_eq!(dirty, expected_bytes, "dirty cache={cache_bits} dist={dist} len={length}");
        }
    }

    // 4. Lossless `ALPH` (method = 1) in-place green-channel extraction with arbitrary values.
    let solid_vp8 = unhex(VEC_VP8_SOLID);
    let vp8_len = u32::from_le_bytes(solid_vp8[16..20].try_into().unwrap()) as usize;
    let vp8_payload = &solid_vp8[20..20 + vp8_len];
    let mut alpha_src = Vec::with_capacity(256 * 4);
    let mut alpha_exp = Vec::with_capacity(256);
    for i in 0..256usize {
        let a = ((i * 59 + 13) & 0xff) as u8;
        alpha_src.extend_from_slice(&[(i * 7) as u8, a, (i * 11) as u8, 255]);
        alpha_exp.push(a);
    }
    let mut alph_chunk = vec![1u8]; // compression = 1 (VP8L), filter = 0
    alph_chunk.extend_from_slice(&make_vp8l_flat_payload_from_rgba(&alpha_src));
    let alph_webp = wrap_riff(&[
        (b"VP8X", &make_vp8x(1 << 4, 16, 16)),
        (b"ALPH", &alph_chunk),
        (b"VP8 ", vp8_payload),
    ]);
    let alph_dec = decode_rgba8(&alph_webp, lim).unwrap();
    let got_alpha: Vec<u8> = alph_dec.pixels.chunks_exact(4).map(|p| p[3]).collect();
    assert_eq!(got_alpha, alpha_exp);

    // 5. Error case: LZ77 back-reference distance exceeding decoded prefix (`dist = 1` at `pos = 0`).
    let mut bw_oob = BitWriter::default();
    bw_oob.write_bit(false);
    bw_oob.write_bit(false);
    bw_oob.write_bit(false);
    write_normal_2sym(&mut bw_oob, 280, 10, 259);
    bw_oob.write_simple_1(0);
    bw_oob.write_simple_1(0);
    bw_oob.write_simple_1(255);
    bw_oob.write_simple_1(1); // dist = 1
    bw_oob.write_bit(true); // backref at pos = 0
    let oob_webp = wrap_riff(&[(b"VP8L", &make_vp8l_chunk(2, 2, false, &bw_oob.finish()))]);
    assert_eq!(decode_rgba8(&oob_webp, lim), Err(WebpError::InvalidBitstream));
}

fn filter_alpha_plane(alpha: &[u8], w: usize, h: usize, filter: u8) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let pred = match filter {
                0 => 0,
                1 if x > 0 => alpha[y * w + x - 1],
                1 if y > 0 => alpha[(y - 1) * w],
                1 | 2 | 3 if x == 0 && y == 0 => 0,
                2 if y > 0 => alpha[(y - 1) * w + x],
                2 | 3 if y == 0 => alpha[x - 1],
                3 if x == 0 => alpha[(y - 1) * w],
                3 => {
                    let (l, t, tl) = (
                        i32::from(alpha[y * w + x - 1]),
                        i32::from(alpha[(y - 1) * w + x]),
                        i32::from(alpha[(y - 1) * w + x - 1]),
                    );
                    (l + t - tl).clamp(0, 255) as u8
                }
                _ => unreachable!(),
            };
            out[y * w + x] = alpha[y * w + x].wrapping_sub(pred);
        }
    }
    out
}

fn make_vp8_gray_1mb(w: u16, h: u16) -> Vec<u8> {
    let (part0, eob): (&[u8], &[u8]) = (&[0, 1, 0, 0, 0, 13, 192], &[0, 0, 0, 0]);
    let mut chunk = Vec::with_capacity(13 + part0.len() + eob.len());
    chunk.extend_from_slice(&((((part0.len() as u32) << 5) | (1 << 4)).to_le_bytes())[..3]);
    chunk.extend_from_slice(&[0x9d, 0x01, 0x2a]);
    chunk.extend_from_slice(&w.to_le_bytes());
    chunk.extend_from_slice(&h.to_le_bytes());
    chunk.extend_from_slice(part0);
    chunk.extend_from_slice(&(eob.len() as u32).to_le_bytes()[..3]);
    chunk.extend_from_slice(eob);
    chunk
}

fn build_alph_chunk(alpha: &[u8], w: usize, h: usize, method: u8, filter: u8) -> Vec<u8> {
    let filtered = filter_alpha_plane(alpha, w, h, filter);
    let mut alph = vec![method | (filter << 2)];
    if method == 0 {
        alph.extend_from_slice(&filtered);
    } else {
        // Non-zero R/B/A noise verifies only green is extracted as alpha and scratch does not leak.
        let noise: Vec<u8> = filtered.iter().flat_map(|&g| [0xa5, g, 0x3c, 0x77]).collect();
        alph.extend_from_slice(&make_vp8l_flat_payload_from_rgba(&noise));
    }
    alph
}

/// In-place `ALPH` decode (raw and VP8L, all 4 RFC 9649 filters) matches standalone `VP8 ` RGB
/// plus the alpha plane on odd dimensions (`1x1`, `13x11`, real `17x13`) and preserves dirty-dst
/// overwrite, premultiplication, dimension-mismatch, and `VP8`-before-`ALPH` error precedence.
#[test]
fn inplace_alph_parity_odd_dims_filters_and_errors() {
    let lim = DecodeLimits::default();
    let grad = unhex(VEC_VP8_GRAD_ODD);
    let grad_len = u32::from_le_bytes(grad[16..20].try_into().unwrap()) as usize;
    let vp8_1 = make_vp8_gray_1mb(1, 1);
    let vp8_13 = make_vp8_gray_1mb(13, 11);
    for &(w, h, vp8) in &[(1u32, 1u32, vp8_1.as_slice()), (13, 11, vp8_13.as_slice()), (17, 13, &grad[20..20 + grad_len])] {
        let rgb = decode_rgb8(&wrap_riff(&[(b"VP8 ", vp8)]), lim).unwrap().pixels;
        let (wu, hu) = (w as usize, h as usize);
        let alpha: Vec<u8> = (0..wu * hu)
            .map(|i| (((i % wu) * 37 + (i / wu) * 53 + (i % wu) * (i / wu) * 7 + 19) & 0xff) as u8)
            .collect();
        let expected: Vec<u8> =
            rgb.chunks_exact(3).zip(&alpha).flat_map(|(p, &a)| [p[0], p[1], p[2], a]).collect();
        let expected_pm: Vec<u8> = expected
            .chunks_exact(4)
            .flat_map(|p| [premultiply_channel(p[0], p[3]), premultiply_channel(p[1], p[3]), premultiply_channel(p[2], p[3]), p[3]])
            .collect();
        for filter in 0..=3u8 {
            for method in 0..=1u8 {
                let alph = build_alph_chunk(&alpha, wu, hu, method, filter);
                let webp = wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, w, h)), (b"ALPH", &alph), (b"VP8 ", vp8)]);
                assert_eq!(decode_rgba8(&webp, lim).unwrap().pixels, expected, "{w}x{h} f={filter} m={method}");
                assert_eq!(decode_rgba8_pixels(&webp, lim).unwrap(), expected, "{w}x{h} f={filter} m={method}");
                let mut dirty = vec![0x5au8; expected.len()];
                decode_rgba8_into(&webp, &mut dirty, lim).unwrap();
                assert_eq!(dirty, expected, "into {w}x{h} f={filter} m={method}");
                assert_eq!(decode_premul_rgba8(&webp, lim).unwrap().pixels, expected_pm);
                let mut dirty_pm = vec![0xc3u8; expected_pm.len()];
                decode_premul_rgba8_into(&webp, &mut dirty_pm, lim).unwrap();
                assert_eq!(dirty_pm, expected_pm);
            }
        }
    }

    // Dimension mismatch, bad ALPH payloads, and VP8-before-ALPH error precedence.
    let mismatch = wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 16, 16)), (b"ALPH", &[0u8; 257]), (b"VP8 ", &vp8_13)]);
    assert_eq!(decode_rgba8_pixels(&mismatch, lim), Err(WebpError::InvalidDimensions));
    for (bad, err) in [
        (&[][..], WebpError::UnexpectedEof),
        (&[0][..], WebpError::UnexpectedEof),
        (&[0x40, 1][..], WebpError::InvalidAlpha),
        (&[2, 1][..], WebpError::UnsupportedFormat),
        (&[1][..], WebpError::UnexpectedEof),
    ] {
        let webp = wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 1, 1)), (b"ALPH", bad), (b"VP8 ", &vp8_1)]);
        let mut sentinel = [0xeeu8; 4];
        assert_eq!(decode_rgba8_pixels(&webp, lim), Err(err));
        assert_eq!(decode_rgba8_into(&webp, &mut sentinel, lim), Err(err));
        assert_eq!(sentinel, [0xeeu8; 4]);
    }
    let trunc_vp8 = [(2 << 5) | (1 << 4), 0, 0, 0x9d, 0x01, 0x2a, 1, 0, 1, 0, 0, 0];
    let both_bad = wrap_riff(&[(b"VP8X", &make_vp8x(1 << 4, 1, 1)), (b"ALPH", &[0x40, 1]), (b"VP8 ", &trunc_vp8)]);
    let mut untouched = [0xabu8; 4];
    assert_eq!(decode_rgba8_pixels(&both_bad, lim), Err(WebpError::UnexpectedEof));
    assert_eq!(decode_rgba8_into(&both_bad, &mut untouched, lim), Err(WebpError::UnexpectedEof));
    assert_eq!(untouched, [0xabu8; 4]);
}

/// `decode_rgba8_pixels`, `decode_rgb8_pixels`, and `decode_first_frame_rgba8` match existing
/// decoders across opaque `VP8L` (simple and `VP8X`), full-canvas, overlapping sub-canvas, and
/// `VP8 + VP8L ALPH` frame-0 animations under both `BlendOp::None` and `BlendOp::Alpha`.
#[test]
fn opaque_vp8l_and_first_frame_still_helpers_match_decoders() {
    let lim = DecodeLimits::default();
    let rgba: Vec<u8> =
        (0..35usize).flat_map(|i| [(i * 29) as u8, (i * 47 + 3) as u8, (i * 71 + 9) as u8, 255]).collect();
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let chunk = make_vp8l_chunk(7, 5, false, &make_vp8l_flat_payload_from_rgba(&rgba));
    let simple = wrap_riff(&[(b"VP8L", &chunk)]);
    let extended = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 5) | (1 << 3), 7, 5)),
        (b"ICCP", b"ICC_ODD"),
        (b"VP8L", &chunk),
        (b"EXIF", b"EXIF"),
    ]);
    for bytes in [&simple, &extended] {
        assert_eq!(decode_rgba8_pixels(bytes, lim).unwrap(), rgba);
        assert_eq!(decode_rgb8_pixels(bytes, lim).unwrap(), rgb);
        assert_eq!(decode_first_frame_rgba8(bytes, [0, 0, 0, 0], lim).unwrap(), rgba);
    }

    // Wire BGRA [40, 20, 10, 255] -> RGBA [10, 20, 40, 255].
    let (anim_hdr, anim_bg) = ([40u8, 20, 10, 255, 0, 0], [10u8, 20, 40, 255]);
    let check_anim = |webp: &[u8], cw: u32, ch: u32| {
        for bg in [[0, 0, 0, 0], anim_bg] {
            let mut rdec = AnimDecoder::new(webp, lim).unwrap();
            rdec.set_background_color(bg);
            let mut exp = vec![0u8; (cw * ch * 4) as usize];
            assert_eq!(rdec.read_frame_into(&mut exp, AlphaMode::Straight).unwrap(), Some(50));
            assert_eq!(decode_first_frame_rgba8(webp, bg, lim).unwrap(), exp);
            if bg == anim_bg {
                assert_eq!(decode_rgba8_pixels(webp, lim).unwrap(), exp);
                let mut dirty = vec![0x77u8; exp.len()];
                decode_rgba8_into(webp, &mut dirty, lim).unwrap();
                assert_eq!(dirty, exp);
                let exp_rgb: Vec<u8> = exp.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
                assert_eq!(decode_rgb8_pixels(webp, lim).unwrap(), exp_rgb);
                assert_eq!(decode_rgb8(webp, lim).unwrap().pixels, exp_rgb);
            }
        }
    };
    for &(cw, ch, fx, fy, fw, fh) in &[(4u32, 4u32, 0u32, 0u32, 4u32, 4u32), (4, 4, 2, 2, 2, 2), (4, 4, 0, 0, 2, 2), (8, 3, 2, 0, 6, 2)] {
        let fpx: Vec<u8> = (0..fw * fh)
            .flat_map(|i| {
                let a = match i % 4 { 0 => 0, 1 => 255, _ => ((i * 53 + 17) & 0xff) as u8 };
                [99u8.wrapping_add(i as u8), 88, 77, a]
            })
            .collect();
        let vp8l = make_vp8l_chunk(fw, fh, true, &make_vp8l_flat_payload_from_rgba(&fpx));
        for blend_none in [false, true] {
            let anmf = make_anmf(fx, fy, fw, fh, 50, blend_none, false, &[(b"VP8L", &vp8l)]);
            let webp = wrap_riff(&[(b"VP8X", &make_vp8x((1 << 4) | (1 << 1), cw, ch)), (b"ANIM", &anim_hdr), (b"ANMF", &anmf)]);
            check_anim(&webp, cw, ch);
        }
    }
    let vp8_13 = make_vp8_gray_1mb(13, 11);
    let alpha_13: Vec<u8> = (0..13 * 11).map(|i| ((i * 41 + 5) & 0xff) as u8).collect();
    let alph_13 = build_alph_chunk(&alpha_13, 13, 11, 1, 3);
    let anmf_vp8 = make_anmf(2, 2, 13, 11, 50, false, false, &[(b"ALPH", &alph_13), (b"VP8 ", &vp8_13)]);
    let webp_vp8 = wrap_riff(&[(b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 16, 16)), (b"ANIM", &anim_hdr), (b"ANMF", &anmf_vp8)]);
    check_anim(&webp_vp8, 16, 16);

    // Truncated 1x1 sub-frame inside a 16K canvas fails before allocating the full canvas.
    let bad = make_vp8l_chunk(1, 1, true, &[]);
    let bomb = wrap_riff(&[
        (b"VP8X", &make_vp8x((1 << 4) | (1 << 1), 16_384, 16_384)),
        (b"ANIM", &anim_hdr),
        (b"ANMF", &make_anmf(0, 0, 1, 1, 10, false, false, &[(b"VP8L", &bad)])),
    ]);
    assert_eq!(decode_first_frame_rgba8(&bomb, [0, 0, 0, 0], DecodeLimits::unlimited()), Err(WebpError::UnexpectedEof));
}
