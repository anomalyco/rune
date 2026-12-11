use std::sync::Arc;

use parley::fontique::{Blob, Collection, CollectionOptions, FontStyle};

use super::*;

fn build_sfnt(sfnt_tag: [u8; 4], tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut sorted: Vec<_> = tables.iter().collect();
    sorted.sort_by_key(|(tag, _)| *tag);
    let num_tables = sorted.len() as u16;
    let header_len = 12 + sorted.len() * 16;
    let mut out = Vec::with_capacity(header_len + 256);
    out.extend_from_slice(&sfnt_tag);
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]); // searchRange, entrySelector, rangeShift

    let mut data_offset = header_len;
    for (tag, data) in &sorted {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes()); // checksum
        out.extend_from_slice(&(data_offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        data_offset += (data.len() + 3) & !3;
    }
    for (_, data) in &sorted {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn build_name_table(records: &[(u16, u16, u16, u16, Vec<u8>)]) -> Vec<u8> {
    let count = records.len() as u16;
    let string_offset = (6 + records.len() * 12) as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // format 0
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&string_offset.to_be_bytes());
    let mut strings = Vec::new();
    for (platform, encoding, lang, name_id, bytes) in records {
        let off = strings.len() as u16;
        let len = bytes.len() as u16;
        out.extend_from_slice(&platform.to_be_bytes());
        out.extend_from_slice(&encoding.to_be_bytes());
        out.extend_from_slice(&lang.to_be_bytes());
        out.extend_from_slice(&name_id.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
        strings.extend_from_slice(bytes);
    }
    out.extend_from_slice(&strings);
    out
}

fn utf16be(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_be_bytes());
    }
    out
}

fn build_os2(weight_class: u16, fs_selection: u16) -> Vec<u8> {
    let mut out = vec![0u8; 78];
    out[4..6].copy_from_slice(&weight_class.to_be_bytes());
    out[62..64].copy_from_slice(&fs_selection.to_be_bytes());
    out
}

fn build_head(mac_style: u16) -> Vec<u8> {
    let mut out = vec![0u8; 54];
    out[44..46].copy_from_slice(&mac_style.to_be_bytes());
    out
}

fn build_fvar(axes: &[([u8; 4], f32, f32, f32)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
    out.extend_from_slice(&16u16.to_be_bytes()); // axesArrayOffset
    out.extend_from_slice(&2u16.to_be_bytes()); // reserved
    out.extend_from_slice(&(axes.len() as u16).to_be_bytes()); // axisCount
    out.extend_from_slice(&20u16.to_be_bytes()); // axisSize
    out.extend_from_slice(&0u16.to_be_bytes()); // instanceCount
    out.extend_from_slice(&0u16.to_be_bytes()); // instanceSize
    for &(tag, min, def, max) in axes {
        out.extend_from_slice(&tag);
        out.extend_from_slice(&((min as f64 * 65536.0).round() as i32).to_be_bytes());
        out.extend_from_slice(&((def as f64 * 65536.0).round() as i32).to_be_bytes());
        out.extend_from_slice(&((max as f64 * 65536.0).round() as i32).to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes()); // flags
        out.extend_from_slice(&256u16.to_be_bytes()); // axisNameID
    }
    out
}

fn minimal_cmap() -> Vec<u8> {
    vec![0, 0, 0, 0]
}

#[test]
fn bundled_fonts_match_fontique_collection_without_cloning() {
    let bundled: &[(&str, &'static [u8])] = &[
        (
            "Inter-Regular",
            include_bytes!("../../../assets/Inter-Regular.ttf"),
        ),
        (
            "Inter-Medium",
            include_bytes!("../../../assets/Inter-Medium.ttf"),
        ),
        (
            "Inter-SemiBold",
            include_bytes!("../../../assets/Inter-SemiBold.ttf"),
        ),
        (
            "IBMPlexMono-Regular",
            include_bytes!("../../../assets/IBMPlexMono-Regular.ttf"),
        ),
    ];

    for &(label, bytes) in bundled {
        let got = extract_face0_meta(bytes).unwrap_or_else(|| panic!("{label}: expected metadata"));

        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: false,
        });
        let registered = collection.register_fonts(Blob::new(Arc::new(bytes)), None);
        let (family_id, faces) = registered
            .first()
            .unwrap_or_else(|| panic!("{label}: fontique registered no face"));
        let expected_family = collection.family_name(*family_id).expect("family name");
        let face = faces.iter().find(|f| f.index() == 0).expect("face 0");
        let expected_wght = face
            .axes()
            .iter()
            .find(|a| a.tag.to_be_bytes() == *b"wght")
            .map(|a| (a.min, a.max));
        let expected_style = match face.style() {
            FontStyle::Normal => PageFontStyle::Normal,
            FontStyle::Italic => PageFontStyle::Italic,
            FontStyle::Oblique(_) => PageFontStyle::Oblique,
        };

        assert_eq!(got.family, expected_family, "{label}: family mismatch");
        assert_eq!(
            got.weight,
            face.weight().value(),
            "{label}: weight mismatch"
        );
        assert_eq!(got.wght_axis, expected_wght, "{label}: wght axis mismatch");
        assert_eq!(got.style, expected_style, "{label}: style mismatch");
    }
}

#[test]
fn extracts_typographic_family_variable_wght_axis_styles_and_head_fallback() {
    // 1. Typographic name (ID 16, English US 0x0409) wins over legacy family (ID 1) and other languages,
    //    with OS/2 italic + variable fvar wght axis.
    let name = build_name_table(&[
        (3, 1, 0x0409, NAME_ID_FAMILY, utf16be("Legacy Sans Bold")),
        (
            3,
            1,
            0x040C,
            NAME_ID_TYPOGRAPHIC_FAMILY,
            utf16be("Famille Francaise"),
        ),
        (
            3,
            1,
            0x0409,
            NAME_ID_TYPOGRAPHIC_FAMILY,
            utf16be("Modern Sans"),
        ),
    ]);
    let variable_italic = build_sfnt(
        SFNT_TRUETYPE,
        &[
            (*b"cmap", minimal_cmap()),
            (*b"name", name),
            (*b"OS/2", build_os2(500, OS2_SELECTION_ITALIC)),
            (
                *b"fvar",
                build_fvar(&[
                    (*b"opsz", 14.0, 14.0, 32.0),
                    (*b"wght", 100.0, 400.0, 900.0),
                ]),
            ),
        ],
    );
    let meta = extract_face0_meta(&variable_italic).expect("variable italic meta");
    assert_eq!(meta.family, "Modern Sans");
    assert_eq!(meta.weight, 500.0);
    assert_eq!(meta.wght_axis, Some((100.0, 900.0)));
    assert_eq!(meta.style, PageFontStyle::Italic);
    assert_eq!(meta.style.as_css(), "italic");

    // 2. MacRoman NameId 1 fallback + OS/2 oblique bit + CFF ("OTTO") flavor.
    let mut mac_name_bytes = b"Caf".to_vec();
    mac_name_bytes.push(0x8E); // MacRoman U+00E9 ('é')
    let mac_oblique = build_sfnt(
        SFNT_CFF,
        &[
            (*b"cmap", minimal_cmap()),
            (
                *b"name",
                build_name_table(&[(1, 0, 0, NAME_ID_FAMILY, mac_name_bytes)]),
            ),
            (*b"OS/2", build_os2(450, OS2_SELECTION_OBLIQUE)),
        ],
    );
    let meta = extract_face0_meta(&mac_oblique).expect("mac roman oblique meta");
    assert_eq!(meta.family, "Café");
    assert_eq!(meta.weight, 450.0);
    assert_eq!(meta.wght_axis, None);
    assert_eq!(meta.style, PageFontStyle::Oblique);
    assert_eq!(meta.style.as_css(), "oblique");

    // 3. No OS/2 table: falls back to head.macStyle (Bold + Italic -> 700, italic).
    let head_only = build_sfnt(
        SFNT_APPLE_TRUE,
        &[
            (*b"cmap", minimal_cmap()),
            (
                *b"name",
                build_name_table(&[(0, 3, 0, NAME_ID_FAMILY, utf16be("HeadOnly"))]),
            ),
            (
                *b"head",
                build_head(HEAD_MAC_STYLE_BOLD | HEAD_MAC_STYLE_ITALIC),
            ),
        ],
    );
    let meta = extract_face0_meta(&head_only).expect("head fallback meta");
    assert_eq!(meta.family, "HeadOnly");
    assert_eq!(meta.weight, 700.0);
    assert_eq!(meta.style, PageFontStyle::Italic);
}

#[test]
fn ttc_collection_reads_only_face_zero_and_rejects_invalid_or_hvgl_inputs() {
    // Build a 2-face TTC where face 0 is "FirstFace" (400) and face 1 is "SecondFace" (700).
    let cmap = minimal_cmap();
    let name0 = build_name_table(&[(3, 1, 0x0409, NAME_ID_FAMILY, utf16be("FirstFace"))]);
    let os2_0 = build_os2(400, 0);
    let name1 = build_name_table(&[(3, 1, 0x0409, NAME_ID_FAMILY, utf16be("SecondFace"))]);
    let os2_1 = build_os2(700, OS2_SELECTION_ITALIC);

    // TTC header (12 B + 2 * 4 B = 20 B) + two 3-table directories (60 B each = 120 B).
    let face0_off = 20u32;
    let face1_off = 20u32 + 60;
    let mut data_off = 20 + 120;
    let mut tables_blob = Vec::new();
    let mut push_table = |bytes: &[u8]| -> (u32, u32) {
        let off = data_off as u32;
        tables_blob.extend_from_slice(bytes);
        while tables_blob.len() % 4 != 0 {
            tables_blob.push(0);
        }
        data_off = 20 + 120 + tables_blob.len();
        (off, bytes.len() as u32)
    };
    let (cmap_off, cmap_len) = push_table(&cmap);
    let (name0_off, name0_len) = push_table(&name0);
    let (os2_0_off, os2_0_len) = push_table(&os2_0);
    let (name1_off, name1_len) = push_table(&name1);
    let (os2_1_off, os2_1_len) = push_table(&os2_1);

    let mut ttc = Vec::new();
    ttc.extend_from_slice(&TTC_TAG);
    ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    ttc.extend_from_slice(&2u32.to_be_bytes());
    ttc.extend_from_slice(&face0_off.to_be_bytes());
    ttc.extend_from_slice(&face1_off.to_be_bytes());

    let write_dir = |buf: &mut Vec<u8>, entries: [([u8; 4], u32, u32); 3]| {
        buf.extend_from_slice(&SFNT_TRUETYPE);
        buf.extend_from_slice(&3u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        for (tag, off, len) in entries {
            buf.extend_from_slice(&tag);
            buf.extend_from_slice(&0u32.to_be_bytes());
            buf.extend_from_slice(&off.to_be_bytes());
            buf.extend_from_slice(&len.to_be_bytes());
        }
    };
    write_dir(
        &mut ttc,
        [
            (*b"OS/2", os2_0_off, os2_0_len),
            (*b"cmap", cmap_off, cmap_len),
            (*b"name", name0_off, name0_len),
        ],
    );
    write_dir(
        &mut ttc,
        [
            (*b"OS/2", os2_1_off, os2_1_len),
            (*b"cmap", cmap_off, cmap_len),
            (*b"name", name1_off, name1_len),
        ],
    );
    ttc.extend_from_slice(&tables_blob);

    let meta = extract_face0_meta(&ttc).expect("ttc face 0");
    assert_eq!(meta.family, "FirstFace");
    assert_eq!(meta.weight, 400.0);
    assert_eq!(meta.style, PageFontStyle::Normal);

    // Reject HVGL fonts, fonts missing cmap, empty/truncated bytes, and unknown headers.
    let hvgl = build_sfnt(
        SFNT_TRUETYPE,
        &[
            (*b"cmap", minimal_cmap()),
            (*b"hvgl", vec![0, 0, 0, 0]),
            (
                *b"name",
                build_name_table(&[(3, 1, 0x0409, NAME_ID_FAMILY, utf16be("Hvgl"))]),
            ),
        ],
    );
    assert_eq!(extract_face0_meta(&hvgl), None);

    let no_cmap = build_sfnt(
        SFNT_TRUETYPE,
        &[(
            *b"name",
            build_name_table(&[(3, 1, 0x0409, NAME_ID_FAMILY, utf16be("NoCmap"))]),
        )],
    );
    assert_eq!(extract_face0_meta(&no_cmap), None);
    assert_eq!(extract_face0_meta(&[]), None);
    assert_eq!(extract_face0_meta(b"not a font"), None);
    assert_eq!(
        extract_face0_meta(b"ttcf\x00\x01\x00\x00\x00\x00\x00\x00"),
        None
    );
}

#[test]
fn write_weight_descriptor_prefers_declared_range_then_wght_axis_then_static_weight() {
    let mut buf = String::new();
    write_weight_descriptor(&mut buf, 450.0, Some((100.0, 900.0)), Some((100.0, 599.0)));
    assert_eq!(buf, "100 599");

    write_weight_descriptor(&mut buf, 400.0, Some((100.0, 900.0)), None);
    assert_eq!(buf, "100 900");

    write_weight_descriptor(&mut buf, 600.0, None, None);
    assert_eq!(buf, "600");
}
