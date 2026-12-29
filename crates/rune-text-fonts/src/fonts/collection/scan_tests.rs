use super::*;

const INTER_REG: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

fn wrap_duplicate_ttc(sfnt: &[u8], num_fonts: u32) -> Vec<u8> {
    let header_len = 12 + num_fonts as usize * 4;
    let mut out = Vec::with_capacity(header_len + sfnt.len());
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&num_fonts.to_be_bytes());
    for _ in 0..num_fonts {
        out.extend_from_slice(&(header_len as u32).to_be_bytes());
    }
    out.extend_from_slice(sfnt);
    let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
    for t in 0..num_tables {
        let off_pos = header_len + 12 + t * 16 + 8;
        let orig = u32::from_be_bytes([
            out[off_pos],
            out[off_pos + 1],
            out[off_pos + 2],
            out[off_pos + 3],
        ]);
        out[off_pos..off_pos + 4].copy_from_slice(&(orig + header_len as u32).to_be_bytes());
    }
    out
}

fn build_name_only_sfnt(char_count: usize) -> Vec<u8> {
    let str_len = char_count * 2;
    let mut name_table = Vec::with_capacity(18 + str_len);
    name_table.extend_from_slice(&0u16.to_be_bytes()); // format 0
    name_table.extend_from_slice(&1u16.to_be_bytes()); // count 1
    name_table.extend_from_slice(&18u16.to_be_bytes()); // stringOffset
    name_table.extend_from_slice(&3u16.to_be_bytes()); // Windows
    name_table.extend_from_slice(&1u16.to_be_bytes()); // Unicode BMP
    name_table.extend_from_slice(&0x0409u16.to_be_bytes()); // en-US
    name_table.extend_from_slice(&1u16.to_be_bytes()); // FAMILY
    name_table.extend_from_slice(&(str_len as u16).to_be_bytes());
    name_table.extend_from_slice(&0u16.to_be_bytes());
    for _ in 0..char_count {
        name_table.extend_from_slice(&[0x00, b'A']);
    }

    let mut sfnt = Vec::with_capacity(28 + name_table.len());
    sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    sfnt.extend_from_slice(&1u16.to_be_bytes());
    sfnt.extend_from_slice(&16u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(b"name");
    sfnt.extend_from_slice(&0u32.to_be_bytes());
    sfnt.extend_from_slice(&28u32.to_be_bytes());
    sfnt.extend_from_slice(&(name_table.len() as u32).to_be_bytes());
    sfnt.extend_from_slice(&name_table);
    sfnt
}

#[test]
fn ttc_scanning_caps_face_count_and_deduplicates_offsets() {
    let ttc = wrap_duplicate_ttc(INTER_REG, 4_000);
    assert_eq!(face_count(&ttc), Ok(MAX_TTC_FACES));

    let meta = probe_faces_meta(&ttc).unwrap();
    assert_eq!(meta.len(), 1);
    assert!(matches!(probe_single_face_meta(&ttc), Some(Some(_))));

    let expected_names = peek_family_names(INTER_REG);
    assert_eq!(peek_family_names(&ttc), expected_names);

    let blob = FontBlob::from_vec(ttc);
    let scanned = scan_blob(&blob, SourceId::new(1), None);
    assert_eq!(scanned.len(), 1);
}

#[test]
fn oversized_family_name_and_fvar_axis_count_are_rejected() {
    let ok_sfnt = build_name_only_sfnt(4);
    assert_eq!(peek_family_names(&ok_sfnt), vec!["aaaa".to_owned()]);

    let huge_sfnt = build_name_only_sfnt(300);
    assert!(peek_family_names(&huge_sfnt).is_empty());

    let mut fvar = Vec::with_capacity(16 + 257 * 20);
    fvar.extend_from_slice(&1u16.to_be_bytes()); // major
    fvar.extend_from_slice(&0u16.to_be_bytes()); // minor
    fvar.extend_from_slice(&16u16.to_be_bytes()); // axesArrayOffset
    fvar.extend_from_slice(&2u16.to_be_bytes()); // reserved
    fvar.extend_from_slice(&257u16.to_be_bytes()); // axisCount > 256
    fvar.extend_from_slice(&20u16.to_be_bytes()); // axisSize
    fvar.extend_from_slice(&0u16.to_be_bytes()); // instanceCount
    fvar.extend_from_slice(&0u16.to_be_bytes()); // instanceSize
    fvar.resize(16 + 257 * 20, 0);
    assert!(rune_font::Fvar::parse(&fvar).is_err());
}

#[test]
fn first_public_family_name_distinguishes_invalid_hidden_and_public() {
    assert_eq!(super::first_public_family_name(b""), None);
    assert_eq!(super::first_public_family_name(b"not a font"), None);

    let public_sfnt = build_name_only_sfnt(4);
    assert_eq!(super::first_public_family_name(&public_sfnt), Some(Some("AAAA".to_owned())));

    let huge_sfnt = build_name_only_sfnt(300);
    assert_eq!(super::first_public_family_name(&huge_sfnt), Some(None));
}
