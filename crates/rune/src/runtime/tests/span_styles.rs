//! Headless Runtime tests for per-span font families (`El::span_family` / `El::span_style`),
//! per-span and element OpenType features (`El::span_feature` / `El::span_features` /
//! `El::span_features_css` / `El::font_features`), and per-script fallback fonts
//! (`App::script_fallback`, `Tx::set_script_fallback`, `Runtime::set_script_fallback`).

use std::cell::{Cell, RefCell};
use std::ops::Range;

use crate::text::PositionedItem;
use rune_font::{FontRef, name_id};

use super::*;
use crate::edit::{Ime, Key, KeyEvent, Mods, TextEdit};
use crate::el::{col, text, text_input};
use crate::{
    App, AppSpec, Color, Direction, Env, Family, LineHeightMode, Runtime, ScriptTag, SpanFamily,
    SpanStyle, TextCase, TextStyle,
};

const INTER: &[u8] = include_bytes!("../../../assets/web/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &crate::text::engine::ShapedFace) -> String {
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

fn single_layout<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a crate::text::BrokenParagraph {
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).expect("node by key");
    n.text_layout().expect("text layout").single().expect("single layout")
}

fn families_in(layout: &crate::text::BrokenParagraph, range: Range<usize>) -> Vec<String> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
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

fn glyph_ids_in(layout: &crate::text::BrokenParagraph, range: Range<usize>) -> Vec<u32> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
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
    let iso_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("isolated")).unwrap();
    let iso_content = &iso_node.text().unwrap().content;
    let world_s = iso_content.find("world").unwrap();
    let iso_layout = iso_node.text_layout().unwrap().single().unwrap();
    assert_eq!(families_in(iso_layout, world_s..world_s + 5), vec!["IBM Plex Mono"]);

    // Multi-line `by_line` preserves span_family on line 0 and `zero` on line 1.
    let lines_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("lines")).unwrap();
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

fn glyph_baselines(layout: &crate::text::BrokenParagraph) -> Vec<(f32, f32, f32)> {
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
    let chem_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("chem")).unwrap();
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
    let lines_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("lines")).unwrap();
    let crate::text::TextLayout::Paragraphs(paras) = lines_node.text_layout().unwrap() else {
        panic!("expected Paragraphs layout");
    };
    let l0 = glyph_baselines(&paras.paragraphs[0].layout);
    let l1 = glyph_baselines(&paras.paragraphs[1].layout);
    assert!(l0[1].2 < l0[0].2, "line 0 superscript raised: {l0:?}");
    assert!(l1[1].2 > l1[0].2, "line 1 subscript lowered: {l1:?}");

    // 6. Masked `secure` label clears `span_styles` on conceal.
    let sec_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("sec")).unwrap();
    assert!(sec_node.text().unwrap().cold.span_styles.is_empty());

    // 7. Incompatible with `live_text` (byte-indexed override disables live_text).
    let mut rt_live = Runtime::new(
        crate::LiveText::new("updated"),
        |live: &crate::LiveText, _| text("hello").key("l").span_baseline_offset(1..2, 4.0).live_text(live),
        (200.0, 60.0),
        Env::default(),
    );
    rt_live.frame(0.0);
    let l_node = rt_live.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("l")).unwrap();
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

#[test]
fn text_input_span_family_shapes_single_and_multiline_with_caret_hit_selection_wrap_and_copy() {
    const SINGLE_TEXT: &str = "Use `iiii 0` now";
    const MULTI_TEXT: &str = "Prose line with `iiii 0` and trailing words\nSecond `code 0` line";
    let single_code_start = SINGLE_TEXT.find("iiii 0").unwrap();
    let single_code_end = single_code_start + "iiii 0".len();
    let multi_p0_code_start = MULTI_TEXT.find("iiii 0").unwrap();
    let multi_p0_code_end = multi_p0_code_start + "iiii 0".len();
    let multi_p1_offset = MULTI_TEXT.find('\n').unwrap() + 1;
    let multi_p1_code_start = MULTI_TEXT.find("code 0").unwrap();
    let multi_p1_code_end = multi_p1_code_start + "code 0".len();

    struct State {
        plain: TextEdit,
        single: TextEdit,
        multi: TextEdit,
        empty: TextEdit,
        single_range: Range<usize>,
        sel_rects: RefCell<Vec<[f32; 4]>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        *s.sel_rects.borrow_mut() = cx.field_selection_rects("single");
        let style = TextStyle::new(16.0, 400.0).lh(22.0);
        let p0_start = MULTI_TEXT.find("iiii 0").unwrap();
        let p0_end = p0_start + "iiii 0".len();
        let p1_start = MULTI_TEXT.find("code 0").unwrap();
        let p1_end = p1_start + "code 0".len();
        col().w(360.0).gap(8.0)
            .child(text_input(&s.plain, style).single_line().key("plain").w(340.0))
            .child(
                text_input(&s.single, style)
                    .single_line()
                    .key("single")
                    .w(340.0)
                    .span_style(
                        SpanStyle::new(s.single_range.start, s.single_range.end)
                            .family("Missing Font, IBM Plex Mono")
                            .feature(*b"zero", 1)
                            .baseline_offset(4.0)
                            .expand_line_height(true)
                            .line_height_mode(LineHeightMode::FontMetrics),
                    )
                    .on_edit(|st: &mut State| &mut st.single),
            )
            .child(
                text_input(&s.multi, style)
                    .key("multi")
                    .w(150.0)
                    .span_family(p0_start..p0_end, SpanFamily::Mono)
                    .span_style(
                        SpanStyle::new(p1_start, p1_end)
                            .family("IBM Plex Mono")
                            .feature(*b"zero", 1),
                    )
                    .on_edit(|st: &mut State| &mut st.multi),
            )
            .child(
                text_input(&s.empty, style)
                    .single_line()
                    .key("empty")
                    .w(200.0)
                    .placeholder("Placeholder text", Color::WHITE)
                    .span_family(0..4, "IBM Plex Mono"),
            )
    }

    let ts = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        State {
            plain: TextEdit::new(SINGLE_TEXT),
            single: TextEdit::new(SINGLE_TEXT),
            multi: TextEdit::new(MULTI_TEXT),
            empty: TextEdit::new(""),
            single_range: single_code_start..single_code_end,
            sel_rects: RefCell::new(Vec::new()),
        },
        view,
        (380.0, 260.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.frame(0.0);

    // 1. Vertical line-box overrides are stripped on text_input while family + features stay.
    let single_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("single")).unwrap();
    let stored = &single_node.text().unwrap().cold.span_styles;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].span_family(), Some(&SpanFamily::Named("Missing Font, IBM Plex Mono".into())));
    assert_eq!(stored[0].span_features(), &[(*b"zero", 1)]);
    assert_eq!(stored[0].span_baseline_offset(), None);
    assert_eq!(stored[0].span_expand_line_height(), None);
    assert_eq!(stored[0].span_line_height_mode(), None);

    // 2. Single-line shaping resolves the CSS family list onto IBM Plex Mono for the code span only.
    let plain_l = single_layout(&rt, "plain");
    let single_l = single_layout(&rt, "single");
    assert_eq!(families_in(plain_l, 0..SINGLE_TEXT.len()), vec!["Inter"]);
    assert_eq!(families_in(single_l, 0..single_code_start), vec!["Inter"]);
    assert_eq!(families_in(single_l, single_code_start..single_code_end), vec!["IBM Plex Mono"]);
    assert_eq!(families_in(single_l, single_code_end..SINGLE_TEXT.len()), vec!["Inter"]);

    // 3. Multi-line ParagraphLayout wraps paragraph 0 and shapes both paragraphs' monospace spans.
    let multi_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("multi")).unwrap();
    let crate::text::TextLayout::Paragraphs(paras) = multi_node.text_layout().unwrap() else {
        panic!("expected Paragraphs layout for multi-line text_input");
    };
    assert_eq!(paras.paragraphs.len(), 2);
    assert!(paras.paragraphs[0].layout.lines().count() >= 2, "constrained width must soft-wrap paragraph 0");
    assert_eq!(families_in(&paras.paragraphs[0].layout, 0..multi_p0_code_start), vec!["Inter"]);
    assert_eq!(
        families_in(&paras.paragraphs[0].layout, multi_p0_code_start..multi_p0_code_end),
        vec!["IBM Plex Mono"],
    );
    let p1_local_start = multi_p1_code_start - multi_p1_offset;
    let p1_local_end = multi_p1_code_end - multi_p1_offset;
    assert_eq!(families_in(&paras.paragraphs[1].layout, 0..p1_local_start), vec!["Inter"]);
    assert_eq!(families_in(&paras.paragraphs[1].layout, p1_local_start..p1_local_end), vec!["IBM Plex Mono"]);
    assert_ne!(
        glyph_ids_in(&paras.paragraphs[0].layout, multi_p0_code_end - 1..multi_p0_code_end),
        glyph_ids_in(&paras.paragraphs[1].layout, p1_local_end - 1..p1_local_end),
        "OpenType `zero` on paragraph 1's monospace span must select slashed zero",
    );
    assert_eq!(
        glyph_ids_in(single_l, single_code_end - 1..single_code_end),
        glyph_ids_in(&paras.paragraphs[1].layout, p1_local_end - 1..p1_local_end),
    );

    // 4. Caret X/Y reflects wider monospace advance without vertical line-box drift.
    let plain_flow = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("plain")).unwrap().text_layout().unwrap().view();
    let single_flow = single_node.text_layout().unwrap().view();
    let plain_c5 = plain_flow.caret(single_code_start, crate::text::Affinity::Downstream, 1.0);
    let plain_c11 = plain_flow.caret(single_code_end, crate::text::Affinity::Downstream, 1.0);
    let single_c5 = single_flow.caret(single_code_start, crate::text::Affinity::Downstream, 1.0);
    let single_c11 = single_flow.caret(single_code_end, crate::text::Affinity::Downstream, 1.0);
    assert!((single_c5.x0 - plain_c5.x0).abs() < 0.5, "prefix advance must match Inter");
    assert!(
        single_c11.x0 > plain_c11.x0 + 4.0,
        "monospace `iiii 0` must advance further than Inter: single={} plain={}",
        single_c11.x0,
        plain_c11.x0,
    );
    assert!((single_c11.y0 - plain_c11.y0).abs() < 0.5, "line-box Y must stay identical");
    assert!((single_c11.y1 - plain_c11.y1).abs() < 0.5, "line-box height must stay identical");

    // Multi-line paragraph 1 caret sits below soft-wrapped paragraph 0.
    let multi_flow = multi_node.text_layout().unwrap().view();
    let multi_c_p0 = multi_flow.caret(multi_p0_code_start, crate::text::Affinity::Downstream, 1.0);
    let multi_c_p1 = multi_flow.caret(multi_p1_code_start, crate::text::Affinity::Downstream, 1.0);
    assert!(multi_c_p1.y0 > multi_c_p0.y0 + 20.0, "paragraph 1 caret must sit below wrapped paragraph 0");

    // 5. Pointer hit-testing lands accurately inside and right after the monospace span.
    let single_rect = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("single")).unwrap().rect;
    let mid_x = single_rect[0] + ((single_c5.x0 + single_c11.x0) * 0.5);
    let mid_y = single_rect[1] + ((single_c5.y0 + single_c5.y1) * 0.5);
    let mid_hit = rt.text_offset_at("single", mid_x, mid_y).expect("hit inside monospace range");
    assert!(
        (single_code_start..=single_code_end).contains(&mid_hit),
        "midpoint hit {mid_hit} must land inside {single_code_start}..={single_code_end}",
    );
    let after_x = single_rect[0] + single_c11.x0 + 2.0;
    rt.pointer_down(after_x, mid_y);
    rt.pointer_up(after_x, mid_y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.single.focus >= single_code_end, "click after monospace span: {}", rt.state.single.focus);

    // 6. Selection rects match the shaped monospace span width.
    rt.update(|s, _| {
        s.single.focused = true;
        s.single.set_selection(single_code_start, single_code_end);
    });
    rt.frame(2.0 / 60.0);
    rt.frame(3.0 / 60.0);
    let rects = rt.state.sel_rects.borrow().clone();
    assert_eq!(rects.len(), 1, "single-line selection should produce 1 rect: {rects:?}");
    let expected_w = single_c11.x0 - single_c5.x0;
    assert!(
        (rects[0][2] - expected_w).abs() < 1.5,
        "selection width {} must match monospace span width {expected_w}",
        rects[0][2],
    );

    // 7. Clipboard Copy and Cut preserve exact authored UTF-8 without leaking font metadata.
    let cmd = |c: char| KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } };
    rt.key(cmd('c'));
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.copy_request.take().as_deref(), Some("iiii 0"));
    assert_eq!(rt.state.single.text, SINGLE_TEXT);

    rt.key(cmd('x'));
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.copy_request.take().as_deref(), Some("iiii 0"));
    assert_eq!(rt.state.single.text, "Use `` now");
}

#[test]
fn text_input_span_family_tracks_typing_deletion_ime_preedit_and_memo_invalidation() {
    struct State {
        edit: TextEdit,
        code_range: Option<Range<usize>>,
        memo_edit: TextEdit,
        unmemo_edit: TextEdit,
        family: Option<SpanFamily>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(15.0, 400.0).lh(20.0);
        let mut edit_el = text_input(&s.edit, style)
            .single_line()
            .key("edit")
            .w(300.0)
            .on_edit(|st: &mut State| &mut st.edit);
        if let Some(r) = s.code_range.clone() {
            edit_el = edit_el.span_family(r, "IBM Plex Mono");
        }
        let mut unmemo_el = text_input(&s.unmemo_edit, style)
            .single_line()
            .key("unmemo")
            .w(300.0);
        if let Some(f) = s.family.clone() {
            unmemo_el = unmemo_el.span_family(3..7, f);
        }
        col().w(320.0).gap(8.0)
            .child(edit_el)
            .child(crate::memo("memo-wrap", &s.family, || {
                let mut e = text_input(&s.memo_edit, style)
                    .single_line()
                    .key("memo-field")
                    .w(300.0);
                if let Some(f) = s.family.clone() {
                    e = e.span_family(3..7, f);
                }
                col().child(e)
            }))
            .child(unmemo_el)
    }

    let mut edit = TextEdit::new("Hi `code`!");
    edit.focused = true;
    let ts = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        State {
            edit,
            code_range: Some(4..8),
            memo_edit: TextEdit::new("Hi code!"),
            unmemo_edit: TextEdit::new("Hi code!"),
            family: None,
        },
        view,
        (340.0, 180.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.frame(0.0);

    let span_ranges_of = |rt: &Runtime<State>, key: &str| -> Vec<(u32, u32)> {
        rt.tree
            .walk_nodes()
            .map(|(_, n)| n)
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap()
            .text()
            .unwrap()
            .cold
            .span_styles
            .iter()
            .map(|s| (s.start(), s.end()))
            .collect()
    };
    let layout_addr = |rt: &Runtime<State>, key: &str| -> usize {
        rt.tree
            .walk_nodes()
            .map(|(_, n)| n)
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap()
            .text_layout()
            .unwrap()
            .address()
    };

    assert_eq!(span_ranges_of(&rt, "edit"), vec![(4, 8)]);
    assert_eq!(families_in(single_layout(&rt, "edit"), 4..8), vec!["IBM Plex Mono"]);
    let memo_addr_0 = layout_addr(&rt, "memo-field");
    let unmemo_addr_0 = layout_addr(&rt, "unmemo");
    assert_eq!(families_in(single_layout(&rt, "memo-field"), 3..7), vec!["Inter"]);

    // 1. IME preedit before `code` shifts the monospace range right by 2 bytes.
    rt.update(|s, _| {
        s.edit.set_caret(0);
        s.edit.ime(&Ime::Preedit("ab".into(), Some((2, 2)), Vec::new()));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(span_ranges_of(&rt, "edit"), vec![(6, 10)]);
    assert_eq!(families_in(single_layout(&rt, "edit"), 6..10), vec!["IBM Plex Mono"]);

    // 2. IME preedit inside `code` splits the range around the active composition.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(6);
        s.edit.ime(&Ime::Preedit("XY".into(), Some((2, 2)), Vec::new()));
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(span_ranges_of(&rt, "edit"), vec![(4, 6), (8, 10)]);
    let split_l = single_layout(&rt, "edit");
    assert_eq!(families_in(split_l, 4..6), vec!["IBM Plex Mono"]);
    assert_eq!(families_in(split_l, 6..8), vec!["Inter"]);
    assert_eq!(families_in(split_l, 8..10), vec!["IBM Plex Mono"]);

    // 3. IME preedit replacing a selection covering `code` drops the range cleanly.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_selection(3, 9);
        s.edit.ime(&Ime::Preedit("zz".into(), Some((2, 2)), Vec::new()));
    });
    rt.frame(3.0 / 60.0);
    assert!(span_ranges_of(&rt, "edit").is_empty());

    // 4. Typing and deleting before the code range keep shaped families in sync.
    rt.update(|s, _| {
        s.edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
        s.edit.set_caret(0);
    });
    rt.frame(4.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("Hey ".into()), mods: Mods::default() });
    rt.update(|s, _| s.code_range = Some(8..12));
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.edit.text, "Hey Hi `code`!");
    assert_eq!(families_in(single_layout(&rt, "edit"), 8..12), vec!["IBM Plex Mono"]);

    rt.update(|s, _| s.edit.set_selection(0, 4));
    rt.frame(6.0 / 60.0);
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.update(|s, _| s.code_range = Some(4..8));
    rt.frame(7.0 / 60.0);
    assert_eq!(rt.state.edit.text, "Hi `code`!");
    assert_eq!(families_in(single_layout(&rt, "edit"), 4..8), vec!["IBM Plex Mono"]);

    // 5. Dynamic range updates invalidate memo and layout, and clearing reverts to Inter.
    rt.update(|s, _| s.family = Some(SpanFamily::Mono));
    rt.frame(8.0 / 60.0);
    let memo_addr_1 = layout_addr(&rt, "memo-field");
    let unmemo_addr_1 = layout_addr(&rt, "unmemo");
    assert_ne!(memo_addr_1, memo_addr_0, "memoized text_input must relayout on span_family change");
    assert_ne!(unmemo_addr_1, unmemo_addr_0, "text_input must relayout on span_family change");
    assert_eq!(families_in(single_layout(&rt, "memo-field"), 3..7), vec!["IBM Plex Mono"]);
    assert_eq!(families_in(single_layout(&rt, "unmemo"), 3..7), vec!["IBM Plex Mono"]);

    rt.update(|s, _| s.family = None);
    rt.frame(9.0 / 60.0);
    assert_ne!(layout_addr(&rt, "memo-field"), memo_addr_1);
    assert_ne!(layout_addr(&rt, "unmemo"), unmemo_addr_1);
    assert_eq!(families_in(single_layout(&rt, "memo-field"), 3..7), vec!["Inter"]);
    assert_eq!(families_in(single_layout(&rt, "unmemo"), 3..7), vec!["Inter"]);
}

#[test]
fn text_input_span_family_secure_clears_when_masked_and_preserves_when_revealed() {
    struct State {
        masked: TextEdit,
        masked_builder: TextEdit,
        revealed: TextEdit,
        toggled: TextEdit,
        reveal_toggled: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(15.0, 400.0).lh(20.0);
        col().w(300.0).gap(8.0)
            .child(
                text_input(&s.masked, style)
                    .single_line()
                    .key("masked")
                    .w(280.0)
                    .span_family(7..11, "IBM Plex Mono"),
            )
            .child(
                text_input(&s.masked_builder, style)
                    .single_line()
                    .key("masked-builder")
                    .w(280.0)
                    .span_family(7..11, "IBM Plex Mono")
                    .secure(),
            )
            .child(
                text_input(&s.revealed, style)
                    .single_line()
                    .key("revealed")
                    .w(280.0)
                    .span_style(
                        SpanStyle::new(7, 11)
                            .family("IBM Plex Mono")
                            .baseline_offset(4.0),
                    ),
            )
            .child(
                text_input(&s.toggled, style)
                    .single_line()
                    .key("toggled")
                    .w(280.0)
                    .span_family(7..11, "IBM Plex Mono")
                    .secure()
                    .revealed(s.reveal_toggled),
            )
    }

    let ts = crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        State {
            masked: TextEdit::new("secret code").secure(),
            masked_builder: TextEdit::new("secret code"),
            revealed: TextEdit::new("secret code").secure().revealed(true),
            toggled: TextEdit::new("secret code"),
            reveal_toggled: false,
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.frame(0.0);

    let span_styles_of = |rt: &Runtime<State>, key: &str| {
        rt.tree
            .walk_nodes()
            .map(|(_, n)| n)
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap()
            .text()
            .unwrap()
            .cold
            .span_styles
            .clone()
    };

    // Masked secure inputs drop span_styles during flatten/commit regardless of builder order.
    assert!(span_styles_of(&rt, "masked").is_empty());
    assert!(span_styles_of(&rt, "masked-builder").is_empty());
    assert!(span_styles_of(&rt, "toggled").is_empty());
    assert!(!families_in(single_layout(&rt, "masked"), 0..100).iter().any(|f| f == "IBM Plex Mono"));
    assert!(!families_in(single_layout(&rt, "masked-builder"), 0..100).iter().any(|f| f == "IBM Plex Mono"));

    // Revealed secure input preserves input-safe span_styles through flatten into committed layout.
    assert_eq!(span_styles_of(&rt, "revealed"), vec![SpanStyle::new(7, 11).family("IBM Plex Mono")]);
    let revealed_l = single_layout(&rt, "revealed");
    assert_eq!(families_in(revealed_l, 0..7), vec!["Inter"]);
    assert_eq!(families_in(revealed_l, 7..11), vec!["IBM Plex Mono"]);

    // Toggling .revealed(true) restores per-range font family in committed layout; false clears it.
    rt.update(|s, _| s.reveal_toggled = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(span_styles_of(&rt, "toggled"), vec![SpanStyle::new(7, 11).family("IBM Plex Mono")]);
    let toggled_l = single_layout(&rt, "toggled");
    assert_eq!(families_in(toggled_l, 0..7), vec!["Inter"]);
    assert_eq!(families_in(toggled_l, 7..11), vec!["IBM Plex Mono"]);

    rt.update(|s, _| s.reveal_toggled = false);
    rt.frame(2.0 / 60.0);
    assert!(span_styles_of(&rt, "toggled").is_empty());
    assert!(!families_in(single_layout(&rt, "toggled"), 0..100).iter().any(|f| f == "IBM Plex Mono"));
}
