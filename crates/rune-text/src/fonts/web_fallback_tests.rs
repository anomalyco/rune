use parley::{FontFamilyName, GenericFamily};

use super::{
    DEFAULT_WEB_MONO, DEFAULT_WEB_SANS, PLATFORM_FAMILY_NAME, PlatformFamilyScope,
    format_canvas_font, format_css_family_stack, web_default_families, web_slot_families,
};

#[test]
fn default_and_slot_families_reflect_embedded_fonts_mode() {
    assert_eq!(web_default_families(true), ("Inter", "IBM Plex Mono"));
    assert_eq!(web_default_families(false), (DEFAULT_WEB_SANS, DEFAULT_WEB_MONO));

    assert_eq!(
        web_slot_families("Geist", "Geist Mono", true),
        ("Geist, Inter".to_owned(), "Geist Mono, IBM Plex Mono".to_owned()),
    );
    assert_eq!(
        web_slot_families("Geist, system-ui", "Geist Mono, ui-monospace", false),
        ("Geist, system-ui".to_owned(), "Geist Mono, ui-monospace".to_owned()),
    );
}

#[test]
fn css_family_stack_preserves_host_and_generic_families_and_appends_safe_tail() {
    let sans = [
        FontFamilyName::named("Geist"),
        FontFamilyName::named("Inter"),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    assert_eq!(
        format_css_family_stack(&sans, false),
        "\"Geist\", \"Inter\", system-ui, sans-serif",
    );

    let mono = [
        FontFamilyName::named("JetBrains Mono"),
        FontFamilyName::Generic(GenericFamily::UiMonospace),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    assert_eq!(
        format_css_family_stack(&mono, true),
        "\"JetBrains Mono\", ui-monospace, monospace",
    );

    let serif = [
        FontFamilyName::named("Georgia"),
        FontFamilyName::Generic(GenericFamily::Serif),
    ];
    assert_eq!(
        format_css_family_stack(&serif, false),
        "\"Georgia\", serif, system-ui, sans-serif",
    );

    // Empty stack still yields a valid browser/system fallback.
    assert_eq!(format_css_family_stack(&[], false), DEFAULT_WEB_SANS);
    assert_eq!(format_css_family_stack(&[], true), DEFAULT_WEB_MONO);
}

#[test]
fn css_family_stack_deduplicates_keywords_and_escapes_unsafe_names() {
    let stack = [
        FontFamilyName::named("  -apple-system "),
        FontFamilyName::named("BlinkMacSystemFont"),
        FontFamilyName::named("system-ui"),
        FontFamilyName::Generic(GenericFamily::SystemUi),
        FontFamilyName::named("Weird \"Font\"\\\n;body{}"),
        FontFamilyName::named("weird \"font\"\\;body{}"),
    ];
    assert_eq!(
        format_css_family_stack(&stack, false),
        "-apple-system, BlinkMacSystemFont, system-ui, \"Weird \\\"Font\\\"\\\\;body{}\", sans-serif",
    );
}

#[test]
fn canvas_font_shorthand_clamps_weight_and_invalid_size() {
    assert_eq!(
        format_canvas_font(15.0, 600, false, "\"Geist\", system-ui, sans-serif"),
        "600 15px \"Geist\", system-ui, sans-serif",
    );
    assert_eq!(
        format_canvas_font(13.0, 400, true, DEFAULT_WEB_MONO),
        "italic 400 13px ui-monospace, monospace",
    );
    assert_eq!(
        format_canvas_font(f32::NAN, 0, false, ""),
        "1 14px system-ui, sans-serif",
    );
    assert_eq!(
        format_canvas_font(12.0, 2000, false, "serif"),
        "1000 12px serif",
    );
}

#[test]
fn platform_family_scope_resolves_subslice_overrides_with_last_match_precedence() {
    let text = "Hello `code` and serif world";
    let scope = PlatformFamilyScope::new(
        text,
        "\"Geist\", system-ui, sans-serif".to_owned(),
        vec![
            (6..12, "\"JetBrains Mono\", ui-monospace, monospace".to_owned()),
            (17..22, "\"Georgia\", serif, system-ui, sans-serif".to_owned()),
            // Overlapping later override wins for bytes 17..22.
            (17..22, "\"Newsreader\", serif, system-ui, sans-serif".to_owned()),
        ],
    );

    assert_eq!(scope.resolve(&text[0..5]), "\"Geist\", system-ui, sans-serif");
    assert_eq!(scope.resolve(&text[6..12]), "\"JetBrains Mono\", ui-monospace, monospace");
    assert_eq!(scope.resolve(&text[17..22]), "\"Newsreader\", serif, system-ui, sans-serif");
    assert_eq!(scope.resolve(&text[23..28]), "\"Geist\", system-ui, sans-serif");
    // Unrelated string allocation safely falls back to default_css without panicking.
    let external = String::from("external");
    assert_eq!(scope.resolve(&external), "\"Geist\", system-ui, sans-serif");
}
