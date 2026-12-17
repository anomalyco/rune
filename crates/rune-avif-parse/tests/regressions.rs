//! Regression tests for `rune-avif-parse` (`meco`/`mere`, legacy HEIF alpha URN,
//! `Exif` essential properties, and reserved-bit validation).

use rune_avif_parse::{
    AvifError, ImageMirror, ImageRotation, ParseLimits, read_avif, read_avif_with_limits,
};

fn bmff(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = u32::try_from(8 + body.len()).unwrap();
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&size.to_be_bytes());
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

fn ftyp_avif() -> Vec<u8> {
    bmff(b"ftyp", b"avif\0\0\0\0mif1avif")
}

fn hdlr_pict() -> Vec<u8> {
    let mut body = Vec::with_capacity(21);
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(b"pict");
    body.extend_from_slice(&[0u8; 12]);
    body.push(0);
    full(b"hdlr", 0, 0, &body)
}

fn pitm_v0(id: u16) -> Vec<u8> {
    full(b"pitm", 0, 0, &id.to_be_bytes())
}

fn infe_v2(id: u16, kind: &[u8; 4]) -> Vec<u8> {
    let mut body = Vec::with_capacity(9);
    body.extend_from_slice(&id.to_be_bytes());
    body.extend_from_slice(&0u16.to_be_bytes());
    body.extend_from_slice(kind);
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

fn auxc(urn: &str) -> Vec<u8> {
    let mut body = urn.as_bytes().to_vec();
    body.push(0);
    full(b"auxC", 0, 0, &body)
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
    meta_prefix: &[u8],
    build_iloc: impl Fn(u32) -> Vec<u8>,
    mdat_body: &[u8],
) -> Vec<u8> {
    let f = ftyp_avif();
    let placeholder = build_iloc(0);
    let mdat_off =
        u32::try_from(f.len() + 12 + meta_prefix.len() + placeholder.len() + 8).unwrap();
    let iloc = build_iloc(mdat_off);
    assert_eq!(iloc.len(), placeholder.len());
    let meta = full(b"meta", 0, 0, &concat(&[meta_prefix, &iloc]));
    let mdat = bmff(b"mdat", mdat_body);
    concat(&[&f, &meta, &mdat])
}

#[test]
fn meco_with_mere_and_secondary_meta_parses_and_counts_budget() {
    let prefix = concat(&[&hdlr_pict(), &pitm_v0(1), &iinf_v0(&[infe_v2(1, b"av01")])]);
    let payload = b"AV1";
    // 8 boxes: ftyp, meta, hdlr, pitm, iinf, infe, iloc, mdat (max depth index 2).
    let base = assemble_with_mdat(&prefix, |off| iloc_v0(&[(1, &[(off, 3)])]), payload);
    assert_eq!(
        read_avif_with_limits(&base, ParseLimits::new().with_max_box_count(7)),
        Err(AvifError::MaxBoxCountExceeded)
    );
    assert!(read_avif_with_limits(&base, ParseLimits::new().with_max_box_count(8)).is_ok());

    // ISO/IEC 14496-12 §8.11.15.2: FullBox(4) + two handler FourCCs(8) + relation(1) = 13 bytes.
    let mere = full(b"mere", 0, 0, b"pictpict\x01");
    assert_eq!(mere.len(), 21);

    let secondary_meta = full(b"meta", 0, 0, &concat(&[&hdlr_pict(), &bmff(b"free", b"pad")]));
    // +5 boxes: meco (d0), mere (d1 leaf), secondary meta (d1), hdlr (d2), free (d2) -> 13 total.
    let with_meco = concat(&[&base, &bmff(b"meco", &concat(&[&mere, &secondary_meta]))]);
    assert_eq!(
        read_avif_with_limits(&with_meco, ParseLimits::new().with_max_box_count(12)),
        Err(AvifError::MaxBoxCountExceeded)
    );
    let parsed = read_avif_with_limits(&with_meco, ParseLimits::new().with_max_box_count(13))
        .expect("meco with mere leaf and secondary meta should parse");
    assert_eq!(parsed.primary_item, payload);

    assert_eq!(
        read_avif_with_limits(&with_meco, ParseLimits::new().with_max_box_depth(2)),
        Err(AvifError::MaxDepthExceeded)
    );
    assert!(read_avif_with_limits(&with_meco, ParseLimits::new().with_max_box_depth(3)).is_ok());

    // Adding a second `mere` leaf increments the visited box count by exactly 1 (14 total).
    let with_two_mere =
        concat(&[&base, &bmff(b"meco", &concat(&[&mere, &mere, &secondary_meta]))]);
    assert_eq!(
        read_avif_with_limits(&with_two_mere, ParseLimits::new().with_max_box_count(13)),
        Err(AvifError::MaxBoxCountExceeded)
    );
    assert!(read_avif_with_limits(&with_two_mere, ParseLimits::new().with_max_box_count(14)).is_ok());
}

#[test]
fn heif_legacy_alpha_auxc_urn_resolves_alpha_and_prem() {
    let primary = b"PRIMARY_AV1";
    let alpha = b"ALPHA_AV1";
    let p_len = u32::try_from(primary.len()).unwrap();
    let a_len = u32::try_from(alpha.len()).unwrap();

    let build_with_urn = |urn: &str, prem: bool| {
        let ipco = bmff(b"ipco", &auxc(urn));
        let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma_v0(&[(2, &[(true, 1)])])]));
        let iinf = iinf_v0(&[infe_v2(1, b"av01"), infe_v2(2, b"av01")]);
        let iref = if prem {
            iref_v0(&[(b"auxl", 2, &[1]), (b"prem", 1, &[2])])
        } else {
            iref_v0(&[(b"auxl", 2, &[1])])
        };
        let prefix = concat(&[&hdlr_pict(), &pitm_v0(1), &iinf, &iprp, &iref]);
        let mdat_body = concat(&[primary.as_slice(), alpha.as_slice()]);
        assemble_with_mdat(
            &prefix,
            |base| iloc_v0(&[(1, &[(base, p_len)]), (2, &[(base + p_len, a_len)])]),
            &mdat_body,
        )
    };

    let straight = read_avif(&build_with_urn("urn:mpeg:hevc:2015:auxid:1", false)).unwrap();
    assert_eq!(straight.primary_item, primary);
    assert_eq!(straight.alpha_item.as_deref(), Some(alpha.as_slice()));
    assert!(!straight.premultiplied_alpha);

    let prem = read_avif(&build_with_urn("urn:mpeg:hevc:2015:auxid:1", true)).unwrap();
    assert_eq!(prem.primary_item, primary);
    assert_eq!(prem.alpha_item.as_deref(), Some(alpha.as_slice()));
    assert!(prem.premultiplied_alpha);

    // Non-alpha legacy HEIF auxiliary URN (depth = auxid:2) remains ignored.
    let depth = read_avif(&build_with_urn("urn:mpeg:hevc:2015:auxid:2", true)).unwrap();
    assert!(depth.alpha_item.is_none());
    assert!(!depth.premultiplied_alpha);
}

#[test]
fn exif_essential_unknown_property_and_reserved_bits_rejected() {
    let unknown_prop = bmff(b"unkn", b"1234");
    let tiff = b"II*\0\x08\0\0\0";
    let exif_block = concat(&[&0u32.to_be_bytes(), tiff.as_slice()]);
    let exif_len = u32::try_from(exif_block.len()).unwrap();

    let build_exif = |assocs: &[(u16, &[(bool, u8)])], include_exif_iloc: bool| {
        let ipco = bmff(b"ipco", &unknown_prop);
        let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma_v0(assocs)]));
        let iinf = iinf_v0(&[infe_v2(1, b"av01"), infe_v2(2, b"Exif"), infe_v2(3, b"Exif")]);
        let iref = iref_v0(&[(b"cdsc", 2, &[1])]);
        let prefix = concat(&[&hdlr_pict(), &pitm_v0(1), &iinf, &iprp, &iref]);
        let mdat_body = concat(&[b"OK".as_slice(), &exif_block]);
        assemble_with_mdat(
            &prefix,
            |base| {
                if include_exif_iloc {
                    iloc_v0(&[(1, &[(base, 2)]), (2, &[(base + 2, exif_len)])])
                } else {
                    iloc_v0(&[(1, &[(base, 2)])])
                }
            },
            &mdat_body,
        )
    };

    // Non-essential unknown on selected Exif + essential unknown on unreferenced Exif: ok.
    let ok_exif = read_avif(&build_exif(&[(2, &[(false, 1)]), (3, &[(true, 1)])], true)).unwrap();
    assert_eq!(ok_exif.primary_item, b"OK");
    assert_eq!(ok_exif.exif.as_deref(), Some(tiff.as_slice()));

    // Essential unknown on selected Exif: rejected before resolving payload (even without iloc).
    assert!(matches!(
        read_avif(&build_exif(&[(2, &[(true, 1)])], true)),
        Err(AvifError::Unsupported(_))
    ));
    assert!(matches!(
        read_avif(&build_exif(&[(2, &[(true, 1)])], false)),
        Err(AvifError::Unsupported(_))
    ));

    let build_with_prop = |prop: &[u8]| {
        let ipco = bmff(b"ipco", prop);
        let iprp = bmff(b"iprp", &concat(&[&ipco, &ipma_v0(&[(1, &[(true, 1)])])]));
        let prefix =
            concat(&[&hdlr_pict(), &pitm_v0(1), &iinf_v0(&[infe_v2(1, b"av01")]), &iprp]);
        assemble_with_mdat(&prefix, |base| iloc_v0(&[(1, &[(base, 2)])]), b"OK")
    };

    for angle in 0u8..=3 {
        let parsed = read_avif(&build_with_prop(&bmff(b"irot", &[angle]))).unwrap();
        assert_eq!(parsed.irot, Some(ImageRotation { angle }));
    }
    for byte in 4u8..=u8::MAX {
        assert!(matches!(
            read_avif(&build_with_prop(&bmff(b"irot", &[byte]))),
            Err(AvifError::InvalidBox(_))
        ));
    }

    for axis in 0u8..=1 {
        let parsed = read_avif(&build_with_prop(&bmff(b"imir", &[axis]))).unwrap();
        assert_eq!(parsed.imir, Some(ImageMirror { axis }));
    }
    for byte in 2u8..=u8::MAX {
        assert!(matches!(
            read_avif(&build_with_prop(&bmff(b"imir", &[byte]))),
            Err(AvifError::InvalidBox(_))
        ));
    }

    let build_grid = |flags: u8, wide: bool| {
        let desc = if wide {
            concat(&[&[0, flags, 0, 0], &8u32.to_be_bytes(), &8u32.to_be_bytes()])
        } else {
            concat(&[&[0, flags, 0, 0], &8u16.to_be_bytes(), &8u16.to_be_bytes()])
        };
        let desc_len = u32::try_from(desc.len()).unwrap();
        let prefix = concat(&[
            &hdlr_pict(),
            &pitm_v0(1),
            &iinf_v0(&[infe_v2(1, b"grid"), infe_v2(2, b"av01")]),
            &iref_v0(&[(b"dimg", 1, &[2])]),
            &bmff(b"idat", &desc),
        ]);
        assemble_with_mdat(
            &prefix,
            |base| iloc_v1(&[(1, 1, &[(0, desc_len)]), (2, 0, &[(base, 2)])]),
            b"T0",
        )
    };

    let grid16 = read_avif(&build_grid(0, false)).unwrap().grid.unwrap();
    assert_eq!((grid16.output_width, grid16.output_height), (8, 8));
    assert_eq!(grid16.tiles, vec![b"T0".to_vec()]);

    let grid32 = read_avif(&build_grid(1, true)).unwrap().grid.unwrap();
    assert_eq!((grid32.output_width, grid32.output_height), (8, 8));
    assert_eq!(grid32.tiles, vec![b"T0".to_vec()]);

    for flags in 2u8..=u8::MAX {
        assert!(matches!(
            read_avif(&build_grid(flags, (flags & 1) != 0)),
            Err(AvifError::InvalidBox(_))
        ));
    }
}
