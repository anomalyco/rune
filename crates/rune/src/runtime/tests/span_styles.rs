//! Headless Runtime tests for per-span font families (`El::span_family` / `El::span_style`),
//! per-span and element OpenType features (`El::span_feature` / `El::span_features` /
//! `El::span_features_css` / `El::font_features`), and per-script fallback fonts
//! (`App::script_fallback`, `Tx::set_script_fallback`, `Runtime::set_script_fallback`).

use std::cell::Cell;
use std::ops::Range;

use parley::PositionedLayoutItem;
use swash::FontRef;

use super::*;
use crate::el::{col, text};
use crate::{App, AppSpec, Direction, Env, Family, Runtime, ScriptTag, SpanFamily, SpanStyle, TextCase, TextStyle};

const INTER: &[u8] = include_bytes!("../../../assets/web/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &parley::FontData) -> String {
    FontRef::from_index(font.data.as_ref(), font.index as usize)
        .and_then(|f| {
            let s = f.localized_strings();
            s.find_by_id(swash::StringId::TypographicFamily, Some("en"))
                .or_else(|| s.find_by_id(swash::StringId::Family, Some("en")))
                .or_else(|| s.find_by_id(swash::StringId::Family, None))
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

fn single_layout<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a parley::Layout<crate::text::Ink> {
    let n = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("node by key");
    n.text_layout.as_ref().expect("text layout").single().expect("single layout")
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
    let iso_content = &iso_node.text.as_ref().unwrap().content;
    let world_s = iso_content.find("world").unwrap();
    let iso_layout = iso_node.text_layout.as_ref().unwrap().single().unwrap();
    assert_eq!(families_in(iso_layout, world_s..world_s + 5), vec!["IBM Plex Mono"]);

    // Multi-line `by_line` preserves span_family on line 0 and `zero` on line 1.
    let lines_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("lines")).unwrap();
    let crate::text::TextLayout::Paragraphs(paras) = lines_node.text_layout.as_ref().unwrap() else {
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
    assert!(html.contains("font-feature-settings:'zero' 1"), "html missing span feature: {html}");
}
