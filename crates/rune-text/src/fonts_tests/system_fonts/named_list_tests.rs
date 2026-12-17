//! Tests for unquoted CSS `ui-monospace` expansion in `Family::Named` / `SpanFamily::Named`
//! lists (`named_list`), matching `family_list`.

use std::ops::Range;

use crate::fonts::css::FontFamilyName;
use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};
use rune_font::{FontRef, name_id};

use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};
use crate::*;

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

fn format_names(items: Vec<FontFamilyName<'_>>) -> Vec<String> {
    items
        .into_iter()
        .map(|f| match f {
            FontFamilyName::Named(n) => n.into_owned(),
            FontFamilyName::Generic(g) => format!("{g:?}"),
        })
        .collect()
}

fn font_name_of(font: &crate::engine::ShapedFace) -> String {
    FontRef::from_index(font.blob.as_ref(), font.index)
        .ok()
        .and_then(|f| f.name().ok())
        .and_then(|names| {
            names
                .localized_strings(name_id::TYPO_FAMILY)
                .english_or_first()
                .or_else(|| names.localized_strings(name_id::FAMILY).english_or_first())
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

fn families_covering(layout: &crate::BrokenParagraph, range: Range<usize>) -> Vec<String> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.start < range.end && r.end > range.start {
                let name = font_name_of(gr.run().font());
                if out.last().is_none_or(|prev| prev != &name) {
                    out.push(name);
                }
            }
        }
    }
    out
}

#[test]
fn named_list_expands_unquoted_ui_monospace_and_preserves_quotes_and_literals() {
    let plex = vec!["IBM Plex Mono".to_owned()];
    let multi = vec!["SF Mono".to_owned(), "Menlo".to_owned()];

    assert_eq!(format_names(named_list("MissingFont, ui-monospace", &plex)), ["MissingFont", "IBM Plex Mono"]);
    assert_eq!(format_names(named_list("MissingFont, ui-monospace", &multi)), ["MissingFont", "SF Mono", "Menlo"]);
    assert_eq!(format_names(named_list("ui-monospace, Inter", &plex)), ["IBM Plex Mono", "Inter"]);
    assert_eq!(format_names(named_list("Inter, ui-monospace", &plex)), ["Inter", "IBM Plex Mono"]);
    assert_eq!(format_names(named_list("UI-MONOSPACE, Inter", &plex)), ["IBM Plex Mono", "Inter"]);

    // Quoted `"ui-monospace"` and `'ui-monospace'` remain literal family names.
    assert_eq!(format_names(named_list(r#""ui-monospace", Inter"#, &plex)), ["ui-monospace", "Inter"]);
    assert_eq!(format_names(named_list("'ui-monospace', Inter", &plex)), ["ui-monospace", "Inter"]);

    // Empty system_mono drops `ui-monospace` so callers fall through to `sans`, while other generics stay.
    assert_eq!(format_names(named_list("MissingFont, ui-monospace", &[])), ["MissingFont"]);
    assert_eq!(format_names(named_list("MissingFont, monospace", &[])), ["MissingFont", "Monospace"]);

    // Single names without a comma remain literal family names.
    assert_eq!(format_names(named_list("ui-monospace", &plex)), ["ui-monospace"]);
    assert_eq!(format_names(named_list(".SF NS", &plex)), [".SF NS"]);

    assert!(named_list_uses_system_mono("MissingFont, ui-monospace"));
    assert!(named_list_uses_system_mono("ui-monospace, Inter"));
    assert!(named_list_uses_system_mono("Inter, UI-MONOSPACE"));
    assert!(!named_list_uses_system_mono(r#""ui-monospace", Inter"#));
    assert!(!named_list_uses_system_mono("'ui-monospace', Inter"));
    assert!(!named_list_uses_system_mono("MissingFont, monospace"));
    assert!(!named_list_uses_system_mono("ui-monospace"));
    assert!(!named_list_uses_system_mono("Inter"));
}

#[test]
fn needs_system_mono_checks_named_lists() {
    let ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    assert!(ts.needs_system_mono(Family::Named("MissingFont, ui-monospace"), false));
    assert!(ts.needs_system_mono(Family::Named("Inter, ui-monospace"), false));
    assert!(!ts.needs_system_mono(Family::Named(r#""ui-monospace", Inter"#), false));
    assert!(!ts.needs_system_mono(Family::Named("MissingFont, monospace"), false));
    assert!(!ts.needs_system_mono(Family::Named("ui-monospace"), false));
    assert!(!ts.needs_system_mono(Family::Named("Inter"), false));

    let sans_ui_mono = TextSystem::new_local(&[INTER], ("ui-monospace, Inter", "Inter"));
    assert!(sans_ui_mono.needs_system_mono(Family::Named("Inter"), false));
}

#[test]
fn named_list_ui_monospace_shapes_resolves_and_matches_system_mono_extents() {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "Inter"));
    ts.font_state.system_mono = Some(vec!["IBM Plex Mono".to_owned()]);
    let style = TextStyle::new(14.0, 400.0);

    let missing_then_mono = Family::Named("MissingFont, ui-monospace");
    let layout = ts.layout_rich("code", &[], style.family(missing_then_mono), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(layout)).as_deref(), Some("IBM Plex Mono"));
    assert_eq!(ts.resolved_family(missing_then_mono).as_deref(), Some("IBM Plex Mono"));
    let sys_ext = ts.primary_extents(Family::SystemMono, 400.0, false);
    assert!(sys_ext.is_some());
    assert_eq!(ts.primary_extents(missing_then_mono, 400.0, false), sys_ext);

    // Inline SpanStyle override with `MissingFont, ui-monospace`.
    let span_layout = ts.layout_rich_styled(
        "hi code",
        &[],
        &[SpanStyle::new(3, 7).family("MissingFont, ui-monospace")],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&span_layout, 0..3), ["Inter"]);
    assert_eq!(families_covering(&span_layout, 3..7), ["IBM Plex Mono"]);

    // `ui-monospace, Inter` resolves to `IBM Plex Mono`.
    let mono_first = Family::Named("ui-monospace, Inter");
    assert_eq!(ts.resolved_family(mono_first).as_deref(), Some("IBM Plex Mono"));
    let mono_first_layout = ts.layout_rich("code", &[], style.family(mono_first), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(mono_first_layout)).as_deref(), Some("IBM Plex Mono"));

    // `Inter, ui-monospace` preserves CSS order and resolves to `Inter`.
    let inter_first = Family::Named("Inter, ui-monospace");
    assert_eq!(ts.resolved_family(inter_first).as_deref(), Some("Inter"));
    let inter_first_layout = ts.layout_rich("code", &[], style.family(inter_first), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(inter_first_layout)).as_deref(), Some("Inter"));

    // Quoted `"ui-monospace"` stays literal and falls through to `Inter` when absent.
    let quoted = Family::Named(r#""ui-monospace", Inter"#);
    assert_eq!(ts.resolved_family(quoted).as_deref(), Some("Inter"));
    let quoted_layout = ts.layout_rich("code", &[], style.family(quoted), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(quoted_layout)).as_deref(), Some("Inter"));

    // When a literal font named `ui-monospace` is registered, quoted selects it while unquoted still expands.
    register_test_font(&mut ts, make_test_font("ui-monospace", &[' ', 'c', 'd', 'e', 'o'], false));
    ts.drop_shaped();
    assert_eq!(ts.resolved_family(quoted).as_deref(), Some("ui-monospace"));
    assert_eq!(ts.resolved_family(Family::Named("ui-monospace")).as_deref(), Some("ui-monospace"));
    assert_eq!(ts.resolved_family(mono_first).as_deref(), Some("IBM Plex Mono"));
    let literal_layout = ts.layout_rich("code", &[], style.family(quoted), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(literal_layout)).as_deref(), Some("ui-monospace"));

    // Empty `system_mono` falls back to `sans` (`Inter`).
    let mut empty_ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "Inter"));
    empty_ts.font_state.system_mono = Some(Vec::new());
    assert_eq!(empty_ts.resolved_family(missing_then_mono).as_deref(), Some("Inter"));
    assert_eq!(
        empty_ts.primary_extents(missing_then_mono, 400.0, false),
        empty_ts.primary_extents(Family::Sans, 400.0, false),
    );
    let empty_layout = empty_ts.layout_rich("code", &[], style.family(missing_then_mono), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(empty_layout)).as_deref(), Some("Inter"));
    let empty_span = empty_ts.layout_rich_styled(
        "hi code",
        &[],
        &[SpanStyle::new(3, 7).family("MissingFont, ui-monospace")],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&empty_span, 3..7), ["Inter"]);
}

#[test]
fn named_list_ui_monospace_updates_coverage_and_color_selection() {
    const PUA: char = '\u{E123}';
    let mut ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    let inter_id = ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "Inter").expect("Inter id");
    let mono_id = register_test_font(&mut ts, make_test_font("MockSysMono", &[' ', 'a', PUA], false));
    let color_id = register_test_font(&mut ts, make_test_font("MockColorMono", &['\u{1F680}'], true));
    ts.font_state.system_mono = Some(vec!["MockSysMono".to_owned(), "MockColorMono".to_owned()]);

    let active = ts.active_family_ids(Family::Named("MissingFont, ui-monospace"), false);
    assert_eq!(active[..3], [mono_id, color_id, inter_id]);

    let ordered = ts.active_family_ids(Family::Named("Inter, ui-monospace"), false);
    assert_eq!(ordered[..3], [inter_id, mono_id, color_id]);

    let quoted = ts.active_family_ids(Family::Named(r#""ui-monospace", Inter"#), false);
    assert_eq!(quoted.first().copied(), Some(inter_id));
    assert!(!quoted.contains(&mono_id));

    let span_ids = ts.font_state.span_family_ids((&ts.sans, &ts.mono), &SpanFamily::Named("MissingFont, ui-monospace".to_owned()));
    assert_eq!(span_ids[..3], [mono_id, color_id, inter_id]);

    assert_eq!(
        ts.selected_color_family_names(Family::Named("MissingFont, ui-monospace"), false),
        ["MockColorMono"],
    );

    // Shaping a non-ASCII glyph covered by `MockSysMono` does not mark it missing in `fallbacks.asked`.
    let text = PUA.to_string();
    let style = TextStyle::new(14.0, 400.0);
    let base_layout = ts.layout_rich(&text, &[], style.family(Family::Named("MissingFont, ui-monospace")), 1.0, None);
    assert_eq!(resolved_family_of(&crate::TextLayout::Single(base_layout)).as_deref(), Some("MockSysMono"));
    assert!(!ts.font_state.fallbacks.asked.contains(&PUA), "base Family::Named ui-monospace glyph must be covered: {:?}", ts.font_state.fallbacks.asked);

    let span_layout = ts.layout_rich_styled(
        &text,
        &[],
        &[SpanStyle::new(0, text.len()).family("MissingFont, ui-monospace")],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&span_layout, 0..text.len()), ["MockSysMono"]);
    assert!(!ts.font_state.fallbacks.asked.contains(&PUA), "SpanFamily::Named ui-monospace glyph must be covered: {:?}", ts.font_state.fallbacks.asked);
}

#[test]
fn cold_lookup_order_matches_system_mono_and_keeps_quoted_lazy() {
    let style = TextStyle::new(14.0, 400.0);
    let named = Family::Named("MissingFont, ui-monospace");

    // Quoted `"ui-monospace"` must not trigger lazy `system_mono` loading.
    let mut quoted_ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    assert!(quoted_ts.font_state.system_mono.is_none());
    let _ = quoted_ts.layout_rich("code", &[], style.family(Family::Named(r#""ui-monospace", Inter"#)), 1.0, None);
    assert!(quoted_ts.font_state.system_mono.is_none(), "quoted ui-monospace must stay literal and lazy");

    // Cold `Family::Named` before `Family::SystemMono`.
    let mut named_first = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    assert!(named_first.font_state.system_mono.is_none());
    let nf_layout = named_first.layout_rich("code", &[], style.family(named), 1.0, None);
    assert!(named_first.font_state.system_mono.is_some(), "unquoted ui-monospace in Family::Named must load system_mono lazily");
    let nf_shaped = resolved_family_of(&crate::TextLayout::Single(nf_layout));
    let nf_resolved = named_first.resolved_family(named);
    let nf_extents = named_first.primary_extents(named, 400.0, false);

    // Cold `Family::SystemMono` before `Family::Named`.
    let mut sys_first = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    let sf_sys_layout = sys_first.layout_rich("code", &[], style.family(Family::SystemMono), 1.0, None);
    let sf_named_layout = sys_first.layout_rich("code", &[], style.family(named), 1.0, None);
    let sf_shaped = resolved_family_of(&crate::TextLayout::Single(sf_sys_layout));
    let sf_named_shaped = resolved_family_of(&crate::TextLayout::Single(sf_named_layout));
    let sf_resolved = sys_first.resolved_family(Family::SystemMono);
    let sf_named_resolved = sys_first.resolved_family(named);
    let sf_extents = sys_first.primary_extents(Family::SystemMono, 400.0, false);

    assert_eq!(nf_shaped, sf_shaped);
    assert_eq!(sf_named_shaped, sf_shaped);
    assert_eq!(nf_resolved, sf_resolved);
    assert_eq!(sf_named_resolved, sf_resolved);
    assert_eq!(nf_extents, sf_extents);

    // Cold inline `SpanStyle` with `ui-monospace`.
    let mut span_ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    assert!(span_ts.font_state.system_mono.is_none());
    let span_layout = span_ts.layout_rich_styled(
        "hi code",
        &[],
        &[SpanStyle::new(3, 7).family("MissingFont, ui-monospace")],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert!(span_ts.font_state.system_mono.is_some(), "unquoted ui-monospace in SpanStyle must load system_mono lazily");
    let sys_span_layout = span_ts.layout_rich_styled(
        "hi code",
        &[],
        &[SpanStyle::new(3, 7).family(SpanFamily::SystemMono)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&span_layout, 3..7), families_covering(&sys_span_layout, 3..7));

    // Cold `primary_extents` call loads `system_mono` lazily.
    let mut ext_ts = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    assert!(ext_ts.font_state.system_mono.is_none());
    let cold_ext = ext_ts.primary_extents(named, 400.0, false);
    assert!(ext_ts.font_state.system_mono.is_some(), "primary_extents must load system_mono lazily for ui-monospace");
    assert_eq!(cold_ext, sf_extents);
}
