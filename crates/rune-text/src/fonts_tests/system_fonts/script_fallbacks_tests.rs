use std::path::PathBuf;

use crate::fonts::blob::FontBlob as Blob;

use crate::fonts::system_fonts::script_fallbacks::fallback_retry_locales;
use crate::TextSystem;
use crate::fonts::fallback;
use crate::fonts_tests::system_fonts::tests::make_test_font;

#[test]
fn pa_arab_pk_retries_base_arabic_then_neutral_locale() {
    assert_eq!(fallback_retry_locales(&['گ', 'ں'], Some("pa-Arab-PK")), vec!["ar", ""]);
    assert_eq!(fallback_retry_locales(&['گ'], Some("ar")), vec![""]);
    assert_eq!(fallback_retry_locales(&['گ'], Some("")), vec!["ar"]);
    assert_eq!(fallback_retry_locales(&['ש'], Some("yi-Hebr")), vec!["he", ""]);
    assert_eq!(fallback_retry_locales(&['ཀ'], Some("dz")), vec![""]);
}

#[test]
fn tamil_script_fallback_is_registered_with_retry_locale_and_windows_defaults() {
    let taml = fallback::SCRIPT_FONTS
        .iter()
        .find(|sf| sf.script == b"Taml")
        .expect("Taml entry in SCRIPT_FONTS");
    assert!(taml.covers('\u{0B80}'));
    assert!(taml.covers('ச'));
    assert!(taml.covers('\u{0BC8}'));
    assert!(taml.covers('\u{0BFF}'));
    assert!(!taml.covers('a'));

    assert_eq!(fallback_retry_locales(&['ச', '\u{0BC6}'], Some("ta-SG")), vec!["ta", ""]);
    assert_eq!(fallback_retry_locales(&['ச'], Some("ta")), vec![""]);
    assert_eq!(fallback_retry_locales(&['ச'], Some("")), vec!["ta"]);

    #[cfg(windows)]
    {
        use crate::fonts::system_fonts::script_fallbacks::windows_script_default_families;
        assert_eq!(windows_script_default_families(b"Taml"), &["Nirmala UI", "Nirmala Text"]);
    }
}

#[test]
fn empty_script_fallback_never_permanently_latches_script_bit() {
    let arab_idx = fallback::SCRIPT_FONTS
        .iter()
        .position(|f| f.script == b"Arab")
        .expect("Arab script entry");
    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    assert_eq!(ts.font_state.scripts & (1u64 << arab_idx), 0);

    // Failed lookup (zero families returned) must NOT latch the script bit.
    assert!(!ts.register_script_entries(arab_idx, Vec::new()));
    assert_eq!(
        ts.font_state.scripts & (1u64 << arab_idx),
        0,
        "empty script load must not permanently latch self.scripts"
    );

    if !crate::system_fonts_enabled() {
        return;
    }
    // Subsequent retry returning a real Arabic font registers and latches the bit.
    let arabic_bytes = make_test_font("TestArabicFallback", &['گ', 'ھ', 'ر', 'ں'], false);
    let entry = (PathBuf::from("test-arabic-fallback.ttf"), Blob::from_vec(arabic_bytes));
    assert!(ts.register_script_entries(arab_idx, vec![entry]));
    assert_ne!(
        ts.font_state.scripts & (1u64 << arab_idx),
        0,
        "successful script load should latch self.scripts"
    );
}

#[test]
fn explicit_hani_script_fallback_covers_hanzi_and_fullwidth_punctuation_over_symbol_family() {
    use super::tests::{glyph_signature, register_test_font};
    use crate::TextStyle;
    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");

    let mut ts = TextSystem::new_local(&[INTER], ("Inter", "ui-monospace"));
    ts.font_state.symbol_families.clear();
    register_test_font(&mut ts, make_test_font("Mock Apple Symbols", &['？', '，', '！', '：', '；', '✦'], false));
    ts.font_state.push_symbol_family_for_test("Mock Apple Symbols", false);
    let sys_cjk = register_test_font(&mut ts, make_test_font("Mock Sys CJK", &['测', '试', '文', '字', '？', '，', '。', '！', '：', '；'], false));
    ts.font_state.fallbacks.system_cjk.push(sys_cjk);
    ts.font_state.register_cjk_fallbacks(&[sys_cjk]);
    register_test_font(&mut ts, make_test_font("User Hani Override", &['测', '试', '文', '字', '？', '，', '。', '！', '：', '；'], false));
    assert!(ts.set_script_fallback(*b"Hani", "User Hani Override"));

    let sample = "测试文字？，。！：；✦";
    ts.font_state.fallbacks.cjk.extend([None, Some("zh-CN".to_owned())]);
    ts.font_state.fallbacks.asked.extend(sample.chars());

    let (glyphs, _, _) = glyph_signature(&mut ts, sample, &[], TextStyle::new(16.0, 400.0));
    assert_eq!(glyphs.len(), 11, "{glyphs:?}");
    for (i, (fam, gid)) in glyphs.iter().enumerate() {
        let want = if i == 10 { "Mock Apple Symbols" } else { "User Hani Override" };
        assert_eq!(fam, want, "glyph[{i}] got {fam} (gid={gid})");
        assert_ne!(*gid, 0);
    }
}
