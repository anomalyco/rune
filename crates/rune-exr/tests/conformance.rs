use rune_exr::f16::{F16_NAN, F16_ONE, F16_ZERO, f16_to_f32, f32_to_f16};
use rune_exr::{
    Box2i, Chromaticities, Compression, DecodeScratch, EXR_MAGIC, EncodeOptions, ExrError,
    ExrLimits, LineOrder, PIZ_TABLE_BYTES, PixelType, decode_display_f32, decode_info,
    decode_rgba_f16,
    decode_rgba_f16_with_scratch, decode_rgba_f32, decode_rgba_f32_with_scratch,
    encode_gray_f16_with_options, encode_gray_f32_with_options, encode_rgb_f16_with_options,
    encode_rgb_f32_with_options, encode_rgba_f16, encode_rgba_f16_with_options, encode_rgba_f32,
    encode_rgba_f32_with_options, is_exr,
};

fn lcg(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *seed
}

fn push_attr(out: &mut Vec<u8>, name: &str, kind: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(kind.as_bytes());
    out.push(0);
    out.extend_from_slice(&(value.len() as i32).to_le_bytes());
    out.extend_from_slice(value);
}

fn box2i_bytes(x_min: i32, y_min: i32, x_max: i32, y_max: i32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&x_min.to_le_bytes());
    b[4..8].copy_from_slice(&y_min.to_le_bytes());
    b[8..12].copy_from_slice(&x_max.to_le_bytes());
    b[12..16].copy_from_slice(&y_max.to_le_bytes());
    b
}

fn build_raw_exr(
    flags: u32,
    data_box: (i32, i32, i32, i32),
    display_box: (i32, i32, i32, i32),
    compression: u8,
    channels: &[(&str, i32)],
    extra_attrs: &[(&str, &str, &[u8])],
    chunks: &[(i32, Vec<u8>)],
) -> Vec<u8> {
    let mut out = EXR_MAGIC.to_vec();
    out.extend_from_slice(&flags.to_le_bytes());
    let mut chlist = Vec::new();
    for &(name, ptype) in channels {
        chlist.extend_from_slice(name.as_bytes());
        chlist.push(0);
        chlist.extend_from_slice(&ptype.to_le_bytes());
        chlist.extend_from_slice(&[0u8; 4]);
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.extend_from_slice(&1i32.to_le_bytes());
    }
    chlist.push(0);
    push_attr(&mut out, "channels", "chlist", &chlist);
    push_attr(&mut out, "compression", "compression", &[compression]);
    push_attr(&mut out, "dataWindow", "box2i", &box2i_bytes(data_box.0, data_box.1, data_box.2, data_box.3));
    push_attr(&mut out, "displayWindow", "box2i", &box2i_bytes(display_box.0, display_box.1, display_box.2, display_box.3));
    push_attr(&mut out, "lineOrder", "lineOrder", &[0]);
    push_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    push_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
    push_attr(&mut out, "screenWindowWidth", "float", &1.0f32.to_le_bytes());
    for &(name, kind, val) in extra_attrs {
        push_attr(&mut out, name, kind, val);
    }
    out.push(0);
    let table_pos = out.len();
    out.resize(table_pos + chunks.len() * 8, 0);
    for (i, (y, payload)) in chunks.iter().enumerate() {
        let off = out.len() as u64;
        out[table_pos + i * 8..table_pos + i * 8 + 8].copy_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        out.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        out.extend_from_slice(payload);
    }
    out
}

fn assert_f32_bits_eq(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            e.to_bits(),
            "sample {i} mismatch: got {a} ({:#010x}), expected {e} ({:#010x})",
            a.to_bits(),
            e.to_bits()
        );
    }
}

#[test]
fn f16_exhaustive_roundtrip_all_65536_patterns() {
    let mut prev_pos = -1.0f32;
    let mut nan_count = 0usize;
    for bits in 0u16..=u16::MAX {
        let exp = (bits >> 10) & 0x1F;
        let mant = bits & 0x03FF;
        let wide = f16_to_f32(bits);
        if exp == 31 && mant != 0 {
            nan_count += 1;
            assert!(wide.is_nan(), "0x{bits:04x} must widen to NaN");
            assert_eq!(wide.to_bits(), 0x7FC0_0000, "0x{bits:04x} must canonicalize to qNaN");
            assert_eq!(f32_to_f16(wide), F16_NAN);
        } else {
            assert_eq!(
                f32_to_f16(wide),
                bits,
                "round-trip failed for 0x{bits:04x} (wide = {wide})"
            );
            if bits <= 0x7BFF {
                assert!(wide > prev_pos, "non-monotonic positive f16 at 0x{bits:04x}");
                prev_pos = wide;
            }
        }
    }
    assert_eq!(nan_count, 2046);
}

#[test]
fn f16_special_values_and_round_to_nearest_even() {
    assert_eq!(f16_to_f32(F16_ZERO).to_bits(), 0x0000_0000);
    assert_eq!(f16_to_f32(0x8000).to_bits(), 0x8000_0000);
    assert_eq!(f16_to_f32(0x0001), 2.0f32.powi(-24));
    assert_eq!(f16_to_f32(0x03FF), 1023.0 * 2.0f32.powi(-24));
    assert_eq!(f16_to_f32(0x0400), 2.0f32.powi(-14));
    assert_eq!(f16_to_f32(0x3800), 0.5);
    assert_eq!(f16_to_f32(F16_ONE), 1.0);
    assert_eq!(f16_to_f32(0xBC00), -1.0);
    assert_eq!(f16_to_f32(0x7BFF), 65504.0);
    assert_eq!(f16_to_f32(0xFBFF), -65504.0);
    assert_eq!(f16_to_f32(0x7C00), f32::INFINITY);
    assert_eq!(f16_to_f32(0xFC00), f32::NEG_INFINITY);

    // Overflow tie-to-even at 65520.0 (midpoint between 65504.0 and 65536.0).
    assert_eq!(f32_to_f16(65520.0), 0x7C00);
    assert_eq!(f32_to_f16(-65520.0), 0xFC00);
    assert_eq!(f32_to_f16(f32::from_bits(65520.0f32.to_bits() - 1)), 0x7BFF);
    assert_eq!(f32_to_f16(1e30), 0x7C00);
    assert_eq!(f32_to_f16(-1e30), 0xFC00);

    // Subnormal ties-to-even and underflow sign preservation.
    let half_min_sub = 2.0f32.powi(-25);
    assert_eq!(f32_to_f16(half_min_sub), 0x0000);
    assert_eq!(f32_to_f16(-half_min_sub), 0x8000);
    assert_eq!(f32_to_f16(f32::from_bits(half_min_sub.to_bits() + 1)), 0x0001);
    assert_eq!(f32_to_f16(3.0 * half_min_sub), 0x0002);
    assert_eq!(f32_to_f16(5.0 * half_min_sub), 0x0002);
    assert_eq!(f32_to_f16(1023.5 * 2.0f32.powi(-24)), 0x0400);
    assert_eq!(f32_to_f16(f32::from_bits(1)), 0x0000);
    assert_eq!(f32_to_f16(f32::from_bits(0x8000_0001)), 0x8000);

    // Normal ties-to-even around 1.0 (ulp = 2^-10, half-ulp = 2^-11).
    assert_eq!(f32_to_f16(1.0 + 2.0f32.powi(-11)), 0x3C00);
    assert_eq!(f32_to_f16(1.0 + 3.0 * 2.0f32.powi(-11)), 0x3C02);

    // Signaling, negative, and payload NaNs canonicalize to F16_NAN.
    for bits in [0x7F80_0001u32, 0x7FC0_1234, 0xFF80_0001, 0xFFFF_FFFF] {
        assert_eq!(f32_to_f16(f32::from_bits(bits)), F16_NAN);
    }
    assert_eq!(f32_to_f16(f32::INFINITY), 0x7C00);
    assert_eq!(f32_to_f16(f32::NEG_INFINITY), 0xFC00);
}

#[test]
fn roundtrip_all_writable_compressions_and_odd_dimensions() {
    let compressions = [Compression::None, Compression::Rle, Compression::Zips, Compression::Zip];
    let dims = [(1u32, 1u32), (1, 17), (17, 1), (7, 19), (33, 17), (32, 32), (16, 48)];
    let mut seed = 0x1234_5678_9ABC_DEF0u64;
    let mut scratch = DecodeScratch::new();

    for &(w, h) in &dims {
        let count = (w * h * 4) as usize;
        // Mix compressible runs, smooth gradients, HDR > 1.0, negatives, subnormals, ±0, ±Inf, NaN.
        let mut f32_px = Vec::with_capacity(count);
        let mut f16_px = Vec::with_capacity(count);
        for i in 0..count {
            let v32 = match i % 13 {
                0 => 0.0f32,
                1 => -0.0f32,
                2 => 1.0,
                3 => 12.75,
                4 => -42.5,
                5 => 65504.0,
                6 => f32::from_bits(1),
                7 => f32::INFINITY,
                8 => f32::NEG_INFINITY,
                9 => f32::from_bits(0x7FC0_0000),
                10 => (i as f32) * 0.001,
                11 => 0.25,
                _ => ((lcg(&mut seed) & 0xFFFF) as f32) - 32768.0,
            };
            f32_px.push(v32);
            let v16 = match i % 9 {
                0 => F16_ZERO,
                1 => 0x8000,
                2 => 0x0001,
                3 => 0x03FF,
                4 => F16_ONE,
                5 => 0x7BFF,
                6 => 0xFBFF,
                7 => 0x7C00,
                _ => (lcg(&mut seed) & 0xFFFF) as u16,
            };
            f16_px.push(v16);
        }

        for &comp in &compressions {
            let bytes32 = encode_rgba_f32(w, h, &f32_px, comp).expect("encode f32");
            assert!(is_exr(&bytes32));
            let dec32 = decode_rgba_f32_with_scratch(&bytes32, ExrLimits::default(), &mut scratch)
                .expect("decode f32");
            assert_eq!((dec32.width, dec32.height), (w, h));
            assert_eq!(dec32.info.compression, comp);
            assert_f32_bits_eq(&dec32.pixels, &f32_px);

            let bytes16 = encode_rgba_f16(w, h, &f16_px, comp).expect("encode f16");
            let dec16 = decode_rgba_f16_with_scratch(&bytes16, ExrLimits::default(), &mut scratch)
                .expect("decode f16");
            assert_eq!((dec16.width, dec16.height), (w, h));
            assert_eq!(dec16.info.compression, comp);
            assert_eq!(dec16.pixels, f16_px);
        }
    }
}

#[test]
fn compression_shrinks_uniform_images_and_falls_back_on_incompressible() {
    let w = 64u32;
    let h = 32u32;
    // HALF (2-byte stride) splits cleanly into constant even/odd halves after reorder+predictor.
    let uniform16 = vec![0x3800u16; (w * h * 4) as usize];
    let raw16 = encode_rgba_f16(w, h, &uniform16, Compression::None).unwrap();
    let rle16 = encode_rgba_f16(w, h, &uniform16, Compression::Rle).unwrap();
    let zips16 = encode_rgba_f16(w, h, &uniform16, Compression::Zips).unwrap();
    let zip16 = encode_rgba_f16(w, h, &uniform16, Compression::Zip).unwrap();
    assert!(rle16.len() < raw16.len() / 10, "RLE did not shrink uniform HALF image");
    assert!(zips16.len() < raw16.len() / 10, "ZIPS did not shrink uniform HALF image");
    assert!(zip16.len() < raw16.len() / 20, "ZIP did not shrink uniform HALF image");

    // Non-zero FLOAT (4-byte stride: 0.5 = [00, 00, 00, 3F]) leaves alternating odd bytes after
    // 2-way reorder, so RLE shrinks ~2x while ZIPS/ZIP still shrink >10x.
    let uniform32 = vec![0.5f32; (w * h * 4) as usize];
    let raw32 = encode_rgba_f32(w, h, &uniform32, Compression::None).unwrap();
    let rle32 = encode_rgba_f32(w, h, &uniform32, Compression::Rle).unwrap();
    let zips32 = encode_rgba_f32(w, h, &uniform32, Compression::Zips).unwrap();
    let zip32 = encode_rgba_f32(w, h, &uniform32, Compression::Zip).unwrap();
    assert!(rle32.len() < raw32.len() * 3 / 5, "RLE did not shrink uniform FLOAT image");
    assert!(zips32.len() < raw32.len() / 10, "ZIPS did not shrink uniform FLOAT image");
    assert!(zip32.len() < raw32.len() / 20, "ZIP did not shrink uniform FLOAT image");

    // Incompressible noise must never exceed raw chunk size and must still round-trip exactly.
    let mut seed = 0xDEAD_BEEF_CAFE_BABEu64;
    let noise: Vec<u16> = (0..(w * h * 4)).map(|_| (lcg(&mut seed) >> 48) as u16).collect();
    for comp in [Compression::Rle, Compression::Zips, Compression::Zip] {
        let enc = encode_rgba_f16(w, h, &noise, comp).unwrap();
        let dec = decode_rgba_f16(&enc, ExrLimits::default()).unwrap();
        assert_eq!(dec.pixels, noise);
    }
}

#[test]
fn rgb_and_grayscale_channels_default_alpha_and_cross_format_convert() {
    let opts = EncodeOptions { compression: Compression::Zip, ..EncodeOptions::default() };
    let rgb = vec![0.25f32, 0.5, 2.0, -1.0, 0.0, 4.0];
    let rgb_bytes = encode_rgb_f32_with_options(2, 1, &rgb, &opts).unwrap();
    let info = decode_info(&rgb_bytes, ExrLimits::default()).unwrap();
    assert!(info.has_rgb());
    assert!(!info.has_alpha());
    let dec = decode_rgba_f32(&rgb_bytes, ExrLimits::default()).unwrap();
    assert_f32_bits_eq(&dec.pixels, &[0.25, 0.5, 2.0, 1.0, -1.0, 0.0, 4.0, 1.0]);

    let dec16 = decode_rgba_f16(&rgb_bytes, ExrLimits::default()).unwrap();
    assert_eq!(
        dec16.pixels,
        vec![
            f32_to_f16(0.25),
            f32_to_f16(0.5),
            f32_to_f16(2.0),
            F16_ONE,
            f32_to_f16(-1.0),
            F16_ZERO,
            f32_to_f16(4.0),
            F16_ONE,
        ]
    );

    let rgb16 = vec![0x3400u16, 0x3800, 0x3C00];
    let rgb16_bytes = encode_rgb_f16_with_options(1, 1, &rgb16, &opts).unwrap();
    let dec_f32 = decode_rgba_f32(&rgb16_bytes, ExrLimits::default()).unwrap();
    assert_eq!(dec_f32.pixels, vec![0.25, 0.5, 1.0, 1.0]);

    // Grayscale Y expands to R=G=B=Y, A=1.0.
    let gray = vec![0.0f32, 0.75, 3.5, -0.25];
    let gray_bytes = encode_gray_f32_with_options(2, 2, &gray, &opts).unwrap();
    let ginfo = decode_info(&gray_bytes, ExrLimits::default()).unwrap();
    assert!(ginfo.has_y());
    assert!(!ginfo.has_rgb());
    let gdec = decode_rgba_f32(&gray_bytes, ExrLimits::default()).unwrap();
    assert_eq!(
        gdec.pixels,
        vec![
            0.0, 0.0, 0.0, 1.0, 0.75, 0.75, 0.75, 1.0, 3.5, 3.5, 3.5, 1.0, -0.25, -0.25, -0.25, 1.0,
        ]
    );

    let gray16 = vec![0x3800u16, 0x3C00];
    let gray16_bytes = encode_gray_f16_with_options(2, 1, &gray16, &opts).unwrap();
    let gdec16 = decode_rgba_f16(&gray16_bytes, ExrLimits::default()).unwrap();
    assert_eq!(gdec16.pixels, vec![0x3800, 0x3800, 0x3800, F16_ONE, 0x3C00, 0x3C00, 0x3C00, F16_ONE]);
}

#[test]
fn metadata_nonzero_data_window_and_display_window_compositing() {
    let custom_chr = Chromaticities {
        red_x: 0.68,
        red_y: 0.32,
        green_x: 0.265,
        green_y: 0.69,
        blue_x: 0.15,
        blue_y: 0.06,
        white_x: 0.3127,
        white_y: 0.3290,
    };
    let opts = EncodeOptions {
        compression: Compression::Zip,
        zlib_level: 4,
        line_order: LineOrder::IncreasingY,
        data_window_origin: [-1, 1],
        display_window: Some(Box2i::new(0, 0, 2, 2)), // 3x3 display frame
        pixel_aspect_ratio: 1.5,
        screen_window_center: [0.125, -0.25],
        screen_window_width: 2.0,
        chromaticities: Some(custom_chr),
        adopted_neutral: Some([0.33, 0.34]),
        white_luminance: Some(203.0),
    };
    // 2x2 dataWindow covering x in [-1, 0], y in [1, 2].
    // Only x=0 (col 1 of data) lands inside displayWindow x in [0, 2], at (0, 1) and (0, 2).
    let pixels = vec![
        1.0f32, 0.0, 0.0, 1.0, // (-1, 1) clipped
        2.0, 3.0, 4.0, 0.5, // (0, 1) -> disp (0, 1)
        5.0, 0.0, 0.0, 1.0, // (-1, 2) clipped
        6.0, 7.0, 8.0, 0.25, // (0, 2) -> disp (0, 2)
    ];
    let bytes = encode_rgba_f32_with_options(2, 2, &pixels, &opts).unwrap();
    let info = decode_info(&bytes, ExrLimits::default()).unwrap();
    assert_eq!(info.data_window, Box2i::new(-1, 1, 0, 2));
    assert_eq!(info.display_window, Box2i::new(0, 0, 2, 2));
    assert_eq!(info.pixel_aspect_ratio, 1.5);
    assert_eq!(info.screen_window_center, [0.125, -0.25]);
    assert_eq!(info.screen_window_width, 2.0);
    assert_eq!(info.chromaticities, Some(custom_chr));
    assert_eq!(info.adopted_neutral, Some([0.33, 0.34]));
    assert_eq!(info.white_luminance, Some(203.0));

    let raw = decode_rgba_f32(&bytes, ExrLimits::default()).unwrap();
    assert_eq!((raw.width, raw.height), (2, 2));
    assert_eq!(raw.pixels, pixels);

    let px16: Vec<u16> = pixels.iter().copied().map(f32_to_f16).collect();
    let bytes16 = encode_rgba_f16_with_options(2, 2, &px16, &opts).unwrap();
    let raw16 = decode_rgba_f16(&bytes16, ExrLimits::default()).unwrap();
    assert_eq!(raw16.pixels, px16);

    let disp = decode_display_f32(&bytes, ExrLimits::default()).unwrap();
    assert_eq!((disp.width, disp.height, disp.has_alpha), (3, 3, true));
    let mut expected = vec![0.0f32; 3 * 3 * 4];
    expected[(3) * 4..(3) * 4 + 4].copy_from_slice(&[2.0, 3.0, 4.0, 0.5]);
    expected[(6) * 4..(6) * 4 + 4].copy_from_slice(&[6.0, 7.0, 8.0, 0.25]);
    assert_eq!(disp.pixels, expected);

    // Extreme origin near i32::MIN and i32::MAX without overflow.
    for origin in [[i32::MIN, i32::MIN], [i32::MAX - 1, i32::MAX - 1]] {
        let o = EncodeOptions {
            compression: Compression::Rle,
            data_window_origin: origin,
            ..EncodeOptions::default()
        };
        let b = encode_rgba_f32_with_options(2, 2, &pixels, &o).unwrap();
        let d = decode_rgba_f32(&b, ExrLimits::default()).unwrap();
        assert_eq!(d.info.data_window.x_min, origin[0]);
        assert_eq!(d.info.data_window.y_min, origin[1]);
        assert_eq!(d.pixels, pixels);
    }

    // Disjoint displayWindow produces all zeros without error.
    let disjoint_opts = EncodeOptions {
        data_window_origin: [100, 100],
        display_window: Some(Box2i::new(0, 0, 1, 1)),
        ..EncodeOptions::default()
    };
    let db = encode_rgb_f32_with_options(2, 2, &[1.0; 12], &disjoint_opts).unwrap();
    let dd = decode_display_f32(&db, ExrLimits::default()).unwrap();
    assert_eq!((dd.width, dd.height, dd.has_alpha), (2, 2, false));
    assert_eq!(dd.pixels, vec![0.0; 12]);
}

#[test]
fn decreasing_y_line_order_writes_reverse_physical_chunks_and_decodes_identically() {
    let w = 11u32;
    let h = 19u32; // spans 2 ZIP chunks (16 + 3) and 19 single-line chunks
    let pixels: Vec<f32> = (0..(w * h * 4)).map(|i| (i as f32) * 0.125 - 50.0).collect();

    for comp in [Compression::None, Compression::Rle, Compression::Zips, Compression::Zip] {
        let opts = EncodeOptions {
            compression: comp,
            line_order: LineOrder::DecreasingY,
            data_window_origin: [-3, -5],
            ..EncodeOptions::default()
        };
        let bytes = encode_rgba_f32_with_options(w, h, &pixels, &opts).unwrap();
        let dec = decode_rgba_f32(&bytes, ExrLimits::default()).unwrap();
        assert_eq!(dec.info.line_order, LineOrder::DecreasingY);
        assert_f32_bits_eq(&dec.pixels, &pixels);

        // Verify offset table entries strictly decrease in physical file offset.
        let mut pos = 8usize;
        while bytes[pos] != 0 {
            while bytes[pos] != 0 { pos += 1; }
            pos += 1;
            while bytes[pos] != 0 { pos += 1; }
            pos += 1;
            let sz = i32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4 + sz;
        }
        let table_pos = pos + 1;
        let num_chunks = (h as usize).div_ceil(comp.scanlines_per_block());
        let offsets: Vec<u64> = (0..num_chunks)
            .map(|i| u64::from_le_bytes(bytes[table_pos + i * 8..table_pos + i * 8 + 8].try_into().unwrap()))
            .collect();
        for pair in offsets.windows(2) {
            assert!(pair[0] > pair[1], "DECREASING_Y offsets must decrease for {comp:?}");
        }
    }
}

#[test]
fn mixed_pixel_types_uint_unknown_attrs_long_names_and_rle_128_tokens() {
    // Channels (sorted): A (HALF), B (UINT), G (HALF), R (FLOAT), Z (FLOAT, ignored).
    let mut row = Vec::new();
    // A: 0.5, 1.0
    row.extend_from_slice(&0x3800u16.to_le_bytes());
    row.extend_from_slice(&0x3C00u16.to_le_bytes());
    // B (UINT): 7, 42
    row.extend_from_slice(&7u32.to_le_bytes());
    row.extend_from_slice(&42u32.to_le_bytes());
    // G (HALF): 2.0, -0.5
    row.extend_from_slice(&0x4000u16.to_le_bytes());
    row.extend_from_slice(&0xB800u16.to_le_bytes());
    // R (FLOAT): 3.25, -1.5
    row.extend_from_slice(&3.25f32.to_le_bytes());
    row.extend_from_slice(&(-1.5f32).to_le_bytes());
    // Z (FLOAT): ignored
    row.extend_from_slice(&999.0f32.to_le_bytes());
    row.extend_from_slice(&888.0f32.to_le_bytes());

    let long_attr_name = "custom_attribute_".to_owned() + &"x".repeat(80);
    let long_chan_name = "zz_extra_".to_owned() + &"c".repeat(60);
    row.extend_from_slice(&0u32.to_le_bytes()); // long_chan pixel 0
    row.extend_from_slice(&0u32.to_le_bytes()); // long_chan pixel 1

    let bytes = build_raw_exr(
        2 | 0x0400, // v2 + long names
        (0, 0, 1, 0),
        (0, 0, 1, 0),
        0,
        &[
            ("A", PixelType::Half as i32),
            ("B", PixelType::Uint as i32),
            ("G", PixelType::Half as i32),
            ("R", PixelType::Float as i32),
            ("Z", PixelType::Float as i32),
            (&long_chan_name, PixelType::Uint as i32),
        ],
        &[(long_attr_name.as_str(), "string", b"hello world")],
        &[(0, row)],
    );
    let dec = decode_rgba_f32(&bytes, ExrLimits::default()).unwrap();
    assert!(dec.info.has_long_names);
    assert_eq!(dec.pixels, vec![3.25, 2.0, 7.0, 0.5, -1.5, -0.5, 42.0, 1.0]);

    // Grayscale Y + A and partial RGB (only B).
    let mut ya_row = Vec::new();
    ya_row.extend_from_slice(&0x3800u16.to_le_bytes()); // A = 0.5
    ya_row.extend_from_slice(&0x3C00u16.to_le_bytes()); // Y = 1.0
    let ya = build_raw_exr(2, (0, 0, 0, 0), (0, 0, 0, 0), 0, &[("A", 1), ("Y", 1)], &[], &[(0, ya_row)]);
    assert_eq!(decode_rgba_f32(&ya, ExrLimits::default()).unwrap().pixels, vec![1.0, 1.0, 1.0, 0.5]);

    let b_only = build_raw_exr(
        2,
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        0,
        &[("B", 1)],
        &[],
        &[(0, 0x4000u16.to_le_bytes().to_vec())],
    );
    assert_eq!(decode_rgba_f32(&b_only, ExrLimits::default()).unwrap().pixels, vec![0.0, 0.0, 2.0, 1.0]);

    // Hand-crafted RLE chunk using -128 (0x80 = 128 literals) and +127 (0x7F = 128 repeats).
    // 128 Y-channel HALF pixels = 256 raw bytes (all 0x00 -> after reorder+predictor: [0, 128, 128, ...]).
    // Use 128 literal bytes [0, 128, 128, ..., 128] (129 wire bytes) + repeat 128 of 128 (2 wire bytes) = 131 < 256!
    let mut rle_payload = Vec::new();
    rle_payload.push(0x80u8); // -128 => 128 literals
    rle_payload.push(0x00);
    rle_payload.extend(std::iter::repeat_n(128u8, 127));
    rle_payload.push(0x7Fu8); // +127 => 128 repeats
    rle_payload.push(128u8);
    let rle_exr = build_raw_exr(2, (0, 0, 127, 0), (0, 0, 127, 0), 1, &[("Y", 1)], &[], &[(0, rle_payload)]);
    let rle_dec = decode_rgba_f16(&rle_exr, ExrLimits::default()).unwrap();
    for px in rle_dec.pixels.chunks_exact(4) {
        assert_eq!(px, &[0, 0, 0, F16_ONE]);
    }
}

// --- Minimal OpenEXR PIZ encoder helper for self-contained PIZ decode verification ---

fn wenc14(a: u16, b: u16) -> (u16, u16) {
    let as_ = a as i16 as i32;
    let bs = b as i16 as i32;
    let ms = (as_ + bs) >> 1;
    let ds = as_ - bs;
    (ms as u16, ds as u16)
}

fn wenc16(a: u16, b: u16) -> (u16, u16) {
    let ao = (i32::from(a) + 0x8000) & 0xFFFF;
    let mut m = (ao + i32::from(b)) >> 1;
    let mut d = ao - i32::from(b);
    if d < 0 {
        m = (m + 0x8000) & 0xFFFF;
    }
    d &= 0xFFFF;
    (m as u16, d as u16)
}

fn wav2_encode(buf: &mut [u16], base: usize, nx: usize, ox: usize, ny: usize, oy: usize, mx: u16) {
    let wenc = if mx < (1 << 14) { wenc14 } else { wenc16 };
    let n = nx.min(ny);
    let mut p = 1usize;
    let mut p2 = 2usize;
    while p2 <= n {
        let mut py = 0usize;
        while py + p2 <= ny {
            let mut px = 0usize;
            while px + p2 <= nx {
                let i00 = base + py * oy + px * ox;
                let i10 = i00 + p * ox;
                let i01 = i00 + p * oy;
                let i11 = i01 + p * ox;
                let (t00, t10) = wenc(buf[i00], buf[i10]);
                let (t01, t11) = wenc(buf[i01], buf[i11]);
                let (r00, r01) = wenc(t00, t01);
                let (r10, r11) = wenc(t10, t11);
                buf[i00] = r00;
                buf[i10] = r10;
                buf[i01] = r01;
                buf[i11] = r11;
                px += p2;
            }
            if (nx & p) != 0 {
                let i00 = base + py * oy + px * ox;
                let i01 = i00 + p * oy;
                (buf[i00], buf[i01]) = wenc(buf[i00], buf[i01]);
            }
            py += p2;
        }
        if (ny & p) != 0 {
            let mut px = 0usize;
            while px + p2 <= nx {
                let i00 = base + py * oy + px * ox;
                let i10 = i00 + p * ox;
                (buf[i00], buf[i10]) = wenc(buf[i00], buf[i10]);
                px += p2;
            }
        }
        p = p2;
        p2 <<= 1;
    }
}

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { out: Vec::new(), buf: 0, bits: 0 }
    }
    fn write(&mut self, val: u64, n: u32) {
        self.buf = (self.buf << n) | (val & ((1u64 << n) - 1));
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            self.out.push((self.buf >> self.bits) as u8);
        }
    }
    fn finish(mut self) -> (Vec<u8>, usize) {
        let total_bits = self.out.len() * 8 + self.bits as usize;
        if self.bits > 0 {
            self.out.push((self.buf << (8 - self.bits)) as u8);
        }
        (self.out, total_bits)
    }
}

/// Encodes a single-channel HALF or FLOAT block into a valid PIZ chunk payload using fixed-length
/// power-of-two Huffman codes (complete Kraft-1 tree) plus RLE for runs of `>= 4`.
fn encode_piz_chunk_single_channel(width: usize, height: usize, stride: usize, raw_u16: &[u16]) -> Vec<u8> {
    let mut bitmap = vec![0u8; 8192];
    for &v in raw_u16 {
        bitmap[(v >> 3) as usize] |= 1u8 << (v & 7);
    }
    bitmap[0] &= !1;
    let mut min_nz = 8192u16;
    let mut max_nz = 0u16;
    for (i, &b) in bitmap.iter().enumerate() {
        if b != 0 {
            if min_nz == 8192 {
                min_nz = i as u16;
            }
            max_nz = i as u16;
        }
    }
    let mut fwd = vec![0u16; 65536];
    let mut k = 0u16;
    for i in 0..65536usize {
        if i == 0 || (bitmap[i >> 3] & (1u8 << (i & 7))) != 0 {
            fwd[i] = k;
            k += 1;
        }
    }
    let max_val = k - 1;
    let mut mapped: Vec<u16> = raw_u16.iter().map(|&v| fwd[v as usize]).collect();
    for lane in 0..stride {
        wav2_encode(&mut mapped, lane, width, stride, height, width * stride, max_val);
    }

    // Collect distinct symbols in `mapped` and assign a complete binary code with RLC at `i_m`.
    let mut present = vec![false; 65537];
    let mut max_sym = 0usize;
    let mut min_sym = 65536usize;
    for &s in &mapped {
        let su = s as usize;
        present[su] = true;
        min_sym = min_sym.min(su);
        max_sym = max_sym.max(su);
    }
    let rlc = max_sym + 1;
    present[rlc] = true;
    let mut syms: Vec<usize> = (min_sym..=rlc).filter(|&s| present[s]).collect();
    // Build a complete tree over `syms` (standard balanced lengths: floor(log2 N) and ceil).
    let n = syms.len();
    let base_len = usize::BITS - n.leading_zeros() - 1;
    let extra = n - (1 << base_len);
    let mut lens = vec![0u32; 65537];
    // Assign `2 * extra` symbols length `base_len + 1`, remaining `(1 << base_len) - extra` length `base_len`.
    for (idx, &s) in syms.iter().enumerate() {
        lens[s] = if idx < 2 * extra { base_len + 1 } else { base_len };
    }
    syms.sort_unstable();

    // Canonical code assignment (matching ImfHuf).
    let mut counts = [0u64; 59];
    for &s in &syms {
        counts[lens[s] as usize] += 1;
    }
    let mut c = 0u64;
    for i in (1..=58).rev() {
        let nc = (c + counts[i]) >> 1;
        counts[i] = c;
        c = nc;
    }
    assert_eq!(c, 1);
    let mut codes = vec![0u64; 65537];
    for &s in &syms {
        let l = lens[s] as usize;
        codes[s] = counts[l];
        counts[l] += 1;
    }

    // Pack enc table with zero-run escapes.
    let mut tw = BitWriter::new();
    let mut s = min_sym;
    while s <= rlc {
        if lens[s] == 0 {
            let mut run = 1usize;
            while s + run <= rlc && lens[s + run] == 0 && run < 261 {
                run += 1;
            }
            if run >= 6 {
                tw.write(63, 6);
                tw.write((run - 6) as u64, 8);
            } else if run >= 2 {
                tw.write((59 + run - 2) as u64, 6);
            } else {
                tw.write(0, 6);
            }
            s += run;
        } else {
            tw.write(u64::from(lens[s]), 6);
            s += 1;
        }
    }
    let (table_bytes, _) = tw.finish();

    // Encode payload with RLE runs.
    let mut pw = BitWriter::new();
    let mut i = 0usize;
    while i < mapped.len() {
        let cur = mapped[i] as usize;
        let mut run = 1usize;
        while i + run < mapped.len() && mapped[i + run] as usize == cur && run < 256 {
            run += 1;
        }
        pw.write(codes[cur], lens[cur]);
        if run >= 2 {
            pw.write(codes[rlc], lens[rlc]);
            pw.write((run - 1) as u64, 8);
        }
        i += run;
    }
    let (payload_bytes, n_bits) = pw.finish();

    let mut huf = Vec::new();
    huf.extend_from_slice(&(min_sym as u32).to_le_bytes());
    huf.extend_from_slice(&(rlc as u32).to_le_bytes());
    huf.extend_from_slice(&(table_bytes.len() as u32).to_le_bytes());
    huf.extend_from_slice(&(n_bits as u32).to_le_bytes());
    huf.extend_from_slice(&0u32.to_le_bytes());
    huf.extend_from_slice(&table_bytes);
    huf.extend_from_slice(&payload_bytes);

    let mut chunk = Vec::new();
    chunk.extend_from_slice(&min_nz.to_le_bytes());
    chunk.extend_from_slice(&max_nz.to_le_bytes());
    if min_nz <= max_nz {
        chunk.extend_from_slice(&bitmap[min_nz as usize..=max_nz as usize]);
    }
    chunk.extend_from_slice(&(huf.len() as u32).to_le_bytes());
    chunk.extend_from_slice(&huf);
    chunk
}

#[test]
fn piz_decode_uncompressed_fallback_zero_block_wdec14_and_float() {
    // 1. Uncompressed fallback when packed.len() == raw_len.
    let raw_fb = [0x3C00u16, 0x3800, 0x0000, 0x4000];
    let fb_bytes: Vec<u8> = raw_fb.iter().flat_map(|v| v.to_le_bytes()).collect();
    let fb_exr = build_raw_exr(2, (0, 0, 1, 1), (0, 0, 1, 1), 4, &[("Y", 1)], &[], &[(0, fb_bytes)]);
    let fb_dec = decode_rgba_f16(&fb_exr, ExrLimits::default()).unwrap();
    assert_eq!(fb_dec.pixels[0], 0x3C00);
    assert_eq!(fb_dec.pixels[4], 0x3800);
    assert_eq!(fb_dec.pixels[8], 0x0000);
    assert_eq!(fb_dec.pixels[12], 0x4000);

    // 2. All-zero 33x35 HALF Y image (2 PIZ blocks: 32 + 3 rows, empty bitmap slice min_nz > max_nz).
    let z0 = vec![0u16; 33 * 32];
    let z1 = vec![0u16; 33 * 3];
    let cz0 = encode_piz_chunk_single_channel(33, 32, 1, &z0);
    let cz1 = encode_piz_chunk_single_channel(33, 3, 1, &z1);
    assert!(cz0.len() < z0.len() * 2);
    let z_exr = build_raw_exr(2, (0, 0, 32, 34), (0, 0, 32, 34), 4, &[("Y", 1)], &[], &[(0, cz0), (32, cz1)]);
    let z_dec = decode_rgba_f16(&z_exr, ExrLimits::default()).unwrap();
    assert_eq!((z_dec.width, z_dec.height), (33, 35));
    assert!(z_dec.pixels.chunks_exact(4).all(|p| p == [0, 0, 0, F16_ONE]));

    // 3. Patterned 95x31 HALF Y image exercising wdec14, zero-runs, and odd Haar edges.
    let palette = [0x0000u16, 0x3400, 0x3800, 0x3C00, 0x4000, 0x4200, 0x4400, 0x4600];
    let (pw, ph) = (95usize, 31usize);
    let mut pat = Vec::with_capacity(pw * ph);
    for y in 0..ph {
        for x in 0..pw {
            pat.push(palette[(x * 3 + y * 5) % palette.len()]);
        }
    }
    let cpat = encode_piz_chunk_single_channel(pw, ph, 1, &pat);
    assert!(cpat.len() < pat.len() * 2, "PIZ HALF did not shrink: {} vs {}", cpat.len(), pat.len() * 2);
    let pat_exr = build_raw_exr(2, (0, 0, (pw - 1) as i32, (ph - 1) as i32), (0, 0, (pw - 1) as i32, (ph - 1) as i32), 4, &[("Y", 1)], &[], &[(0, cpat)]);
    let pat_dec = decode_rgba_f16(&pat_exr, ExrLimits::default()).unwrap();
    for (i, &expected) in pat.iter().enumerate() {
        assert_eq!(pat_dec.pixels[i * 4], expected, "PIZ HALF mismatch at pixel {i}");
        assert_eq!(pat_dec.pixels[i * 4 + 3], F16_ONE);
    }

    // 4. FLOAT Y image (stride = 2 u16 lanes) exercising 2-lane wav2Decode.
    let fvals = [0.0f32, 0.5, 1.0, 2.0, 4.0];
    let (fw, fh) = (65usize, 29usize);
    let mut f_img = Vec::with_capacity(fw * fh);
    let mut f_u16 = Vec::with_capacity(fw * fh * 2);
    for y in 0..fh {
        for x in 0..fw {
            let v = fvals[(x + y * 2) % fvals.len()];
            f_img.push(v);
            let b = v.to_bits();
            f_u16.push(b as u16);
            f_u16.push((b >> 16) as u16);
        }
    }
    let cf = encode_piz_chunk_single_channel(fw, fh, 2, &f_u16);
    assert!(cf.len() < f_u16.len() * 2, "PIZ FLOAT did not shrink: {} vs {}", cf.len(), f_u16.len() * 2);
    let f_exr = build_raw_exr(2, (0, 0, (fw - 1) as i32, (fh - 1) as i32), (0, 0, (fw - 1) as i32, (fh - 1) as i32), 4, &[("Y", 2)], &[], &[(0, cf)]);
    let f_dec = decode_rgba_f32(&f_exr, ExrLimits::default()).unwrap();
    for (i, &expected) in f_img.iter().enumerate() {
        assert_eq!(f_dec.pixels[i * 4].to_bits(), expected.to_bits(), "PIZ FLOAT mismatch at {i}");
    }

    // 5. wdec16 + long Huffman codes (len > 14): >17,000 distinct values repeated in blocks.
    let (w16, h16) = (512 * 16usize, 32usize); // 262,144 pixels = 512 KiB raw
    let mut big = Vec::with_capacity(w16 * h16);
    for y in 0..h16 {
        for x in 0..w16 {
            let v = if y < 28 {
                ((y / 4) * 2048 + (x / 4)) as u16 // 7 * 2048 = 14,336 distinct values
            } else if y < 30 {
                (14_336 + (x / 4)) as u16 // +2,048 => 16,384
            } else {
                (16_384 + (x / 12)) as u16 // +683 => 17,067 (> 1 << 14)
            };
            big.push(v);
        }
    }
    let cbig = encode_piz_chunk_single_channel(w16, h16, 1, &big);
    assert!(cbig.len() < big.len() * 2, "wdec16 PIZ chunk did not shrink: {} vs {}", cbig.len(), big.len() * 2);
    let big_exr = build_raw_exr(2, (0, 0, (w16 - 1) as i32, (h16 - 1) as i32), (0, 0, (w16 - 1) as i32, (h16 - 1) as i32), 4, &[("Y", 1)], &[], &[(0, cbig)]);
    let big_dec = decode_rgba_f16(&big_exr, ExrLimits::default()).unwrap();
    for (i, &expected) in big.iter().enumerate() {
        assert_eq!(big_dec.pixels[i * 4], expected, "PIZ wdec16 mismatch at {i}");
    }
}

#[test]
fn piz_skewed_huffman_long_codes_and_budget_atomic_scratch_reuse() {
    assert_eq!(PIZ_TABLE_BYTES, 860_168);

    // Build a skewed Kraft-1 canonical table over 18 symbols (0..=16 + rlc=17) with code lengths
    // [1, 2, 3, ..., 16, 17, 17]. Symbols 14..=17 have lengths 15, 16, 17, 17 (> 14) and all share
    // the 0x0000 14-bit prefix bucket.
    let lens: [u32; 18] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 17];
    let mut counts = [0u64; 59];
    for &l in &lens {
        counts[l as usize] += 1;
    }
    let mut c = 0u64;
    for i in (1..=58).rev() {
        let nc = (c + counts[i]) >> 1;
        counts[i] = c;
        c = nc;
    }
    assert_eq!(c, 1);
    let mut codes = [0u64; 18];
    for (s, &l) in lens.iter().enumerate() {
        codes[s] = counts[l as usize];
        counts[l as usize] += 1;
    }

    let mut tw = BitWriter::new();
    for &l in &lens {
        tw.write(u64::from(l), 6);
    }
    let (table_bytes, _) = tw.finish();

    // 1024x1 HALF Y row (ny = 1 so wav2_decode is a no-op): symbols 0..=16, then 1006 copies of 0
    // encoded via the 17-bit rlc symbol 17, ending on 17-bit symbol 16 right at stream end.
    let mut pw = BitWriter::new();
    for s in 0..17usize {
        pw.write(codes[s], lens[s]);
    }
    pw.write(codes[0], lens[0]); // 1 of 1006
    let mut rem = 1005usize;
    while rem > 0 {
        let rep = rem.min(255);
        pw.write(codes[17], lens[17]); // 17-bit RLC code
        pw.write(rep as u64, 8);
        rem -= rep;
    }
    pw.write(codes[16], lens[16]); // 17-bit symbol at exact EOF
    let (payload_bytes, n_bits) = pw.finish();

    let mut huf = Vec::new();
    huf.extend_from_slice(&0u32.to_le_bytes()); // im = 0
    huf.extend_from_slice(&17u32.to_le_bytes()); // i_m = rlc = 17
    huf.extend_from_slice(&(table_bytes.len() as u32).to_le_bytes());
    huf.extend_from_slice(&(n_bits as u32).to_le_bytes());
    huf.extend_from_slice(&0u32.to_le_bytes());
    huf.extend_from_slice(&table_bytes);
    huf.extend_from_slice(&payload_bytes);

    // Bitmap containing 0..=16 (bit 0 implicit): byte 0 = 0xFE, byte 1 = 0xFF, byte 2 = 0x01.
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&0u16.to_le_bytes());
    chunk.extend_from_slice(&2u16.to_le_bytes());
    chunk.extend_from_slice(&[0xFE, 0xFF, 0x01]);
    chunk.extend_from_slice(&(huf.len() as u32).to_le_bytes());
    chunk.extend_from_slice(&huf);
    let raw_len = 1024 * 2;
    assert!(chunk.len() < raw_len);

    let exr = build_raw_exr(2, (0, 0, 1023, 0), (0, 0, 1023, 0), 4, &[("Y", 1)], &[], &[(0, chunk)]);

    // P1.1 + P1.3: tight max_bytes fails before allocating PIZ tables or long_syms, and the same
    // DecodeScratch remains clean and succeeds once max_bytes is raised.
    let mut scratch = DecodeScratch::new();
    let tiny = ExrLimits { max_bytes: 4096, ..ExrLimits::default() };
    assert!(matches!(
        decode_rgba_f16_with_scratch(&exr, tiny, &mut scratch),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));
    let no_long_room = ExrLimits { max_bytes: PIZ_TABLE_BYTES + raw_len, ..ExrLimits::default() };
    assert!(matches!(
        decode_rgba_f16_with_scratch(&exr, no_long_room, &mut scratch),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));

    let exact_ok = ExrLimits { max_bytes: PIZ_TABLE_BYTES + raw_len + 64, ..ExrLimits::default() };
    let dec = decode_rgba_f16_with_scratch(&exr, exact_ok, &mut scratch).unwrap();
    for s in 0..17usize {
        assert_eq!(dec.pixels[s * 4], s as u16, "mismatch at symbol {s}");
    }
    for i in 17..1023usize {
        assert_eq!(dec.pixels[i * 4], 0, "mismatch in zero run at {i}");
    }
    assert_eq!(dec.pixels[1023 * 4], 16, "mismatch at trailing 17-bit symbol");

    // Warm scratch must still enforce a tighter max_bytes on subsequent calls.
    assert!(matches!(
        decode_rgba_f16_with_scratch(&exr, no_long_room, &mut scratch),
        Err(ExrError::MemoryLimitExceeded { .. })
    ));
}

#[test]
fn error_display_and_io_conversion() {
    let errs = [
        ExrError::UnexpectedEof,
        ExrError::InvalidSignature,
        ExrError::UnsupportedVersion(1),
        ExrError::UnsupportedFlags(0x2002),
        ExrError::UnsupportedTiled,
        ExrError::UnsupportedDeep,
        ExrError::UnsupportedMultipart,
        ExrError::UnsupportedCompression(8),
        ExrError::UnsupportedSubsampling,
        ExrError::InvalidHeader,
        ExrError::InvalidDimensions,
        ExrError::MissingChannels,
        ExrError::InvalidData,
        ExrError::TrailingData,
        ExrError::InvalidBufferLength { expected: 4, actual: 3 },
        ExrError::InvalidEncodeOptions,
        ExrError::DimensionsExceeded { width: 10, height: 10 },
        ExrError::PixelsExceeded { pixels: 100, max: 50 },
        ExrError::MemoryLimitExceeded { needed: Some(100), max: 50 },
        ExrError::MemoryLimitExceeded { needed: None, max: 50 },
        ExrError::ChannelsExceeded { max: 4 },
        ExrError::HeaderTooLarge { max: 64 },
        ExrError::OutOfMemory,
    ];
    for e in errs {
        let msg = e.to_string();
        assert!(!msg.is_empty());
        let _: &dyn core::error::Error = &e;
        #[cfg(feature = "std")]
        {
            let io_err: std::io::Error = e.into();
            assert!(!io_err.to_string().is_empty());
        }
    }
}
