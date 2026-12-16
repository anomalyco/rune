use rune_codecs::png::{
    ApngDecoder, EncodeOptions, FilterStrategy, PNG_SIGNATURE, PngStreamReader, decode_rgba8,
    encode_rgba8_with_options, read_info,
};
use rune_codecs::{AlphaMode, CodecError, DecodeLimits};
use rune_deflate::Crc32;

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
