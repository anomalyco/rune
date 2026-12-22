//! Unit tests verifying AVIF container validation rejects unsupported brands, derived image items,
//! and invalid primary/alpha item types fatally before dispatching to any decoder backend.

use rune_avif_parse::FourCc;

use super::{decode_avif, parse_and_validate_avif};
use crate::ImageLimits;
use crate::avif::is_codec_unavailable;
use crate::avif::limits::ALPHA_AUX_URN;
use crate::avif::tests::seq_hdr_reduced;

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

fn hdlr_pict() -> Vec<u8> {
    let mut body = Vec::with_capacity(21);
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(b"pict");
    body.extend_from_slice(&[0u8; 12]);
    body.push(0);
    full_box(b"hdlr", 0, 0, &body)
}

fn infe_v2(id: u16, item_type: &[u8; 4]) -> Vec<u8> {
    let mut body = Vec::with_capacity(9);
    body.extend_from_slice(&id.to_be_bytes());
    body.extend_from_slice(&0u16.to_be_bytes());
    body.extend_from_slice(item_type);
    body.push(0);
    full_box(b"infe", 2, 0, &body)
}

fn infe_v3(id: u32, item_type: &[u8; 4]) -> Vec<u8> {
    let mut body = Vec::with_capacity(11);
    body.extend_from_slice(&id.to_be_bytes());
    body.extend_from_slice(&0u16.to_be_bytes());
    body.extend_from_slice(item_type);
    body.push(0);
    full_box(b"infe", 3, 0, &body)
}

fn iref_entry_v0(kind: &[u8; 4], from: u16, to: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(6);
    body.extend_from_slice(&from.to_be_bytes());
    body.extend_from_slice(&1u16.to_be_bytes());
    body.extend_from_slice(&to.to_be_bytes());
    bmff_box(kind, &body)
}

fn iref_entry_v1(kind: &[u8; 4], from: u32, to: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(10);
    body.extend_from_slice(&from.to_be_bytes());
    body.extend_from_slice(&1u16.to_be_bytes());
    body.extend_from_slice(&to.to_be_bytes());
    bmff_box(kind, &body)
}

struct ContainerSpec<'a> {
    major: &'a [u8; 4],
    compat: &'a [&'a [u8; 4]],
    primary_id: u16,
    infes: Vec<Vec<u8>>,
    iref_version: u8,
    irefs: Vec<Vec<u8>>,
    alpha_id: Option<u16>,
    items: Vec<(u16, &'a [u8])>,
}

fn build_container(spec: &ContainerSpec<'_>) -> Vec<u8> {
    let mut ftyp_body = Vec::new();
    ftyp_body.extend_from_slice(spec.major);
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    for brand in spec.compat {
        ftyp_body.extend_from_slice(*brand);
    }
    let ftyp = bmff_box(b"ftyp", &ftyp_body);
    let hdlr = hdlr_pict();
    let pitm = full_box(b"pitm", 0, 0, &spec.primary_id.to_be_bytes());

    let iinf = if spec.infes.is_empty() {
        Vec::new()
    } else {
        let mut body = (spec.infes.len() as u16).to_be_bytes().to_vec();
        for entry in &spec.infes {
            body.extend_from_slice(entry);
        }
        full_box(b"iinf", 0, 0, &body)
    };

    let iref = if spec.irefs.is_empty() {
        Vec::new()
    } else {
        let mut body = Vec::new();
        for entry in &spec.irefs {
            body.extend_from_slice(entry);
        }
        full_box(b"iref", spec.iref_version, 0, &body)
    };

    let mut ispe_body = Vec::with_capacity(8);
    ispe_body.extend_from_slice(&16u32.to_be_bytes());
    ispe_body.extend_from_slice(&16u32.to_be_bytes());
    let mut ipco_body = full_box(b"ispe", 0, 0, &ispe_body);
    let mut assocs: Vec<(u16, u8)> = vec![(spec.primary_id, 1)];
    if let Some(aid) = spec.alpha_id {
        let mut auxc = ALPHA_AUX_URN.to_vec();
        auxc.push(0);
        ipco_body.extend_from_slice(&full_box(b"auxC", 0, 0, &auxc));
        assocs.push((aid, 2));
        assocs.push((aid, 1));
    }
    let mut ipma_body = (assocs.len() as u32).to_be_bytes().to_vec();
    for (id, prop_idx) in assocs {
        ipma_body.extend_from_slice(&id.to_be_bytes());
        ipma_body.push(1);
        ipma_body.push(prop_idx);
    }
    let mut iprp_body = bmff_box(b"ipco", &ipco_body);
    iprp_body.extend_from_slice(&full_box(b"ipma", 0, 0, &ipma_body));
    let iprp = bmff_box(b"iprp", &iprp_body);

    let build_iloc = |base: u32| {
        let mut body = Vec::new();
        body.push(0x44); // offset_size=4, length_size=4
        body.push(0x00); // base_offset_size=0, reserved=0
        body.extend_from_slice(&(spec.items.len() as u16).to_be_bytes());
        let mut off = base;
        for &(id, data) in &spec.items {
            body.extend_from_slice(&id.to_be_bytes());
            body.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
            body.extend_from_slice(&1u16.to_be_bytes()); // extent_count
            body.extend_from_slice(&off.to_be_bytes());
            body.extend_from_slice(&(data.len() as u32).to_be_bytes());
            off += data.len() as u32;
        }
        full_box(b"iloc", 0, 0, &body)
    };

    let build_meta = |base: u32| {
        let iloc = build_iloc(base);
        let mut body = Vec::new();
        body.extend_from_slice(&hdlr);
        body.extend_from_slice(&pitm);
        body.extend_from_slice(&iinf);
        body.extend_from_slice(&iref);
        body.extend_from_slice(&iprp);
        body.extend_from_slice(&iloc);
        full_box(b"meta", 0, 0, &body)
    };

    let probe_meta = build_meta(0);
    let mdat_data_off = (ftyp.len() + probe_meta.len() + 8) as u32;
    let meta = build_meta(mdat_data_off);
    assert_eq!(meta.len(), probe_meta.len());

    let mut mdat_body = Vec::new();
    for &(_, data) in &spec.items {
        mdat_body.extend_from_slice(data);
    }
    let mdat = bmff_box(b"mdat", &mdat_body);
    [ftyp, meta, mdat].concat()
}

fn assert_rejected_fatally(label: &str, bytes: &[u8]) {
    let Err(err) = decode_avif(bytes, ImageLimits::new(), false) else {
        panic!("{label}: decode_avif must reject");
    };
    assert!(
        err.0.starts_with("AVIF: "),
        "{label}: expected fatal `AVIF: ` error from decode_avif, got `{err}`"
    );
    assert!(
        !is_codec_unavailable(&err),
        "{label}: must fail fatally before backend lookup, got `{err}`"
    );

    let Err(full_err) = super::super::rgba_with_limits(bytes, ImageLimits::new()) else {
        panic!("{label}: rgba_with_limits must reject");
    };
    assert!(
        full_err.0.starts_with("AVIF: "),
        "{label}: expected fatal `AVIF: ` error from rgba_with_limits, got `{full_err}`"
    );
    assert!(
        !is_codec_unavailable(&full_err),
        "{label}: rgba_with_limits must not report codec unavailable, got `{full_err}`"
    );
}

#[test]
fn rejects_unsupported_primary_item_types_before_backend() {
    let av1 = seq_hdr_reduced(16, 16, false, false);
    let grid_desc: [u8; 8] = [0, 0, 0, 0, 0, 16, 0, 16]; // v0, 16-bit, 1x1, 16x16
    for kind in [b"grid", b"iden", b"iovl", b"tmap", b"hvc1"] {
        let payload: &[u8] = if kind == b"grid" { &grid_desc } else { &av1 };
        let bytes = build_container(&ContainerSpec {
            major: b"avif",
            compat: &[b"mif1", b"avif"],
            primary_id: 1,
            infes: vec![infe_v2(1, kind)],
            iref_version: 0,
            irefs: Vec::new(),
            alpha_id: None,
            items: vec![(1, payload)],
        });
        assert_rejected_fatally(&format!("primary {kind:?}"), &bytes);
    }
}

#[test]
fn rejects_secondary_derived_items_and_dimg_references_before_backend() {
    let av1 = seq_hdr_reduced(16, 16, false, false);
    for kind in [b"iden", b"grid", b"iovl", b"tmap"] {
        let bytes_v2 = build_container(&ContainerSpec {
            major: b"avif",
            compat: &[b"mif1", b"avif"],
            primary_id: 1,
            infes: vec![infe_v2(1, b"av01"), infe_v2(2, kind)],
            iref_version: 0,
            irefs: Vec::new(),
            alpha_id: None,
            items: vec![(1, &av1)],
        });
        assert_rejected_fatally(&format!("secondary infe v2 {kind:?}"), &bytes_v2);

        let bytes_v3 = build_container(&ContainerSpec {
            major: b"avif",
            compat: &[b"mif1", b"avif"],
            primary_id: 1,
            infes: vec![infe_v3(1, b"av01"), infe_v3(2, kind)],
            iref_version: 0,
            irefs: Vec::new(),
            alpha_id: None,
            items: vec![(1, &av1)],
        });
        assert_rejected_fatally(&format!("secondary infe v3 {kind:?}"), &bytes_v3);
    }

    let dimg_v0 = build_container(&ContainerSpec {
        major: b"avif",
        compat: &[b"mif1", b"avif"],
        primary_id: 1,
        infes: vec![infe_v2(1, b"av01"), infe_v2(2, b"av01")],
        iref_version: 0,
        irefs: vec![iref_entry_v0(b"dimg", 2, 1)],
        alpha_id: None,
        items: vec![(1, &av1), (2, &av1)],
    });
    assert_rejected_fatally("iref v0 dimg", &dimg_v0);

    let dimg_v1 = build_container(&ContainerSpec {
        major: b"avif",
        compat: &[b"mif1", b"avif"],
        primary_id: 1,
        infes: vec![infe_v3(1, b"av01"), infe_v3(2, b"av01")],
        iref_version: 1,
        irefs: vec![iref_entry_v1(b"dimg", 2, 1)],
        alpha_id: None,
        items: vec![(1, &av1), (2, &av1)],
    });
    assert_rejected_fatally("iref v1 dimg", &dimg_v1);
}

#[test]
fn rejects_unsupported_brands_and_alpha_item_types_before_backend() {
    let av1 = seq_hdr_reduced(16, 16, false, false);
    for (label, major, compat) in [
        ("major avis", b"avis", &[b"avif", b"avis"][..]),
        ("major mif1", b"mif1", &[b"mif1", b"avif"][..]),
        ("compat avis", b"avif", &[b"avif", b"avis"][..]),
    ] {
        let bytes = build_container(&ContainerSpec {
            major,
            compat,
            primary_id: 1,
            infes: vec![infe_v2(1, b"av01")],
            iref_version: 0,
            irefs: Vec::new(),
            alpha_id: None,
            items: vec![(1, &av1)],
        });
        assert_rejected_fatally(label, &bytes);
    }

    let grid_desc: [u8; 8] = [0, 0, 0, 0, 0, 16, 0, 16];
    for kind in [b"iden", b"grid", b"hvc1"] {
        let alpha_payload: &[u8] = if kind == b"grid" { &grid_desc } else { &av1 };
        let bytes = build_container(&ContainerSpec {
            major: b"avif",
            compat: &[b"mif1", b"avif"],
            primary_id: 1,
            infes: vec![infe_v2(1, b"av01"), infe_v2(2, kind)],
            iref_version: 0,
            irefs: vec![iref_entry_v0(b"auxl", 2, 1)],
            alpha_id: Some(2),
            items: vec![(1, &av1), (2, alpha_payload)],
        });
        assert_rejected_fatally(&format!("alpha {kind:?}"), &bytes);
    }

    let missing_iinf = build_container(&ContainerSpec {
        major: b"avif",
        compat: &[b"mif1", b"avif"],
        primary_id: 1,
        infes: Vec::new(),
        iref_version: 0,
        irefs: Vec::new(),
        alpha_id: None,
        items: vec![(1, &av1)],
    });
    assert_rejected_fatally("missing iinf", &missing_iinf);

    let missing_alpha_infe = build_container(&ContainerSpec {
        major: b"avif",
        compat: &[b"mif1", b"avif"],
        primary_id: 1,
        infes: vec![infe_v2(1, b"av01")],
        iref_version: 0,
        irefs: vec![iref_entry_v0(b"auxl", 2, 1)],
        alpha_id: Some(2),
        items: vec![(1, &av1), (2, &av1)],
    });
    assert_rejected_fatally("missing alpha infe", &missing_alpha_infe);
}

#[test]
fn accepts_valid_av01_with_alpha_and_exif() {
    let av1 = seq_hdr_reduced(16, 16, false, false);
    let alpha = seq_hdr_reduced(16, 16, false, true);
    let exif = b"\x00\x00\x00\x00II*\x00\x08\x00\x00\x00";
    let bytes = build_container(&ContainerSpec {
        major: b"avif",
        compat: &[b"mif1", b"avif"],
        primary_id: 1,
        infes: vec![infe_v2(1, b"av01"), infe_v2(2, b"av01"), infe_v2(3, b"Exif")],
        iref_version: 0,
        irefs: vec![iref_entry_v0(b"auxl", 2, 1), iref_entry_v0(b"cdsc", 3, 1)],
        alpha_id: Some(2),
        items: vec![(1, &av1), (2, &alpha), (3, exif)],
    });
    let parsed = parse_and_validate_avif(&bytes).expect("valid single-frame AVIF must pass");
    assert_eq!(parsed.primary_item_type, Some(FourCc::AV01));
    assert_eq!(parsed.alpha_item_type, Some(FourCc::AV01));
    assert!(!parsed.has_derived_items);
    assert_eq!(parsed.exif.as_deref(), Some(&b"II*\x00\x08\x00\x00\x00"[..]));
}

#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
#[test]
fn convert_appends_multi_batch_odd_dimensions_and_reuses_buffers() {
    use super::convert::Range;
    use super::convert::tests::{convert_color_u8_into, convert_mono_u8_into};
    use super::picture::Chroma;

    for (w, h) in [(1usize, 1usize), (64, 1), (65, 1), (67, 3)] {
        let y: Vec<u8> = (0..w * h).map(|i| ((i * 37 + 13) & 255) as u8).collect();
        let mut out = vec![0xA5u8; w * h * 4];
        let cap = out.capacity();
        assert_eq!(convert_mono_u8_into(&y, w, h, Range::Full, false, &mut out), Ok(()));
        assert_eq!((out.len(), out.capacity()), (w * h * 4, cap));
        for (i, &v) in y.iter().enumerate() {
            assert_eq!(&out[i * 4..i * 4 + 4], &[v, v, v, 255], "mono {w}x{h} px {i}");
        }
        assert!(convert_mono_u8_into(&y, w, h, Range::Full, false, &mut Vec::with_capacity(w * h * 4 - 1)).is_err());
    }
    let mut tmp = Vec::with_capacity(16);
    assert!(convert_mono_u8_into(&[0; 4], 0, 1, Range::Full, false, &mut tmp).is_err());
    assert!(convert_mono_u8_into(&[0; 4], 1, 0, Range::Full, false, &mut tmp).is_err());

    // Identity GBR across 67 pixels (one 256-byte batch + 12-byte tail) reusing a poisoned buffer.
    let g: Vec<u8> = (0..67u8).map(|i| i.wrapping_mul(3)).collect();
    let b: Vec<u8> = (0..67u8).map(|i| i.wrapping_mul(5).wrapping_add(7)).collect();
    let r: Vec<u8> = (0..67u8).map(|i| i.wrapping_mul(11).wrapping_add(2)).collect();
    let mut gbr_out = vec![0x5Au8; 67 * 4];
    let gbr_cap = gbr_out.capacity();
    assert_eq!(convert_color_u8_into(&g, &b, &r, (67, 1), Chroma::Cs444, 0, &mut gbr_out), Ok(()));
    assert_eq!((gbr_out.len(), gbr_out.capacity()), (67 * 4, gbr_cap));
    for x in 0..67usize {
        assert_eq!(&gbr_out[x * 4..x * 4 + 4], &[r[x], g[x], b[x], 255], "gbr px {x}");
    }

    // Odd 67x3 subsampled color paths (BT.709 4:2:0/4:2:2/4:4:4 and YCgCo 4:2:0) and HDR mono/color.
    let (w, h) = (67usize, 3usize);
    let lumas = [60u8, 200u8];
    let uvs = [(40u8, 220u8), (200u8, 60u8)];
    let mut one = Vec::with_capacity(4);
    for (mode, chroma) in [(1u8, Chroma::Cs420), (1, Chroma::Cs422), (1, Chroma::Cs444), (2, Chroma::Cs420)] {
        let mut lut = [[0u8; 4]; 4];
        for (yi, &yv) in lumas.iter().enumerate() {
            for (ci, &(uv, vv)) in uvs.iter().enumerate() {
                assert_eq!(convert_color_u8_into(&[yv], &[uv], &[vv], (1, 1), Chroma::Cs444, mode, &mut one), Ok(()));
                lut[yi * 2 + ci].copy_from_slice(&one);
            }
        }
        assert_ne!(lut[0], lut[1]);
        assert_ne!(lut[0], lut[2]);
        let sx = usize::from(chroma != Chroma::Cs444);
        let sy = usize::from(chroma == Chroma::Cs420);
        let (cw, ch) = (w.div_ceil(1 << sx), h.div_ceil(1 << sy));
        let y_plane: Vec<u8> = (0..h).flat_map(move |row| (0..w).map(move |x| lumas[(x * 3 + row * 5) & 1])).collect();
        let u_plane: Vec<u8> = (0..ch).flat_map(move |cy| (0..cw).map(move |cx| uvs[(cx + cy) & 1].0)).collect();
        let v_plane: Vec<u8> = (0..ch).flat_map(move |cy| (0..cw).map(move |cx| uvs[(cx + cy) & 1].1)).collect();
        let mut out = vec![0x5Au8; w * h * 4];
        let cap = out.capacity();
        assert_eq!(convert_color_u8_into(&y_plane, &u_plane, &v_plane, (w, h), chroma, mode, &mut out), Ok(()));
        assert_eq!((out.len(), out.capacity()), (w * h * 4, cap));
        for row in 0..h {
            for x in 0..w {
                let want = lut[((x * 3 + row * 5) & 1) * 2 + (((x >> sx) + (row >> sy)) & 1)];
                assert_eq!(&out[(row * w + x) * 4..(row * w + x) * 4 + 4], &want, "m={mode} ({x},{row})");
            }
        }
    }

    let hdr_y: Vec<u8> = (0..w * h).map(|i| if i % 2 == 0 { 0 } else { 255 }).collect();
    let neutral = vec![128u8; w.div_ceil(2) * h.div_ceil(2)];
    let mut hdr_out = vec![0x3Cu8; w * h * 4];
    assert_eq!(convert_mono_u8_into(&hdr_y, w, h, Range::Full, true, &mut hdr_out), Ok(()));
    for (i, &v) in hdr_y.iter().enumerate() {
        assert_eq!(&hdr_out[i * 4..i * 4 + 4], &[v, v, v, 255], "hdr mono px {i}");
    }
    assert_eq!(convert_color_u8_into(&hdr_y, &neutral, &neutral, (w, h), Chroma::Cs420, 3, &mut hdr_out), Ok(()));
    for (i, &v) in hdr_y.iter().enumerate() {
        assert_eq!(&hdr_out[i * 4..i * 4 + 4], &[v, v, v, 255], "hdr color px {i}");
    }
}

#[test]
fn rgba_layout_invariants_guarantee_tight_nonempty_exact_float_bounds() {
    use super::super::checked_rgba_bytes_with;

    let max = crate::MAX_SIDE as usize;
    let limits = ImageLimits::new();
    assert!(checked_rgba_bytes_with(0, 1, limits).is_err());
    assert!(checked_rgba_bytes_with(1, 0, limits).is_err());
    assert!(checked_rgba_bytes_with(max + 1, 1, limits).is_err());
    for (w, h) in [(1, 1), (3, 5), (67, 65), (3840, 2160), (max, max)] {
        let (rw, rh, bytes) = checked_rgba_bytes_with(w, h, limits).unwrap();
        assert_eq!((rw as usize, rh as usize), (w, h));
        let stride = rw.checked_mul(4).unwrap();
        assert_eq!(stride as usize * rh as usize, bytes);
        assert!(u32::try_from(bytes).is_ok());
        assert_eq!(((rw as f32) as u32, (rh as f32) as u32), (rw, rh));
        assert!(w.checked_mul(16).is_some());
    }
}
