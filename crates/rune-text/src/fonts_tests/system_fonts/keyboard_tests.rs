use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};

use crate::fonts::fallback::{self, Route};
use crate::{Span, SpanFamily, SpanStyle, TextInput, TextSystem};

use crate::fonts_tests::system_fonts::tests::make_test_font;

fn register_font(ts: &mut TextSystem, bytes: Vec<u8>) {
    crate::fonts::system_fonts::register_blob(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        crate::fonts::blob::FontBlob::from_vec(bytes),
    );
    ts.font_state.fallbacks.clear_color_family_cache();
}

fn layout_run_families(ts: &TextSystem, text: &str, layout: &crate::BrokenParagraph) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                let run = gr.run();
                let slice = text.get(run.text_range()).unwrap_or_default().to_owned();
                let fam = family_name_of_blob(run.font().blob.as_ref(), run.font().index);
                for g in gr.glyphs() {
                    assert_ne!(g.id, 0, "unexpected .notdef in {slice:?} ({fam})");
                }
                out.push((slice, fam));
            }
        }
    }
    let _ = ts;
    out
}

fn shaped_run_families(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> Vec<(String, String)> {
    let layout = ts.layout_rich(text, spans, style, 2.0, None);
    layout_run_families(ts, text, &layout)
}

fn family_name_of_blob(bytes: &[u8], index: u32) -> String {
    use rune_font::name_id;
    if let Ok(face) = rune_font::FontRef::from_index(bytes, index)
        && let Ok(names) = face.name()
    {
        for id in [name_id::TYPO_FAMILY, name_id::FAMILY] {
            if let Some(s) = names.localized_strings(id).english_or_first() {
                let name = s.to_string();
                if !name.trim().is_empty() {
                    return name;
                }
            }
        }
    }
    String::new()
}

#[test]
fn routes_keyboard_symbols_with_fe0e_attached_and_excludes_plain_arrows() {
    let text = "Press ⌘⇧K, ↩\u{FE0E}, ⏏\u{FE0E}, not ↩\u{FE0F} or ⏏\u{FE0F}, then ⎋ ⇥ A → B ←↑↓↖↘";
    let got = fallback::routes(text);
    for sym in ["⌘⇧", "↩\u{FE0E}", "⏏\u{FE0E}", "⎋", "⇥"] {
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
    for arrow in ['←', '→', '↑', '↓', '↖', '↘'] {
        let start = text.find(arrow).unwrap();
        let end = start + arrow.len_utf8();
        assert!(
            !got.iter().any(|(r, _)| r.start < end && start < r.end),
            "plain arrow {arrow:?} must not be routed: {got:?}",
        );
    }
}

#[test]
fn inline_code_routes_dedicated_key_glyphs_while_grids_mono_named_and_arrows_stay_put() {
    let mut mapped: Vec<char> = (' '..='~').collect();
    mapped.extend([
        '›', '⌘', '⇧', '⌥', '⌃', '⏎', '↩', '↵', '⌫', '⌦', '⎋', '⇥', '⇪', '←', '→', '↑', '↓', '↖', '↘',
    ]);
    let fake_mono = make_test_font("NarrowMono", &mapped, false);

    let mut ts = TextSystem::new_local(&[], ("Inter", "NarrowMono"));
    register_font(&mut ts, fake_mono);
    ts.apply_families("Inter", "NarrowMono");

    let text = "Open ⌘⇧K › Chrome → next and press ⏎ ⌫ ⎋ ⇥ ← → ↑ ↓";
    let code_end = "Open ⌘⇧K › Chrome → next".len();
    let code_span = [Span::new(5, code_end).mono()];
    let runs = shaped_run_families(&mut ts, text, &code_span, TextStyle::new(14.0, 400.0));
    assert!(
        runs.iter().any(|(s, fam)| s.contains("K › Chrome → next") && fam == "NarrowMono"),
        "mono span ASCII and plain arrow should stay in NarrowMono: {runs:?}",
    );
    for sym in ['⌘', '⇧', '⏎', '⌫', '⎋', '⇥'] {
        for (slice, fam) in runs.iter().filter(|(s, _)| s.contains(sym)) {
            assert_ne!(
                fam, "NarrowMono",
                "dedicated keyboard symbol {sym:?} in {slice:?} must yield to UI face: {runs:?}",
            );
        }
    }
    for arrow in ['←', '↑', '↓'] {
        let fam = &runs.iter().find(|(s, _)| s.contains(arrow)).unwrap().1;
        assert_eq!(fam, "Inter", "prose arrow {arrow:?} must stay in Inter: {runs:?}");
    }

    let mono_runs = shaped_run_families(&mut ts, "⌘⇧K ⌥⌘K ⌘⏎ ←→", &[], TextStyle::new(13.0, 400.0).mono());
    assert!(
        mono_runs.iter().all(|(_, fam)| fam == "NarrowMono"),
        "top-level Family::Mono must stay strictly in NarrowMono: {mono_runs:?}",
    );

    let grid_spans = [Span::new(0, "⌘⇧K ⏎".len()).mono()];
    let grid_input = TextInput::plain("⌘⇧K ⏎", &grid_spans, TextStyle::new(13.0, 400.0));
    let grid_laid = ts.layout_grid_spec(&grid_input, 2.0, None, crate::Alignment::Start);
    let grid_runs = layout_run_families(&ts, "⌘⇧K ⏎", &grid_laid);
    assert!(
        grid_runs.iter().all(|(_, fam)| fam == "NarrowMono"),
        "layout_grid_spec must never override fixed-pitch font: {grid_runs:?}",
    );

    let named_runs = shaped_run_families(
        &mut ts,
        "⌘⇧K",
        &[],
        TextStyle { family: Family::Named("NarrowMono"), ..TextStyle::new(14.0, 400.0) },
    );
    assert!(
        named_runs.iter().all(|(_, fam)| fam == "NarrowMono"),
        "Family::Named must not be overridden: {named_runs:?}",
    );

    let cmd_len = '⌘'.len_utf8();
    let span_styles = [SpanStyle::new(0, cmd_len).family(SpanFamily::Named("NarrowMono".into()))];
    let mut spec = TextInput::plain("⌘⇧K", &[], TextStyle::new(14.0, 400.0));
    spec.span_styles = &span_styles;
    let laid = ts.layout_input(&spec, 2.0, None, crate::Alignment::Start, crate::Keep::Owned);
    let split_runs = layout_run_families(&ts, "⌘⇧K", &laid);
    let cmd_fam = &split_runs.iter().find(|(s, _)| s.contains('⌘')).unwrap().1;
    let shift_fam = &split_runs.iter().find(|(s, _)| s.contains('⇧')).unwrap().1;
    assert_eq!(cmd_fam, "NarrowMono", "SpanFamily::Named must keep NarrowMono for ⌘: {split_runs:?}");
    assert_ne!(shift_fam, "NarrowMono", "unlabelled ⇧ beside SpanFamily::Named should still route: {split_runs:?}");
}

#[test]
fn monospace_only_symbol_fallback_does_not_loop_or_load_math() {
    let mono_sym = make_test_font("MonoSymFallback", &[' ', '⌤'], false);
    let mut ts = TextSystem::new_local(&[], ("Inter", "IBM Plex Mono"));
    register_font(&mut ts, mono_sym);
    ts.font_state.fallbacks.symbols = true;
    ts.font_state.symbol_families.push("MonoSymFallback");

    let style = TextStyle::new(14.0, 400.0);
    let _ = ts.layout_rich("Press ⌤ and ⇥", &[], style, 1.0, None);
    assert!(ts.font_state.fallbacks.asked.is_empty(), "covered monospace fallback must not query platform fallback: {:?}", ts.font_state.fallbacks.asked);
    assert!(ts.font_state.math.is_none(), "keyboard symbol covered by symbol/sans fallback must not load math");

    let cov_ids = ts.keyboard_coverage_ids(false);
    let mut cov = crate::fonts::system_fonts::coverage::FamilyCoverage::from_ids(cov_ids, crate::fonts::locale::Attributes::default());
    assert!(cov.covers(&ts.font_state.fonts, '⌤'), "keyboard_coverage_ids must include loaded monospace symbol fallback");
    assert!(cov.covers(&ts.font_state.fonts, '⇥'), "keyboard_coverage_ids must include Inter for ⇥");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_plain_arrows_and_non_sf_key_symbols_do_not_eagerly_load_symbol_families() {
    let mut ts = TextSystem::new_local(&[], ("Inter", "IBM Plex Mono"));
    assert!(!ts.font_state.fallbacks.symbols);
    let style = TextStyle::new(14.0, 400.0);
    let runs = shaped_run_families(&mut ts, "A → B ← C ↑ D ↓ E ↖ F ↘ ⇥ ↩ ↵", &[], style);
    assert!(
        !ts.font_state.fallbacks.symbols,
        "plain arrows and Inter-covered non-SF symbols must not eagerly load SYMBOL_FAMILIES on frame 0",
    );
    assert!(runs.iter().all(|(_, fam)| fam == "Inter"), "expected all glyphs in Inter: {runs:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_shapes_keyboard_symbols_with_sf_pro_across_prose_and_inline_code() {
    let mut mapped: Vec<char> = (' '..='~').collect();
    mapped.extend(['›', '⌘', '⇧', '⌥', '⌃', '⏎', '⌫', '⌦', '⎋', '⇥', '⇪', '←', '→', '↑', '↓']);
    let fake_mono = make_test_font("NarrowMono", &mapped, false);

    let mut ts = TextSystem::new_local(&[], ("Inter", "NarrowMono"));
    register_font(&mut ts, fake_mono);
    ts.apply_families("Inter", "NarrowMono");

    let style = TextStyle::new(14.0, 400.0);
    let sample = "⌘ ⇧ ⌥ ⌃ ⏎ ⌫ ⌦ ⎋ ⇪ ⇥ ← → ↑ ↓";
    let prose = shaped_run_families(&mut ts, sample, &[], style);
    let inline_mono = shaped_run_families(&mut ts, sample, &[Span::new(0, sample.len()).mono()], style);

    for sym in ['⌘', '⇧', '⌥', '⌃', '⏎', '⌫', '⌦', '⎋', '⇪'] {
        for (kind, runs) in [("prose", &prose), ("inline_mono", &inline_mono)] {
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
    for (kind, runs) in [("prose", &prose), ("inline_mono", &inline_mono)] {
        let tab_fam = &runs.iter().find(|(s, _)| s.contains('⇥')).unwrap().1;
        assert_eq!(tab_fam, "Inter", "{kind} '⇥' should fall through SF Pro to Inter, not Apple Symbols");
    }
    for arrow in ['←', '→', '↑', '↓'] {
        assert_eq!(prose.iter().find(|(s, _)| s.contains(arrow)).unwrap().1, "Inter");
        assert_eq!(inline_mono.iter().find(|(s, _)| s.contains(arrow)).unwrap().1, "NarrowMono");
    }
    assert!(ts.font_state.fallbacks.asked.is_empty(), "covered keyboard symbols must not ask per-char CoreText fallback: {:?}", ts.font_state.fallbacks.asked);
    assert!(ts.font_state.emoji.is_none(), "keyboard symbols must not load Apple Color Emoji");
    assert!(ts.font_state.math.is_none(), "keyboard symbols must not load STIX Two Math");
}