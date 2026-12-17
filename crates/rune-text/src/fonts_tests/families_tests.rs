use crate::fonts::families::{global_font_epoch_relaxed, tls_font_override_count};
use crate::fonts::language::ThreadLanguageGuard;
use crate::{
    FontConfig, TextStyle, TextSystem, clear_family_features, clear_script_fonts,
    set_family_features, set_script_fonts,
};

#[test]
fn global_font_epoch_and_tls_override_count_invalidate_warm_text_systems() {
    let style = TextStyle::new(14.0, 400.0);
    let mut ts = TextSystem::default();
    let mut isolated = TextSystem::with_config(FontConfig::new().system_fonts(false));

    // Initial layout runs the cold sync once and caches `last_global_epoch` when no TLS override is active.
    let _ = ts.layout_rich("Warm epoch check", &[], style, 1.0, None);
    let _ = isolated.layout_rich("Warm epoch check", &[], style, 1.0, None);
    let iso_epoch_before = isolated.text_epoch();

    // 1. Scoped TLS language override bumps active override count, forces cold sync on every
    //    layout, picks up the TLS language, and restores + bumps epoch on Drop.
    let epoch_before_guard = global_font_epoch_relaxed();
    {
        let guard = ThreadLanguageGuard::new();
        assert!(tls_font_override_count() >= 1);
        guard.set(Some("ja"));
        let _ = ts.layout_rich("設定", &[], style, 1.0, None);
        assert_eq!(ts.language().map(|l| l.to_string()).as_deref(), Some("ja"));
        assert_eq!(
            ts.layouts.last_global_epoch(),
            0,
            "active TLS override must keep last_global_epoch dirty so warm fast path stays bypassed",
        );

        guard.set(Some("ko"));
        let _ = ts.layout_rich("設定", &[], style, 1.0, None);
        assert_eq!(ts.language().map(|l| l.to_string()).as_deref(), Some("ko"));
    }
    // Guard dropped: low-48-bit epoch advanced so TextSystem resyncs back to global language.
    assert_ne!(global_font_epoch_relaxed(), epoch_before_guard);
    let _ = ts.layout_rich("設定", &[], style, 1.0, None);
    assert_ne!(
        ts.language().map(|l| l.to_string()).as_deref(),
        Some("ko"),
        "dropping ThreadLanguageGuard must resync TextSystem back to global language",
    );

    // 2. Script fallback mutation bumps GLOBAL_FONT_EPOCH and invalidates shaped caches.
    clear_script_fonts();
    let _ = ts.layout_rich("Script warm", &[], style, 1.0, None);
    let shaped_epoch_before_script = ts.text_epoch();
    let global_before_script = global_font_epoch_relaxed();
    set_script_fonts([(b"Hebr", "Arial")]);
    assert_ne!(global_font_epoch_relaxed(), global_before_script);
    let _ = ts.layout_rich("Script warm", &[], style, 1.0, None);
    assert!(
        ts.text_epoch() > shaped_epoch_before_script,
        "set_script_fonts must invalidate TextSystem through GLOBAL_FONT_EPOCH",
    );
    clear_script_fonts();
    let _ = ts.layout_rich("Script warm", &[], style, 1.0, None);

    // 3. Per-family OpenType feature mutation bumps GLOBAL_FONT_EPOCH and invalidates shaped caches.
    clear_family_features();
    let _ = ts.layout_rich("Feature warm", &[], style, 1.0, None);
    let shaped_epoch_before_feat = ts.text_epoch();
    let global_before_feat = global_font_epoch_relaxed();
    set_family_features("Inter", "'ss01' 1");
    assert_ne!(global_font_epoch_relaxed(), global_before_feat);
    let _ = ts.layout_rich("Feature warm", &[], style, 1.0, None);
    assert!(
        ts.text_epoch() > shaped_epoch_before_feat,
        "set_family_features must invalidate TextSystem through GLOBAL_FONT_EPOCH",
    );
    clear_family_features();
    let _ = ts.layout_rich("Feature warm", &[], style, 1.0, None);

    // 4. Isolated TextSystem never observes global or TLS overrides.
    let _ = isolated.layout_rich("Warm epoch check", &[], style, 1.0, None);
    assert_eq!(isolated.text_epoch(), iso_epoch_before);
}

#[test]
fn packed_global_font_epoch_low_wrap_skips_zero_and_preserves_high_bits() {
    use crate::fonts::families::{EPOCH_MASK, TLS_OVERRIDE_SHIFT, next_epoch_low};

    assert_eq!(next_epoch_low(0), 1);
    assert_eq!(next_epoch_low(1), 2);
    assert_eq!(next_epoch_low(EPOCH_MASK), 1);
    let with_guards = (7u64 << TLS_OVERRIDE_SHIFT) | EPOCH_MASK;
    assert_eq!(next_epoch_low(with_guards), 1);
    assert_eq!(
        (with_guards & !EPOCH_MASK) | next_epoch_low(with_guards),
        (7u64 << TLS_OVERRIDE_SHIFT) | 1,
    );
}
