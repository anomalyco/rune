use parley::PositionedLayoutItem;
use rune_core::tok::{Family, TextStyle};

use crate::fonts::fallback::{self, Route};
use crate::{Span, SpanFamily, SpanStyle, TextInput, TextSystem};

use super::tests::make_test_font;

fn register_font(ts: &mut TextSystem, bytes: Vec<u8>) {
    crate::fonts::system_fonts::register_blob(
        &mut ts.font_cx.collection,
        &mut ts.family_aliases,
        parley::fontique::Blob::new(std::sync::Arc::new(bytes)),
    );
    ts.fallbacks.clear_color_family_cache();
}

fn shaped_run_families(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> Vec<(String, String)> {
    let layout = ts.layout_rich(text, spans, style, 2.0, None);
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(gr) = item {
                let run = gr.run();
                let slice = text.get(run.text_range()).unwrap_or_default().to_owned();
                let fam = family_name_of_blob(ts, run.font().data.as_ref(), run.font().index);
                for g in gr.glyphs() {
                    assert_ne!(g.id, 0, "unexpected .notdef in {slice:?} ({fam})");
                }
                out.push((slice, fam));
            }
        }
    }
    out
}

fn family_name_of_blob(ts: &mut TextSystem, bytes: &[u8], index: u32) -> String {
    use skrifa::MetadataProvider;
    use skrifa::string::StringId;
    if let Ok(face) = skrifa::FontRef::from_index(bytes, index) {
        for id in [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME] {
            if let Some(s) = face.localized_strings(id).english_or_first() {
                let name = s.to_string();
                if !name.trim().is_empty() {
                    return name;
                }
            }
        }
    }
    let _ = ts;
    String::new()
}

#[test]
fn routes_keyboard_symbols_while_keeping_fe0f_emoji_on_emoji_route() {
    let text = "Press ⌘⇧K or ↩, not ↩\u{FE0F} or ⏏\u{FE0F}, then Esc ⎋ ⇥ ←→↑↓";
    let got = fallback::routes(text);
    for sym in ["⌘⇧", "↩", "⎋", "⇥", "←→↑↓"] {
        let start = text.find(sym).unwrap();
        let end = start + sym.len();
        assert!(
            got.contains(&(start..end, Route::Keyboard)),
            "expected {sym:?} ({start}..{end}) on Route::Keyboard, got {got:?}",
        );
    }
    for emo in ["↩\u{FE0F}", "⏏\u{FE0F}"] {
        let start = text.find(emo).unwrap();
        let end = start + emo.len();
        assert!(
            got.contains(&(start..end, Route::Emoji)),
            "expected {emo:?} ({start}..{end}) on Route::Emoji, got {got:?}",
        );
    }
}

#[test]
fn fixed_pitch_code_font_with_keyboard_symbols_yields_to_proportional_ui_face() {
    // Synthetic fixed-pitch font (cloned from IBM Plex Mono, `post.isFixedPitch = 1`) that maps
    // every keyboard symbol plus ASCII so without `Route::Keyboard` it would steal `⌘⇧K › Chrome`.
    let mut mapped: Vec<char> = (' '..='~').collect();
    mapped.extend([
        '›', '⌘', '⇧', '⌥', '⌃', '⏎', '↩', '↵', '⌫', '⌦', '⎋', '⇥', '⇪', '←', '→', '↑', '↓',
    ]);
    let fake_mono = make_test_font("NarrowMono", &mapped, false);

    let mut ts = TextSystem::new_local(&[], ("Inter", "NarrowMono"));
    register_font(&mut ts, fake_mono);
    ts.apply_families("Inter", "NarrowMono");

    let text = "Open ⌘⇧K › Composer chrome and press ⏎ ⌫ ⎋ ⇥ ← → ↑ ↓";
    let code_end = "Open ⌘⇧K › Composer chrome".len();
    let code_span = [Span::new(5, code_end).mono()];
    let runs = shaped_run_families(&mut ts, text, &code_span, TextStyle::new(14.0, 400.0));

    // ASCII letters inside the mono span still use `NarrowMono`, while keyboard glyphs never do.
    assert!(
        runs.iter().any(|(s, fam)| s.contains("K › Composer chrome") && fam == "NarrowMono"),
        "mono span ASCII should stay in NarrowMono: {runs:?}",
    );
    for sym in ['⌘', '⇧', '⏎', '⌫', '⎋', '⇥', '←', '→', '↑', '↓'] {
        for (slice, fam) in runs.iter().filter(|(s, _)| s.contains(sym)) {
            assert_ne!(
                fam, "NarrowMono",
                "keyboard symbol {sym:?} in {slice:?} must not shape with fixed-pitch NarrowMono: {runs:?}",
            );
        }
    }

    // Even a top-level `Family::Mono` style or an explicit `SpanStyle::family(Named("NarrowMono"))`
    // routes keyboard symbols away from the fixed-pitch font.
    let mono_runs = shaped_run_families(
        &mut ts,
        "⌘⇧K ⌥⌘K ⌘⏎",
        &[],
        TextStyle::new(13.0, 400.0).mono(),
    );
    assert!(
        mono_runs.iter().any(|(s, fam)| s.contains('K') && fam == "NarrowMono"),
        "top-level mono ASCII should stay in NarrowMono: {mono_runs:?}",
    );
    for sym in ['⌘', '⇧', '⌥', '⏎'] {
        for (slice, fam) in mono_runs.iter().filter(|(s, _)| s.contains(sym)) {
            assert_ne!(
                fam, "NarrowMono",
                "top-level mono keyboard symbol {sym:?} in {slice:?} must bypass NarrowMono: {mono_runs:?}",
            );
        }
    }

    let span_styles = [SpanStyle::new(0, "⌘⇧K".len()).family(SpanFamily::Named("NarrowMono".into()))];
    let mut spec = TextInput::plain("⌘⇧K", &[], TextStyle { family: Family::Sans, ..TextStyle::new(14.0, 400.0) });
    spec.span_styles = &span_styles;
    let laid = ts.layout_input(&spec, 2.0, None, parley::Alignment::Start, crate::Keep::Owned);
    for line in laid.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(gr) = item {
                let slice = &"⌘⇧K"[gr.run().text_range()];
                let fam = family_name_of_blob(&mut ts, gr.run().font().data.as_ref(), gr.run().font().index);
                if slice.contains('⌘') || slice.contains('⇧') {
                    assert_ne!(fam, "NarrowMono", "SpanFamily::Named mono must not steal {slice:?}");
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_shapes_keyboard_symbols_with_sf_pro_across_prose_and_code_without_apple_symbols_shift() {
    let mut mapped: Vec<char> = (' '..='~').collect();
    mapped.extend(['›', '⌘', '⇧', '⌥', '⌃', '⏎', '⌫', '⌦', '⎋', '⇥', '⇪', '←', '→', '↑', '↓']);
    let fake_mono = make_test_font("NarrowMono", &mapped, false);

    let mut ts = TextSystem::new_local(&[], ("Inter", "NarrowMono"));
    register_font(&mut ts, fake_mono);
    ts.apply_families("Inter", "NarrowMono");

    let style = TextStyle::new(14.0, 400.0);
    let prose = shaped_run_families(&mut ts, "⌘ ⇧ ⌥ ⌃ ⏎ ⌫ ⌦ ⎋ ⇪ ← → ↑ ↓ ⇥", &[], style);
    let mono = shaped_run_families(
        &mut ts,
        "⌘ ⇧ ⌥ ⌃ ⏎ ⌫ ⌦ ⎋ ⇪ ← → ↑ ↓ ⇥",
        &[Span::new(0, "⌘ ⇧ ⌥ ⌃ ⏎ ⌫ ⌦ ⎋ ⇪ ← → ↑ ↓ ⇥".len()).mono()],
        style,
    );

    for sym in ['⌘', '⇧', '⌥', '⌃', '⏎', '⌫', '⌦', '⎋', '⇪', '←', '→', '↑', '↓'] {
        for (kind, runs) in [("prose", &prose), ("mono", &mono)] {
            let fam = &runs
                .iter()
                .find(|(s, _)| s.contains(sym))
                .unwrap_or_else(|| panic!("missing {sym:?} in {kind}: {runs:?}"))
                .1;
            assert!(
                fam.contains("SF") || fam == "System Font",
                "{kind} {sym:?} expected SF Pro (.SF NS / System Font), got {fam:?} in {runs:?}",
            );
        }
    }
    // `.SF NS` lacks `⇥`; proportional `Inter` must take `⇥` ahead of `Apple Symbols`.
    for (kind, runs) in [("prose", &prose), ("mono", &mono)] {
        let tab_fam = &runs.iter().find(|(s, _)| s.contains('⇥')).unwrap().1;
        assert_eq!(tab_fam, "Inter", "{kind} '⇥' should fall through SF Pro to Inter, not Apple Symbols");
    }
    assert!(ts.fallbacks.asked.is_empty(), "covered keyboard symbols must not ask per-char CoreText fallback: {:?}", ts.fallbacks.asked);
    assert!(ts.emoji.is_none(), "keyboard symbols must not load Apple Color Emoji");
    assert!(ts.math.is_none(), "keyboard symbols must not load STIX Two Math");
}