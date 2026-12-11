//! Headless Runtime tests for per-span font families (`El::span_family` / `El::span_style`),
//! per-span and element OpenType features (`El::span_feature` / `El::span_features` /
//! `El::span_features_css` / `El::font_features`), and per-script fallback fonts
//! (`App::script_fallback`, `Tx::set_script_fallback`, `Runtime::set_script_fallback`).

use std::cell::Cell;
use std::ops::Range;

use parley::PositionedLayoutItem;
use skrifa::{FontRef, MetadataProvider, string::StringId};

use super::*;
use crate::el::{col, text};
use crate::{App, AppSpec, Direction, Env, Family, Runtime, ScriptTag, SpanFamily, SpanStyle, TextCase, TextStyle};

const INTER: &[u8] = include_bytes!("../../../assets/web/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &parley::FontData) -> String {
    FontRef::from_index(font.data.as_ref(), font.index)
        .ok()
        .and_then(|f| {
            f.localized_strings(StringId::TYPOGRAPHIC_FAMILY_NAME)
                .english_or_first()
                .or_else(|| f.localized_strings(StringId::FAMILY_NAME).english_or_first())
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

fn single_layout<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a parley::Layout<crate::text::Ink> {
    let n = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("node by key");
    n.text_layout().expect("text layout").single().expect("single layout")
}

fn families_in(layout: &parley::Layout<crate::text::Ink>, range: Range<usize>) -> Vec<String> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.start < range.end && range.start < r.end {
                let fam = font_name_of(gr.run().font());
                if !out.contains(&fam) {
                    out.push(fam);
                }
            }
        }
    }
    out
}

fn glyph_ids_in(layout: &parley::Layout<crate::text::Ink>, range: Range<usize>) -> Vec<u32> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            for cluster in gr.run().visual_clusters() {
                let cr = cluster.text_range();
                if cr.start >= range.start && cr.end <= range.end {
                    out.extend(cluster.glyphs().map(|g| g.id));
                }
            }
        }
    }
    out
}

#[test]
fn span_family_and_features_plumb_through_el_and_runtime() {
    let ts = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        (),
        |_: &(), _| {
            col().w(400.0).child(
                text("Hello World 0 0")
                    .key("body")
                    .font(TextStyle::new(16.0, 400.0))
                    .span_family(6..11, Family::Named("IBM Plex Mono"))
                    .span_feature(14..15, *b"zero", 1),
            )
        },
        (400.0, 100.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);
    let layout = single_layout(&rt, "body");
    assert_eq!(families_in(layout, 0..6), vec!["Inter"]);
    assert_eq!(families_in(layout, 6..11), vec!["IBM Plex Mono"]);
    assert_eq!(families_in(layout, 11..15), vec!["Inter"]);
    assert_ne!(
        glyph_ids_in(layout, 12..13),
        glyph_ids_in(layout, 14..15),
        "El::span_feature must apply OpenType `zero` to the spanned digit only",
    );
}

#[test]
fn span_element_font_features_and_overlapping_span_features_compose() {
    let ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt = Runtime::with_text(
        (),
        |_: &(), _| {
            col().w(400.0)
                .child(
                    text("0111 0111")
                        .key("composed")
                        .font(TextStyle::new(16.0, 400.0))
                        .font_features([(*b"tnum", 1)])
                        .span_features_css(0..4, "'zero' 1")
                        .span_features(5..9, [(*b"tnum", 0)]),
                )
                .child(
                    text("0111")
                        .key("both")
                        .font(TextStyle::new(16.0, 400.0).features("'tnum' 1, 'zero' 1")),
                )
                .child(text("0111").key("plain").font(TextStyle::new(16.0, 400.0)))
        },
        (400.0, 200.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);
    let composed = single_layout(&rt, "composed");
    let both = single_layout(&rt, "both");
    let plain = single_layout(&rt, "plain");
    assert_eq!(glyph_ids_in(composed, 0..4), glyph_ids_in(both, 0..4));
    assert_eq!(glyph_ids_in(composed, 5..9), glyph_ids_in(plain, 0..4));
}

#[test]
fn span_styles_survive_text_case_isolate_truncate_and_by_line() {
    let ts = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        (),
        |_: &(), _| {
            col().w(300.0)
                .child(
                    text("ß code")
                        .key("cased")
                        .font(TextStyle::new(14.0, 400.0))
                        .text_case(TextCase::Uppercase)
                        .span_family(3..7, "IBM Plex Mono"),
                )
                .child(
                    text("hello world")
                        .key("isolated")
                        .font(TextStyle::new(14.0, 400.0))
                        .isolate(6..11, Direction::Ltr)
                        .span_family(6..11, SpanFamily::Mono),
                )
                .child(
                    text("line0 0\nline1 0")
                        .key("lines")
                        .font(TextStyle::new(14.0, 400.0))
                        .wrap()
                        .by_line()
                        .span_style(SpanStyle::new(0, 5).family("IBM Plex Mono"))
                        .span_feature(14..15, *b"zero", 1),
                )
        },
        (300.0, 200.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);

    // `ß` (2 UTF-8 bytes) uppercases to `SS` (2 ASCII bytes), so `CODE` is at 3..7.
    let cased = single_layout(&rt, "cased");
    assert_eq!(families_in(cased, 0..3), vec!["Inter"]);
    assert_eq!(families_in(cased, 3..7), vec!["IBM Plex Mono"]);

    // Isolate inserts 3-byte LRI before `world`, shifting `world` from 6..11 to 9..14.
    let iso_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("isolated")).unwrap();
    let iso_content = &iso_node.text().unwrap().content;
    let world_s = iso_content.find("world").unwrap();
    let iso_layout = iso_node.text_layout().unwrap().single().unwrap();
    assert_eq!(families_in(iso_layout, world_s..world_s + 5), vec!["IBM Plex Mono"]);

    // Multi-line `by_line` preserves span_family on line 0 and `zero` on line 1.
    let lines_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lines")).unwrap();
    let crate::text::TextLayout::Paragraphs(paras) = lines_node.text_layout().unwrap() else {
        panic!("expected Paragraphs layout for by_line");
    };
    assert_eq!(paras.paragraphs.len(), 2);
    assert_eq!(families_in(&paras.paragraphs[0].layout, 0..5), vec!["IBM Plex Mono"]);
    assert_ne!(
        glyph_ids_in(&paras.paragraphs[0].layout, 6..7),
        glyph_ids_in(&paras.paragraphs[1].layout, 6..7),
    );
}

#[test]
fn span_script_fallback_on_app_tx_and_runtime_rebuilds_memos() {
    crate::text::clear_script_fonts();
    thread_local! {
        static BUILDS: Cell<u32> = const { Cell::new(0) };
    }
    BUILDS.set(0);

    let spec = AppSpec::new("ScriptFallbackTest", (320.0, 120.0), || (), |_: &(), _: &mut Cx<()>| {
        crate::memo("memo-text", 1u32, || {
            BUILDS.set(BUILDS.get() + 1);
            text("Hello 123").key("t").font(TextStyle::new(14.0, 400.0))
        })
    });
    let mut rt = App::new(spec)
        .script_fallback(*b"Hebr", "SBL Hebrew")
        .script_fallbacks([(ScriptTag::new(*b"Arab"), "Scheherazade New")])
        .headless_runtime((320.0, 120.0), Env::default());

    assert_eq!(rt.script_fallback(*b"Hebr"), &["SBL Hebrew"]);
    assert_eq!(rt.script_fallback(*b"Arab"), &["Scheherazade New"]);

    rt.frame(0.0);
    let b0 = BUILDS.get();
    assert_eq!(b0, 1);

    // Switching script fallback via Runtime invalidates memos and updates script_fallback().
    rt.set_script_fallback(*b"Hebr", Some("Ezra SIL"));
    assert_eq!(rt.script_fallback(*b"Hebr"), &["Ezra SIL"]);
    rt.frame(0.016);
    assert_eq!(BUILDS.get(), b0 + 1, "switching script fallback must rebuild memoized subtrees");

    // Clearing script fallbacks restores empty state.
    rt.set_script_fallbacks(std::iter::empty::<([u8; 4], &str)>());
    assert!(rt.script_fallback(*b"Hebr").is_empty());
    assert!(rt.script_fallback(*b"Arab").is_empty());
    crate::text::clear_script_fonts();
}

#[test]
fn span_styles_export_to_html_css() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col().w(300.0).child(
                text("Hello World 0")
                    .font(TextStyle::new(14.0, 400.0))
                    .span_family(6..11, "SBL Hebrew")
                    .span_feature(12..13, *b"zero", 1),
            )
        },
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let html: String = rt.core().export_nodes().into_iter().map(|n| n.inner).collect();
    assert!(html.contains("font-family:SBL Hebrew,var(--rune-sans)"), "html missing span family: {html}");
    assert!(html.contains("font-feature-settings:&#39;zero&#39; 1"), "html missing span feature: {html}");
}

fn glyph_baselines(layout: &parley::Layout<crate::text::Ink>) -> Vec<(f32, f32, f32)> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(gr) = item {
                out.push((gr.offset(), gr.advance(), gr.baseline()));
            }
        }
    }
    out
}

#[test]
fn span_baseline_offset_remaps_through_case_isolate_elision_by_line_and_secure() {
    let ts = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        (),
        |_: &(), _| {
            col().w(300.0)
                .child(
                    text("H2O x2")
                        .key("chem")
                        .font(TextStyle::new(14.0, 400.0))
                        .span_baseline_offsets([(1..2, -3.0), (5..6, 4.0)]),
                )
                .child(
                    text("ß x2")
                        .key("cased")
                        .font(TextStyle::new(14.0, 400.0))
                        .text_case(TextCase::Uppercase)
                        .span_baseline_offset(4..5, 4.0),
                )
                .child(
                    text("hi x2")
                        .key("isolated")
                        .font(TextStyle::new(14.0, 400.0))
                        .isolate(3..5, Direction::Ltr)
                        .span_baseline_offset(4..5, 4.0),
                )
                .child(
                    text("x2 and a very long trailing clause that must truncate cleanly")
                        .key("trunc")
                        .w(80.0)
                        .font(TextStyle::new(14.0, 400.0))
                        .truncate()
                        .span_baseline_offset(1..2, 4.0),
                )
                .child(
                    text("x2\nH2O")
                        .key("lines")
                        .font(TextStyle::new(14.0, 400.0))
                        .wrap()
                        .by_line()
                        .span_baseline_offset(1..2, 4.0)
                        .span_baseline_offset(4..5, -3.0),
                )
                .child(
                    text("secret2")
                        .key("sec")
                        .font(TextStyle::new(14.0, 400.0))
                        .span_baseline_offset(6..7, 4.0)
                        .secure(),
                )
        },
        (300.0, 300.0),
        Env::default(),
        ts,
    );
    rt.frame(0.0);

    // 1. Subscript + superscript in one element, preserving UTF-8 copy text.
    let chem_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("chem")).unwrap();
    let chem_spec = chem_node.text().unwrap();
    assert_eq!(
        chem_spec.extract_slice(0, chem_spec.content.len() as u32, crate::el::Extract::COPY).as_deref(),
        Some("H2O x2"),
    );
    let chem_runs = glyph_baselines(single_layout(&rt, "chem"));
    assert_eq!(chem_runs.len(), 4);
    assert!(chem_runs[1].2 > chem_runs[0].2, "subscript lowered: {chem_runs:?}");
    assert!(chem_runs[3].2 < chem_runs[2].2, "superscript raised: {chem_runs:?}");

    // 2. Survives `text_case(Uppercase)` (`ß` -> `SS`).
    let cased_runs = glyph_baselines(single_layout(&rt, "cased"));
    assert!(cased_runs.len() >= 2);
    assert!(cased_runs.last().unwrap().2 < cased_runs[0].2, "cased superscript raised: {cased_runs:?}");

    // 3. Survives bidi `isolate`.
    let iso_runs = glyph_baselines(single_layout(&rt, "isolated"));
    assert!(iso_runs.len() >= 2);
    assert!(iso_runs.iter().any(|r| r.2 < iso_runs[0].2), "isolated superscript raised: {iso_runs:?}");

    // 4. Survives tail truncation (`x2` remains raised before ellipsis).
    let trunc_runs = glyph_baselines(single_layout(&rt, "trunc"));
    assert!(trunc_runs.len() >= 2);
    assert!(trunc_runs[1].2 < trunc_runs[0].2, "truncated superscript raised: {trunc_runs:?}");

    // 5. Multi-line `by_line` preserves both shifts.
    let lines_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lines")).unwrap();
    let crate::text::TextLayout::Paragraphs(paras) = lines_node.text_layout().unwrap() else {
        panic!("expected Paragraphs layout");
    };
    let l0 = glyph_baselines(&paras.paragraphs[0].layout);
    let l1 = glyph_baselines(&paras.paragraphs[1].layout);
    assert!(l0[1].2 < l0[0].2, "line 0 superscript raised: {l0:?}");
    assert!(l1[1].2 > l1[0].2, "line 1 subscript lowered: {l1:?}");

    // 6. Masked `secure` label clears `span_styles` on conceal.
    let sec_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("sec")).unwrap();
    assert!(sec_node.text().unwrap().cold.span_styles.is_empty());

    // 7. Incompatible with `live_text` (byte-indexed override disables live_text).
    let mut rt_live = Runtime::new(
        crate::LiveText::new("updated"),
        |live: &crate::LiveText, _| text("hello").key("l").span_baseline_offset(1..2, 4.0).live_text(live),
        (200.0, 60.0),
        Env::default(),
    );
    rt_live.frame(0.0);
    let l_node = rt_live.tree.nodes.iter().find(|n| n.key.as_deref() == Some("l")).unwrap();
    assert!(l_node.text().unwrap().cold.live.is_none());
}

#[test]
fn span_baseline_offset_exports_css() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col().w(300.0).child(
                text("H2O x2 y3")
                    .font(TextStyle::new(14.0, 400.0))
                    .span_baseline_offset(1..2, -3.0)
                    .span_baseline_offset(5..6, 4.0)
                    .span_style(SpanStyle::new(8, 9).baseline_offset(5.0).expand_line_height(true)),
            )
        },
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let html: String = rt.core().export_nodes().into_iter().map(|n| n.inner).collect();
    assert!(html.contains("vertical-align:-3px;line-height:0"), "html missing subscript CSS: {html}");
    assert!(html.contains("vertical-align:4px;line-height:0"), "html missing superscript CSS: {html}");
    assert!(
        html.contains("style=\"vertical-align:5px\">3</span>"),
        "expand_line_height(true) should omit line-height:0: {html}",
    );
}

#[test]
fn family_features_on_app_tx_and_runtime_scope_to_family_and_rebuild_memos() {
    let _guard = crate::text::with_families("Inter", "IBM Plex Mono");
    crate::text::clear_family_features();
    const INTER_FULL: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const TEST_FONTS: &[&[u8]] = &[INTER_FULL, PLEX];
    thread_local! {
        static BUILDS: Cell<u32> = const { Cell::new(0) };
    }
    BUILDS.set(0);

    let mut spec = AppSpec::new("FamilyFeaturesTest", (320.0, 120.0), || (), |_: &(), _: &mut Cx<()>| {
        crate::memo("memo-ff", 1u32, || {
            BUILDS.set(BUILDS.get() + 1);
            col().child(text("30").key("t").font(TextStyle::new(16.0, 400.0))).child(
                text("30")
                    .key("override")
                    .font(TextStyle::new(16.0, 400.0))
                    .span_feature(0..1, *b"ss01", 0),
            )
        })
    });
    spec.fonts = TEST_FONTS;
    spec.families = ("Inter", "IBM Plex Mono");

    let mut rt = App::new(spec)
        .family_features("Inter", "'ss01' 1, 'zero' 1")
        .headless_runtime((320.0, 120.0), Env::default());

    assert_eq!(rt.family_features("Inter"), &[(*b"ss01", 1), (*b"zero", 1)]);
    rt.frame(0.0);
    let b0 = BUILDS.get();
    assert_eq!(b0, 1);

    let inter_ss01_3 = glyph_ids_in(single_layout(&rt, "t"), 0..1);
    let inter_zero_0 = glyph_ids_in(single_layout(&rt, "t"), 1..2);
    let inter_plain_3 = glyph_ids_in(single_layout(&rt, "override"), 0..1);
    assert_ne!(inter_ss01_3, inter_plain_3, "Inter family default ss01=1 must apply while span ss01=0 overrides it");
    assert_eq!(
        glyph_ids_in(single_layout(&rt, "override"), 1..2),
        inter_zero_0,
        "Inter family default zero=1 must stay active alongside span ss01=0",
    );

    // Switching sans family via Tx to IBM Plex Mono rebuilds memos and shapes without Inter's defaults.
    let switched = rt.update_if(|_, tx| {
        tx.set_font_families("IBM Plex Mono", "IBM Plex Mono");
        false
    });
    assert!(switched, "switching families must mark runtime stale");
    rt.frame(0.016);
    assert_eq!(BUILDS.get(), b0 + 1);
    assert_eq!(families_in(single_layout(&rt, "t"), 0..2), vec!["IBM Plex Mono"]);
    let plex_0_without_inter_default = glyph_ids_in(single_layout(&rt, "t"), 1..2);

    // Enabling zero=1 on IBM Plex Mono via Tx::set_family_features updates IBM Plex Mono and rebuilds memos.
    let updated = rt.update_if(|_, tx| {
        tx.set_family_features("IBM Plex Mono", "'zero' 1");
        false
    });
    assert!(updated, "Tx::set_family_features must mark runtime stale");
    assert_eq!(rt.family_features("IBM Plex Mono"), &[(*b"zero", 1)]);
    rt.frame(0.032);
    assert_eq!(BUILDS.get(), b0 + 2, "Tx::set_family_features must rebuild memoized subtrees");
    let plex_0_with_own_default = glyph_ids_in(single_layout(&rt, "t"), 1..2);
    assert_ne!(
        plex_0_without_inter_default,
        plex_0_with_own_default,
        "Inter's zero=1 must not have leaked onto IBM Plex Mono before IBM Plex Mono set its own default",
    );

    // Clearing family features via Runtime restores plain glyph and rebuilds memos.
    rt.clear_family_features("IBM Plex Mono");
    assert!(rt.family_features("IBM Plex Mono").is_empty());
    rt.frame(0.048);
    assert_eq!(BUILDS.get(), b0 + 3);
    assert_eq!(glyph_ids_in(single_layout(&rt, "t"), 1..2), plex_0_without_inter_default);
    crate::text::clear_family_features();
}
