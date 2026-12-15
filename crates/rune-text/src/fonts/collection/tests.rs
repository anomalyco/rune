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
fn font_blob_zero_copy_parley_bridge_shares_arc_and_id() {
    assert_eq!(std::mem::size_of::<FontBlob>(), 24);
    let static_blob = FontBlob::from_static(INTER_REG);
    assert_eq!(static_blob.strong_count(), 1);
    assert!(std::ptr::eq(static_blob.data().as_ptr(), INTER_REG.as_ptr()));

    let bridged = static_blob.to_fontique();
    assert_eq!(static_blob.strong_count(), 2);
    assert_eq!(bridged.id(), static_blob.id());
    assert!(std::ptr::eq(bridged.data().as_ptr(), INTER_REG.as_ptr()));

    let roundtrip = FontBlob::from_fontique(bridged);
    assert_eq!(roundtrip, static_blob);
    assert_eq!(roundtrip.strong_count(), 2);
    drop(roundtrip);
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