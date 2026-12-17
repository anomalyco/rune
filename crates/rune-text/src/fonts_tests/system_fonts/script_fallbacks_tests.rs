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
