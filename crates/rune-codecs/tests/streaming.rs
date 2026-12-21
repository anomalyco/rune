use rune_codecs::png::{
    ApngDecoder, BitDepth, ColorType, EncodeOptions, FilterStrategy, PNG_SIGNATURE, PngRowReader,
    PngStreamReader, decode_premultiplied_rgba8, decode_raw, decode_rgb8, decode_rgba8, encode_raw,
    encode_rgba8_with_options, read_info,
};
use rune_codecs::{AlphaMode, CodecError, DecodeLimits};
use rune_deflate::{Crc32, DeflateError, compress_zlib};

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

fn row_reader_rgba8(png: &[u8], alpha: AlphaMode, w: u32, h: u32) -> Vec<u8> {
    let mut reader = PngRowReader::new(png, DecodeLimits::default()).unwrap();
    let row_len = (w as usize) * 4;
    let mut out = Vec::with_capacity(row_len * (h as usize));
    let mut row = vec![0u8; row_len];
    while reader.next_row_rgba8(alpha, &mut row).unwrap() {
        out.extend_from_slice(&row);
    }
    assert_eq!(out.len(), row_len * (h as usize));
    out
}

fn row_reader_rgb8(png: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut reader = PngRowReader::new(png, DecodeLimits::default()).unwrap();
    let row_len = (w as usize) * 3;
    let mut out = Vec::with_capacity(row_len * (h as usize));
    let mut row = vec![0u8; row_len];
    while reader.next_row_rgb8(&mut row).unwrap() {
        out.extend_from_slice(&row);
    }
    assert_eq!(out.len(), row_len * (h as usize));
    out
}

fn build_raw_idat_png(w: u32, h: u32, depth: u8, ct: u8, idat_parts: &[&[u8]]) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(w, h, depth, ct)));
    for part in idat_parts {
        out.extend_from_slice(&make_chunk(*b"IDAT", part));
    }
    out.extend_from_slice(&make_chunk(*b"IEND", &[]));
    out
}

#[test]
fn tail_inflate_matches_row_reader_across_narrow_formats_filters_and_chunks() {
    let limits = DecodeLimits::default();
    let formats = [
        (ColorType::Rgb, BitDepth::Eight, false),
        (ColorType::Rgb, BitDepth::Eight, true),
        (ColorType::GrayscaleAlpha, BitDepth::Eight, false),
        (ColorType::Grayscale, BitDepth::One, false),
        (ColorType::Grayscale, BitDepth::Two, false),
        (ColorType::Grayscale, BitDepth::Four, false),
        (ColorType::Grayscale, BitDepth::Eight, false),
        (ColorType::Grayscale, BitDepth::Eight, true),
        (ColorType::Grayscale, BitDepth::Sixteen, false),
        (ColorType::Indexed, BitDepth::One, true),
        (ColorType::Indexed, BitDepth::Four, true),
        (ColorType::Indexed, BitDepth::Eight, false),
        (ColorType::Indexed, BitDepth::Eight, true),
    ];
    let dims = [(1u32, 1u32), (1, 5), (2, 1), (17, 1), (17, 9)];
    let filters = [
        FilterStrategy::None,
        FilterStrategy::Sub,
        FilterStrategy::Up,
        FilterStrategy::Average,
        FilterStrategy::Paeth,
    ];
    let pal256: Vec<[u8; 3]> = (0..256u32)
        .map(|i| [(i.wrapping_mul(37)) as u8, (i.wrapping_mul(91) ^ 0x5a) as u8, (255 - i) as u8])
        .collect();
    let trns_idx: Vec<u8> = (0..256u32).map(|i| if i % 7 == 0 { 0 } else { (i * 19) as u8 }).collect();
    let trns_gray = [0x00u8, 0x2a];
    let trns_rgb = [0x00u8, 0x11, 0x00, 0x22, 0x00, 0x33];

    let mut seed = 1001u64;
    for &(ct, depth, with_trns) in &formats {
        let pal = if ct == ColorType::Indexed { Some(&pal256[..(1usize << depth.bits())]) } else { None };
        let trns: Option<&[u8]> = if !with_trns {
            None
        } else {
            match ct {
                ColorType::Indexed => Some(&trns_idx[..(1usize << depth.bits())]),
                ColorType::Grayscale => Some(&trns_gray),
                ColorType::Rgb => Some(&trns_rgb),
                _ => None,
            }
        };
        let is_opaque = !ct.has_alpha() && trns.is_none();
        for &(w, h) in &dims {
            let row_bytes = ((w as usize) * ct.channels() * usize::from(depth.bits())).div_ceil(8);
            seed = seed.wrapping_add(1);
            let mut raw = prng_bytes(seed, row_bytes * (h as usize));
            if with_trns && ct == ColorType::Grayscale && !raw.is_empty() {
                raw[0] = 0x2a;
            } else if with_trns && ct == ColorType::Rgb && raw.len() >= 3 {
                raw[0..3].copy_from_slice(&[0x11, 0x22, 0x33]);
            }
            for &filter in &filters {
                let opts = EncodeOptions { compression: 1, filter, ..Default::default() };
                let single = encode_raw(w, h, ct, depth, &raw, pal, trns, &opts).unwrap();
                let multi = split_idat(&single, 7);
                let exp_straight = row_reader_rgba8(&single, AlphaMode::Straight, w, h);
                let exp_premul = row_reader_rgba8(&single, AlphaMode::Premultiplied, w, h);
                for (kind, png) in [("single", &single), ("multi", &multi)] {
                    assert_eq!(
                        decode_rgba8(png, limits).unwrap().pixels,
                        exp_straight,
                        "{kind} rgba8 {ct:?}/{depth:?} trns={with_trns} {w}x{h} {filter:?}"
                    );
                    assert_eq!(
                        decode_premultiplied_rgba8(png, limits).unwrap().pixels,
                        exp_premul,
                        "{kind} premul {ct:?}/{depth:?} trns={with_trns} {w}x{h} {filter:?}"
                    );
                    if is_opaque {
                        let exp_rgb = row_reader_rgb8(&single, w, h);
                        assert_eq!(
                            decode_rgb8(png, limits).unwrap().pixels,
                            exp_rgb,
                            "{kind} rgb8 {ct:?}/{depth:?} {w}x{h} {filter:?}"
                        );
                    }
                }
            }
        }
    }

    // Multi-chunk RGB8 crossing the 64 KiB incremental zero-fill step (expected_raw = 76_960).
    let (lw, lh) = (160u32, 160u32);
    let big_rgb = prng_bytes(8888, (lw as usize) * (lh as usize) * 3);
    let big_opts = EncodeOptions { compression: 1, filter: FilterStrategy::Paeth, ..Default::default() };
    let big_single =
        encode_raw(lw, lh, ColorType::Rgb, BitDepth::Eight, &big_rgb, None, None, &big_opts)
            .unwrap();
    let big_multi = split_idat(&big_single, 512);
    let exp_big = row_reader_rgba8(&big_single, AlphaMode::Straight, lw, lh);
    assert_eq!(decode_rgba8(&big_single, limits).unwrap().pixels, exp_big);
    assert_eq!(decode_rgba8(&big_multi, limits).unwrap().pixels, exp_big);

    // APNG narrow 2x2 RGB8 sub-frame split across two fdAT chunks with an intervening tEXt chunk.
    let sub_raw = [0u8, 10, 20, 30, 40, 50, 60, 0, 70, 80, 90, 100, 110, 120];
    let sub_z = compress_zlib(&sub_raw, 1);
    let mid = sub_z.len() / 2;
    let mut fd1 = 1u32.to_be_bytes().to_vec();
    fd1.extend_from_slice(&sub_z[..mid]);
    let mut fd2 = 2u32.to_be_bytes().to_vec();
    fd2.extend_from_slice(&sub_z[mid..]);
    let mut apng = PNG_SIGNATURE.to_vec();
    apng.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(4, 3, 8, 2)));
    apng.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
    apng.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0u8; 3 * 13], 1)));
    apng.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(0, 2, 2)));
    apng.extend_from_slice(&make_chunk(*b"fdAT", &fd1));
    apng.extend_from_slice(&make_chunk(*b"tEXt", b"k\0v"));
    apng.extend_from_slice(&make_chunk(*b"fdAT", &fd2));
    apng.extend_from_slice(&make_chunk(*b"IEND", &[]));
    let frame = ApngDecoder::new(&apng, limits).unwrap().next_frame(AlphaMode::Straight).unwrap().unwrap();
    assert_eq!(
        frame.pixels,
        vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]
    );
}

#[test]
fn tail_inflate_error_parity_single_and_multi_chunk_and_lz77_isolation() {
    let limits = DecodeLimits::default();
    // 4x2 RGB8 -> row_bytes=12, src_stride=13, expected_raw=26, out_len=32, tail_start=6.
    let valid_z = compress_zlib(&[0u8; 26], 1);
    let (z_a, z_b) = valid_z.split_at(valid_z.len() / 2);
    let ok_single = build_raw_idat_png(4, 2, 8, 2, &[&valid_z]);
    let ok_multi = build_raw_idat_png(4, 2, 8, 2, &[z_a, z_b]);
    assert_eq!(
        decode_rgba8(&ok_single, DecodeLimits::new(4, 2, 8, 31)).unwrap_err(),
        CodecError::MemoryLimitExceeded { needed: Some(32), max: 31 }
    );
    assert_eq!(decode_rgba8(&ok_single, DecodeLimits::new(4, 2, 8, 32)).unwrap().pixels.len(), 32);
    assert_eq!(decode_rgba8(&ok_multi, DecodeLimits::new(4, 2, 8, 32)).unwrap().pixels.len(), 32);

    let check_rgb_err = |z: &[u8], expected: CodecError, label: &str| {
        let single = build_raw_idat_png(4, 2, 8, 2, &[z]);
        assert_eq!(decode_rgba8(&single, limits).unwrap_err(), expected, "single {label}");
        assert_eq!(PngRowReader::new(&single, limits).unwrap_err(), expected, "ref single {label}");
        if z.len() >= 2 {
            let (a, b) = z.split_at(z.len() / 2);
            let multi = build_raw_idat_png(4, 2, 8, 2, &[a, b]);
            assert_eq!(decode_rgba8(&multi, limits).unwrap_err(), expected, "multi {label}");
            assert_eq!(PngRowReader::new(&multi, limits).unwrap_err(), expected, "ref multi {label}");
        }
    };

    assert_eq!(
        decode_rgba8(&build_raw_idat_png(4, 2, 8, 2, &[&[]]), limits).unwrap_err(),
        CodecError::UnexpectedEof
    );
    check_rgb_err(&valid_z[..valid_z.len() - 1], CodecError::UnexpectedEof, "truncated");
    check_rgb_err(&compress_zlib(&[0u8; 25], 1), CodecError::UnexpectedEof, "short");
    check_rgb_err(
        &compress_zlib(&[0u8; 27], 0),
        CodecError::MemoryLimitExceeded { needed: Some(27), max: 26 },
        "oversized_stored",
    );
    let over_huff = compress_zlib(&[0u8; 27], 1);
    let over_single = build_raw_idat_png(4, 2, 8, 2, &[&over_huff]);
    for png in [over_single.clone(), split_idat(&over_single, 3)] {
        assert_eq!(
            decode_rgba8(&png, limits).unwrap_err(),
            PngRowReader::new(&png, limits).unwrap_err()
        );
    }

    let mut trailing_z = valid_z.clone();
    trailing_z.push(0x00);
    check_rgb_err(&trailing_z, CodecError::TrailingData, "trailing_inline");
    assert_eq!(
        decode_rgba8(&build_raw_idat_png(4, 2, 8, 2, &[&valid_z, &[0x00]]), limits).unwrap_err(),
        CodecError::TrailingData
    );

    let mut bad_adler = valid_z.clone();
    *bad_adler.last_mut().unwrap() ^= 0xff;
    check_rgb_err(&bad_adler, CodecError::Deflate(DeflateError::ChecksumMismatch), "bad_adler");

    for base in [&ok_single, &ok_multi] {
        let mut bad_crc = base.clone();
        let idat_crc_byte = bad_crc.len() - 13;
        bad_crc[idat_crc_byte] ^= 0xff;
        assert!(matches!(
            decode_rgba8(&bad_crc, limits).unwrap_err(),
            CodecError::CrcMismatch { chunk, .. } if &chunk == b"IDAT"
        ));
    }

    // Fixed-Huffman zlib streams with LZ77 back-references reaching into the zeroed tail prefix:
    // dist=1 at output byte 0 (slow path on 4x2, tail_start=6) and dist=2 after 1 literal with
    // >=16 trailing bytes (triggers `inflate_huffman_fast` on 20x10, tail_start=190).
    let backref_at_zero = [0x78u8, 0x01, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
    check_rgb_err(&backref_at_zero, CodecError::Deflate(DeflateError::InvalidDistance), "lz77_zero");
    let backref_after_one_fast = [
        0x78u8, 0x01, 0x63, 0x00, 0x42, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06,
        0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x00, 0x00, 0x00, 0x00, 0x01,
    ];
    let (fa, fb) = backref_after_one_fast.split_at(backref_after_one_fast.len() / 2);
    for png in [
        build_raw_idat_png(20, 10, 8, 2, &[&backref_after_one_fast]),
        build_raw_idat_png(20, 10, 8, 2, &[fa, fb]),
    ] {
        assert_eq!(
            decode_rgba8(&png, limits).unwrap_err(),
            CodecError::Deflate(DeflateError::InvalidDistance)
        );
    }

    // `decode_rgb8` narrow path: 4x2 Grayscale8 -> expected_raw=10, out_len=24, tail_start=14.
    assert_eq!(
        decode_rgb8(&build_raw_idat_png(4, 2, 8, 0, &[&compress_zlib(&[0u8; 11], 0)]), limits)
            .unwrap_err(),
        CodecError::MemoryLimitExceeded { needed: Some(11), max: 10 }
    );
    assert_eq!(
        decode_rgb8(&build_raw_idat_png(4, 2, 8, 0, &[&compress_zlib(&[0u8; 9], 1)]), limits)
            .unwrap_err(),
        CodecError::UnexpectedEof
    );
    assert_eq!(
        decode_rgb8(&build_raw_idat_png(4, 2, 8, 0, &[&backref_at_zero]), limits).unwrap_err(),
        CodecError::Deflate(DeflateError::InvalidDistance)
    );
}

fn with_empty_idats(png: &[u8]) -> Vec<u8> {
    let (mut out, mut pos, mut saw) = (PNG_SIGNATURE.to_vec(), 8usize, false);
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        let is_idat = &png[pos + 4..pos + 8] == b"IDAT";
        if is_idat && !saw { out.extend_from_slice(&make_chunk(*b"IDAT", &[])); saw = true; }
        out.extend_from_slice(&png[pos..pos + 12 + len]);
        if is_idat { out.extend_from_slice(&make_chunk(*b"IDAT", &[])); }
        pos += 12 + len;
    }
    out
}

fn filter_row(ftype: u8, bpp: usize, prev: &[u8], row: &[u8], out: &mut Vec<u8>) {
    out.push(ftype);
    for (i, &cur) in row.iter().enumerate() {
        let (a, b) = (if i >= bpp { row[i - bpp] } else { 0 }, prev.get(i).copied().unwrap_or(0));
        let c = if i >= bpp { prev.get(i - bpp).copied().unwrap_or(0) } else { 0 };
        let pred = match ftype {
            0 => 0, 1 => a, 2 => b, 3 => ((u16::from(a) + u16::from(b)) >> 1) as u8,
            _ => {
                let (ai, bi, ci) = (i16::from(a), i16::from(b), i16::from(c));
                let p = ai + bi - ci;
                let (pa, pb, pc) = ((p - ai).abs(), (p - bi).abs(), (p - ci).abs());
                if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
            }
        };
        out.push(cur.wrapping_sub(pred));
    }
}

fn build_adam7_filtered(w: u32, h: u32, ct: ColorType, depth: BitDepth, native: &[u8]) -> Vec<u8> {
    const PASS: [[u32; 4]; 7] = [[0,0,8,8],[4,0,8,8],[0,4,4,8],[2,0,4,4],[0,2,2,4],[1,0,2,2],[0,1,1,2]];
    let (bits, ch) = (usize::from(depth.bits()), ct.channels());
    let (full_rb, bpp) = (((w as usize) * ch * bits).div_ceil(8), (ch * bits).div_ceil(8));
    let (mut filtered, mut row_idx) = (Vec::new(), 1u8);
    for [x0, y0, dx, dy] in PASS {
        if w <= x0 || h <= y0 { continue; }
        let (pw, ph) = (((w - 1 - x0) / dx + 1) as usize, ((h - 1 - y0) / dy + 1) as usize);
        let (prb, mut prev) = ((pw * ch * bits).div_ceil(8), Vec::new());
        for py in 0..ph {
            let src = &native[((y0 as usize) + py * (dy as usize)) * full_rb..];
            let mut cur = vec![0u8; prb];
            for px in 0..pw {
                let x = (x0 as usize) + px * (dx as usize);
                if bits >= 8 {
                    let pb = ch * (bits / 8);
                    cur[px * pb..(px + 1) * pb].copy_from_slice(&src[x * pb..(x + 1) * pb]);
                } else {
                    let (mask, ppb) = ((1u8 << bits) - 1, 8 / bits);
                    let v = (src[x / ppb] >> (bits * (ppb - 1 - (x % ppb)))) & mask;
                    cur[px / ppb] |= v << (bits * (ppb - 1 - (px % ppb)));
                }
            }
            filter_row(row_idx % 5, bpp, &prev, &cur, &mut filtered);
            prev = cur;
            row_idx = row_idx.wrapping_add(1);
        }
    }
    filtered
}

fn build_png_chunks(ihdr: [u8; 13], extra: &[([u8; 4], &[u8])], idats: &[&[u8]]) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
    for &(kind, data) in extra { out.extend_from_slice(&make_chunk(kind, data)); }
    for part in idats { out.extend_from_slice(&make_chunk(*b"IDAT", part)); }
    out.extend_from_slice(&make_chunk(*b"IEND", &[]));
    out
}

#[test]
fn wide_stream_and_row_reader_match_across_formats_filters_and_chunks() {
    let limits = DecodeLimits::default();
    let (trns_rgb16, trns_gray16) = ([0x12u8, 0x34, 0x56, 0x78, 0x9a, 0xbc], [0xabu8, 0xcd]);
    let formats: [(ColorType, BitDepth, Option<&[u8]>); 7] = [
        (ColorType::Rgba, BitDepth::Eight, None), (ColorType::Rgba, BitDepth::Sixteen, None),
        (ColorType::Rgb, BitDepth::Sixteen, None), (ColorType::Rgb, BitDepth::Sixteen, Some(&trns_rgb16)),
        (ColorType::GrayscaleAlpha, BitDepth::Sixteen, None),
        (ColorType::Grayscale, BitDepth::Sixteen, None), (ColorType::Grayscale, BitDepth::Sixteen, Some(&trns_gray16)),
    ];
    let mut seed = 3301u64;
    for (ct, depth, trns) in formats {
        let opaque = !ct.has_alpha() && trns.is_none();
        for (w, h) in [(1u32, 1u32), (3, 5), (17, 9)] {
            let rb = ((w as usize) * ct.channels() * usize::from(depth.bits())).div_ceil(8);
            seed = seed.wrapping_add(1);
            let mut raw = prng_bytes(seed, rb * (h as usize));
            if let Some(t) = trns { raw[..t.len()].copy_from_slice(t); }
            for filter in [FilterStrategy::None, FilterStrategy::Sub, FilterStrategy::Up, FilterStrategy::Average, FilterStrategy::Paeth] {
                let opts = EncodeOptions { compression: 1, filter, ..Default::default() };
                let single = encode_raw(w, h, ct, depth, &raw, None, trns, &opts).unwrap();
                let multi = split_idat(&single, 7);
                let padded = with_empty_idats(&multi);
                let exp_s = row_reader_rgba8(&single, AlphaMode::Straight, w, h);
                let exp_p = row_reader_rgba8(&single, AlphaMode::Premultiplied, w, h);
                let exp_rgb = if opaque { Some(row_reader_rgb8(&multi, w, h)) } else { None };
                assert_eq!(row_reader_rgba8(&multi, AlphaMode::Straight, w, h), exp_s);
                let (mut sr, mut sr_out, mut sr_row) = (PngStreamReader::new(&padded, limits).unwrap(), Vec::new(), vec![0u8; (w as usize) * 4]);
                while sr.next_row_rgba8(AlphaMode::Premultiplied, &mut sr_row).unwrap() { sr_out.extend_from_slice(&sr_row); }
                assert_eq!(sr_out, exp_p);
                for png in [&single, &multi, &padded] {
                    assert_eq!(decode_rgba8(png, limits).unwrap().pixels, exp_s);
                    assert_eq!(decode_premultiplied_rgba8(png, limits).unwrap().pixels, exp_p);
                    assert_eq!(decode_raw(png, limits).unwrap().pixels, raw);
                    if let Some(rgb) = &exp_rgb { assert_eq!(&decode_rgb8(png, limits).unwrap().pixels, rgb); }
                }
            }
        }
    }
    // Wide RGBA16 exceeding the 32 KiB DEFLATE window (80 * 513 = 41_040 bytes).
    let (raw16, opts) = (prng_bytes(3399, 64 * 80 * 8), EncodeOptions { compression: 1, filter: FilterStrategy::Paeth, ..Default::default() });
    let big = encode_raw(64, 80, ColorType::Rgba, BitDepth::Sixteen, &raw16, None, None, &opts).unwrap();
    let big_m = split_idat(&big, 1024);
    let exp_big = row_reader_rgba8(&big, AlphaMode::Premultiplied, 64, 80);
    assert_eq!(decode_premultiplied_rgba8(&big, limits).unwrap().pixels, exp_big);
    assert_eq!(decode_premultiplied_rgba8(&big_m, limits).unwrap().pixels, exp_big);
    let (mut rr, mut rr_raw, mut rbuf) = (PngRowReader::new(&big_m, limits).unwrap(), Vec::new(), [0u8; 64 * 8]);
    while rr.next_row_raw(&mut rbuf).unwrap() { rr_raw.extend_from_slice(&rbuf); }
    assert_eq!(rr_raw, raw16);
}

#[test]
fn adam7_stream_matches_non_interlaced_across_sizes_depths_trns_and_apng() {
    let limits = DecodeLimits::default();
    let pal = [[10u8, 20, 30], [40, 80, 120], [200, 150, 50], [5, 250, 128]];
    let pal_flat: Vec<u8> = pal.iter().copied().flatten().collect();
    let (trns_idx, trns_rgb16, trns_gray16) = ([0u8, 128, 255], [1u8, 2, 3, 4, 5, 6], [0u8, 0x7f]);
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() };
    let mut seed = 4401u64;
    for (ct, depth, with_pal, trns) in [
        (ColorType::Rgba, BitDepth::Eight, false, None), (ColorType::Rgba, BitDepth::Sixteen, false, None),
        (ColorType::Rgb, BitDepth::Sixteen, false, None), (ColorType::Rgb, BitDepth::Sixteen, false, Some(&trns_rgb16[..])),
        (ColorType::Grayscale, BitDepth::Sixteen, false, None), (ColorType::Grayscale, BitDepth::Sixteen, false, Some(&trns_gray16[..])),
        (ColorType::Grayscale, BitDepth::Four, false, None), (ColorType::Indexed, BitDepth::Eight, true, Some(&trns_idx[..])),
    ] {
        for (w, h) in [(1u32, 1u32), (3, 5), (8, 8), (9, 9)] {
            let rb = ((w as usize) * ct.channels() * usize::from(depth.bits())).div_ceil(8);
            seed = seed.wrapping_add(1);
            let mut raw = prng_bytes(seed, rb * (h as usize));
            if with_pal { raw.iter_mut().for_each(|b| *b %= 4); } else if let Some(t) = trns { raw[..t.len()].copy_from_slice(t); }
            if depth == BitDepth::Four && w % 2 == 1 { raw.chunks_exact_mut(rb).for_each(|r| r[rb - 1] &= 0xf0); }
            let pal_arg = if with_pal { Some(&pal[..]) } else { None };
            let flat = encode_raw(w, h, ct, depth, &raw, pal_arg, trns, &opts).unwrap();
            let mut ihdr = ihdr_payload(w, h, depth.bits(), ct as u8);
            ihdr[12] = 1;
            let mut extra: Vec<([u8; 4], &[u8])> = Vec::new();
            if with_pal { extra.push((*b"PLTE", &pal_flat)); }
            if let Some(t) = trns { extra.push((*b"tRNS", t)); }
            let z = compress_zlib(&build_adam7_filtered(w, h, ct, depth, &raw), 2);
            let single = build_png_chunks(ihdr, &extra, &[&z]);
            let multi = with_empty_idats(&split_idat(&single, 11));
            let exp_s = row_reader_rgba8(&flat, AlphaMode::Straight, w, h);
            let exp_p = row_reader_rgba8(&flat, AlphaMode::Premultiplied, w, h);
            let exp_rgb = if !ct.has_alpha() && trns.is_none() { Some(row_reader_rgb8(&flat, w, h)) } else { None };
            for png in [&single, &multi] {
                assert_eq!(decode_rgba8(png, limits).unwrap().pixels, exp_s);
                assert_eq!(decode_premultiplied_rgba8(png, limits).unwrap().pixels, exp_p);
                assert_eq!(decode_raw(png, limits).unwrap().pixels, raw);
                if let Some(rgb) = &exp_rgb { assert_eq!(&decode_rgb8(png, limits).unwrap().pixels, rgb); }
            }
        }
    }
    // Adam7 3x5 RGBA16 APNG sub-frame split across fdAT chunks with an empty fdAT and tEXt.
    let (sub, def_raw) = (prng_bytes(4499, 3 * 5 * 8), [0u8; 5 * 6 * 8]);
    let def_z = compress_zlib(&build_adam7_filtered(5, 6, ColorType::Rgba, BitDepth::Sixteen, &def_raw), 1);
    let sub_z = compress_zlib(&build_adam7_filtered(3, 5, ColorType::Rgba, BitDepth::Sixteen, &sub), 1);
    let (mid, mut ihdr) = (sub_z.len() / 2, ihdr_payload(5, 6, 16, 6));
    ihdr[12] = 1;
    let (mut fd1, mut fd3) = (1u32.to_be_bytes().to_vec(), 3u32.to_be_bytes().to_vec());
    fd1.extend_from_slice(&sub_z[..mid]);
    fd3.extend_from_slice(&sub_z[mid..]);
    let mut apng = PNG_SIGNATURE.to_vec();
    for c in [
        make_chunk(*b"IHDR", &ihdr), make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]),
        make_chunk(*b"IDAT", &def_z), make_chunk(*b"fcTL", &fctl_payload(0, 3, 5)),
        make_chunk(*b"fdAT", &fd1), make_chunk(*b"fdAT", &2u32.to_be_bytes()),
        make_chunk(*b"tEXt", b"k\0v"), make_chunk(*b"fdAT", &fd3), make_chunk(*b"IEND", &[]),
    ] { apng.extend_from_slice(&c); }
    let exp_sub = encode_raw(3, 5, ColorType::Rgba, BitDepth::Sixteen, &sub, None, None, &opts).unwrap();
    let got = ApngDecoder::new(&apng, limits).unwrap().next_frame(AlphaMode::Premultiplied).unwrap().unwrap();
    assert_eq!(got.pixels, row_reader_rgba8(&exp_sub, AlphaMode::Premultiplied, 3, 5));
}

#[test]
fn wide_adam7_and_row_reader_reject_corrupt_streams() {
    let limits = DecodeLimits::default();
    let check_cases = |ihdr: [u8; 13], raw_len: usize, mode: u8| {
        let ok_z = compress_zlib(&vec![0u8; raw_len], 1);
        let run = |png: &[u8]| match mode {
            0 => decode_rgba8(png, limits).unwrap_err(), 1 => decode_premultiplied_rgba8(png, limits).unwrap_err(),
            2 => decode_rgb8(png, limits).unwrap_err(), 3 => decode_raw(png, limits).unwrap_err(),
            _ => PngRowReader::new(png, limits).unwrap_err(),
        };
        assert_eq!(run(&build_png_chunks(ihdr, &[], &[&[]])), CodecError::UnexpectedEof);
        let (short_z, over_z) = (compress_zlib(&vec![0u8; raw_len - 1], 1), compress_zlib(&vec![0u8; raw_len + 1], 0));
        let (mut trail_z, mut bad_adler) = (ok_z.clone(), ok_z.clone());
        trail_z.push(0x00);
        *bad_adler.last_mut().unwrap() ^= 0xff;
        let over_err = CodecError::MemoryLimitExceeded { needed: Some(raw_len + 1), max: raw_len };
        for (z, expected) in [
            (&ok_z[..ok_z.len() - 1], CodecError::UnexpectedEof),
            (short_z.as_slice(), CodecError::UnexpectedEof), (over_z.as_slice(), over_err),
            (trail_z.as_slice(), CodecError::TrailingData),
            (bad_adler.as_slice(), CodecError::Deflate(DeflateError::ChecksumMismatch)),
        ] {
            let (a, b) = z.split_at(z.len() / 2);
            assert_eq!(run(&build_png_chunks(ihdr, &[], &[z])), expected, "mode={mode}");
            assert_eq!(run(&build_png_chunks(ihdr, &[], &[a, b])), expected, "mode={mode}");
        }
        let over_h = compress_zlib(&vec![0u8; raw_len + 1], 1);
        assert!(matches!(run(&build_png_chunks(ihdr, &[], &[&over_h])), CodecError::MemoryLimitExceeded { max, .. } if max == raw_len));
        assert_eq!(run(&build_png_chunks(ihdr, &[], &[&ok_z, &[0x00]])), CodecError::TrailingData);
        let (a, b) = ok_z.split_at(ok_z.len() / 2);
        let mut bad_crc = build_png_chunks(ihdr, &[], &[a, b]);
        let crc_pos = bad_crc.len() - 13;
        bad_crc[crc_pos] ^= 0xff;
        assert!(matches!(run(&bad_crc), CodecError::CrcMismatch { chunk, .. } if &chunk == b"IDAT"));
    };
    let (mut a7_rgba16, mut a7_rgb16, mut a7_big) =
        (ihdr_payload(3, 3, 16, 6), ihdr_payload(3, 3, 16, 2), ihdr_payload(64, 64, 16, 6));
    (a7_rgba16[12], a7_rgb16[12], a7_big[12]) = (1, 1, 1);
    for (ihdr, raw_len, mode) in [
        (ihdr_payload(2, 2, 16, 6), 34, 0), (ihdr_payload(2, 2, 8, 6), 18, 1),
        (ihdr_payload(2, 2, 16, 2), 26, 2), (a7_rgba16, 78, 0), (a7_rgba16, 78, 3),
        (a7_rgb16, 60, 2), (ihdr_payload(2, 2, 16, 6), 34, 4),
        (ihdr_payload(64, 80, 16, 6), 41_040, 0), (a7_big, 32_888, 0),
    ] { check_cases(ihdr, raw_len, mode); }
    let ok1 = compress_zlib(&[0, 1, 2, 3, 4], 1);
    let mut bad_empty = build_png_chunks(ihdr_payload(1, 1, 8, 6), &[], &[&ok1, &[]]);
    let bad_len = bad_empty.len();
    bad_empty[bad_len - 13] ^= 0xff;
    let mut sr = PngStreamReader::new(&bad_empty, limits).unwrap();
    assert!(matches!(sr.next_row_rgba8(AlphaMode::Straight, &mut [0u8; 4]), Err(CodecError::CrcMismatch { chunk, .. }) if &chunk == b"IDAT"));
}

#[test]
fn tight_budget_uses_single_shot_and_rejects_oversized_wide_and_adam7() {
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() };
    let wide1 = encode_raw(1, 1, ColorType::Rgba, BitDepth::Sixteen, &[1, 2, 3, 4, 5, 6, 7, 8], None, None, &opts).unwrap();
    assert_eq!(decode_rgba8(&wide1, DecodeLimits::new(1, 1, 1, 9)).unwrap().pixels, [1, 3, 5, 7]);
    assert!(matches!(decode_rgba8(&wide1, DecodeLimits::new(1, 1, 1, 8)), Err(CodecError::MemoryLimitExceeded { needed: Some(9), max: 8 })));
    let mut a7_ihdr = ihdr_payload(1, 1, 8, 6);
    a7_ihdr[12] = 1;
    let a7_1 = build_png_chunks(a7_ihdr, &[], &[&compress_zlib(&[0, 10, 20, 30, 40], 1)]);
    assert_eq!(decode_rgba8(&a7_1, DecodeLimits::new(1, 1, 1, 5)).unwrap().pixels, [10, 20, 30, 40]);
    assert!(matches!(decode_rgba8(&a7_1, DecodeLimits::new(1, 1, 1, 4)), Err(CodecError::MemoryLimitExceeded { needed: Some(5), max: 4 })));
    let big_z = compress_zlib(&[0u8; 41_040], 1);
    let big = build_png_chunks(ihdr_payload(64, 80, 16, 6), &[], &[&big_z]);
    assert!(matches!(decode_rgba8(&big, DecodeLimits::new(64, 80, 5120, 20_000)), Err(CodecError::MemoryLimitExceeded { .. })));
    assert!(matches!(decode_rgba8(&big, DecodeLimits::new(64, 80, 5120, 41_039)), Err(CodecError::MemoryLimitExceeded { needed: Some(41_040), max: 41_039 })));
    assert_eq!(decode_rgba8(&big, DecodeLimits::new(64, 80, 5120, 41_040)).unwrap().pixels.len(), 20_480);
}
