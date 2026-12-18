//! Tests for per-span font families (`SpanFamily` / `SpanStyle`), per-span & element OpenType
//! features, and per-script fallback fonts (`TextSystem::set_script_fallback`, `set_script_fonts`).

use std::ops::Range;

use crate::{Alignment, PositionedItem};
use rune_core::tok::{Family, TextStyle};
use rune_font::{FontRef, name_id};

use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};
use crate::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/web/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &crate::engine::ShapedFace) -> String {
    FontRef::from_index(font.blob.as_ref(), font.index)
        .ok()
        .and_then(|f| f.name().ok())
        .and_then(|name| {
            name.localized_strings(name_id::TYPO_FAMILY)
                .english_or_first()
                .or_else(|| name.localized_strings(name_id::FAMILY).english_or_first())
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

/// Returns `(text_range, family_name, glyph_ids)` for every shaped glyph run in `layout`.
fn shaped_runs(layout: &crate::BrokenParagraph) -> Vec<(Range<usize>, String, Vec<u32>)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let name = font_name_of(run.font());
            let gids: Vec<u32> = gr.glyphs().map(|g| g.id).collect();
            out.push((run.text_range(), name, gids));
        }
    }
    out
}

fn glyph_ids_in(layout: &crate::BrokenParagraph, range: Range<usize>) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            if r.start < range.end && range.start < r.end {
                for cluster in run.visual_clusters() {
                    let cr = cluster.text_range();
                    if cr.start >= range.start && cr.end <= range.end {
                        ids.extend(cluster.glyphs().map(|g| g.id));
                    }
                }
            }
        }
    }
    ids
}

fn families_covering(layout: &crate::BrokenParagraph, range: Range<usize>) -> Vec<String> {
    let mut out = Vec::new();
    for (r, fam, _) in shaped_runs(layout) {
        if r.start < range.end && range.start < r.end && !out.contains(&fam) {
            out.push(fam);
        }
    }
    out
}

fn advance_in(layout: &crate::BrokenParagraph, range: Range<usize>) -> f32 {
    let mut adv = 0.0f32;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            for cluster in gr.run().visual_clusters() {
                let cr = cluster.text_range();
                if cr.start >= range.start && cr.end <= range.end {
                    adv += cluster.advance();
                }
            }
        }
    }
    adv
}

/// A `SpanStyle::family` changes the shaped font family on that byte range only, leaving
/// surrounding text on the element's primary font.
#[test]
fn span_family_changes_shaped_font_only_on_span() {
    let mut ts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(14.0, 400.0);
    let text = "Hello World Again";
    let world = 6..11;

    let layout = ts.layout_rich_styled(
        text,
        &[],
        &[SpanStyle::new(world.start, world.end).family(Family::Named("IBM Plex Mono"))],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );

    assert_eq!(families_covering(&layout, 0..6), vec!["Inter"]);
    assert_eq!(families_covering(&layout, world.clone()), vec!["IBM Plex Mono"]);
    assert_eq!(families_covering(&layout, 11..text.len()), vec!["Inter"]);

    // SpanFamily::Sans inside a Family::Mono element switches only that span back to Inter.
    let mono_layout = ts.layout_rich_styled(
        text,
        &[],
        &[SpanStyle::new(world.start, world.end).family(SpanFamily::Sans)],
        style.mono(),
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&mono_layout, 0..6), vec!["IBM Plex Mono"]);
    assert_eq!(families_covering(&mono_layout, world), vec!["Inter"]);
    assert_eq!(families_covering(&mono_layout, 11..text.len()), vec!["IBM Plex Mono"]);
}

/// Overlapping `SpanStyle`s flatten so later families win on the overlap while earlier families
/// remain intact on the non-overlapping wings.
#[test]
fn overlapping_span_families_flatten_with_later_winning() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let alpha = make_test_font("Alpha Face", &['A', 'B', 'C', 'D', 'E', 'F'], false);
    let beta = make_test_font("Beta Face", &['A', 'B', 'C', 'D', 'E', 'F'], false);
    register_test_font(&mut ts, alpha);
    register_test_font(&mut ts, beta);

    let text = "ABCDEF";
    let styles = [
        SpanStyle::new(1, 5).family("Alpha Face"),
        SpanStyle::new(3, 5).family("Beta Face"),
    ];
    let layout = ts.layout_rich_styled(text, &[], &styles, TextStyle::new(14.0, 400.0), 1.0, None, RichLayoutOptions::default());
    assert_eq!(families_covering(&layout, 0..1), vec!["Inter"]);
    assert_eq!(families_covering(&layout, 1..3), vec!["Alpha Face"]);
    assert_eq!(families_covering(&layout, 3..5), vec!["Beta Face"]);
    assert_eq!(families_covering(&layout, 5..6), vec!["Inter"]);
}

/// Per-span OpenType features (`zero`, `tnum`, CSS list, and element-level layering) change
/// HarfBuzz glyph IDs and advances only on the spanned range.
#[test]
fn span_opentype_features_apply_per_span_and_layer_on_element_features() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let base = TextStyle::new(16.0, 400.0);

    // 1. Slashed zero (`zero`) on second digit only.
    let zero_text = "0 0";
    let zero_layout = ts.layout_rich_styled(
        zero_text,
        &[],
        &[SpanStyle::new(2, 3).feature(*b"zero", 1)],
        base,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let plain_zero = glyph_ids_in(&zero_layout, 0..1);
    let slashed_zero = glyph_ids_in(&zero_layout, 2..3);
    assert_eq!(plain_zero.len(), 1);
    assert_eq!(slashed_zero.len(), 1);
    assert_ne!(plain_zero, slashed_zero, "`zero` feature must change glyph ID on the span only");

    // Compare against full-element `TextStyle::features("'zero' 1")`.
    let elem_zero = ts.layout_rich("0", &[], base.features("'zero' 1"), 1.0, None);
    assert_eq!(slashed_zero, glyph_ids_in(&elem_zero, 0..1));

    // 2. Tabular numerals (`tnum`) widen `1111` only on the spanned range.
    let tnum_text = "1111 1111";
    let tnum_layout = ts.layout_rich_styled(
        tnum_text,
        &[],
        &[SpanStyle::new(5, 9).feature(*b"tnum", 1)],
        base,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let prop_adv = advance_in(&tnum_layout, 0..4);
    let tab_adv = advance_in(&tnum_layout, 5..9);
    assert!(tab_adv > prop_adv + 1.0, "`tnum` span must widen '1111': prop={prop_adv}, tab={tab_adv}");

    // 3. Span features ADD on top of element `TextStyle::features` and can override a tag off.
    let layered = ts.layout_rich_styled(
        "0111 0111",
        &[],
        &[
            SpanStyle::new(0, 4).features_css("'zero' 1"),
            SpanStyle::new(5, 9).feature(*b"tnum", 0),
        ],
        base.features("'tnum' 1"),
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let both_elem = ts.layout_rich("0111", &[], base.features("'tnum' 1, 'zero' 1"), 1.0, None);
    let neither_elem = ts.layout_rich("0111", &[], base, 1.0, None);
    assert_eq!(
        glyph_ids_in(&layered, 0..4),
        glyph_ids_in(&both_elem, 0..4),
        "span `zero` must compose with element `tnum`",
    );
    assert_eq!(
        glyph_ids_in(&layered, 5..9),
        glyph_ids_in(&neither_elem, 0..4),
        "span `tnum=0` must override element `tnum=1`",
    );

    // 4. Overlapping SpanStyles merge features cleanly.
    let overlap = ts.layout_rich_styled(
        "0111 0111",
        &[],
        &[
            SpanStyle::new(0, 9).feature(*b"tnum", 1),
            SpanStyle::new(0, 4).feature(*b"zero", 1),
        ],
        base,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(glyph_ids_in(&overlap, 0..4), glyph_ids_in(&both_elem, 0..4));
    let tnum_only_elem = ts.layout_rich("0111", &[], base.features("'tnum' 1"), 1.0, None);
    assert_eq!(glyph_ids_in(&overlap, 5..9), glyph_ids_in(&tnum_only_elem, 0..4));
}

/// Element-level dynamic `element_features` layer on top of `TextStyle::features` and invalidate
/// the layout cache key.
#[test]
fn element_features_and_span_styles_mix_into_shape_key() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let base = TextStyle::new(16.0, 400.0);
    let plain_l = ts.layout_rich("0", &[], base, 1.0, None);
    let feat = [(*b"zero", 1u16)];
    let input = TextInput { element_features: &feat, ..TextInput::plain("0", &[], base) };
    let feat_l = ts.layout_for_spec(&input, 1.0, None, Alignment::Start);
    assert_ne!(glyph_ids_in(&plain_l, 0..1), glyph_ids_in(&feat_l, 0..1));

    // Empty span_styles / element_features leave shape_key bit-identical.
    let k0 = shape_key("0", &[], base, 1.0, false, &[]);
    assert_eq!(mix_span_styles(k0, &[]), k0);
    assert_eq!(mix_element_features(k0, &[]), k0);
    assert_ne!(mix_element_features(k0, &feat), k0);
    assert_ne!(mix_span_styles(k0, &[SpanStyle::new(0, 1).feature(*b"zero", 1)]), k0);
}

/// Per-script fallback fonts route Hebrew (with combining niqqud), Arabic (with harakat and
/// Arabic comma), CJK (Han + Hiragana), Devanagari, Syriac, Ethiopic, and Math (`Zmth`) to
/// their registered families while keeping Latin on the primary font.
#[test]
fn script_fallbacks_route_each_script_and_keep_latin_primary() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let hebr_chars: Vec<char> = "שָׁלוֹם".chars().collect();
    let arab_chars: Vec<char> = "سَلَامٌ،".chars().collect();
    let cjk_chars: Vec<char> = "你好こんにちは".chars().collect();
    let deva_chars: Vec<char> = "नमस्ते".chars().collect();
    let syrc_chars: Vec<char> = "ܫܠܡܐ".chars().collect();
    let ethi_chars: Vec<char> = "ሰላም".chars().collect();
    let math_chars: Vec<char> = "ℝ𝑥".chars().collect();

    register_test_font(&mut ts, make_test_font("App Hebrew", &hebr_chars, false));
    register_test_font(&mut ts, make_test_font("App Arabic", &arab_chars, false));
    register_test_font(&mut ts, make_test_font("App CJK", &cjk_chars, false));
    register_test_font(&mut ts, make_test_font("App Devanagari", &deva_chars, false));
    register_test_font(&mut ts, make_test_font("App Syriac", &syrc_chars, false));
    register_test_font(&mut ts, make_test_font("App Ethiopic", &ethi_chars, false));
    register_test_font(&mut ts, make_test_font("App Math", &math_chars, false));

    assert!(ts.set_script_fallback(*b"hebr", "App Hebrew"));
    assert!(!ts.set_script_fallback(*b"Hebr", "App Hebrew"), "repeating same fallback must be a no-op");
    assert!(ts.set_script_fallback(crate::Script::from_bytes(*b"Arab"), "App Arabic"));
    assert!(ts.set_script_fallback(*b"Hani", "App CJK"));
    assert!(ts.set_script_fallback(*b"Hira", "App CJK"));
    assert!(ts.set_script_fallback(*b"Deva", "App Devanagari"));
    assert!(ts.set_script_fallback(*b"Syrc", "App Syriac"));
    assert!(ts.set_script_fallback(*b"Ethi", "App Ethiopic"));
    assert!(ts.set_script_fallback(*b"Zmth", "App Math"));

    let style = TextStyle::new(14.0, 400.0);

    // Pointed Hebrew: base letters AND combining niqqud stay in App Hebrew; Latin stays in Inter.
    let hebr_text = "Hello שָׁלוֹם world";
    let hebr_start = hebr_text.find('ש').unwrap();
    let hebr_end = hebr_start + "שָׁלוֹם".len();
    let hl = ts.layout_rich(hebr_text, &[], style, 1.0, None);
    assert_eq!(families_covering(&hl, 0..hebr_start), vec!["Inter"]);
    assert_eq!(families_covering(&hl, hebr_start..hebr_end), vec!["App Hebrew"]);
    assert_eq!(families_covering(&hl, hebr_end..hebr_text.len()), vec!["Inter"]);

    // Vocalized Arabic + Arabic comma (Script_Extensions).
    let arab_text = "Hi سَلَامٌ، ok";
    let arab_start = arab_text.find('س').unwrap();
    let arab_end = arab_start + "سَلَامٌ،".len();
    let al = ts.layout_rich(arab_text, &[], style, 1.0, None);
    assert_eq!(families_covering(&al, 0..arab_start), vec!["Inter"]);
    assert_eq!(families_covering(&al, arab_start..arab_end), vec!["App Arabic"]);
    assert_eq!(families_covering(&al, arab_end..arab_text.len()), vec!["Inter"]);

    // CJK, Devanagari, Syriac, Ethiopic, Math.
    for (sample, needle, want) in [
        ("Code 你好こんにちは end", "你好こんにちは", "App CJK"),
        ("Hi नमस्ते end", "नमस्ते", "App Devanagari"),
        ("Hi ܫܠܡܐ end", "ܫܠܡܐ", "App Syriac"),
        ("Hi ሰላም end", "ሰላም", "App Ethiopic"),
        ("x in ℝ𝑥 end", "ℝ𝑥", "App Math"),
    ] {
        let s = sample.find(needle).unwrap();
        let e = s + needle.len();
        let l = ts.layout_rich(sample, &[], style, 1.0, None);
        assert_eq!(families_covering(&l, 0..s), vec!["Inter"], "Latin prefix shifted for {sample}");
        assert_eq!(families_covering(&l, s..e), vec![want], "script fallback missed for {sample}");
        assert_eq!(families_covering(&l, e..sample.len()), vec!["Inter"], "Latin suffix shifted for {sample}");
    }
}

/// Precedence: run's own family (element or `SpanStyle::family`) > registered script fallback >
/// monospace/symbol/system fallbacks. Also tests `add_script_fallback` multi-family chains.
#[test]
fn script_fallback_precedence_after_own_family_and_before_symbol_and_mono_fallbacks() {
    // Isolate from OS font discovery so an installed host Hebrew fallback cannot win ahead of the
    // synthetic symbol-tail competitor once the app override is cleared.
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    let hebr_a: Vec<char> = "שלום".chars().collect();
    let hebr_b: Vec<char> = "אב".chars().collect();
    let hebr_all: Vec<char> = "שלוםאב".chars().collect();

    // Competing font placed into symbol_families (simulating OS symbol/mono-script fallback).
    register_test_font(&mut ts, make_test_font("Sys Competing", &hebr_all, false));
    ts.font_state.symbol_families.push("Sys Competing");

    register_test_font(&mut ts, make_test_font("App Hebrew Primary", &hebr_a, false));
    register_test_font(&mut ts, make_test_font("App Hebrew Backup", &hebr_b, false));
    register_test_font(&mut ts, make_test_font("Span Hebrew Override", &hebr_all, false));

    assert!(ts.set_script_fallback(*b"Hebr", "App Hebrew Primary"));
    assert!(ts.add_script_fallback(*b"Hebr", "App Hebrew Backup"));
    assert!(!ts.add_script_fallback(*b"Hebr", "App Hebrew Backup"));
    assert_eq!(ts.script_fallback(*b"Hebr"), &["App Hebrew Primary", "App Hebrew Backup"]);

    let style = TextStyle::new(14.0, 400.0);
    let text = "ab שלום אב שלום";
    let first_s = text.find('ש').unwrap();
    let first_e = first_s + "שלום".len();
    let mid_s = text.find('א').unwrap();
    let mid_e = mid_s + "אב".len();
    let last_s = text.rfind('ש').unwrap();
    let last_e = last_s + "שלום".len();

    // Even inside a mono span (where mono_scripts/symbol_families sit in the stack), the app's
    // script fallback wins ahead of Sys Competing; meanwhile a SpanStyle::family wins ahead of
    // the script fallback.
    let layout = ts.layout_rich_styled(
        text,
        &[Span::new(0, mid_e).mono()],
        &[SpanStyle::new(last_s, last_e).family("Span Hebrew Override")],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&layout, 0..2), vec!["IBM Plex Mono"]);
    assert_eq!(families_covering(&layout, first_s..first_e), vec!["App Hebrew Primary"]);
    assert_eq!(families_covering(&layout, mid_s..mid_e), vec!["App Hebrew Backup"]);
    assert_eq!(families_covering(&layout, last_s..last_e), vec!["Span Hebrew Override"]);

    // Clearing script fallback restores fallback to Sys Competing.
    assert!(ts.clear_script_fallback(*b"Hebr"));
    assert!(!ts.clear_script_fallback(*b"Hebr"));
    let cleared = ts.layout_rich("שלום", &[], style, 1.0, None);
    assert_eq!(families_covering(&cleared, 0.."שלום".len()), vec!["Sys Competing"]);
}

/// `set_script_fonts` updates existing `TextSystem`s on the same thread, advances `font_epoch`,
/// and stays isolated from other threads.
#[test]
fn set_script_fonts_syncs_text_system_and_font_epoch_per_thread() {
    clear_script_fonts();
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let hebr: Vec<char> = "שלום".chars().collect();
    register_test_font(&mut ts, make_test_font("Thread Hebrew A", &hebr, false));
    register_test_font(&mut ts, make_test_font("Thread Hebrew B", &hebr, false));

    let ep0 = font_epoch();
    set_script_fonts([(b"Hebr", "Thread Hebrew A")]);
    let ep1 = font_epoch();
    assert_ne!(ep0, ep1, "set_script_fonts must advance font_epoch");

    let style = TextStyle::new(14.0, 400.0);
    let l1 = ts.layout_rich("שלום", &[], style, 1.0, None);
    assert_eq!(families_covering(&l1, 0.."שלום".len()), vec!["Thread Hebrew A"]);

    // Another thread setting a different script fallback must not disturb this thread.
    let other = std::thread::spawn(move || {
        set_script_fonts([(b"Hebr", "Thread Hebrew B")]);
        clear_script_fonts();
    });
    other.join().unwrap();
    let l2 = ts.layout_rich("שלום", &[], style, 1.0, None);
    assert_eq!(families_covering(&l2, 0.."שלום".len()), vec!["Thread Hebrew A"]);

    // Switching on this thread takes effect on the next layout.
    set_script_fonts([(b"Hebr", "Thread Hebrew B")]);
    let l3 = ts.layout_rich("שלום", &[], style, 1.0, None);
    assert_eq!(families_covering(&l3, 0.."שלום".len()), vec!["Thread Hebrew B"]);

    clear_script_fonts();
}

/// `measure_styled` reflects width differences from `SpanStyle` family and `tnum` features.
#[test]
fn measure_styled_reflects_span_family_and_features() {
    let _guard = with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(16.0, 400.0);
    let (w_plain, _) = measure_styled("11111111", &[], &[], style, None, RichLayoutOptions::default());
    let (w_tnum, _) = measure_styled(
        "11111111",
        &[],
        &[SpanStyle::new(0, 8).feature(*b"tnum", 1)],
        style,
        None,
        RichLayoutOptions::default(),
    );
    assert!(w_tnum > w_plain + 2.0, "tnum must widen '11111111': plain={w_plain}, tnum={w_tnum}");

    let (w_sans, _) = measure_styled("iiiiii", &[], &[], style, None, RichLayoutOptions::default());
    let (w_mono_span, _) = measure_styled(
        "iiiiii",
        &[],
        &[SpanStyle::new(0, 6).family("IBM Plex Mono")],
        style,
        None,
        RichLayoutOptions::default(),
    );
    assert!(w_mono_span > w_sans + 5.0, "mono span family must widen 'iiiiii': sans={w_sans}, mono={w_mono_span}");
}

/// Multi-paragraph (`by_paragraph` / `by_line`) layouts clip and apply `SpanStyle`s per line.
#[test]
fn by_paragraph_layout_preserves_span_family_and_features_per_line() {
    let mut ts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(14.0, 400.0);
    let content = "Line1 0\nLine2 0";
    let l2_start = content.find("Line2").unwrap();
    let styles = [
        SpanStyle::new(0, 5).family("IBM Plex Mono"),
        SpanStyle::new(l2_start + 6, l2_start + 7).feature(*b"zero", 1),
    ];
    let input = TextInput {
        span_styles: &styles,
        by_paragraph: true,
        by_line: true,
        ..TextInput::plain(content, &[], style)
    };
    let layout = ts.layout_text(&input, false, 1.0, Some(400.0), Alignment::Start, None);
    let TextLayout::Paragraphs(paras) = layout else { panic!("expected Paragraphs layout") };
    assert_eq!(paras.paragraphs.len(), 2);
    assert_eq!(families_covering(&paras.paragraphs[0].layout, 0..5), vec!["IBM Plex Mono"]);
    assert_eq!(families_covering(&paras.paragraphs[0].layout, 5..7), vec!["Inter"]);
    assert_ne!(
        glyph_ids_in(&paras.paragraphs[0].layout, 6..7),
        glyph_ids_in(&paras.paragraphs[1].layout, 6..7),
        "line 2's '0' must have slashed zero from SpanStyle",
    );
}

/// RTL interlinear text shapes pointed Hebrew in its own span font while keeping the Latin gloss
/// in the element's primary font under `Direction::Rtl`.
#[test]
fn rtl_interlinear_span_family_shapes_pointed_hebrew_and_latin_gloss() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let hebr_chars: Vec<char> = "שָׁלוֹם".chars().collect();
    register_test_font(&mut ts, make_test_font("Interlinear Hebrew", &hebr_chars, false));

    let text = "שָׁלוֹם (peace)";
    let hebr_end = "שָׁלוֹם".len();
    let layout = ts.layout_rich_styled(
        text,
        &[],
        &[SpanStyle::new(0, hebr_end).family("Interlinear Hebrew")],
        TextStyle::new(16.0, 400.0),
        1.0,
        None,
        RichLayoutOptions::new().direction(Direction::Rtl),
    );
    assert_eq!(families_covering(&layout, 0..hebr_end), vec!["Interlinear Hebrew"]);
    assert_eq!(families_covering(&layout, hebr_end..text.len()), vec!["Inter"]);
    // Every cluster in the pointed Hebrew word must shape without missing glyphs.
    let gids = glyph_ids_in(&layout, 0..hebr_end);
    assert!(!gids.is_empty());
    assert!(gids.iter().all(|&id| id != 0), "missing glyphs in pointed Hebrew: {gids:?}");
}

/// An unregistered installed system family named in `SpanFamily::Named` loads lazily on first
/// use, matching `Family::Named` on an element.
#[test]
fn span_named_system_family_loads_lazily_when_installed() {
    let installed = installed_families();
    let Some(sys_fam) = installed
        .iter()
        .map(|f| f.name())
        .find(|name| *name != "Inter" && !name.is_empty() && name.is_ascii())
    else {
        return;
    };
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let style = TextStyle::new(14.0, 400.0);
    let elem = ts.layout_rich("ABC", &[], style.family(Family::Named(Box::leak(sys_fam.to_owned().into_boxed_str()))), 1.0, None);
    let elem_fams = families_covering(&elem, 0..3);

    let mut ts2 = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let span = ts2.layout_rich_styled(
        "hi ABC",
        &[],
        &[SpanStyle::new(3, 6).family(sys_fam)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&span, 0..3), vec!["Inter"]);
    assert_eq!(families_covering(&span, 3..6), elem_fams);
}

fn run_baselines(layout: &crate::BrokenParagraph) -> Vec<(f32, f32, f32)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                out.push((gr.offset(), gr.advance(), gr.baseline()));
            }
        }
    }
    out
}

/// `SpanStyle::baseline_offset` validates finite inputs, normalizes `-0.0` to `0.0`, formats
/// readably in `Debug`, stays `Eq + Hash`, and mixes into `shape_key`.
#[test]
fn span_baseline_offset_builder_sanitizes_and_hashes() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let empty = SpanStyle::new(0, 4);
    assert_eq!(empty.span_baseline_offset(), None);
    assert!(!empty.expands_line_height());
    assert!(!empty.has_effect());

    // Non-finite values are ignored without mutating existing state.
    let nan = SpanStyle::new(0, 4).baseline_offset(f32::NAN);
    let inf = SpanStyle::new(0, 4).baseline_offset(f32::INFINITY);
    let ninf = SpanStyle::new(0, 4).baseline_offset(f32::NEG_INFINITY);
    assert!(!nan.has_effect());
    assert!(!inf.has_effect());
    assert!(!ninf.has_effect());
    let kept = SpanStyle::new(0, 4).baseline_offset(3.5).baseline_offset(f32::NAN);
    assert_eq!(kept.span_baseline_offset(), Some(3.5));

    // `-0.0` canonicalizes to `0.0` for Eq and Hash.
    let pos_zero = SpanStyle::new(0, 4).baseline_offset(0.0);
    let neg_zero = SpanStyle::new(0, 4).baseline_offset(-0.0);
    assert_eq!(pos_zero, neg_zero);
    assert_eq!(neg_zero.span_baseline_offset().unwrap().to_bits(), 0.0f32.to_bits());
    let hash_of = |s: &SpanStyle| {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash_of(&pos_zero), hash_of(&neg_zero));

    // Readable Debug output prints logical points rather than raw IEEE bit integers.
    let dbg = format!("{kept:?}");
    assert!(dbg.contains("3.5"), "Debug should print readable points: {dbg}");

    // `mix_span_styles` leaves non-finite/empty untouched and distinguishes offset & expand flag.
    let style = TextStyle::new(14.0, 400.0);
    let k0 = shape_key("x2", &[], style, 1.0, false, &[]);
    assert_eq!(mix_span_styles(k0, &[nan, inf, ninf]), k0);
    let k_up = mix_span_styles(k0, &[SpanStyle::new(1, 2).baseline_offset(4.0)]);
    let k_dn = mix_span_styles(k0, &[SpanStyle::new(1, 2).baseline_offset(-4.0)]);
    let k_exp = mix_span_styles(k0, &[SpanStyle::new(1, 2).baseline_offset(4.0).expand_line_height(true)]);
    assert_ne!(k_up, k0);
    assert_ne!(k_dn, k0);
    assert_ne!(k_up, k_dn);
    assert_ne!(k_up, k_exp);
}

/// Positive `baseline_offset` raises glyphs (smaller y), negative lowers glyphs (larger y), scales
/// by device scale factor, keeps continuous single-run shaping, and preserves paragraph line height
/// by default unless `expand_line_height(true)` is requested.
#[test]
fn span_baseline_offset_shifts_within_single_run_and_keeps_line_height() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let style = TextStyle::new(14.0, 400.0);

    // 1. Plain vs superscript + subscript in one paragraph (`H2O x2`).
    let text = "H2O x2";
    let plain = ts.layout_rich(text, &[], style, 1.0, None);
    let shifted = ts.layout_rich_styled(
        text,
        &[],
        &[
            SpanStyle::new(1, 2).baseline_offset(-3.0),
            SpanStyle::new(5, 6).baseline_offset(4.0),
        ],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let p_line = plain.get(0).unwrap();
    let s_line = shifted.get(0).unwrap();
    assert_eq!(s_line.runs().count(), 1, "baseline-only shift must keep text in one shaped run");
    assert_eq!(
        s_line.metrics().line_height,
        p_line.metrics().line_height,
        "default LineHeight::Absolute(0.0) must not inflate surrounding line height",
    );
    assert_eq!(shifted.height(), plain.height());
    let base = s_line.metrics().baseline;
    let runs = run_baselines(&shifted);
    // Runs: "H", "2" (-3pt), "O x", "2" (+4pt).
    assert_eq!(runs.len(), 4, "expected 4 glyph runs: {runs:?}");
    assert_eq!(runs[0].2, base);
    assert!((runs[1].2 - (base + 3.0)).abs() <= 0.5, "subscript should move down by 3px: {runs:?}");
    assert_eq!(runs[2].2, base);
    assert!((runs[3].2 - (base - 4.0)).abs() <= 0.5, "superscript should move up by 4px: {runs:?}");

    // 2. Scales cleanly at 2x DPI (4.5pt -> 9px).
    let scaled = ts.layout_rich_styled(
        "x2",
        &[],
        &[SpanStyle::new(1, 2).baseline_offset(4.5)],
        style,
        2.0,
        None,
        RichLayoutOptions::default(),
    );
    let sc_runs = run_baselines(&scaled);
    assert_eq!(sc_runs.len(), 2);
    assert!(((sc_runs[0].2 - sc_runs[1].2) - 9.0).abs() <= 0.5, "4.5pt at 2x = 9px: {sc_runs:?}");

    // 3. Smaller resized superscript (`Span::size(10.0)`) still keeps line height stable by default.
    let small_sup = ts.layout_rich_styled(
        "x2",
        &[Span::new(1, 2).size(10.0)],
        &[SpanStyle::new(1, 2).baseline_offset(5.0)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(small_sup.get(0).unwrap().metrics().line_height, p_line.metrics().line_height);

    // 4. `expand_line_height(true)` expands the line box to cover a shifted span.
    let expanded = ts.layout_rich_styled(
        "x2",
        &[],
        &[SpanStyle::new(1, 2).baseline_offset(6.0).expand_line_height(true)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert!(
        expanded.get(0).unwrap().metrics().line_height > p_line.metrics().line_height,
        "expand_line_height(true) must expand line height: got {} vs {}",
        expanded.get(0).unwrap().metrics().line_height,
        p_line.metrics().line_height,
    );

    // 5. A 100%-shifted line keeps the root paragraph strut height (never collapses to 0).
    let whole_shifted = ts.layout_rich_styled(
        "2",
        &[],
        &[SpanStyle::new(0, 1).baseline_offset(4.0)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(whole_shifted.get(0).unwrap().metrics().line_height, p_line.metrics().line_height);

    // 6. Emitted glyph quads follow shifted baselines (`bytes: true`).
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&shifted, 1.0, [0.0, 0.0], true, &mut quads);
    let q_h = quads.iter().find(|q| q.byte == 0).unwrap();
    let q_sub = quads.iter().find(|q| q.byte == 1).unwrap();
    let q_sup = quads.iter().find(|q| q.byte == 5).unwrap();
    assert!(q_sub.rect[1] > q_h.rect[1], "subscript quad should sit lower than base: {q_sub:?} vs {q_h:?}");
    assert!(q_sup.rect[1] < q_h.rect[1], "superscript quad should sit higher than base: {q_sup:?} vs {q_h:?}");
}

/// Overlapping `SpanStyle`s merge `baseline_offset` and `expand_line_height` cleanly (later wins,
/// and an explicit `0.0` cancels an enclosing shift while keeping family/features intact).
#[test]
fn overlapping_span_baseline_offsets_flatten_and_reset() {
    let mut ts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(14.0, 400.0);
    let layout = ts.layout_rich_styled(
        "abcdef",
        &[],
        &[
            SpanStyle::new(0, 6).baseline_offset(5.0),
            SpanStyle::new(2, 4).baseline_offset(0.0).family(SpanFamily::Mono),
            SpanStyle::new(4, 6).baseline_offset(-3.0),
        ],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    let line = layout.get(0).unwrap();
    let base = line.metrics().baseline;
    let runs = run_baselines(&layout);
    assert_eq!(runs.len(), 3, "expected 3 merged intervals (0..2, 2..4, 4..6): {runs:?}");
    assert!((runs[0].2 - (base - 5.0)).abs() <= 0.5);
    assert_eq!(runs[1].2, base, "explicit 0.0 offset must reset enclosing shift");
    assert!((runs[2].2 - (base + 3.0)).abs() <= 0.5);
    assert_eq!(families_covering(&layout, 2..4), vec!["IBM Plex Mono"]);
}

/// Underlines, backgrounds (not merged across different baselines), strikethroughs, overlines,
/// highlights, `span_box_decorations`, and `inline_range_boxes` follow shifted baselines; hit
/// testing and selection boxes remain continuous across the paragraph.
#[test]
fn decorations_boxes_and_hit_testing_follow_shifted_baselines() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let style = TextStyle::new(14.0, 400.0);
    let text = "ab";
    let shift = 5.0f32;
    let spans = [Span::new(0, 2).bg(Color::WHITE, 0.0).underline(Color::BLACK)];
    let styles = [SpanStyle::new(1, 2).baseline_offset(shift)];
    let layout = ts.layout_rich_styled(text, &spans, &styles, style, 1.0, None, RichLayoutOptions::default());

    // 1. Span backgrounds split at the baseline change and underlines shift up with `b`.
    let mut decos = Vec::new();
    ts.decorations(&layout, &spans, 1.0, [0.0, 0.0], &mut decos);
    let bgs: Vec<&Deco> = decos.iter().filter(|d| d.color == Color::WHITE).collect();
    let uls: Vec<&Deco> = decos.iter().filter(|d| d.color == Color::BLACK).collect();
    assert_eq!(bgs.len(), 2, "bg rects must not merge across differing baselines: {bgs:?}");
    assert_eq!(uls.len(), 2, "expected separate underline per glyph run: {uls:?}");
    assert!((bgs[0].rect[1] - bgs[1].rect[1] - shift).abs() <= 1.0, "bg y shift: {bgs:?}");
    assert!((uls[0].rect[1] - uls[1].rect[1] - shift).abs() <= 1.0, "underline y shift: {uls:?}");

    // 2. Strikethrough and overline on `b` (1..2) shift up relative to `a` (0..1).
    let mut strikes = Vec::new();
    ts.strike_decorations(&layout, &[], &[(0, 1, None), (1, 2, None)], Color::BLACK, 1.0, [0.0, 0.0], &mut strikes);
    assert_eq!(strikes.len(), 2);
    assert!(
        (strikes[0].deco.rect[1] - strikes[1].deco.rect[1] - shift).abs() <= 1.0,
        "strike y shift: {:?} vs {:?}",
        strikes[0].deco.rect,
        strikes[1].deco.rect,
    );

    let mut overs = Vec::new();
    ts.overline_decorations(&layout, &[], &[(0, 1, None), (1, 2, None)], Color::BLACK, 1.0, [0.0, 0.0], &mut overs);
    assert_eq!(overs.len(), 2);
    assert!(
        (overs[0].deco.rect[1] - overs[1].deco.rect[1] - shift).abs() <= 1.0,
        "overline y shift: {:?} vs {:?}",
        overs[0].deco.rect,
        overs[1].deco.rect,
    );

    // 3. Single and cached multi-highlight boxes shift up on `b`.
    let mut hl_a = Vec::new();
    let mut hl_b = Vec::new();
    ts.highlight_decorations(&layout, &[TextHighlight::new(0..1, Color::WHITE)], text.len(), 1.0, [0.0, 0.0], &mut hl_a);
    ts.highlight_decorations(&layout, &[TextHighlight::new(1..2, Color::WHITE)], text.len(), 1.0, [0.0, 0.0], &mut hl_b);
    assert!((hl_a[0].deco.rect[1] - hl_b[0].deco.rect[1] - shift).abs() <= 1.0);
    let mut hl_both = Vec::new();
    ts.highlight_decorations(
        &layout,
        &[TextHighlight::new(0..1, Color::WHITE), TextHighlight::new(1..2, Color::WHITE)],
        text.len(),
        1.0,
        [0.0, 0.0],
        &mut hl_both,
    );
    assert_eq!(hl_both.len(), 2);
    assert!((hl_both[0].deco.rect[1] - hl_both[1].deco.rect[1] - shift).abs() <= 1.0);

    // 4. `span_box_decorations` and `TextFlow::inline_range_boxes` shift up on `b`.
    let sb = [
        SpanBoxRun { start: 0, end: 1, style: SpanBox::new().bg(Color::WHITE) },
        SpanBoxRun { start: 1, end: 2, style: SpanBox::new().bg(Color::WHITE) },
    ];
    let mut box_out = Vec::new();
    span_box_decorations(&layout, &sb, style.size, 1.0, [0.0, 0.0], &mut box_out);
    assert_eq!(box_out.len(), 2);
    assert!((box_out[0].deco.rect[1] - box_out[1].deco.rect[1] - shift).abs() <= 1.0);

    let flow = TextFlow::Single(&layout);
    let ib_a = flow.inline_range_boxes(0, 1);
    let ib_b = flow.inline_range_boxes(1, 2);
    assert!(((ib_a[0].y0 - ib_b[0].y0) - shift).abs() <= 1.0);

    // 5. Continuous selection `range_boxes` and hit-testing across shifted text.
    let sel = range_boxes(&layout, 0, 2, false);
    assert_eq!(sel.len(), 1, "selection across base + superscript stays one continuous rect");
    let runs = run_baselines(&layout);
    let mid_y = layout.get(0).unwrap().metrics().baseline * 0.5;
    let hit_sup = cursor_from_point(&layout, runs[1].0 + runs[1].1 * 0.8, mid_y);
    assert_eq!(hit_sup.index(), 2);

    // 6. Multi-paragraph `by_line` clips and applies baseline offsets per paragraph.
    let multi = "x2\nH2O";
    let m_styles = [
        SpanStyle::new(1, 2).baseline_offset(4.0),
        SpanStyle::new(4, 5).baseline_offset(-3.0),
    ];
    let input = TextInput {
        span_styles: &m_styles,
        by_paragraph: true,
        by_line: true,
        ..TextInput::plain(multi, &[], style)
    };
    let TextLayout::Paragraphs(paras) = ts.layout_text(&input, false, 1.0, Some(200.0), Alignment::Start, None) else {
        panic!("expected Paragraphs layout");
    };
    let r0 = run_baselines(&paras.paragraphs[0].layout);
    let r1 = run_baselines(&paras.paragraphs[1].layout);
    assert!(r0[1].2 < r0[0].2, "line 0 superscript raised: {r0:?}");
    assert!(r1[1].2 > r1[0].2, "line 1 subscript lowered: {r1:?}");
}
#[test]
fn span_style_letter_spacing_overrides_tracking_skips_controls_and_preserves_line_metrics() {
    // 1. Builder, normalization, non-finite rejection, flattening, and shape-key hashing.
    assert_eq!(SpanStyle::new(0, 4).span_letter_spacing(), None);
    let zero = SpanStyle::new(0, 4).letter_spacing(-0.0);
    assert!(zero.has_effect());
    assert_eq!(zero.span_letter_spacing().map(f32::to_bits), Some(0.0_f32.to_bits()));
    assert!(!SpanStyle::new(0, 4).letter_spacing(f32::NAN).has_effect());
    assert!(!SpanStyle::new(0, 4).letter_spacing(f32::INFINITY).has_effect());
    assert!(!SpanStyle::new(0, 4).letter_spacing(f32::NEG_INFINITY).has_effect());
    assert_eq!(zero.with_range(2, 6).range(), 2..6);

    let flat = crate::layout::span::flatten_span_styles(&[
        SpanStyle::new(0, 8).letter_spacing(2.0),
        SpanStyle::new(3, 6).letter_spacing(0.0),
    ]);
    assert_eq!(flat.len(), 3);
    assert_eq!(flat[0].span_letter_spacing(), Some(2.0));
    assert_eq!(flat[1].span_letter_spacing(), Some(0.0));
    assert_eq!(flat[2].span_letter_spacing(), Some(2.0));

    let style = TextStyle::new(14.0, 430.0).lh(23.0);
    let k0 = shape_key("a\u{202f}\u{202f}b", &[], style, 1.0, false, &[]);
    let k1 = mix_span_styles(k0, &[SpanStyle::new(1, 7).letter_spacing(3.0)]);
    let k2 = mix_span_styles(k0, &[SpanStyle::new(1, 7).letter_spacing(6.0)]);
    assert_ne!(k0, k1);
    assert_ne!(k1, k2);

    // 2. Two U+202F atoms expand by 2 * ls while zero-width controls (U+200B/U+2066/U+2069) stay
    // zero-width, and line height + baseline stay bit-identical to unspaced text.
    let mut ts = TextSystem::default();
    let sample = "x\u{200b}\u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f}\u{200b}y";
    let p1 = sample.find('\u{200b}').unwrap();
    let p1_end = sample.find("code").unwrap();
    let p2 = sample.find('\u{2069}').unwrap();
    let p2_end = sample.len() - 1;
    let base = ts.layout_rich(sample, &[], style, 1.0, None);
    let ls = 3.5_f32;
    let ss = [
        SpanStyle::new(p1, p1_end).letter_spacing(ls),
        SpanStyle::new(p2, p2_end).letter_spacing(ls),
    ];
    let wide = ts.layout_rich_styled(sample, &[], &ss, style, 1.0, None, RichLayoutOptions::new());
    let growth = wide.full_width() - base.full_width();
    assert!((growth - 4.0 * ls).abs() < 0.05, "4 U+202F atoms (controls skipped) should grow by {}, got {growth:.3}", 4.0 * ls);
    let base_line = base.get(0).unwrap();
    let wide_line = wide.get(0).unwrap();
    let (bm, wm) = (base_line.metrics(), wide_line.metrics());
    assert_eq!(wm.line_height.to_bits(), bm.line_height.to_bits());
    assert_eq!(wm.baseline.to_bits(), bm.baseline.to_bits());

    // 3. `content_widths_styled` reflects the exact per-range letter spacing.
    let (min_b, max_b) = ts.content_widths(sample, &[], style);
    let (min_w, max_w) = ts.content_widths_styled(sample, &[], &ss, style, RichLayoutOptions::new());
    assert!(((max_w - max_b) - 4.0 * ls).abs() < 0.05, "max width delta: {}", max_w - max_b);
    assert!(((min_w - min_b) - 4.0 * ls).abs() < 0.05, "min width delta: {}", min_w - min_b);

    // 4. Synthetic primary font missing U+202F: letter spacing expands fallback U+202F without
    // changing line height or baseline.
    let ascii: Vec<char> = (' '..='~').collect();
    let _fid = register_test_font(&mut ts, make_test_font("NoNarrowSpace", &ascii, false));
    let custom = TextStyle::new(14.0, 400.0).lh(23.0).family(Family::Named("NoNarrowSpace"));
    let cb = ts.layout_rich(sample, &[], custom, 1.0, None);
    let cw = ts.layout_rich_styled(sample, &[], &ss, custom, 1.0, None, RichLayoutOptions::new());
    assert!(((cw.full_width() - cb.full_width()) - 4.0 * ls).abs() < 0.05);
    assert_eq!(cw.get(0).unwrap().metrics().line_height.to_bits(), cb.get(0).unwrap().metrics().line_height.to_bits());
    assert_eq!(cw.get(0).unwrap().metrics().baseline.to_bits(), cb.get(0).unwrap().metrics().baseline.to_bits());
}

#[test]
fn inline_fit_clamps_smaller_code_pad_with_bidi_isolates_inside_tight_strut() {
    // Use bundled fonts so platform `ui-monospace` metrics cannot vary across OSes.
    // Inline code itself follows Blink's rule and is not clamped by `inline_fit::mono_fits`; at
    // 14/15 with IBM Plex Mono, 9 pt mono stays within the Inter strut (over 13, under 2; mono
    // under 1.643), whereas 11 pt mono overflows it (under 2.786 -> 15.786). Meanwhile the
    // 13.5 pt isolated `CodePad` overflows unclamped (under 2.464 -> 15.464) and must be clamped.
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(14.0, 400.0).lh(15.0);
    let plain = ts.layout_rich("say ok now", &[], style, 1.0, None);
    let mono_only = ts.layout_rich("say ok now", &[Span::new(4, 6).mono().size(9.0)], style, 1.0, None);
    let s = "say \u{202f}\u{202f}\u{2066}ok\u{2069}\u{202f}\u{202f} now";
    let open = "say ".len();
    let code_start = s.find("ok").unwrap();
    let code_end = code_start + 2;
    let close_end = s.find(" now").unwrap();
    let unclamped = ts.layout_rich(
        s,
        &[Span::new(open, code_start).size(13.5), Span::new(code_end, close_end).size(13.5)],
        style,
        1.0,
        None,
    );
    let spans = [
        Span::new(open, code_start).size(13.5),
        Span::new(code_start, code_end).mono().size(9.0),
        Span::new(code_end, close_end).size(13.5),
    ];
    let with_pad = ts.layout_rich(s, &spans, style, 1.0, None);
    let plain_line = plain.get(0).unwrap();
    let mono_line = mono_only.get(0).unwrap();
    let unclamped_line = unclamped.get(0).unwrap();
    let pad_line = with_pad.get(0).unwrap();
    let (pm, mm, um, wm) = (plain_line.metrics(), mono_line.metrics(), unclamped_line.metrics(), pad_line.metrics());
    assert!(
        mm.line_height <= pm.line_height + 1e-3,
        "mono span itself must fit tight strut ({:.3} vs plain {:.3})",
        mm.line_height, pm.line_height
    );
    assert!(
        um.line_height > pm.line_height + 0.4,
        "13.5 pt isolated pad must overflow without mono_fits ({:.3} vs plain {:.3})",
        um.line_height, pm.line_height
    );
    assert!(
        wm.line_height <= pm.line_height + 1e-3,
        "smaller isolated CodePad must stay within tight strut ({:.3} vs plain {:.3})",
        wm.line_height, pm.line_height
    );
    assert!((wm.baseline - pm.baseline).abs() < 1e-3);
}
