use alloc::vec;
use alloc::vec::Vec;

use rune_deflate::{Crc32, compress_zlib};

use crate::{AlphaMode, CodecError, DecodeLimits, premultiply_channel};

use super::super::filter::{
    RowFilter, filter_row, paeth_predictor, paeth_stbi_i16, unfilter_row, unfilter_row_shifted,
};
use super::super::{
    BitDepth, ColorType, EncodeOptions, FilterStrategy, PNG_SIGNATURE, PngStreamReader, encode_raw,
    encode_rgb8_with_options, encode_rgba8_with_options,
};
use super::{
    PngRowReader, decode_premultiplied_rgba8, decode_raw, decode_rgb8, decode_rgba8,
    unfilter_in_place_rows,
};

const ALL_FILTERS: [RowFilter; 5] = [
    RowFilter::None,
    RowFilter::Sub,
    RowFilter::Up,
    RowFilter::Average,
    RowFilter::Paeth,
];

const ALL_STRATEGIES: [FilterStrategy; 5] = [
    FilterStrategy::None,
    FilterStrategy::Sub,
    FilterStrategy::Up,
    FilterStrategy::Average,
    FilterStrategy::Paeth,
];

fn prng_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as u8
        })
        .collect()
}

fn ref_unfilter_row(filter: u8, bpp: usize, prev: &[u8], src: &[u8]) -> Vec<u8> {
    let len = src.len();
    let mut dst = vec![0u8; len];
    for i in 0..len {
        let a = if i >= bpp { dst[i - bpp] } else { 0 };
        let b = if prev.is_empty() { 0 } else { prev[i] };
        let c = if i >= bpp && !prev.is_empty() { prev[i - bpp] } else { 0 };
        let pred = match filter {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((u16::from(a) + u16::from(b)) >> 1) as u8,
            4 => paeth_predictor(a, b, c),
            _ => panic!("unexpected filter {filter}"),
        };
        dst[i] = src[i].wrapping_add(pred);
    }
    dst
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

fn build_png(
    w: u32,
    h: u32,
    depth: BitDepth,
    ct: ColorType,
    interlace: u8,
    palette: Option<&[[u8; 3]]>,
    trns: Option<&[u8]>,
    filtered: &[u8],
) -> Vec<u8> {
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = depth.bits();
    ihdr[9] = ct as u8;
    ihdr[12] = interlace;

    let mut out = Vec::new();
    out.extend_from_slice(&PNG_SIGNATURE);
    out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
    if let Some(pal) = palette {
        let mut flat = Vec::with_capacity(pal.len() * 3);
        for rgb in pal {
            flat.extend_from_slice(rgb);
        }
        out.extend_from_slice(&make_chunk(*b"PLTE", &flat));
    }
    if let Some(t) = trns {
        out.extend_from_slice(&make_chunk(*b"tRNS", t));
    }
    let z = compress_zlib(filtered, 1);
    out.extend_from_slice(&make_chunk(*b"IDAT", &z));
    out.extend_from_slice(&make_chunk(*b"IEND", &[]));
    out
}

fn build_adam7_filtered(
    w: u32,
    h: u32,
    ct: ColorType,
    depth: BitDepth,
    native: &[u8],
) -> Vec<u8> {
    const X0: [u32; 7] = [0, 4, 0, 2, 0, 1, 0];
    const Y0: [u32; 7] = [0, 0, 4, 0, 2, 0, 1];
    const DX: [u32; 7] = [8, 8, 4, 4, 2, 2, 1];
    const DY: [u32; 7] = [8, 8, 8, 4, 4, 2, 2];
    let bpp = (ct.channels() * usize::from(depth.bits())).div_ceil(8);
    let full_rb = (w as usize) * bpp;
    let mut filtered = Vec::new();
    let mut row_idx = 0usize;
    for pass in 0..7 {
        if w <= X0[pass] || h <= Y0[pass] {
            continue;
        }
        let pw = ((w - 1 - X0[pass]) / DX[pass] + 1) as usize;
        let ph = ((h - 1 - Y0[pass]) / DY[pass] + 1) as usize;
        let prb = pw * bpp;
        let mut prev = Vec::new();
        for py in 0..ph {
            let y = (Y0[pass] as usize) + py * (DY[pass] as usize);
            let src_row = &native[y * full_rb..(y + 1) * full_rb];
            let mut cur = vec![0u8; prb];
            for px in 0..pw {
                let x = (X0[pass] as usize) + px * (DX[pass] as usize);
                cur[px * bpp..(px + 1) * bpp].copy_from_slice(&src_row[x * bpp..(x + 1) * bpp]);
            }
            let rf = ALL_FILTERS[row_idx % 5];
            filtered.push(rf as u8);
            let mut frow = vec![0u8; prb];
            filter_row(rf, bpp, &prev, &cur, &mut frow);
            filtered.extend_from_slice(&frow);
            prev = cur;
            row_idx += 1;
        }
    }
    filtered
}

#[test]
fn unfilter_row_and_shifted_match_scalar_reference() {
    let mut seed = 0x51a7_2026_c0de_cafeu64;
    for bpp in [1usize, 2, 3, 4, 6, 8] {
        for len in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 12, 15, 16, 17, 31, 32, 33, 64, 97, 129] {
            seed = seed.wrapping_add(1);
            let src = prng_bytes(seed, len);
            let prev = prng_bytes(seed.wrapping_mul(3), len);
            for f in 0u8..=4 {
                for use_prev in [false, true] {
                    let p: &[u8] = if use_prev { &prev } else { &[] };
                    let expected = ref_unfilter_row(f, bpp, p, &src);

                    let mut dst = vec![0xeeu8; len];
                    unfilter_row(f, bpp, p, &src, &mut dst).unwrap();
                    assert_eq!(dst, expected, "row f={f} bpp={bpp} len={len} prev={use_prev}");

                    for shift in [
                        1usize, 2, 3, 4, 5, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 95, 96, 97,
                        len.max(1) + 2,
                    ] {
                        let mut buf = vec![0xaau8; shift + len];
                        buf[shift..].copy_from_slice(&src);
                        unfilter_row_shifted(f, bpp, p, &mut buf, len, shift).unwrap();
                        assert_eq!(
                            &buf[..len],
                            expected.as_slice(),
                            "shifted f={f} bpp={bpp} len={len} shift={shift} prev={use_prev}"
                        );
                    }
                }
            }
            assert_eq!(
                unfilter_row(5, bpp, &[], &src, &mut vec![0u8; len]),
                Err(CodecError::InvalidFilter(5))
            );
            let mut bad = vec![0u8; len + 1];
            assert_eq!(
                unfilter_row_shifted(255, bpp, &prev, &mut bad, len, 1),
                Err(CodecError::InvalidFilter(255))
            );
        }
    }
}

#[test]
fn unfilter_in_place_rows_covers_overlap_and_disjoint_shapes() {
    let mut seed = 0x9988_7766_5544_3322u64;
    for bpp in [1usize, 2, 3, 4, 6, 8] {
        // Exercises row_bytes < height (disjoint tail), row_bytes == height, and row_bytes > height.
        for &(row_bytes, height) in &[
            (0usize, 0usize),
            (0, 4),
            (1, 0),
            (1, 1),
            (1, 12),
            (3, 10),
            (4, 1),
            (4, 12),
            (5, 20),
            (6, 15),
            (8, 18),
            (12, 4),
            (16, 20),
            (17, 3),
            (37, 25),
        ] {
            seed = seed.wrapping_add(17);
            let raw = prng_bytes(seed, row_bytes * height);
            for mode in 0..=5usize {
                let mut inflated = Vec::with_capacity(height * (row_bytes + 1));
                for y in 0..height {
                    let rf = if mode < 5 {
                        ALL_FILTERS[mode]
                    } else {
                        ALL_FILTERS[(y * 3 + mode + bpp) % 5]
                    };
                    let cur = &raw[y * row_bytes..(y + 1) * row_bytes];
                    let prev: &[u8] =
                        if y == 0 { &[] } else { &raw[(y - 1) * row_bytes..y * row_bytes] };
                    inflated.push(rf as u8);
                    let mut frow = vec![0u8; row_bytes];
                    filter_row(rf, bpp, prev, cur, &mut frow);
                    inflated.extend_from_slice(&frow);
                }
                unfilter_in_place_rows(&mut inflated, height, row_bytes, bpp).unwrap();
                assert_eq!(
                    &inflated[..row_bytes * height],
                    raw.as_slice(),
                    "bpp={bpp} rb={row_bytes} h={height} mode={mode}"
                );
            }
        }
    }

    let mut short = vec![0u8; 4];
    assert_eq!(
        unfilter_in_place_rows(&mut short, 2, 2, 1),
        Err(CodecError::InvalidBufferLength { expected: 6, actual: 4 })
    );
    let mut bad_first = vec![9u8, 1, 2, 3, 4];
    assert_eq!(unfilter_in_place_rows(&mut bad_first, 1, 4, 4), Err(CodecError::InvalidFilter(9)));
    let mut bad_empty_row = vec![0u8, 7u8];
    assert_eq!(
        unfilter_in_place_rows(&mut bad_empty_row, 2, 0, 1),
        Err(CodecError::InvalidFilter(7))
    );
    let mut bad_disjoint = vec![0u8; 10 * 2];
    bad_disjoint[9 * 2] = 12;
    assert_eq!(
        unfilter_in_place_rows(&mut bad_disjoint, 10, 1, 1),
        Err(CodecError::InvalidFilter(12))
    );
}

#[test]
fn identity_rgba8_rgb8_and_raw_match_row_readers_and_alpha_modes() {
    let limits = DecodeLimits::default();
    for &(w, h) in &[(1u32, 1u32), (1, 12), (2, 20), (3, 19), (7, 5), (65, 3), (70, 22)] {
        let rgba = prng_bytes(u64::from(w) * 101 + u64::from(h), (w * h * 4) as usize);
        let expected_premul: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|p| {
                if p[3] == 0 {
                    [0, 0, 0, 0]
                } else if p[3] == 255 {
                    [p[0], p[1], p[2], 255]
                } else {
                    [
                        premultiply_channel(p[0], p[3]),
                        premultiply_channel(p[1], p[3]),
                        premultiply_channel(p[2], p[3]),
                        p[3],
                    ]
                }
            })
            .collect();

        for filter in ALL_STRATEGIES {
            let opts = EncodeOptions { compression: 1, filter, ..EncodeOptions::default() };
            let png = encode_rgba8_with_options(w, h, &rgba, &opts).unwrap();
            assert_eq!(decode_rgba8(&png, limits).unwrap().pixels, rgba);
            assert_eq!(decode_raw(&png, limits).unwrap().pixels, rgba);
            assert_eq!(decode_premultiplied_rgba8(&png, limits).unwrap().pixels, expected_premul);

            let mut row_reader = PngRowReader::new(&png, limits).unwrap();
            let mut stream_reader = PngStreamReader::new(&png, limits).unwrap();
            let mut rr_buf = Vec::new();
            let mut sr_buf = Vec::new();
            let mut row = vec![0u8; (w * 4) as usize];
            while row_reader.next_row_rgba8(AlphaMode::Straight, &mut row).unwrap() {
                rr_buf.extend_from_slice(&row);
            }
            while stream_reader.next_row_rgba8(AlphaMode::Straight, &mut row).unwrap() {
                sr_buf.extend_from_slice(&row);
            }
            assert_eq!(rr_buf, rgba);
            assert_eq!(sr_buf, rgba);
        }

        let rgb = prng_bytes(u64::from(w) * 211 + u64::from(h), (w * h * 3) as usize);
        for filter in ALL_STRATEGIES {
            let opts = EncodeOptions { compression: 1, filter, ..EncodeOptions::default() };
            let png = encode_rgb8_with_options(w, h, &rgb, &opts).unwrap();
            assert_eq!(decode_rgb8(&png, limits).unwrap().pixels, rgb);
            assert_eq!(decode_raw(&png, limits).unwrap().pixels, rgb);

            let mut row_reader = PngRowReader::new(&png, limits).unwrap();
            let mut stream_reader = PngStreamReader::new(&png, limits).unwrap();
            let mut raw_reader = PngRowReader::new(&png, limits).unwrap();
            let mut rr_buf = Vec::new();
            let mut sr_buf = Vec::new();
            let mut raw_buf = Vec::new();
            let mut row = vec![0u8; (w * 3) as usize];
            while row_reader.next_row_rgb8(&mut row).unwrap() {
                rr_buf.extend_from_slice(&row);
            }
            while stream_reader.next_row_rgb8(&mut row).unwrap() {
                sr_buf.extend_from_slice(&row);
            }
            while raw_reader.next_row_raw(&mut row).unwrap() {
                raw_buf.extend_from_slice(&row);
            }
            assert_eq!(rr_buf, rgb);
            assert_eq!(sr_buf, rgb);
            assert_eq!(raw_buf, rgb);
        }
    }
}

#[test]
fn expanding_formats_trns_and_sub_byte_match_row_reader() {
    let limits = DecodeLimits::default();
    let opts = EncodeOptions { compression: 1, ..EncodeOptions::default() };
    let palette: [[u8; 3]; 5] =
        [[10, 20, 30], [200, 100, 50], [0, 255, 128], [77, 88, 99], [250, 240, 230]];
    let pal_trns = [0u8, 128, 255];

    // Widths span < 64, == 64, > 64, == 256, and > 256 to hit tile and remainder boundaries.
    for &(w, h) in &[(1u32, 3u32), (13, 5), (64, 2), (67, 4), (256, 2), (259, 2)] {
        let rgb = prng_bytes(u64::from(w) * 31 + u64::from(h), (w * h * 3) as usize);
        let rgb_png = encode_rgb8_with_options(w, h, &rgb, &opts).unwrap();
        let expected_rgb_rgba: Vec<u8> =
            rgb.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        assert_eq!(decode_rgba8(&rgb_png, limits).unwrap().pixels, expected_rgb_rgba);
        assert_eq!(decode_premultiplied_rgba8(&rgb_png, limits).unwrap().pixels, expected_rgb_rgba);

        let trns_rgb = [0u8, rgb[0], 0, rgb[1], 0, rgb[2]];
        let rgb_trns_png = encode_raw(
            w,
            h,
            ColorType::Rgb,
            BitDepth::Eight,
            &rgb,
            None,
            Some(&trns_rgb),
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&rgb_trns_png, w, AlphaMode::Straight);
        assert_matches_row_reader_rgba8(&rgb_trns_png, w, AlphaMode::Premultiplied);

        let gray = prng_bytes(u64::from(w) * 43 + u64::from(h), (w * h) as usize);
        let gray_png = encode_raw(
            w,
            h,
            ColorType::Grayscale,
            BitDepth::Eight,
            &gray,
            None,
            None,
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&gray_png, w, AlphaMode::Straight);
        let expected_gray_rgb: Vec<u8> = gray.iter().flat_map(|&g| [g, g, g]).collect();
        assert_eq!(decode_rgb8(&gray_png, limits).unwrap().pixels, expected_gray_rgb);

        let trns_gray = [0u8, gray[0]];
        let gray_trns_png = encode_raw(
            w,
            h,
            ColorType::Grayscale,
            BitDepth::Eight,
            &gray,
            None,
            Some(&trns_gray),
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&gray_trns_png, w, AlphaMode::Straight);
        assert_matches_row_reader_rgba8(&gray_trns_png, w, AlphaMode::Premultiplied);

        let idx: Vec<u8> =
            prng_bytes(u64::from(w) * 59 + u64::from(h), (w * h) as usize).into_iter().map(|b| b % 5).collect();
        let idx_png = encode_raw(
            w,
            h,
            ColorType::Indexed,
            BitDepth::Eight,
            &idx,
            Some(&palette),
            None,
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&idx_png, w, AlphaMode::Straight);
        let expected_idx_rgb: Vec<u8> = idx.iter().flat_map(|&i| palette[usize::from(i)]).collect();
        assert_eq!(decode_rgb8(&idx_png, limits).unwrap().pixels, expected_idx_rgb);

        let idx_trns_png = encode_raw(
            w,
            h,
            ColorType::Indexed,
            BitDepth::Eight,
            &idx,
            Some(&palette),
            Some(&pal_trns),
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&idx_trns_png, w, AlphaMode::Straight);
        assert_matches_row_reader_rgba8(&idx_trns_png, w, AlphaMode::Premultiplied);

        for (depth, seed_mul) in [(BitDepth::One, 71u64), (BitDepth::Two, 73), (BitDepth::Four, 79)] {
            let rb = ((w as usize) * usize::from(depth.bits())).div_ceil(8);
            let g = prng_bytes(u64::from(w) * seed_mul + u64::from(h), rb * (h as usize));
            let g_png = encode_raw(w, h, ColorType::Grayscale, depth, &g, None, None, &opts).unwrap();
            assert_matches_row_reader_rgba8(&g_png, w, AlphaMode::Straight);
            assert_matches_row_reader_rgb8(&g_png, w);
        }
        let i4_rb = (w as usize).div_ceil(2);
        let i4: Vec<u8> = prng_bytes(u64::from(w) * 89 + u64::from(h), i4_rb * (h as usize))
            .into_iter()
            .map(|b| ((b & 0x03) << 4) | ((b >> 4) & 0x03))
            .collect();
        let i4_png = encode_raw(
            w,
            h,
            ColorType::Indexed,
            BitDepth::Four,
            &i4,
            Some(&palette[..4]),
            Some(&pal_trns),
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&i4_png, w, AlphaMode::Straight);
        assert_matches_row_reader_rgba8(&i4_png, w, AlphaMode::Premultiplied);

        let ga8 = prng_bytes(u64::from(w) * 83 + u64::from(h), (w * h * 2) as usize);
        let ga8_png = encode_raw(
            w,
            h,
            ColorType::GrayscaleAlpha,
            BitDepth::Eight,
            &ga8,
            None,
            None,
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&ga8_png, w, AlphaMode::Straight);
        assert_matches_row_reader_rgba8(&ga8_png, w, AlphaMode::Premultiplied);

        let g16 = prng_bytes(u64::from(w) * 97 + u64::from(h), (w * h * 2) as usize);
        let g16_png = encode_raw(
            w,
            h,
            ColorType::Grayscale,
            BitDepth::Sixteen,
            &g16,
            None,
            None,
            &opts,
        )
        .unwrap();
        assert_matches_row_reader_rgba8(&g16_png, w, AlphaMode::Straight);
        assert_matches_row_reader_rgb8(&g16_png, w);
    }
}

fn assert_matches_row_reader_rgba8(png: &[u8], w: u32, alpha: AlphaMode) {
    let limits = DecodeLimits::default();
    let decoded = match alpha {
        AlphaMode::Straight => decode_rgba8(png, limits).unwrap().pixels,
        AlphaMode::Premultiplied => decode_premultiplied_rgba8(png, limits).unwrap().pixels,
    };
    let mut reader = PngRowReader::new(png, limits).unwrap();
    let mut expected = Vec::with_capacity(decoded.len());
    let mut row = vec![0u8; (w * 4) as usize];
    while reader.next_row_rgba8(alpha, &mut row).unwrap() {
        expected.extend_from_slice(&row);
    }
    assert_eq!(decoded, expected);
}

fn assert_matches_row_reader_rgb8(png: &[u8], w: u32) {
    let limits = DecodeLimits::default();
    let decoded = decode_rgb8(png, limits).unwrap().pixels;
    let mut reader = PngRowReader::new(png, limits).unwrap();
    let mut expected = Vec::with_capacity(decoded.len());
    let mut row = vec![0u8; (w * 3) as usize];
    while reader.next_row_rgb8(&mut row).unwrap() {
        expected.extend_from_slice(&row);
    }
    assert_eq!(decoded, expected);
}

#[test]
fn adam7_interlaced_and_limits_and_invalid_filters() {
    let limits = DecodeLimits::default();
    for &(w, h) in &[(1u32, 1u32), (5, 7), (17, 13)] {
        let rgba = prng_bytes(u64::from(w) * 131 + u64::from(h), (w * h * 4) as usize);
        let filtered = build_adam7_filtered(w, h, ColorType::Rgba, BitDepth::Eight, &rgba);
        let png = build_png(w, h, BitDepth::Eight, ColorType::Rgba, 1, None, None, &filtered);
        assert_eq!(decode_rgba8(&png, limits).unwrap().pixels, rgba);
        assert_eq!(decode_raw(&png, limits).unwrap().pixels, rgba);

        let rgb = prng_bytes(u64::from(w) * 149 + u64::from(h), (w * h * 3) as usize);
        let filtered_rgb = build_adam7_filtered(w, h, ColorType::Rgb, BitDepth::Eight, &rgb);
        let png_rgb = build_png(w, h, BitDepth::Eight, ColorType::Rgb, 1, None, None, &filtered_rgb);
        assert_eq!(decode_rgb8(&png_rgb, limits).unwrap().pixels, rgb);
    }

    // Invalid filter byte in RGBA8, RGB8, and expanding Gray8 -> RGBA8 streams.
    let bad_rgba = build_png(2, 2, BitDepth::Eight, ColorType::Rgba, 0, None, None, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(decode_rgba8(&bad_rgba, limits), Err(CodecError::InvalidFilter(9)));

    let bad_rgb = build_png(1, 2, BitDepth::Eight, ColorType::Rgb, 0, None, None, &[0, 1, 2, 3, 6, 4, 5, 6]);
    assert_eq!(decode_rgb8(&bad_rgb, limits), Err(CodecError::InvalidFilter(6)));

    // Adam7 indexed with tRNS exercises palette + interlaced expansion.
    let pal = [[10u8, 20, 30], [40, 50, 60]];
    let idx_native = [0u8, 1, 1, 0, 1, 0, 0, 1, 0];
    let idx_a7 = build_adam7_filtered(3, 3, ColorType::Indexed, BitDepth::Eight, &idx_native);
    let idx_a7_png = build_png(3, 3, BitDepth::Eight, ColorType::Indexed, 1, Some(&pal), Some(&[0]), &idx_a7);
    let expected_a7: Vec<u8> = idx_native
        .iter()
        .flat_map(|&i| if i == 0 { [10, 20, 30, 0] } else { [40, 50, 60, 255] })
        .collect();
    assert_eq!(decode_rgba8(&idx_a7_png, limits).unwrap().pixels, expected_a7);

    // Out-of-range palette index rejected on both expanding RGBA8 and RGB8 paths.
    let bad_pal_png = build_png(2, 1, BitDepth::Eight, ColorType::Indexed, 0, Some(&pal), None, &[0, 0, 2]);
    assert_eq!(decode_rgba8(&bad_pal_png, limits), Err(CodecError::InvalidPalette));
    assert_eq!(decode_rgb8(&bad_pal_png, limits), Err(CodecError::InvalidPalette));

    // RGBA with tRNS must still be rejected by chunk parsing.
    let rgba_trns = build_png(1, 1, BitDepth::Eight, ColorType::Rgba, 0, None, Some(&[0]), &[0, 1, 2, 3, 4]);
    assert_eq!(decode_rgba8(&rgba_trns, limits), Err(CodecError::InvalidTransparency));

    // 16-bit RGB/RGBA decode_raw exercises bpp == 6 and bpp == 8 in-place unfiltering.
    let opts = EncodeOptions { compression: 1, ..EncodeOptions::default() };
    for (ct, bpp) in [(ColorType::Rgb, 6usize), (ColorType::Rgba, 8)] {
        let raw16 = prng_bytes(bpp as u64 * 999, 5 * 19 * bpp);
        let png16 = encode_raw(5, 19, ct, BitDepth::Sixteen, &raw16, None, None, &opts).unwrap();
        assert_eq!(decode_raw(&png16, limits).unwrap().pixels, raw16);
    }

    // DecodeLimits enforced on both identity and expanding paths.
    let tight_rgb = encode_rgb8_with_options(4, 4, &[0u8; 48], &EncodeOptions::default()).unwrap();
    // Filtered size is 4 * (12 + 1) = 52; RGBA8 output is 64.
    assert!(matches!(
        decode_rgba8(&tight_rgb, DecodeLimits::new(16, 16, 256, 63)),
        Err(CodecError::MemoryLimitExceeded { .. })
    ));
    assert!(decode_rgba8(&tight_rgb, DecodeLimits::new(16, 16, 256, 64)).is_ok());

    let tight_rgba = encode_rgba8_with_options(4, 4, &[0u8; 64], &EncodeOptions::default()).unwrap();
    // Filtered size is 4 * (16 + 1) = 68.
    assert!(matches!(
        decode_rgba8(&tight_rgba, DecodeLimits::new(16, 16, 256, 67)),
        Err(CodecError::MemoryLimitExceeded { .. })
    ));
    assert!(decode_rgba8(&tight_rgba, DecodeLimits::new(16, 16, 256, 68)).is_ok());
}

#[test]
fn multi_idat_up_heavy_rgba8_and_adler32_verification() {
    // Verify branchless Paeth predictor parity with RFC 2083 on boundary and tie-breaking triples.
    let vals = [0u8, 1, 2, 127, 128, 129, 254, 255];
    for &a in &vals {
        for &b in &vals {
            for &c in &vals {
                let p = i16::from(a) + i16::from(b) - i16::from(c);
                let pa = (p - i16::from(a)).abs();
                let pb = (p - i16::from(b)).abs();
                let pc = (p - i16::from(c)).abs();
                let expected = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                assert_eq!(paeth_predictor(a, b, c), expected, "a={a} b={b} c={c}");
            }
        }
    }

    // Mostly-white 160x96 RGBA8 page (row_bytes = 640 > height = 96) with mixed None/Sub/Paeth/Up
    // rows, crossing both `shift < 64` and `shift >= 64` in `unfilter_row_shifted`, split across
    // multiple IDAT chunks so `inflate_run` exercises incremental growth without re-zeroing.
    let (w, h) = (160u32, 96u32);
    let rb = (w as usize) * 4;
    let mut pixels = vec![255u8; rb * (h as usize)];
    for y in 12..84usize {
        if y % 6 < 3 {
            for x in 16..144usize {
                if (x + y) % 5 == 0 {
                    let i = y * rb + x * 4;
                    let v = ((x * 13 + y * 7) & 0x7f) as u8;
                    pixels[i] = v;
                    pixels[i + 1] = v;
                    pixels[i + 2] = v;
                }
            }
        }
    }

    let mut filtered = Vec::with_capacity((h as usize) * (rb + 1));
    let mut frow = vec![0u8; rb];
    for y in 0..(h as usize) {
        let rf = match y {
            0..=2 => RowFilter::None,
            3..=6 => RowFilter::Sub,
            y if y % 11 == 0 => RowFilter::Paeth,
            _ => RowFilter::Up,
        };
        let prev = if y == 0 { &[][..] } else { &pixels[(y - 1) * rb..y * rb] };
        let cur = &pixels[y * rb..(y + 1) * rb];
        filter_row(rf, 4, prev, cur, &mut frow);
        filtered.push(rf as u8);
        filtered.extend_from_slice(&frow);
    }

    let mut zlib = compress_zlib(&filtered, 6);
    let build_multi_idat = |stream: &[u8]| {
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&w.to_be_bytes());
        ihdr[4..8].copy_from_slice(&h.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = ColorType::Rgba as u8;
        let mut out = Vec::from(PNG_SIGNATURE);
        out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
        let step = (stream.len() / 5).max(1);
        for part in stream.chunks(step) {
            out.extend_from_slice(&make_chunk(*b"IDAT", part));
        }
        out.extend_from_slice(&make_chunk(*b"IEND", &[]));
        out
    };

    let limits = DecodeLimits::default();
    let multi_png = build_multi_idat(&zlib);
    assert_eq!(decode_rgba8(&multi_png, limits).unwrap().pixels, pixels);

    // Flipping the Adler-32 trailer byte must still be rejected on both single- and multi-IDAT paths.
    *zlib.last_mut().unwrap() ^= 0x01;
    let bad_multi = build_multi_idat(&zlib);
    assert_eq!(
        decode_rgba8(&bad_multi, limits),
        Err(CodecError::Deflate(rune_deflate::DeflateError::ChecksumMismatch))
    );
    let mut bad_single = Vec::from(PNG_SIGNATURE);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = ColorType::Rgba as u8;
    bad_single.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
    bad_single.extend_from_slice(&make_chunk(*b"IDAT", &zlib));
    bad_single.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(
        decode_rgba8(&bad_single, limits),
        Err(CodecError::Deflate(rune_deflate::DeflateError::ChecksumMismatch))
    );
}

#[test]
fn unfilter_in_place_up_heavy_wide_page_matches_reference() {
    // 1580 px RGBA8 scanlines (6,320 bytes; 6,320 % 32 == 16 so every row exercises both the
    // 32-byte chunk loop and the 16-byte remainder) across shifts spanning < 64, == 64, and > 64,
    // including wrapping 0xff -> 0x00 additions.
    let row_bytes = 1580 * 4;
    let height = 160usize;
    let mut raw = prng_bytes(0x1283_5000_cafe_babe, row_bytes * height);
    for (i, b) in raw.iter_mut().enumerate() {
        if i % 97 == 0 {
            *b = 0xff;
        } else if i % 97 == 1 {
            *b = 0x00;
        }
    }

    let mut inflated = Vec::with_capacity(height * (row_bytes + 1));
    let mut frow = vec![0u8; row_bytes];
    for y in 0..height {
        let rf = match y {
            0 => RowFilter::None,
            1 | 70 => RowFilter::Sub,
            2 | 120 => RowFilter::Paeth,
            _ => RowFilter::Up,
        };
        let prev = if y == 0 { &[][..] } else { &raw[(y - 1) * row_bytes..y * row_bytes] };
        let cur = &raw[y * row_bytes..(y + 1) * row_bytes];
        filter_row(rf, 4, prev, cur, &mut frow);
        inflated.push(rf as u8);
        inflated.extend_from_slice(&frow);
    }
    unfilter_in_place_rows(&mut inflated, height, row_bytes, 4).unwrap();
    assert_eq!(&inflated[..row_bytes * height], raw.as_slice());

    // Also verify large shifted Up rows matching the bottom of a 1580x1580 RGBA8 page.
    let prev = prng_bytes(0xfeed_face_0001, row_bytes);
    let src = prng_bytes(0xfeed_face_0002, row_bytes);
    let expected = ref_unfilter_row(RowFilter::Up as u8, 4, &prev, &src);
    for shift in (1usize..=66).chain([127, 128, 1579, 1580]) {
        let mut buf = vec![0x5au8; shift + row_bytes];
        buf[shift..].copy_from_slice(&src);
        unfilter_row_shifted(RowFilter::Up as u8, 4, &prev, &mut buf, row_bytes, shift).unwrap();
        assert_eq!(&buf[..row_bytes], expected.as_slice(), "shift={shift}");
    }
}

#[test]
fn pipelined_rgba8_decode_large_page_and_error_precedence() {
    // 256x200 RGBA8 = 205,000 filtered bytes (> 3 * 64 KiB), crossing multiple incremental
    // Adler-32 + retired-row unfilter flushes and all 5 PNG filter types across shift 1..=200.
    let (w, h) = (256u32, 200u32);
    let rb = (w as usize) * 4;
    let mut pixels = prng_bytes(0x1308_2000_dead_beef, rb * (h as usize));
    for (i, b) in pixels.iter_mut().enumerate() {
        if i % 89 == 0 {
            *b = 0xff;
        } else if i % 89 == 1 {
            *b = 0x00;
        }
    }
    let mut filtered = Vec::with_capacity((h as usize) * (rb + 1));
    let mut frow = vec![0u8; rb];
    for y in 0..(h as usize) {
        let rf = match y % 17 {
            0 => RowFilter::None,
            1 => RowFilter::Sub,
            2 => RowFilter::Average,
            3 => RowFilter::Paeth,
            _ => RowFilter::Up,
        };
        let prev = if y == 0 { &[][..] } else { &pixels[(y - 1) * rb..y * rb] };
        filter_row(rf, 4, prev, &pixels[y * rb..(y + 1) * rb], &mut frow);
        filtered.push(rf as u8);
        filtered.extend_from_slice(&frow);
    }

    let wrap = |stream: &[u8], multi: bool| {
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&w.to_be_bytes());
        ihdr[4..8].copy_from_slice(&h.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = ColorType::Rgba as u8;
        let mut out = Vec::from(PNG_SIGNATURE);
        out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
        let step = if multi { (stream.len() / 7).max(1) } else { stream.len().max(1) };
        for part in stream.chunks(step) {
            out.extend_from_slice(&make_chunk(*b"IDAT", part));
        }
        out.extend_from_slice(&make_chunk(*b"IEND", &[]));
        out
    };

    let limits = DecodeLimits::default();
    let zlib = compress_zlib(&filtered, 6);
    for multi in [false, true] {
        let png = wrap(&zlib, multi);
        assert_eq!(decode_rgba8(&png, limits).unwrap().pixels, pixels, "multi={multi}");
    }

    // Corrupt row 0's filter byte (retired during the first 64 KiB flush) and verify zlib
    // checksum and trailing-data errors still take precedence over InvalidFilter.
    let mut bad_filtered = filtered;
    bad_filtered[0] = 9;
    let bad_filter_zlib = compress_zlib(&bad_filtered, 6);
    let mut bad_both = bad_filter_zlib.clone();
    *bad_both.last_mut().unwrap() ^= 0x01;
    let mut bad_trailing = bad_filter_zlib.clone();
    bad_trailing.push(0);
    for multi in [false, true] {
        assert_eq!(
            decode_rgba8(&wrap(&bad_filter_zlib, multi), limits),
            Err(CodecError::InvalidFilter(9)),
            "invalid filter multi={multi}"
        );
        assert_eq!(
            decode_rgba8(&wrap(&bad_both, multi), limits),
            Err(CodecError::Deflate(rune_deflate::DeflateError::ChecksumMismatch)),
            "checksum precedence multi={multi}"
        );
        assert_eq!(
            decode_rgba8(&wrap(&bad_trailing, multi), limits),
            Err(CodecError::TrailingData),
            "trailing precedence multi={multi}"
        );
    }
}

#[test]
fn paeth_stbi_matches_reference_exhaustively() {
    for a in 0..=255u8 {
        let ai = i16::from(a);
        for b in 0..=255u8 {
            let bi = i16::from(b);
            for c in 0..=255u8 {
                let got = paeth_stbi_i16(ai, bi, i16::from(c)) as u8;
                assert_eq!(got, paeth_predictor(a, b, c), "mismatch for ({a}, {b}, {c})");
            }
        }
    }
}

#[test]
fn paired_paeth_rgba8_widths_heights_and_error_precedence() {
    let limits = DecodeLimits::default();
    // Covers 1-pixel width, small odd/even widths, tall narrow (shift >= row_bytes),
    // odd/even heights (leaving 0 or 1 unpaired trailing Paeth row), and 256x192 (> 64 KiB
    // pipelined retire boundaries).
    for (w, h) in [(1u32, 1u32), (1, 2), (1, 3), (1, 16), (2, 17), (3, 9), (5, 12), (256, 192), (256, 193)] {
        let rb = (w as usize) * 4;
        let pixels = prng_bytes(0x1311_3000 ^ ((w as u64) << 16) ^ (h as u64), rb * (h as usize));
        let mut filtered = Vec::with_capacity((h as usize) * (rb + 1));
        let mut frow = vec![0u8; rb];
        for y in 0..(h as usize) {
            let prev = if y == 0 { &[][..] } else { &pixels[(y - 1) * rb..y * rb] };
            filter_row(RowFilter::Paeth, 4, prev, &pixels[y * rb..(y + 1) * rb], &mut frow);
            filtered.push(RowFilter::Paeth as u8);
            filtered.extend_from_slice(&frow);
        }
        let mut in_place = filtered.clone();
        unfilter_in_place_rows(&mut in_place, h as usize, rb, 4).unwrap();
        assert_eq!(&in_place[..pixels.len()], pixels.as_slice(), "in_place {w}x{h}");

        if w == 256 {
            let zlib = compress_zlib(&filtered, 1);
            let mut ihdr = [0u8; 13];
            ihdr[0..4].copy_from_slice(&w.to_be_bytes());
            ihdr[4..8].copy_from_slice(&h.to_be_bytes());
            ihdr[8] = 8;
            ihdr[9] = ColorType::Rgba as u8;
            let mut png = Vec::from(PNG_SIGNATURE);
            png.extend_from_slice(&make_chunk(*b"IHDR", &ihdr));
            png.extend_from_slice(&make_chunk(*b"IDAT", &zlib));
            png.extend_from_slice(&make_chunk(*b"IEND", &[]));
            assert_eq!(decode_rgba8(&png, limits).unwrap().pixels, pixels, "decode {w}x{h}");
        }
    }

    // A Paeth row immediately followed by an invalid filter byte must not be paired and must
    // report the exact invalid filter byte on the second row.
    let (w, h) = (8usize, 4usize);
    let rb = w * 4;
    let mut bad = vec![0u8; h * (rb + 1)];
    for y in 0..h {
        bad[y * (rb + 1)] = 4;
    }
    bad[2 * (rb + 1)] = 7;
    assert_eq!(unfilter_in_place_rows(&mut bad, h, rb, 4), Err(CodecError::InvalidFilter(7)));
}
