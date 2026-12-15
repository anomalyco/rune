use crate::fonts::css::FontFamilyName;
use crate::fonts::locale::GenericFamily;

use super::{
    DEFAULT_WEB_MONO, DEFAULT_WEB_SANS, PLATFORM_FAMILY_NAME, PlatformFamilyScope,
    format_canvas_font, format_css_family_stack, web_default_families, web_slot_families,
};

#[test]
fn default_and_slot_families_reflect_embedded_fonts_mode() {
    assert_eq!(web_default_families(true, true), ("Inter", "IBM Plex Mono"));
    assert_eq!(web_default_families(true, false), ("Inter", DEFAULT_WEB_MONO));
    assert_eq!(web_default_families(false, true), (DEFAULT_WEB_SANS, "IBM Plex Mono"));
    assert_eq!(web_default_families(false, false), (DEFAULT_WEB_SANS, DEFAULT_WEB_MONO));

    assert_eq!(
        web_slot_families("Geist", "Geist Mono", true, true),
        ("Geist, Inter".to_owned(), "Geist Mono, IBM Plex Mono".to_owned()),
    );
    assert_eq!(
        web_slot_families("Geist", "Geist Mono", true, false),
        ("Geist, Inter".to_owned(), "Geist Mono".to_owned()),
    );
    assert_eq!(
        web_slot_families("Geist", "Geist Mono", false, true),
        ("Geist".to_owned(), "Geist Mono, IBM Plex Mono".to_owned()),
    );
    assert_eq!(
        web_slot_families("Geist, system-ui", "Geist Mono, ui-monospace", false, false),
        ("Geist, system-ui".to_owned(), "Geist Mono, ui-monospace".to_owned()),
    );
}

#[test]
fn web_platform_face_family_list_preserves_ui_monospace_without_falling_back_to_sans() {
    let web_default = crate::fonts::system_fonts::family_list_for(
        DEFAULT_WEB_MONO,
        &[],
        "Inter",
        true,
    );
    assert_eq!(
        web_default,
        vec![
            FontFamilyName::Generic(GenericFamily::UiMonospace),
            FontFamilyName::Generic(GenericFamily::Monospace),
        ],
    );

    let web_custom = crate::fonts::system_fonts::family_list_for(
        "JetBrains Mono, ui-monospace",
        &[],
        "Inter",
        true,
    );
    assert_eq!(
        web_custom,
        vec![
            FontFamilyName::named("JetBrains Mono"),
            FontFamilyName::Generic(GenericFamily::UiMonospace),
        ],
    );

    let headless_fallback = crate::fonts::system_fonts::family_list_for(
        DEFAULT_WEB_MONO,
        &[],
        "Inter",
        false,
    );
    assert_eq!(
        headless_fallback,
        vec![
            FontFamilyName::Generic(GenericFamily::Monospace),
            FontFamilyName::named("Inter"),
        ],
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
