use crate::ColorGamut;
use crate::color_info::{
    DEFAULT_HDR_PEAK_NITS, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS, pq_inv_eotf,
};

use super::color::{
    CICP_CP_BT709, CICP_CP_BT2020, CICP_CP_DISPLAY_P3, CICP_TC_BT601, CICP_TC_BT709,
    CICP_TC_BT2020_10, CICP_TC_BT2020_12, CICP_TC_HLG, CICP_TC_LINEAR, CICP_TC_PQ, CICP_TC_SRGB,
    CICP_UNSPECIFIED, ColorAction, ColorTransform, NclxColor, TransferKind,
    parse_av1_seq_hdr_color, resolve_cicp, tone_map_edr_to_sdr, tone_map_edr_to_sdr_at_peak,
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

    // sRGB (13) and unspecified (2) stay on the zero-extra-work fast path.
    assert_eq!(
        make(CICP_CP_BT709, CICP_TC_SRGB, 6, true).action(),
        ColorAction::SrgbFastPath
    );
    assert_eq!(
        make(CICP_CP_BT709, CICP_UNSPECIFIED, 6, true).action(),
        ColorAction::SrgbFastPath
    );
    assert_eq!(NclxColor::UNSPECIFIED.action(), ColorAction::SrgbFastPath);

    // Display P3 and BT.2020 with sRGB (13) or unspecified (2) transfer route to PreserveGamut.
    for tc in [CICP_TC_SRGB, CICP_UNSPECIFIED] {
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

    // BT.709/BT.601/BT.2020-10/BT.2020-12 (1/6/14/15) normalize transfer to sRGB while keeping
    // the SDR primaries as the output ColorGamut.
    for tc in [
        CICP_TC_BT709,
        CICP_TC_BT601,
        CICP_TC_BT2020_10,
        CICP_TC_BT2020_12,
    ] {
        for (cp, gamut) in [
            (CICP_CP_BT709, ColorGamut::Srgb),
            (CICP_CP_DISPLAY_P3, ColorGamut::DisplayP3),
            (CICP_CP_BT2020, ColorGamut::Bt2020),
        ] {
            let n = make(cp, tc, 1, false);
            assert_eq!(n.sdr_gamut(), None, "cp={cp} tc={tc}");
            let ColorAction::Transform(tf) = n.action() else {
                panic!("expected Transform for cp={cp} tc={tc}");
            };
            assert_eq!(tf, ColorTransform::new(gamut, TransferKind::Bt709));
            assert_eq!(tf.output_gamut(), gamut, "cp={cp} tc={tc}");
        }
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
fn bt709_transfer_normalizes_to_srgb_and_preserves_gamut() {
    let tf = ColorTransform::new(ColorGamut::Srgb, TransferKind::Bt709);
    // BT.709 0.5 -> linear ~0.2596 -> sRGB ~139 (not raw 128).
    assert_eq!(tf.map_rgb_to_srgb_u8([0.5; 3]), [139, 139, 139]);
    for (sig, want) in [(0.0f32, 0u8), (0.05, 27), (0.081, 36), (0.25, 79), (0.5, 139), (0.75, 198), (1.0, 255)] {
        assert_eq!(tf.map_mono_to_srgb_u8(sig), want, "bt709 sig={sig}");
    }
    for (cp, tc, want_gamut) in [
        (CICP_CP_BT709, CICP_TC_BT709, ColorGamut::Srgb),
        (CICP_CP_BT709, CICP_TC_BT601, ColorGamut::Srgb),
        (CICP_CP_DISPLAY_P3, CICP_TC_BT709, ColorGamut::DisplayP3),
        (CICP_CP_BT2020, CICP_TC_BT2020_10, ColorGamut::Bt2020),
        (CICP_CP_BT2020, CICP_TC_BT2020_12, ColorGamut::Bt2020),
    ] {
        let n = NclxColor { color_primaries: cp, transfer_characteristics: tc, matrix_coefficients: 1, full_range: false };
        let mut px = [127u8, 128, 0, 200];
        assert_eq!(n.apply_rgba8(&mut px), want_gamut, "cp={cp} tc={tc}");
        assert_eq!(px, [139, 140, 0, 200], "cp={cp} tc={tc}");
    }
}

#[test]
fn premultiplied_float_transform_unpremultiplies_before_encoding() {
    let linear = ColorTransform::new(ColorGamut::Srgb, TransferKind::Linear);
    assert_eq!(linear.map_premul_f32_to_rgba8([0.25; 3], 0.5), [188, 188, 188, 128]);
    assert_eq!(linear.map_premul_mono_with_alpha_u8(0.25, 0.5, 128), [188, 188, 188, 128]);
    for bad_a in [0.0f32, -0.5, f32::NAN, 0.001] {
        assert_eq!(linear.map_premul_f32_to_rgba8([0.5; 3], bad_a), [0, 0, 0, 0], "alpha={bad_a}");
    }
    assert_eq!(linear.map_premul_mono_with_alpha_u8(0.5, 0.0, 0), [0, 0, 0, 0]);
    assert_eq!(linear.map_premul_f32_to_rgba8([0.8, -0.2, f32::NAN], 0.25), [255, 0, 0, 64]);
    for transfer in [TransferKind::Pq, TransferKind::Hlg, TransferKind::Bt709] {
        let tf = ColorTransform::new(ColorGamut::Srgb, transfer);
        let [r, g, b] = tf.map_rgb_to_srgb_u8([0.5; 3]);
        assert_eq!(tf.map_premul_f32_to_rgba8([0.25; 3], 0.5), [r, g, b, 128], "{transfer:?}");
    }
}

#[test]
fn pq_and_hlg_tone_mapping_is_monotonic_accurate_and_clamps_non_finite() {
    for transfer in [
        TransferKind::Bt709,
        TransferKind::Pq,
        TransferKind::Hlg,
        TransferKind::Linear,
    ] {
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

    // Concrete BT.2390 (1000 cd/m² peak) reference luminance anchors for PQ and HLG.
    for (nits, want, tol) in [
        (0.0f32, 0u8, 0u8), (1.0, 15, 1), (10.0, 63, 1), (50.0, 136, 1), (100.0, 186, 1),
        (203.0, 229, 1), (500.0, 253, 1), (1000.0, 255, 0), (4000.0, 255, 0), (10_000.0, 255, 0),
    ] {
        let got = pq_tf.map_mono_to_srgb_u8(pq_inv_eotf(nits / PQ_PEAK_NITS));
        assert!(got.abs_diff(want) <= tol, "PQ {nits} nits: got {got}, want {want}");
    }

    // 75% HLG matches PQ 203 cd/m² diffuse white under the BT.2100 1000 cd/m² OOTF.
    let hlg_tf = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Hlg);
    assert!(hlg_tf.map_mono_to_srgb_u8(0.75).abs_diff(mapped_203) <= 2);
    for (sig, want, tol) in [(0.0f32, 0u8, 0u8), (0.25, 61, 1), (0.5, 137, 1), (0.75, 229, 1), (0.9, 253, 1), (1.0, 255, 0)] {
        let got = hlg_tf.map_mono_to_srgb_u8(sig);
        assert!(got.abs_diff(want) <= tol, "HLG {sig}: got {got}, want {want}");
    }

    // Equal-peak (content_peak == SDR_REFERENCE_WHITE_NITS, ks == 1.0) avoids division by zero,
    // passes [0, 1] EDR through unattenuated, and clamps > 1.0 to 1.0.
    for v in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
        let eq = tone_map_edr_to_sdr_at_peak([v; 3], SDR_REFERENCE_WHITE_NITS);
        assert!((eq[0] - v).abs() < 1e-4, "equal-peak {v}: {eq:?}");
        assert_eq!(eq, tone_map_edr_to_sdr_at_peak([v; 3], 100.0));
    }
    for v in [2.0f32, 10.0, f32::INFINITY] {
        assert_eq!(tone_map_edr_to_sdr_at_peak([v; 3], SDR_REFERENCE_WHITE_NITS), [1.0; 3], "v={v}");
    }
    let mix = tone_map_edr_to_sdr_at_peak([2.0, 10.0, f32::INFINITY], SDR_REFERENCE_WHITE_NITS);
    for (got, exp) in mix.into_iter().zip([0.0f32, 0.0, 1.0]) {
        assert!((got - exp).abs() <= 1e-6, "mix={mix:?} (got {got}, exp {exp})");
    }
    assert_eq!(tone_map_edr_to_sdr_at_peak([-1.0, f32::NAN, 0.0], SDR_REFERENCE_WHITE_NITS), [0.0; 3]);
    let default_ref = tone_map_edr_to_sdr_at_peak([2.0; 3], DEFAULT_HDR_PEAK_NITS);
    for bad_peak in [0.0f32, -50.0, f32::NAN, f32::INFINITY] {
        assert_eq!(tone_map_edr_to_sdr_at_peak([2.0; 3], bad_peak), default_ref, "peak={bad_peak}");
    }
    assert_eq!(tone_map_edr_to_sdr_at_peak([2.0; 3], 20_000.0), tone_map_edr_to_sdr_at_peak([2.0; 3], PQ_PEAK_NITS));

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

    // Valid 64-bit largesize colr box parses; zero-sized nested, truncated, < 16, or oversized
    // largesize colr boxes are rejected cleanly.
    let build_raw_colr = |raw_colr: &[u8]| -> Vec<u8> {
        let bx = |k: &[u8; 4], b: &[u8]| [((8 + b.len()) as u32).to_be_bytes().as_slice(), k, b].concat();
        let fb = |k: &[u8; 4], v: u8, b: &[u8]| bx(k, &[[v, 0, 0, 0].as_slice(), b].concat());
        let ftyp = bx(b"ftyp", b"avif\0\0\0\0mif1avif");
        let av1 = super::tests::seq_hdr_reduced(16, 16, false, false);
        let infe = fb(b"infe", 2, &[&[0u8, 1, 0, 0][..], b"av01", &[0]].concat());
        let ipco = bx(b"ipco", &[fb(b"ispe", 0, &[0, 0, 0, 16, 0, 0, 0, 16]).as_slice(), raw_colr].concat());
        let ipma = fb(b"ipma", 0, &[0, 0, 0, 2, 0, 1, 1, 1, 0, 1, 1, 2]);
        let iloc = |off: u32| fb(b"iloc", 0, &[[0x44, 0, 0, 1, 0, 1, 0, 0, 0, 1].as_slice(), &off.to_be_bytes(), &(av1.len() as u32).to_be_bytes()].concat());
        let mut body = [fb(b"pitm", 0, &[0, 1]), fb(b"iinf", 0, &[[0u8, 1].as_slice(), &infe].concat()), bx(b"iprp", &[ipco, ipma].concat()), iloc(0)].concat();
        let off = (ftyp.len() + 12 + body.len() + 8) as u32;
        let n = body.len() - iloc(0).len();
        body.truncate(n);
        body.extend_from_slice(&iloc(off));
        [ftyp, fb(b"meta", 0, &body), bx(b"mdat", &av1)].concat()
    };
    let large = |sz: u64, body: &[u8]| [1u32.to_be_bytes().as_slice(), b"colr", &sz.to_be_bytes(), body].concat();
    assert_eq!(parse_and_validate_avif(&build_raw_colr(&large((16 + p3_nclx.len()) as u64, &p3_nclx))).unwrap().nclx().map(|n| n.color_primaries), Some(12));
    let extra = [p3_nclx.as_slice(), &[0]].concat();
    for bad_box in [
        [0u32.to_be_bytes().as_slice(), b"colr", &p3_nclx].concat(),
        [1u32.to_be_bytes().as_slice(), b"colr", &[0, 0, 0, 0]].concat(),
        large(0, &[]),
        large(15, &[]),
        large(16, &[]),
        large((16 + p3_nclx.len() + 1) as u64, &p3_nclx),
        large((16 + extra.len()) as u64, &extra),
        large(u64::MAX, &p3_nclx),
    ] {
        assert!(parse_and_validate_avif(&build_raw_colr(&bad_box)).is_err(), "bad_box len={}", bad_box.len());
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

    // BT.2020 PQ nclx tone-maps through our explicit BT.2390 reference instead of leaving raw PQ
    // code values intact (envelope accounts for pre-quantization YCbCr rounding in `base_pixels`).
    let pq_avif = inject_colr_into_hello_avif(&untagged, b"nclx", &[0, 9, 0, 16, 0, 6, 0x80]);
    assert_eq!(crate::decode(&pq_avif).unwrap().gamut, ColorGamut::Srgb);
    let (_, _, pq_pixels) = super::rgba(&pq_avif).unwrap();
    assert_eq!(pq_pixels.len(), base_pixels.len());
    assert!(pq_pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    let pq_tf = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Pq);
    let eps: f32 = if cfg!(target_vendor = "apple") { 2.0 } else { 1.0 };
    let mut max_diff = 0u8;
    let mut sum_base_luma = 0u64;
    let mut sum_pq_luma = 0u64;
    for (idx, (bpx, ppx)) in base_pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pq_pixels.as_chunks::<4>().0)
        .enumerate()
    {
        let mut lo = [255u8; 3];
        let mut hi = [0u8; 3];
        for dr in [-eps, eps] {
            for dg in [-eps, eps] {
                for db in [-eps, eps] {
                    let mapped = pq_tf.map_rgb_to_srgb_u8([
                        (f32::from(bpx[0]) + dr) / 255.0,
                        (f32::from(bpx[1]) + dg) / 255.0,
                        (f32::from(bpx[2]) + db) / 255.0,
                    ]);
                    for c in 0..3 {
                        lo[c] = lo[c].min(mapped[c]);
                        hi[c] = hi[c].max(mapped[c]);
                    }
                }
            }
        }
        for c in 0..3 {
            let min_c = lo[c].saturating_sub(1);
            let max_c = hi[c].saturating_add(1);
            assert!(
                ppx[c] >= min_c && ppx[c] <= max_c,
                "nclx BT.2020 PQ pixel {idx} ch {c}: got {}, want {min_c}..={max_c} (base {bpx:?})",
                ppx[c]
            );
            max_diff = max_diff.max(ppx[c].abs_diff(bpx[c]));
        }
        let luma = |px: &[u8; 4]| {
            u64::from(px[0]) * 2126 + u64::from(px[1]) * 7152 + u64::from(px[2]) * 722
        };
        sum_base_luma += luma(bpx);
        sum_pq_luma += luma(ppx);
    }
    assert!(max_diff >= 16, "expected concrete PQ shift, max_diff={max_diff}");
    assert_ne!(sum_pq_luma, sum_base_luma);

    // Display P3 + BT.709 (1) normalizes transfer to sRGB while preserving Display P3 gamut.
    let p3_709 = inject_colr_into_hello_avif(&untagged, b"nclx", &[0, 12, 0, 1, 0, 6, 0x80]);
    assert_eq!(crate::decode(&p3_709).unwrap().gamut, ColorGamut::DisplayP3);
    let (_, _, p3_709_srgb) = super::rgba(&p3_709).unwrap();
    assert_ne!(p3_709_srgb, p3_srgb);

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
