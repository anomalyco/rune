use crate::PositionedItem;
use crate::fonts::locale::Language;
use rune_core::tok::{Family, TextStyle};
use rune_core::dwrite_com::to_wide;
use rune_win32::core::BOOL;

use crate::fonts::system_fonts::direct_write::{
    DW, default_face, default_face_path_and_index, fallback_family_files, family_files,
    locale_name,
};
use crate::TextSystem;

#[test]
fn empty_locale_tag_encodes_invariant_nul_without_user_default() {
    assert_eq!(locale_name(Some("")), vec![0u16]);
}

#[test]
fn pa_arab_pk_resolves_local_arabic_font_with_zero_tofu() {
    let files = fallback_family_files(&['گ', 'ھ', 'ر', 'ں'], Some("pa-Arab-PK"));
    assert!(!files.is_empty(), "pa-Arab-PK must fall back to a local Arabic font on Windows");

    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    ts.set_language(Language::parse("pa-Arab-PK").ok());
    let sample = "گھر سیشن لبھو نواں";
    let layout = ts.layout_rich(sample, &[], TextStyle::new(13.0, 400.0), 1.5, None);
    let mut count = 0usize;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            for g in gr.glyphs() {
                assert_ne!(g.id, 0, "unexpected .notdef (tofu) in Shahmukhi Punjabi {sample:?}");
                count += 1;
            }
        }
    }
    assert!(count > 0, "expected shaped Punjabi glyphs");
}

#[test]
fn tibetan_dz_resolves_fallback_and_preserves_map_characters_scale() {
    let files = fallback_family_files(&['\u{0F40}', '\u{0F56}'], Some("dz"));
    assert!(!files.is_empty(), "dz Tibetan must resolve a local fallback font on Windows");
    assert!(
        files.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains("himalaya")),
        "expected Microsoft Himalaya for Windows dz Tibetan fallback, got {files:?}"
    );
    let factor = crate::fonts::optical_scale::scale_for_family("Microsoft Himalaya")
        .expect("Microsoft Himalaya fallback must record DirectWrite MapCharacters scale");
    assert!(
        factor > 1.0,
        "expected Microsoft Himalaya MapCharacters scale > 1.0, got {factor}"
    );

    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    ts.set_language(Language::parse("dz").ok());
    let sample = "Latin \u{0F40}\u{0F56}\u{0F7C}\u{0F51}";
    let base_pt = 13.0;
    let dpi_scale = 1.5;
    let layout = ts.layout_rich(sample, &[], TextStyle::new(base_pt, 400.0), dpi_scale, None);
    let mut saw_tibetan = false;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if sample[run.text_range()].contains('\u{0F40}') {
                saw_tibetan = true;
                assert!(
                    (run.font_size() - base_pt * dpi_scale * factor).abs() < 0.05,
                    "expected Tibetan fallback run to apply recorded {factor}x scale: got {}",
                    run.font_size()
                );
            }
        }
    }
    assert!(saw_tibetan, "expected shaped Tibetan fallback run");

    // Explicitly choosing Microsoft Himalaya must NOT apply the fallback optical scale.
    let tibetan = "\u{0F40}\u{0F56}\u{0F7C}\u{0F51}";
    let explicit_style = TextStyle::new(base_pt, 400.0)
        .family(rune_core::tok::Family::Named("Microsoft Himalaya"));
    let explicit_layout = ts.layout_rich(tibetan, &[], explicit_style, dpi_scale, None);
    let mut saw_explicit = false;
    for line in explicit_layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if tibetan[run.text_range()].contains('\u{0F40}') {
                saw_explicit = true;
                assert!(
                    (run.font_size() - base_pt * dpi_scale).abs() < 0.05,
                    "explicit Microsoft Himalaya run must stay unscaled: got {}",
                    run.font_size()
                );
            }
        }
    }
    assert!(saw_explicit, "expected shaped explicit Microsoft Himalaya run");
}

fn windows_font_installed(file: &str) -> bool {
    let windir =
        std::env::var_os("WINDIR").unwrap_or_else(|| std::ffi::OsString::from("C:\\Windows"));
    std::path::PathBuf::from(windir).join("Fonts").join(file).is_file()
}

fn assert_typographic_family_resolves_and_shapes(
    family_name: &'static str,
    expected_file_fragment: &str,
    expected_weights: &[u16],
) {
    let families = crate::installed_families();
    let entry = families
        .iter()
        .find(|f| f.name().eq_ignore_ascii_case(family_name))
        .unwrap_or_else(|| {
            panic!("installed_families() must include typographic family {family_name:?}")
        });
    for &w in expected_weights {
        assert!(
            entry.weights().contains(&w),
            "expected {family_name:?} to report variable weight {w}, got {:?}",
            entry.weights()
        );
    }

    let files = family_files(&[family_name]);
    assert!(!files.is_empty(), "family_files(&[{family_name:?}]) must resolve local paths");
    assert!(
        files.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment)),
        "expected {family_name:?} files to include {expected_file_fragment:?}, got {files:?}"
    );

    assert!(default_face(family_name).is_some(), "default_face({family_name:?}) must resolve");
    let (face_path, _) = default_face_path_and_index(family_name)
        .unwrap_or_else(|| panic!("default_face_path_and_index({family_name:?}) must resolve"));
    assert!(
        face_path.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment),
        "expected {family_name:?} default face path to include {expected_file_fragment:?}, got {face_path:?}"
    );

    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    let sample = "Hello typographic variable font 0123";
    let style = TextStyle::new(14.0, 400.0).family(Family::Named(family_name));
    let layout = ts.layout_rich(sample, &[], style, 1.0, None);
    let mut shaped_glyphs = 0usize;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let font = gr.run().font();
            let resolved_family = rune_font::FontRef::from_index(font.blob.as_ref(), font.index)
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
            assert!(
                resolved_family.eq_ignore_ascii_case(family_name),
                "Family::Named({family_name:?}) must shape without fallback, got {resolved_family:?}"
            );
            for g in gr.glyphs() {
                assert_ne!(g.id, 0, "unexpected .notdef glyph while shaping {family_name:?}");
                shaped_glyphs += 1;
            }
        }
    }
    assert!(shaped_glyphs > 0, "expected shaped glyphs for {family_name:?}");
}

#[test]
fn typographic_variable_families_enumerate_resolve_and_shape() {
    if windows_font_installed("SegUIVar.ttf") {
        assert_typographic_family_resolves_and_shapes(
            "Segoe UI Variable",
            "seguivar",
            &[300, 400, 500, 600, 700],
        );
    }
    if windows_font_installed("SitkaVF.ttf") {
        assert_typographic_family_resolves_and_shapes(
            "Sitka",
            "sitkavf",
            &[400, 500, 600, 700],
        );
    }
}

#[allow(unsafe_code)]
fn assert_wss_only_subfamily_falls_back(wss_name: &str, expected_file_fragment: &str) {
    DW.with(|dw| {
        let dw = dw.as_ref().expect("DirectWrite must initialize on Windows");
        if let Some(ref typographic) = dw.typographic {
            let wide = to_wide(wss_name);
            let (mut index, mut exists) = (0u32, 0 as BOOL);
            // SAFETY: `typographic` is a live thread-local `IDWriteFontCollection1`;
            // `FindFamilyName` reads immutable system font metadata only.
            let ok = unsafe {
                (typographic.vtbl().base.FindFamilyName)(
                    typographic.as_raw(),
                    wide.as_ptr(),
                    &mut index,
                    &mut exists,
                )
            };
            assert!(
                ok.is_err() || exists == 0,
                "expected {wss_name:?} to be absent from the typographic collection"
            );
        }
    });

    let files = family_files(&[wss_name]);
    assert!(!files.is_empty(), "legacy WSS sub-family {wss_name:?} must resolve files");
    assert!(
        files.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment)),
        "expected {expected_file_fragment:?} for {wss_name:?} via WSS fallback, got {files:?}"
    );
    assert!(
        default_face(wss_name).is_some(),
        "default_face({wss_name:?}) must resolve via WSS fallback"
    );
    let (path, _) = default_face_path_and_index(wss_name)
        .unwrap_or_else(|| panic!("default_face_path_and_index({wss_name:?}) must resolve"));
    assert!(
        path.to_string_lossy().to_ascii_lowercase().contains(expected_file_fragment),
        "expected {expected_file_fragment:?} default face for {wss_name:?}, got {path:?}"
    );
}

#[test]
fn legacy_wss_subfamily_resolves_via_wss_fallback() {
    if windows_font_installed("SegUIVar.ttf") {
        assert_wss_only_subfamily_falls_back("Segoe UI Variable Display", "seguivar");
    }
    if windows_font_installed("SitkaVF.ttf") {
        assert_wss_only_subfamily_falls_back("Sitka Banner", "sitkavf");
    }
}
