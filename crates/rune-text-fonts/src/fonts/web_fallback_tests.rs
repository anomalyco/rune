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

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[test]
fn platform_face_borrowed_units_handle_hits_and_hash_collisions() {
    use crate::fonts::platform_face::{UnitKey, Units};

    let mut units = Units::default();
    let base = UnitKey {
        text: "alpha",
        family: "Inter",
        weight: 400,
        italic: false,
        rtl: false,
        lang: "en",
        generation: 1,
    };
    let id_base = units.id_of_borrowed(base);
    assert_eq!(units.id_of_borrowed(base), id_base);
    assert_eq!(units.len(), 1);
    assert_eq!(units.text_of(id_base), Some("alpha"));

    let variants = [
        UnitKey { text: "beta", ..base },
        UnitKey { family: "Georgia", ..base },
        UnitKey { weight: 700, ..base },
        UnitKey { italic: true, ..base },
        UnitKey { rtl: true, ..base },
        UnitKey { lang: "ja", ..base },
        UnitKey { generation: 2, ..base },
    ];
    for (idx, key) in variants.into_iter().enumerate() {
        let id = units.id_of_borrowed(key);
        assert_ne!(id, id_base);
        assert_eq!(units.id_of_borrowed(key), id);
        assert_eq!(units.len(), idx + 2);
    }

    let mut collided = Units::default();
    let k1 = UnitKey { text: "one", ..base };
    let k2 = UnitKey { text: "two", ..base };
    let k3 = UnitKey { text: "three", ..base };
    let (id1, id2, id3) = (
        collided.id_of_with_digest(0xDEAD_BEEF, k1),
        collided.id_of_with_digest(0xDEAD_BEEF, k2),
        collided.id_of_with_digest(0xDEAD_BEEF, k3),
    );
    assert_ne!(id1, id2);
    assert_ne!(id2, id3);
    assert_ne!(id1, id3);
    assert_eq!(collided.bucket_len(0xDEAD_BEEF), 3);
    assert_eq!(collided.id_of_with_digest(0xDEAD_BEEF, k1), id1);
    assert_eq!(collided.id_of_with_digest(0xDEAD_BEEF, k2), id2);
    assert_eq!(collided.id_of_with_digest(0xDEAD_BEEF, k3), id3);
    assert_eq!(collided.len(), 3);
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[test]
fn platform_face_shape_scratch_reuses_and_trims_capacity_across_reentry() {
    crate::fonts::platform_face::assert_shape_scratch_reuse_and_trim();
}
