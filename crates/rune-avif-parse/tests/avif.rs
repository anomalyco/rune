//! Integration and negative tests for `rune-avif-parse`.

use rune_avif_parse::{
    ALPHA_AUX_URN, Av1Config, AvifError, CleanAperture, ColorInformation, DEFAULT_MAX_BOX_COUNT,
    DEFAULT_MAX_BOX_DEPTH, FourCc, ImageMirror, ImageRotation, ImageSpatialExtents, NclxColor,
    ParseLimits, PixelAspectRatio, PixelInformation, Transform, read_avif, read_avif_with_limits,
};

fn bmff(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = u32::try_from(8 + body.len()).unwrap();
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn bmff_large(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = u64::try_from(16 + body.len()).unwrap();
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn bmff_eof(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + body.len());
    buf.push(version);
    buf.push((flags >> 16) as u8);
    buf.push((flags >> 8) as u8);
    buf.push(flags as u8);
    buf.extend_from_slice(body);
    bmff(kind, &buf)
}

fn concat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

fn ftyp(major: &[u8; 4], minor: u32, compat: &[&[u8; 4]]) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + compat.len() * 4);
    body.extend_from_slice(major);
    body.extend_from_slice(&minor.to_be_bytes());
    for brand in compat {
        body.extend_from_slice(*brand);
    }
    bmff(b"ftyp", &body)
}

fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut body = Vec::with_capacity(21);
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(handler);
    body.extend_from_slice(&[0u8; 12]);
    body.push(0);
    full(b"hdlr", 0, 0, &body)
}

fn pitm_v0(id: u16) -> Vec<u8> {
    full(b"pitm", 0, 0, &id.to_be_bytes())
}

fn infe_v2(id: u16, kind: &[u8; 4], name: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&id.to_be_bytes());
    body.extend_from_slice(&0u16.to_be_bytes());
    body.extend_from_slice(kind);
    body.extend_from_slice(name.as_bytes());
    body.push(0);
    full(b"infe", 2, 0, &body)
}

fn iinf_v0(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&u16::try_from(entries.len()).unwrap().to_be_bytes());
    for entry in entries {
        body.extend_from_slice(entry);
    }
    full(b"iinf", 0, 0, &body)
}

fn iref_v0(entries: &[(&[u8; 4], u16, &[u16])]) -> Vec<u8> {
    let mut body = Vec::new();
    for &(kind, from, tos) in entries {
        let mut entry = Vec::new();
        entry.extend_from_slice(&from.to_be_bytes());
        entry.extend_from_slice(&u16::try_from(tos.len()).unwrap().to_be_bytes());
        for &to in tos {
            entry.extend_from_slice(&to.to_be_bytes());
        }
        body.extend_from_slice(&bmff(kind, &entry));
    }
    full(b"iref", 0, 0, &body)
}

fn ipma_v0(entries: &[(u16, &[(bool, u8)])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_be_bytes());
    for &(item_id, assocs) in entries {
        body.extend_from_slice(&item_id.to_be_bytes());
        body.push(u8::try_from(assocs.len()).unwrap());
        for &(essential, idx) in assocs {
            body.push(if essential { 0x80 | idx } else { idx });
        }
    }
    full(b"ipma", 0, 0, &body)
}

fn ispe(w: u32, h: u32) -> Vec<u8> {
    let body = concat(&[&w.to_be_bytes(), &h.to_be_bytes()]);
    full(b"ispe", 0, 0, &body)
}

fn pixi(bits: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(1 + bits.len());
    body.push(u8::try_from(bits.len()).unwrap());
    body.extend_from_slice(bits);
    full(b"pixi", 0, 0, &body)
}

fn auxc(urn: &str) -> Vec<u8> {
    let mut body = urn.as_bytes().to_vec();
    body.push(0);
    full(b"auxC", 0, 0, &body)
}

fn colr_nclx(cp: u16, tc: u16, mc: u16, full_range: bool) -> Vec<u8> {
    let mut body = b"nclx".to_vec();
    body.extend_from_slice(&cp.to_be_bytes());
    body.extend_from_slice(&tc.to_be_bytes());
    body.extend_from_slice(&mc.to_be_bytes());
    body.push(if full_range { 0x80 } else { 0x00 });
    bmff(b"colr", &body)
}

fn colr_icc(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    bmff(b"colr", &concat(&[kind, data]))
}

fn iloc_v0(items: &[(u16, &[(u32, u32)])]) -> Vec<u8> {
    let mut body = vec![0x44, 0x00];
    body.extend_from_slice(&u16::try_from(items.len()).unwrap().to_be_bytes());
    for &(id, extents) in items {
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(&u16::try_from(extents.len()).unwrap().to_be_bytes());
        for &(off, len) in extents {
            body.extend_from_slice(&off.to_be_bytes());
            body.extend_from_slice(&len.to_be_bytes());
        }
    }
    full(b"iloc", 0, 0, &body)
}

fn iloc_v1(items: &[(u16, u8, &[(u32, u32)])]) -> Vec<u8> {
    let mut body = vec![0x44, 0x00];
    body.extend_from_slice(&u16::try_from(items.len()).unwrap().to_be_bytes());
    for &(id, method, extents) in items {
        body.extend_from_slice(&id.to_be_bytes());
        body.extend_from_slice(&u16::from(method).to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(&u16::try_from(extents.len()).unwrap().to_be_bytes());
        for &(off, len) in extents {
            body.extend_from_slice(&off.to_be_bytes());
            body.extend_from_slice(&len.to_be_bytes());
        }
    }
    full(b"iloc", 1, 0, &body)
}

fn assemble_with_mdat(
    ftyp_box: &[u8],
    meta_prefix: &[u8],
    build_iloc: impl Fn(u32) -> Vec<u8>,
    mdat_body: &[u8],
    mdat_hdr_len: usize,
    wrap_mdat: impl Fn(&[u8]) -> Vec<u8>,
) -> Vec<u8> {
    let placeholder = build_iloc(0);
    let mdat_off = u32::try_from(
        ftyp_box.len() + 12 + meta_prefix.len() + placeholder.len() + mdat_hdr_len,
    )
    .unwrap();
    let iloc = build_iloc(mdat_off);
    assert_eq!(iloc.len(), placeholder.len());
    let meta = full(b"meta", 0, 0, &concat(&[meta_prefix, &iloc]));
    let mdat = wrap_mdat(mdat_body);
    concat(&[ftyp_box, &meta, &mdat])
}

fn minimal_avif() -> Vec<u8> {
    let f = ftyp(b"avif", 0, &[b"mif1", b"avif"]);
    let ipco = bmff(b"ipco", &ispe(16, 16));
    let ipma = ipma_v0(&[(1, &[(false, 1)])]);
    let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma]));
    let prefix = concat(&[
        &hdlr(b"pict"),
        &pitm_v0(1),
        &iinf_v0(&[infe_v2(1, b"av01", "")]),
        &iprp,
    ]);
    let payload = b"AV1DATA";
    assemble_with_mdat(
        &f,
        &prefix,
        |off| iloc_v0(&[(1, &[(off, u32::try_from(payload.len()).unwrap())])]),
        payload,
        8,
        |b| bmff(b"mdat", b),
    )
}


#[test]
fn full_synthetic_avif_with_alpha_premul_color_orientation_and_exif() {
    let primary = b"PRIMARY-AV1";
    let alpha = b"ALPHA-AV1";
    let depth = b"DEPTH-AV1";
    let tiff = b"MM\x00*\x00\x00\x00\x08";
    let exif_block = concat(&[&6u32.to_be_bytes(), b"Exif\0\0", tiff]);

    let clap_body = concat(&[
        &600u32.to_be_bytes(),
        &1u32.to_be_bytes(),
        &400u32.to_be_bytes(),
        &1u32.to_be_bytes(),
        &(-4i32).to_be_bytes(),
        &1u32.to_be_bytes(),
        &8i32.to_be_bytes(),
        &2u32.to_be_bytes(),
    ]);
    let pasp_body = concat(&[&4u32.to_be_bytes(), &3u32.to_be_bytes()]);
    let av1c_body = [0x81, 0x08, 0xce, 0x13, 0x0a, 0x02, 0x01, 0x02];
    let prof_icc = b"FAKE-PROF-ICC";

    let ipco = bmff(
        b"ipco",
        &concat(&[
            &ispe(640, 480),
            &pixi(&[10, 10, 10]),
            &bmff(b"av1C", &av1c_body),
            &colr_nclx(9, 16, 9, true),
            &colr_icc(b"prof", prof_icc),
            &bmff(b"irot", &[0x01]),
            &bmff(b"imir", &[0x01]),
            &bmff(b"clap", &clap_body),
            &bmff(b"pasp", &pasp_body),
            &auxc(ALPHA_AUX_URN),
            &auxc("urn:mpeg:mpegB:cicp:systems:auxiliary:depth"),
        ]),
    );
    let ipma = ipma_v0(&[
        (
            1,
            &[
                (false, 1),
                (false, 0), // 0 means no property association; must be ignored
                (false, 2),
                (true, 3),
                (false, 4),
                (false, 5),
                (false, 6),
                (false, 7),
                (false, 8),
                (false, 9),
            ],
        ),
        (2, &[(false, 1), (true, 10)]),
        (3, &[(true, 11)]),
    ]);
    let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma]));
    let iref = iref_v0(&[
        (b"auxl", 3, &[1]), // depth must be skipped in favour of alpha
        (b"auxl", 2, &[1]),
        (b"prem", 1, &[2]),
        (b"cdsc", 4, &[1]),
    ]);
    let iinf = iinf_v0(&[
        infe_v2(1, b"av01", "Color"),
        infe_v2(2, b"av01", "Alpha"),
        infe_v2(3, b"av01", "Depth"),
        infe_v2(4, b"Exif", "Exif"),
    ]);

    let mdat_body = concat(&[primary, alpha, depth, &exif_block]);
    let off_alpha = u32::try_from(primary.len()).unwrap();
    let off_depth = off_alpha + u32::try_from(alpha.len()).unwrap();
    let off_exif = off_depth + u32::try_from(depth.len()).unwrap();
    let f = ftyp(b"mif1", 0, &[b"avif", b"miaf"]);
    let prefix = concat(&[&hdlr(b"pict"), &pitm_v0(1), &iinf, &iprp, &iref]);
    let bytes = assemble_with_mdat(
        &f,
        &prefix,
        |base| {
            iloc_v0(&[
                (1, &[(base, u32::try_from(primary.len()).unwrap())]),
                (2, &[(base + off_alpha, u32::try_from(alpha.len()).unwrap())]),
                (3, &[(base + off_depth, u32::try_from(depth.len()).unwrap())]),
                (4, &[(base + off_exif, u32::try_from(exif_block.len()).unwrap())]),
            ])
        },
        &mdat_body,
        8,
        |b| bmff(b"mdat", b),
    );

    let avif = read_avif(&bytes).unwrap();
    assert_eq!(avif.file_type.major_brand, FourCc::new(*b"mif1"));
    assert!(avif.file_type.is_still());
    assert!(!avif.file_type.is_animated());
    assert_eq!(avif.primary_item, primary);
    assert_eq!(avif.alpha_item.as_deref(), Some(alpha.as_slice()));
    assert!(avif.premultiplied_alpha);
    assert_eq!(avif.ispe, Some(ImageSpatialExtents { width: 640, height: 480 }));
    assert_eq!(avif.alpha_ispe, Some(ImageSpatialExtents { width: 640, height: 480 }));
    assert_eq!(avif.pixi, Some(PixelInformation { bits_per_channel: vec![10, 10, 10] }));
    assert_eq!(
        avif.av1c,
        Some(Av1Config {
            seq_profile: 0,
            seq_level_idx_0: 8,
            seq_tier_0: 1,
            high_bitdepth: true,
            twelve_bit: false,
            bit_depth: 10,
            monochrome: false,
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            chroma_sample_position: 2,
            initial_presentation_delay_present: true,
            initial_presentation_delay_minus_one: 3,
            config_obus: vec![0x0a, 0x02, 0x01, 0x02],
        })
    );
    let expected_nclx = NclxColor {
        color_primaries: 9,
        transfer_characteristics: 16,
        matrix_coefficients: 9,
        full_range: true,
    };
    assert_eq!(avif.nclx(), Some(expected_nclx));
    assert_eq!(avif.icc_profile(), Some(prof_icc.as_slice()));
    assert_eq!(
        avif.color_information,
        vec![
            ColorInformation::Nclx(expected_nclx),
            ColorInformation::UnrestrictedIcc(prof_icc.to_vec()),
        ]
    );
    assert_eq!(avif.irot, Some(ImageRotation { angle: 1 }));
    assert_eq!(avif.irot.unwrap().degrees_ccw(), 90);
    assert_eq!(avif.imir, Some(ImageMirror { axis: 1 }));
    assert!(avif.imir.unwrap().is_horizontal());
    assert!(!avif.imir.unwrap().is_vertical());
    assert_eq!(
        avif.transforms,
        vec![
            Transform::Rotation(ImageRotation { angle: 1 }),
            Transform::Mirror(ImageMirror { axis: 1 }),
        ]
    );
    assert_eq!(
        avif.clap,
        Some(CleanAperture {
            width_n: 600,
            width_d: 1,
            height_n: 400,
            height_d: 1,
            horiz_off_n: -4,
            horiz_off_d: 1,
            vert_off_n: 8,
            vert_off_d: 2,
        })
    );
    assert_eq!(avif.pasp, Some(PixelAspectRatio { h_spacing: 4, v_spacing: 3 }));
    assert_eq!(avif.exif.as_deref(), Some(tiff.as_slice()));
    assert!(avif.grid.is_none());

    // Also verify `rICC` colour information variant and 12-bit profile 2 `av1C`.
    let ricc = b"RESTRICTED-ICC";
    let ipco2 = bmff(
        b"ipco",
        &concat(&[&colr_icc(b"rICC", ricc), &bmff(b"av1C", &[0x81, 0x44, 0x60, 0x00])]),
    );
    let iprp2 = bmff(b"iprp", &concat(&[&ipco2, &ipma_v0(&[(1, &[(false, 1), (true, 2)])])]));
    let prefix2 = concat(&[&pitm_v0(1), &iinf_v0(&[infe_v2(1, b"av01", "")]), &iprp2]);
    let bytes2 = assemble_with_mdat(
        &ftyp(b"avif", 0, &[b"avif"]),
        &prefix2,
        |base| iloc_v0(&[(1, &[(base, 4)])]),
        b"DATA",
        8,
        |b| bmff(b"mdat", b),
    );
    let avif2 = read_avif(&bytes2).unwrap();
    assert_eq!(avif2.color_information, vec![ColorInformation::RestrictedIcc(ricc.to_vec())]);
    assert_eq!(avif2.av1c.unwrap().bit_depth, 12);
}

#[test]
fn grid_image_16bit_and_32bit_dimensions_preserve_dimg_order() {
    let grid_desc_16 = concat(&[
        &[0, 0, 1, 1], // version=0, flags=0, 2 rows, 2 cols
        &128u16.to_be_bytes(),
        &96u16.to_be_bytes(),
    ]);
    let t0 = b"TILE-0";
    let t1 = b"TILE-1";
    let t2 = b"TILE-2";
    let t3 = b"TILE-3";
    let mdat_body = concat(&[t1, t3, t2, t0]);
    let iinf = iinf_v0(&[
        infe_v2(1, b"grid", ""),
        infe_v2(2, b"av01", ""),
        infe_v2(3, b"av01", ""),
        infe_v2(4, b"av01", ""),
        infe_v2(5, b"av01", ""),
    ]);
    // Non-sequential dimg order: [5 (t0), 2 (t1), 4 (t2), 3 (t3)].
    let iref = iref_v0(&[(b"dimg", 1, &[5, 2, 4, 3])]);
    let prefix = concat(&[&hdlr(b"pict"), &pitm_v0(1), &iinf, &iref, &bmff(b"idat", &grid_desc_16)]);
    let bytes = assemble_with_mdat(
        &ftyp(b"avif", 0, &[b"avif"]),
        &prefix,
        |base| {
            iloc_v1(&[
                (1, 1, &[(0, u32::try_from(grid_desc_16.len()).unwrap())]),
                (2, 0, &[(base, 6)]),
                (3, 0, &[(base + 6, 6)]),
                (4, 0, &[(base + 12, 6)]),
                (5, 0, &[(base + 18, 6)]),
            ])
        },
        &mdat_body,
        8,
        |b| bmff(b"mdat", b),
    );
    let avif = read_avif(&bytes).unwrap();
    assert!(avif.primary_item.is_empty());
    let grid = avif.grid.unwrap();
    assert_eq!((grid.rows, grid.columns), (2, 2));
    assert_eq!((grid.output_width, grid.output_height), (128, 96));
    assert_eq!(grid.tiles, vec![t0.to_vec(), t1.to_vec(), t2.to_vec(), t3.to_vec()]);

    // 32-bit output dimensions (`flags = 1`, 12-byte descriptor).
    let grid_desc_32 = concat(&[
        &[0, 1, 0, 0], // 1x1
        &70_000u32.to_be_bytes(),
        &50_000u32.to_be_bytes(),
    ]);
    let prefix32 = concat(&[
        &pitm_v0(1),
        &iinf_v0(&[infe_v2(1, b"grid", ""), infe_v2(2, b"av01", "")]),
        &iref_v0(&[(b"dimg", 1, &[2])]),
        &bmff(b"idat", &grid_desc_32),
    ]);
    let bytes32 = assemble_with_mdat(
        &ftyp(b"avif", 0, &[b"avif"]),
        &prefix32,
        |base| iloc_v1(&[(1, 1, &[(0, 12)]), (2, 0, &[(base, 2)])]),
        b"OK",
        8,
        |b| bmff(b"mdat", b),
    );
    let grid32 = read_avif(&bytes32).unwrap().grid.unwrap();
    assert_eq!((grid32.output_width, grid32.output_height), (70_000, 50_000));
    assert_eq!(grid32.tiles, vec![b"OK".to_vec()]);
}

#[test]
fn idat_construction_method_multi_extent_and_zero_length() {
    let idat_payload = b"AAAA__BBBB_ALPHA";
    let ipco = bmff(b"ipco", &auxc(ALPHA_AUX_URN));
    let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma_v0(&[(2, &[(true, 1)])])]));
    let iinf = iinf_v0(&[infe_v2(1, b"av01", ""), infe_v2(2, b"av01", "")]);
    let iref = iref_v0(&[(b"auxl", 2, &[1])]);
    let iloc = iloc_v1(&[
        (1, 1, &[(0, 4), (6, 4)]), // non-contiguous extents -> "AAAABBBB"
        (2, 1, &[(11, 0)]),        // length=0 -> to end of idat -> "ALPHA"
    ]);
    let meta = full(
        b"meta",
        0,
        0,
        &concat(&[&hdlr(b"pict"), &pitm_v0(1), &iinf, &iprp, &iref, &bmff(b"idat", idat_payload), &iloc]),
    );
    let bytes = concat(&[&ftyp(b"avif", 0, &[b"avif"]), &meta]);
    let avif = read_avif(&bytes).unwrap();
    assert_eq!(avif.primary_item, b"AAAABBBB");
    assert_eq!(avif.alpha_item.as_deref(), Some(b"ALPHA".as_slice()));
}

#[test]
fn largesize_64bit_size_zero_to_eof_and_uuid_box() {
    let f = bmff_large(b"ftyp", b"avif\0\0\0\0avif");
    let uuid = bmff(b"uuid", &[0x55u8; 20]);
    let prefix = concat(&[&pitm_v0(1), &iinf_v0(&[infe_v2(1, b"av01", "")])]);
    let payload = b"WIDE-PAYLOAD";

    let wide = assemble_with_mdat(
        &f,
        &prefix,
        |off| iloc_v0(&[(1, &[(off, u32::try_from(payload.len()).unwrap())])]),
        payload,
        16,
        |b| bmff_large(b"mdat", b),
    );
    assert_eq!(read_avif(&wide).unwrap().primary_item, payload);

    // `uuid` skipped before `meta`, and `mdat` with `size = 0` extending to EOF.
    let f_and_uuid = concat(&[&f, &uuid]);
    let to_eof = assemble_with_mdat(
        &f_and_uuid,
        &prefix,
        |off| iloc_v0(&[(1, &[(off, u32::try_from(payload.len()).unwrap())])]),
        payload,
        8,
        |b| bmff_eof(b"mdat", b),
    );
    assert_eq!(read_avif(&to_eof).unwrap().primary_item, payload);

    // Nested `size = 0` boxes are invalid per ISO/IEC 14496-12 §4.2.
    let nested_in_meta = concat(&[&f, &full(b"meta", 0, 0, &bmff_eof(b"free", b"abc"))]);
    assert!(matches!(read_avif(&nested_in_meta), Err(AvifError::InvalidBox(_))));
    let nested_in_ipco = concat(&[
        &f,
        &full(
            b"meta",
            0,
            0,
            &bmff(b"iprp", &bmff(b"ipco", &bmff_eof(b"free", b"abc"))),
        ),
    ]);
    assert!(matches!(read_avif(&nested_in_ipco), Err(AvifError::InvalidBox(_))));

    // Exercise `ImageRotation::degrees_ccw` in a `const` context.
    const ROT_270: u16 = ImageRotation { angle: 3 }.degrees_ccw();
    assert_eq!(ROT_270, 270);
}

#[test]
fn wide_versions_v1_v2_v3_and_15bit_ipma() {
    let primary_id: u32 = 0x0001_0005;
    let pitm = full(b"pitm", 1, 0, &primary_id.to_be_bytes());
    let mut infe = Vec::new();
    infe.extend_from_slice(&primary_id.to_be_bytes());
    infe.extend_from_slice(&0u16.to_be_bytes());
    infe.extend_from_slice(b"av01");
    infe.push(0);
    let infe = full(b"infe", 3, 0, &infe);
    let iinf = full(b"iinf", 1, 0, &concat(&[&1u32.to_be_bytes(), &infe]));

    let ipco = bmff(b"ipco", &ispe(32, 24));
    let ipma = full(
        b"ipma",
        1,
        1,
        &concat(&[
            &1u32.to_be_bytes(),
            &primary_id.to_be_bytes(),
            &[1],
            &1u16.to_be_bytes(),
        ]),
    );
    let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma]));

    let build_iloc = |base: u32| {
        let mut body = vec![0x88, 0x84]; // offset=8, len=8, base=8, index=4
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&primary_id.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes()); // method = file
        body.extend_from_slice(&0u16.to_be_bytes()); // data_ref = 0
        body.extend_from_slice(&u64::from(base).to_be_bytes());
        body.extend_from_slice(&1u16.to_be_bytes()); // extent_count = 1
        body.extend_from_slice(&0u32.to_be_bytes()); // index
        body.extend_from_slice(&0u64.to_be_bytes()); // offset
        body.extend_from_slice(&4u64.to_be_bytes()); // length
        full(b"iloc", 2, 0, &body)
    };
    let bytes = assemble_with_mdat(
        &ftyp(b"avif", 0, &[b"avif"]),
        &concat(&[&pitm, &iinf, &iprp]),
        build_iloc,
        b"V2OK",
        8,
        |b| bmff(b"mdat", b),
    );
    let avif = read_avif(&bytes).unwrap();
    assert_eq!(avif.primary_item, b"V2OK");
    assert_eq!(avif.ispe, Some(ImageSpatialExtents { width: 32, height: 24 }));
}

#[test]
fn parses_real_hello_320_fixture() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../www/public/img/hello-320.avif");
    let bytes = std::fs::read(path).unwrap();
    let avif = read_avif(&bytes).unwrap();
    assert!(avif.file_type.is_still());
    assert!(!avif.file_type.is_animated());
    assert_eq!(avif.primary_item.len(), 461);
    assert_eq!(avif.alpha_item.as_ref().map(Vec::len), Some(38));
    assert!(!avif.premultiplied_alpha);
    assert_eq!(avif.ispe, Some(ImageSpatialExtents { width: 320, height: 200 }));
    assert_eq!(avif.alpha_ispe, Some(ImageSpatialExtents { width: 320, height: 200 }));
    assert_eq!(avif.pixi, Some(PixelInformation { bits_per_channel: vec![8, 8, 8] }));
    let av1c = avif.av1c.as_ref().unwrap();
    assert_eq!(av1c.seq_profile, 0);
    assert_eq!(av1c.bit_depth, 8);
    assert!(!av1c.monochrome);
    assert!(av1c.chroma_subsampling_x);
    assert!(av1c.chroma_subsampling_y);
}

#[test]
fn negative_truncated_and_corrupt_inputs() {
    assert_eq!(read_avif(&[]), Err(AvifError::UnexpectedEof));
    assert!(matches!(read_avif(&bmff(b"free", &[])), Err(AvifError::InvalidSignature(_))));
    assert!(matches!(read_avif(&ftyp(b"isom", 0, &[b"heic"])), Err(AvifError::InvalidSignature(_))));
    assert!(matches!(read_avif(&bmff(b"ftyp", b"avif\0\0\0\0ab")), Err(AvifError::InvalidBox(_))));
    assert!(matches!(read_avif(&[0, 0, 0, 4, b'f', b't', b'y', b'p']), Err(AvifError::InvalidBox(_))));

    let bad_large = concat(&[&1u32.to_be_bytes(), b"ftyp", &12u64.to_be_bytes()]);
    assert!(matches!(read_avif(&bad_large), Err(AvifError::InvalidBox(_))));

    let max_large = concat(&[&ftyp(b"avif", 0, &[b"avif"]), &1u32.to_be_bytes(), b"free", &u64::MAX.to_be_bytes()]);
    assert!(matches!(read_avif(&max_large), Err(AvifError::IntegerOverflow | AvifError::UnexpectedEof)));

    // Every strict prefix of a valid AVIF must fail without panicking.
    let valid = minimal_avif();
    for len in 0..valid.len() {
        assert!(read_avif(&valid[..len]).is_err(), "truncated prefix {len} unexpectedly succeeded");
    }

    // Missing/duplicate meta, wrong hdlr, missing pitm, out-of-range ipma, self-ref iref.
    let f = ftyp(b"avif", 0, &[b"avif"]);
    assert_eq!(read_avif(&f), Err(AvifError::MissingBox("meta")));
    let bad_hdlr = concat(&[&f, &full(b"meta", 0, 0, &hdlr(b"vide"))]);
    assert!(matches!(read_avif(&bad_hdlr), Err(AvifError::Unsupported(_))));
    let no_pitm = concat(&[&f, &full(b"meta", 0, 0, &iloc_v0(&[]))]);
    assert_eq!(read_avif(&no_pitm), Err(AvifError::MissingBox("pitm")));
    let bad_ipma = concat(&[
        &f,
        &full(
            b"meta",
            0,
            0,
            &concat(&[
                &pitm_v0(1),
                &iloc_v0(&[]),
                &bmff(b"iprp", &concat(&[&bmff(b"ipco", &[]), &ipma_v0(&[(1, &[(false, 5)])])])),
            ]),
        ),
    ]);
    assert!(matches!(read_avif(&bad_ipma), Err(AvifError::InvalidBox(_))));
    let self_ref = concat(&[
        &f,
        &full(b"meta", 0, 0, &concat(&[&pitm_v0(1), &iloc_v0(&[]), &iref_v0(&[(b"auxl", 1, &[1])])])),
    ]);
    assert!(matches!(read_avif(&self_ref), Err(AvifError::InvalidReference(_))));

    // Malformed properties: clap zero denom, pasp zero, av1C bad marker & profile mismatch, irot len, nclx len.
    for prop in [
        bmff(b"clap", &[0u8; 32]),
        bmff(b"pasp", &[0, 0, 0, 1, 0, 0, 0, 0]),
        bmff(b"av1C", &[0x01, 0x00, 0x00, 0x00]),
        bmff(b"av1C", &[0x81, 0x00, 0x60, 0x00]), // twelve_bit on profile 0
        bmff(b"irot", &[0, 1]),
        bmff(b"colr", b"nclx\0\x01"),
    ] {
        let bad = concat(&[
            &f,
            &full(b"meta", 0, 0, &concat(&[&pitm_v0(1), &iloc_v0(&[]), &bmff(b"iprp", &bmff(b"ipco", &prop))])),
        ]);
        assert!(matches!(read_avif(&bad), Err(AvifError::InvalidBox(_))));
    }

    // Out-of-bounds Exif TIFF offset.
    let bad_exif = assemble_with_mdat(
        &f,
        &concat(&[
            &pitm_v0(1),
            &iinf_v0(&[infe_v2(1, b"av01", ""), infe_v2(2, b"Exif", "")]),
            &iref_v0(&[(b"cdsc", 2, &[1])]),
        ]),
        |base| iloc_v0(&[(1, &[(base, 2)]), (2, &[(base + 2, 4)])]),
        &concat(&[b"OK", &10u32.to_be_bytes()]),
        8,
        |b| bmff(b"mdat", b),
    );
    assert!(matches!(read_avif(&bad_exif), Err(AvifError::InvalidBox(_))));

    // Mismatched grid dimg tile count.
    let bad_grid = concat(&[
        &f,
        &full(
            b"meta",
            0,
            0,
            &concat(&[
                &pitm_v0(1),
                &iinf_v0(&[infe_v2(1, b"grid", ""), infe_v2(2, b"av01", "")]),
                &iref_v0(&[(b"dimg", 1, &[2])]),
                &bmff(b"idat", &[0, 0, 1, 1, 0, 16, 0, 16]), // expects 4 tiles, only 1 given
                &iloc_v1(&[(1, 1, &[(0, 8)])]),
            ]),
        ),
    ]);
    assert!(matches!(read_avif(&bad_grid), Err(AvifError::InvalidReference(_))));
}

#[test]
fn negative_deep_nesting_and_box_count() {
    let f = ftyp(b"avif", 0, &[b"avif"]);
    let valid = minimal_avif();
    assert_eq!(
        read_avif_with_limits(&valid, ParseLimits::new().with_max_box_depth(3)),
        Err(AvifError::MaxDepthExceeded)
    );
    assert!(read_avif_with_limits(&valid, ParseLimits::new().with_max_box_depth(4)).is_ok());

    assert_eq!(
        read_avif_with_limits(&valid, ParseLimits::new().with_max_box_count(11)),
        Err(AvifError::MaxBoxCountExceeded)
    );
    assert!(read_avif_with_limits(&valid, ParseLimits::new().with_max_box_count(12)).is_ok());

    let mut nested_meco = Vec::new();
    for _ in 0..=DEFAULT_MAX_BOX_DEPTH {
        nested_meco = bmff(b"meco", &nested_meco);
    }
    assert_eq!(read_avif(&concat(&[&f, &nested_meco])), Err(AvifError::MaxDepthExceeded));

    let mut nested_meta = Vec::new();
    for _ in 0..=DEFAULT_MAX_BOX_DEPTH {
        nested_meta = full(b"meta", 0, 0, &nested_meta);
    }
    assert_eq!(read_avif(&concat(&[&f, &nested_meta])), Err(AvifError::MaxDepthExceeded));

    let mut many_boxes = f;
    for _ in 0..DEFAULT_MAX_BOX_COUNT {
        many_boxes.extend_from_slice(&bmff(b"free", &[]));
    }
    assert_eq!(read_avif(&many_boxes), Err(AvifError::MaxBoxCountExceeded));
}

#[test]
fn negative_bad_iloc_and_limits() {
    let f = ftyp(b"avif", 0, &[b"avif"]);
    let wrap = |iloc: Vec<u8>, mdat: &[u8]| {
        concat(&[&f, &full(b"meta", 0, 0, &concat(&[&pitm_v0(1), &iloc])), &bmff(b"mdat", mdat)])
    };

    // Invalid offset_size nibble (3).
    assert!(matches!(read_avif(&wrap(full(b"iloc", 0, 0, &[0x34, 0x00, 0, 0]), b"")), Err(AvifError::InvalidBox(_))));

    // External data_reference_index = 1.
    let ext_ref = full(b"iloc", 0, 0, &[0x44, 0x00, 0, 1, 0, 1, 0, 1, 0, 0]);
    assert!(matches!(read_avif(&wrap(ext_ref, b"")), Err(AvifError::Unsupported(_))));

    // Unsupported construction_method = 2 (item_offset) and reserved = 5.
    assert!(matches!(read_avif(&wrap(iloc_v1(&[(1, 2, &[(0, 1)])]), b"")), Err(AvifError::Unsupported(_))));
    assert!(matches!(read_avif(&wrap(iloc_v1(&[(1, 5, &[(0, 1)])]), b"")), Err(AvifError::InvalidBox(_))));

    // u64 offset overflow (base_offset + extent_offset).
    let overflow = full(
        b"iloc",
        0,
        0,
        &concat(&[
            &[0x88, 0x80],
            &1u16.to_be_bytes(),
            &1u16.to_be_bytes(),
            &0u16.to_be_bytes(),
            &u64::MAX.to_be_bytes(),
            &1u16.to_be_bytes(),
            &1u64.to_be_bytes(),
            &1u64.to_be_bytes(),
        ]),
    );
    assert_eq!(read_avif(&wrap(overflow, b"X")), Err(AvifError::IntegerOverflow));

    // Extent outside mdat (offset 0 points into ftyp).
    assert!(matches!(read_avif(&wrap(iloc_v0(&[(1, &[(0, 4)])]), b"ABCD")), Err(AvifError::InvalidLocation(_))));

    // Extent crossing mdat boundary.
    let crosses = assemble_with_mdat(
        &f,
        &pitm_v0(1),
        |base| iloc_v0(&[(1, &[(base + 2, 10)])]),
        b"ABCD",
        8,
        |b| bmff(b"mdat", b),
    );
    assert!(matches!(read_avif(&crosses), Err(AvifError::InvalidLocation(_))));

    // Missing idat for construction_method = 1.
    assert_eq!(read_avif(&wrap(iloc_v1(&[(1, 1, &[(0, 1)])]), b"")), Err(AvifError::MissingBox("idat")));

    // Zero extents on primary item.
    assert!(matches!(read_avif(&wrap(iloc_v0(&[(1, &[])]), b"ABCD")), Err(AvifError::InvalidLocation(_))));

    // Duplicate item_id in iloc.
    let dup = iloc_v0(&[(1, &[(0, 1)]), (1, &[(0, 1)])]);
    assert!(matches!(read_avif(&wrap(dup, b"A")), Err(AvifError::InvalidBox(_))));

    // Zero-byte-extent amplification (extent_bytes == 0, extent_count == 2).
    let zero_amp = full(b"iloc", 0, 0, &[0x00, 0x00, 0, 1, 0, 1, 0, 0, 0, 2]);
    assert!(matches!(read_avif(&wrap(zero_amp, b"A")), Err(AvifError::LimitExceeded(_))));

    // Repeated overlapping extents exceeding file length.
    let amp = assemble_with_mdat(
        &f,
        &pitm_v0(1),
        |base| {
            let repeated = [(base, 16u32); 32];
            iloc_v0(&[(1, &repeated)])
        },
        &[0xaa; 16],
        8,
        |b| bmff(b"mdat", b),
    );
    assert!(matches!(read_avif(&amp), Err(AvifError::LimitExceeded(_))));

    // `max_item_bytes` limit exceeded on valid AVIF.
    let valid = minimal_avif();
    assert!(matches!(
        read_avif_with_limits(&valid, ParseLimits::new().with_max_item_bytes(4)),
        Err(AvifError::LimitExceeded(_))
    ));

    // Verify `Display` and `core::error::Error` formatting.
    let err: &dyn core::error::Error = &AvifError::MissingBox("meta");
    assert_eq!(err.to_string(), "missing required 'meta' box");
}

#[test]
fn ipma_essential_unknown_property_handling() {
    let f = ftyp(b"avif", 0, &[b"avif"]);
    let unknown_prop = bmff(b"unkn", b"1234");
    let build = |assocs: &[(u16, &[(bool, u8)])]| {
        let ipco = bmff(b"ipco", &concat(&[&unknown_prop, &auxc(ALPHA_AUX_URN)]));
        let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma_v0(assocs)]));
        let iinf = iinf_v0(&[
            infe_v2(1, b"av01", ""),
            infe_v2(2, b"av01", ""),
            infe_v2(99, b"av01", ""),
        ]);
        let iref = iref_v0(&[(b"auxl", 2, &[1])]);
        let prefix = concat(&[&pitm_v0(1), &iinf, &iprp, &iref]);
        assemble_with_mdat(
            &f,
            &prefix,
            |base| iloc_v0(&[(1, &[(base, 2)]), (2, &[(base + 2, 2)])]),
            b"PAAB",
            8,
            |b| bmff(b"mdat", b),
        )
    };

    // Unknown non-essential property on primary + unknown essential property on unused item 99: ok.
    let ok = build(&[(1, &[(false, 1)]), (2, &[(true, 2)]), (99, &[(true, 1)])]);
    let parsed = read_avif(&ok).unwrap();
    assert_eq!(parsed.primary_item, b"PA");
    assert_eq!(parsed.alpha_item.as_deref(), Some(b"AB".as_slice()));

    // Unknown essential property on primary item: rejected.
    let bad_primary = build(&[(1, &[(true, 1)]), (2, &[(true, 2)])]);
    assert!(matches!(read_avif(&bad_primary), Err(AvifError::Unsupported(_))));

    // Unknown essential property on alpha item: rejected.
    let bad_alpha = build(&[(2, &[(true, 2), (true, 1)])]);
    assert!(matches!(read_avif(&bad_alpha), Err(AvifError::Unsupported(_))));

    // Unknown essential property on a selected grid tile: rejected.
    let grid_ipco = bmff(b"ipco", &unknown_prop);
    let grid_iprp = bmff(b"iprp", &concat(&[&grid_ipco, &ipma_v0(&[(2, &[(true, 1)])])]));
    let grid_prefix = concat(&[
        &pitm_v0(1),
        &iinf_v0(&[infe_v2(1, b"grid", ""), infe_v2(2, b"av01", "")]),
        &iref_v0(&[(b"dimg", 1, &[2])]),
        &grid_iprp,
        &bmff(b"idat", &[0, 0, 0, 0, 0, 8, 0, 8]),
    ]);
    let bad_tile = assemble_with_mdat(
        &f,
        &grid_prefix,
        |base| iloc_v1(&[(1, 1, &[(0, 8)]), (2, 0, &[(base, 2)])]),
        b"T0",
        8,
        |b| bmff(b"mdat", b),
    );
    assert!(matches!(read_avif(&bad_tile), Err(AvifError::Unsupported(_))));
}

#[test]
fn oversized_icc_profile_limit_and_primary_item_type() {
    let f = ftyp(b"avif", 0, &[b"avif"]);
    let icc = [0xABu8; 32];
    let build = |kind: &[u8; 4], essential: bool, include_iinf: bool| {
        let ipco = bmff(b"ipco", &concat(&[&colr_icc(kind, &icc), &auxc(ALPHA_AUX_URN)]));
        let iprp = bmff(
            b"iprp",
            &concat(&[&ipco, &ipma_v0(&[(1, &[(essential, 1)]), (2, &[(true, 2)])])]),
        );
        let iinf = if include_iinf {
            iinf_v0(&[infe_v2(1, b"av01", ""), infe_v2(2, b"av01", "")])
        } else {
            Vec::new()
        };
        let iref = iref_v0(&[(b"auxl", 2, &[1])]);
        let prefix = concat(&[&pitm_v0(1), &iinf, &iprp, &iref]);
        assemble_with_mdat(
            &f,
            &prefix,
            |base| iloc_v0(&[(1, &[(base, 2)]), (2, &[(base + 2, 2)])]),
            b"PAAB",
            8,
            |b| bmff(b"mdat", b),
        )
    };

    let strict = ParseLimits::new().with_max_metadata_bytes(16);
    let ignore = strict.with_ignore_oversized_icc(true);

    for kind in [b"prof", b"rICC"] {
        let non_essential = build(kind, false, true);
        assert!(matches!(
            read_avif_with_limits(&non_essential, strict),
            Err(AvifError::LimitExceeded(_))
        ));
        let parsed = read_avif_with_limits(&non_essential, ignore).unwrap();
        assert_eq!(parsed.primary_item, b"PA");
        assert_eq!(parsed.primary_item_type, Some(FourCc::AV01));
        assert_eq!(parsed.icc_profile(), None);

        let essential = build(kind, true, true);
        assert!(matches!(
            read_avif_with_limits(&essential, ignore),
            Err(AvifError::LimitExceeded(_))
        ));
    }

    // Essential oversized ICC on alpha item is also rejected when `ignore_oversized_icc` is set.
    let alpha_ipco = bmff(b"ipco", &concat(&[&colr_icc(b"prof", &icc), &auxc(ALPHA_AUX_URN)]));
    let alpha_iprp = bmff(
        b"iprp",
        &concat(&[&alpha_ipco, &ipma_v0(&[(2, &[(true, 2), (true, 1)])])]),
    );
    let alpha_prefix = concat(&[
        &pitm_v0(1),
        &iinf_v0(&[infe_v2(1, b"av01", ""), infe_v2(2, b"av01", "")]),
        &alpha_iprp,
        &iref_v0(&[(b"auxl", 2, &[1])]),
    ]);
    let bad_alpha = assemble_with_mdat(
        &f,
        &alpha_prefix,
        |base| iloc_v0(&[(1, &[(base, 2)]), (2, &[(base + 2, 2)])]),
        b"PAAB",
        8,
        |b| bmff(b"mdat", b),
    );
    assert!(matches!(
        read_avif_with_limits(&bad_alpha, ignore),
        Err(AvifError::LimitExceeded(_))
    ));

    // Missing `iinf` leaves `primary_item_type` as `None`.
    let no_iinf = build(b"prof", false, false);
    let parsed_no_iinf = read_avif_with_limits(&no_iinf, ignore).unwrap();
    assert_eq!(parsed_no_iinf.primary_item_type, None);
}
