use crate::fonts::css::FontFamilyName;
use crate::fonts::locale::GenericFamily;

use super::{
    DEFAULT_WEB_MONO, DEFAULT_WEB_SANS, EmojiScopeStack, PLATFORM_FAMILY_NAME, PlatformFamilyScope,
    build_platform_family_scope, canvas_weight_for_run, format_canvas_font,
    format_css_family_stack, logical_size_and_dpr, normalize_cjk_canvas_weight, normalize_dpr,
    web_default_families, web_slot_families,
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
fn normalize_cjk_canvas_weight_snaps_to_nearest_hundred_away_from_400() {
    let cases = [
        (0, 1),
        (50, 50),
        (100, 100),
        (340, 300),
        (350, 300),
        (360, 400),
        (400, 400),
        (440, 400),
        (449, 400),
        (450, 500),
        (460, 500),
        (500, 500),
        (530, 500),
        (549, 500),
        (550, 600),
        (600, 600),
        (700, 700),
        (900, 900),
        (950, 950),
        (1000, 1000),
        (2000, 1000),
    ];
    for (input, expected) in cases {
        assert_eq!(normalize_cjk_canvas_weight(input), expected, "weight {input}");
    }
}

#[test]
fn canvas_weight_for_run_snaps_only_cjk_runs() {
    for cjk in ["中文", "日本語カタカナ", "한국어", "。", "Ａ", "中文 hello"] {
        assert_eq!(canvas_weight_for_run(440.0, cjk), 400, "{cjk} @ 440");
        assert_eq!(canvas_weight_for_run(530.0, cjk), 500, "{cjk} @ 530");
    }
    for non_cjk in ["", "Hello", "Café", "Привет", "مرحبا", "नमस्ते", "😀"] {
        assert_eq!(canvas_weight_for_run(440.0, non_cjk), 440, "{non_cjk} @ 440");
        assert_eq!(canvas_weight_for_run(530.0, non_cjk), 530, "{non_cjk} @ 530");
    }
    assert_eq!(canvas_weight_for_run(f32::NAN, "Hello"), 1);
    assert_eq!(canvas_weight_for_run(f32::NAN, "中文"), 1);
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
        dpr_bits: 1.0_f32.to_bits(),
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
        UnitKey { dpr_bits: 2.0_f32.to_bits(), ..base },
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

#[test]
fn build_platform_family_scope_prepends_emoji_for_routed_ranges_and_preserves_neighbors() {
    use rune_text_types::Span;
    use std::ops::Range;

    let sans = [
        FontFamilyName::named("InterVariable"),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let mono = [
        FontFamilyName::named("OpenMono"),
        FontFamilyName::Generic(GenericFamily::UiMonospace),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let no_sf: &[(Range<usize>, &[FontFamilyName<'static>])] = &[];
    let base_sans = "\"InterVariable\", system-ui, sans-serif";
    let base_mono = "\"OpenMono\", ui-monospace, monospace";
    let emoji_sans = "emoji, \"InterVariable\", system-ui, sans-serif";
    let emoji_mono = "emoji, \"OpenMono\", ui-monospace, monospace";

    // Unrouted text-presentation base glyph and explicit U+FE0E stay on the base sans stack.
    for text in ["\u{2600}", "\u{2600}\u{FE0E}"] {
        let scope = build_platform_family_scope(
            text, &sans, &mono, false, &[], no_sf, std::iter::empty(), None, &[], &[],
        );
        assert_eq!(scope.resolve(text), base_sans, "unrouted {text:?}");
    }

    // Routed U+2600 U+FE0F and keycap 1\u{FE0F}\u{20E3} prepend `emoji` ahead of InterVariable.
    for text in ["\u{2600}\u{FE0F}", "1\u{FE0F}\u{20E3}"] {
        let scope = build_platform_family_scope(
            text,
            &sans,
            &mono,
            false,
            &[],
            no_sf,
            [(0..text.len(), EmojiScopeStack::Base)],
            None,
            &[],
            &[],
        );
        assert_eq!(scope.resolve(text), emoji_sans, "routed {text:?}");
    }

    // Routed U+274C in a mono paragraph prepends `emoji` ahead of OpenMono.
    let cross = "\u{274C}";
    let mono_para = build_platform_family_scope(
        cross,
        &mono,
        &[],
        true,
        &[],
        no_sf,
        [(0..cross.len(), EmojiScopeStack::Base)],
        None,
        &[],
        &[],
    );
    assert_eq!(mono_para.resolve(cross), emoji_mono);

    // Inline mono span: only the routed emoji range gets `emoji`; adjacent bytes stay on OpenMono.
    let in_mono = "a \u{274C} b";
    let c_start = "a ".len();
    let c_end = c_start + cross.len();
    let mono_span = [Span::new(0, in_mono.len()).mono()];
    let inline_scope = build_platform_family_scope(
        in_mono,
        &sans,
        &mono,
        false,
        &mono_span,
        no_sf,
        [(c_start..c_end, EmojiScopeStack::Mono)],
        None,
        &[],
        &[],
    );
    assert_eq!(inline_scope.resolve(&in_mono[..c_start]), base_mono);
    assert_eq!(inline_scope.resolve(&in_mono[c_start..c_end]), emoji_mono);
    assert_eq!(inline_scope.resolve(&in_mono[c_end..]), base_mono);

    // Explicit `preferred_emoji` and `selected_color` precede `emoji`, stripping "Rune Platform".
    let sun = "\u{2600}\u{FE0F}";
    let pref_scope = build_platform_family_scope(
        sun,
        &sans,
        &mono,
        false,
        &[],
        no_sf,
        [(0..sun.len(), EmojiScopeStack::Base)],
        Some("Noto Color Emoji"),
        &[],
        &[],
    );
    assert_eq!(
        pref_scope.resolve(sun),
        "\"Noto Color Emoji\", emoji, \"InterVariable\", system-ui, sans-serif",
    );
    let selected = vec!["Twemoji".to_owned()];
    let full_scope = build_platform_family_scope(
        sun,
        &sans,
        &mono,
        false,
        &[],
        no_sf,
        [(0..sun.len(), EmojiScopeStack::Base)],
        Some("\"Noto Color Emoji\", \"Rune Platform\""),
        &selected,
        &[],
    );
    assert_eq!(
        full_scope.resolve(sun),
        "\"Noto Color Emoji\", \"Twemoji\", emoji, \"InterVariable\", system-ui, sans-serif",
    );

    // Mixed text keeps surrounding bytes on the base stack.
    let mixed = "hi \u{2600}\u{FE0F} bye";
    let s_start = "hi ".len();
    let s_end = s_start + sun.len();
    let mixed_scope = build_platform_family_scope(
        mixed,
        &sans,
        &mono,
        false,
        &[],
        no_sf,
        [(s_start..s_end, EmojiScopeStack::Base)],
        None,
        &[],
        &[],
    );
    assert_eq!(mixed_scope.resolve(&mixed[..s_start]), base_sans);
    assert_eq!(mixed_scope.resolve(&mixed[s_start..s_end]), emoji_sans);
    assert_eq!(mixed_scope.resolve(&mixed[s_end..]), base_sans);

    // Inline `span_families` preserves its selected colour prefix and base stack for emoji slices,
    // while surrounding non-emoji bytes keep the span's normal CSS stack.
    let span_stack = [
        FontFamilyName::named("Georgia"),
        FontFamilyName::named("SpanColor"),
        FontFamilyName::Generic(GenericFamily::Serif),
        FontFamilyName::named("InterVariable"),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let span_selected = vec!["SpanColor".to_owned()];
    let span_families = [(0..mixed.len(), span_stack.as_slice())];
    let styled_scope = build_platform_family_scope(
        mixed,
        &sans,
        &mono,
        false,
        &[],
        &span_families,
        [(s_start..s_end, EmojiScopeStack::Span { span_idx: 0, is_mono: false, selected: &span_selected })],
        None,
        &[],
        &[],
    );
    let want_span_text = "\"Georgia\", \"SpanColor\", serif, \"InterVariable\", system-ui, sans-serif";
    let want_span_emoji = "\"SpanColor\", emoji, \"Georgia\", serif, \"InterVariable\", system-ui, sans-serif";
    assert_eq!(styled_scope.resolve(&mixed[..s_start]), want_span_text);
    assert_eq!(styled_scope.resolve(&mixed[s_start..s_end]), want_span_emoji);
    assert_eq!(styled_scope.resolve(&mixed[s_end..]), want_span_text);

    // A monospace `SpanFamily` without an explicit generic still gets the monospace fallback tail.
    let bare_mono = [
        FontFamilyName::named("OpenMono"),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let bare_mono_sf = [(0..cross.len(), bare_mono.as_slice())];
    let bare_mono_scope = build_platform_family_scope(
        cross,
        &sans,
        &mono,
        false,
        &[],
        &bare_mono_sf,
        [(0..cross.len(), EmojiScopeStack::Span { span_idx: 0, is_mono: true, selected: &[] })],
        None,
        &[],
        &[],
    );
    assert_eq!(bare_mono_scope.resolve(cross), emoji_mono);

    // Adjacent sans + mono emoji (no space) resolve to separate emoji stacks on each half.
    let adj = "\u{2600}\u{FE0F}\u{274C}";
    let mid = sun.len();
    let adj_mono_span = [Span::new(mid, adj.len()).mono()];
    let adj_mono_scope = build_platform_family_scope(
        adj,
        &sans,
        &mono,
        false,
        &adj_mono_span,
        no_sf,
        [(0..mid, EmojiScopeStack::Base), (mid..adj.len(), EmojiScopeStack::Mono)],
        None,
        &[],
        &[],
    );
    assert_eq!(adj_mono_scope.resolve(&adj[..mid]), emoji_sans);
    assert_eq!(adj_mono_scope.resolve(&adj[mid..]), emoji_mono);

    // Adjacent sans + inline named span emoji (no space) preserve the named span's prefix & base.
    let adj_sf = [(mid..adj.len(), span_stack.as_slice())];
    let adj_span_scope = build_platform_family_scope(
        adj,
        &sans,
        &mono,
        false,
        &[],
        &adj_sf,
        [
            (0..mid, EmojiScopeStack::Base),
            (mid..adj.len(), EmojiScopeStack::Span { span_idx: 0, is_mono: false, selected: &span_selected }),
        ],
        None,
        &[],
        &[],
    );
    assert_eq!(adj_span_scope.resolve(&adj[..mid]), emoji_sans);
    assert_eq!(adj_span_scope.resolve(&adj[mid..]), want_span_emoji);
}

#[test]
fn platform_family_scope_splits_graphemes_only_when_resolved_css_changes() {
    let text = "a \u{2600}\u{FE0F}\u{274C}\u{274C} z";
    let sun_start = "a ".len();
    let cross1_start = sun_start + "\u{2600}\u{FE0F}".len();
    let cross2_start = cross1_start + "\u{274C}".len();
    let emoji_end = cross2_start + "\u{274C}".len();
    let emoji_run = &text[sun_start..emoji_end];
    let graphemes = [0u32, (cross1_start - sun_start) as u32, (cross2_start - sun_start) as u32];

    // No overrides -> None (fast path).
    let plain = PlatformFamilyScope::new(text, "base".to_owned(), Vec::new());
    assert_eq!(plain.split_grapheme_families(emoji_run, &graphemes), None);

    // Identical resolved CSS across an interior override -> None.
    let same_css = PlatformFamilyScope::new(
        text,
        "emoji-a".to_owned(),
        vec![(cross1_start..emoji_end, "emoji-a".to_owned())],
    );
    assert_eq!(same_css.split_grapheme_families(emoji_run, &graphemes), None);

    // Distinct resolved CSS splits and merges adjacent graphemes sharing the same stack.
    let split = PlatformFamilyScope::new(
        text,
        "base".to_owned(),
        vec![
            (sun_start..cross1_start, "emoji-sans".to_owned()),
            (cross1_start..emoji_end, "emoji-mono".to_owned()),
        ],
    );
    assert_eq!(
        split.split_grapheme_families(emoji_run, &graphemes),
        Some(vec![(0..1, "emoji-sans"), (1..3, "emoji-mono")]),
    );

    // Mid-grapheme override starting at U+FE0F keeps grapheme 0 on its start offset's CSS and
    // switches grapheme 1 to the override CSS.
    let mid_fe0f = sun_start + "\u{2600}".len();
    let mid_split = PlatformFamilyScope::new(
        text,
        "emoji-sans".to_owned(),
        vec![(mid_fe0f..emoji_end, "emoji-mono".to_owned())],
    );
    assert_eq!(
        mid_split.split_grapheme_families(emoji_run, &graphemes),
        Some(vec![(0..1, "emoji-sans"), (1..3, "emoji-mono")]),
    );

    // Single-grapheme runs and unrelated string allocations never split.
    assert_eq!(split.split_grapheme_families(&text[sun_start..cross1_start], &[0]), None);
    let external = emoji_run.to_owned();
    assert_eq!(split.split_grapheme_families(&external, &graphemes), None);
}

#[test]
fn logical_size_and_dpr_normalizes_scales_and_scope_preserves_dpr() {
    assert_eq!(normalize_dpr(2.0), 2.0);
    assert_eq!(normalize_dpr(1.25), 1.25);
    assert_eq!(normalize_dpr(0.75), 0.75);
    for bad in [0.0, -0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(normalize_dpr(bad), 1.0, "bad scale {bad:?}");
    }

    assert_eq!(logical_size_and_dpr(24.0, 2.0), (12.0, 2.0));
    assert_eq!(logical_size_and_dpr(28.0, 2.0), (14.0, 2.0));
    assert_eq!(logical_size_and_dpr(44.0, 2.0), (22.0, 2.0));
    assert_eq!(logical_size_and_dpr(18.0, 1.5), (12.0, 1.5));
    assert_eq!(logical_size_and_dpr(10.5, 0.75), (14.0, 0.75));
    assert_eq!(logical_size_and_dpr(14.0, f32::NAN), (14.0, 1.0));
    // Extreme scale that overflows or underflows `size / scale` falls back to 1.0.
    assert_eq!(logical_size_and_dpr(14.0, f32::MIN_POSITIVE), (14.0, 1.0));
    assert_eq!(logical_size_and_dpr(f32::MIN_POSITIVE, f32::MAX), (f32::MIN_POSITIVE, 1.0));

    let scope = PlatformFamilyScope::new("Tools", "system-ui, sans-serif".to_owned(), Vec::new());
    assert_eq!(scope.scale(), 1.0);
    assert_eq!(scope.with_scale(2.0).scale(), 2.0);
    let bad_scope = PlatformFamilyScope::new("Tools", "system-ui, sans-serif".to_owned(), Vec::new())
        .with_scale(0.0);
    assert_eq!(bad_scope.scale(), 1.0);
}
