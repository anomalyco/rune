use crate::{ImageLimits, RasterFormat, RasterInfo, probe_raster, probe_raster_with_format};

use super::orientation::{
    AvifOrientation, MAX_ASSOCIATIONS, MAX_BOXES, MAX_PROPERTIES, parse_orientation,
};

impl AvifOrientation {
    const fn swaps_axes(self) -> bool {
        use crate::decode::orient::Orientation;
        matches!(
            self.to_image_orientation(),
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        )
    }

    const fn upright_dimensions(self, w: u32, h: u32) -> [u32; 2] {
        if self.swaps_axes() { [h, w] } else { [w, h] }
    }
}

fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn bmff_wide_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(&((16 + body.len()) as u64).to_be_bytes());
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

fn av1_reduced_seq_hdr(w: u32, h: u32) -> Vec<u8> {
    let mut bits = Vec::new();
    let mut push = |val: u32, n: u8| {
        for shift in (0..n).rev() {
            bits.push(((val >> shift) & 1) as u8);
        }
    };
    push(0, 3); // seq_profile = 0 (Main)
    push(1, 1); // still_picture
    push(1, 1); // reduced_still_picture_header
    push(0, 5); // seq_level_idx[0]
    let w_bits = (32 - (w - 1).leading_zeros()).max(1) as u8;
    let h_bits = (32 - (h - 1).leading_zeros()).max(1) as u8;
    push(u32::from(w_bits - 1), 4);
    push(u32::from(h_bits - 1), 4);
    push(w - 1, w_bits);
    push(h - 1, h_bits);
    push(0, 3); // superblock, filter_intra, intra_edge_filter
    push(0, 3); // superres, cdef, restoration
    push(0, 1); // high_bitdepth
    push(0, 1); // monochrome
    push(0, 1); // color_description_present_flag
    push(0, 1); // color_range
    push(0, 2); // chroma_sample_position
    push(0, 1); // separate_uv_delta_q
    push(0, 1); // film_grain_params_present
    push(1, 1); // trailing bit
    let mut payload = vec![0u8; bits.len().div_ceil(8)];
    for (i, &bit) in bits.iter().enumerate() {
        payload[i / 8] |= bit << (7 - (i % 8));
    }
    let mut obu = vec![(1u8 << 3) | 0x02, payload.len() as u8];
    obu.extend_from_slice(&payload);
    obu
}

/// Builds a valid minimal AVIF still with primary item `ispe(w, h)` and ordered transformative
/// properties (`b"irot"` or `b"imir"` with their 1-byte payloads) associated in `ipma` order.
fn build_avif_with_transforms(w: u32, h: u32, transforms: &[(&[u8; 4], u8)]) -> Vec<u8> {
    let av1 = av1_reduced_seq_hdr(w, h);
    let ftyp = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avif");
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());

    let mut ispe_body = Vec::with_capacity(8);
    ispe_body.extend_from_slice(&w.to_be_bytes());
    ispe_body.extend_from_slice(&h.to_be_bytes());
    let mut ipco_body = full_box(b"ispe", 0, 0, &ispe_body);
    let mut assoc_bytes = vec![1u8]; // property 1 = ispe (non-essential)
    for (i, &(kind, val)) in transforms.iter().enumerate() {
        ipco_body.extend_from_slice(&bmff_box(kind, &[val]));
        // Mark transformative properties essential (bit 7 = 1), matching ISO/IEC 23008-12.
        assoc_bytes.push(0x80 | ((i + 2) as u8));
    }
    let ipco = bmff_box(b"ipco", &ipco_body);

    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&1u32.to_be_bytes()); // entry_count = 1
    ipma_body.extend_from_slice(&1u16.to_be_bytes()); // item_id = 1
    ipma_body.push(assoc_bytes.len() as u8);
    ipma_body.extend_from_slice(&assoc_bytes);
    let ipma = full_box(b"ipma", 0, 0, &ipma_body);
    let iprp = bmff_box(b"iprp", &[ipco, ipma].concat());

    let build_iloc = |offset: u32| {
        let mut d = vec![0x44, 0x00];
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&0u16.to_be_bytes());
        d.extend_from_slice(&1u16.to_be_bytes());
        d.extend_from_slice(&offset.to_be_bytes());
        d.extend_from_slice(&(av1.len() as u32).to_be_bytes());
        full_box(b"iloc", 0, 0, &d)
    };
    let placeholder_meta = full_box(b"meta", 0, 0, &[pitm.clone(), iprp.clone(), build_iloc(0)].concat());
    let mdat_offset = (ftyp.len() + placeholder_meta.len() + 8) as u32;
    let meta = full_box(b"meta", 0, 0, &[pitm, iprp, build_iloc(mdat_offset)].concat());
    let mdat = bmff_box(b"mdat", &av1);
    [ftyp, meta, mdat].concat()
}

#[test]
fn parse_orientation_handles_irot_0_90_180_270_and_imir_axes() {
    let plain = build_avif_with_transforms(400, 200, &[]);
    assert_eq!(parse_orientation(&plain), Some(AvifOrientation::IDENTITY));
    assert_eq!(
        probe_raster(&plain, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [400, 200], upright_size: Some([400, 200]) }),
    );

    // irot angle * 90° counter-clockwise: angles 1 and 3 swap upright_size.
    for (angle, expected_upright) in [
        (0u8, [400, 200]),
        (1u8, [200, 400]),
        (2u8, [400, 200]),
        (3u8, [200, 400]),
    ] {
        // Include reserved upper bits to confirm only the 2 LSBs are used.
        let avif = build_avif_with_transforms(400, 200, &[(b"irot", 0xfc | angle)]);
        let orient = parse_orientation(&avif).expect("valid irot");
        assert_eq!(orient.swaps_axes(), angle == 1 || angle == 3);
        assert_eq!(orient.upright_dimensions(400, 200), expected_upright);
        assert_eq!(
            probe_raster(&avif, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [400, 200], upright_size: Some(expected_upright) }),
            "irot angle={angle}",
        );
        assert_eq!(
            probe_raster_with_format(&avif, ImageLimits::new()),
            Ok((
                RasterInfo { encoded_size: [400, 200], upright_size: Some(expected_upright) },
                RasterFormat::Avif,
            )),
            "probe_raster_with_format irot angle={angle}",
        );
    }

    // imir axis 0 (top-bottom) and axis 1 (left-right) never swap width and height.
    for axis in [0u8, 1u8] {
        let avif = build_avif_with_transforms(400, 200, &[(b"imir", 0xfe | axis)]);
        let orient = parse_orientation(&avif).expect("valid imir");
        assert!(!orient.swaps_axes());
        assert_eq!(
            probe_raster(&avif, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [400, 200], upright_size: Some([400, 200]) }),
            "imir axis={axis}",
        );
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn composed_irot_and_imir_respect_ipma_order_and_match_stepwise_pixel_transforms() {
    use crate::decode::orient::Orientation;

    // Asymmetric 3x2 RGBA8 grid where every pixel has a unique value.
    let src_w = 3u32;
    let src_h = 2u32;
    let src_rgba: Vec<u8> = (0u8..6).flat_map(|i| [i * 40 + 1, i * 30 + 2, i * 20 + 3, 255]).collect();

    let apply_step = |w: u32, h: u32, rgba: Vec<u8>, kind: &[u8; 4], val: u8| {
        let step_orient = match (kind, val) {
            (b"irot", 0) => Orientation::NoTransforms,
            (b"irot", 1) => Orientation::Rotate270, // 90° CCW
            (b"irot", 2) => Orientation::Rotate180,
            (b"irot", 3) => Orientation::Rotate90,  // 270° CCW
            (b"imir", 0) => Orientation::FlipVertical,
            (b"imir", 1) => Orientation::FlipHorizontal,
            _ => unreachable!(),
        };
        crate::scaled::apply_orientation_rgba(w, h, rgba, step_orient).unwrap()
    };

    // Single transforms: verify exact Orientation mapping.
    let singles: &[(&[u8; 4], u8, Orientation)] = &[
        (b"irot", 0, Orientation::NoTransforms),
        (b"irot", 1, Orientation::Rotate270),
        (b"irot", 2, Orientation::Rotate180),
        (b"irot", 3, Orientation::Rotate90),
        (b"imir", 0, Orientation::FlipVertical),
        (b"imir", 1, Orientation::FlipHorizontal),
    ];
    for &(kind, val, expected) in singles {
        let avif = build_avif_with_transforms(400, 200, &[(kind, val)]);
        let orient = parse_orientation(&avif).unwrap();
        assert_eq!(orient.to_image_orientation(), expected);
    }

    // Explicitly verify non-commutativity: [irot(1), imir(1)] != [imir(1), irot(1)].
    let irot_then_imir = parse_orientation(&build_avif_with_transforms(
        400,
        200,
        &[(b"irot", 1), (b"imir", 1)],
    ))
    .unwrap();
    let imir_then_irot = parse_orientation(&build_avif_with_transforms(
        400,
        200,
        &[(b"imir", 1), (b"irot", 1)],
    ))
    .unwrap();
    assert_eq!(irot_then_imir.to_image_orientation(), Orientation::Rotate270FlipH);
    assert_eq!(imir_then_irot.to_image_orientation(), Orientation::Rotate90FlipH);
    assert_ne!(irot_then_imir, imir_then_irot);

    // Exhaustively test every pair (irot + imir and imir + irot) against stepwise pixel ops.
    for angle in 0u8..4 {
        for axis in 0u8..2 {
            for seq in [
                [(b"irot", angle), (b"imir", axis)],
                [(b"imir", axis), (b"irot", angle)],
            ] {
                let avif = build_avif_with_transforms(400, 200, &seq);
                let orient = parse_orientation(&avif).unwrap();
                let (cw, ch, composed_px) = crate::scaled::apply_orientation_rgba(
                    src_w,
                    src_h,
                    src_rgba.clone(),
                    orient.to_image_orientation(),
                )
                .unwrap();

                let (w1, h1, p1) = apply_step(src_w, src_h, src_rgba.clone(), seq[0].0, seq[0].1);
                let (sw, sh, step_px) = apply_step(w1, h1, p1, seq[1].0, seq[1].1);
                assert_eq!((cw, ch), (sw, sh), "dims mismatch for {seq:?}");
                assert_eq!(composed_px, step_px, "pixel mismatch for {seq:?}");
                assert_eq!(orient.upright_dimensions(src_w, src_h), [sw, sh]);
            }
        }
    }
}

#[test]
fn parse_orientation_supports_v1_ids_15bit_indices_multiple_ipma_wide_boxes_and_non_primary() {
    let ftyp = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avif");
    let primary_id = 0x0001_0005u32;
    let other_id = 0x0001_0006u32;
    let pitm = full_box(b"pitm", 1, 0, &primary_id.to_be_bytes());

    let mut ipco_body = Vec::new();
    ipco_body.extend_from_slice(&bmff_box(b"irot", &[1])); // prop 1: 90° CCW
    ipco_body.extend_from_slice(&bmff_box(b"imir", &[1])); // prop 2: FlipH
    ipco_body.extend_from_slice(&bmff_box(b"irot", &[3])); // prop 3: 270° CCW (used by non-primary)
    let ipco = bmff_box(b"ipco", &ipco_body);

    // First ipma (version 1, flags 1 => 32-bit item_id, 15-bit property_index):
    // primary_id gets [0 (no-op), prop 1 (irot 1), prop 99 (out of range)];
    // other_id gets [prop 3 (irot 3)].
    let mut ipma1_body = Vec::new();
    ipma1_body.extend_from_slice(&2u32.to_be_bytes());
    ipma1_body.extend_from_slice(&primary_id.to_be_bytes());
    ipma1_body.push(3);
    ipma1_body.extend_from_slice(&0u16.to_be_bytes());
    ipma1_body.extend_from_slice(&(0x8000u16 | 1).to_be_bytes());
    ipma1_body.extend_from_slice(&(0x8000u16 | 99).to_be_bytes());
    ipma1_body.extend_from_slice(&other_id.to_be_bytes());
    ipma1_body.push(1);
    ipma1_body.extend_from_slice(&(0x8000u16 | 3).to_be_bytes());
    let ipma1 = full_box(b"ipma", 1, 1, &ipma1_body);

    // Second ipma appends prop 2 (imir 1) to primary_id.
    let mut ipma2_body = Vec::new();
    ipma2_body.extend_from_slice(&1u32.to_be_bytes());
    ipma2_body.extend_from_slice(&primary_id.to_be_bytes());
    ipma2_body.push(1);
    ipma2_body.extend_from_slice(&(0x8000u16 | 2).to_be_bytes());
    let ipma2 = full_box(b"ipma", 1, 1, &ipma2_body);

    let iprp = bmff_wide_box(b"iprp", &[ipco, ipma1, ipma2].concat());
    let meta = full_box(b"meta", 0, 0, &[pitm, iprp].concat());
    let container = [ftyp.clone(), meta].concat();

    let mut expected = AvifOrientation::IDENTITY;
    expected.apply_irot(1);
    expected.apply_imir(1);
    assert_eq!(parse_orientation(&container), Some(expected));

    // Meta with pitm and no iprp returns IDENTITY.
    let no_iprp = [ftyp, full_box(b"meta", 0, 0, &full_box(b"pitm", 0, 0, &1u16.to_be_bytes()))].concat();
    assert_eq!(parse_orientation(&no_iprp), Some(AvifOrientation::IDENTITY));
}

#[test]
fn parse_orientation_handles_hostile_truncated_recursive_and_zero_size_boxes_safely() {
    // Empty and short junk inputs.
    assert_eq!(parse_orientation(&[]), None);
    for len in 1..=16 {
        assert_eq!(parse_orientation(&vec![0u8; len]), None);
        assert_eq!(parse_orientation(&vec![0xffu8; len]), None);
    }

    // Every strict prefix of a valid AVIF with irot + imir must never panic.
    let valid = build_avif_with_transforms(400, 200, &[(b"irot", 1), (b"imir", 0)]);
    assert!(parse_orientation(&valid).is_some());
    for cut in 0..valid.len() {
        let res = parse_orientation(&valid[..cut]);
        if cut < 32 {
            assert_eq!(res, None, "prefix of length {cut} cannot contain full meta");
        }
    }

    // Zero-size boxes (size == 0 means extends to end of parent) must never infinite-loop.
    let ftyp = bmff_box(b"ftyp", b"avif\0\0\0\0mif1avif");
    let mut zero_top = ftyp.clone();
    zero_top.extend_from_slice(&0u32.to_be_bytes());
    zero_top.extend_from_slice(b"free");
    assert_eq!(parse_orientation(&zero_top), None);

    // Zero-size box inside meta, iprp, and ipco.
    let zero_inner_meta = [
        ftyp.clone(),
        full_box(b"meta", 0, 0, &[full_box(b"pitm", 0, 0, &1u16.to_be_bytes()), [0, 0, 0, 0, b'f', b'r', b'e', b'e'].to_vec()].concat()),
    ]
    .concat();
    assert_eq!(parse_orientation(&zero_inner_meta), Some(AvifOrientation::IDENTITY));

    // Malformed sizes: 2..=7, wide size < 16, wide size u64::MAX, u32::MAX.
    for bad_size in 2u32..=7 {
        let mut bad = ftyp.clone();
        bad.extend_from_slice(&bad_size.to_be_bytes());
        bad.extend_from_slice(b"meta");
        bad.extend_from_slice(&[0u8; 16]);
        assert_eq!(parse_orientation(&bad), None);
    }
    for bad_wide in [0u64, 1, 8, 15, u64::MAX] {
        let mut bad = ftyp.clone();
        bad.extend_from_slice(&1u32.to_be_bytes());
        bad.extend_from_slice(b"meta");
        bad.extend_from_slice(&bad_wide.to_be_bytes());
        bad.extend_from_slice(&[0u8; 16]);
        assert_eq!(parse_orientation(&bad), None);
    }

    // Deeply recursive nested meta boxes (64 levels) and nested iprp boxes (64 levels).
    let mut nested_meta = full_box(b"meta", 0, 0, &[]);
    for _ in 0..64 {
        nested_meta = full_box(b"meta", 0, 0, &nested_meta);
    }
    assert_eq!(parse_orientation(&[ftyp.clone(), nested_meta].concat()), None);

    let mut nested_iprp = bmff_box(b"iprp", &[]);
    for _ in 0..64 {
        nested_iprp = bmff_box(b"iprp", &nested_iprp);
    }
    let pitm = full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let bad_iprp_meta = full_box(b"meta", 0, 0, &[pitm.clone(), nested_iprp].concat());
    assert_eq!(parse_orientation(&[ftyp.clone(), bad_iprp_meta].concat()), None);

    // Exceeding MAX_BOXES cap with tiny 8-byte free boxes returns None cleanly.
    let mut many_boxes = ftyp.clone();
    for _ in 0..=MAX_BOXES {
        many_boxes.extend_from_slice(&bmff_box(b"free", &[]));
    }
    many_boxes.extend_from_slice(&full_box(b"meta", 0, 0, &pitm));
    assert_eq!(parse_orientation(&many_boxes), None);

    // Exceeding MAX_PROPERTIES cap in ipco returns None cleanly.
    let mut many_props = Vec::with_capacity((MAX_PROPERTIES + 1) * 8);
    for _ in 0..=MAX_PROPERTIES {
        many_props.extend_from_slice(&bmff_box(b"free", &[]));
    }
    let iprp_many_props = bmff_box(b"iprp", &bmff_box(b"ipco", &many_props));
    let meta_many_props = full_box(b"meta", 0, 0, &[pitm.clone(), iprp_many_props].concat());
    assert_eq!(parse_orientation(&[ftyp.clone(), meta_many_props].concat()), None);

    // Exceeding MAX_ASSOCIATIONS cap via zero-association ipma entries returns None cleanly.
    let mut many_assocs = Vec::new();
    many_assocs.extend_from_slice(&((MAX_ASSOCIATIONS + 1) as u32).to_be_bytes());
    for i in 0..=MAX_ASSOCIATIONS {
        many_assocs.extend_from_slice(&(i as u16).to_be_bytes());
        many_assocs.push(0);
    }
    let iprp_many_assocs = bmff_box(b"iprp", &full_box(b"ipma", 0, 0, &many_assocs));
    let meta_many_assocs = full_box(b"meta", 0, 0, &[pitm.clone(), iprp_many_assocs].concat());
    assert_eq!(parse_orientation(&[ftyp.clone(), meta_many_assocs].concat()), None);

    // Inflated ipma entry_count (u32::MAX) returns None immediately without allocating.
    let inflated_ipma = full_box(b"ipma", 0, 0, &u32::MAX.to_be_bytes());
    let meta_inflated = full_box(b"meta", 0, 0, &[pitm.clone(), bmff_box(b"iprp", &inflated_ipma)].concat());
    assert_eq!(parse_orientation(&[ftyp.clone(), meta_inflated].concat()), None);

    // Malformed irot / imir payload lengths (empty or 2 bytes) return None.
    let malformed: [(&[u8; 4], &[u8]); 4] = [
        (b"irot", &[]),
        (b"irot", &[0, 1]),
        (b"imir", &[]),
        (b"imir", &[0, 1]),
    ];
    for (kind, payload) in malformed {
        let ipco = bmff_box(b"ipco", &bmff_box(kind, payload));
        let iprp = bmff_box(b"iprp", &ipco);
        let meta = full_box(b"meta", 0, 0, &[pitm.clone(), iprp].concat());
        assert_eq!(parse_orientation(&[ftyp.clone(), meta].concat()), None);
    }
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(crate) fn inject_transforms_into_hello_avif(orig: &[u8], transforms: &[(&[u8; 4], u8)]) -> Vec<u8> {
    let u32_be = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap()) as usize;
    let ftyp_len = u32_be(&orig[0..4]);
    let meta_start = ftyp_len;
    let meta_len = u32_be(&orig[meta_start..meta_start + 4]);
    let mdat = &orig[meta_start + meta_len..];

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
            let mut added_indices = Vec::with_capacity(transforms.len());
            while ipos < pos + len {
                let ilen = u32_be(&orig[ipos..ipos + 4]);
                let ikind = &orig[ipos + 4..ipos + 8];
                if ikind == b"ipco" {
                    let mut ppos = ipos + 8;
                    let mut prop_count = 0u8;
                    while ppos < ipos + ilen {
                        ppos += u32_be(&orig[ppos..ppos + 4]);
                        prop_count += 1;
                    }
                    let mut ipco_body = orig[ipos + 8..ipos + ilen].to_vec();
                    for &(tkind, tval) in transforms {
                        ipco_body.extend_from_slice(&bmff_box(tkind, &[tval]));
                        prop_count += 1;
                        added_indices.push(0x80 | prop_count);
                    }
                    iprp_children.extend_from_slice(&bmff_box(b"ipco", &ipco_body));
                } else if ikind == b"ipma" {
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
                            out_ipma.push(count + added_indices.len() as u8);
                            out_ipma.extend_from_slice(assoc_slice);
                            out_ipma.extend_from_slice(&added_indices);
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

    let delta = (12 + new_meta_children.len() - meta_len) as u32;
    let iloc_off = iloc_pos_in_children.unwrap();
    let iloc_len = u32_be(&new_meta_children[iloc_off..iloc_off + 4]);
    let item_count = u16::from_be_bytes(new_meta_children[iloc_off + 14..iloc_off + 16].try_into().unwrap());
    let mut cursor = iloc_off + 16;
    for _ in 0..item_count {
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

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn avif_rgba_and_probe_apply_irot_and_imir_in_ipma_order_on_real_avif() {
    use crate::decode::orient::Orientation;

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../www/public/img/hello-320.avif");
    let orig = std::fs::read(&path).unwrap();
    let (w, h, base_pixels) = match super::rgba(&orig) {
        Ok(decoded) => decoded,
        Err(err) if super::is_codec_unavailable(&err) => return,
        Err(err) => panic!("unexpected AVIF decode error: {err}"),
    };
    assert_ne!(w, h, "hello-320.avif must be non-square to verify axis swapping");
    assert_eq!(
        probe_raster(&orig, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [w, h], upright_size: Some([w, h]) }),
    );

    let cases: &[(&str, &[(&[u8; 4], u8)], Orientation, [u32; 2])] = &[
        ("irot 0", &[(b"irot", 0)], Orientation::NoTransforms, [w, h]),
        ("irot 1 (90 CCW)", &[(b"irot", 1)], Orientation::Rotate270, [h, w]),
        ("irot 2 (180)", &[(b"irot", 2)], Orientation::Rotate180, [w, h]),
        ("irot 3 (270 CCW)", &[(b"irot", 3)], Orientation::Rotate90, [h, w]),
        ("imir 0 (flip V)", &[(b"imir", 0)], Orientation::FlipVertical, [w, h]),
        ("imir 1 (flip H)", &[(b"imir", 1)], Orientation::FlipHorizontal, [w, h]),
        ("irot 1 then imir 1", &[(b"irot", 1), (b"imir", 1)], Orientation::Rotate270FlipH, [h, w]),
        ("imir 1 then irot 1", &[(b"imir", 1), (b"irot", 1)], Orientation::Rotate90FlipH, [h, w]),
        ("irot 1 then imir 0", &[(b"irot", 1), (b"imir", 0)], Orientation::Rotate90FlipH, [h, w]),
        ("imir 0 then irot 1", &[(b"imir", 0), (b"irot", 1)], Orientation::Rotate270FlipH, [h, w]),
    ];

    let mut irot_then_imir_px = Vec::new();
    let mut imir_then_irot_px = Vec::new();
    for &(label, transforms, expected_orient, expected_upright) in cases {
        let modified = inject_transforms_into_hello_avif(&orig, transforms);
        assert_eq!(
            probe_raster(&modified, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [w, h], upright_size: Some(expected_upright) }),
            "probe_raster mismatch for {label}",
        );
        let (dw, dh, dpixels) = super::rgba(&modified).unwrap();
        let (ew, eh, epixels) = crate::scaled::apply_orientation_rgba(
            w,
            h,
            base_pixels.clone(),
            expected_orient,
        )
        .unwrap();
        assert_eq!([dw, dh], expected_upright, "decoded dims mismatch for {label}");
        assert_eq!((dw, dh), (ew, eh), "orientation dims mismatch for {label}");
        assert_eq!(dpixels, epixels, "decoded pixels mismatch for {label}");
        if label == "irot 1 then imir 1" {
            irot_then_imir_px = dpixels;
        } else if label == "imir 1 then irot 1" {
            imir_then_irot_px = dpixels;
        }
    }
    assert_ne!(
        irot_then_imir_px, imir_then_irot_px,
        "ipma order of irot and imir must produce distinct decoded pixels",
    );
}

fn d4_pairs() -> [(crate::decode::orient::Orientation, AvifOrientation); 8] {
    use crate::decode::orient::Orientation;
    let make = |cw_turns: u8, flip_h: bool| {
        let mut o = AvifOrientation::IDENTITY;
        o.apply_irot((4 - (cw_turns & 3)) & 3);
        if flip_h {
            o.apply_imir(1);
        }
        o
    };
    [
        (Orientation::NoTransforms, make(0, false)),
        (Orientation::Rotate90, make(1, false)),
        (Orientation::Rotate180, make(2, false)),
        (Orientation::Rotate270, make(3, false)),
        (Orientation::FlipHorizontal, make(0, true)),
        (Orientation::Rotate90FlipH, make(1, true)),
        (Orientation::FlipVertical, make(2, true)),
        (Orientation::Rotate270FlipH, make(3, true)),
    ]
}

fn reference_orient(
    w: u32,
    h: u32,
    src: &[u8],
    orient: crate::decode::orient::Orientation,
) -> (u32, u32, Vec<u8>) {
    use crate::decode::orient::Orientation;
    let (wu, hu) = (w as usize, h as usize);
    let (dw, dh) = match orient {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (h, w),
        Orientation::NoTransforms
        | Orientation::Rotate180
        | Orientation::FlipHorizontal
        | Orientation::FlipVertical => (w, h),
    };
    let dwu = dw as usize;
    let mut out = vec![0u8; src.len()];
    for y in 0..hu {
        for x in 0..wu {
            let (dx, dy) = match orient {
                Orientation::NoTransforms => (x, y),
                Orientation::Rotate90 => (hu - 1 - y, x),
                Orientation::Rotate180 => (wu - 1 - x, hu - 1 - y),
                Orientation::Rotate270 => (y, wu - 1 - x),
                Orientation::FlipHorizontal => (wu - 1 - x, y),
                Orientation::FlipVertical => (x, hu - 1 - y),
                Orientation::Rotate90FlipH => (y, x),
                Orientation::Rotate270FlipH => (hu - 1 - y, wu - 1 - x),
            };
            let s = (y * wu + x) * 4;
            let d = (dy * dwu + dx) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    (dw, dh, out)
}

#[test]
fn all_d4_orientations_match_reference_and_reuse_buffer_in_place() {
    use crate::decode::orient::Orientation;
    let dims: &[(u32, u32)] = &[
        (0, 0), (0, 5), (5, 0),
        (1, 1), (1, 7), (7, 1),
        (2, 3), (3, 2),
        (31, 31), (32, 32), (33, 33),
        (33, 65), (65, 33),
    ];
    for &(w, h) in dims {
        let mut src = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let idx = y * w + x;
                src.extend_from_slice(&[
                    (idx & 0xff) as u8,
                    ((idx >> 8) & 0xff) as u8,
                    ((x * 37 + y * 91) & 0xff) as u8,
                    (((x ^ y) * 13 + 7) & 0xff) as u8,
                ]);
            }
        }
        for (orient, avif) in d4_pairs() {
            assert_eq!(avif.to_image_orientation(), orient);
            let expected = reference_orient(w, h, &src, orient);
            let in_place = matches!(
                orient,
                Orientation::NoTransforms
                    | Orientation::Rotate180
                    | Orientation::FlipHorizontal
                    | Orientation::FlipVertical
            ) || w == h || w == 0 || h == 0;

            let buf = src.clone();
            let ptr = buf.as_ptr();
            let (gw, gh, got) = orient.apply_rgba(w, h, buf).unwrap();
            assert_eq!((gw, gh, got.as_slice()), (expected.0, expected.1, expected.2.as_slice()), "{orient:?} {w}x{h}");
            if in_place {
                assert_eq!(got.as_ptr(), ptr, "expected in-place buffer reuse for {orient:?} {w}x{h}");
            }

            let abuf = src.clone();
            let aptr = abuf.as_ptr();
            let (aw, ah, agot) = avif.apply_rgba(w, h, abuf).unwrap();
            assert_eq!((aw, ah, agot.as_slice()), (expected.0, expected.1, expected.2.as_slice()), "avif {orient:?} {w}x{h}");
            if in_place {
                assert_eq!(agot.as_ptr(), aptr, "expected in-place AVIF reuse for {orient:?} {w}x{h}");
            }
        }
    }
}

#[test]
fn orient_apply_rgba_preserves_identity_passthrough_and_rejects_bad_lengths() {
    use crate::decode::orient::Orientation;
    let odd = vec![1u8, 2, 3];
    let odd_ptr = odd.as_ptr();
    let (iw, ih, ibuf) = Orientation::NoTransforms.apply_rgba(2, 2, odd).unwrap();
    assert_eq!((iw, ih, ibuf.as_slice()), (2, 2, &[1u8, 2, 3][..]));
    assert_eq!(ibuf.as_ptr(), odd_ptr);

    let aodd = vec![4u8, 5, 6];
    let aodd_ptr = aodd.as_ptr();
    let (aw, ah, abuf) = AvifOrientation::IDENTITY.apply_rgba(2, 2, aodd).unwrap();
    assert_eq!((aw, ah, abuf.as_slice()), (2, 2, &[4u8, 5, 6][..]));
    assert_eq!(abuf.as_ptr(), aodd_ptr);

    let bad_cases: &[(u32, u32, usize)] = &[
        (2, 2, 15),
        (2, 2, 17),
        (0, 4, 4),
        (4, 0, 4),
        (u32::MAX, u32::MAX, 0),
    ];
    for (orient, avif) in d4_pairs() {
        if orient == Orientation::NoTransforms {
            continue;
        }
        for &(w, h, len) in bad_cases {
            let err = orient.apply_rgba(w, h, vec![0u8; len]).unwrap_err();
            assert_eq!(err.0, "RGBA image dimensions or byte length are invalid");
            let aerr = avif.apply_rgba(w, h, vec![0u8; len]).unwrap_err();
            assert_eq!(aerr.0, "RGBA image dimensions or byte length are invalid");
        }
    }
}
