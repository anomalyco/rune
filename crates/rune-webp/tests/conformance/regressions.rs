//! Regression tests covering review findings (P1 & P2) for `rune-webp`.

use rune_webp::{AlphaMode, AnimDecoder, DecodeLimits, WebpError, decode_info, decode_rgba8};

use super::{
    BitWriter, encode_vp8l_solid_payload, make_anmf, make_vp8l_chunk, make_vp8x, unhex, wrap_riff,
    vectors::VEC_VP8_SOLID,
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