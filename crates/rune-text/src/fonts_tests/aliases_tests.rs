use std::path::PathBuf;
use std::sync::Arc;

use crate::PositionedItem;
use crate::fonts::blob::FontBlob as Blob;
use rune_core::tok::{Family, TextStyle};

use crate::{Span, TextSystem, resolved_family_of};

/// Builds a minimal valid SFNT font based on bundled IBM Plex Mono with explicit `name` table
/// records `(language_id, name_id, value)` (Windows platform 3, encoding 1, UTF-16BE), a Format 12
/// `cmap` mapping `codepoints` to nonzero glyph IDs `1..=N`, and an optional `COLR` table.
fn make_localized_font(
    name_entries: &[(u16, u16, &str)],
    codepoints: &[char],
    is_color: bool,
) -> Vec<u8> {
    const BASE: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
    let num = u16::from_be_bytes([BASE[4], BASE[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + 1);
    for rec in BASE[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        tables.push((tag, BASE[off..off + len].to_vec()));
    }

    let mut cps: Vec<u32> = codepoints.iter().map(|&c| c as u32).collect();
    cps.sort_unstable();
    cps.dedup();
    let sub_len = (16 + 12 * cps.len()) as u32;
    let mut cmap = Vec::with_capacity(12 + sub_len as usize);
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&10u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&12u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&sub_len.to_be_bytes());
    cmap.extend_from_slice(&0u32.to_be_bytes());
    cmap.extend_from_slice(&(cps.len() as u32).to_be_bytes());
    for (i, cp) in cps.into_iter().enumerate() {
        cmap.extend_from_slice(&cp.to_be_bytes());
        cmap.extend_from_slice(&cp.to_be_bytes());
        cmap.extend_from_slice(&((i as u32) + 1).to_be_bytes());
    }

    // OpenType requires name records sorted by (platformID, encodingID, languageID, nameID).
    let mut sorted: Vec<(u16, u16, &str)> = name_entries.to_vec();
    sorted.sort_by_key(|&(lang, id, _)| (lang, id));
    let mut str_data = Vec::new();
    let mut records = Vec::new();
    for (lang_id, name_id, val) in sorted {
        let offset = str_data.len() as u16;
        for u in val.encode_utf16() {
            str_data.extend_from_slice(&u.to_be_bytes());
        }
        let len = (str_data.len() as u16) - offset;
        records.push((lang_id, name_id, len, offset));
    }
    let storage_off = (6 + records.len() * 12) as u16;
    let mut name = Vec::with_capacity(storage_off as usize + str_data.len());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    name.extend_from_slice(&storage_off.to_be_bytes());
    for (lang_id, name_id, len, offset) in records {
        name.extend_from_slice(&3u16.to_be_bytes()); // Windows
        name.extend_from_slice(&1u16.to_be_bytes()); // Unicode BMP
        name.extend_from_slice(&lang_id.to_be_bytes());
        name.extend_from_slice(&name_id.to_be_bytes());
        name.extend_from_slice(&len.to_be_bytes());
        name.extend_from_slice(&offset.to_be_bytes());
    }
    name.extend_from_slice(&str_data);

    tables.retain(|(tag, _)| !matches!(tag, b"cmap" | b"name" | b"COLR"));
    tables.push((*b"cmap", cmap));
    tables.push((*b"name", name));
    if is_color {
        tables.push((*b"COLR", vec![0u8; 14]));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

/// Packs multiple single-face SFNT byte buffers into a valid TrueType Collection (`.ttc`).
fn pack_ttc(faces: &[Vec<u8>]) -> Vec<u8> {
    let header_len = 12 + faces.len() * 4;
    let mut face_offsets = Vec::with_capacity(faces.len());
    let mut cursor = header_len;
    for face in faces {
        face_offsets.push(cursor as u32);
        cursor += (face.len() + 3) & !3;
    }

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    for &off in &face_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    for (face, &base_off) in faces.iter().zip(&face_offsets) {
        let mut patched = face.clone();
        let num_tables = u16::from_be_bytes([patched[4], patched[5]]) as usize;
        for i in 0..num_tables {
            let off_pos = 12 + i * 16 + 8;
            let rel = u32::from_be_bytes(patched[off_pos..off_pos + 4].try_into().unwrap());
            patched[off_pos..off_pos + 4].copy_from_slice(&(rel + base_off).to_be_bytes());
        }
        out.extend_from_slice(&patched);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn shaped_families(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> Vec<(String, u16)> {
    let layout = ts.layout_rich(text, spans, style, 1.0, None);
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let font = gr.run().font();
            let family = rune_font::FontRef::from_index(font.blob.as_ref(), font.index)
                .ok()
                .and_then(|f| f.name().ok())
                .and_then(|names| {
                    use rune_font::name_id;
                    names
                        .localized_strings(name_id::TYPO_FAMILY)
                        .english_or_first()
                        .or_else(|| names.localized_strings(name_id::FAMILY).english_or_first())
                        .map(|n| n.to_string())
                })
                .unwrap_or_default();
            for g in gr.glyphs() {
                out.push((family.clone(), g.id as u16));
            }
        }
    }
    out
}

const EN_US: u16 = 0x0409;
const ZH_CN: u16 = 0x0804;
const JA_JP: u16 = 0x0411;

fn make_fxzk_font() -> Vec<u8> {
    // Mirrors issue #2936: no ID 16, Windows ID 1 has en-US "FXZK-FANXRMT" and zh-CN "繁星若梦体".
    make_localized_font(
        &[
            (EN_US, 1, "FXZK-FANXRMT"),
            (EN_US, 2, "Regular"),
            (EN_US, 4, "FXZK-FANXRMT"),
            (EN_US, 6, "FXZK-FANXRMT"),
            (ZH_CN, 1, "繁星若梦体"),
            (ZH_CN, 2, "Regular"),
            (ZH_CN, 4, "繁星若梦体"),
        ],
        &[' ', 'A', 'B', 'C', '繁', '星', '若', '梦', '体'],
        false,
    )
}

#[test]
fn localized_zh_cn_family_name_resolves_and_shapes_instead_of_fallback() {
    let font_bytes = make_fxzk_font();
    let blob = Blob::from_vec(font_bytes);

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let added = crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        blob,
    );
    assert_eq!(added.len(), 1);
    let canonical_id = added[0];

    // Confirm the underlying fontique 0.12 limitation: only en-US is registered directly.
    assert_eq!(ts.font_state.fonts.family_id("FXZK-FANXRMT"), Some(canonical_id));
    assert_eq!(ts.font_state.fonts.family_id("繁星若梦体"), None);

    // Alias lookup maps the zh-CN localized name to the exact same canonical FamilyId.
    assert_eq!(
        ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "繁星若梦体"),
        Some(canonical_id)
    );

    // Selecting by the zh-CN name in the sans slot shapes in FXZK-FANXRMT, not Inter.
    ts.apply_families("繁星若梦体, Inter", "ui-monospace");
    assert_eq!(ts.resolved_family(Family::Sans).as_deref(), Some("FXZK-FANXRMT"));

    let style = TextStyle::new(16.0, 400.0);
    let glyphs = shaped_families(&mut ts, "繁星 ABC", &[], style);
    assert!(!glyphs.is_empty());
    assert!(
        glyphs.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0),
        "zh-CN slot name must shape in FXZK-FANXRMT, not fallback: {glyphs:?}"
    );
    let layout = ts.layout_rich("繁星 ABC", &[], style, 1.0, None);
    assert_eq!(
        resolved_family_of(&crate::TextLayout::Single(layout)).as_deref(),
        Some("FXZK-FANXRMT")
    );

    // The canonical en-US name still resolves to the exact same family (alias, not rename).
    let en_glyphs = shaped_families(&mut ts, "ABC", &[], style.family(Family::Named("FXZK-FANXRMT")));
    assert!(
        en_glyphs.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0),
        "en-US name must continue resolving alongside localized alias: {en_glyphs:?}"
    );

    // Family::Named with the localized name (both bare and CSS list) also shapes directly.
    ts.apply_families("Inter", "ui-monospace");
    for list in ["繁星若梦体", "繁星若梦体, Inter"] {
        let named = shaped_families(&mut ts, "繁星 ABC", &[], style.family(Family::Named(list)));
        assert!(
            named.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0),
            "Family::Named({list:?}) must shape in FXZK-FANXRMT: {named:?}"
        );
    }

    // Mono slot and inline mono spans resolve localized names too.
    ts.apply_families("Inter", "繁星若梦体, ui-monospace");
    assert_eq!(ts.resolved_family(Family::Mono).as_deref(), Some("FXZK-FANXRMT"));
    let mono = shaped_families(&mut ts, "ABC", &[], style.mono());
    assert!(mono.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0));
    let span = [Span::new(0, 3).mono()];
    let inline_mono = shaped_families(&mut ts, "ABC", &span, style);
    assert!(inline_mono.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0));

    // Bare localized slot without ", Inter" is recognized as resolved (does not ask Latin slot fallback).
    let mut bare_ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    crate::fonts::system_fonts::register_blob(
        &mut bare_ts.font_state.fonts,
        &mut bare_ts.font_state.family_aliases,
        Blob::from_vec(make_fxzk_font()),
    );
    bare_ts.apply_families("繁星若梦体", "ui-monospace");
    assert!(
        bare_ts.font_state.symbol_families.is_empty(),
        "resolved localized slot must not trigger missing-slot system fallback: {:?}",
        bare_ts.font_state.symbol_families
    );
}

#[test]
fn localized_typographic_family_aliases_work_without_aliasing_subfamily_id1_names() {
    let regular = make_localized_font(
        &[
            (EN_US, 1, "Starlight Sans"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "StarlightSans-Regular"),
            (EN_US, 16, "Starlight Sans"),
            (ZH_CN, 16, "星光黑体"),
            (JA_JP, 1, "スターライト"),
        ],
        &['A', 'B'],
        false,
    );
    let heavy = make_localized_font(
        &[
            (EN_US, 1, "Starlight Sans Heavy"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "StarlightSans-Heavy"),
            (EN_US, 16, "Starlight Sans"),
            (ZH_CN, 1, "星光黑体 Heavy"),
            (ZH_CN, 16, "星光黑体"),
        ],
        &['A', 'B'],
        false,
    );

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let id = crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(regular),
    )[0];
    crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(heavy),
    );

    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "Starlight Sans"), Some(id));
    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "星光黑体"), Some(id));
    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "スターライト"), Some(id));
    assert_eq!(
        ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "Starlight Sans Heavy"),
        None,
        "subfamily-suffixed ID 1 on a face with ID 16 must not alias to the base family"
    );
    assert_eq!(
        ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "星光黑体 Heavy"),
        None,
        "localized subfamily-suffixed ID 1 must not alias to the base family"
    );
}

#[test]
fn case_insensitive_aliases_and_canonical_name_precedence() {
    let font_a = make_localized_font(
        &[
            (EN_US, 1, "Alpha Canonical"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "AlphaCanonical"),
            (0x040C, 1, "Étoile Sans"), // fr-FR
        ],
        &['A'],
        false,
    );
    let font_b = make_localized_font(
        &[
            (EN_US, 1, "Étoile Sans"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "EtoileSans"),
        ],
        &['A'],
        false,
    );

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let id_a = crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(font_a),
    )[0];

    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "étoile sans"), Some(id_a));
    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "ÉTOILE SANS"), Some(id_a));

    // Once a font whose canonical name is "Étoile Sans" is registered, the canonical name wins.
    let id_b = crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(font_b),
    )[0];
    assert_ne!(id_a, id_b);
    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "Étoile Sans"), Some(id_b));
    assert_eq!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "étoile sans"), Some(id_b));
}

#[test]
fn ttc_collection_maps_each_face_localized_name_to_its_own_family() {
    let face0 = make_localized_font(
        &[
            (EN_US, 1, "YaHei Test"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "YaHeiTest"),
            (ZH_CN, 1, "雅黑测试"),
        ],
        &['A', '雅'],
        false,
    );
    let face1 = make_localized_font(
        &[
            (EN_US, 1, "YaHei UI Test"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "YaHeiUITest"),
            (ZH_CN, 1, "雅黑 UI 测试"),
        ],
        &['A', '雅'],
        false,
    );
    let ttc = pack_ttc(&[face0, face1]);

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    let added = crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(ttc),
    );
    assert_eq!(added.len(), 2, "TTC must register both families");

    let style = TextStyle::new(16.0, 400.0);
    let g0 = shaped_families(&mut ts, "雅A", &[], style.family(Family::Named("雅黑测试")));
    assert!(
        g0.iter().all(|(fam, gid)| fam == "YaHei Test" && *gid != 0),
        "first TTC face localized name must resolve to YaHei Test: {g0:?}"
    );
    let g1 = shaped_families(&mut ts, "雅A", &[], style.family(Family::Named("雅黑 UI 测试")));
    assert!(
        g1.iter().all(|(fam, gid)| fam == "YaHei UI Test" && *gid != 0),
        "second TTC face localized name must resolve to YaHei UI Test: {g1:?}"
    );
}

#[test]
fn async_installed_family_arrival_registers_localized_and_requested_aliases() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.apply_families("繁星若梦体, Inter", "ui-monospace");

    let blob = Blob::from_vec(make_fxzk_font());
    let fake_path = PathBuf::from("synthetic-fxzk.ttf");
    ts.push_installed_family_for_test("繁星若梦体".to_owned(), vec![(fake_path.clone(), blob.clone())]);
    assert!(ts.follow_async_fallbacks(), "localized async arrival must trigger relayout");

    let style = TextStyle::new(16.0, 400.0);
    let glyphs = shaped_families(&mut ts, "繁星 ABC", &[], style);
    assert!(
        glyphs.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0),
        "async arrival of localized family must shape in FXZK-FANXRMT: {glyphs:?}"
    );

    // Platform-level alias (not present in the font's name table, e.g. fontconfig/Android <alias>).
    ts.push_installed_family_for_test("PlatformAliasName".to_owned(), vec![(fake_path, blob)]);
    assert!(ts.follow_async_fallbacks(), "new platform requested-name alias must trigger relayout");
    let alias_glyphs = shaped_families(&mut ts, "ABC", &[], style.family(Family::Named("PlatformAliasName")));
    assert!(
        alias_glyphs.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0),
        "platform-level requested alias must shape in FXZK-FANXRMT: {alias_glyphs:?}"
    );
}

#[test]
fn localized_emoji_family_name_resolves_for_preferred_emoji() {
    let emoji = make_localized_font(
        &[
            (EN_US, 1, "Star Emoji"),
            (EN_US, 2, "Regular"),
            (EN_US, 6, "StarEmoji"),
            (ZH_CN, 1, "星辰表情"),
        ],
        &['\u{1F680}'],
        true,
    );

    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        Blob::from_vec(emoji),
    );
    ts.apply_emoji_family(Some("星辰表情"));

    let style = TextStyle::new(16.0, 400.0);
    let glyphs = shaped_families(&mut ts, "Go 🚀", &[], style);
    assert!(
        glyphs.iter().any(|(fam, gid)| fam == "Star Emoji" && *gid != 0),
        "localized emoji family name must shape emoji with Star Emoji: {glyphs:?}"
    );
    assert!(ts.font_state.emoji.is_none(), "covered localized emoji family must not load system emoji");
}

#[test]
fn face_weights_register_records_localized_aliases_for_bundled_fonts() {
    let bytes: &'static [u8] = Box::leak(make_fxzk_font().into_boxed_slice());
    let mut ts = TextSystem::new_local(&[bytes], ("繁星若梦体", "繁星若梦体"));
    assert_eq!(ts.resolved_family(Family::Sans).as_deref(), Some("FXZK-FANXRMT"));
    let style = TextStyle::new(16.0, 400.0);
    let glyphs = shaped_families(&mut ts, "繁星 ABC", &[], style);
    assert!(
        glyphs.iter().all(|(fam, gid)| fam == "FXZK-FANXRMT" && *gid != 0),
        "bundled font named by localized alias must shape in FXZK-FANXRMT: {glyphs:?}"
    );
}

#[cfg(windows)]
#[test]
fn windows_direct_write_localized_cjk_name_shapes_directly() {
    if !crate::system_fonts_enabled() {
        return;
    }
    // Microsoft YaHei ships on Windows with en-US "Microsoft YaHei" and zh-CN "微软雅黑".
    if crate::fonts::system_fonts::installed_family_files("微软雅黑").is_empty() {
        return;
    }
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.apply_families("微软雅黑, Inter", "ui-monospace");
    assert_eq!(ts.resolved_family(Family::Sans).as_deref(), Some("Microsoft YaHei"));

    let style = TextStyle::new(16.0, 400.0);
    let glyphs = shaped_families(&mut ts, "微软雅黑 ABC", &[], style);
    assert!(!glyphs.is_empty());
    assert!(
        glyphs.iter().all(|(fam, gid)| fam == "Microsoft YaHei" && *gid != 0),
        "DirectWrite localized name '微软雅黑' must shape in Microsoft YaHei, not Inter: {glyphs:?}"
    );
}
