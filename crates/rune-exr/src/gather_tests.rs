//! Unit tests verifying planar `gather` parity against naive per-pixel reads.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::compress::{interleave, reorder_into};
use crate::decode::{
    ChannelPlan, ColorMapping, build_channel_mapping, decode_display_f32, decode_rgba_f16,
    decode_rgba_f32,
};
use crate::encode::{
    EncodeOptions, encode_rgb_f32_with_options, encode_rgba_f16_with_options,
    encode_rgba_f32_with_options,
};
use crate::error::ExrLimits;
use crate::f16::{F16_ONE, F16_ZERO, f16_to_f32, f32_to_f16};
use crate::gather::{
    append_rgb_f32, append_rgba_f16, append_rgba_f32, write_rgb_f32, write_rgba_f16, write_rgba_f32,
};
use crate::types::{Box2i, Channel, Compression, LineOrder, PixelType};

fn lcg(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *state
}

fn ref_f32(line: &[u8], plan: ChannelPlan, x: usize) -> f32 {
    let off = plan.byte_offset + x * plan.pixel_type.byte_size();
    match plan.pixel_type {
        PixelType::Half => f16_to_f32(u16::from_le_bytes([line[off], line[off + 1]])),
        PixelType::Float => {
            f32::from_le_bytes([line[off], line[off + 1], line[off + 2], line[off + 3]])
        }
        PixelType::Uint => {
            u32::from_le_bytes([line[off], line[off + 1], line[off + 2], line[off + 3]]) as f32
        }
    }
}

fn ref_f16(line: &[u8], plan: ChannelPlan, x: usize) -> u16 {
    match plan.pixel_type {
        PixelType::Half => {
            let off = plan.byte_offset + x * 2;
            u16::from_le_bytes([line[off], line[off + 1]])
        }
        PixelType::Float | PixelType::Uint => f32_to_f16(ref_f32(line, plan, x)),
    }
}

fn make_channels(spec: &[(&str, PixelType)]) -> Vec<Channel> {
    spec.iter()
        .map(|&(name, pixel_type)| Channel {
            name: String::from(name),
            pixel_type,
            p_linear: false,
            x_sampling: 1,
            y_sampling: 1,
        })
        .collect()
}

#[test]
fn planar_gather_matches_scalar_across_layouts_and_odd_widths() {
    use PixelType::{Float, Half, Uint};
    let specs: &[&[(&str, PixelType)]] = &[
        &[("A", Half), ("B", Half), ("G", Half), ("R", Half)],
        &[("B", Half), ("G", Half), ("R", Half)],
        &[("A", Float), ("B", Float), ("G", Float), ("R", Float)],
        &[("B", Float), ("G", Float), ("R", Float)],
        &[("A", Uint), ("B", Float), ("G", Half), ("R", Uint)],
        &[("A", Half), ("R", Float), ("Z", Float)],
        &[("G", Half)],
        &[("Y", Half)],
        &[("A", Half), ("Y", Float)],
        &[("A", Float), ("Y", Uint)],
    ];

    let mut seed = 0xCAFE_1234_5678_9ABCu64;
    for spec in specs {
        let channels = make_channels(spec);
        for width in [1usize, 3, 7, 17, 33] {
            let (mapping, row_bytes, _) =
                build_channel_mapping(&channels, width).expect("mapping");
            let mut line = vec![0u8; row_bytes];
            for b in &mut line {
                *b = (lcg(&mut seed) >> 56) as u8;
            }
            for start_x in [0usize, 1, width / 2] {
                if start_x >= width {
                    continue;
                }
                let count = width - start_x;
                let mut got_rgba32 = vec![-1.0f32; count * 4];
                let mut got_rgb32 = vec![-1.0f32; count * 3];
                let mut got_rgba16 = vec![0xBEEFu16; count * 4];
                write_rgba_f32(&mut got_rgba32, &line, mapping, start_x);
                write_rgb_f32(&mut got_rgb32, &line, mapping, start_x);
                write_rgba_f16(&mut got_rgba16, &line, mapping, start_x);

                for k in 0..count {
                    let x = start_x + k;
                    let (e32, e16) = match mapping {
                        ColorMapping::Rgba { r, g, b, a } => (
                            [
                                r.map_or(0.0, |p| ref_f32(&line, p, x)),
                                g.map_or(0.0, |p| ref_f32(&line, p, x)),
                                b.map_or(0.0, |p| ref_f32(&line, p, x)),
                                a.map_or(1.0, |p| ref_f32(&line, p, x)),
                            ],
                            [
                                r.map_or(F16_ZERO, |p| ref_f16(&line, p, x)),
                                g.map_or(F16_ZERO, |p| ref_f16(&line, p, x)),
                                b.map_or(F16_ZERO, |p| ref_f16(&line, p, x)),
                                a.map_or(F16_ONE, |p| ref_f16(&line, p, x)),
                            ],
                        ),
                        ColorMapping::Luma { y, a } => {
                            let l32 = ref_f32(&line, y, x);
                            let l16 = ref_f16(&line, y, x);
                            (
                                [l32, l32, l32, a.map_or(1.0, |p| ref_f32(&line, p, x))],
                                [l16, l16, l16, a.map_or(F16_ONE, |p| ref_f16(&line, p, x))],
                            )
                        }
                    };
                    for lane in 0..4 {
                        assert_eq!(got_rgba32[k * 4 + lane].to_bits(), e32[lane].to_bits());
                        assert_eq!(got_rgba16[k * 4 + lane], e16[lane]);
                    }
                    for lane in 0..3 {
                        assert_eq!(got_rgb32[k * 3 + lane].to_bits(), e32[lane].to_bits());
                    }
                }
            }
        }
    }
}

#[test]
fn append_gather_matches_write_without_reallocation() {
    use PixelType::{Float, Half, Uint};
    let specs: &[&[(&str, PixelType)]] = &[
        &[("A", Half), ("B", Half), ("G", Half), ("R", Half)],
        &[("B", Half), ("G", Half), ("R", Half)],
        &[("A", Float), ("B", Float), ("G", Float), ("R", Float)],
        &[("B", Float), ("G", Float), ("R", Float)],
        &[("A", Uint), ("B", Float), ("G", Half), ("R", Uint)],
        &[("A", Half), ("R", Float), ("Z", Float)],
        &[("R", Half)],
        &[("Y", Half)],
        &[("A", Half), ("Y", Float)],
        &[("A", Float), ("Y", Uint)],
    ];

    let mut seed = 0xD00D_F00D_1357_2468u64;
    for spec in specs {
        let channels = make_channels(spec);
        for count in [0usize, 1, 255, 256, 257, 513] {
            for start_x in [0usize, 1, 7] {
                let width = (start_x + count).max(1);
                let (mapping, row_bytes, _) =
                    build_channel_mapping(&channels, width).expect("mapping");
                let mut line = vec![0u8; row_bytes];
                for b in &mut line {
                    *b = (lcg(&mut seed) >> 56) as u8;
                }
                if row_bytes >= 4 {
                    line[0..2].copy_from_slice(&0x7E01u16.to_le_bytes());
                    line[2..4].copy_from_slice(&0xFE55u16.to_le_bytes());
                }

                let mut exp_rgba32 = vec![-1.0f32; count * 4];
                let mut exp_rgb32 = vec![-1.0f32; count * 3];
                let mut exp_rgba16 = vec![0xBEEFu16; count * 4];
                write_rgba_f32(&mut exp_rgba32, &line, mapping, start_x);
                write_rgb_f32(&mut exp_rgb32, &line, mapping, start_x);
                write_rgba_f16(&mut exp_rgba16, &line, mapping, start_x);

                let mut got_rgba32 = Vec::new();
                got_rgba32.try_reserve_exact(count * 4).expect("reserve rgba32");
                let (ptr32, cap32) = (got_rgba32.as_ptr(), got_rgba32.capacity());
                append_rgba_f32(&mut got_rgba32, &line, mapping, start_x, count);
                assert_eq!((got_rgba32.as_ptr(), got_rgba32.capacity()), (ptr32, cap32));
                assert_eq!(got_rgba32.len(), count * 4);
                assert!(
                    got_rgba32
                        .iter()
                        .map(|v| v.to_bits())
                        .eq(exp_rgba32.iter().map(|v| v.to_bits()))
                );

                let mut got_rgb32 = Vec::new();
                got_rgb32.try_reserve_exact(count * 3).expect("reserve rgb32");
                let (ptr_rgb, cap_rgb) = (got_rgb32.as_ptr(), got_rgb32.capacity());
                append_rgb_f32(&mut got_rgb32, &line, mapping, start_x, count);
                assert_eq!((got_rgb32.as_ptr(), got_rgb32.capacity()), (ptr_rgb, cap_rgb));
                assert_eq!(got_rgb32.len(), count * 3);
                assert!(
                    got_rgb32.iter().map(|v| v.to_bits()).eq(exp_rgb32.iter().map(|v| v.to_bits()))
                );

                let mut got_rgba16 = Vec::new();
                got_rgba16.try_reserve_exact(count * 4).expect("reserve rgba16");
                let (ptr16, cap16) = (got_rgba16.as_ptr(), got_rgba16.capacity());
                append_rgba_f16(&mut got_rgba16, &line, mapping, start_x, count);
                assert_eq!((got_rgba16.as_ptr(), got_rgba16.capacity()), (ptr16, cap16));
                assert_eq!(got_rgba16, exp_rgba16);
            }
        }
    }

    // Two consecutive appends preserve the existing prefix without reallocating.
    let channels = make_channels(&[("A", Half), ("B", Half), ("G", Half), ("R", Half)]);
    let (mapping, row_bytes, _) = build_channel_mapping(&channels, 513).expect("mapping");
    let line: Vec<u8> = (0..row_bytes).map(|i| (i.wrapping_mul(37)) as u8).collect();
    let mut expected = vec![0u16; 513 * 4];
    write_rgba_f16(&mut expected, &line, mapping, 0);
    let mut streamed = Vec::new();
    streamed.try_reserve_exact(513 * 4).expect("reserve");
    let (ptr, cap) = (streamed.as_ptr(), streamed.capacity());
    append_rgba_f16(&mut streamed, &line, mapping, 0, 257);
    append_rgba_f16(&mut streamed, &line, mapping, 257, 256);
    assert_eq!((streamed.as_ptr(), streamed.capacity()), (ptr, cap));
    assert_eq!(streamed, expected);
}

#[test]
fn reorder_into_matches_scalar_reference_even_and_odd() {
    let mut seed = 0x517C_C1B7_2722_0A95u64;
    for len in [0usize, 1, 2, 3, 255, 256, 257, 1024, 1025] {
        let mut raw = vec![0u8; len];
        for b in &mut raw {
            *b = (lcg(&mut seed) >> 56) as u8;
        }
        let half = len.div_ceil(2);
        let mut expected = vec![0u8; len];
        let (even, odd) = expected.split_at_mut(half);
        let mut i = 0usize;
        let mut k = 0usize;
        while i + 1 < len {
            even[k] = raw[i];
            odd[k] = raw[i + 1];
            i += 2;
            k += 1;
        }
        if i < len {
            even[k] = raw[i];
        }

        let mut exact = Vec::new();
        exact.try_reserve_exact(len).expect("reserve exact");
        let (ptr, cap) = (exact.as_ptr(), exact.capacity());
        reorder_into(&raw, &mut exact).expect("reorder exact");
        assert_eq!((exact.as_ptr(), exact.capacity()), (ptr, cap));
        assert_eq!(exact, expected);

        let mut stale = vec![0xA5u8; len + 17];
        let (sptr, scap) = (stale.as_ptr(), stale.capacity());
        reorder_into(&raw, &mut stale).expect("reorder stale");
        assert_eq!((stale.as_ptr(), stale.capacity()), (sptr, scap));
        assert_eq!(stale, expected);

        let mut grown = Vec::new();
        reorder_into(&raw, &mut grown).expect("reorder grown");
        assert_eq!(grown, expected);

        let mut roundtrip = vec![0u8; len];
        interleave(&exact, &mut roundtrip);
        assert_eq!(roundtrip, raw);
    }
}

#[test]
fn decode_dense_scanline_overscan_and_decreasing_y_round_trip() {
    let (w, h) = (260usize, 19usize);
    let mut seed = 0x1020_3040_5060_7080u64;
    let mut rgba32 = Vec::with_capacity(w * h * 4);
    for _ in 0..w * h * 4 {
        rgba32.push(((lcg(&mut seed) >> 40) as f32) * 0.001 - 10.0);
    }
    rgba32[0] = -0.0;
    let mut rgba16 = Vec::with_capacity(w * h * 4);
    for _ in 0..w * h * 4 {
        rgba16.push((lcg(&mut seed) >> 48) as u16);
    }
    rgba16[0] = 0x7E2A;
    rgba16[1] = 0xFE55;
    let mut rgb32 = Vec::with_capacity(w * h * 3);
    for _ in 0..w * h * 3 {
        rgb32.push(((lcg(&mut seed) >> 40) as f32) * 0.002 - 5.0);
    }

    let limits = ExrLimits::default();
    for compression in [Compression::Zip, Compression::Rle] {
        let opts = EncodeOptions {
            compression,
            line_order: LineOrder::DecreasingY,
            ..EncodeOptions::default()
        };
        let bytes32 =
            encode_rgba_f32_with_options(w as u32, h as u32, &rgba32, &opts).expect("enc f32");
        let dec32 = decode_rgba_f32(&bytes32, limits).expect("dec f32");
        assert!(dec32.pixels.iter().map(|v| v.to_bits()).eq(rgba32.iter().map(|v| v.to_bits())));

        let bytes16 =
            encode_rgba_f16_with_options(w as u32, h as u32, &rgba16, &opts).expect("enc f16");
        let dec16 = decode_rgba_f16(&bytes16, limits).expect("dec f16");
        assert_eq!(dec16.pixels, rgba16);
    }

    // Covering overscan (`dx_off = -2, dy_off = -2`, `disp_w = 257 > 256`, `disp_h = 15`).
    let over_opts = EncodeOptions {
        compression: Compression::Zip,
        line_order: LineOrder::DecreasingY,
        data_window_origin: [-2, -2],
        display_window: Some(Box2i::new(0, 0, 256, 14)),
        ..EncodeOptions::default()
    };
    let over_rgb = encode_rgb_f32_with_options(w as u32, h as u32, &rgb32, &over_opts)
        .expect("enc over rgb");
    let dec_over = decode_display_f32(&over_rgb, limits).expect("dec over rgb");
    assert!(!dec_over.has_alpha);
    assert_eq!((dec_over.width, dec_over.height), (257, 15));
    for dy in 0..15usize {
        for dx in 0..257usize {
            let dst = (dy * 257 + dx) * 3;
            let src = ((dy + 2) * w + (dx + 2)) * 3;
            assert_eq!(dec_over.pixels[dst..dst + 3], rgb32[src..src + 3]);
        }
    }

    let over_rgba = encode_rgba_f32_with_options(w as u32, h as u32, &rgba32, &over_opts)
        .expect("enc over rgba");
    let dec_over_rgba = decode_display_f32(&over_rgba, limits).expect("dec over rgba");
    assert!(dec_over_rgba.has_alpha);
    assert_eq!((dec_over_rgba.width, dec_over_rgba.height), (257, 15));
    assert_eq!(&dec_over_rgba.pixels[0..4], &rgba32[(2 * w + 2) * 4..(2 * w + 3) * 4]);
    assert_eq!(
        &dec_over_rgba.pixels[(14 * 257 + 256) * 4..(14 * 257 + 257) * 4],
        &rgba32[(16 * w + 258) * 4..(16 * w + 259) * 4],
    );

    // Non-covering window (`dx_off = 2, dy_off = 1`) keeps zero-filled borders.
    let pad_opts = EncodeOptions {
        compression: Compression::Zip,
        data_window_origin: [2, 1],
        display_window: Some(Box2i::new(0, 0, 263, 20)),
        ..EncodeOptions::default()
    };
    let pad_rgba = encode_rgba_f32_with_options(w as u32, h as u32, &rgba32, &pad_opts)
        .expect("enc pad rgba");
    let dec_pad = decode_display_f32(&pad_rgba, limits).expect("dec pad rgba");
    assert!(dec_pad.has_alpha);
    assert_eq!((dec_pad.width, dec_pad.height), (264, 21));
    assert_eq!(&dec_pad.pixels[0..4], &[0.0; 4]);
    let inside_dst = (264 + 2) * 4;
    assert_eq!(dec_pad.pixels[inside_dst].to_bits(), rgba32[0].to_bits());
}
