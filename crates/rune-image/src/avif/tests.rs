use crate::ImageLimits;
use super::{checked_rgba_bytes, checked_rgba_bytes_raw, checked_rgba_bytes_with, is_avif, limits::{ALPHA_AUX_URN, check as check_limits, check_with as check_limits_with, inspect, too_large}};

struct BitWriter {
    bytes: Vec<u8>,
    bit_pos: usize,
}

impl BitWriter {
    fn new() -> Self { Self { bytes: Vec::new(), bit_pos: 0 } }

    fn push_bit(&mut self, bit: bool) {
        if self.bit_pos.is_multiple_of(8) { self.bytes.push(0); }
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

    fn finish(self) -> Vec<u8> { self.bytes }
}

fn obu(obu_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![(obu_type << 3) | 0x02];
    let mut len = payload.len();
    loop {
        let mut b = (len & 0x7f) as u8;
        len >>= 7;
        if len != 0 { b |= 0x80; }
        out.push(b);
        if len == 0 { break; }
    }
    out.extend_from_slice(payload);
    out
}

/// Minimal AV1 sequence header OBU with `reduced_still_picture_header = true`.
pub(super) fn seq_hdr_reduced(w: u32, h: u32, high_bit_depth: bool, monochrome: bool) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push_bits(0, 3); // seq_profile = 0 (Main)
    bw.push_bit(true); // still_picture
    bw.push_bit(true); // reduced_still_picture_header
    bw.push_bits(0, 5); // seq_level_idx[0]
    let w_bits = (32 - (w - 1).leading_zeros()).max(1) as u8;
    let h_bits = (32 - (h - 1).leading_zeros()).max(1) as u8;
    bw.push_bits(u32::from(w_bits - 1), 4);
    bw.push_bits(u32::from(h_bits - 1), 4);
    bw.push_bits(w - 1, w_bits);
    bw.push_bits(h - 1, h_bits);
    bw.push_bits(0, 3); // superblock, filter_intra, intra_edge_filter
    bw.push_bits(0, 3); // superres, cdef, restoration
    bw.push_bit(high_bit_depth);
    bw.push_bit(monochrome);
    bw.push_bit(false); // color_description_present_flag
    bw.push_bit(false); // color_range
    if !monochrome {
        bw.push_bits(0, 2); // chroma_sample_position
        bw.push_bit(false); // separate_uv_delta_q
    }
    bw.push_bit(false); // film_grain_params_present
    bw.push_bit(true); // trailing bit
    obu(1, &bw.finish())
}

/// AV1 sequence header OBU with `reduced_still_picture_header = false` and explicit bit widths.
fn seq_hdr_full(w: u32, h: u32, w_bits: u8, h_bits: u8) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push_bits(0, 3); // seq_profile = 0
    bw.push_bit(true); // still_picture
    bw.push_bit(false); // reduced_still_picture_header
    bw.push_bit(false); // timing_info_present_flag
    bw.push_bit(false); // initial_display_delay_present_flag
    bw.push_bits(0, 5); // operating_points_cnt_minus_1 = 0
    bw.push_bits(0, 12); // operating_point_idc
    bw.push_bits(0, 5); // seq_level_idx
    bw.push_bits(u32::from(w_bits - 1), 4);
    bw.push_bits(u32::from(h_bits - 1), 4);
    bw.push_bits(w - 1, w_bits);
    bw.push_bits(h - 1, h_bits);
    bw.push_bit(false); // frame_id_numbers_present_flag
    bw.push_bits(0, 3); // superblock, filter_intra, intra_edge_filter
    bw.push_bits(0, 4); // interintra, masked, warped, dual_filter
    bw.push_bit(false); // enable_order_hint
    bw.push_bit(true); // seq_choose_screen_content_tools = adaptive
    bw.push_bit(true); // seq_choose_integer_mv = adaptive
    bw.push_bits(0, 3); // superres, cdef, restoration
    bw.push_bit(false); // high_bitdepth
    bw.push_bit(false); // monochrome
    bw.push_bit(false); // color_description_present_flag
    bw.push_bit(false); // color_range
    bw.push_bits(0, 2); // chroma_sample_position
    bw.push_bit(false); // separate_uv_delta_q
    bw.push_bit(false); // film_grain_params_present
    bw.push_bit(true); // trailing bit
    obu(1, &bw.finish())
}

/// Key-frame `OBU_FRAME` header with `frame_size_override_flag = 1`.
fn frame_obu_override(w: u32, h: u32, w_bits: u8, h_bits: u8) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push_bit(false); // show_existing_frame
    bw.push_bits(0, 2); // frame_type = KEY_FRAME
    bw.push_bit(true); // show_frame (implies error_resilient = true, refresh = 0xff)
    bw.push_bit(false); // disable_cdf_update
    bw.push_bit(false); // allow_screen_content_tools
    bw.push_bit(true); // frame_size_override_flag
    bw.push_bits(w - 1, w_bits);
    bw.push_bits(h - 1, h_bits);
    bw.push_bit(false); // render_and_frame_size_different
    obu(6, &bw.finish())
}

fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + body.len());
    full.push(version);
    full.push((flags >> 16) as u8);
    full.push((flags >> 8) as u8);
    full.push(flags as u8);
    full.extend_from_slice(body);
    bmff_box(kind, &full)
}

/// An alpha item: its optional `ispe` and its bytes.
type AlphaItem<'a> = Option<(Option<(u32, u32)>, &'a [u8])>;

/// Derives a 4-byte `av1C` record from the first reduced still-picture sequence header OBU.
fn av1c_for_obus(mut obus: &[u8]) -> [u8; 4] {
    while let Some(&hdr) = obus.first() {
        obus = &obus[1..];
        if (hdr & 0x04) != 0 {
            let Some(rest) = obus.get(1..) else { break };
            obus = rest;
        }
        let size = if (hdr & 0x02) != 0 {
            let (mut n, mut shift) = (0usize, 0u32);
            loop {
                let Some(&b) = obus.first() else { return [0x81, 0x00, 0x0c, 0x00] };
                if shift >= 28 { return [0x81, 0x00, 0x0c, 0x00]; }
                obus = &obus[1..];
                n |= usize::from(b & 0x7f) << shift;
                if (b & 0x80) == 0 { break n; }
                shift += 7;
            }
        } else {
            obus.len()
        };
        let Some(p) = obus.get(..size) else { break };
        obus = &obus[size..];
        if ((hdr >> 3) & 0x0f) == 1 && p.len() >= 2 && (p[0] & 0x08) != 0 {
            let profile = p[0] >> 5;
            let level = ((p[0] & 0x07) << 2) | (p[1] >> 6);
            let read = |bit: usize| ((p.get(bit / 8).copied().unwrap_or(0) >> (7 - (bit % 8))) & 1) != 0;
            let bits_n = |off: usize| (0..4).fold(0usize, |a, i| (a << 1) | usize::from(read(off + i))) + 1;
            let off = 18 + bits_n(10) + bits_n(14) + 6;
            let high_bd = read(off);
            let twelve = profile == 2 && high_bd && read(off + 1);
            let mono = profile != 1 && read(off + 1 + usize::from(profile == 2 && high_bd));
            let (sx, sy) = if profile == 1 { (false, false) } else { (true, true) };
            let b2 = (u8::from(high_bd) << 6) | (u8::from(twelve) << 5) | (u8::from(mono) << 4)
                | (u8::from(sx) << 3) | (u8::from(sy) << 2);
            return [0x81, (profile << 5) | level, b2, 0x00];
        }
    }
    [0x81, 0x00, 0x0c, 0x00]
}

/// Builds a standards-compliant ISO-BMFF AVIF container with optional `ispe` and optional alpha item.
fn build_avif(
    ispe: Option<(u32, u32)>,
    primary_av1: &[u8],
    alpha: AlphaItem<'_>,
) -> Vec<u8> {
    build_avif_with_prem(ispe, primary_av1, alpha, false)
}

fn build_avif_with_prem(
    ispe: Option<(u32, u32)>,
    primary_av1: &[u8],
    alpha: AlphaItem<'_>,
    premultiplied: bool,
) -> Vec<u8> {
    let ftyp = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avifmiaf");
    let hdlr = full_box(b"hdlr", 0, 0, &[&0u32.to_be_bytes()[..], b"pict", &[0u8; 13]].concat());
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let infe = |id: u16| full_box(b"infe", 2, 0, &[&id.to_be_bytes()[..], &[0, 0], b"av01", &[0]].concat());
    let count: u16 = if alpha.is_some() { 2 } else { 1 };
    let mut iinf_body = [count.to_be_bytes().as_slice(), &infe(1)].concat();
    if alpha.is_some() { iinf_body.extend_from_slice(&infe(2)); }
    let iinf = full_box(b"iinf", 0, 0, &iinf_body);

    let (mut ipco_body, mut p_assocs, mut a_assocs, mut prop_idx) = (Vec::new(), Vec::new(), Vec::new(), 0u8);
    let mut add_prop = |prop: &[u8], assocs: &mut Vec<u8>, essential: bool| {
        ipco_body.extend_from_slice(prop);
        prop_idx += 1;
        assocs.push(if essential { 0x80 | prop_idx } else { prop_idx });
    };
    let ispe_box = |(w, h): (u32, u32)| full_box(b"ispe", 0, 0, &[w.to_be_bytes(), h.to_be_bytes()].concat());
    let pixi_box = |av1c: [u8; 4]| {
        let bpc = if (av1c[2] & 0x20) != 0 { 12 } else if (av1c[2] & 0x40) != 0 { 10 } else { 8 };
        if (av1c[2] & 0x10) != 0 { full_box(b"pixi", 0, 0, &[1, bpc]) } else { full_box(b"pixi", 0, 0, &[3, bpc, bpc, bpc]) }
    };
    let p_av1c = av1c_for_obus(primary_av1);
    add_prop(&bmff_box(b"av1C", &p_av1c), &mut p_assocs, true);
    if let Some(dim) = ispe { add_prop(&ispe_box(dim), &mut p_assocs, false); }
    add_prop(&pixi_box(p_av1c), &mut p_assocs, false);
    if let Some((alpha_ispe, alpha_av1)) = alpha {
        let a_av1c = av1c_for_obus(alpha_av1);
        add_prop(&bmff_box(b"av1C", &a_av1c), &mut a_assocs, true);
        if let Some(dim) = alpha_ispe { add_prop(&ispe_box(dim), &mut a_assocs, false); }
        add_prop(&pixi_box(a_av1c), &mut a_assocs, false);
        add_prop(&full_box(b"auxC", 0, 0, &[ALPHA_AUX_URN, &[0]].concat()), &mut a_assocs, true);
    }
    let mut ipma_body = u32::from(count).to_be_bytes().to_vec();
    for (id, assocs) in [(1u16, &p_assocs), (2u16, &a_assocs)].into_iter().take(usize::from(count)) {
        ipma_body.extend_from_slice(&id.to_be_bytes());
        ipma_body.push(assocs.len() as u8);
        ipma_body.extend_from_slice(assocs);
    }
    let iprp = bmff_box(b"iprp", &[bmff_box(b"ipco", &ipco_body), full_box(b"ipma", 0, 0, &ipma_body)].concat());

    let iref_ref = |kind: &[u8; 4], from: u16, to: u16| {
        bmff_box(kind, &[from.to_be_bytes(), 1u16.to_be_bytes(), to.to_be_bytes()].concat())
    };
    let iref = if alpha.is_some() {
        let mut iref_body = iref_ref(b"auxl", 2, 1);
        if premultiplied { iref_body.extend_from_slice(&iref_ref(b"prem", 1, 2)); }
        full_box(b"iref", 0, 0, &iref_body)
    } else {
        Vec::new()
    };

    let build_iloc = |primary_offset: u32, alpha_offset: u32| {
        let mut d = vec![0x44, 0x00]; // offset_size=4, length_size=4, base_offset_size=0
        d.extend_from_slice(&count.to_be_bytes());
        for (id, off, len) in [(1u16, primary_offset, primary_av1.len()), (2u16, alpha_offset, alpha.map_or(0, |(_, b)| b.len()))].into_iter().take(usize::from(count)) {
            d.extend_from_slice(&[&id.to_be_bytes()[..], &[0, 0], &1u16.to_be_bytes(), &off.to_be_bytes(), &(len as u32).to_be_bytes()].concat());
        }
        full_box(b"iloc", 0, 0, &d)
    };

    let mut mdat_body = primary_av1.to_vec();
    if let Some((_, alpha_av1)) = alpha { mdat_body.extend_from_slice(alpha_av1); }
    let mdat = bmff_box(b"mdat", &mdat_body);

    // Compute exact mdat payload offset using a placeholder iloc of the same length.
    let placeholder_iloc = build_iloc(0, 0);
    let mut meta_body = [hdlr, pitm, iinf, iprp, iref, placeholder_iloc.clone()].concat();
    let mdat_payload_offset = (ftyp.len() + 12 + meta_body.len() + 8) as u32;
    meta_body.truncate(meta_body.len() - placeholder_iloc.len());
    meta_body.extend_from_slice(&build_iloc(mdat_payload_offset, mdat_payload_offset + primary_av1.len() as u32));
    [ftyp, full_box(b"meta", 0, 0, &meta_body), mdat].concat()
}

#[test]
fn rejects_oversized_ispe_dimensions() {
    let small_seq = seq_hdr_reduced(16, 16, false, false);
    for (w, h) in [(16384, 16384), (8193, 1), (1, 8193), (0, 16), (16, 0)] {
        let avif = build_avif(Some((w, h)), &small_seq, None);
        assert!(is_avif(&avif));
        assert_eq!(check_limits(&avif), Err(too_large()), "ispe {w}x{h} must fail");
    }
}

#[test]
fn rejects_oversized_av1_bitstream_even_when_ispe_is_small_or_absent() {
    let huge_seq = seq_hdr_reduced(16384, 16384, false, false);
    let spoofed = build_avif(Some((16, 16)), &huge_seq, None);
    let no_ispe = build_avif(None, &huge_seq, None);
    assert_eq!(check_limits(&spoofed), Err(too_large()));
    assert_eq!(check_limits(&no_ispe), Err(too_large()));
}

#[test]
fn rejects_oversized_alpha_item() {
    let small = seq_hdr_reduced(16, 16, false, false);
    let huge_alpha = seq_hdr_reduced(16384, 16384, false, true);
    let by_ispe = build_avif(Some((16, 16)), &small, Some((Some((16384, 16384)), &small)));
    let by_bitstream = build_avif(Some((16, 16)), &small, Some((Some((16, 16)), &huge_alpha)));
    assert_eq!(check_limits(&by_ispe), Err(too_large()));
    assert_eq!(check_limits(&by_bitstream), Err(too_large()));
}

#[test]
fn rejects_second_sequence_header_exceeding_limits() {
    let mut obus = seq_hdr_reduced(16, 16, false, false);
    obus.extend_from_slice(&seq_hdr_reduced(16384, 16384, false, false));
    let avif = build_avif(Some((16, 16)), &obus, None);
    assert_eq!(check_limits(&avif), Err(too_large()));
}

#[test]
fn rejects_frame_size_override_exceeding_limits() {
    let mut obus = seq_hdr_full(16, 16, 14, 14);
    obus.extend_from_slice(&frame_obu_override(16384, 16, 14, 14));
    let avif = build_avif(Some((16, 16)), &obus, None);
    assert_eq!(check_limits(&avif), Err(too_large()));
}

#[test]
fn enforces_256_mib_allocation_cap_for_high_bit_depth() {
    let ok_8bit_rgba = build_avif(
        Some((8192, 8192)),
        &seq_hdr_reduced(8192, 8192, false, false),
        Some((Some((8192, 8192)), &seq_hdr_reduced(8192, 8192, false, true))),
    );
    assert_eq!(check_limits(&ok_8bit_rgba), Ok(()));

    let ok_10bit_rgba = build_avif(
        Some((4096, 4096)),
        &seq_hdr_reduced(4096, 4096, true, false),
        Some((Some((4096, 4096)), &seq_hdr_reduced(4096, 4096, true, true))),
    );
    assert_eq!(check_limits(&ok_10bit_rgba), Ok(()));

    let huge_10bit_rgb = build_avif(Some((8192, 8192)), &seq_hdr_reduced(8192, 8192, true, false), None);
    assert_eq!(check_limits(&huge_10bit_rgb), Err(too_large()));

    let huge_10bit_rgba = build_avif(
        Some((8192, 8192)),
        &seq_hdr_reduced(8192, 8192, true, false),
        Some((Some((8192, 8192)), &seq_hdr_reduced(8192, 8192, true, true))),
    );
    assert_eq!(check_limits(&huge_10bit_rgba), Err(too_large()));
}

#[test]
fn rejects_inflated_box_size_and_extent_amplification() {
    let mut bogus_box = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avif");
    bogus_box.extend_from_slice(&0x4000_0000u32.to_be_bytes());
    bogus_box.extend_from_slice(b"mdat");
    bogus_box.extend_from_slice(&[0u8; 8]);
    assert!(check_limits(&bogus_box).is_err());

    // iloc with repeated extents referencing the same mdat payload to exceed input length.
    let ftyp = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avif");
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let payload = [0u8; 64];
    let mdat = bmff_box(b"mdat", &payload);
    let mut iloc_d = vec![0x44, 0x00, 0, 1, 0, 1, 0, 0, 0, 32];
    let offset_placeholder = 0u32;
    for _ in 0..32 {
        iloc_d.extend_from_slice(&offset_placeholder.to_be_bytes());
        iloc_d.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    }
    let meta_placeholder = full_box(b"meta", 0, 0, &[pitm.clone(), full_box(b"iloc", 0, 0, &iloc_d)].concat());
    let mdat_offset = (ftyp.len() + meta_placeholder.len() + 8) as u32;
    for i in 0..32 {
        let pos = 10 + i * 8;
        iloc_d[pos..pos + 4].copy_from_slice(&mdat_offset.to_be_bytes());
    }
    let meta = full_box(b"meta", 0, 0, &[pitm, full_box(b"iloc", 0, 0, &iloc_d)].concat());
    let mut amplified = ftyp;
    amplified.extend_from_slice(&meta);
    amplified.extend_from_slice(&mdat);
    assert_eq!(check_limits(&amplified), Err(too_large()));
}

#[test]
fn checked_rgba_bytes_enforces_dimensions_allocation_and_overflow() {
    for (w, h) in [
        (0, 0),
        (0, 16),
        (16, 0),
        (crate::MAX_SIDE as usize + 1, 1),
        (1, crate::MAX_SIDE as usize + 1),
        (16384, 16384),
        (usize::MAX, 1),
        (1, usize::MAX),
        (usize::MAX, usize::MAX),
    ] {
        assert_eq!(checked_rgba_bytes(w, h), Err(too_large()), "{w}x{h} must fail");
    }

    assert_eq!(checked_rgba_bytes(1, 1), Ok((1, 1, 4)));
    assert_eq!(checked_rgba_bytes(320, 240), Ok((320, 240, 320 * 240 * 4)));
    assert_eq!(
        checked_rgba_bytes(crate::MAX_SIDE as usize, crate::MAX_SIDE as usize),
        Ok((crate::MAX_SIDE, crate::MAX_SIDE, crate::MAX_ALLOC as usize)),
    );

    // Byte-budget and pixel-budget enforcement independent of MAX_SIDE.
    let lim_exact = ImageLimits::new().with_max_side(128).with_max_alloc(64 * 64 * 4);
    assert_eq!(checked_rgba_bytes_with(64, 64, lim_exact), Ok((64, 64, 64 * 64 * 4)));
    assert_eq!(checked_rgba_bytes_with(64, 64, lim_exact.with_max_alloc(64 * 64 * 4 - 1)), Err(too_large()));
    assert_eq!(checked_rgba_bytes_with(64, 64, ImageLimits::new().with_max_pixels(64 * 64 - 1)), Err(too_large()));
    assert_eq!(checked_rgba_bytes_with(4096, 4096, ImageLimits::new().with_max_alloc(64 * 1024 * 1024 - 1)), Err(too_large()));

    // Checked multiplication overflow does not wrap.
    assert_eq!(checked_rgba_bytes_raw(u32::MAX as usize, u32::MAX as usize, u32::MAX, u64::MAX, u64::MAX), Err(too_large()));
    assert_eq!(checked_rgba_bytes_raw(1usize << 31, 1usize << 31, u32::MAX, u64::MAX, u64::MAX), Err(too_large()));
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn rgba_rejects_oversized_avif_before_decoding() {
    let huge_seq = seq_hdr_reduced(16384, 16384, false, false);
    let oversized_ispe = build_avif(Some((16384, 16384)), &huge_seq, None);
    let spoofed_ispe = build_avif(Some((16, 16)), &huge_seq, None);
    assert_eq!(super::rgba(&oversized_ispe), Err(too_large()));
    assert_eq!(super::rgba(&spoofed_ispe), Err(too_large()));
    assert_eq!(super::super::decode(&oversized_ispe).err(), Some(too_large()));
    assert_eq!(super::super::decode(&spoofed_ispe).err(), Some(too_large()));
}

#[test]
fn preflight_enforces_caller_supplied_image_limits() {
    let seq = seq_hdr_reduced(64, 32, false, false);
    let avif = build_avif(Some((64, 32)), &seq, None);
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_side(64)), Ok(()));
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_side(63)), Err(too_large()));
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_pixels(64 * 32)), Ok(()));
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_pixels(64 * 32 - 1)), Err(too_large()));
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_alloc(64 * 32 * 4)), Ok(()));
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_alloc(64 * 32 * 4 - 1)), Err(too_large()));
    assert_eq!(check_limits_with(&avif, ImageLimits::new().with_max_pixels(0)), Err(too_large()));
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(super) fn try_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    match super::rgba(bytes) {
        Ok(decoded) => Some(decoded),
        Err(err) if super::is_codec_unavailable(&err) => None,
        Err(err) => panic!("unexpected AVIF decode error: {err}"),
    }
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn avif_enforces_frame_size_limit_and_conversion_budget() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../www/public/img/hello-320.avif");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(check_limits(&bytes), Ok(()));

    // Zero pixel budgets are always rejected before invoking any OS or runtime decoder.
    assert_eq!(super::codec::decode_avif(&bytes, ImageLimits::new().with_max_pixels(0), false), Err(too_large()));
    assert_eq!(super::codec::decode_avif(&bytes, ImageLimits::new().with_max_side(0), false), Err(too_large()));
    assert_eq!(super::codec::decode_avif(&bytes, ImageLimits::new().with_max_alloc(3), false), Err(too_large()));

    let Some((w, h, pixels)) = try_rgba(&bytes) else {
        return;
    };
    assert!(w > 0 && h > 0);
    let total_px = u64::from(w) * u64::from(h);
    let expected_bytes = w as usize * h as usize * 4;
    assert_eq!(pixels.len(), expected_bytes);
    assert_eq!(pixels.capacity(), expected_bytes, "RGBA conversion buffer should pre-allocate exact capacity");
    assert!(pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255), "opaque AVIF must decode with alpha = 255");

    let exact_px = ImageLimits::new().with_max_pixels(total_px);
    #[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
    if super::codec::dav1d_available() {
        // Extract the raw AV1 primary bitstream and invoke libdav1d directly (bypassing ISO-BMFF/AV1
        // preflight) to prove `Dav1dSettings::frame_size_limit` rejects oversized frames in-decoder.
        let parsed = rune_avif_parse::read_avif(&bytes).unwrap();
        let av1 = &parsed.primary_item;
        let (dw, dh, dpixels) = super::codec::decode_av1_frame_with_limit(av1, exact_px).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(dpixels, pixels);
        assert_eq!(dpixels.capacity(), expected_bytes);

        assert_eq!(super::codec::decode_av1_frame_with_limit(av1, ImageLimits::new().with_max_pixels(total_px - 1)), Err(too_large()));
        assert_eq!(super::codec::decode_av1_frame_with_limit(av1, ImageLimits::new().with_max_pixels(0)), Err(too_large()));
        assert_eq!(super::codec::decode_av1_frame_with_limit(av1, ImageLimits::new().with_max_side(0)), Err(too_large()));
        assert_eq!(super::codec::decode_av1_frame_with_limit(av1, ImageLimits::new().with_max_alloc(3)), Err(too_large()));
        assert_eq!(super::codec::decode_av1_frame_with_limit(av1, ImageLimits::new().with_max_alloc(expected_bytes as u64 - 1)), Err(too_large()));
    }

    // Tighter side cap rejects even when bypassing preflight via `decode_avif`.
    let tighter_side = ImageLimits::new().with_max_side(w.max(h) - 1);
    assert_eq!(super::codec::decode_avif(&bytes, tighter_side, false), Err(too_large()));

    // End-to-end through ImageCache::load_with_limits and load_scaled_with_limits, including
    // cache-key isolation between tighter preview limits and full-budget loads.
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let rejected = cache.load_with_limits(bytes.clone(), ImageLimits::new().with_max_pixels(total_px - 1));
    assert_eq!(rejected.wait(), Err(&too_large()));
    let accepted = cache.load_with_limits(bytes.clone(), exact_px);
    assert_eq!(accepted.wait(), Ok([w, h]));
    let full = cache.load(bytes.clone());
    assert_eq!(full.wait(), Ok([w, h]));

    let scaled_rejected = cache.load_scaled_with_limits(bytes.clone(), 64.0, 1.0, ImageLimits::new().with_max_side(w.max(h) - 1));
    assert_eq!(scaled_rejected.wait(), Err(&too_large()));
    let scaled_ok = cache.load_scaled_with_limits(bytes, 64.0, 1.0, exact_px);
    let [sw, sh] = scaled_ok.wait().unwrap();
    assert!(sw <= 64 && sh <= 64 && sw > 0 && sh > 0);
}

/// Builds a minimal AVIF container with arbitrary `colr` boxes associated to given item IDs.
pub(super) fn build_avif_with_colr(colr_entries: &[(u16, &[u8])]) -> Vec<u8> {
    let ftyp = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avif");
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let primary_av1 = seq_hdr_reduced(16, 16, false, false);

    let mut infe1 = Vec::new();
    infe1.extend_from_slice(&1u16.to_be_bytes());
    infe1.extend_from_slice(&0u16.to_be_bytes());
    infe1.extend_from_slice(b"av01");
    infe1.push(0);
    let mut iinf_body = Vec::new();
    iinf_body.extend_from_slice(&1u16.to_be_bytes());
    iinf_body.extend_from_slice(&full_box(b"infe", 2, 0, &infe1));
    let iinf = full_box(b"iinf", 0, 0, &iinf_body);

    let mut ipco_body = Vec::new();
    let mut assocs: Vec<(u16, u8)> = Vec::new();
    let mut ispe_d = Vec::new();
    ispe_d.extend_from_slice(&16u32.to_be_bytes());
    ispe_d.extend_from_slice(&16u32.to_be_bytes());
    ipco_body.extend_from_slice(&full_box(b"ispe", 0, 0, &ispe_d));
    assocs.push((1, 1));
    let mut prop_idx = 1u8;
    for &(item_id, colr_body) in colr_entries {
        ipco_body.extend_from_slice(&bmff_box(b"colr", colr_body));
        prop_idx += 1;
        assocs.push((item_id, prop_idx));
    }
    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&(assocs.len() as u32).to_be_bytes());
    for (item_id, idx) in assocs {
        ipma_body.extend_from_slice(&item_id.to_be_bytes());
        ipma_body.push(1);
        ipma_body.push(idx);
    }
    let mut iprp_body = bmff_box(b"ipco", &ipco_body);
    iprp_body.extend_from_slice(&full_box(b"ipma", 0, 0, &ipma_body));
    let iprp = bmff_box(b"iprp", &iprp_body);

    let build_iloc = |offset: u32| {
        let mut d = vec![0x44, 0x00];
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&0u16.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&offset.to_be_bytes());
        d.extend_from_slice(&(primary_av1.len() as u32).to_be_bytes());
        full_box(b"iloc", 0, 0, &d)
    };
    let mdat = bmff_box(b"mdat", &primary_av1);
    let placeholder_iloc = build_iloc(0);
    let mut meta_body = [pitm, iinf, iprp, placeholder_iloc.clone()].concat();
    let mdat_payload_offset = (ftyp.len() + 12 + meta_body.len() + 8) as u32;
    meta_body.truncate(meta_body.len() - placeholder_iloc.len());
    meta_body.extend_from_slice(&build_iloc(mdat_payload_offset));
    let meta = full_box(b"meta", 0, 0, &meta_body);

    [ftyp, meta, mdat].concat()
}

#[test]
fn avif_inspect_extracts_primary_colr_prof_and_ricc_profiles() {
    let sample_icc = b"sample-icc-payload";
    let prof_body = [b"prof".as_slice(), sample_icc].concat();
    let ricc_body = [b"rICC".as_slice(), sample_icc].concat();
    let nclx_body = [b"nclx".as_slice(), &[0, 1, 0, 13, 0, 1, 0x80]].concat();

    // Primary item with prof.
    assert_eq!(inspect(&build_avif_with_colr(&[(1, &prof_body)])), Ok(Some(sample_icc.as_slice())));
    // Primary item with rICC.
    assert_eq!(inspect(&build_avif_with_colr(&[(1, &ricc_body)])), Ok(Some(sample_icc.as_slice())));
    // nclx only returns None.
    assert_eq!(inspect(&build_avif_with_colr(&[(1, &nclx_body)])), Ok(None));
    // nclx alongside prof still returns prof.
    assert_eq!(inspect(&build_avif_with_colr(&[(1, &nclx_body), (1, &prof_body)])), Ok(Some(sample_icc.as_slice())));
    // colr on a non-primary item is ignored for the primary item.
    assert_eq!(inspect(&build_avif_with_colr(&[(2, &prof_body)])), Ok(None));
    // Empty or truncated colr box is ignored cleanly without failing validation.
    assert_eq!(inspect(&build_avif_with_colr(&[(1, b"prof")])), Ok(None));
    assert_eq!(inspect(&build_avif_with_colr(&[(1, b"pr")])), Ok(None));
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(super) fn inject_colr_into_hello_avif(orig: &[u8], fourcc: &[u8; 4], icc: &[u8]) -> Vec<u8> {
    let u32_be = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap()) as usize;
    let ftyp_len = u32_be(&orig[0..4]);
    let meta_start = ftyp_len;
    let meta_len = u32_be(&orig[meta_start..meta_start + 4]);
    let mdat = &orig[meta_start + meta_len..];

    let colr = bmff_box(b"colr", &[&fourcc[..], icc].concat());
    let mut new_meta_children = Vec::new();
    let mut iloc_pos_in_children = None;
    let mut pos = meta_start + 12;
    let meta_end = meta_start + meta_len;
    while pos < meta_end {
        let len = u32_be(&orig[pos..pos + 4]);
        let kind = &orig[pos + 4..pos + 8];
        let raw_box = &orig[pos..pos + len];
        if kind == b"iloc" {
            iloc_pos_in_children = Some(new_meta_children.len());
            new_meta_children.extend_from_slice(raw_box);
        } else if kind == b"iprp" {
            let mut iprp_children = Vec::new();
            let mut ipos = pos + 8;
            let mut prop_count = 0u8;
            while ipos < pos + len {
                let ilen = u32_be(&orig[ipos..ipos + 4]);
                let ikind = &orig[ipos + 4..ipos + 8];
                if ikind == b"ipco" {
                    let mut ppos = ipos + 8;
                    while ppos < ipos + ilen {
                        ppos += u32_be(&orig[ppos..ppos + 4]);
                        prop_count += 1;
                    }
                    let mut ipco_body = orig[ipos + 8..ipos + ilen].to_vec();
                    ipco_body.extend_from_slice(&colr);
                    prop_count += 1;
                    iprp_children.extend_from_slice(&bmff_box(b"ipco", &ipco_body));
                } else if ikind == b"ipma" {
                    // Version 0, flags 0: append prop_count to primary item 1's associations.
                    let ipma_body = &orig[ipos + 12..ipos + ilen];
                    let entry_count = u32_be(&ipma_body[0..4]);
                    let mut out_ipma = ipma_body[0..4].to_vec();
                    let mut epos = 4;
                    for _ in 0..entry_count {
                        let item_id = u16::from_be_bytes(ipma_body[epos..epos + 2].try_into().unwrap());
                        let count = ipma_body[epos + 2];
                        let assoc_slice = &ipma_body[epos + 3..epos + 3 + usize::from(count)];
                        out_ipma.extend_from_slice(&item_id.to_be_bytes());
                        if item_id == 1 {
                            out_ipma.push(count + 1);
                            out_ipma.extend_from_slice(assoc_slice);
                            out_ipma.push(prop_count);
                        } else {
                            out_ipma.push(count);
                            out_ipma.extend_from_slice(assoc_slice);
                        }
                        epos += 3 + usize::from(count);
                    }
                    iprp_children.extend_from_slice(&full_box(b"ipma", 0, 0, &out_ipma));
                } else {
                    iprp_children.extend_from_slice(&orig[ipos..ipos + ilen]);
                }
                ipos += ilen;
            }
            new_meta_children.extend_from_slice(&bmff_box(b"iprp", &iprp_children));
        } else {
            new_meta_children.extend_from_slice(raw_box);
        }
        pos += len;
    }

    // Shift iloc base_offsets by the exact delta in meta box size.
    let delta = (12 + new_meta_children.len() - meta_len) as u32;
    let iloc_off = iloc_pos_in_children.unwrap();
    let iloc_len = u32_be(&new_meta_children[iloc_off..iloc_off + 4]);
    let item_count = u16::from_be_bytes(new_meta_children[iloc_off + 14..iloc_off + 16].try_into().unwrap());
    let mut cursor = iloc_off + 16;
    for _ in 0..item_count {
        // v0 with offset_size=4, length_size=4, base_offset_size=4:
        // item_id(2), data_ref(2), base_offset(4), extent_count(2), extents(extent_count * 8).
        let base_pos = cursor + 4;
        let old_base = u32::from_be_bytes(new_meta_children[base_pos..base_pos + 4].try_into().unwrap());
        new_meta_children[base_pos..base_pos + 4].copy_from_slice(&(old_base + delta).to_be_bytes());
        let ext_count = u16::from_be_bytes(new_meta_children[cursor + 8..cursor + 10].try_into().unwrap()) as usize;
        cursor += 10 + ext_count * 8;
    }
    assert_eq!(cursor, iloc_off + iloc_len);

    let new_meta = full_box(b"meta", 0, 0, &new_meta_children);
    [&orig[..ftyp_len], &new_meta, mdat].concat()
}

#[cfg(all(feature = "avif", feature = "icc", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn avif_rgba_converts_display_p3_colr_prof_and_ricc_and_falls_back_on_srgb_or_corrupt() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../www/public/img/hello-320.avif");
    let untagged = std::fs::read(&path).unwrap();
    let Some((w, h, base_pixels)) = try_rgba(&untagged) else {
        return;
    };

    let tol: u8 = if cfg!(target_vendor = "apple") { 1 } else { 0 };
    let assert_close = |got: &[u8], want: &[u8], label: &str| {
        assert_eq!(got.len(), want.len(), "{label}: length mismatch");
        if tol == 0 {
            assert_eq!(got, want, "{label}");
        } else {
            for (i, (&g, &e)) in got.iter().zip(want).enumerate() {
                assert!(g.abs_diff(e) <= tol, "{label}: byte {i} got {g}, expected {e} (tol {tol})");
            }
        }
    };

    let p3_icc = crate::test_fixtures::icc_display_p3();
    let mut expected = base_pixels.clone();
    crate::icc::convert_rgba_to_srgb(Some(&p3_icc), &mut expected);
    assert_ne!(expected, base_pixels, "hello-320.avif must have non-grey pixels that shift under Display P3");

    for fourcc in [b"prof", b"rICC"] {
        let tagged = inject_colr_into_hello_avif(&untagged, fourcc, &p3_icc);
        assert_eq!(inspect(&tagged), Ok(Some(p3_icc.as_slice())));
        let (tw, th, tpixels) = super::rgba(&tagged).unwrap();
        assert_eq!((tw, th), (w, h));
        assert_close(&tpixels, &expected, std::str::from_utf8(fourcc).unwrap());
    }

    // sRGB-tagged AVIF stays byte-identical (or within <= 1 LSB under Apple ColorSync) to untagged.
    let srgb_icc = crate::test_fixtures::icc_srgb();
    let srgb_avif = inject_colr_into_hello_avif(&untagged, b"rICC", &srgb_icc);
    assert_close(&super::rgba(&srgb_avif).unwrap().2, &base_pixels, "sRGB rICC");

    // Corrupt ICC profile in colr does not fail decode and leaves pixels unchanged.
    let corrupt_avif = inject_colr_into_hello_avif(&untagged, b"prof", b"corrupt-icc-data");
    assert_close(&super::rgba(&corrupt_avif).unwrap().2, &base_pixels, "corrupt prof");
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn avif_rgba_decodes_real_alpha_plane_and_enforces_budget_on_alpha_too() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../www/public/img/hello-320.avif");
    let orig = std::fs::read(&path).unwrap();
    let Some((w, h, base_pixels)) = try_rgba(&orig) else {
        return;
    };

    // Reuse hello-320.avif's real AV1 bitstream as both primary and auxiliary alpha items.
    let parsed = rune_avif_parse::read_avif(&orig).unwrap();
    let av1 = &parsed.primary_item;
    let with_alpha = build_avif(Some((w, h)), av1, Some((Some((w, h)), av1)));

    let (aw, ah, alpha_pixels) = super::rgba(&with_alpha).unwrap();
    assert_eq!((aw, ah), (w, h));
    assert_eq!(alpha_pixels.len(), base_pixels.len());
    // RGB channels match the opaque decode; alpha channel now carries the decoded luma plane.
    assert!(alpha_pixels.as_chunks::<4>().0.iter().any(|px| px[3] != 255), "alpha plane must populate pixel alpha");
    for (orig_px, alpha_px) in base_pixels.as_chunks::<4>().0.iter().zip(alpha_pixels.as_chunks::<4>().0) {
        #[cfg(target_vendor = "apple")]
        {
            let a = u16::from(alpha_px[3]);
            if a == 0 {
                assert_eq!(&alpha_px[..3], &[0, 0, 0]);
            } else if a == 255 {
                for c in 0..3 {
                    assert!(alpha_px[c].abs_diff(orig_px[c]) <= 1, "c={c}");
                }
            } else {
                // CGBitmapContext renders premultiplied RGBA8 before unpremultiplying.
                for c in 0..3 {
                    let got_p = ((u16::from(alpha_px[c]) * a + 127) / 255) as u8;
                    let want_p = ((u16::from(orig_px[c]) * a + 127) / 255) as u8;
                    assert!(got_p.abs_diff(want_p) <= 1, "c={c}, a={a}");
                }
            }
        }
        #[cfg(not(target_vendor = "apple"))]
        assert_eq!(&orig_px[..3], &alpha_px[..3]);
    }

    // Tighter pixel budget rejects the alpha AVIF inside the native decoder too.
    let too_tight = ImageLimits::new().with_max_pixels(u64::from(w) * u64::from(h) - 1);
    assert_eq!(super::codec::decode_avif(&with_alpha, too_tight, false), Err(too_large()));
}

#[test]
fn avif_brand_sniffing_includes_compatible_brands() {
    // The AVIF spec names the format by major or compatible brand, and Chrome's sniffer reads
    // the first 32 compatible brands; a `mif1` major with `avif` compatible is a still AVIF.
    let small = seq_hdr_reduced(16, 16, false, false);
    let avif = build_avif(Some((16, 16)), &small, None);
    let mut compatible_major = avif.clone();
    compatible_major[8..12].copy_from_slice(b"mif1");
    assert!(is_avif(&compatible_major), "a compatible avif brand is still AVIF");
    let mut compatible_major_avis = avif.clone();
    compatible_major_avis[8..12].copy_from_slice(b"mif1");
    compatible_major_avis[16..20].copy_from_slice(b"avis");
    assert!(is_avif(&compatible_major_avis));

    // Brand 33 is past Chromium's 32-brand window, and brands past the box's declared size are
    // not part of the box at all.
    let mut body = b"mif1".to_vec();
    body.extend_from_slice(&[0, 0, 0, 0]);
    body.extend_from_slice(&b"mif1".repeat(32));
    body.extend_from_slice(b"avif");
    let mut beyond = bmff_box(b"ftyp", &body);
    assert!(!is_avif(&beyond));
    beyond[0..4].copy_from_slice(&(8u32 + 8 + 32 * 4).to_be_bytes());
    assert!(!is_avif(&beyond), "the ftyp's declared size bounds its brands");

    // `avis` wins over `avif`: an image sequence is not a still, even with `avif` major brand.
    let sequence = bmff_box(b"ftyp", b"mif1\0\0\0\0avifavis");
    assert!(is_avif(&sequence));
    assert!(check_limits(&sequence).is_err(), "an image sequence stays refused");
    let mut avif_with_compat_avis = avif.clone();
    avif_with_compat_avis[16..20].copy_from_slice(b"avis");
    assert_eq!(check_limits(&avif_with_compat_avis).err().map(|e| e.0.contains("animated")), Some(true));
    #[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
    assert_eq!(super::rgba(&avif_with_compat_avis).err().map(|e| e.0.contains("animated")), Some(true));
}

#[test]
fn rejects_high_bit_depth_alpha_budgeted_by_the_planes_it_allocates() {
    // An alpha item is coded monochrome, but a malformed one can declare 4:2:0/4:2:2/4:4:4:
    // the AV1 decoder then allocates three 16-bit planes (6 B/px), not the 2 B/px its samples suggest.
    // 8192x8192 passes at the RGBA budget (4 B/px) and at 2 B/px, but not at 6 B/px.
    let primary = seq_hdr_reduced(8192, 8192, false, false);
    let alpha_444 = seq_hdr_reduced(8192, 8192, true, false);
    let oversized = build_avif(Some((8192, 8192)), &primary, Some((Some((8192, 8192)), &alpha_444)));
    assert_eq!(check_limits(&oversized), Err(too_large()));

    // The same alpha at a size whose three planes fit stays accepted.
    let primary = seq_hdr_reduced(4096, 4096, false, false);
    let alpha_444 = seq_hdr_reduced(4096, 4096, true, false);
    let fits = build_avif(Some((4096, 4096)), &primary, Some((Some((4096, 4096)), &alpha_444)));
    assert_eq!(check_limits(&fits), Ok(()));

    // A monochrome alpha plane is one sample a pixel, so the full size still fits.
    let primary = seq_hdr_reduced(8192, 8192, false, false);
    let alpha_mono = seq_hdr_reduced(8192, 8192, false, true);
    let mono = build_avif(Some((8192, 8192)), &primary, Some((Some((8192, 8192)), &alpha_mono)));
    assert_eq!(check_limits(&mono), Ok(()));
}

#[test]
fn avif_container_probing_works_without_decoder() {
    let seq = seq_hdr_reduced(64, 32, false, false);
    let avif = build_avif(Some((64, 32)), &seq, None);
    assert!(is_avif(&avif));
    assert_eq!(super::dimensions_with_limits(&avif, ImageLimits::new()), Ok((64, 32)));
    assert_eq!(super::upright_size(&avif, 64, 32), Some([64, 32]));
    let (info, format) = crate::probe_raster_with_format(&avif, ImageLimits::new()).unwrap();
    assert_eq!(format, crate::RasterFormat::Avif);
    assert_eq!(info, crate::RasterInfo { encoded_size: [64, 32], upright_size: Some([64, 32]) });
}

#[cfg(all(feature = "avif", target_arch = "arm"))]
#[test]
fn avif_decode_returns_unsupported_error_on_32bit_arm() {
    let seq = seq_hdr_reduced(16, 16, false, false);
    let avif = build_avif(Some((16, 16)), &seq, None);
    let err = super::rgba(&avif).unwrap_err();
    assert!(err.0.contains("32-bit ARM"), "unexpected error: {err}");
}

#[test]
fn unpremultiply_row_zeros_transparent_rgb_rounds_translucent_and_never_overflows() {
    let mut row = vec![
        200, 150, 100, 0,   // transparent: zero RGB
        12, 34, 56, 255,    // opaque: unchanged
        1, 0, 2, 2,         // (255+1)/2=128, 0, 255
        64, 1, 128, 128,    // 128, 2, 255
        1, 2, 3, 100,       // 3, 5, 8
        127, 254, 255, 254, // 128, 255, clamped 255 (max u16 numerator 65152)
        255, 1, 0, 1,       // clamped 255, 255, 0
        0xaa, 0xbb, 0xcc,   // trailing partial pixel: untouched
    ];
    super::unpremultiply_row(&mut row);
    assert_eq!(
        row,
        vec![
            0, 0, 0, 0,
            12, 34, 56, 255,
            128, 0, 255, 2,
            128, 2, 255, 128,
            3, 5, 8, 100,
            128, 255, 255, 254,
            255, 255, 0, 1,
            0xaa, 0xbb, 0xcc,
        ],
    );

    let mut empty = Vec::new();
    super::unpremultiply_row(&mut empty);
    assert!(empty.is_empty());

    // Exhaustively match widened u32 arithmetic across every (channel, alpha) pair.
    for a in 0u8..=255 {
        for c in 0u8..=255 {
            let mut px = [c, c, c, a];
            super::unpremultiply_row(&mut px);
            let want = match a {
                0 => 0,
                255 => c,
                _ => ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
            };
            assert_eq!(px, [want, want, want, a], "c={c}, a={a}");
        }
    }
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn prem_avif_container_unpremultiplies_and_zeros_transparent_rgb_end_to_end() {
    // Pair two matching 560x359 full-range BT.601 AV1 frames so the alpha plane covers both
    // `a == 0` pixels (under nonzero RGB) and translucent pixels where rounding differs from truncation.
    let img_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../www/public/img");
    let color_orig = std::fs::read(img_dir.join("opencode-home-560.avif")).unwrap();
    let alpha_orig = std::fs::read(img_dir.join("opencode-streaming-560.avif")).unwrap();
    let Some((w, h, opaque)) = try_rgba(&color_orig) else {
        return;
    };
    let parsed_color = rune_avif_parse::read_avif(&color_orig).unwrap();
    let parsed_alpha = rune_avif_parse::read_avif(&alpha_orig).unwrap();
    let alpha = Some((Some((w, h)), parsed_alpha.primary_item.as_slice()));

    let straight_avif = build_avif_with_prem(Some((w, h)), &parsed_color.primary_item, alpha, false);
    let prem_avif = build_avif_with_prem(Some((w, h)), &parsed_color.primary_item, alpha, true);
    assert!(!rune_avif_parse::read_avif(&straight_avif).unwrap().premultiplied_alpha);
    assert!(rune_avif_parse::read_avif(&prem_avif).unwrap().premultiplied_alpha);

    let (sw, sh, straight) = super::rgba(&straight_avif).unwrap();
    let (pw, ph, prem) = super::rgba(&prem_avif).unwrap();
    assert_eq!((sw, sh), (w, h));
    assert_eq!((pw, ph), (w, h));

    let mut saw_zero_alpha_nonzero_rgb = false;
    let mut saw_translucent_rounding_diff = false;
    let reference = if cfg!(target_vendor = "apple") { &opaque } else { &straight };
    for ((s, r), p) in straight.as_chunks::<4>().0.iter().zip(reference.as_chunks::<4>().0).zip(prem.as_chunks::<4>().0) {
        let a = s[3];
        if cfg!(target_vendor = "apple") {
            assert!(p[3].abs_diff(a) <= 1);
        } else {
            assert_eq!(p[3], a);
        }
        if a == 0 {
            if r[0] != 0 || r[1] != 0 || r[2] != 0 {
                saw_zero_alpha_nonzero_rgb = true;
            }
            if p[3] == 0 {
                assert_eq!(&p[..3], &[0, 0, 0], "prem decode must zero RGB when alpha is 0");
            }
        } else if a < 255 {
            let a32 = u32::from(a);
            for c in 0..3 {
                let trunc = (u32::from(r[c]) * 255 / a32).min(255) as u8;
                let round = ((u32::from(r[c]) * 255 + a32 / 2) / a32).min(255) as u8;
                if trunc != round {
                    saw_translucent_rounding_diff = true;
                }
                if cfg!(target_vendor = "apple") {
                    let got_p = ((u32::from(p[c]) * a32 + 127) / 255) as u8;
                    assert!(got_p.abs_diff(r[c].min(a)) <= 1, "c={c}, r={}, a={a}", r[c]);
                } else {
                    assert_eq!(p[c], round, "c={c}, s={}, a={a}", r[c]);
                }
            }
        } else if cfg!(target_vendor = "apple") {
            for c in 0..3 {
                assert!(p[c].abs_diff(r[c]) <= 1, "c={c}");
            }
        } else {
            assert_eq!(&p[..3], &r[..3]);
        }
    }
    assert!(saw_zero_alpha_nonzero_rgb, "fixture must exercise transparent pixels with nonzero RGB");
    assert!(saw_translucent_rounding_diff, "fixture must exercise translucent rounding vs truncation");
}

#[test]
fn apple_hdr_f32_strip_math_clears_reused_rows_and_checks_budget() {
    const STRIP_ROWS: usize = 64;
    for height in [1usize, 2, 63, 64, 65, 100, 128, 129, 200, 2160, 8192] {
        let strip_cap = height.min(STRIP_ROWS);
        let mut strip = vec![0u32; strip_cap];
        let mut out = Vec::with_capacity(height);
        let mut y0 = 0usize;
        while y0 < height {
            let band_h = (height - y0).min(strip_cap);
            if y0 > 0 {
                strip[..band_h].fill(0);
            }
            let origin_y = band_h as isize + y0 as isize - height as isize;
            assert!(origin_y <= 0, "height={height} y0={y0}");
            for (r, slot) in strip[..band_h].iter_mut().enumerate() {
                let y_img = r as isize + origin_y + height as isize - band_h as isize;
                assert!((0..height as isize).contains(&y_img));
                if y_img % 5 != 0 {
                    *slot = y_img as u32 + 1;
                }
            }
            out.extend_from_slice(&strip[..band_h]);
            y0 += band_h;
        }
        let want: Vec<u32> = (0..height).map(|y| if y % 5 == 0 { 0 } else { y as u32 + 1 }).collect();
        assert_eq!(out, want, "height={height}");
    }
    let fits = |w: u64, h: u64| w * h.min(STRIP_ROWS as u64) * 16 + w * h * 4 <= crate::MAX_ALLOC;
    assert!(fits(3840, 2160) && fits(4000, 3000) && fits(4500, 3000) && fits(8192, 7936));
    assert!(!fits(8192, 8192));
}
