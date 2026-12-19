use crate::ColorGamut;
use crate::color_info::{PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, pq_inv_eotf};

use super::color::{
    CICP_CP_BT709, CICP_CP_BT2020, CICP_CP_DISPLAY_P3, CICP_TC_BT601, CICP_TC_BT709,
    CICP_TC_BT2020_10, CICP_TC_BT2020_12, CICP_TC_HLG, CICP_TC_LINEAR, CICP_TC_PQ, CICP_TC_SRGB,
    CICP_UNSPECIFIED, ColorAction, ColorTransform, NclxColor, TransferKind,
    parse_av1_seq_hdr_color, resolve_cicp, tone_map_edr_to_sdr,
};

struct BitWriter {
    bytes: Vec<u8>,
    bit_pos: usize,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit_pos: 0,
        }
    }

    fn push_bit(&mut self, bit: bool) {
        if self.bit_pos.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if bit {
            let idx = self.bit_pos / 8;
            self.bytes[idx] |= 1 << (7 - (self.bit_pos % 8));
        }
        self.bit_pos += 1;
    }

    fn push_bits(&mut self, value: u32, n: u8) {
        for shift in (0..n).rev() {
            self.push_bit(((value >> shift) & 1) != 0);
        }
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

fn wrap_obu(obu_type: u8, extension: Option<u8>, has_size: bool, payload: &[u8]) -> Vec<u8> {
    let mut header = obu_type << 3;
    if extension.is_some() {
        header |= 0x04;
    }
    if has_size {
        header |= 0x02;
    }
    let mut out = vec![header];
    if let Some(ext) = extension {
        out.push(ext);
    }
    if has_size {
        let mut len = payload.len();
        loop {
            let mut b = (len & 0x7f) as u8;
            len >>= 7;
            if len != 0 {
                b |= 0x80;
            }
            out.push(b);
            if len == 0 {
                break;
            }
        }
    }
    out.extend_from_slice(payload);
    out
}

fn seq_hdr_obu(
    profile: u8,
    high_bit_depth: bool,
    twelve_bit: bool,
    monochrome: bool,
    color_desc: Option<(u8, u8, u8)>,
    color_range: bool,
) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push_bits(u32::from(profile), 3);
    bw.push_bit(true); // still_picture
    bw.push_bit(true); // reduced_still_picture_header
    bw.push_bits(0, 5); // seq_level_idx[0]
    bw.push_bits(3, 4); // width_bits_minus_1 -> 4 bits
    bw.push_bits(3, 4); // height_bits_minus_1 -> 4 bits
    bw.push_bits(15, 4); // max_width - 1
    bw.push_bits(15, 4); // max_height - 1
    bw.push_bits(0, 3); // superblock, filter_intra, intra_edge_filter
    bw.push_bits(0, 3); // superres, cdef, restoration
    bw.push_bit(high_bit_depth);
    if profile == 2 && high_bit_depth {
        bw.push_bit(twelve_bit);
    }
    if profile != 1 {
        bw.push_bit(monochrome);
    }
    if let Some((cp, tc, mc)) = color_desc {
        bw.push_bit(true);
        bw.push_bits(u32::from(cp), 8);
        bw.push_bits(u32::from(tc), 8);
        bw.push_bits(u32::from(mc), 8);
    } else {
        bw.push_bit(false);
    }
    let write_range = monochrome || color_desc != Some((1, 13, 0));
    if write_range {
        bw.push_bit(color_range);
    }
    bw.push_bit(true); // trailing bit
    wrap_obu(1, None, true, &bw.finish())
}

fn seq_hdr_full_with_timing(cp: u8, tc: u8, mc: u8, full_range: bool) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push_bits(0, 3); // profile 0
    bw.push_bit(true); // still_picture
    bw.push_bit(false); // reduced_still_picture_header = false
    bw.push_bit(true); // timing_info_present_flag
    bw.push_bits(1, 32); // num_units_in_display_tick
    bw.push_bits(30, 32); // time_scale
    bw.push_bit(true); // equal_picture_interval
    bw.push_bits(0b010, 3); // uvlc(1)
    bw.push_bit(true); // decoder_model_info_present_flag
    bw.push_bits(3, 5); // buffer_delay_length_minus_1 -> 4
    bw.push_bits(1, 32); // num_units_in_decoding_tick
    bw.push_bits(0, 5); // buffer_removal_time_length_minus_1
    bw.push_bits(0, 5); // frame_presentation_time_length_minus_1
    bw.push_bit(true); // initial_display_delay_present_flag
    bw.push_bits(0, 5); // operating_points_cnt_minus_1 -> 1 op point
    bw.push_bits(0, 12); // operating_point_idc
    bw.push_bits(8, 5); // seq_level_idx (> 7 -> seq_tier follows)
    bw.push_bit(false); // seq_tier
    bw.push_bit(true); // decoder_model_present_for_this_op
    bw.push_bits(0, 4 * 2 + 1); // delays + low_delay_mode_flag
    bw.push_bit(true); // initial_display_delay_present_for_this_op
    bw.push_bits(2, 4); // initial_display_delay_minus_1
    bw.push_bits(3, 4); // width_bits_minus_1 -> 4
    bw.push_bits(3, 4); // height_bits_minus_1 -> 4
    bw.push_bits(7, 4); // max_width - 1
    bw.push_bits(7, 4); // max_height - 1
    bw.push_bit(true); // frame_id_numbers_present_flag
    bw.push_bits(0, 4); // delta_frame_id_length_minus_2
    bw.push_bits(0, 3); // additional_frame_id_length_minus_1
    bw.push_bits(0, 3); // superblock, filter_intra, intra_edge_filter
    bw.push_bits(0, 4); // interintra, masked, warped, dual_filter
    bw.push_bit(true); // enable_order_hint
    bw.push_bits(0, 2); // jnt_comp, ref_frame_mvs
    bw.push_bit(false); // seq_choose_screen_content_tools
    bw.push_bit(true); // seq_force_screen_content_tools = 1
    bw.push_bit(false); // seq_choose_integer_mv
    bw.push_bit(false); // seq_force_integer_mv
    bw.push_bits(6, 3); // order_hint_bits_minus_1
    bw.push_bits(0, 3); // superres, cdef, restoration
    bw.push_bit(true); // high_bitdepth
    bw.push_bit(false); // monochrome
    bw.push_bit(true); // color_description_present_flag
    bw.push_bits(u32::from(cp), 8);
    bw.push_bits(u32::from(tc), 8);
    bw.push_bits(u32::from(mc), 8);
    bw.push_bit(full_range);
    bw.push_bit(true);
    wrap_obu(1, Some(0), true, &bw.finish())
}

#[test]
fn av1_seq_hdr_color_parses_valid_profiles_and_variants() {
    let p3 = seq_hdr_obu(0, true, false, false, Some((12, 13, 6)), true);
    assert_eq!(
        parse_av1_seq_hdr_color(&p3),
        Some(NclxColor {
            color_primaries: 12,
            transfer_characteristics: 13,
            matrix_coefficients: 6,
            full_range: true,
        })
    );

    // Profile 2, 12-bit, BT.2020 PQ, limited range.
    let pq12 = seq_hdr_obu(2, true, true, false, Some((9, 16, 9)), false);
    assert_eq!(
        parse_av1_seq_hdr_color(&pq12),
        Some(NclxColor {
            color_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 9,
            full_range: false,
        })
    );

    // Profile 1 omits `monochrome`; sRGB identity (1/13/0) implies `full_range = true`.
    let srgb_id = seq_hdr_obu(1, false, false, false, Some((1, 13, 0)), false);
    assert_eq!(
        parse_av1_seq_hdr_color(&srgb_id),
        Some(NclxColor {
            color_primaries: 1,
            transfer_characteristics: 13,
            matrix_coefficients: 0,
            full_range: true,
        })
    );

    // Monochrome reads `color_range` even when CICP is 1/13/0 (AV1 §5.5.2).
    let mono_limited = seq_hdr_obu(0, false, false, true, Some((1, 13, 0)), false);
    assert_eq!(
        parse_av1_seq_hdr_color(&mono_limited),
        Some(NclxColor {
            color_primaries: 1,
            transfer_characteristics: 13,
            matrix_coefficients: 0,
            full_range: false,
        })
    );

    // Absent `color_description_present_flag` defaults to 2/2/2 while still reading range.
    let unspecified = seq_hdr_obu(0, false, false, false, None, true);
    assert_eq!(
        parse_av1_seq_hdr_color(&unspecified),
        Some(NclxColor {
            color_primaries: CICP_UNSPECIFIED,
            transfer_characteristics: CICP_UNSPECIFIED,
            matrix_coefficients: CICP_UNSPECIFIED,
            full_range: true,
        })
    );

    // Full (non-reduced) sequence header with timing, decoder model, display delay, and extension.
    let full = seq_hdr_full_with_timing(9, 18, 9, false);
    assert_eq!(
        parse_av1_seq_hdr_color(&full),
        Some(NclxColor {
            color_primaries: 9,
            transfer_characteristics: 18,
            matrix_coefficients: 9,
            full_range: false,
        })
    );

    // Skips leading temporal delimiter OBU (type 2) and handles unsized sequence header OBU.
    let mut with_td = wrap_obu(2, None, true, &[]);
    with_td.extend_from_slice(&wrap_obu(1, None, false, &p3[2..]));
    assert_eq!(
        parse_av1_seq_hdr_color(&with_td),
        parse_av1_seq_hdr_color(&p3)
    );
}

#[test]
fn av1_seq_hdr_color_rejects_malformed_and_truncated_inputs() {
    assert_eq!(parse_av1_seq_hdr_color(&[]), None);
    // Forbidden bit set.
    assert_eq!(parse_av1_seq_hdr_color(&[0x80 | (1 << 3), 0]), None);
    // Missing extension byte.
    assert_eq!(parse_av1_seq_hdr_color(&[(1 << 3) | 0x04]), None);
    // Missing size byte / unterminated 8-byte LEB128 / > u32::MAX LEB128.
    assert_eq!(parse_av1_seq_hdr_color(&[(1 << 3) | 0x02]), None);
    assert_eq!(
        parse_av1_seq_hdr_color(&[0x0a, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80]),
        None
    );
    assert_eq!(
        parse_av1_seq_hdr_color(&[0x0a, 0xff, 0xff, 0xff, 0xff, 0x10]),
        None
    );
    // Declared OBU size exceeds remaining slice.
    assert_eq!(parse_av1_seq_hdr_color(&[0x0a, 0x10, 0x00]), None);
    // Only non-sequence-header OBUs.
    assert_eq!(parse_av1_seq_hdr_color(&wrap_obu(2, None, true, &[])), None);
    // Excess zero-length padding OBUs stop at MAX_AV1_OBUS without spinning.
    let mut flood = vec![0x7a, 0x00].repeat(4_097);
    flood.extend_from_slice(&seq_hdr_obu(
        0,
        false,
        false,
        false,
        Some((12, 13, 6)),
        true,
    ));
    assert_eq!(parse_av1_seq_hdr_color(&flood), None);
    // Invalid profile (> 2) and reduced_still_picture_header without still_picture.
    assert_eq!(
        parse_av1_seq_hdr_color(&wrap_obu(1, None, true, &[0b011_1_1_000])),
        None
    );
    assert_eq!(
        parse_av1_seq_hdr_color(&wrap_obu(1, None, true, &[0b000_0_1_000])),
        None
    );
    // Every strict prefix of a valid sequence header payload returns None cleanly.
    let valid = seq_hdr_full_with_timing(9, 16, 9, false);
    let payload = &valid[3..];
    for cut in 0..payload.len().saturating_sub(1) {
        let truncated = wrap_obu(1, None, true, &payload[..cut]);
        assert_eq!(parse_av1_seq_hdr_color(&truncated), None, "cut={cut}");
    }
    // Invalid UVLC (>= 32 leading zeros).
    let mut bad_uvlc = BitWriter::new();
    bad_uvlc.push_bits(0, 5); // profile 0, still=0, reduced=0
    bad_uvlc.push_bit(true); // timing_info_present
    bad_uvlc.push_bits(0, 32);
    bad_uvlc.push_bits(0, 32);
    bad_uvlc.push_bit(true); // equal_picture_interval
    bad_uvlc.push_bits(0, 32); // 32 leading zeros
    assert_eq!(
        parse_av1_seq_hdr_color(&wrap_obu(1, None, true, &bad_uvlc.finish())),
        None
    );
}

#[test]
fn cicp_precedence_prefers_nclx_with_per_field_unspecified_fallback() {
    let seq = NclxColor {
        color_primaries: CICP_CP_DISPLAY_P3,
        transfer_characteristics: CICP_TC_PQ,
        matrix_coefficients: 9,
        full_range: false,
    };
    let nclx = NclxColor {
        color_primaries: CICP_CP_BT709,
        transfer_characteristics: CICP_TC_SRGB,
        matrix_coefficients: 6,
        full_range: true,
    };

    assert_eq!(resolve_cicp(Some(nclx), Some(seq)), nclx);
    assert_eq!(resolve_cicp(Some(nclx), None), nclx);
    assert_eq!(resolve_cicp(None, Some(seq)), seq);
    assert_eq!(resolve_cicp(None, None), NclxColor::UNSPECIFIED);

    // Unspecified (`2`) fields in `nclx` inherit from the AV1 sequence header, while `full_range`
    // is always taken from `nclx` when present.
    let partial = NclxColor {
        color_primaries: CICP_CP_BT2020,
        transfer_characteristics: CICP_UNSPECIFIED,
        matrix_coefficients: CICP_UNSPECIFIED,
        full_range: true,
    };
    assert_eq!(
        resolve_cicp(Some(partial), Some(seq)),
        NclxColor {
            color_primaries: CICP_CP_BT2020,
            transfer_characteristics: CICP_TC_PQ,
            matrix_coefficients: 9,
            full_range: true,
        }
    );
}

#[test]
fn cicp_routing_uses_cicp_gamut_and_preserves_srgb_fast_path() {
    let make = |cp, tc, mc, full| NclxColor {
        color_primaries: cp,
        transfer_characteristics: tc,
        matrix_coefficients: mc,
        full_range: full,
    };

    // sRGB and unspecified stay on the zero-extra-work fast path.
    assert_eq!(
        make(CICP_CP_BT709, CICP_TC_SRGB, 6, true).action(),
        ColorAction::SrgbFastPath
    );
    assert_eq!(
        make(CICP_CP_BT709, CICP_TC_BT709, 1, false).action(),
        ColorAction::SrgbFastPath
    );
    assert_eq!(NclxColor::UNSPECIFIED.action(), ColorAction::SrgbFastPath);

    // Display P3 and BT.2020 SDR transfers route to PreserveGamut (matching `icc::cicp_gamut`).
    for tc in [
        CICP_TC_SRGB,
        CICP_TC_BT709,
        CICP_TC_BT601,
        CICP_TC_BT2020_10,
        CICP_TC_BT2020_12,
    ] {
        assert_eq!(
            make(CICP_CP_DISPLAY_P3, tc, 6, false).action(),
            ColorAction::PreserveGamut(ColorGamut::DisplayP3),
            "P3 tc={tc}"
        );
        assert_eq!(
            make(CICP_CP_BT2020, tc, 9, false).action(),
            ColorAction::PreserveGamut(ColorGamut::Bt2020),
            "BT.2020 tc={tc}"
        );
    }
    assert!(
        make(CICP_CP_DISPLAY_P3, CICP_TC_SRGB, 6, true).is_preserved_srgb_transfer_wide_gamut()
    );
    assert!(make(CICP_CP_BT2020, CICP_TC_SRGB, 9, true).is_preserved_srgb_transfer_wide_gamut());
    assert!(
        !make(CICP_CP_DISPLAY_P3, CICP_TC_BT709, 6, true).is_preserved_srgb_transfer_wide_gamut()
    );
    assert!(!make(CICP_CP_BT709, CICP_TC_SRGB, 6, true).is_preserved_srgb_transfer_wide_gamut());

    // Out-of-u8 primaries cannot match `icc::cicp_gamut` and stay on sRGB fast path.
    assert_eq!(make(300, CICP_TC_SRGB, 0, true).sdr_gamut(), None);
    assert_eq!(
        make(300, CICP_TC_SRGB, 0, true).action(),
        ColorAction::SrgbFastPath
    );

    // PQ, HLG, and Linear route through the floating-point transform path.
    assert!(matches!(
        make(CICP_CP_BT2020, CICP_TC_PQ, 9, false).action(),
        ColorAction::Transform(_)
    ));
    assert!(matches!(
        make(CICP_CP_BT2020, CICP_TC_HLG, 9, false).action(),
        ColorAction::Transform(_)
    ));
    assert!(matches!(
        make(CICP_CP_DISPLAY_P3, CICP_TC_LINEAR, 0, true).action(),
        ColorAction::Transform(_)
    ));
    assert_eq!(make(CICP_CP_BT2020, CICP_TC_PQ, 9, false).sdr_gamut(), None);
}

#[test]
fn apply_rgba8_preserves_sdr_wide_gamut_and_srgb_pixels() {
    let mut srgb = [200u8, 100, 100, 173];
    assert_eq!(
        NclxColor {
            color_primaries: CICP_CP_BT709,
            transfer_characteristics: CICP_TC_SRGB,
            matrix_coefficients: 6,
            full_range: true,
        }
        .apply_rgba8(&mut srgb),
        ColorGamut::Srgb
    );
    assert_eq!(srgb, [200, 100, 100, 173]);

    let mut p3 = [200u8, 100, 100, 173];
    assert_eq!(
        NclxColor {
            color_primaries: CICP_CP_DISPLAY_P3,
            transfer_characteristics: CICP_TC_SRGB,
            matrix_coefficients: 6,
            full_range: true,
        }
        .apply_rgba8(&mut p3),
        ColorGamut::DisplayP3
    );
    assert_eq!(p3, [200, 100, 100, 173]);
    crate::mips::convert_straight_p3_to_srgb(&mut p3);
    assert_eq!(p3, [215, 93, 97, 173]);

    let mut bt2020 = [200u8, 100, 100, 91];
    assert_eq!(
        NclxColor {
            color_primaries: CICP_CP_BT2020,
            transfer_characteristics: CICP_TC_SRGB,
            matrix_coefficients: 9,
            full_range: false,
        }
        .apply_rgba8(&mut bt2020),
        ColorGamut::Bt2020
    );
    crate::mips::convert_straight_bt2020_to_srgb(&mut bt2020);
    assert_eq!(bt2020, [240, 76, 97, 91]);
}

#[test]
fn pq_and_hlg_tone_mapping_is_monotonic_accurate_and_clamps_non_finite() {
    for transfer in [TransferKind::Pq, TransferKind::Hlg, TransferKind::Linear] {
        for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
            let tf = ColorTransform::new(gamut, transfer);
            let mut prev = 0u8;
            for i in 0..=4095u16 {
                let x = f32::from(i) / 4095.0;
                let rgb = tf.map_rgb_to_srgb_u8([x, x, x]);
                let mono = tf.map_mono_to_srgb_u8(x);
                assert!(
                    rgb[0] >= prev,
                    "{transfer:?} {gamut:?} not monotonic at {i}: {prev} -> {}",
                    rgb[0]
                );
                assert!(
                    rgb[0].abs_diff(rgb[1]) <= 1 && rgb[0].abs_diff(rgb[2]) <= 1,
                    "neutral shift: {rgb:?}"
                );
                assert!(
                    rgb[0].abs_diff(mono) <= 1,
                    "mono mismatch at {i}: {mono} vs {rgb:?}"
                );
                prev = rgb[0];
            }
            assert_eq!(tf.map_rgb_to_srgb_u8([0.0; 3]), [0, 0, 0]);
            assert_eq!(tf.map_rgb_to_srgb_u8([1.0; 3]), [255, 255, 255]);
            assert_eq!(
                tf.map_rgb_to_srgb_u8([f32::NAN, f32::NEG_INFINITY, -0.5]),
                [0, 0, 0]
            );
            assert_eq!(
                tf.map_rgb_to_srgb_u8([f32::INFINITY, 2.0, f32::MAX]),
                [255, 255, 255]
            );
            assert_eq!(tf.map_mono_to_srgb_u8(f32::NAN), 0);
            assert_eq!(tf.map_mono_to_srgb_u8(f32::NEG_INFINITY), 0);
            assert_eq!(tf.map_mono_to_srgb_u8(f32::INFINITY), 255);
        }
    }

    // PQ diffuse reference white (203 cd/m²) maps bright (~229), not the raw un-mapped PQ byte (~148).
    let pq_tf = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Pq);
    let pq_203 = pq_inv_eotf(SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS);
    let mapped_203 = pq_tf.map_mono_to_srgb_u8(pq_203);
    let raw_203 = (pq_203 * 255.0).round() as u8;
    assert!(
        mapped_203 > raw_203 + 50,
        "expected PQ 203 nits ({mapped_203}) >> raw ({raw_203})"
    );

    // 75% HLG matches PQ 203 cd/m² diffuse white under the BT.2100 1000 cd/m² OOTF.
    let hlg_tf = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Hlg);
    assert!(hlg_tf.map_mono_to_srgb_u8(0.75).abs_diff(mapped_203) <= 2);

    // 10-bit PQ codes 393 and 395 both round to 8-bit 98, yet remain distinct before quantization.
    assert_eq!((393u32 * 255 + 511) / 1023, (395u32 * 255 + 511) / 1023);
    assert!(pq_tf.map_mono_to_srgb_u8(395.0 / 1023.0) > pq_tf.map_mono_to_srgb_u8(393.0 / 1023.0));

    // BT.2390 handles +Inf/NaN/-Inf without NaN or black inversion, and preserves hue ratios.
    let inf_mapped = tone_map_edr_to_sdr([f32::INFINITY, 1.0, f32::NAN]);
    assert!(
        inf_mapped
            .iter()
            .all(|c| c.is_finite() && *c >= 0.0 && *c <= 1.0)
    );
    assert_eq!(inf_mapped[0], 1.0);
    assert_eq!(inf_mapped[2], 0.0);
    let hue = tone_map_edr_to_sdr([4.0, 2.0, 1.0]);
    assert!((hue[0] / hue[1] - 2.0).abs() < 1e-4);
    assert!((hue[1] / hue[2] - 2.0).abs() < 1e-4);

    // BT.2020 PQ saturated red expands relative to sRGB PQ red (gamut matrix applied).
    let pq_srgb = ColorTransform::new(ColorGamut::Srgb, TransferKind::Pq);
    let r_bt2020 = pq_tf.map_rgb_to_srgb_u8([0.5, 0.25, 0.25]);
    let r_srgb = pq_srgb.map_rgb_to_srgb_u8([0.5, 0.25, 0.25]);
    assert!(r_bt2020[0] > r_srgb[0] && r_bt2020[1] < r_srgb[1]);

    // apply_rgba8 preserves alpha on PQ/HLG pixels.
    let mut px = [148u8, 148, 148, 77];
    let gamut = NclxColor {
        color_primaries: CICP_CP_BT2020,
        transfer_characteristics: CICP_TC_PQ,
        matrix_coefficients: 9,
        full_range: false,
    }
    .apply_rgba8(&mut px);
    assert_eq!(gamut, ColorGamut::Srgb);
    assert_eq!(px[3], 77);
    assert!(px[0] > 200);
}

#[cfg(all(
    feature = "avif",
    not(any(
        target_arch = "arm",
        all(target_arch = "wasm32", target_os = "unknown")
    ))
))]
#[test]
fn nclx_colr_box_parsing_handles_valid_truncated_and_non_nclx() {
    use super::codec::parse_and_validate_avif;
    use super::tests::build_avif_with_colr;

    let p3_nclx = [b"nclx".as_slice(), &[0, 12, 0, 13, 0, 6, 0x80]].concat();
    let pq_nclx = [b"nclx".as_slice(), &[0, 9, 0, 16, 0, 9, 0x00]].concat();
    let prof = [b"prof".as_slice(), b"sample-icc"].concat();
    let ricc = [b"rICC".as_slice(), b"sample-icc"].concat();

    // Valid primary nclx (full range).
    let parsed = parse_and_validate_avif(&build_avif_with_colr(&[(1, &p3_nclx)])).unwrap();
    assert_eq!(
        parsed.nclx().map(NclxColor::from_parsed),
        Some(NclxColor {
            color_primaries: 12,
            transfer_characteristics: 13,
            matrix_coefficients: 6,
            full_range: true,
        })
    );

    // Valid primary nclx (limited range; low 7 reserved bits ignored).
    let pq_reserved = [b"nclx".as_slice(), &[0, 9, 0, 16, 0, 9, 0x7f]].concat();
    let parsed_pq = parse_and_validate_avif(&build_avif_with_colr(&[(1, &pq_reserved)])).unwrap();
    assert_eq!(
        parsed_pq.nclx().map(NclxColor::from_parsed),
        Some(NclxColor {
            color_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 9,
            full_range: false,
        })
    );

    // First nclx wins when multiple nclx properties are associated with the primary item.
    let dup =
        parse_and_validate_avif(&build_avif_with_colr(&[(1, &p3_nclx), (1, &pq_nclx)])).unwrap();
    assert_eq!(dup.nclx().map(|n| n.color_primaries), Some(12));

    // Non-nclx (prof, rICC, unknown fourcc) yield nclx() == None without failing.
    assert_eq!(
        parse_and_validate_avif(&build_avif_with_colr(&[(1, &prof)]))
            .unwrap()
            .nclx(),
        None
    );
    assert_eq!(
        parse_and_validate_avif(&build_avif_with_colr(&[(1, &ricc)]))
            .unwrap()
            .nclx(),
        None
    );
    assert_eq!(
        parse_and_validate_avif(&build_avif_with_colr(&[(1, b"xxxx1234")]))
            .unwrap()
            .nclx(),
        None
    );

    // nclx on a non-primary item is ignored for the primary item.
    assert_eq!(
        parse_and_validate_avif(&build_avif_with_colr(&[(2, &p3_nclx)]))
            .unwrap()
            .nclx(),
        None
    );

    // Truncated or oversized nclx payload (and < 4-byte colr header) is rejected cleanly.
    for bad in [
        &b""[..],
        b"nc",
        b"nclx",
        b"nclx\0\x0c",
        b"nclx\0\x0c\0\x0d\0\x06",
        b"nclx\0\x0c\0\x0d\0\x06\x80\x00",
    ] {
        assert!(
            parse_and_validate_avif(&build_avif_with_colr(&[(1, bad)])).is_err(),
            "bad={bad:?}"
        );
    }
}

#[cfg(all(
    feature = "avif",
    not(any(
        target_arch = "arm",
        all(target_arch = "wasm32", target_os = "unknown")
    ))
))]
#[test]
fn avif_nclx_tags_wide_gamut_converts_srgb_and_tonemaps_pq_end_to_end() {
    use super::tests::{inject_colr_into_hello_avif, try_rgba};

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../www/public/img/hello-320.avif");
    let untagged = std::fs::read(&path).unwrap();
    let Some((w, h, base_pixels)) = try_rgba(&untagged) else {
        return;
    };
    let tol: u8 = if cfg!(target_vendor = "apple") { 2 } else { 0 };
    let assert_close = |got: &[u8], want: &[u8], label: &str| {
        assert_eq!(got.len(), want.len(), "{label}: length mismatch");
        for (i, (&g, &e)) in got.iter().zip(want).enumerate() {
            assert!(
                g.abs_diff(e) <= tol,
                "{label}: byte {i} got {g}, expected {e} (tol {tol})"
            );
        }
    };

    // Display P3 nclx overrides hello-320's sRGB AV1 sequence header.
    let p3_avif = inject_colr_into_hello_avif(&untagged, b"nclx", &[0, 12, 0, 13, 0, 6, 0x80]);
    assert_eq!(
        crate::decode(&p3_avif).unwrap().gamut,
        ColorGamut::DisplayP3
    );
    let mut expected_p3 = base_pixels.clone();
    crate::mips::convert_straight_p3_to_srgb(&mut expected_p3);
    let (pw, ph, p3_srgb) = super::rgba(&p3_avif).unwrap();
    assert_eq!((pw, ph), (w, h));
    assert_close(&p3_srgb, &expected_p3, "nclx Display P3");

    // BT.2020 nclx tags ColorGamut::Bt2020 on decode and converts to sRGB in `avif::rgba`.
    let bt_avif = inject_colr_into_hello_avif(&untagged, b"nclx", &[0, 9, 0, 13, 0, 6, 0x80]);
    assert_eq!(crate::decode(&bt_avif).unwrap().gamut, ColorGamut::Bt2020);
    let mut expected_bt = base_pixels.clone();
    crate::mips::convert_straight_bt2020_to_srgb(&mut expected_bt);
    assert_close(
        &super::rgba(&bt_avif).unwrap().2,
        &expected_bt,
        "nclx BT.2020",
    );

    // sRGB nclx matches untagged on the fast path.
    let srgb_avif = inject_colr_into_hello_avif(&untagged, b"nclx", &[0, 1, 0, 13, 0, 6, 0x80]);
    assert_eq!(crate::decode(&srgb_avif).unwrap().gamut, ColorGamut::Srgb);
    assert_close(
        &super::rgba(&srgb_avif).unwrap().2,
        &base_pixels,
        "nclx sRGB",
    );

    // BT.2020 PQ nclx tone-maps to SDR sRGB instead of leaving raw PQ code values intact.
    let pq_avif = inject_colr_into_hello_avif(&untagged, b"nclx", &[0, 9, 0, 16, 0, 6, 0x80]);
    assert_eq!(crate::decode(&pq_avif).unwrap().gamut, ColorGamut::Srgb);
    let (_, _, pq_pixels) = super::rgba(&pq_avif).unwrap();
    assert_eq!(pq_pixels.len(), base_pixels.len());
    assert!(pq_pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    assert_ne!(pq_pixels, base_pixels);

    // Embedded ICC takes precedence over `colr` `nclx` (MIAF/AVIF precedence).
    #[cfg(feature = "icc")]
    {
        let srgb_icc = crate::test_fixtures::icc_srgb();
        let icc_over_p3 = inject_colr_into_hello_avif(&p3_avif, b"rICC", &srgb_icc);
        assert_eq!(crate::decode(&icc_over_p3).unwrap().gamut, ColorGamut::Srgb);
        assert_close(
            &super::rgba(&icc_over_p3).unwrap().2,
            &base_pixels,
            "sRGB ICC over P3 nclx",
        );
    }
}
