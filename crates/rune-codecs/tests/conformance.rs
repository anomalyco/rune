use std::fs;
use std::path::Path;

use rune_codecs::png::{
    AnimationControl, ApngDecoder, BitDepth, BlendOp, Chromaticities, Cicp, ColorType, DisposeOp,
    EncodeOptions, FilterStrategy, FrameControl, InterlaceMethod, PNG_SIGNATURE, PixelDimensions,
    PngRowReader, SrgbIntent, Transparency, Unit, decode_premultiplied_rgba8, decode_raw,
    decode_rgb8, decode_rgba8, decode_with_scratch, encode_gray8, encode_raw, encode_rgb8,
    encode_rgba8, encode_rgba8_with_options, encode_rgba16_with_options, read_header, read_info,
};
use rune_codecs::{AlphaMode, CodecError, DecodeLimits, premultiply_channel, premultiply_rgba8};
use rune_deflate::{Crc32, InflateScratch, compress_zlib};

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

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (i16::from(a), i16::from(b), i16::from(c));
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc { a as u8 } else if pb <= pc { b as u8 } else { c as u8 }
}

fn filter_scanline(ftype: u8, bpp: usize, prev: &[u8], row: &[u8], out: &mut Vec<u8>) {
    out.push(ftype);
    for i in 0..row.len() {
        let a = if i >= bpp { row[i - bpp] } else { 0 };
        let b = if prev.is_empty() { 0 } else { prev[i] };
        let c = if i >= bpp && !prev.is_empty() { prev[i - bpp] } else { 0 };
        let pred = match ftype {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((u16::from(a) + u16::from(b)) >> 1) as u8,
            4 => paeth(a, b, c),
            _ => unreachable!(),
        };
        out.push(row[i].wrapping_sub(pred));
    }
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
    let bits = usize::from(depth.bits());
    let ch = ct.channels();
    let full_rb = ((w as usize) * ch * bits).div_ceil(8);
    let bpp = (ch * bits).div_ceil(8);
    let mut filtered = Vec::new();
    let mut row_idx = 0u8;
    for pass in 0..7 {
        if w <= X0[pass] || h <= Y0[pass] {
            continue;
        }
        let pw = ((w - 1 - X0[pass]) / DX[pass] + 1) as usize;
        let ph = ((h - 1 - Y0[pass]) / DY[pass] + 1) as usize;
        let prb = (pw * ch * bits).div_ceil(8);
        let mut prev = Vec::new();
        for py in 0..ph {
            let y = (Y0[pass] as usize) + py * (DY[pass] as usize);
            let src_row = &native[y * full_rb..(y + 1) * full_rb];
            let mut cur = vec![0u8; prb];
            if bits >= 8 {
                let pb = ch * (bits / 8);
                for px in 0..pw {
                    let x = (X0[pass] as usize) + px * (DX[pass] as usize);
                    cur[px * pb..(px + 1) * pb].copy_from_slice(&src_row[x * pb..(x + 1) * pb]);
                }
            } else {
                let mask = (1u8 << bits) - 1;
                let ppb = 8 / bits;
                for px in 0..pw {
                    let x = (X0[pass] as usize) + px * (DX[pass] as usize);
                    let v = (src_row[x / ppb] >> (bits * (ppb - 1 - (x % ppb)))) & mask;
                    cur[px / ppb] |= v << (bits * (ppb - 1 - (px % ppb)));
                }
            }
            filter_scanline(row_idx % 5, bpp, &prev, &cur, &mut filtered);
            prev = cur;
            row_idx = row_idx.wrapping_add(1);
        }
    }
    filtered
}

fn build_adam7_png(
    w: u32,
    h: u32,
    ct: ColorType,
    depth: BitDepth,
    native: &[u8],
    palette: Option<&[[u8; 3]]>,
    trns: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(w, h, depth.bits(), ct as u8, 1)));
    if let Some(pal) = palette {
        let flat: Vec<u8> = pal.iter().flat_map(|c| *c).collect();
        out.extend_from_slice(&make_chunk(*b"PLTE", &flat));
    }
    if let Some(t) = trns {
        out.extend_from_slice(&make_chunk(*b"tRNS", t));
    }
    let z = compress_zlib(&build_adam7_filtered(w, h, ct, depth, native), 4);
    out.extend_from_slice(&make_chunk(*b"IDAT", &z));
    out.extend_from_slice(&make_chunk(*b"IEND", &[]));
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

fn round16(v: u16) -> u8 {
    ((u32::from(v) + 128) / 257) as u8
}

#[test]
fn premultiply_channel_exhaustive_exact_rounding() {
    for c in 0u32..=255 {
        for a in 0u32..=255 {
            let expected = ((c * a * 2 + 255) / 510) as u8;
            assert_eq!(premultiply_channel(c as u8, a as u8), expected, "c={c} a={a}");
        }
    }
    let mut buf = vec![255, 128, 64, 0, 200, 100, 50, 255, 128, 128, 128, 128, 99];
    premultiply_rgba8(&mut buf);
    assert_eq!(buf, vec![0, 0, 0, 0, 200, 100, 50, 255, 64, 64, 64, 128, 99]);
}

#[test]
fn png_all_color_types_bit_depths_and_filters() {
    let limits = DecodeLimits::default();
    let filters = [
        FilterStrategy::None,
        FilterStrategy::Sub,
        FilterStrategy::Up,
        FilterStrategy::Average,
        FilterStrategy::Paeth,
        FilterStrategy::Adaptive,
    ];

    // Grayscale 1, 2, 4, 8, 16 across odd & even widths.
    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four, BitDepth::Eight, BitDepth::Sixteen] {
        let bits = usize::from(depth.bits());
        let max_v = (1u32 << bits) - 1;
        for &(w, h) in &[(1u32, 1u32), (3, 2), (7, 5), (13, 9)] {
            let rb = ((w as usize) * bits).div_ceil(8);
            let mut raw = vec![0u8; rb * (h as usize)];
            let mut expected = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let v = ((x * 37 + y * 91 + bits * 13) as u32) % (max_v + 1);
                    let g8 = match depth {
                        BitDepth::One => (v * 255) as u8,
                        BitDepth::Two => (v * 85) as u8,
                        BitDepth::Four => (v * 17) as u8,
                        BitDepth::Eight => v as u8,
                        BitDepth::Sixteen => round16(v as u16),
                    };
                    if depth == BitDepth::Sixteen {
                        let be = (v as u16).to_be_bytes();
                        raw[y * rb + x * 2..y * rb + x * 2 + 2].copy_from_slice(&be);
                    } else {
                        let ppb = 8 / bits;
                        raw[y * rb + x / ppb] |= (v as u8) << (bits * (ppb - 1 - (x % ppb)));
                    }
                    expected.extend_from_slice(&[g8, g8, g8, 255]);
                }
            }
            let enc = encode_raw(
                w,
                h,
                ColorType::Grayscale,
                depth,
                &raw,
                None,
                None,
                &EncodeOptions::default(),
            )
            .unwrap();
            let dec = decode_rgba8(&enc, limits).unwrap();
            assert_eq!(dec.pixels, expected, "gray depth={bits} {w}x{h}");
            assert_eq!(decode_raw(&enc, limits).unwrap().pixels, raw);
            let rgb = decode_rgb8(&enc, limits).unwrap();
            assert_eq!(rgb.pixels.len(), (w * h * 3) as usize);
        }
    }

    // Indexed 1, 2, 4, 8 with partial tRNS + premultiplied comparison.
    let full_pal: Vec<[u8; 3]> =
        (0..256).map(|i| [(i * 7) as u8, (i * 19) as u8, (i * 43) as u8]).collect();
    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four, BitDepth::Eight] {
        let bits = usize::from(depth.bits());
        let plen = ((1usize << bits) - 1).max(2);
        let pal = &full_pal[..plen];
        let trns: Vec<u8> = (0..(plen / 2)).map(|i| ((i * 53) & 0xFF) as u8).collect();
        let (w, h) = (11u32, 7u32);
        let rb = ((w as usize) * bits).div_ceil(8);
        let ppb = 8 / bits;
        let mut raw = vec![0u8; rb * h as usize];
        let mut expected = Vec::new();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let idx = (x * 5 + y * 11) % plen;
                raw[y * rb + x / ppb] |= (idx as u8) << (bits * (ppb - 1 - (x % ppb)));
                let [r, g, b] = pal[idx];
                let a = trns.get(idx).copied().unwrap_or(255);
                expected.extend_from_slice(&[r, g, b, a]);
            }
        }
        let enc = encode_raw(
            w,
            h,
            ColorType::Indexed,
            depth,
            &raw,
            Some(pal),
            Some(&trns),
            &EncodeOptions::default(),
        )
        .unwrap();
        let dec = decode_rgba8(&enc, limits).unwrap();
        assert_eq!(dec.pixels, expected);
        assert_eq!(dec.info.trns, Some(Transparency::Indexed(trns.clone())));
        assert!(!dec.info.is_opaque());
        assert_eq!(decode_rgb8(&enc, limits).unwrap_err(), CodecError::UnsupportedFormat);
        let mut exp_pre = expected.clone();
        premultiply_rgba8(&mut exp_pre);
        assert_eq!(decode_premultiplied_rgba8(&enc, limits).unwrap().pixels, exp_pre);
    }

    // All 5 filters + adaptive on RGB8, RGBA8, LA8, RGB16, LA16, RGBA16.
    for &(ct, depth) in &[
        (ColorType::Rgb, BitDepth::Eight),
        (ColorType::Rgba, BitDepth::Eight),
        (ColorType::GrayscaleAlpha, BitDepth::Eight),
        (ColorType::Rgb, BitDepth::Sixteen),
        (ColorType::GrayscaleAlpha, BitDepth::Sixteen),
        (ColorType::Rgba, BitDepth::Sixteen),
    ] {
        let (w, h) = (19u32, 13u32);
        let bpp = ct.channels() * usize::from(depth.bits() / 8);
        let raw = prng_bytes(0xC0DE_0000 + bpp as u64, (w * h) as usize * bpp);
        let mut baseline = None;
        for &filter in &filters {
            let opts = EncodeOptions { filter, compression: 1, ..EncodeOptions::default() };
            let enc = encode_raw(w, h, ct, depth, &raw, None, None, &opts).unwrap();
            assert_eq!(decode_raw(&enc, limits).unwrap().pixels, raw, "{ct:?} {depth:?} {filter:?}");
            let dec = decode_rgba8(&enc, limits).unwrap();
            if let Some(ref b) = baseline {
                assert_eq!(&dec.pixels, b);
            } else {
                baseline = Some(dec.pixels.clone());
            }
            let mut exp_pre = dec.pixels.clone();
            premultiply_rgba8(&mut exp_pre);
            assert_eq!(decode_premultiplied_rgba8(&enc, limits).unwrap().pixels, exp_pre);
        }
    }

    // Convenience encoders & 16-bit rounding edge values.
    let rgba16_vals: [u16; 8] = [0, 128, 129, 256, 257, 32896, 65407, 65535];
    let rgba16_be: Vec<u8> = rgba16_vals.iter().flat_map(|v| v.to_be_bytes()).collect();
    let enc16 = encode_rgba16_with_options(2, 1, &rgba16_be, &EncodeOptions::default()).unwrap();
    assert_eq!(decode_rgba8(&enc16, limits).unwrap().pixels, vec![0, 0, 1, 1, 1, 128, 255, 255]);
    assert_eq!(decode_raw(&enc16, limits).unwrap().pixels, rgba16_be);

    let g = prng_bytes(1, 35);
    assert_eq!(decode_raw(&encode_gray8(7, 5, &g).unwrap(), limits).unwrap().pixels, g);
    let rgb = prng_bytes(2, 35 * 3);
    assert_eq!(decode_rgb8(&encode_rgb8(7, 5, &rgb).unwrap(), limits).unwrap().pixels, rgb);
    let rgba = prng_bytes(3, 35 * 4);
    assert_eq!(decode_rgba8(&encode_rgba8(7, 5, &rgba).unwrap(), limits).unwrap().pixels, rgba);
}

#[test]
fn png_adam7_interlacing_all_edge_sizes() {
    let limits = DecodeLimits::default();
    let pal = vec![[10, 20, 30], [200, 100, 50], [5, 250, 120], [90, 90, 90]];
    let trns_idx = vec![0u8, 128];
    for &(w, h) in &[(1, 1), (1, 2), (2, 1), (2, 2), (3, 5), (4, 4), (5, 3), (7, 9), (8, 8), (17, 13)]
    {
        for &(ct, depth, use_pal) in &[
            (ColorType::Grayscale, BitDepth::One, false),
            (ColorType::Grayscale, BitDepth::Four, false),
            (ColorType::Grayscale, BitDepth::Sixteen, false),
            (ColorType::Indexed, BitDepth::Two, true),
            (ColorType::Rgb, BitDepth::Eight, false),
            (ColorType::Rgba, BitDepth::Eight, false),
            (ColorType::Rgba, BitDepth::Sixteen, false),
        ] {
            let bits = usize::from(depth.bits());
            let rb = ((w as usize) * ct.channels() * bits).div_ceil(8);
            let mut raw = prng_bytes(u64::from(w * 97 + h * 31) + bits as u64, rb * h as usize);
            if bits < 8 {
                let used = (w as usize) * bits % 8;
                if used != 0 {
                    let mask = !((1u8 << (8 - used)) - 1);
                    for y in 0..h as usize {
                        raw[(y + 1) * rb - 1] &= mask;
                    }
                }
            }
            let p_opt = use_pal.then_some(pal.as_slice());
            let t_opt = use_pal.then_some(trns_idx.as_slice());
            let plain =
                encode_raw(w, h, ct, depth, &raw, p_opt, t_opt, &EncodeOptions::default()).unwrap();
            let inter = build_adam7_png(w, h, ct, depth, &raw, p_opt, t_opt);
            let d_plain = decode_rgba8(&plain, limits).unwrap();
            let d_inter = decode_rgba8(&inter, limits).unwrap();
            assert_eq!(d_inter.info.interlace, InterlaceMethod::Adam7);
            assert_eq!(d_inter.pixels, d_plain.pixels, "{ct:?} {depth:?} {w}x{h}");
            assert_eq!(decode_raw(&inter, limits).unwrap().pixels, raw);
            assert_eq!(
                decode_premultiplied_rgba8(&inter, limits).unwrap().pixels,
                decode_premultiplied_rgba8(&plain, limits).unwrap().pixels
            );
            if d_plain.info.is_opaque() {
                assert_eq!(
                    decode_rgb8(&inter, limits).unwrap().pixels,
                    decode_rgb8(&plain, limits).unwrap().pixels
                );
            }
        }
    }
}

#[test]
fn png_trns_gray_and_rgb_exact_raw_comparison() {
    let limits = DecodeLimits::default();
    // 16-bit grayscale: 0x0000 and 0x0001 both round to 0; only 0x0001 should become transparent.
    let g16: Vec<u8> = [0x0000u16, 0x0001, 0x8080].iter().flat_map(|v| v.to_be_bytes()).collect();
    let enc = encode_raw(
        3,
        1,
        ColorType::Grayscale,
        BitDepth::Sixteen,
        &g16,
        None,
        Some(&0x0001u16.to_be_bytes()),
        &EncodeOptions::default(),
    )
    .unwrap();
    let dec = decode_rgba8(&enc, limits).unwrap();
    assert_eq!(dec.pixels, vec![0, 0, 0, 255, 0, 0, 0, 0, 128, 128, 128, 255]);

    // 16-bit RGB: only exact (0x1234, 0x5678, 0x9ABC) is transparent; straight keeps RGB, premul zeroes.
    let rgb16: Vec<u8> = [0x1234u16, 0x5678, 0x9ABC, 0x1235, 0x5678, 0x9ABC]
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    let trns: Vec<u8> = [0x1234u16, 0x5678, 0x9ABC].iter().flat_map(|v| v.to_be_bytes()).collect();
    let enc = encode_raw(
        2,
        1,
        ColorType::Rgb,
        BitDepth::Sixteen,
        &rgb16,
        None,
        Some(&trns),
        &EncodeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        decode_rgba8(&enc, limits).unwrap().pixels,
        vec![round16(0x1234), round16(0x5678), round16(0x9ABC), 0, round16(0x1235), round16(0x5678), round16(0x9ABC), 255]
    );
    assert_eq!(
        decode_premultiplied_rgba8(&enc, limits).unwrap().pixels,
        vec![0, 0, 0, 0, round16(0x1235), round16(0x5678), round16(0x9ABC), 255]
    );

    // 2-bit grayscale tRNS matches raw unpacked 2-bit value `2` (expanded to 170).
    let enc = encode_raw(
        4,
        1,
        ColorType::Grayscale,
        BitDepth::Two,
        &[0b00_01_10_11],
        None,
        Some(&2u16.to_be_bytes()),
        &EncodeOptions::default(),
    )
    .unwrap();
    assert_eq!(
        decode_rgba8(&enc, limits).unwrap().pixels,
        vec![0, 0, 0, 255, 85, 85, 85, 255, 170, 170, 170, 0, 255, 255, 255, 255]
    );
}

#[test]
fn png_metadata_split_idat_post_idat_exif_and_row_reader() {
    let limits = DecodeLimits::default();
    let icc = prng_bytes(42, 4096);
    let cicp = Cicp {
        color_primaries: 12,
        transfer_characteristics: 13,
        matrix_coefficients: 0,
        video_full_range: true,
    };
    let chrm = Chromaticities {
        white_x: 31270,
        white_y: 32900,
        red_x: 64000,
        red_y: 33000,
        green_x: 30000,
        green_y: 60000,
        blue_x: 15000,
        blue_y: 6000,
    };
    let phys = PixelDimensions { x_per_unit: 5669, y_per_unit: 5669, unit: Unit::Meter };
    let exif = b"MM\x00*\x00\x00\x00\x08\x00\x00";
    let rgba = prng_bytes(77, 8 * 6 * 4);
    let opts = EncodeOptions {
        compression: 6,
        filter: FilterStrategy::Adaptive,
        srgb: Some(SrgbIntent::RelativeColorimetric),
        iccp: Some(("Display P3\u{00E9}", &icc)),
        cicp: Some(cicp),
        gamma: Some(45455),
        chrm: Some(chrm),
        phys: Some(phys),
        exif: Some(exif),
        text: &[],
    };
    let enc = encode_rgba8_with_options(8, 6, &rgba, &opts).unwrap();
    let info = read_info(&enc, limits).unwrap();
    assert_eq!(info.srgb, Some(SrgbIntent::RelativeColorimetric));
    assert_eq!(info.iccp.as_ref().unwrap().name, "Display P3\u{00E9}");
    assert_eq!(info.icc_profile(), Some(icc.as_slice()));
    assert_eq!(info.cicp, Some(cicp));
    assert_eq!(info.gamma, Some(45455));
    assert_eq!(info.chrm, Some(chrm));
    assert_eq!(info.phys, Some(phys));
    assert_eq!(info.exif.as_deref(), Some(exif.as_slice()));

    // Split IDAT into 1-byte chunks with empty IDATs around them + post-IDAT eXIf.
    let mut filtered = Vec::new();
    for y in 0..6 {
        filter_scanline(0, 4, &[], &rgba[y * 32..(y + 1) * 32], &mut filtered);
    }
    let z = compress_zlib(&filtered, 6);
    let mut split = PNG_SIGNATURE.to_vec();
    split.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(8, 6, 8, 6, 0)));
    split.extend_from_slice(&make_chunk(*b"IDAT", &[]));
    for b in &z {
        split.extend_from_slice(&make_chunk(*b"IDAT", &[*b]));
    }
    split.extend_from_slice(&make_chunk(*b"IDAT", &[]));
    split.extend_from_slice(&make_chunk(*b"tEXt", b"Comment\0ignored ancillary"));
    split.extend_from_slice(&make_chunk(*b"eXIf", exif));
    split.extend_from_slice(&make_chunk(*b"IEND", &[]));

    let mut scratch = InflateScratch::new();
    let dec = decode_with_scratch(&split, limits, AlphaMode::Straight, &mut scratch).unwrap();
    assert_eq!(dec.pixels, rgba);
    assert_eq!(dec.info.exif.as_deref(), Some(exif.as_slice()));

    // Row reader streaming RGBA8, raw, and opaque RGB8.
    let mut rr = PngRowReader::new(&split, limits).unwrap();
    assert_eq!(rr.raw_row_bytes(), 32);
    let mut bad_row = vec![0u8; 31];
    assert!(matches!(
        rr.next_row_rgba8(AlphaMode::Straight, &mut bad_row),
        Err(CodecError::InvalidBufferLength { expected: 32, actual: 31 })
    ));
    assert_eq!(rr.next_row_rgb8(&mut [0u8; 24]), Err(CodecError::UnsupportedFormat));
    let mut row = vec![0u8; 32];
    for y in 0..6 {
        assert!(rr.next_row_rgba8(AlphaMode::Straight, &mut row).unwrap());
        assert_eq!(row, rgba[y * 32..(y + 1) * 32]);
    }
    assert!(!rr.next_row_rgba8(AlphaMode::Straight, &mut row).unwrap());

    let rgb = prng_bytes(88, 5 * 4 * 3);
    let rgb_png = encode_rgb8(5, 4, &rgb).unwrap();
    let mut rr_rgb = PngRowReader::new(&rgb_png, limits).unwrap();
    let mut rrow = vec![0u8; 15];
    for y in 0..4 {
        assert!(rr_rgb.next_row_rgb8(&mut rrow).unwrap());
        assert_eq!(rrow, rgb[y * 15..(y + 1) * 15]);
    }
    assert!(!rr_rgb.next_row_rgb8(&mut rrow).unwrap());

    // Adam7 rejected by PngRowReader.
    let a7 = build_adam7_png(4, 4, ColorType::Rgba, BitDepth::Eight, &prng_bytes(9, 64), None, None);
    assert_eq!(PngRowReader::new(&a7, limits).unwrap_err(), CodecError::UnsupportedFormat);
}

fn fctl_payload(fc: FrameControl) -> [u8; 26] {
    let mut d = [0u8; 26];
    d[0..4].copy_from_slice(&fc.sequence_number.to_be_bytes());
    d[4..8].copy_from_slice(&fc.width.to_be_bytes());
    d[8..12].copy_from_slice(&fc.height.to_be_bytes());
    d[12..16].copy_from_slice(&fc.x_offset.to_be_bytes());
    d[16..20].copy_from_slice(&fc.y_offset.to_be_bytes());
    d[20..22].copy_from_slice(&fc.delay_num.to_be_bytes());
    d[22..24].copy_from_slice(&fc.delay_den.to_be_bytes());
    d[24] = fc.dispose_op as u8;
    d[25] = fc.blend_op as u8;
    d
}

fn zlib_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut filtered = Vec::new();
    let rb = (w as usize) * 4;
    for y in 0..h as usize {
        filter_scanline(0, 4, &[], &rgba[y * rb..(y + 1) * rb], &mut filtered);
    }
    compress_zlib(&filtered, 4)
}

#[test]
fn apng_multiframe_and_thumbnail_only_and_errors() {
    let limits = DecodeLimits::default();
    let f0_px = prng_bytes(101, 4 * 4 * 4);
    let f1_px = prng_bytes(102, 2 * 3 * 4);
    let f2_px = prng_bytes(103, 2 * 4);
    let fc0 = FrameControl {
        sequence_number: 0,
        width: 4,
        height: 4,
        x_offset: 0,
        y_offset: 0,
        delay_num: 1,
        delay_den: 10,
        dispose_op: DisposeOp::None,
        blend_op: BlendOp::Source,
    };
    let fc1 = FrameControl {
        sequence_number: 1,
        width: 2,
        height: 3,
        x_offset: 2,
        y_offset: 1,
        delay_num: 5,
        delay_den: 0, // treated as 100 -> 50 ms
        dispose_op: DisposeOp::Background,
        blend_op: BlendOp::Over,
    };
    let fc2 = FrameControl {
        sequence_number: 4,
        width: 1,
        height: 2,
        x_offset: 0,
        y_offset: 2,
        delay_num: 33,
        delay_den: 1000,
        dispose_op: DisposeOp::Previous,
        blend_op: BlendOp::Source,
    };

    let mut data = PNG_SIGNATURE.to_vec();
    data.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(4, 4, 8, 6, 0)));
    data.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 3, 0, 0, 0, 7]));
    data.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(fc0)));
    data.extend_from_slice(&make_chunk(*b"IDAT", &zlib_rgba(4, 4, &f0_px)));
    data.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(fc1)));
    let z1 = zlib_rgba(2, 3, &f1_px);
    let mid = z1.len() / 2;
    let mut fd1a = 2u32.to_be_bytes().to_vec();
    fd1a.extend_from_slice(&z1[..mid]);
    let mut fd1b = 3u32.to_be_bytes().to_vec();
    fd1b.extend_from_slice(&z1[mid..]);
    data.extend_from_slice(&make_chunk(*b"fdAT", &fd1a));
    data.extend_from_slice(&make_chunk(*b"fdAT", &fd1b));
    data.extend_from_slice(&make_chunk(*b"eXIf", b"II*\x00"));
    data.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(fc2)));
    let mut fd2 = 5u32.to_be_bytes().to_vec();
    fd2.extend_from_slice(&zlib_rgba(1, 2, &f2_px));
    data.extend_from_slice(&make_chunk(*b"fdAT", &fd2));
    data.extend_from_slice(&make_chunk(*b"IEND", &[]));

    let mut dec = ApngDecoder::new(&data, limits).unwrap();
    assert_eq!(dec.animation_control(), AnimationControl { num_frames: 3, num_plays: 7 });
    assert!(!dec.has_default_image_only());
    let fr0 = dec.next_frame(AlphaMode::Straight).unwrap().unwrap();
    assert_eq!(fr0.control, fc0);
    assert_eq!(fr0.pixels, f0_px);
    let fr1 = dec.next_frame(AlphaMode::Straight).unwrap().unwrap();
    assert_eq!(fr1.control, fc1);
    assert!((fr1.control.delay_ms() - 50.0).abs() < 1e-9);
    assert_eq!(fr1.pixels, f1_px);
    let mut exp2_pre = f2_px.clone();
    premultiply_rgba8(&mut exp2_pre);
    let fr2 = dec.next_frame(AlphaMode::Premultiplied).unwrap().unwrap();
    assert_eq!(fr2.control, fc2);
    assert_eq!(fr2.pixels, exp2_pre);
    assert_eq!(dec.info().exif.as_deref(), Some(b"II*\x00".as_slice()));
    assert!(dec.next_frame(AlphaMode::Straight).unwrap().is_none());
    assert_eq!(dec.decoded_frames(), 3);

    // Still-image decode of APNG yields default image.
    assert_eq!(decode_rgba8(&data, limits).unwrap().pixels, f0_px);

    // Thumbnail-only IDAT (no fcTL before IDAT).
    let thumb = prng_bytes(104, 4 * 4 * 4);
    let mut data2 = PNG_SIGNATURE.to_vec();
    data2.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(4, 4, 8, 6, 0)));
    data2.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
    data2.extend_from_slice(&make_chunk(*b"IDAT", &zlib_rgba(4, 4, &thumb)));
    let fc_sub = FrameControl { sequence_number: 0, ..fc1 };
    data2.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(fc_sub)));
    let mut fd_sub = 1u32.to_be_bytes().to_vec();
    fd_sub.extend_from_slice(&zlib_rgba(2, 3, &f1_px));
    data2.extend_from_slice(&make_chunk(*b"fdAT", &fd_sub));
    data2.extend_from_slice(&make_chunk(*b"IEND", &[]));

    let mut dec2 = ApngDecoder::new(&data2, limits).unwrap();
    assert!(dec2.has_default_image_only());
    assert_eq!(dec2.read_default_image(AlphaMode::Straight).unwrap(), thumb);
    assert_eq!(dec2.next_frame(AlphaMode::Straight).unwrap().unwrap().pixels, f1_px);
    assert!(dec2.next_frame(AlphaMode::Straight).unwrap().is_none());

    // Negative APNG cases.
    let plain = encode_rgba8(2, 2, &[0u8; 16]).unwrap();
    assert_eq!(ApngDecoder::new(&plain, limits).unwrap_err(), CodecError::MissingData);

    // Sequence gap.
    let mut bad_seq = PNG_SIGNATURE.to_vec();
    bad_seq.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(4, 4, 8, 6, 0)));
    bad_seq.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
    bad_seq.extend_from_slice(&make_chunk(*b"IDAT", &zlib_rgba(4, 4, &thumb)));
    bad_seq.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(FrameControl { sequence_number: 1, ..fc0 })));
    bad_seq.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(ApngDecoder::new(&bad_seq, limits).unwrap().next_frame(AlphaMode::Straight).unwrap_err(), CodecError::InvalidAnimation);

    // Out-of-bounds frame rect.
    let mut bad_rect = PNG_SIGNATURE.to_vec();
    bad_rect.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(4, 4, 8, 6, 0)));
    bad_rect.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
    bad_rect.extend_from_slice(&make_chunk(*b"IDAT", &zlib_rgba(4, 4, &thumb)));
    bad_rect.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(FrameControl { sequence_number: 0, x_offset: 3, width: 2, ..fc0 })));
    bad_rect.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(ApngDecoder::new(&bad_rect, limits).unwrap().next_frame(AlphaMode::Straight).unwrap_err(), CodecError::InvalidAnimation);
}

#[test]
fn real_repository_png_fixtures_decode_and_roundtrip() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let limits = DecodeLimits::default();
    let mut decoded_count = 0usize;

    fn visit(dir: &Path, limits: DecodeLimits, roundtrip: bool, count: &mut usize) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(&path, limits, roundtrip, count);
            } else if path.extension().and_then(|e| e.to_str()) == Some("png") {
                let bytes = fs::read(&path).unwrap();
                assert_eq!(&bytes[..8], &PNG_SIGNATURE, "{}", path.display());
                let hdr = read_header(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert!(hdr.width > 0 && hdr.height > 0);
                let dec =
                    decode_rgba8(&bytes, limits).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert_eq!((dec.info.width, dec.info.height), (hdr.width, hdr.height));
                assert_eq!(dec.pixels.len(), (hdr.width as usize) * (hdr.height as usize) * 4);
                if roundtrip {
                    let re = encode_rgba8(hdr.width, hdr.height, &dec.pixels).unwrap();
                    let re_dec = decode_rgba8(&re, limits).unwrap();
                    assert_eq!(re_dec.pixels, dec.pixels, "roundtrip {}", path.display());
                }
                *count += 1;
            }
        }
    }

    visit(&root.join("crates/rune-host/src/input/cursor"), limits, true, &mut decoded_count);
    visit(&root.join("crates/rune/tests/coretext"), limits, true, &mut decoded_count);
    visit(&root.join("site/public"), limits, false, &mut decoded_count);
    visit(&root.join("demo/fx"), limits, false, &mut decoded_count);
    visit(&root.join("demo/text"), limits, false, &mut decoded_count);
    assert!(decoded_count >= 50, "expected >= 50 real repo PNGs, decoded {decoded_count}");
}

#[test]
fn adversarial_png_bombs_truncation_and_corruption() {
    let limits = DecodeLimits::default();

    // Dimension bomb rejected immediately before allocation.
    let mut dim_bomb = PNG_SIGNATURE.to_vec();
    dim_bomb.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(0x7FFF_FFFF, 0x7FFF_FFFF, 8, 6, 0)));
    assert!(matches!(decode_rgba8(&dim_bomb, limits), Err(CodecError::DimensionsExceeded { .. })));

    let mut zero_dim = PNG_SIGNATURE.to_vec();
    zero_dim.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(0, 10, 8, 6, 0)));
    assert_eq!(read_header(&zero_dim), Err(CodecError::InvalidDimensions));

    // Pixel and byte limits.
    let mut px_png = PNG_SIGNATURE.to_vec();
    px_png.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1000, 1000, 8, 6, 0)));
    px_png.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0u8; 4], 1)));
    px_png.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert!(matches!(
        decode_rgba8(&px_png, DecodeLimits::new(2000, 2000, 500_000, usize::MAX)),
        Err(CodecError::PixelsExceeded { .. })
    ));
    assert!(matches!(
        decode_rgba8(&px_png, DecodeLimits::new(2000, 2000, 2_000_000, 4096)),
        Err(CodecError::MemoryLimitExceeded { .. })
    ));

    // Decompression bomb: 1x1 claiming small dims, zlib expands to 64 KiB.
    let mut z_bomb = PNG_SIGNATURE.to_vec();
    z_bomb.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    z_bomb.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&vec![0u8; 65_536], 6)));
    z_bomb.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert!(matches!(decode_rgba8(&z_bomb, limits), Err(CodecError::MemoryLimitExceeded { .. })));

    // iCCP bomb.
    let mut iccp_payload = b"bomb\0\0".to_vec();
    iccp_payload.extend_from_slice(&compress_zlib(&vec![0u8; 32_768], 6));
    let mut iccp_bomb = PNG_SIGNATURE.to_vec();
    iccp_bomb.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    iccp_bomb.extend_from_slice(&make_chunk(*b"iCCP", &iccp_payload));
    iccp_bomb.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0; 5], 1)));
    iccp_bomb.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert!(matches!(
        read_info(&iccp_bomb, DecodeLimits::new(16, 16, 256, 1024)),
        Err(CodecError::MemoryLimitExceeded { .. })
    ));

    // Valid PNG: single-bit CRC flip in IHDR/IDAT/IEND and every prefix truncation.
    let valid = encode_rgba8(3, 3, &prng_bytes(5, 36)).unwrap();
    for cut in 0..valid.len() {
        assert!(decode_rgba8(&valid[..cut], limits).is_err(), "prefix {cut} must fail");
    }
    let mut bad_sig = valid.clone();
    bad_sig[0] ^= 1;
    assert_eq!(decode_rgba8(&bad_sig, limits).unwrap_err(), CodecError::InvalidSignature);

    // Flip IHDR data (byte 16), IHDR CRC (byte 32), IDAT CRC (len - 13), and IEND CRC (len - 1).
    for &flip in &[16usize, 32, valid.len() - 13, valid.len() - 1] {
        let mut bad = valid.clone();
        bad[flip] ^= 0x80;
        assert!(matches!(decode_rgba8(&bad, limits), Err(CodecError::CrcMismatch { .. })), "flip={flip}");
    }
    // Flipping chunk type byte to non-ASCII triggers InvalidChunk.
    let mut bad_type = valid.clone();
    bad_type[12] ^= 0x80;
    assert_eq!(decode_rgba8(&bad_type, limits).unwrap_err(), CodecError::InvalidChunk);

    // Unknown critical chunk, invalid filter byte, non-contiguous IDAT, bad palette index.
    let mut crit = PNG_SIGNATURE.to_vec();
    crit.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    crit.extend_from_slice(&make_chunk(*b"AbCd", &[]));
    crit.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0; 5], 1)));
    crit.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&crit, limits).unwrap_err(), CodecError::UnsupportedCriticalChunk(*b"AbCd"));

    let mut bad_flt = PNG_SIGNATURE.to_vec();
    bad_flt.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    bad_flt.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[5, 0, 0, 0, 0], 1)));
    bad_flt.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&bad_flt, limits).unwrap_err(), CodecError::InvalidFilter(5));

    let z1 = compress_zlib(&[0; 5], 1);
    let mut gap = PNG_SIGNATURE.to_vec();
    gap.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    gap.extend_from_slice(&make_chunk(*b"IDAT", &z1[..2]));
    gap.extend_from_slice(&make_chunk(*b"tEXt", b"a\0b"));
    gap.extend_from_slice(&make_chunk(*b"IDAT", &z1[2..]));
    gap.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&gap, limits).unwrap_err(), CodecError::InvalidChunk);

    let mut oob_idx = PNG_SIGNATURE.to_vec();
    oob_idx.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 3, 0)));
    oob_idx.extend_from_slice(&make_chunk(*b"PLTE", &[1, 2, 3, 4, 5, 6]));
    oob_idx.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0, 5], 1)));
    oob_idx.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&oob_idx, limits).unwrap_err(), CodecError::InvalidPalette);

    // Bad metadata chunks, duplicate/misplaced PLTE/tRNS, trailing IDAT bytes.
    let z5 = compress_zlib(&[0; 5], 1);
    for (kind, payload, expected) in [
        (*b"sRGB", vec![4u8], CodecError::InvalidMetadata),
        (*b"cICP", vec![1, 13, 0, 2], CodecError::InvalidMetadata),
        (*b"pHYs", vec![0, 0, 0, 1, 0, 0, 0, 1, 2], CodecError::InvalidMetadata),
        (*b"gAMA", vec![0, 0, 1], CodecError::InvalidMetadata),
        (*b"cHRM", vec![0; 16], CodecError::InvalidMetadata),
        (*b"tRNS", vec![0, 0], CodecError::InvalidTransparency),
        (*b"iCCP", b"\0\0x".to_vec(), CodecError::InvalidMetadata),
    ] {
        let mut g = PNG_SIGNATURE.to_vec();
        g.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
        g.extend_from_slice(&make_chunk(kind, &payload));
        g.extend_from_slice(&make_chunk(*b"IDAT", &z5));
        g.extend_from_slice(&make_chunk(*b"IEND", &[]));
        assert_eq!(decode_rgba8(&g, limits).unwrap_err(), expected, "chunk {:?}", kind);
    }
    let mut plte_gray = PNG_SIGNATURE.to_vec();
    plte_gray.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 0, 0)));
    plte_gray.extend_from_slice(&make_chunk(*b"PLTE", &[1, 2, 3]));
    plte_gray.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0, 0], 1)));
    plte_gray.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&plte_gray, limits).unwrap_err(), CodecError::InvalidPalette);

    let mut trns_long = PNG_SIGNATURE.to_vec();
    trns_long.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 3, 0)));
    trns_long.extend_from_slice(&make_chunk(*b"PLTE", &[1, 2, 3]));
    trns_long.extend_from_slice(&make_chunk(*b"tRNS", &[255, 128]));
    trns_long.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0, 0], 1)));
    trns_long.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&trns_long, limits).unwrap_err(), CodecError::InvalidTransparency);

    let mut trail = PNG_SIGNATURE.to_vec();
    trail.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    let mut zt = z5.clone();
    zt.push(0xAA);
    trail.extend_from_slice(&make_chunk(*b"IDAT", &zt));
    trail.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&trail, limits).unwrap_err(), CodecError::TrailingData);

    // Encode validation errors.
    assert_eq!(encode_rgba8(0, 1, &[]), Err(CodecError::InvalidDimensions));
    assert!(matches!(encode_rgba8(2, 2, &[0; 15]), Err(CodecError::InvalidBufferLength { .. })));
    assert_eq!(
        encode_rgba8_with_options(1, 1, &[0; 4], &EncodeOptions { iccp: Some(("", &[1])), ..Default::default() }),
        Err(CodecError::InvalidEncodeOptions)
    );
    assert_eq!(
        encode_rgba8_with_options(1, 1, &[0; 4], &EncodeOptions { iccp: Some(("a\0b", &[1])), ..Default::default() }),
        Err(CodecError::InvalidEncodeOptions)
    );
    assert_eq!(
        encode_rgba8_with_options(1, 1, &[0; 4], &EncodeOptions { iccp: Some(("\u{0100}", &[1])), ..Default::default() }),
        Err(CodecError::InvalidEncodeOptions)
    );
    // P2 #5: cICP nonzero matrix_coefficients and strict PNG Latin-1 iCCP keyword rules.
    assert_eq!(
        encode_rgba8_with_options(1, 1, &[0; 4], &EncodeOptions {
            cicp: Some(Cicp { color_primaries: 1, transfer_characteristics: 13, matrix_coefficients: 1, video_full_range: true }),
            ..Default::default()
        }),
        Err(CodecError::InvalidEncodeOptions)
    );
    let kw79 = "a".repeat(79);
    let kw80 = "a".repeat(80);
    assert!(encode_rgba8_with_options(1, 1, &[0; 4], &EncodeOptions { iccp: Some((&kw79, &[1])), ..Default::default() }).is_ok());
    for bad_kw in [kw80.as_str(), " lead", "trail ", "two  spaces", "a\x1Fb", "a\x7Fb", "a\u{0085}b", "a\u{00A0}b"] {
        assert_eq!(
            encode_rgba8_with_options(1, 1, &[0; 4], &EncodeOptions { iccp: Some((bad_kw, &[1])), ..Default::default() }),
            Err(CodecError::InvalidEncodeOptions),
            "bad iCCP keyword {bad_kw:?}"
        );
    }
    // P2 #2: Trailing bytes and duplicate IEND rejected.
    let mut with_tail = valid.clone();
    with_tail.push(0x00);
    assert_eq!(decode_rgba8(&with_tail, limits).unwrap_err(), CodecError::TrailingData);
    let mut dup_iend = valid.clone();
    dup_iend.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&dup_iend, limits).unwrap_err(), CodecError::TrailingData);
    // P2 #3: fdAT before IDAT rejected.
    let mut fdat_early = PNG_SIGNATURE.to_vec();
    fdat_early.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    fdat_early.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
    fdat_early.extend_from_slice(&make_chunk(*b"fdAT", &[0, 0, 0, 0, 1]));
    fdat_early.extend_from_slice(&make_chunk(*b"IDAT", &z5));
    fdat_early.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert_eq!(decode_rgba8(&fdat_early, limits).unwrap_err(), CodecError::InvalidAnimation);
    assert_eq!(ApngDecoder::new(&fdat_early, limits).unwrap_err(), CodecError::InvalidAnimation);
    // P2 #1: PLTE and idat_spans strictly obey small max_bytes (no 1024-byte floor).
    let mut pal_png = PNG_SIGNATURE.to_vec();
    pal_png.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 3, 0)));
    pal_png.extend_from_slice(&make_chunk(*b"PLTE", &[1, 2, 3, 4, 5, 6]));
    pal_png.extend_from_slice(&make_chunk(*b"IDAT", &compress_zlib(&[0, 0], 1)));
    pal_png.extend_from_slice(&make_chunk(*b"IEND", &[]));
    assert!(matches!(
        decode_rgba8(&pal_png, DecodeLimits::new(16, 16, 256, 5)),
        Err(CodecError::MemoryLimitExceeded { needed: Some(6), max: 5 })
    ));
    let mut two_idat = PNG_SIGNATURE.to_vec();
    two_idat.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(1, 1, 8, 6, 0)));
    two_idat.extend_from_slice(&make_chunk(*b"IDAT", &z5[..2]));
    two_idat.extend_from_slice(&make_chunk(*b"IDAT", &z5[2..]));
    two_idat.extend_from_slice(&make_chunk(*b"IEND", &[]));
    // Multi-IDAT tracking uses a zero-allocation ChunkRun, so read_info succeeds even under tiny max_bytes.
    let one_span = core::mem::size_of::<(usize, usize)>();
    assert_eq!(read_info(&two_idat, DecodeLimits::new(16, 16, 256, one_span)).unwrap().width, 1);
}

#[test]
fn apng_ancillary_between_fdat_and_span_limit_regressions() {
    let limits = DecodeLimits::default();
    let f0 = prng_bytes(201, 2 * 2 * 4);
    let f1 = prng_bytes(202, 2 * 2 * 4);
    let fc0 = FrameControl { sequence_number: 0, width: 2, height: 2, x_offset: 0, y_offset: 0, delay_num: 1, delay_den: 10, dispose_op: DisposeOp::None, blend_op: BlendOp::Source };
    let z1 = zlib_rgba(2, 2, &f1);
    let mid = z1.len() / 2;
    let mut fd1 = 1u32.to_be_bytes().to_vec();
    fd1.extend_from_slice(&z1[..mid]);
    let mut fd2 = 2u32.to_be_bytes().to_vec();
    fd2.extend_from_slice(&z1[mid..]);
    let build = |mid_chunk: [u8; 4], mid_data: &[u8]| {
        let mut d = PNG_SIGNATURE.to_vec();
        d.extend_from_slice(&make_chunk(*b"IHDR", &ihdr_payload(2, 2, 8, 6, 0)));
        d.extend_from_slice(&make_chunk(*b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
        d.extend_from_slice(&make_chunk(*b"IDAT", &zlib_rgba(2, 2, &f0)));
        d.extend_from_slice(&make_chunk(*b"fcTL", &fctl_payload(fc0)));
        d.extend_from_slice(&make_chunk(*b"fdAT", &fd1));
        d.extend_from_slice(&make_chunk(*b"tEXt", b"k\0v"));
        d.extend_from_slice(&make_chunk(mid_chunk, mid_data));
        d.extend_from_slice(&make_chunk(*b"fdAT", &fd2));
        d.extend_from_slice(&make_chunk(*b"IEND", &[]));
        d
    };
    let good = build(*b"eXIf", b"II*\x00");
    let mut dec = ApngDecoder::new(&good, limits).unwrap();
    assert_eq!(dec.next_frame(AlphaMode::Straight).unwrap().unwrap().pixels, f1);
    assert_eq!(dec.info().exif.as_deref(), Some(b"II*\x00".as_slice()));
    assert!(dec.next_frame(AlphaMode::Straight).unwrap().is_none());
    let bad_crit = build(*b"AbCd", &[]);
    assert_eq!(ApngDecoder::new(&bad_crit, limits).unwrap().next_frame(AlphaMode::Straight).unwrap_err(), CodecError::UnsupportedCriticalChunk(*b"AbCd"));
    // Multi-fdAT tracking is zero-allocation; next_frame only checks the decoded filtered buffer size (2 * 9 = 18 > 16).
    assert!(matches!(
        ApngDecoder::new(&good, DecodeLimits::new(16, 16, 256, 16)).unwrap().next_frame(AlphaMode::Straight),
        Err(CodecError::MemoryLimitExceeded { needed: Some(18), max: 16 })
    ));
    assert_eq!(
        ApngDecoder::new(&good, DecodeLimits::new(16, 16, 256, 18)).unwrap().next_frame(AlphaMode::Straight).unwrap().unwrap().pixels,
        f1
    );
}
