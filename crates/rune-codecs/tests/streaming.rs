use rune_codecs::png::{
    ApngDecoder, EncodeOptions, FilterStrategy, PNG_SIGNATURE, PngRowReader, PngStreamReader,
    decode_rgba8, encode_rgba8_with_options, read_info,
};
use rune_codecs::{AlphaMode, CodecError, DecodeLimits};
use rune_deflate::{Crc32, compress_zlib};

fn ihdr_payload(w: u32, h: u32, depth: u8, ct: u8) -> [u8; 13] {
    let mut d = [0u8; 13];
    d[0..4].copy_from_slice(&w.to_be_bytes());
    d[4..8].copy_from_slice(&h.to_be_bytes());
    d[8] = depth;
    d[9] = ct;
    d
}

fn fctl_payload(seq: u32, w: u32, h: u32) -> [u8; 26] {
    let mut d = [0u8; 26];
    d[0..4].copy_from_slice(&seq.to_be_bytes());
    d[4..8].copy_from_slice(&w.to_be_bytes());
    d[8..12].copy_from_slice(&h.to_be_bytes());
    d[20..22].copy_from_slice(&10u16.to_be_bytes());
    d[22..24].copy_from_slice(&100u16.to_be_bytes());
    d
}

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

fn split_idat(png: &[u8], chunk_size: usize) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    let mut pos = 8usize;
    let mut idat = Vec::new();
    let mut tail = Vec::new();
    let mut in_idat = false;
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
        let data = &png[pos + 8..pos + 8 + len];
        if &kind == b"IDAT" {
            in_idat = true;
            idat.extend_from_slice(data);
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
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

#[test]
fn many_idat_chunks_stream_and_read_info_without_span_table_allocation() {
    let rgba = prng_bytes(42, 32 * 32 * 4);
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() };
    let base = encode_rgba8_with_options(32, 32, &rgba, &opts).unwrap();
    let chunk_size = (base.len() / 80).max(1);
    let multi = split_idat(&base, chunk_size);
    let mut idat_count = 0usize;
    let mut pos = 8usize;
    while pos + 12 <= multi.len() {
        let len = u32::from_be_bytes(multi[pos..pos + 4].try_into().unwrap()) as usize;
        if &multi[pos + 4..pos + 8] == b"IDAT" {
            idat_count += 1;
        }
        pos += 12 + len;
    }
    assert!(idat_count >= 65, "expected >= 65 IDAT chunks, got {idat_count}");

    // 1024 bytes is smaller than 65 * size_of::<(usize, usize)>() = 1040 bytes on 64-bit, yet
    // both `read_info` and `PngStreamReader` succeed with zero span-table heap allocation.
    let tight = DecodeLimits::new(32, 32, 1024, 1024);
    let info = read_info(&multi, tight).unwrap();
    assert_eq!((info.width, info.height), (32, 32));

    let mut reader = PngStreamReader::new(&multi, tight).unwrap();
    let mut got = Vec::with_capacity(rgba.len());
    let mut row = vec![0u8; 32 * 4];
    while reader.next_row_rgba8(AlphaMode::Straight, &mut row).unwrap() {
        got.extend_from_slice(&row);
    }
    assert_eq!(got, rgba);
}

#[test]
fn two_idat_incompressible_64x64_rgba8_decodes_at_exact_filtered_budget() {
    let rgba = prng_bytes(99, 64 * 64 * 4);
    // Stored (level 0) + no filter: compressed zlib stream exceeds 64*64*4 + 64 bytes by zlib
    // framing overhead, so concatenating the 2 IDAT chunks would exceed `exact_filtered`.
    // Incremental inflation avoids any concatenation buffer and succeeds.
    let opts = EncodeOptions { compression: 0, filter: FilterStrategy::None, ..Default::default() };
    let base = encode_rgba8_with_options(64, 64, &rgba, &opts).unwrap();
    let split = split_idat(&base, (64 * 64 * 4) / 2);

    let exact_filtered = 64 * (64 * 4 + 1);
    let limits = DecodeLimits::new(64, 64, 64 * 64, exact_filtered);
    let decoded = decode_rgba8(&split, limits).unwrap();
    assert_eq!(decoded.pixels, rgba);

    // Trailing byte appended inside a third IDAT chunk after zlib completion is still rejected.
    let iend = split.len() - 12;
    let mut with_tail = split[..iend].to_vec();
    with_tail.extend_from_slice(&make_chunk(*b"IDAT", &[0x00]));
    with_tail.extend_from_slice(&split[iend..]);
    assert_eq!(decode_rgba8(&with_tail, limits).unwrap_err(), CodecError::TrailingData);
}

#[test]
fn apng_decoder_fast_rejects_still_png_before_crc_checking_idat() {
    let mut still = PNG_SIGNATURE.to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&4u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&4u32.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    still.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
    // Intentionally corrupt the IDAT chunk's CRC-32; without `acTL`, `ApngDecoder::new` must
    // reject immediately on peeking `IDAT` rather than hashing or indexing it.
    let mut bad_idat = make_chunk(*b"IDAT", &[0xde, 0xad, 0xbe, 0xef]);
    *bad_idat.last_mut().unwrap() ^= 0xff;
    still.extend_from_slice(&bad_idat);
    still.extend_from_slice(&make_chunk(*b"IEND", &[]));

    assert_eq!(
        ApngDecoder::new(&still, DecodeLimits::default()).unwrap_err(),
        CodecError::MissingData
    );
}

#[test]
fn stream_reader_verifies_idat_crc_as_visited() {
    let rgba = prng_bytes(7, 8 * 8 * 4);
    let base = encode_rgba8_with_options(
        8,
        8,
        &rgba,
        &EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() },
    )
    .unwrap();
    let split = split_idat(&base, 32);

    let mut bad_crc = split.clone();
    let iend = bad_crc.len() - 12;
    bad_crc[iend - 1] ^= 0x01;
    let mut reader = PngStreamReader::new(&bad_crc, DecodeLimits::default()).unwrap();
    let mut row = vec![0u8; 8 * 4];
    let mut err = None;
    while err.is_none() {
        match reader.next_row_rgba8(AlphaMode::Straight, &mut row) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => err = Some(e),
        }
    }
    assert!(matches!(err, Some(CodecError::CrcMismatch { chunk, .. }) if &chunk == b"IDAT"));
}

#[test]
fn stream_and_row_readers_latch_crc_filter_and_palette_errors_without_swallowing_or_corrupting() {
    let limits = DecodeLimits::default();

    // Caller-side format and buffer-length errors must remain recoverable on PngStreamReader.
    let small_rgba = prng_bytes(11, 2 * 2 * 4);
    let good_png = encode_rgba8_with_options(
        2,
        2,
        &small_rgba,
        &EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() },
    )
    .unwrap();
    let mut sr_ok = PngStreamReader::new(&good_png, limits).unwrap();
    assert_eq!(
        sr_ok.next_row_rgba8(AlphaMode::Straight, &mut [0u8; 7]),
        Err(CodecError::InvalidBufferLength { expected: 8, actual: 7 })
    );
    assert_eq!(sr_ok.next_row_rgb8(&mut [0u8; 6]), Err(CodecError::UnsupportedFormat));
    let mut row8 = [0u8; 8];
    assert!(sr_ok.next_row_rgba8(AlphaMode::Straight, &mut row8).unwrap());
    assert_eq!(&row8[..], &small_rgba[0..8]);
    assert!(sr_ok.next_row_rgba8(AlphaMode::Straight, &mut row8).unwrap());
    assert_eq!(&row8[..], &small_rgba[8..16]);
    assert!(!sr_ok.next_row_rgba8(AlphaMode::Straight, &mut row8).unwrap());

    // IDAT CRC mismatch on PngStreamReader latches across retries and across caller-side checks.
    let rgba = prng_bytes(17, 8 * 8 * 4);
    let base = encode_rgba8_with_options(
        8,
        8,
        &rgba,
        &EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() },
    )
    .unwrap();
    let mut bad_crc = split_idat(&base, 32);
    let iend = bad_crc.len() - 12;
    bad_crc[iend - 1] ^= 0x01;
    let mut sr_crc = PngStreamReader::new(&bad_crc, limits).unwrap();
    let mut row32 = [0u8; 8 * 4];
    let mut crc_err = None;
    for _ in 0..8 {
        match sr_crc.next_row_rgba8(AlphaMode::Straight, &mut row32) {
            Ok(true) => {}
            Ok(false) => panic!("expected CrcMismatch before EOF"),
            Err(e) => {
                crc_err = Some(e);
                break;
            }
        }
    }
    let crc_err = crc_err.expect("expected CrcMismatch");
    assert!(matches!(crc_err, CodecError::CrcMismatch { chunk, .. } if &chunk == b"IDAT"));
    assert_eq!(
        sr_crc.next_row_rgba8(AlphaMode::Straight, &mut row32[..1]),
        Err(CodecError::InvalidBufferLength { expected: 32, actual: 1 })
    );
    assert_eq!(sr_crc.next_row_rgba8(AlphaMode::Straight, &mut row32), Err(crc_err));
    assert_eq!(sr_crc.next_row_rgba8(AlphaMode::Straight, &mut row32), Err(crc_err));

    // Trailing data in verify_zlib_end on the final row latches instead of returning Ok(false).
    let mut trailing = PNG_SIGNATURE.to_vec();
    trailing.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6)));
    trailing.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0, 1, 2, 3, 4], 1)));
    trailing.extend_from_slice(&make_chunk(*b"IDAT", &[0x00]));
    trailing.extend_from_slice(&make_chunk(*b"IEND", &[]));
    let mut sr_tail = PngStreamReader::new(&trailing, limits).unwrap();
    let mut px4 = [0u8; 4];
    assert_eq!(sr_tail.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::TrailingData));
    assert_eq!(sr_tail.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::TrailingData));

    // Invalid filter byte on row 0 latches on both PngStreamReader and PngRowReader.
    let mut bad_filter = PNG_SIGNATURE.to_vec();
    bad_filter.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 2, 8, 2)));
    bad_filter.extend_from_slice(&make_chunk(
        *b"IDAT",
        &compress_zlib(&[5, 10, 20, 30, 0, 40, 50, 60], 1),
    ));
    bad_filter.extend_from_slice(&make_chunk(*b"IEND", &[]));
    let mut px3 = [0u8; 3];
    let mut sr_flt = PngStreamReader::new(&bad_filter, limits).unwrap();
    assert_eq!(sr_flt.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidFilter(5)));
    assert_eq!(sr_flt.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidFilter(5)));
    assert_eq!(sr_flt.next_row_rgb8(&mut px3), Err(CodecError::InvalidFilter(5)));

    let mut rr_flt = PngRowReader::new(&bad_filter, limits).unwrap();
    assert_eq!(rr_flt.next_row_raw(&mut px3), Err(CodecError::InvalidFilter(5)));
    assert_eq!(rr_flt.next_row_raw(&mut px3), Err(CodecError::InvalidFilter(5)));
    assert_eq!(rr_flt.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidFilter(5)));
    assert_eq!(rr_flt.next_row_rgb8(&mut px3), Err(CodecError::InvalidFilter(5)));

    // Out-of-range palette index on row 0 latches instead of skipping to row 1 with stale prev_row,
    // and on a 1x1 image latches instead of returning Ok(false).
    for (h, raw_rows) in [(2u32, &[0u8, 5, 2, 0][..]), (1u32, &[0u8, 5][..])] {
        let mut bad_pal = PNG_SIGNATURE.to_vec();
        bad_pal.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, h, 8, 3)));
        bad_pal.extend_from_slice(&make_chunk(*b"PLTE", &[1, 2, 3, 4, 5, 6]));
        bad_pal.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(raw_rows, 1)));
        bad_pal.extend_from_slice(&make_chunk(*b"IEND", &[]));

        let mut sr_pal = PngStreamReader::new(&bad_pal, limits).unwrap();
        assert_eq!(sr_pal.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidPalette));
        assert_eq!(sr_pal.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidPalette));
        assert_eq!(sr_pal.next_row_rgb8(&mut px3), Err(CodecError::InvalidPalette));

        let mut sr_pal_rgb = PngStreamReader::new(&bad_pal, limits).unwrap();
        assert_eq!(sr_pal_rgb.next_row_rgb8(&mut px3), Err(CodecError::InvalidPalette));
        assert_eq!(sr_pal_rgb.next_row_rgb8(&mut px3), Err(CodecError::InvalidPalette));
        assert_eq!(sr_pal_rgb.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidPalette));

        let mut raw1 = [0u8; 1];
        let mut rr_pal = PngRowReader::new(&bad_pal, limits).unwrap();
        assert_eq!(rr_pal.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidPalette));
        assert_eq!(rr_pal.next_row_rgba8(AlphaMode::Straight, &mut px4), Err(CodecError::InvalidPalette));
        assert_eq!(rr_pal.next_row_raw(&mut raw1), Err(CodecError::InvalidPalette));

        let mut rr_pal_rgb = PngRowReader::new(&bad_pal, limits).unwrap();
        assert_eq!(rr_pal_rgb.next_row_rgb8(&mut px3), Err(CodecError::InvalidPalette));
        assert_eq!(rr_pal_rgb.next_row_rgb8(&mut px3), Err(CodecError::InvalidPalette));
    }
}

#[test]
fn apng_decoder_latches_trailing_chunk_errors_instead_of_returning_none_on_retry() {
    let limits = DecodeLimits::default();
    let idat = compress_zlib(&[0, 10, 20, 30, 40], 1);

    // Trailing unknown critical chunk, extra fcTL, and bytes after IEND must latch on retry.
    let cases = [
        (
            vec![make_chunk(*b"AbCd", &[]), make_chunk(*b"IEND", &[])],
            false,
            CodecError::UnsupportedCriticalChunk(*b"AbCd"),
        ),
        (
            vec![make_chunk(*b"fcTL", &fctl_payload(1, 1, 1)), make_chunk(*b"IEND", &[])],
            false,
            CodecError::InvalidAnimation,
        ),
        (
            vec![make_chunk(*b"tEXt", b"k\0v"), make_chunk(*b"IEND", &[])],
            true,
            CodecError::TrailingData,
        ),
    ];

    for (tail_chunks, append_extra_byte, expected) in cases {
        let mut apng = PNG_SIGNATURE.to_vec();
        apng.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6)));
        apng.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
        apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 1, 1)));
        apng.extend_from_slice(&make_chunk(*b"IDAT", &idat));
        for chunk in tail_chunks {
            apng.extend_from_slice(&chunk);
        }
        if append_extra_byte {
            apng.push(0x00);
        }

        let mut dec = ApngDecoder::new(&apng, limits).unwrap();
        let frame = dec.next_frame(AlphaMode::Straight).unwrap().unwrap();
        assert_eq!(frame.pixels, [10, 20, 30, 40]);
        assert_eq!(dec.next_frame(AlphaMode::Straight).unwrap_err(), expected);
        assert_eq!(dec.next_frame(AlphaMode::Straight).unwrap_err(), expected);
        assert_eq!(dec.next_frame(AlphaMode::Premultiplied).unwrap_err(), expected);
        assert_eq!(dec.decoded_frames(), 1);
    }

    // Mid-stream frame sequence error also latches across retries.
    let mut bad_seq = PNG_SIGNATURE.to_vec();
    bad_seq.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6)));
    bad_seq.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
    bad_seq.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 1, 1)));
    bad_seq.extend_from_slice(&make_chunk(*b"IDAT", &idat));
    bad_seq.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(2, 1, 1)));
    bad_seq.extend_from_slice(&make_chunk(*b"IEND", &[]));
    let mut dec = ApngDecoder::new(&bad_seq, limits).unwrap();
    assert!(dec.next_frame(AlphaMode::Straight).unwrap().is_some());
    assert_eq!(dec.next_frame(AlphaMode::Straight).unwrap_err(), CodecError::InvalidAnimation);
    assert_eq!(dec.next_frame(AlphaMode::Straight).unwrap_err(), CodecError::InvalidAnimation);
    assert_eq!(dec.decoded_frames(), 1);
}

#[test]
fn multi_idat_wide_png_streams_across_window_and_chunk_boundaries() {
    let (w, h) = (128u32, 96u32); // stride = 513 >= 258, total = 49_248 > 32 KiB window
    let mut rgba = prng_bytes(2026, (w * h * 4) as usize);
    for y in 0..h as usize {
        if y % 6 == 0 {
            let row = y * (w as usize) * 4;
            rgba[row..row + 256].fill((y & 0xff) as u8);
        }
    }
    let limits = DecodeLimits::default();
    for compression in [1u8, 6] {
        let opts = EncodeOptions { compression, filter: FilterStrategy::Sub, ..Default::default() };
        let base = encode_rgba8_with_options(w, h, &rgba, &opts).unwrap();
        for chunk_size in [15usize, 16, 17, 257, 258, 1024] {
            let split = split_idat(&base, chunk_size);
            let mut reader = PngStreamReader::new(&split, limits).unwrap();
            let mut got = Vec::with_capacity(rgba.len());
            let mut row = vec![0u8; (w * 4) as usize];
            while reader.next_row_rgba8(AlphaMode::Straight, &mut row).unwrap() {
                got.extend_from_slice(&row);
            }
            assert_eq!(got, rgba, "stream compression={compression} chunk={chunk_size}");
            let full = decode_rgba8(&split, limits).unwrap();
            assert_eq!(full.pixels, rgba, "full compression={compression} chunk={chunk_size}");
        }
    }
}

fn collect_idat_chunks(png: &[u8]) -> (Vec<usize>, Vec<u8>) {
    assert!(png.starts_with(&PNG_SIGNATURE));
    let mut pos = PNG_SIGNATURE.len();
    let mut lengths = Vec::new();
    let mut payload = Vec::new();
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
        let data = &png[pos + 8..pos + 8 + len];
        if &kind == b"IDAT" {
            lengths.push(len);
            payload.extend_from_slice(data);
        }
        pos += 12 + len;
    }
    assert_eq!(pos, png.len());
    (lengths, payload)
}

#[test]
fn streaming_encode_matches_one_shot_zlib_across_window_and_filters() {
    let (w, h) = (256u32, 320u32); // stride = 1025, filtered = 328_000 > 256 KiB rolling window
    let row_bytes = (w as usize) * 4;
    let mut rgba = prng_bytes(77_777, row_bytes * (h as usize));
    for y in 0..80usize {
        rgba[y * row_bytes..(y + 1) * row_bytes].fill(0x20);
    }
    for y in 160..240usize {
        let src_start = (y - 31) * row_bytes;
        rgba.copy_within(src_start..src_start + row_bytes, y * row_bytes);
    }

    let mut raw_filtered = Vec::with_capacity((row_bytes + 1) * (h as usize));
    for row in rgba.chunks_exact(row_bytes) {
        raw_filtered.push(0);
        raw_filtered.extend_from_slice(row);
    }

    let limits = DecodeLimits::default();
    for compression in [0u8, 1, 3, 6] {
        let opts = EncodeOptions { compression, filter: FilterStrategy::None, ..Default::default() };
        let png = encode_rgba8_with_options(w, h, &rgba, &opts).unwrap();
        let (lengths, idat) = collect_idat_chunks(&png);
        assert_eq!(lengths.len(), 1);
        assert_eq!(idat, compress_zlib(&raw_filtered, compression), "level={compression}");
        assert_eq!(decode_rgba8(&png, limits).unwrap().pixels, rgba);
    }

    for filter in [
        FilterStrategy::Sub,
        FilterStrategy::Up,
        FilterStrategy::Average,
        FilterStrategy::Paeth,
        FilterStrategy::Adaptive,
    ] {
        let icc = b"fake-icc-profile-bytes";
        let opts = EncodeOptions {
            compression: 1,
            filter,
            iccp: if filter == FilterStrategy::Adaptive { Some(("sRGB", icc)) } else { None },
            ..Default::default()
        };
        let png = encode_rgba8_with_options(w, h, &rgba, &opts).unwrap();
        let decoded = decode_rgba8(&png, limits).unwrap();
        assert_eq!(decoded.pixels, rgba, "filter={filter:?}");
        if filter == FilterStrategy::Adaptive {
            assert_eq!(decoded.info.icc_profile(), Some(icc.as_slice()));
        }
    }
}

#[test]
fn streaming_encode_splits_idat_chunks_at_16_mib_boundary() {
    let (w, h) = (2048u32, 2048u32); // stride = 8193, filtered = 16_779_264 > 16 MiB
    let rgba: Vec<u8> =
        (0..(w as usize) * (h as usize) * 4).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect();
    let opts = EncodeOptions { compression: 0, filter: FilterStrategy::None, ..Default::default() };
    let png = encode_rgba8_with_options(w, h, &rgba, &opts).unwrap();
    let max_idat = 16 * 1024 * 1024usize;
    let filtered_len = ((w as usize) * 4 + 1) * (h as usize);
    let expected_zlib = 2 + filtered_len + filtered_len.div_ceil(65_535) * 5 + 4;
    let (lengths, idat) = collect_idat_chunks(&png);
    assert_eq!(lengths, vec![max_idat, expected_zlib - max_idat]);
    assert_eq!(idat.len(), expected_zlib);
    assert_eq!(decode_rgba8(&png, DecodeLimits::default()).unwrap().pixels, rgba);
}
