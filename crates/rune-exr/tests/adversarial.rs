use std::mem::size_of;

use rune_exr::{
    Box2i, Channel, Chromaticities, Compression, DecodeScratch, EXR_MAGIC, EncodeOptions, ExrError,
    ExrLimits, LineOrder, PIZ_TABLE_BYTES, decode_display_f32, decode_info, decode_rgba_f16,
    decode_rgba_f16_with_scratch, decode_rgba_f32, encode_rgba_f16, encode_rgba_f32,
    encode_rgba_f32_with_options, is_exr,
};

fn push_attr(out: &mut Vec<u8>, name: &str, kind: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(kind.as_bytes());
    out.push(0);
    out.extend_from_slice(&(value.len() as i32).to_le_bytes());
    out.extend_from_slice(value);
}

fn box2i_bytes(x0: i32, y0: i32, x1: i32, y1: i32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&x0.to_le_bytes());
    b[4..8].copy_from_slice(&y0.to_le_bytes());
    b[8..12].copy_from_slice(&x1.to_le_bytes());
    b[12..16].copy_from_slice(&y1.to_le_bytes());
    b
}

fn chlist_bytes(channels: &[(&str, i32, i32, i32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, ptype, xs, ys) in channels {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(&ptype.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&xs.to_le_bytes());
        out.extend_from_slice(&ys.to_le_bytes());
    }
    out.push(0);
    out
}

fn minimal_header(
    flags: u32,
    data: (i32, i32, i32, i32),
    disp: (i32, i32, i32, i32),
    compression: u8,
    line_order: u8,
    chlist: &[u8],
    extra: &[(&str, &str, &[u8])],
) -> Vec<u8> {
    let mut out = EXR_MAGIC.to_vec();
    out.extend_from_slice(&flags.to_le_bytes());
    push_attr(&mut out, "channels", "chlist", chlist);
    push_attr(&mut out, "compression", "compression", &[compression]);
    push_attr(&mut out, "dataWindow", "box2i", &box2i_bytes(data.0, data.1, data.2, data.3));
    push_attr(&mut out, "displayWindow", "box2i", &box2i_bytes(disp.0, disp.1, disp.2, disp.3));
    push_attr(&mut out, "lineOrder", "lineOrder", &[line_order]);
    push_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    push_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
    push_attr(&mut out, "screenWindowWidth", "float", &1.0f32.to_le_bytes());
    for &(n, k, v) in extra {
        push_attr(&mut out, n, k, v);
    }
    out.push(0);
    out
}

fn with_single_chunk(mut hdr: Vec<u8>, y: i32, payload: &[u8]) -> Vec<u8> {
    let off = (hdr.len() + 8) as u64;
    hdr.extend_from_slice(&off.to_le_bytes());
    hdr.extend_from_slice(&y.to_le_bytes());
    hdr.extend_from_slice(&(payload.len() as i32).to_le_bytes());
    hdr.extend_from_slice(payload);
    hdr
}

#[test]
fn bad_magic_and_every_truncation_prefix_fail_cleanly() {
    assert!(!is_exr(&[]));
    assert!(!is_exr(&[0x76, 0x2f, 0x31]));
    assert!(!is_exr(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(decode_info(&[], ExrLimits::default()), Err(ExrError::UnexpectedEof));
    assert_eq!(decode_info(&[0x76, 0x2f], ExrLimits::default()), Err(ExrError::UnexpectedEof));
    assert_eq!(decode_info(b"\x89PNG\r\n\x1a\n", ExrLimits::default()), Err(ExrError::InvalidSignature));

    let px = vec![0.5f32; 8 * 4 * 4];
    for comp in [Compression::None, Compression::Rle, Compression::Zips, Compression::Zip] {
        let valid = encode_rgba_f32(8, 4, &px, comp).unwrap();
        for cut in 0..valid.len() {
            assert!(
                decode_rgba_f32(&valid[..cut], ExrLimits::default()).is_err(),
                "{comp:?} truncated at {cut}/{} must fail",
                valid.len()
            );
        }
    }
}

#[test]
fn version_flags_and_part_type_rejections() {
    let ch = chlist_bytes(&[("Y", 1, 1, 1)]);
    let lim = ExrLimits::default();
    assert_eq!(decode_info(&minimal_header(1, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::UnsupportedVersion(1)));
    assert_eq!(decode_info(&minimal_header(3, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::UnsupportedVersion(3)));
    assert_eq!(decode_info(&minimal_header(2 | 0x0100, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::UnsupportedFlags(2 | 0x0100)));
    assert_eq!(decode_info(&minimal_header(2 | 0x2000, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::UnsupportedFlags(2 | 0x2000)));
    assert_eq!(decode_info(&minimal_header(2 | 0x0200 | 0x0800, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2 | 0x0200 | 0x1000, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2 | 0x0200, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2 | 0x0800, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::UnsupportedDeep));
    assert_eq!(decode_info(&minimal_header(2 | 0x1000, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[("type", "string", b"tiledimage")]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[("type", "string", b"deepscanline")]), lim), Err(ExrError::UnsupportedDeep));
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ch, &[("type", "string", b"unknown")]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 2, &ch, &[]), lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 99, 0, &ch, &[]), lim), Err(ExrError::UnsupportedCompression(99)));
}

#[test]
fn overflow_windows_and_limits_enforced() {
    let ch = chlist_bytes(&[("Y", 1, 1, 1)]);
    let lim = ExrLimits::default();

    // i32::MIN..=i32::MAX has span 2^32 (overflows u32).
    assert_eq!(
        decode_info(&minimal_header(2, (i32::MIN, 0, i32::MAX, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim),
        Err(ExrError::InvalidDimensions)
    );
    assert_eq!(
        decode_info(&minimal_header(2, (0, 0, 0, 0), (0, i32::MIN, 0, i32::MAX), 0, 0, &ch, &[]), lim),
        Err(ExrError::InvalidDimensions)
    );
    // Inverted windows.
    assert_eq!(
        decode_info(&minimal_header(2, (5, 0, 4, 0), (0, 0, 0, 0), 0, 0, &ch, &[]), lim),
        Err(ExrError::InvalidDimensions)
    );
    assert_eq!(
        decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 5, 0, 4), 0, 0, &ch, &[]), lim),
        Err(ExrError::InvalidDimensions)
    );

    // Spoofed tiny displayWindow hiding huge dataWindow.
    let spoofed = minimal_header(2, (0, 0, 19_999, 19_999), (0, 0, 7, 7), 0, 0, &ch, &[]);
    assert!(matches!(decode_info(&spoofed, lim), Err(ExrError::DimensionsExceeded { .. })));

    // Pixel and byte limits.
    let valid = encode_rgba_f32(8, 4, &vec![0.0; 128], Compression::None).unwrap();
    let tight_w = ExrLimits { max_width: 7, ..lim };
    assert!(matches!(decode_rgba_f32(&valid, tight_w), Err(ExrError::DimensionsExceeded { .. })));
    let tight_px = ExrLimits { max_pixels: 31, ..lim };
    assert!(matches!(decode_rgba_f32(&valid, tight_px), Err(ExrError::PixelsExceeded { .. })));
    let tight_b = ExrLimits { max_bytes: 8 * 4 * 16 - 1, ..lim };
    assert!(matches!(decode_rgba_f32(&valid, tight_b), Err(ExrError::MemoryLimitExceeded { .. })));
    let tight_h = ExrLimits { max_header_bytes: 32, ..lim };
    assert_eq!(decode_info(&valid, tight_h), Err(ExrError::HeaderTooLarge { max: 32 }));
    let tiny_h = ExrLimits { max_header_bytes: 4, ..lim };
    assert_eq!(decode_info(&valid, tiny_h), Err(ExrError::HeaderTooLarge { max: 4 }));

    // Channel count and channel-list byte accounting (Vec<Channel> + String names).
    let tight_c = ExrLimits { max_channels: 3, ..lim };
    assert_eq!(decode_info(&valid, tight_c), Err(ExrError::ChannelsExceeded { max: 3 }));
    let ch_exact = 4 * size_of::<Channel>() + 4; // A, B, G, R
    assert!(decode_info(&valid, ExrLimits { max_bytes: ch_exact, ..lim }).is_ok());
    assert!(matches!(
        decode_info(&valid, ExrLimits { max_bytes: ch_exact - 1, ..lim }),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));
    let long_name = "Y_".to_owned() + &"n".repeat(200);
    let long_ch = chlist_bytes(&[(long_name.as_str(), 1, 1, 1)]);
    let long_hdr = minimal_header(2 | 0x0400, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &long_ch, &[]);
    let long_need = size_of::<Channel>() + long_name.len();
    assert!(decode_info(&long_hdr, ExrLimits { max_bytes: long_need, ..lim }).is_ok());
    assert!(matches!(
        decode_info(&long_hdr, ExrLimits { max_bytes: long_need - 1, ..lim }),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));

    // Header attribute with size = i32::MAX fails immediately without reading past max_header_bytes.
    let mut bomb_attr = EXR_MAGIC.to_vec();
    bomb_attr.extend_from_slice(&2u32.to_le_bytes());
    bomb_attr.extend_from_slice(b"junk\0bytes\0");
    bomb_attr.extend_from_slice(&i32::MAX.to_le_bytes());
    assert!(matches!(decode_info(&bomb_attr, lim), Err(ExrError::HeaderTooLarge { .. })));

    // Negative attribute size.
    let mut neg_attr = EXR_MAGIC.to_vec();
    neg_attr.extend_from_slice(&2u32.to_le_bytes());
    neg_attr.extend_from_slice(b"junk\0bytes\0");
    neg_attr.extend_from_slice(&(-5i32).to_le_bytes());
    assert_eq!(decode_info(&neg_attr, lim), Err(ExrError::InvalidHeader));
}

#[test]
fn malformed_channels_attributes_and_long_name_bounds() {
    let lim = ExrLimits::default();
    let ok_ch = chlist_bytes(&[("Y", 1, 1, 1)]);

    // Empty chlist, duplicate channel, bad pixel type, zero sampling, trailing byte.
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &[0], &[]), lim), Err(ExrError::InvalidHeader));
    let dup = chlist_bytes(&[("Y", 1, 1, 1), ("Y", 1, 1, 1)]);
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &dup, &[]), lim), Err(ExrError::InvalidHeader));
    let bad_pt = chlist_bytes(&[("Y", 9, 1, 1)]);
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &bad_pt, &[]), lim), Err(ExrError::InvalidHeader));
    let bad_samp = chlist_bytes(&[("Y", 1, 0, 1)]);
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &bad_samp, &[]), lim), Err(ExrError::InvalidHeader));
    let mut trailing = ok_ch.clone();
    trailing.push(0);
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &trailing, &[]), lim), Err(ExrError::InvalidHeader));

    // Subsampled channel rejected consistently by both decode_info and decode_*.
    let sub = chlist_bytes(&[("Y", 1, 2, 1)]);
    let sub_exr = with_single_chunk(minimal_header(2, (0, 0, 1, 0), (0, 0, 1, 0), 0, 0, &sub, &[]), 0, &[0, 0]);
    assert_eq!(decode_info(&sub_exr, lim), Err(ExrError::UnsupportedSubsampling));
    assert_eq!(decode_rgba_f32(&sub_exr, lim), Err(ExrError::UnsupportedSubsampling));

    // Missing RGB/Y (only Z).
    let z_ch = chlist_bytes(&[("Z", 2, 1, 1)]);
    let z_exr = with_single_chunk(minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &z_ch, &[]), 0, &[0; 4]);
    assert_eq!(decode_rgba_f32(&z_exr, lim), Err(ExrError::MissingChannels));

    // Duplicate known attribute, wrong chunkCount, non-finite chromaticities.
    let dup_attr = minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ok_ch, &[("compression", "compression", &[0])]);
    assert_eq!(decode_info(&dup_attr, lim), Err(ExrError::InvalidHeader));

    let bad_cc = with_single_chunk(
        minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ok_ch, &[("chunkCount", "int", &2i32.to_le_bytes())]),
        0,
        &[0, 0],
    );
    assert_eq!(decode_info(&bad_cc, lim), Err(ExrError::InvalidHeader));
    assert_eq!(decode_rgba_f32(&bad_cc, lim), Err(ExrError::InvalidHeader));

    let mut nan_chr = [0u8; 32];
    nan_chr[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
    let bad_chr = minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ok_ch, &[("chromaticities", "chromaticities", &nan_chr)]);
    assert_eq!(decode_info(&bad_chr, lim), Err(ExrError::InvalidHeader));

    // 32-byte attribute name without long-names flag vs 256-byte name with long-names flag.
    let n32 = "a".repeat(32);
    assert_eq!(decode_info(&minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ok_ch, &[(&n32, "string", b"x")]), lim), Err(ExrError::InvalidHeader));
    assert!(decode_info(&minimal_header(2 | 0x0400, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ok_ch, &[(&n32, "string", b"x")]), lim).is_ok());
    let n256 = "a".repeat(256);
    assert_eq!(decode_info(&minimal_header(2 | 0x0400, (0, 0, 0, 0), (0, 0, 0, 0), 0, 0, &ok_ch, &[(&n256, "string", b"x")]), lim), Err(ExrError::InvalidHeader));

    // Unsupported compression on decode fails before allocating pixel buffer.
    let dwaa = with_single_chunk(minimal_header(2, (0, 0, 0, 0), (0, 0, 0, 0), 8, 0, &ok_ch, &[]), 0, &[0]);
    assert_eq!(decode_rgba_f32(&dwaa, lim), Err(ExrError::UnsupportedCompression(8)));
    assert_eq!(decode_rgba_f16(&dwaa, lim), Err(ExrError::UnsupportedCompression(8)));
    assert_eq!(decode_display_f32(&dwaa, lim), Err(ExrError::UnsupportedCompression(8)));
}

#[test]
fn corrupt_offsets_chunks_rle_zlib_bomb_and_piz() {
    let lim = ExrLimits::default();
    let ch = chlist_bytes(&[("Y", 1, 1, 1)]);

    // Offset pointing into header, negative packed_size, oversized packed_size, short NONE, wrong y.
    let hdr = minimal_header(2, (0, 0, 1, 0), (0, 0, 1, 0), 0, 0, &ch, &[]); // 4 raw bytes
    let mut bad_off = hdr.clone();
    bad_off.extend_from_slice(&0u64.to_le_bytes());
    assert_eq!(decode_rgba_f32(&bad_off, lim), Err(ExrError::InvalidData));

    let mut neg_sz = hdr.clone();
    let off = (neg_sz.len() + 8) as u64;
    neg_sz.extend_from_slice(&off.to_le_bytes());
    neg_sz.extend_from_slice(&0i32.to_le_bytes());
    neg_sz.extend_from_slice(&(-1i32).to_le_bytes());
    assert_eq!(decode_rgba_f32(&neg_sz, lim), Err(ExrError::InvalidData));

    assert_eq!(decode_rgba_f32(&with_single_chunk(hdr.clone(), 1, &[0; 4]), lim), Err(ExrError::InvalidData));
    assert_eq!(decode_rgba_f32(&with_single_chunk(hdr.clone(), 0, &[0; 3]), lim), Err(ExrError::InvalidData));
    assert_eq!(decode_rgba_f32(&with_single_chunk(hdr, 0, &[0; 5]), lim), Err(ExrError::InvalidData));

    // Corrupt RLE chunks (4 raw bytes expected, packed < 4).
    let rle_hdr = minimal_header(2, (0, 0, 1, 0), (0, 0, 1, 0), 1, 0, &ch, &[]);
    assert!(decode_rgba_f32(&with_single_chunk(rle_hdr.clone(), 0, &[0xFE, 1]), lim).is_err()); // truncated literal
    assert!(decode_rgba_f32(&with_single_chunk(rle_hdr.clone(), 0, &[0x05]), lim).is_err()); // truncated repeat
    assert!(decode_rgba_f32(&with_single_chunk(rle_hdr.clone(), 0, &[0x05, 0]), lim).is_err()); // repeat 6 > 4
    assert!(decode_rgba_f32(&with_single_chunk(rle_hdr, 0, &[0x01, 0]), lim).is_err()); // short 2 < 4

    // Zlib decompression bomb: a 32 KiB zero zlib stream (~50 bytes compressed) stuffed into a
    // 512-pixel (1024-byte) ZIPS chunk must fail before expanding past 1024 bytes.
    let big_hdr = minimal_header(2, (0, 0, 511, 0), (0, 0, 511, 0), 2, 0, &ch, &[]);
    let bomb_exr_128k = encode_rgba_f16(256, 256, &vec![0u16; 256 * 256 * 4], Compression::Zip).unwrap();
    // Extract the compressed payload of the first chunk (represents 256*16*4*2 = 32 KiB of zeros).
    let mut p = 8usize;
    while bomb_exr_128k[p] != 0 {
        while bomb_exr_128k[p] != 0 { p += 1; }
        p += 1;
        while bomb_exr_128k[p] != 0 { p += 1; }
        p += 1;
        let sz = i32::from_le_bytes(bomb_exr_128k[p..p + 4].try_into().unwrap()) as usize;
        p += 4 + sz;
    }
    let chunk_off = u64::from_le_bytes(bomb_exr_128k[p + 1..p + 9].try_into().unwrap()) as usize;
    let chunk_sz = i32::from_le_bytes(bomb_exr_128k[chunk_off + 4..chunk_off + 8].try_into().unwrap()) as usize;
    let zlib_32k = &bomb_exr_128k[chunk_off + 8..chunk_off + 8 + chunk_sz];
    assert!(zlib_32k.len() < 1024);
    assert!(matches!(
        decode_rgba_f16(&with_single_chunk(big_hdr.clone(), 0, zlib_32k), lim),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));

    // Trailing garbage after a valid zlib stream.
    let small_valid = encode_rgba_f16(128, 1, &vec![0u16; 128 * 4], Compression::Zips).unwrap();
    let mut sp = 8usize;
    while small_valid[sp] != 0 {
        while small_valid[sp] != 0 { sp += 1; }
        sp += 1;
        while small_valid[sp] != 0 { sp += 1; }
        sp += 1;
        let sz = i32::from_le_bytes(small_valid[sp..sp + 4].try_into().unwrap()) as usize;
        sp += 4 + sz;
    }
    let soff = u64::from_le_bytes(small_valid[sp + 1..sp + 9].try_into().unwrap()) as usize;
    let ssz = i32::from_le_bytes(small_valid[soff + 4..soff + 8].try_into().unwrap()) as usize;
    let mut with_trail = small_valid[..soff + 4].to_vec();
    with_trail.extend_from_slice(&((ssz + 1) as i32).to_le_bytes());
    with_trail.extend_from_slice(&small_valid[soff + 8..soff + 8 + ssz]);
    with_trail.push(0xAA);
    assert_eq!(decode_rgba_f16(&with_trail, lim), Err(ExrError::TrailingData));

    // Corrupt zlib header.
    assert!(decode_rgba_f16(&with_single_chunk(big_hdr, 0, &[0x00, 0x00, 0x00, 0x00]), lim).is_err());

    // Corrupt PIZ payloads.
    let piz_hdr = minimal_header(2, (0, 0, 31, 0), (0, 0, 31, 0), 4, 0, &ch, &[]); // 64 raw bytes
    // max_nz == 8192 (out of bounds).
    let mut bad_piz = Vec::new();
    bad_piz.extend_from_slice(&0u16.to_le_bytes());
    bad_piz.extend_from_slice(&8192u16.to_le_bytes());
    assert_eq!(decode_rgba_f16(&with_single_chunk(piz_hdr.clone(), 0, &bad_piz), lim), Err(ExrError::InvalidData));
    // Truncated PIZ header.
    assert!(decode_rgba_f16(&with_single_chunk(piz_hdr.clone(), 0, &[0, 0]), lim).is_err());
    // Valid empty bitmap, im > i_m.
    let mut bad_im = Vec::new();
    bad_im.extend_from_slice(&8192u16.to_le_bytes());
    bad_im.extend_from_slice(&0u16.to_le_bytes());
    bad_im.extend_from_slice(&20u32.to_le_bytes());
    bad_im.extend_from_slice(&10u32.to_le_bytes());
    bad_im.extend_from_slice(&5u32.to_le_bytes());
    bad_im.extend_from_slice(&0u32.to_le_bytes());
    bad_im.extend_from_slice(&0u32.to_le_bytes());
    bad_im.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(decode_rgba_f16(&with_single_chunk(piz_hdr.clone(), 0, &bad_im), lim), Err(ExrError::InvalidData));
    // Incomplete/odd Huffman sum (2 symbols of length 2 -> sum = 2, then 1 odd at i=1).
    let mut bad_huf = Vec::new();
    bad_huf.extend_from_slice(&8192u16.to_le_bytes());
    bad_huf.extend_from_slice(&0u16.to_le_bytes());
    bad_huf.extend_from_slice(&23u32.to_le_bytes());
    bad_huf.extend_from_slice(&0u32.to_le_bytes()); // im = 0
    bad_huf.extend_from_slice(&1u32.to_le_bytes()); // i_m = 1
    bad_huf.extend_from_slice(&2u32.to_le_bytes()); // table_len = 2
    bad_huf.extend_from_slice(&8u32.to_le_bytes()); // n_bits = 8
    bad_huf.extend_from_slice(&0u32.to_le_bytes());
    // Two 6-bit lengths = 2, 2 -> 000010_000010_0000 = 0x08, 0x20.
    bad_huf.extend_from_slice(&[0x08, 0x20, 0x00]);
    assert_eq!(decode_rgba_f16(&with_single_chunk(piz_hdr, 0, &bad_huf), lim), Err(ExrError::InvalidData));

    // Invalid encode options & unsupported encode compressions.
    assert_eq!(encode_rgba_f32(0, 4, &[], Compression::None), Err(ExrError::InvalidDimensions));
    assert_eq!(encode_rgba_f32(2, 2, &[0.0; 12], Compression::None), Err(ExrError::InvalidBufferLength { expected: 16, actual: 12 }));
    assert_eq!(encode_rgba_f32(1, 1, &[0.0; 4], Compression::Piz), Err(ExrError::UnsupportedCompression(4)));
    assert_eq!(
        encode_rgba_f32_with_options(1, 1, &[0.0; 4], &EncodeOptions { line_order: LineOrder::RandomY, ..EncodeOptions::default() }),
        Err(ExrError::InvalidEncodeOptions)
    );
    assert_eq!(
        encode_rgba_f32_with_options(1, 1, &[0.0; 4], &EncodeOptions { pixel_aspect_ratio: 0.0, ..EncodeOptions::default() }),
        Err(ExrError::InvalidEncodeOptions)
    );
    assert_eq!(
        encode_rgba_f32_with_options(2, 1, &[0.0; 8], &EncodeOptions { data_window_origin: [i32::MAX, 0], ..EncodeOptions::default() }),
        Err(ExrError::InvalidDimensions)
    );
    assert_eq!(
        encode_rgba_f32_with_options(1, 1, &[0.0; 4], &EncodeOptions { display_window: Some(Box2i::new(5, 0, 4, 0)), ..EncodeOptions::default() }),
        Err(ExrError::InvalidDimensions)
    );
    let mut bad_c = Chromaticities::REC709;
    bad_c.white_x = f32::INFINITY;
    assert_eq!(
        encode_rgba_f32_with_options(1, 1, &[0.0; 4], &EncodeOptions { chromaticities: Some(bad_c), ..EncodeOptions::default() }),
        Err(ExrError::InvalidEncodeOptions)
    );
}
#[test]
fn piz_strict_bitmap_lut_and_huffman_trailing_validation() {
    let lim = ExrLimits::default();
    let ch = chlist_bytes(&[("Y", 1, 1, 1)]);
    // 100x1 HALF Y = 200 raw bytes; ny = 1 so wav2_decode is a no-op.
    let hdr = minimal_header(2, (0, 0, 99, 0), (0, 0, 99, 0), 4, 0, &ch, &[]);

    // Builds a valid 2-symbol (0 + rlc=1, lengths [1, 1], codes 0 and 1) PIZ chunk emitting
    // 100 zeros, with optional trailing table byte, trailing payload byte, or extra declared bit.
    let make_chunk = |min_nz: u16, max_nz: u16, extra_tbl: bool, extra_pay: bool, extra_bits: u32| {
        // Table: two 6-bit length=1 entries => 000001_000001_0000 = [0x04, 0x10].
        let mut tbl = vec![0x04u8, 0x10];
        if extra_tbl {
            tbl.push(0x00);
        }
        // Payload: sym 0 (bit 0) + rlc 1 (bit 1) + repeat 99 (0110_0011) = 10 bits => [0x58, 0xC0].
        let mut pay = vec![0x58u8, 0xC0];
        if extra_pay {
            pay.push(0x00);
        }
        let n_bits = 10 + extra_bits;
        let mut huf = Vec::new();
        huf.extend_from_slice(&0u32.to_le_bytes());
        huf.extend_from_slice(&1u32.to_le_bytes());
        huf.extend_from_slice(&(tbl.len() as u32).to_le_bytes());
        huf.extend_from_slice(&n_bits.to_le_bytes());
        huf.extend_from_slice(&0u32.to_le_bytes());
        huf.extend_from_slice(&tbl);
        huf.extend_from_slice(&pay);

        let mut chunk = Vec::new();
        chunk.extend_from_slice(&min_nz.to_le_bytes());
        chunk.extend_from_slice(&max_nz.to_le_bytes());
        chunk.extend_from_slice(&(huf.len() as u32).to_le_bytes());
        chunk.extend_from_slice(&huf);
        chunk
    };

    // Both empty-bitmap sentinels (8191, 0) and (8192, 0) decode cleanly when exact.
    assert!(decode_rgba_f16(&with_single_chunk(hdr.clone(), 0, &make_chunk(8191, 0, false, false, 0)), lim).is_ok());
    assert!(decode_rgba_f16(&with_single_chunk(hdr.clone(), 0, &make_chunk(8192, 0, false, false, 0)), lim).is_ok());

    // P2.1: trailing table byte, trailing payload byte, and unconsumed declared bit fail.
    assert_eq!(
        decode_rgba_f16(&with_single_chunk(hdr.clone(), 0, &make_chunk(8192, 0, true, false, 0)), lim),
        Err(ExrError::TrailingData)
    );
    assert_eq!(
        decode_rgba_f16(&with_single_chunk(hdr.clone(), 0, &make_chunk(8192, 0, false, true, 0)), lim),
        Err(ExrError::TrailingData)
    );
    assert_eq!(
        decode_rgba_f16(&with_single_chunk(hdr.clone(), 0, &make_chunk(8192, 0, false, false, 1)), lim),
        Err(ExrError::TrailingData)
    );

    // P2.2: out-of-range or non-sentinel inverted (min_nz, max_nz) pairs are rejected.
    for (min_nz, max_nz) in [(100u16, 50u16), (8191, 1), (8192, 1), (8193, 0), (65535, 0), (0, 8192)] {
        assert_eq!(
            decode_rgba_f16(&with_single_chunk(hdr.clone(), 0, &make_chunk(min_nz, max_nz, false, false, 0)), lim),
            Err(ExrError::InvalidData),
            "expected InvalidData for bitmap range ({min_nz}, {max_nz})"
        );
    }

    // P2.2: decoded wavelet index > max_val (empty bitmap => max_val = 0, emit symbol 1).
    // Symbols 0, 1, rlc=2 with lengths [2, 2, 1]: canonical codes sym0=00, sym1=01, rlc=1.
    // Table: 000010_000010_000001_000000 (18 bits -> 3 bytes) = [0x08, 0x20, 0x40].
    // Payload: sym1 (01) + rlc (1) + repeat 99 (0110_0011) = 11 bits -> 0110_1100 0110_0000 = [0x6C, 0x60].
    let mut huf = Vec::new();
    huf.extend_from_slice(&0u32.to_le_bytes());
    huf.extend_from_slice(&2u32.to_le_bytes());
    huf.extend_from_slice(&3u32.to_le_bytes());
    huf.extend_from_slice(&11u32.to_le_bytes());
    huf.extend_from_slice(&0u32.to_le_bytes());
    huf.extend_from_slice(&[0x08, 0x20, 0x40, 0x6C, 0x60]);
    let mut oob_chunk = Vec::new();
    oob_chunk.extend_from_slice(&8192u16.to_le_bytes());
    oob_chunk.extend_from_slice(&0u16.to_le_bytes());
    oob_chunk.extend_from_slice(&(huf.len() as u32).to_le_bytes());
    oob_chunk.extend_from_slice(&huf);
    assert_eq!(
        decode_rgba_f16(&with_single_chunk(hdr, 0, &oob_chunk), lim),
        Err(ExrError::InvalidData)
    );
}

#[test]
fn tiled_one_level_and_multipart_flat_exr_roundtrip_and_rejections() {
    let lim = ExrLimits::default();
    let tiledesc = |tw: u32, th: u32, mode: u8| -> [u8; 9] {
        let mut out = [0u8; 9];
        out[0..4].copy_from_slice(&tw.to_le_bytes());
        out[4..8].copy_from_slice(&th.to_le_bytes());
        out[8] = mode;
        out
    };
    fn push_part_attrs(
        out: &mut Vec<u8>,
        data: (i32, i32, i32, i32),
        disp: (i32, i32, i32, i32),
        line_order: u8,
        chlist: &[u8],
        extra: &[(&str, &str, &[u8])],
    ) {
        push_attr(out, "channels", "chlist", chlist);
        push_attr(out, "compression", "compression", &[0]); // NONE
        push_attr(out, "dataWindow", "box2i", &box2i_bytes(data.0, data.1, data.2, data.3));
        push_attr(out, "displayWindow", "box2i", &box2i_bytes(disp.0, disp.1, disp.2, disp.3));
        push_attr(out, "lineOrder", "lineOrder", &[line_order]);
        push_attr(out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
        push_attr(out, "screenWindowCenter", "v2f", &[0u8; 8]);
        push_attr(out, "screenWindowWidth", "float", &1.0f32.to_le_bytes());
        for &(n, k, v) in extra {
            push_attr(out, n, k, v);
        }
        out.push(0);
    }

    // Multi-res (mipmap/ripmap) tiled headers return UnsupportedTiled; zero tile size / missing
    // `tiles` return InvalidHeader.
    let rgb_ch = chlist_bytes(&[("B", 2, 1, 1), ("G", 2, 1, 1), ("R", 2, 1, 1)]);
    for mode in [1u8, 2u8] {
        let td = tiledesc(2, 2, mode);
        let hdr = minimal_header(2 | 0x0200, (0, 0, 3, 3), (0, 0, 3, 3), 0, 0, &rgb_ch, &[("tiles", "tiledesc", &td)]);
        assert_eq!(decode_info(&hdr, lim), Err(ExrError::UnsupportedTiled));
    }
    let zero_td = tiledesc(0, 2, 0);
    assert_eq!(
        decode_info(
            &minimal_header(2 | 0x0200, (0, 0, 1, 1), (0, 0, 1, 1), 0, 0, &rgb_ch, &[("tiles", "tiledesc", &zero_td)]),
            lim
        ),
        Err(ExrError::InvalidHeader)
    );
    let bad_td = tiledesc(2, 2, 0x20); // invalid rounding mode
    assert_eq!(
        decode_info(
            &minimal_header(2 | 0x0200, (0, 0, 1, 1), (0, 0, 1, 1), 0, 0, &rgb_ch, &[("tiles", "tiledesc", &bad_td)]),
            lim
        ),
        Err(ExrError::InvalidHeader)
    );
    // Single-part tiled 3x3 with 2x2 tiles (4 tiles, including partial right/bottom edge tiles)
    // and RANDOM_Y line order with reversed offset-table order.
    let td2 = tiledesc(2, 2, 0);
    let mut tiled = minimal_header(2 | 0x0200, (0, 0, 2, 2), (0, 0, 2, 2), 0, 2, &rgb_ch, &[("tiles", "tiledesc", &td2)]);
    let px_val = |x: usize, y: usize| [x as f32 + 0.1, y as f32 + 0.2, (x + y) as f32 + 0.3];
    let tiles_coords = [(1usize, 1usize), (0, 1), (1, 0), (0, 0)];
    let mut chunks = Vec::new();
    for (tx, ty) in tiles_coords {
        let (x0, y0) = (tx * 2, ty * 2);
        let (tw, th) = (2usize.min(3 - x0), 2usize.min(3 - y0));
        let mut raw = Vec::new();
        for ry in 0..th {
            for ch in [2usize, 1, 0] {
                for rx in 0..tw {
                    raw.extend_from_slice(&px_val(x0 + rx, y0 + ry)[ch].to_le_bytes());
                }
            }
        }
        chunks.push((tx as i32, ty as i32, raw));
    }
    let mut cur_off = tiled.len() + chunks.len() * 8;
    for (_, _, raw) in &chunks {
        tiled.extend_from_slice(&(cur_off as u64).to_le_bytes());
        cur_off += 20 + raw.len();
    }
    for (tx, ty, raw) in &chunks {
        tiled.extend_from_slice(&tx.to_le_bytes());
        tiled.extend_from_slice(&ty.to_le_bytes());
        tiled.extend_from_slice(&0i32.to_le_bytes());
        tiled.extend_from_slice(&0i32.to_le_bytes());
        tiled.extend_from_slice(&(raw.len() as i32).to_le_bytes());
        tiled.extend_from_slice(raw);
    }
    let dec = decode_display_f32(&tiled, lim).expect("decode 3x3 tiled EXR");
    assert_eq!((dec.width, dec.height, dec.has_alpha), (3, 3, false));
    for y in 0..3 {
        for x in 0..3 {
            let i = (y * 3 + x) * 3;
            assert_eq!(&dec.pixels[i..i + 3], &px_val(x, y));
        }
    }

    // Multipart empty header list fails cleanly.
    let mut empty_mp = EXR_MAGIC.to_vec();
    empty_mp.extend_from_slice(&(2u32 | 0x1000).to_le_bytes());
    empty_mp.push(0);
    assert_eq!(decode_info(&empty_mp, lim), Err(ExrError::InvalidHeader));

    // Multipart: part 0 = depth Z (2x2 scanline), part 1 = RGB scanline (2x1). Must skip part 0's
    // 2-entry offset table and decode part 1.
    let z_ch = chlist_bytes(&[("Z", 2, 1, 1)]);
    let mut mp = EXR_MAGIC.to_vec();
    mp.extend_from_slice(&(2u32 | 0x1000).to_le_bytes());
    push_part_attrs(&mut mp, (0, 0, 1, 1), (0, 0, 1, 1), 0, &z_ch, &[("type", "string", b"scanlineimage"), ("chunkCount", "int", &2i32.to_le_bytes())]);
    push_part_attrs(&mut mp, (0, 0, 1, 0), (0, 0, 1, 0), 0, &rgb_ch, &[("type", "string", b"scanlineimage"), ("chunkCount", "int", &1i32.to_le_bytes())]);
    mp.push(0); // end of multipart header list
    let p1_row: Vec<u8> = [0.25f32, 0.75, 0.5, 0.125, 1.0, 0.0]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    let data_start = mp.len() + 3 * 8;
    // Part 0 has 2 dummy offset entries (never dereferenced).
    mp.extend_from_slice(&0u64.to_le_bytes());
    mp.extend_from_slice(&0u64.to_le_bytes());
    // Part 1 chunk 0 at data_start.
    mp.extend_from_slice(&(data_start as u64).to_le_bytes());
    mp.extend_from_slice(&1i32.to_le_bytes()); // part_number = 1
    mp.extend_from_slice(&0i32.to_le_bytes()); // y = 0
    mp.extend_from_slice(&(p1_row.len() as i32).to_le_bytes());
    mp.extend_from_slice(&p1_row);
    let mp_dec = decode_display_f32(&mp, lim).expect("decode multipart RGB part 1");
    assert_eq!((mp_dec.width, mp_dec.height, mp_dec.has_alpha), (2, 1, false));
    assert_eq!(mp_dec.pixels, vec![1.0, 0.5, 0.25, 0.0, 0.125, 0.75]);

    // Wrong part_number in chunk header is rejected.
    let mut bad_mp = mp.clone();
    bad_mp[data_start..data_start + 4].copy_from_slice(&0i32.to_le_bytes());
    assert_eq!(decode_display_f32(&bad_mp, lim), Err(ExrError::InvalidData));
}

#[test]
fn malformed_offset_tables_and_piz_headers_fail_before_buffer_allocations() {
    let ch = chlist_bytes(&[("Y", 1, 1, 1)]);
    let lim = ExrLimits::default();
    let unlimited = ExrLimits::unlimited();

    // Scanline `decode_display_f32` with a 1x1 `dataWindow` and a large `displayWindow` must
    // reject malformed offset-table entries and chunk headers before allocating the output buffer.
    let wide_max: i32 = if cfg!(target_pointer_width = "64") { 1_048_575 } else { 4_095 };
    let scan_hdr = |comp: u8| {
        minimal_header(2, (0, 0, 0, 0), (0, 0, wide_max, wide_max), comp, 0, &ch, &[])
    };

    let mut bad_off = scan_hdr(0);
    bad_off.extend_from_slice(&0u64.to_le_bytes());
    assert_eq!(decode_display_f32(&bad_off, unlimited), Err(ExrError::InvalidData));

    let mut oob_hdr = scan_hdr(0);
    let data_start = (oob_hdr.len() + 8) as u64;
    oob_hdr.extend_from_slice(&data_start.to_le_bytes());
    oob_hdr.extend_from_slice(&[0u8; 4]); // truncated 8-byte chunk header
    assert_eq!(decode_display_f32(&oob_hdr, unlimited), Err(ExrError::UnexpectedEof));

    assert_eq!(
        decode_display_f32(&with_single_chunk(scan_hdr(0), 1, &[0, 0]), unlimited),
        Err(ExrError::InvalidData)
    );
    assert_eq!(
        decode_display_f32(&with_single_chunk(scan_hdr(0), 0, &[]), unlimited),
        Err(ExrError::InvalidData)
    );
    assert_eq!(
        decode_display_f32(&with_single_chunk(scan_hdr(1), 0, &[]), unlimited),
        Err(ExrError::InvalidData)
    );
    assert_eq!(
        decode_display_f32(&with_single_chunk(scan_hdr(2), 0, &[]), unlimited),
        Err(ExrError::UnexpectedEof)
    );
    assert_eq!(
        decode_display_f32(&with_single_chunk(scan_hdr(0), 0, &[0]), unlimited),
        Err(ExrError::InvalidData)
    );
    assert_eq!(
        decode_display_f32(&with_single_chunk(scan_hdr(0), 0, &[0, 0, 0]), unlimited),
        Err(ExrError::InvalidData)
    );
    let mut trunc_payload = with_single_chunk(scan_hdr(0), 0, &[0, 0]);
    trunc_payload.pop();
    assert_eq!(decode_display_f32(&trunc_payload, unlimited), Err(ExrError::UnexpectedEof));

    // A malformed second chunk is also rejected before allocation.
    let mut two_chunk =
        minimal_header(2, (0, 0, 0, 1), (0, 0, wide_max, wide_max), 0, 0, &ch, &[]);
    let c0_off = (two_chunk.len() + 16) as u64;
    let c1_off = c0_off + 10;
    two_chunk.extend_from_slice(&c0_off.to_le_bytes());
    two_chunk.extend_from_slice(&c1_off.to_le_bytes());
    two_chunk.extend_from_slice(&0i32.to_le_bytes());
    two_chunk.extend_from_slice(&2i32.to_le_bytes());
    two_chunk.extend_from_slice(&[0u8; 2]);
    two_chunk.extend_from_slice(&1i32.to_le_bytes());
    two_chunk.extend_from_slice(&2i32.to_le_bytes()); // missing 2-byte payload
    assert_eq!(decode_display_f32(&two_chunk, unlimited), Err(ExrError::UnexpectedEof));

    // Single-tile `decode_rgba_f32` staying within the `i32::MAX` raw-chunk bound rejects
    // malformed offset-table and tile-chunk headers before allocating pixels.
    let (tile_w, tile_h): (u32, u32) = if cfg!(target_pointer_width = "64") {
        (32_768, 32_767)
    } else {
        (4_096, 4_096)
    };
    let mut td = [0u8; 9];
    td[0..4].copy_from_slice(&tile_w.to_le_bytes());
    td[4..8].copy_from_slice(&tile_h.to_le_bytes());
    let tile_hdr = |comp: u8| {
        minimal_header(
            2 | 0x0200,
            (0, 0, (tile_w - 1) as i32, (tile_h - 1) as i32),
            (0, 0, (tile_w - 1) as i32, (tile_h - 1) as i32),
            comp,
            0,
            &ch,
            &[("tiles", "tiledesc", &td)],
        )
    };
    let with_tile = |comp: u8, tx: i32, ty: i32, lx: i32, ly: i32, packed_len: i32| {
        let mut out = tile_hdr(comp);
        let off = (out.len() + 8) as u64;
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&tx.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&lx.to_le_bytes());
        out.extend_from_slice(&ly.to_le_bytes());
        out.extend_from_slice(&packed_len.to_le_bytes());
        out
    };

    let mut bad_tile_off = tile_hdr(2);
    bad_tile_off.extend_from_slice(&0u64.to_le_bytes());
    assert_eq!(decode_rgba_f32(&bad_tile_off, unlimited), Err(ExrError::InvalidData));
    let mut short_tile_hdr = tile_hdr(2);
    let toff = (short_tile_hdr.len() + 8) as u64;
    short_tile_hdr.extend_from_slice(&toff.to_le_bytes());
    short_tile_hdr.extend_from_slice(&[0u8; 16]); // truncated 20-byte tile header
    assert_eq!(decode_rgba_f32(&short_tile_hdr, unlimited), Err(ExrError::UnexpectedEof));
    assert_eq!(decode_rgba_f32(&with_tile(2, 0, 0, 1, 0, 4), unlimited), Err(ExrError::InvalidData));
    assert_eq!(decode_rgba_f32(&with_tile(2, 1, 0, 0, 0, 4), unlimited), Err(ExrError::InvalidData));
    assert_eq!(decode_rgba_f32(&with_tile(0, 0, 0, 0, 0, 0), unlimited), Err(ExrError::InvalidData));
    assert_eq!(decode_rgba_f32(&with_tile(2, 0, 0, 0, 0, 0), unlimited), Err(ExrError::UnexpectedEof));
    assert_eq!(decode_rgba_f32(&with_tile(0, 0, 0, 0, 0, 4), unlimited), Err(ExrError::InvalidData));
    assert_eq!(decode_rgba_f32(&with_tile(2, 0, 0, 0, 0, 4), unlimited), Err(ExrError::UnexpectedEof));

    // Duplicate tile coordinates are rejected during tile planning before allocating output.
    let mut td_small = [0u8; 9];
    td_small[0..4].copy_from_slice(&1u32.to_le_bytes());
    td_small[4..8].copy_from_slice(&1u32.to_le_bytes());
    let mut dup_tile = minimal_header(
        2 | 0x0200,
        (0, 0, 1, 0),
        (0, 0, wide_max, wide_max),
        0,
        0,
        &ch,
        &[("tiles", "tiledesc", &td_small)],
    );
    let dt_off = (dup_tile.len() + 16) as u64;
    dup_tile.extend_from_slice(&dt_off.to_le_bytes());
    dup_tile.extend_from_slice(&dt_off.to_le_bytes());
    for v in [0i32, 0, 0, 0, 2] {
        dup_tile.extend_from_slice(&v.to_le_bytes());
    }
    dup_tile.extend_from_slice(&[0u8; 2]);
    assert_eq!(decode_display_f32(&dup_tile, unlimited), Err(ExrError::InvalidData));

    // `decode_rgba_f16_with_scratch` keeps the `base_bytes` budget check first and validates PIZ
    // framing (`im > i_m` and `n_bits` byte-length mismatches) before initializing PIZ tables or
    // reserving `samples` inside `DecodeScratch`.
    let piz_hdr = minimal_header(2, (0, 0, 31, 0), (0, 0, 31, 0), 4, 0, &ch, &[]);
    let mut bad_im = Vec::new();
    bad_im.extend_from_slice(&8192u16.to_le_bytes());
    bad_im.extend_from_slice(&0u16.to_le_bytes());
    bad_im.extend_from_slice(&20u32.to_le_bytes());
    bad_im.extend_from_slice(&10u32.to_le_bytes()); // im
    bad_im.extend_from_slice(&5u32.to_le_bytes()); // i_m (< im)
    bad_im.extend_from_slice(&0u32.to_le_bytes());
    bad_im.extend_from_slice(&0u32.to_le_bytes());
    bad_im.extend_from_slice(&0u32.to_le_bytes());
    let bad_im_exr = with_single_chunk(piz_hdr.clone(), 0, &bad_im);

    let mut scratch = DecodeScratch::new();
    let tight = ExrLimits { max_bytes: PIZ_TABLE_BYTES + 63, ..lim };
    assert!(matches!(
        decode_rgba_f16_with_scratch(&bad_im_exr, tight, &mut scratch),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));
    assert_eq!(
        decode_rgba_f16_with_scratch(&bad_im_exr, lim, &mut scratch),
        Err(ExrError::InvalidData)
    );

    let mut short_bits = Vec::new();
    short_bits.extend_from_slice(&8192u16.to_le_bytes());
    short_bits.extend_from_slice(&0u16.to_le_bytes());
    short_bits.extend_from_slice(&20u32.to_le_bytes());
    short_bits.extend_from_slice(&0u32.to_le_bytes());
    short_bits.extend_from_slice(&1u32.to_le_bytes());
    short_bits.extend_from_slice(&0u32.to_le_bytes());
    short_bits.extend_from_slice(&1u32.to_le_bytes()); // needs 1 byte, 0 present
    short_bits.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        decode_rgba_f16_with_scratch(
            &with_single_chunk(piz_hdr.clone(), 0, &short_bits),
            lim,
            &mut scratch
        ),
        Err(ExrError::UnexpectedEof)
    );

    let mut extra_bits = Vec::new();
    extra_bits.extend_from_slice(&8192u16.to_le_bytes());
    extra_bits.extend_from_slice(&0u16.to_le_bytes());
    extra_bits.extend_from_slice(&21u32.to_le_bytes());
    extra_bits.extend_from_slice(&0u32.to_le_bytes());
    extra_bits.extend_from_slice(&1u32.to_le_bytes());
    extra_bits.extend_from_slice(&0u32.to_le_bytes());
    extra_bits.extend_from_slice(&0u32.to_le_bytes()); // needs 0 bytes, 1 present
    extra_bits.extend_from_slice(&0u32.to_le_bytes());
    extra_bits.push(0);
    assert_eq!(
        decode_rgba_f16_with_scratch(&with_single_chunk(piz_hdr, 0, &extra_bits), lim, &mut scratch),
        Err(ExrError::TrailingData)
    );

    let dbg = format!("{scratch:?}");
    assert!(
        dbg.contains("piz: PizScratch { tables: None, long_syms: [], samples: [] }"),
        "PIZ tables or samples were allocated on rejected header: {dbg}"
    );
}

#[test]
fn multipart_part_selection_ranks_compression_and_channels_with_first_tie_break() {
    // Encode each 1-row part with a distinct width (`w`) so `info.width()` identifies the winner.
    fn build_mp(parts: &[(Compression, &[u8], i32)]) -> Vec<u8> {
        let mut out = EXR_MAGIC.to_vec();
        out.extend_from_slice(&(2u32 | 0x1000).to_le_bytes());
        for &(comp, chlist, w) in parts {
            push_attr(&mut out, "channels", "chlist", chlist);
            push_attr(&mut out, "compression", "compression", &[comp.to_byte()]);
            push_attr(&mut out, "dataWindow", "box2i", &box2i_bytes(0, 0, w - 1, 0));
            push_attr(&mut out, "displayWindow", "box2i", &box2i_bytes(0, 0, w - 1, 0));
            push_attr(&mut out, "lineOrder", "lineOrder", &[0]);
            push_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
            push_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
            push_attr(&mut out, "screenWindowWidth", "float", &1.0f32.to_le_bytes());
            push_attr(&mut out, "type", "string", b"scanlineimage");
            push_attr(&mut out, "chunkCount", "int", &1i32.to_le_bytes());
            out.push(0);
        }
        out.push(0);
        out
    }

    fn pick(parts: &[(Compression, &[u8], i32)]) -> (u32, Compression) {
        let info = decode_info(&build_mp(parts), ExrLimits::default()).unwrap();
        (info.width(), info.compression)
    }

    let lim = ExrLimits::default();
    let rgb = chlist_bytes(&[("B", 2, 1, 1), ("G", 2, 1, 1), ("R", 2, 1, 1)]);
    let ch_r = chlist_bytes(&[("R", 2, 1, 1)]);
    let ch_g = chlist_bytes(&[("G", 2, 1, 1)]);
    let ch_b = chlist_bytes(&[("B", 2, 1, 1)]);
    let ch_y = chlist_bytes(&[("Y", 2, 1, 1)]);
    let ch_a = chlist_bytes(&[("A", 2, 1, 1)]);
    let ch_z = chlist_bytes(&[("Z", 2, 1, 1)]);

    // Rank 0 fallback: alpha-only and depth-only parts stay on part 0.
    assert_eq!(pick(&[(Compression::None, &ch_z, 1), (Compression::None, &ch_a, 2)]).0, 1);

    // Rank 1 beats rank 0; ties keep the earlier part.
    assert_eq!(
        pick(&[
            (Compression::None, &ch_a, 1),
            (Compression::Dwaa, &ch_y, 2),
            (Compression::Dwab, &ch_r, 3),
        ]),
        (2, Compression::Dwaa)
    );

    // Rank 2 (non-decodable RGB) beats rank 1; ties keep the earlier part.
    assert_eq!(
        pick(&[
            (Compression::Dwaa, &ch_r, 1),
            (Compression::Pxr24, &rgb, 2),
            (Compression::B44, &rgb, 3),
        ]),
        (2, Compression::Pxr24)
    );

    // Rank 3 (decodable any R|G|B|Y) beats rank 2; ties keep the earlier part.
    assert_eq!(
        pick(&[
            (Compression::Dwaa, &rgb, 1),
            (Compression::Rle, &ch_g, 2),
            (Compression::Zips, &ch_b, 3),
            (Compression::Zip, &ch_y, 4),
        ]),
        (2, Compression::Rle)
    );

    // Rank 4 (decodable full RGB) beats rank 3; ties keep the earlier part.
    assert_eq!(
        pick(&[
            (Compression::None, &ch_y, 1),
            (Compression::Piz, &rgb, 2),
            (Compression::None, &rgb, 3),
        ]),
        (2, Compression::Piz)
    );

    // Every decodable compression (None/Rle/Zips/Zip/Piz) with RGB outranks decodable luma;
    // every non-decodable compression (Pxr24/B44/B44a/Dwaa/Dwab) with RGB loses to decodable luma.
    for comp in [
        Compression::None,
        Compression::Rle,
        Compression::Zips,
        Compression::Zip,
        Compression::Piz,
    ] {
        assert_eq!(pick(&[(Compression::None, &ch_y, 1), (comp, &rgb, 2)]).0, 2);
    }
    for comp in [
        Compression::Pxr24,
        Compression::B44,
        Compression::B44a,
        Compression::Dwaa,
        Compression::Dwab,
    ] {
        assert_eq!(pick(&[(comp, &rgb, 1), (Compression::None, &ch_y, 2)]).0, 2);
    }

    // End-to-end decode picks decodable luma part 1 (rank 3) over DWAA RGB part 0 (rank 2).
    let mut mp = build_mp(&[(Compression::Dwaa, &rgb, 1), (Compression::None, &ch_y, 1)]);
    let data_start = mp.len() + 2 * 8;
    mp.extend_from_slice(&0u64.to_le_bytes()); // part 0 dummy offset
    mp.extend_from_slice(&(data_start as u64).to_le_bytes()); // part 1 chunk 0
    mp.extend_from_slice(&1i32.to_le_bytes()); // part_number = 1
    mp.extend_from_slice(&0i32.to_le_bytes()); // y = 0
    mp.extend_from_slice(&4i32.to_le_bytes()); // packed_len = 4
    mp.extend_from_slice(&0.75f32.to_le_bytes());
    let dec = decode_display_f32(&mp, lim).expect("decode decodable luma part 1");
    assert_eq!((dec.width, dec.height, dec.has_alpha), (1, 1, false));
    assert_eq!(dec.pixels, vec![0.75, 0.75, 0.75]);
}
