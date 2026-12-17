use std::sync::Arc;

use crate::fonts::blob::{FontBlob, FontData};
use crate::fonts::collection::{
    FaceInfo, FontCollection, FontInfoOverride, SourceId, scan,
};
use crate::fonts::locale::{
    Attributes, FallbackKey, FontStyle, FontWeight, FontWidth, GenericFamily, Language, Script,
};

const INTER_REG: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const INTER_MED: &[u8] = include_bytes!("../../../../rune/assets/Inter-Medium.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../../rune/assets/Inter-SemiBold.ttf");
const GEIST_VAR: &[u8] = include_bytes!("../../../../../www/public/fonts/geist.ttf");

#[test]
fn font_blob_zero_copy_handles_static_owned_and_arc_slices() {
    assert_eq!(std::mem::size_of::<FontBlob>(), 24);
    let static_blob = FontBlob::from_static(INTER_REG);
    assert_eq!(static_blob.strong_count(), 1);
    assert!(std::ptr::eq(static_blob.data().as_ptr(), INTER_REG.as_ptr()));

    let cloned = static_blob.clone();
    assert_eq!(cloned, static_blob);
    assert_eq!(static_blob.strong_count(), 2);
    drop(cloned);
    assert_eq!(static_blob.strong_count(), 1);

    let owned = FontBlob::from_vec(vec![1, 2, 3, 4]);
    let shared_arc: Arc<[u8]> = Arc::from([9u8, 8, 7]);
    let arc_blob = FontBlob::from_arc_slice(Arc::clone(&shared_arc));
    assert_ne!(owned.id(), arc_blob.id());
    assert_eq!(FontData::new(arc_blob.clone(), 2).index, 2);
}

#[test]
fn language_parsing_and_cjk_fallback_key_canonicalization() {
    assert_eq!(std::mem::size_of::<Language>(), 12);
    assert_eq!(Language::parse("EN_us").unwrap().as_str(), "en-US");
    assert_eq!(Language::parse("zh_HANT_tw").unwrap().as_str(), "zh-Hant-TW");
    assert_eq!(Language::parse("es-419").unwrap().region(), Some("419"));
    assert_eq!(Language::parse("zh-Hans-CN").unwrap().script(), Some("Hans"));
    assert_eq!(Language::parse("zh-Hans-CN").unwrap().region(), Some("CN"));
    assert!(Language::parse("").is_err());
    assert!(Language::parse("123").is_err());
    assert!(Language::parse("en-").is_err());
    assert!(Language::parse("zh-cmn").is_err());

    let hani = Script::from_bytes(*b"Hani");
    for tag in ["zh", "zh-CN", "zh-Hans", "zh-Hans-CN"] {
        let lang = Language::parse(tag).unwrap();
        let key = FallbackKey::new(hani, Some(&lang));
        assert!(key.is_default(), "{tag} must map to default Hani fallback");
        assert_eq!(key.locale_str(), Some("zh-CN"));
    }
    for (tag, expected) in [
        ("zh-Hant", "zh-TW"),
        ("zh-TW", "zh-TW"),
        ("zh-HK", "zh-HK"),
        ("zh-MO", "zh-MO"),
        ("zh-SG", "zh-SG"),
        ("ja", "ja"),
        ("ja-JP", "ja"),
        ("ko", "ko"),
        ("ko-KR", "ko"),
    ] {
        let lang = Language::parse(tag).unwrap();
        let key = FallbackKey::new(hani, Some(&lang));
        assert!(!key.is_default(), "{tag} must be non-default Hani fallback");
        assert_eq!(key.locale_str(), Some(expected));
    }
}

/// Builds a minimal valid SFNT containing `name`, `cmap`, `OS/2`, plus optional extra table.
fn build_synthetic_sfnt(
    name_records: &[(u16, u16, &str)],
    extra_table: Option<([u8; 4], Vec<u8>)>,
) -> Vec<u8> {
    let mut string_buf = Vec::new();
    let mut rec_buf = Vec::new();
    for &(name_id, lang_id, text) in name_records {
        let offset = string_buf.len() as u16;
        for u in text.encode_utf16() {
            string_buf.extend_from_slice(&u.to_be_bytes());
        }
        let len = (string_buf.len() as u16) - offset;
        rec_buf.extend_from_slice(&3u16.to_be_bytes()); // platform 3 (Windows)
        rec_buf.extend_from_slice(&1u16.to_be_bytes()); // encoding 1 (Unicode BMP)
        rec_buf.extend_from_slice(&lang_id.to_be_bytes());
        rec_buf.extend_from_slice(&name_id.to_be_bytes());
        rec_buf.extend_from_slice(&len.to_be_bytes());
        rec_buf.extend_from_slice(&offset.to_be_bytes());
    }
    let mut name_table = Vec::new();
    name_table.extend_from_slice(&0u16.to_be_bytes());
    name_table.extend_from_slice(&(name_records.len() as u16).to_be_bytes());
    let str_off = 6u16 + rec_buf.len() as u16;
    name_table.extend_from_slice(&str_off.to_be_bytes());
    name_table.extend_from_slice(&rec_buf);
    name_table.extend_from_slice(&string_buf);

    // Format 4 cmap mapping 'A' (0x41) -> gid 1.
    let mut sub = Vec::new();
    sub.extend_from_slice(&4u16.to_be_bytes());
    sub.extend_from_slice(&32u16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());
    sub.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 2 * 2
    sub.extend_from_slice(&2u16.to_be_bytes());
    sub.extend_from_slice(&1u16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());
    sub.extend_from_slice(&0x0041u16.to_be_bytes());
    sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    sub.extend_from_slice(&0x0041u16.to_be_bytes());
    sub.extend_from_slice(&0xFFFFu16.to_be_bytes());
    let delta = (1i32 - 0x41i32) as i16;
    sub.extend_from_slice(&delta.to_be_bytes());
    sub.extend_from_slice(&1i16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());

    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);

    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&400u16.to_be_bytes());
    os2[6..8].copy_from_slice(&5u16.to_be_bytes());

    let mut tables = vec![(*b"OS/2", os2), (*b"cmap", cmap), (*b"name", name_table)];
    if let Some(extra) = extra_table {
        tables.push(extra);
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let num = tables.len() as u16;
    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(&[0, 1, 0, 0]);
    sfnt.extend_from_slice(&num.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        sfnt.extend_from_slice(&0u32.to_be_bytes());
        sfnt.extend_from_slice(&(offset as u32).to_be_bytes());
        sfnt.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    sfnt
}

#[test]
fn scanner_rejects_hvgl_and_empty_name_id_16_without_falling_back_to_name_id_1() {
    // Valid NameId(16) wins over NameId(1).
    let valid = FontBlob::from_vec(build_synthetic_sfnt(
        &[(1, 0x0409, "LegacyFam"), (16, 0x0409, "TypographicFam")],
        None,
    ));
    let scanned = scan::scan_blob(&valid, SourceId::new(0), None);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].family_name, "TypographicFam");

    // Empty NameId(16) rejects the face instead of falling back to NameId(1).
    let empty_16 = FontBlob::from_vec(build_synthetic_sfnt(
        &[(1, 0x0409, "FallbackLegacy"), (16, 0x0409, "")],
        None,
    ));
    assert!(scan::scan_blob(&empty_16, SourceId::new(1), None).is_empty());

    // HVGL table rejects the face.
    let hvgl = FontBlob::from_vec(build_synthetic_sfnt(
        &[(1, 0x0409, "HvglFam")],
        Some((*b"hvgl", vec![0u8; 16])),
    ));
    assert!(scan::scan_blob(&hvgl, SourceId::new(2), None).is_empty());
}

#[test]
fn css_matching_and_synthesis_cover_static_and_variable_faces() {
    assert_eq!(std::mem::size_of::<FaceInfo>(), 64);
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_REG), None);
    col.register_fonts(FontBlob::from_static(INTER_MED), None);
    col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    let id = col.family_id("Inter").expect("Inter registered");

    // 450 in 400..=500 picks 500; 550 > 500 picks 600; 900 picks 600 + embolden.
    let m450 = col
        .first_matching_face(&[id], Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(450.0)))
        .unwrap();
    assert_eq!(m450.face.weight().value(), 500.0);
    assert!(!m450.synthesis.embolden());

    let m900 = col
        .first_matching_face(&[id], Attributes::new(FontWidth::NORMAL, FontStyle::Italic, FontWeight::new(900.0)))
        .unwrap();
    assert_eq!(m900.face.weight().value(), 600.0);
    assert!(m900.synthesis.embolden());
    assert_eq!(m900.synthesis.skew(), Some(14.0));

    // Variable Geist sets `wght` axis instead of faux embolden.
    let mut var_col = FontCollection::new();
    var_col.register_fonts(FontBlob::from_static(GEIST_VAR), None);
    let gid = var_col.family_id("Geist").expect("Geist registered");
    let matched = var_col
        .first_matching_face(&[gid], Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(750.0)))
        .unwrap();
    assert!(matched.face.is_variable());
    assert!(matched.face.has_weight_axis());
    assert!(!matched.synthesis.embolden());
    assert!(matched.synthesis.variation_settings().contains(&(*b"wght", 750.0)));
}

#[test]
fn cow_private_vs_live_shared_collection_and_generics() {
    let mut private = FontCollection::new();
    let added = private.register_fonts(FontBlob::from_static(INTER_REG), None);
    let inter_id = added[0].0;
    private.set_generic_families(GenericFamily::SansSerif, [inter_id]);

    // Private COW clone stays isolated when mutated.
    let mut cow_clone = private.clone();
    cow_clone.register_fonts(
        FontBlob::from_static(INTER_MED),
        Some(FontInfoOverride { family_name: Some("CloneOnly".into()), ..Default::default() }),
    );
    assert!(cow_clone.family_id("CloneOnly").is_some());
    assert!(private.family_id("CloneOnly").is_none());

    // Promoted shared collection shares mutations live across clones.
    private.make_shared();
    let sibling = private.clone();
    private.register_fonts(
        FontBlob::from_static(INTER_SEMI),
        Some(FontInfoOverride { family_name: Some("SharedLive".into()), ..Default::default() }),
    );
    assert!(sibling.family_id("SharedLive").is_some());
    assert_eq!(sibling.generic_families(GenericFamily::SansSerif), vec![inter_id]);
    assert!(sibling.heap_bytes() > 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn mmap_loader_handles_small_and_large_files() {
    let dir = std::env::temp_dir().join(format!("rune-mmap-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp mmap test dir");
    let small = dir.join("small.bin");
    let large = dir.join("large.bin");
    let small_bytes = vec![0xABu8; 4096];
    let large_bytes = vec![0xCDu8; 32 * 1024];
    std::fs::write(&small, &small_bytes).unwrap();
    std::fs::write(&large, &large_bytes).unwrap();

    let sb = crate::fonts::system_fonts::mmap::load_file(&small).expect("small file loads");
    assert_eq!(sb.data(), small_bytes.as_slice());
    assert_eq!(sb.strong_count(), 1);

    let lb = crate::fonts::system_fonts::mmap::load_file(&large).expect("large file mmaps");
    assert_eq!(lb.data(), large_bytes.as_slice());
    assert_eq!(lb.strong_count(), 1);
    drop((sb, lb));
    std::fs::remove_dir_all(&dir).ok();
}
#[test]
fn non_english_empty_name_id_16_after_record_zero_rejects_without_falling_back_to_name_id_1() {
    // Record 0 is valid English NameId(1); record 1 is non-English (French 0x040C) empty NameId(16).
    // Filtering to NameId(16) before indexing ensures the empty NameId(16) rejects the face.
    let sfnt = FontBlob::from_vec(build_synthetic_sfnt(
        &[(1, 0x0409, "LegacyName"), (16, 0x040C, "")],
        None,
    ));
    assert!(
        scan::scan_blob(&sfnt, SourceId::new(10), None).is_empty(),
        "empty non-English NameId(16) after record 0 must reject without falling back to NameId(1)",
    );
}

#[test]
fn variable_weight_and_width_range_containment_beats_imprecise_static_faces() {
    use crate::fonts::collection::{AxisInfo, matching};
    let dummy_blob = FontBlob::from_static(INTER_REG);
    let cmap = scan::CharmapIndex { subtable_offset: 0, is_symbol: false, is_mac_roman: false };

    let static_400 = FaceInfo::new(
        dummy_blob.clone(),
        0,
        SourceId::new(0),
        FontWidth::NORMAL,
        FontStyle::Normal,
        FontWeight::new(400.0),
        None,
        cmap,
        false,
    );
    let var_weight = FaceInfo::new(
        dummy_blob.clone(),
        1,
        SourceId::new(1),
        FontWidth::NORMAL,
        FontStyle::Normal,
        FontWeight::new(400.0),
        Some(Arc::from([AxisInfo { tag: *b"wght", min: 100.0, default: 400.0, max: 900.0 }])),
        cmap,
        false,
    );
    let faces = [static_400.clone(), var_weight];
    // Weight 550 lies inside var_weight's [100, 900] range (distance 0), beating static 400.
    let picked = matching::match_face(
        &faces,
        Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(550.0)),
        true,
    );
    assert_eq!(picked, Some(1), "variable wght range covering 550 must beat static 400");

    // Width 85% lies inside var_width's [75%, 125%] range (distance 0), beating static 100%.
    let var_width = FaceInfo::new(
        dummy_blob,
        2,
        SourceId::new(2),
        FontWidth::NORMAL,
        FontStyle::Normal,
        FontWeight::new(400.0),
        Some(Arc::from([AxisInfo { tag: *b"wdth", min: 75.0, default: 100.0, max: 125.0 }])),
        cmap,
        false,
    );
    let width_faces = [static_400, var_width];
    let picked_w = matching::match_face(
        &width_faces,
        Attributes::new(FontWidth::from_ratio(0.85), FontStyle::Normal, FontWeight::NORMAL),
        true,
    );
    assert_eq!(picked_w, Some(1), "variable wdth range covering 85% must beat static 100%");
}

#[test]
fn matching_faces_appends_default_face_fallback_when_winning_bucket_differs() {
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_REG), None);
    col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    let id = col.family_id("Inter").expect("Inter registered");

    // Querying SemiBold (600) selects SemiBold first, then appends default Regular (400) fallback.
    let matched = col.matching_faces(
        id,
        Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0)),
    );
    assert_eq!(matched.len(), 2);
    assert_eq!(matched[0].weight().value(), 600.0);
    assert_eq!(matched[1].weight().value(), 400.0);
}

#[test]
fn collection_blob_by_id_tracks_registered_and_unregistered_blobs() {
    let mut col = FontCollection::new();
    let blob = FontBlob::from_static(INTER_REG);
    let bid = blob.id();
    assert!(col.blob_by_id(bid).is_none());
    col.register_fonts(blob, None);
    assert_eq!(col.blob_by_id(bid).map(|b| b.id()), Some(bid));
    let id = col.family_id("Inter").expect("Inter registered");
    assert!(col.unregister_font(id, FontWidth::NORMAL, FontStyle::Normal, FontWeight::NORMAL));
    assert_eq!(
        col.blob_by_id(bid).map(|b| b.id()),
        Some(bid),
        "unregistered blob stays resolvable in retired_blobs until atlas reset/trim",
    );
    col.clear_retired_blobs();
    assert!(col.blob_by_id(bid).is_none());

    let zero_id = FontBlob::from_raw_parts(Arc::new(vec![1u8, 2, 3]), 0);
    assert_ne!(zero_id.id(), 0, "FontBlob::from_raw_parts must never produce id == 0");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn mmap_enforces_size_cap_and_rejects_mutable_temp_paths_from_os_mmap() {
    use crate::fonts::system_fonts::mmap;

    assert_eq!(mmap::checked_font_file_len(0), None);
    assert_eq!(mmap::checked_font_file_len(mmap::MAX_FONT_FILE_BYTES + 1), None);
    assert_eq!(
        mmap::checked_font_file_len(mmap::MAX_FONT_FILE_BYTES),
        Some(mmap::MAX_FONT_FILE_BYTES as usize),
    );

    let dir = std::env::temp_dir().join(format!("rune-mmap-cap-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    let mutable_file = dir.join("mutable.ttf");
    std::fs::write(&mutable_file, vec![0x5Au8; 32 * 1024]).unwrap();
    assert!(
        !mmap::is_immutable_system_font_path(&mutable_file),
        "temp/user paths must never be classified as immutable OS system font directories",
    );
    let loaded = mmap::load_file(&mutable_file).expect("mutable file still loads via bounded read");
    assert_eq!(loaded.len(), 32 * 1024);
    assert_eq!(loaded.strong_count(), 1);
    drop(loaded);
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[test]
fn fontconfig_ffi_masks_fc_index_low_16_bits_and_has_all_161_sorted_script_samples() {
    use crate::fonts::system_fonts::fontconfig_ffi::{SCRIPT_SAMPLES, fc_face_index, script_sample};

    assert_eq!(fc_face_index(0), 0);
    assert_eq!(fc_face_index(-1), 0);
    assert_eq!(fc_face_index(2), 2);
    // Bits 16..31 encode FreeType named variation instance index; low 16 bits hold TTC face index.
    assert_eq!(fc_face_index(0x0003_0002), 2);
    assert_eq!(fc_face_index(0x0001_0000), 0);

    assert_eq!(SCRIPT_SAMPLES.len(), 161, "must carry all 161 Unicode script samples");
    for win in SCRIPT_SAMPLES.windows(2) {
        assert!(win[0].0 < win[1].0, "SCRIPT_SAMPLES must be strictly sorted: {:?} >= {:?}", win[0].0, win[1].0);
    }
    assert!(script_sample(Script::from_bytes(*b"Ital")).is_some());
    assert!(script_sample(Script::from_bytes(*b"Brah")).is_some());
    assert!(script_sample(Script::from_bytes(*b"Zanb")).is_some());
}

/// Builds a synthetic SFNT with configurable `OS/2.fsSelection`, `post.italicAngle`, and optional
/// `fvar` `slnt` axis `(min, default, max)`.
fn build_slant_sfnt(
    family: &str,
    fs_selection: u16,
    post_italic_angle: Option<f32>,
    slnt_axis: Option<(f32, f32, f32)>,
) -> Vec<u8> {
    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&400u16.to_be_bytes());
    os2[6..8].copy_from_slice(&5u16.to_be_bytes());
    os2[62..64].copy_from_slice(&fs_selection.to_be_bytes());

    let mut string_buf = Vec::new();
    let mut rec_buf = Vec::new();
    for (name_id, text) in [(1u16, family), (2, "Regular"), (4, family), (256, "Slant")] {
        let offset = string_buf.len() as u16;
        for u in text.encode_utf16() {
            string_buf.extend_from_slice(&u.to_be_bytes());
        }
        let len = (string_buf.len() as u16) - offset;
        for v in [3u16, 1, 0x0409, name_id, len, offset] {
            rec_buf.extend_from_slice(&v.to_be_bytes());
        }
    }
    let mut name = Vec::new();
    for v in [0u16, 4, 6 + rec_buf.len() as u16] {
        name.extend_from_slice(&v.to_be_bytes());
    }
    name.extend_from_slice(&rec_buf);
    name.extend_from_slice(&string_buf);

    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] { cmap.extend_from_slice(&v.to_be_bytes()); }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] { cmap.extend_from_slice(&v.to_be_bytes()); }
    for v in [28u32, 0, 1, 0x20, 0x7E, 1] { cmap.extend_from_slice(&v.to_be_bytes()); }

    let mut tables = vec![(*b"OS/2", os2), (*b"cmap", cmap), (*b"name", name)];
    if let Some(deg) = post_italic_angle {
        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
        let fixed = (deg * 65536.0).round() as i32;
        post[4..8].copy_from_slice(&fixed.to_be_bytes());
        tables.push((*b"post", post));
    }
    if let Some((min, def, max)) = slnt_axis {
        let mut fvar = Vec::with_capacity(36);
        for v in [1u16, 0, 16, 2, 1, 20, 0, 8] { fvar.extend_from_slice(&v.to_be_bytes()); }
        fvar.extend_from_slice(b"slnt");
        for val in [min, def, max] {
            fvar.extend_from_slice(&((val * 65536.0).round() as i32).to_be_bytes());
        }
        for v in [0u16, 256] { fvar.extend_from_slice(&v.to_be_bytes()); }
        tables.push((*b"fvar", fvar));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let mut sfnt = vec![0u8, 1, 0, 0];
    for v in [tables.len() as u16, 0, 0, 0] { sfnt.extend_from_slice(&v.to_be_bytes()); }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        for v in [0u32, offset as u32, data.len() as u32] { sfnt.extend_from_slice(&v.to_be_bytes()); }
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        sfnt.extend_from_slice(&data);
        while sfnt.len() % 4 != 0 { sfnt.push(0); }
    }
    sfnt
}

#[test]
fn post_italic_angle_and_slnt_axis_follow_opentype_sign_convention() {
    // 1. OS/2 OBLIQUE (0x0200) + post.italicAngle = -12.0 deg (OpenType CCW) -> CSS +12.0 deg clockwise.
    let oblique_blob = FontBlob::from_vec(build_slant_sfnt("ObliqueTwelve", 0x0200, Some(-12.0), None));
    let scanned = scan::scan_blob(&oblique_blob, SourceId::new(20), None);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].face.style(), FontStyle::Oblique(Some(12.0)));

    // post.italicAngle = 0.0 must normalize to +0.0 (never -0.0).
    let zero_blob = FontBlob::from_vec(build_slant_sfnt("ObliqueZero", 0x0200, Some(0.0), None));
    let scanned_zero = scan::scan_blob(&zero_blob, SourceId::new(21), None);
    assert_eq!(scanned_zero.len(), 1);
    let FontStyle::Oblique(Some(z_deg)) = scanned_zero[0].face.style() else { panic!("expected Oblique(Some(0.0))") };
    assert_eq!(z_deg.to_bits(), 0.0_f32.to_bits());

    // 2. Variable `slnt` axis [-10.0, 0.0] emits negative OpenType `slnt` for Italic / positive Oblique.
    let mut col = FontCollection::new();
    col.register_fonts(
        FontBlob::from_vec(build_slant_sfnt("VarSlant", 0x0040, None, Some((-10.0, 0.0, 0.0)))),
        None,
    );
    let fid = col.family_id("VarSlant").expect("VarSlant registered");

    let m_ital = col
        .first_matching_face(&[fid], Attributes::new(FontWidth::NORMAL, FontStyle::Italic, FontWeight::NORMAL))
        .unwrap();
    assert_eq!(m_ital.synthesis.variation_settings(), &[(*b"slnt", -14.0)]);
    assert_eq!(m_ital.synthesis.skew(), None);

    let m_obl = col
        .first_matching_face(&[fid], Attributes::new(FontWidth::NORMAL, FontStyle::Oblique(Some(8.0)), FontWeight::NORMAL))
        .unwrap();
    assert_eq!(m_obl.synthesis.variation_settings(), &[(*b"slnt", -8.0)]);
    assert_eq!(m_obl.synthesis.skew(), None);

    let m_zero = col
        .first_matching_face(&[fid], Attributes::new(FontWidth::NORMAL, FontStyle::Oblique(Some(0.0)), FontWeight::NORMAL))
        .unwrap();
    assert_eq!(m_zero.synthesis.variation_settings().len(), 1);
    assert_eq!(m_zero.synthesis.variation_settings()[0].0, *b"slnt");
    assert_eq!(m_zero.synthesis.variation_settings()[0].1.to_bits(), 0.0_f32.to_bits());

    let m_back = col
        .first_matching_face(&[fid], Attributes::new(FontWidth::NORMAL, FontStyle::Oblique(Some(-6.0)), FontWeight::NORMAL))
        .unwrap();
    assert_eq!(m_back.synthesis.variation_settings(), &[(*b"slnt", 6.0)]);
}
#[test]
fn for_each_matching_face_matches_matching_faces_across_60_plus_queries() {
    use std::ops::ControlFlow;

    let mut private = FontCollection::new();
    // 1. Multi-weight + style + width static family (`MatrixFam`).
    for (bytes, width, style, weight) in [
        (INTER_REG, FontWidth::from_ratio(0.75), FontStyle::Normal, FontWeight::NORMAL),
        (INTER_REG, FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(300.0)),
        (INTER_REG, FontWidth::NORMAL, FontStyle::Normal, FontWeight::NORMAL),
        (INTER_MED, FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(500.0)),
        (INTER_SEMI, FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0)),
        (INTER_SEMI, FontWidth::NORMAL, FontStyle::Normal, FontWeight::BOLD),
        (INTER_REG, FontWidth::NORMAL, FontStyle::Italic, FontWeight::NORMAL),
        (INTER_SEMI, FontWidth::NORMAL, FontStyle::Italic, FontWeight::BOLD),
        (INTER_REG, FontWidth::NORMAL, FontStyle::Oblique(Some(12.0)), FontWeight::NORMAL),
        (INTER_REG, FontWidth::NORMAL, FontStyle::Oblique(Some(-10.0)), FontWeight::NORMAL),
        (INTER_REG, FontWidth::from_ratio(1.25), FontStyle::Normal, FontWeight::NORMAL),
    ] {
        private.register_fonts(
            FontBlob::from_static(bytes),
            Some(FontInfoOverride {
                family_name: Some("MatrixFam".to_string()),
                width: Some(width),
                style: Some(style),
                weight: Some(weight),
            }),
        );
    }
    // 2. Multi-subset family with 3 identical-bucket faces (registration order) + a Bold face.
    for bytes in [INTER_REG, INTER_MED, INTER_SEMI] {
        private.register_fonts(
            FontBlob::from_static(bytes),
            Some(FontInfoOverride {
                family_name: Some("SplitSubset".to_string()),
                width: Some(FontWidth::NORMAL),
                style: Some(FontStyle::Normal),
                weight: Some(FontWeight::NORMAL),
            }),
        );
    }
    private.register_fonts(
        FontBlob::from_static(INTER_SEMI),
        Some(FontInfoOverride {
            family_name: Some("SplitSubset".to_string()),
            width: Some(FontWidth::NORMAL),
            style: Some(FontStyle::Normal),
            weight: Some(FontWeight::BOLD),
        }),
    );
    // 3. Variable weight family (`Geist`) + single-face family (`Solo`).
    private.register_fonts(FontBlob::from_static(GEIST_VAR), None);
    private.register_fonts(
        FontBlob::from_static(INTER_REG),
        Some(FontInfoOverride {
            family_name: Some("Solo".to_string()),
            ..FontInfoOverride::default()
        }),
    );

    let mut shared = private.clone();
    shared.make_shared();

    let fids = [
        private.family_id("MatrixFam").unwrap(),
        private.family_id("SplitSubset").unwrap(),
        private.family_id("Geist").unwrap(),
        private.family_id("Solo").unwrap(),
        super::FamilyId::new(9999),
    ];
    let widths = [FontWidth::from_ratio(0.75), FontWidth::NORMAL, FontWidth::from_ratio(1.25)];
    let styles = [
        FontStyle::Normal,
        FontStyle::Italic,
        FontStyle::Oblique(None),
        FontStyle::Oblique(Some(8.0)),
        FontStyle::Oblique(Some(-12.0)),
    ];
    let weights = [
        FontWeight::new(200.0),
        FontWeight::NORMAL,
        FontWeight::new(450.0),
        FontWeight::new(600.0),
        FontWeight::new(800.0),
    ];

    let face_sig = |f: &FaceInfo| (f.blob().id(), f.index(), f.weight(), f.width(), f.style());
    // Independent reference implementing the bucket + `Attributes::default()` fallback algorithm
    // directly over `FamilyInfo::fonts()` without delegating through `visit_matching_faces`.
    let reference_matching = |col: &FontCollection, fid: super::FamilyId, attrs: Attributes| -> Vec<_> {
        let Some(fam) = col.family(fid) else { return Vec::new() };
        let faces = fam.fonts();
        let mut indices: Vec<usize> = match super::matching::match_face(faces, attrs, true) {
            Some(best_idx) => {
                let b = &faces[best_idx];
                let bucket = (b.width_range(), b.style(), b.weight_range());
                faces
                    .iter()
                    .enumerate()
                    .filter_map(|(i, f)| ((f.width_range(), f.style(), f.weight_range()) == bucket).then_some(i))
                    .collect()
            }
            None => Vec::new(),
        };
        if let Some(def_idx) = super::matching::match_face(faces, Attributes::default(), true)
            && !indices.contains(&def_idx)
        {
            indices.push(def_idx);
        }
        indices.into_iter().map(|i| face_sig(&faces[i])).collect()
    };

    let mut query_count = 0_usize;

    for col in [&private, &shared] {
        for &fid in &fids {
            for &width in &widths {
                for &style in &styles {
                    for &weight in &weights {
                        let attrs = Attributes::new(width, style, weight);
                        let expected = reference_matching(col, fid, attrs);
                        let materialized: Vec<_> = col.matching_faces(fid, attrs).iter().map(face_sig).collect();
                        let mut visited = Vec::new();
                        let cf = col.for_each_matching_face(fid, attrs, |f| {
                            visited.push(face_sig(f));
                            ControlFlow::<()>::Continue(())
                        });
                        assert!(cf.is_continue());
                        assert_eq!(expected, visited, "visitor mismatch vs independent reference for {fid:?} {attrs:?}");
                        assert_eq!(expected, materialized, "matching_faces mismatch for {fid:?} {attrs:?}");
                        query_count += 1;

                        // Verify early Break stops strictly after the first visited face.
                        if !expected.is_empty() {
                            let mut seen = 0_usize;
                            let br = col.for_each_matching_face(fid, attrs, |f| {
                                seen += 1;
                                ControlFlow::Break(face_sig(f))
                            });
                            assert_eq!(br, ControlFlow::Break(expected[0]));
                            assert_eq!(seen, 1);
                        }
                    }
                }
            }
            // NaN weight sanitizes to `FontWeight::NORMAL` and visits the family's default bucket.
            let nan_attrs = Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(f32::NAN));
            let expected_nan = reference_matching(col, fid, Attributes::default());
            let mut visited_nan = Vec::new();
            assert!(col.for_each_matching_face(fid, nan_attrs, |f| {
                visited_nan.push(face_sig(f));
                ControlFlow::<()>::Continue(())
            }).is_continue());
            assert_eq!(expected_nan, visited_nan, "NaN weight fallback mismatch for {fid:?}");
            assert_eq!(
                expected_nan,
                col.matching_faces(fid, nan_attrs).iter().map(face_sig).collect::<Vec<_>>(),
            );
            if fid != super::FamilyId::new(9999) {
                assert!(!visited_nan.is_empty(), "NaN weight must match default bucket for {fid:?}");
            }
        }
    }
    assert!(query_count >= 60, "expected >= 60 queries, ran {query_count}");

    // Confirm multi-subset registration order (3 faces in Normal bucket, then Bold + 1st Normal default).
    let split_id = private.family_id("SplitSubset").unwrap();
    let normal_faces = private.matching_faces(split_id, Attributes::default());
    assert_eq!(normal_faces.len(), 3);
    let bold_faces = private.matching_faces(
        split_id,
        Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::BOLD),
    );
    assert_eq!(bold_faces.len(), 2);
    assert_eq!(bold_faces[0].weight(), FontWeight::BOLD);
    assert_eq!(bold_faces[1].blob().id(), normal_faces[0].blob().id());
}

#[test]
fn shared_collection_face_walk_releases_lock_before_callback_and_sees_live_mutations() {
    use std::ops::ControlFlow;

    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_REG), None);
    col.make_shared();
    let mut writer = col.clone();
    let id = col.family_id("Inter").unwrap();
    col.set_generic_families(GenericFamily::SansSerif, [id]);

    // Mutate the shared collection *inside* the `for_each_matching_face` callback on the same
    // thread. Holding the read lock across the callback would deadlock immediately.
    let mut snapshot_weights = Vec::new();
    let cf = col.for_each_matching_face(id, Attributes::default(), |face| {
        snapshot_weights.push(face.weight().value());
        writer.register_fonts(FontBlob::from_static(INTER_SEMI), None);
        ControlFlow::<()>::Continue(())
    });
    assert!(cf.is_continue());
    assert_eq!(snapshot_weights, vec![400.0], "active walk must finish over its frozen snapshot");

    // Subsequent walk immediately sees the newly registered SemiBold face.
    let mut after_add = Vec::new();
    assert!(col.for_each_matching_face(
        id,
        Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0)),
        |face| {
            after_add.push(face.weight().value());
            ControlFlow::<()>::Continue(())
        },
    ).is_continue());
    assert_eq!(after_add, vec![600.0, 400.0]);

    // Unregister SemiBold inside a `for_each_generic_family` callback to prove its lock is also
    // released prior to invoking the visitor.
    let mut saw_generic = 0_usize;
    assert!(col.for_each_generic_family(GenericFamily::SansSerif, |gid| {
        saw_generic += 1;
        assert_eq!(gid, id);
        assert!(writer.unregister_font(id, FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0)));
        ControlFlow::<()>::Continue(())
    }).is_continue());
    assert_eq!(saw_generic, 1);

    let mut after_remove = Vec::new();
    assert!(col.for_each_matching_face(
        id,
        Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(600.0)),
        |face| {
            after_remove.push(face.weight().value());
            ControlFlow::<()>::Continue(())
        },
    ).is_continue());
    assert_eq!(after_remove, vec![400.0]);
}

/// Builds a minimal SFNT covering sorted inclusive Unicode scalar ranges in cmap format 12.
fn build_ranges_sfnt(family: &str, ranges: &[(u32, u32)]) -> Vec<u8> {
    let mut os2 = vec![0u8; 78];
    os2[4..6].copy_from_slice(&400u16.to_be_bytes());
    os2[6..8].copy_from_slice(&5u16.to_be_bytes());
    os2[62..64].copy_from_slice(&0x0040u16.to_be_bytes());

    let mut string_buf = Vec::new();
    let mut rec_buf = Vec::new();
    for (name_id, text) in [(1u16, family), (2, "Regular"), (4, family)] {
        let offset = string_buf.len() as u16;
        for u in text.encode_utf16() { string_buf.extend_from_slice(&u.to_be_bytes()); }
        let len = (string_buf.len() as u16) - offset;
        for v in [3u16, 1, 0x0409, name_id, len, offset] { rec_buf.extend_from_slice(&v.to_be_bytes()); }
    }
    let mut name = Vec::new();
    for v in [0u16, 3, 6 + rec_buf.len() as u16] { name.extend_from_slice(&v.to_be_bytes()); }
    name.extend_from_slice(&rec_buf);
    name.extend_from_slice(&string_buf);

    let subtable_len = 16u32 + (ranges.len() as u32) * 12;
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] { cmap.extend_from_slice(&v.to_be_bytes()); }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    for v in [12u16, 0] { cmap.extend_from_slice(&v.to_be_bytes()); }
    for v in [subtable_len, 0, ranges.len() as u32] { cmap.extend_from_slice(&v.to_be_bytes()); }
    let mut next_gid = 1u32;
    for &(start, end) in ranges {
        for v in [start, end, next_gid] { cmap.extend_from_slice(&v.to_be_bytes()); }
        next_gid += end - start + 1;
    }

    let mut tables = vec![(*b"OS/2", os2), (*b"cmap", cmap), (*b"name", name)];
    tables.sort_by_key(|(tag, _)| *tag);
    let mut sfnt = vec![0u8, 1, 0, 0];
    for v in [tables.len() as u16, 0, 0, 0] { sfnt.extend_from_slice(&v.to_be_bytes()); }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        for v in [0u32, offset as u32, data.len() as u32] { sfnt.extend_from_slice(&v.to_be_bytes()); }
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        sfnt.extend_from_slice(&data);
        while sfnt.len() % 4 != 0 { sfnt.push(0); }
    }
    sfnt
}

#[test]
fn zero_alloc_face_walk_nfd_direct_ranking_and_mixed_script_shaping_zero_ulp_parity() {
    use crate::engine::{
        AnalysisMode, BaseDirection, EngineScratch, FamilyStack, LineBreakConfig, SpanInput,
    };

    // 1. Verify `select_face_for_cluster` NEVER breaks early on NFD fallback (`direct == false`,
    // `covers_all() == true`, `is_complete() == false`) when a later family has a direct cmap
    // glyph for U+00E9 ('é').
    let mut nfd_col = FontCollection::new();
    // Single face covering BOTH ASCII ('e') and U+0301 (combining acute), but NOT U+00E9.
    nfd_col.register_fonts(
        FontBlob::from_vec(build_ranges_sfnt("DecompOnly", &[(0x0020, 0x007E), (0x0300, 0x0308)])),
        None,
    );
    // DirectOnly covers U+00E9 directly.
    nfd_col.register_fonts(FontBlob::from_vec(build_ranges_sfnt("DirectOnly", &[(0x00E9, 0x00E9)])), None);
    let decomp_id = nfd_col.family_id("DecompOnly").unwrap();
    let direct_id = nfd_col.family_id("DirectOnly").unwrap();

    // Cluster for precomposed 'é' (U+00E9): single-face NFD match on `DirectOnly` must beat
    // partial/NFD fallback from `DecompOnly`.
    let mut analyzer = crate::engine::Analyzer::new();
    let mut analysis = crate::engine::Analysis::default();
    let e_acute = "\u{00E9}";
    analyzer.analyze(e_acute, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut analysis);
    let mut cluster = crate::engine::shaper::cluster_map::GraphemeCluster::default();
    cluster.populate(e_acute, analysis.char_info(), 0..1, 0..e_acute.len());
    let mut fam_buf = Vec::new();
    let selected = crate::engine::shaper::cluster_map::select_face_for_cluster(
        &nfd_col,
        &[decomp_id, direct_id],
        Attributes::default(),
        Script::from_bytes(*b"Latn"),
        None,
        &cluster,
        &mut fam_buf,
    )
    .expect("face selected for U+00E9");
    assert_eq!(selected.family, Some(direct_id), "direct cmap glyph must beat earlier NFD-only fallback");

    // 2. Mixed-script + ligature + combining + Indic + Hangul + RTL shaping: Private vs Shared
    // collections must produce 0-ULP bit-identical Stage-1 output.
    let mut priv_col = FontCollection::new();
    priv_col.register_fonts(FontBlob::from_static(INTER_REG), None);
    priv_col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    priv_col.register_fonts(FontBlob::from_static(GEIST_VAR), None);
    let inter_id = priv_col.family_id("Inter").unwrap();
    let geist_id = priv_col.family_id("Geist").unwrap();
    priv_col.set_generic_families(GenericFamily::SansSerif, [inter_id, geist_id]);
    priv_col.set_fallbacks(FallbackKey::new(Script::from_bytes(*b"Deva"), None), [geist_id]);
    priv_col.set_fallbacks(FallbackKey::new(Script::from_bytes(*b"Hang"), None), [geist_id]);

    let mut shared_col = priv_col.clone();
    shared_col.make_shared();

    let mixed_samples = [
        "fi fl ffi office waffle -> <= >= !=",
        "caf\u{00E9} e\u{0301} a\u{0308} n\u{0303} A\u{030A}",
        "Hello \u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947} \u{0915}\u{094D}\u{0937} \u{D55C}\u{AE00} \u{1100}\u{1161}\u{11A8} \u{0645}\u{0631}\u{062D}\u{0628}\u{0627} \u{4E16}\u{754C}",
    ];
    let mut s_priv = EngineScratch::new();
    let mut s_shared = EngineScratch::new();
    let span = SpanInput::plain(FamilyStack::from_slice(&[inter_id]), 15.0);
    for sample in mixed_samples {
        let a = s_priv.shape_paragraph(
            sample, &span, &[], &[], &[], BaseDirection::Auto,
            AnalysisMode::default(), LineBreakConfig::default(), true, &priv_col,
        );
        let b = s_shared.shape_paragraph(
            sample, &span, &[], &[], &[], BaseDirection::Auto,
            AnalysisMode::default(), LineBreakConfig::default(), true, &shared_col,
        );
        assert_eq!(a.runs.len(), b.runs.len(), "run count parity for {sample:?}");
        assert_eq!(a.clusters.len(), b.clusters.len(), "cluster count parity for {sample:?}");
        assert_eq!(a.glyphs.len(), b.glyphs.len(), "glyph count parity for {sample:?}");
        for (ra, rb) in a.runs.iter().zip(b.runs.iter()) {
            assert_eq!(ra.advance.to_bits(), rb.advance.to_bits(), "run advance 0-ULP parity");
            assert_eq!(ra.flags, rb.flags);
        }
        for (ca, cb) in a.clusters.iter().zip(b.clusters.iter()) {
            assert_eq!(ca.advance.to_bits(), cb.advance.to_bits(), "cluster advance 0-ULP parity");
            assert_eq!(ca.glyph_data, cb.glyph_data);
            assert_eq!(ca.flags, cb.flags);
        }
        for (ga, gb) in a.glyphs.iter().zip(b.glyphs.iter()) {
            assert_eq!(ga.id, gb.id);
            assert_eq!(ga.x.to_bits(), gb.x.to_bits());
            assert_eq!(ga.y.to_bits(), gb.y.to_bits());
            assert_eq!(ga.advance.to_bits(), gb.advance.to_bits());
        }
    }
}

#[test]
fn non_finite_attributes_match_multi_face_families_dedup_buckets_and_keep_synthesis_finite() {
    use std::ops::ControlFlow;
    use crate::fonts::collection::{AxisInfo, matching};

    let blob = FontBlob::from_static(INTER_REG);
    let cmap = scan::CharmapIndex { subtable_offset: 0, is_symbol: false, is_mac_roman: false };
    let mk = |idx: u32, w: f32, st: FontStyle, wt: f32, axes: Option<Arc<[AxisInfo]>>| {
        FaceInfo::new(blob.clone(), idx, SourceId::new(idx), FontWidth::from_ratio(w), st, FontWeight::new(wt), axes, cmap, false)
    };

    // FaceInfo::new sanitizes non-finite oblique angle (14.0), weight (400.0), and width (1.0).
    let bad_face = mk(0, f32::NAN, FontStyle::Oblique(Some(f32::NAN)), f32::INFINITY, None);
    assert_eq!((bad_face.width(), bad_face.weight(), bad_face.style()), (FontWidth::NORMAL, FontWeight::NORMAL, FontStyle::Oblique(Some(14.0))));
    let clamped = mk(1, 999.0, FontStyle::Oblique(Some(-200.0)), -50.0, None);
    assert_eq!((clamped.width(), clamped.weight(), clamped.style()), (FontWidth::from_ratio(100.0), FontWeight::new(1.0), FontStyle::Oblique(Some(-127.0))));
    let neg_w = mk(2, -2.0, FontStyle::Oblique(Some(f32::NEG_INFINITY)), 2000.0, None);
    assert_eq!((neg_w.width(), neg_w.weight(), neg_w.style()), (FontWidth::NORMAL, FontWeight::new(1000.0), FontStyle::Oblique(Some(14.0))));

    // sanitize_attributes normalizes -0.0 oblique to +0.0 and clamps/falls back out-of-range inputs.
    let nz = matching::sanitize_attributes(Attributes::new(FontWidth::from_ratio(0.0), FontStyle::Oblique(Some(-0.0)), FontWeight::new(0.0)));
    assert_eq!((nz.width, nz.weight), (FontWidth::NORMAL, FontWeight::new(1.0)));
    assert!(matches!(nz.style, FontStyle::Oblique(Some(d)) if d.to_bits() == 0));

    // Corrupt/inverted axis bounds still match cleanly and keep synthesis finite on multi-face sets.
    let axes: Arc<[AxisInfo]> = Arc::from([
        AxisInfo { tag: *b"wdth", min: f32::NAN, default: 100.0, max: 150.0 },
        AxisInfo { tag: *b"wght", min: 900.0, default: f32::NAN, max: 100.0 },
        AxisInfo { tag: *b"slnt", min: -20.0, default: 0.0, max: 20.0 },
    ]);
    let var_face = mk(3, 1.0, FontStyle::Normal, 400.0, Some(axes));
    let static_600 = mk(4, 1.0, FontStyle::Normal, 600.0, None);
    let faces = [var_face.clone(), static_600, clamped];
    let bad_attrs = [
        Attributes::new(FontWidth::from_ratio(f32::NAN), FontStyle::Oblique(Some(f32::NAN)), FontWeight::new(f32::NAN)),
        Attributes::new(FontWidth::from_ratio(f32::INFINITY), FontStyle::Oblique(Some(f32::INFINITY)), FontWeight::new(f32::NEG_INFINITY)),
        Attributes::new(FontWidth::from_ratio(-1.0), FontStyle::Oblique(Some(120.0)), FontWeight::new(5000.0)),
    ];
    for attrs in bad_attrs {
        assert_eq!(matching::match_face(&faces, attrs, true), Some(0));
        let mut visited = 0usize;
        assert!(matching::visit_matching_faces(&faces, attrs, true, |_| { visited += 1; ControlFlow::<()>::Continue(()) }).is_continue());
        assert!(visited >= 1);
        assert!(matching::compute_synthesis(&var_face, attrs).variation_settings().iter().all(|&(_, v)| v.is_finite()));
    }
    assert_eq!(matching::match_face(&[bad_face, var_face], bad_attrs[0], true), Some(0));

    // populate_cluster_buckets deduplicates repeated non-finite attribute queries.
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER_REG), None);
    col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
    let fid = col.family_id("Inter").unwrap();
    let (mut fam_buf, mut buckets, mut faces_out) = (Vec::new(), Vec::new(), Vec::new());
    for attrs in [bad_attrs[0], bad_attrs[1], bad_attrs[0]] {
        col.populate_cluster_buckets(&[fid], attrs, false, Script::from_bytes(*b"Latn"), None, &mut fam_buf, &mut buckets, &mut faces_out);
    }
    assert_eq!((buckets.len(), faces_out.len()), (1, 1));
    assert_eq!(buckets[0].1, Attributes::new(FontWidth::NORMAL, FontStyle::Oblique(None), FontWeight::NORMAL));

    // register_fonts + unregister_font with out-of-range/NaN overrides leaves 0 stale faces.
    let mut ucol = FontCollection::new();
    for (w, st, wt) in [(999.0, -200.0, 9999.0), (f32::NAN, f32::NAN, f32::NAN), (1.0, 14.1, 400.0)] {
        let (w, st, wt) = (FontWidth::from_ratio(w), FontStyle::Oblique(Some(st)), FontWeight::new(wt));
        let ufid = ucol.register_fonts(blob.clone(), Some(FontInfoOverride { family_name: None, width: Some(w), style: Some(st), weight: Some(wt) }))[0].0;
        assert!(ucol.unregister_font(ufid, w, st, wt) && ucol.family(ufid).unwrap().fonts().is_empty());
    }
}