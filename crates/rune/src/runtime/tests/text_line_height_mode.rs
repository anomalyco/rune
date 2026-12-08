//! Headless Runtime tests for `LineHeightMode`, `El::line_height_mode`, `El::set_line_height_mode`,
//! and `El::span_line_height_mode` / `SpanStyle::line_height_mode` (#3589).

use parley::PositionedLayoutItem;

use super::*;
use crate::el::{col, rich, text, text_input};
use crate::{Env, Family, LineHeightMode, LiveText, OpticalSize, Span, SpanStyle, TextEdit, TextStyle};

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key")
}

fn elem_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .expect("element by key")
}

#[test]
fn literal_types_and_struct_sizes_unchanged() {
    let style = TextStyle {
        size: 12.0,
        weight: 400.0,
        family: Family::Sans,
        line_height: 20.0,
        tracking: 0.0,
        variations: "",
        features: "",
        optical_size: OpticalSize::Auto,
        italic: false,
    };
    let span = Span {
        start: 0,
        end: 3,
        weight: None,
        mono: false,
        size: Some(24.0),
        color: None,
        bg: None,
        bg_pad: 0.0,
        underline: None,
        italic: false,
    };
    assert_eq!(style.line_px(), 20.0);
    assert_eq!(span.size, Some(24.0));
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn line_height_mode_avoids_cold_alloc_for_default_and_clears_shape_key() {
    let default_el = text("hello").line_height_mode(LineHeightMode::Relative);
    assert!(
        default_el.text.as_ref().unwrap().cold.is_empty(),
        "default Relative mode must not allocate TextCold on plain text"
    );

    let mut el = text("hello");
    el.text.as_mut().unwrap().key_shape(1.0);
    assert!(el.text.as_ref().unwrap().shape().is_some());

    // Setting the already-active default keeps the cached shape key.
    el.set_line_height_mode(LineHeightMode::Relative);
    assert!(el.text.as_ref().unwrap().shape().is_some());

    // Switching to FontMetrics allocates cold state and drops shape key.
    el.set_line_height_mode(LineHeightMode::FontMetrics);
    let spec = el.text.as_ref().unwrap();
    assert_eq!(spec.cold.line_height_mode, LineHeightMode::FontMetrics);
    assert!(spec.shape().is_none());

    // Concealing a secure text resets line_height_mode to Relative and drops span_styles.
    let mut concealed = text("secret")
        .line_height_mode(LineHeightMode::TopAligned)
        .span_line_height_mode(0..6, LineHeightMode::Absolute)
        .secure()
        .text
        .as_deref()
        .unwrap()
        .clone();
    assert_eq!(concealed.cold.line_height_mode, LineHeightMode::TopAligned);
    assert!(!concealed.cold.span_styles.is_empty());
    concealed.conceal();
    assert_eq!(concealed.cold.line_height_mode, LineHeightMode::Relative);
    assert!(concealed.cold.span_styles.is_empty());
}

#[test]
fn el_line_height_modes_measure_layout_invalidate_and_cut() {
    struct State {
        mode: LineHeightMode,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mixed_style = TextStyle::new(12.0, 400.0).lh(20.0);
        let big = vec![Span::new(6, 9).size(24.0)];
        let tall_style = TextStyle::new(12.0, 400.0).lh(48.0);
        col()
            .key("root")
            .w(400.0)
            .items_start()
            .child(rich("small BIG", big.clone()).key("rel").font(mixed_style))
            .child(
                rich("small BIG", big.clone())
                    .key("abs")
                    .font(mixed_style)
                    .line_height_mode(LineHeightMode::Absolute),
            )
            .child(
                rich("small BIG", big.clone())
                    .key("fm")
                    .font(mixed_style)
                    .line_height_mode(LineHeightMode::FontMetrics),
            )
            .child(
                rich("small BIG", big.clone())
                    .key("top")
                    .font(mixed_style)
                    .line_height_mode(LineHeightMode::TopAligned),
            )
            .child(
                rich("small BIG", big.clone())
                    .key("span_top")
                    .font(mixed_style)
                    .span_style(SpanStyle::new(6, 9).line_height_mode(LineHeightMode::TopAligned)),
            )
            .child(
                text("compact")
                    .key("fm_floor")
                    .font(tall_style)
                    .line_height_mode(LineHeightMode::FontMetrics),
            )
            .child(
                rich("small BIG", big)
                    .key("dyn")
                    .font(mixed_style)
                    .line_height_mode(s.mode),
            )
    }

    let mut rt = Runtime::new(
        State { mode: LineHeightMode::Relative },
        view,
        (420.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let h = |rt: &Runtime<State>, k: &str| elem_by_key(rt, k).rect[3];
    let (h_rel, h_abs, h_fm, h_top, h_span_top) = (
        h(&rt, "rel"),
        h(&rt, "abs"),
        h(&rt, "fm"),
        h(&rt, "top"),
        h(&rt, "span_top"),
    );
    assert!(h_rel > h_abs + 8.0, "Relative {h_rel} should exceed Absolute {h_abs}");
    assert!(h_abs > h_top, "Absolute {h_abs} should exceed TopAligned {h_top}");
    assert!((h_top - 20.0).abs() <= 1.0, "TopAligned expected ~20, got {h_top}");
    assert!(h_fm > h_top && h_fm < h_rel, "FontMetrics {h_fm} out of ({h_top}, {h_rel})");
    assert!((h_span_top - 20.0).abs() <= 1.0, "span TopAligned expected ~20, got {h_span_top}");

    // FontMetrics skips the 48pt floor in both layout rect and ElementInfo::text_size.
    let fm_info = elem_by_key(&rt, "fm_floor");
    assert!(fm_info.rect[3] < 28.0, "fm_floor rect height={}", fm_info.rect[3]);
    assert!(
        (fm_info.text_size.unwrap()[1] - fm_info.rect[3]).abs() < 0.25,
        "text_size {:?} should match rect {:?}",
        fm_info.text_size,
        fm_info.rect
    );

    // TopAligned layout keeps distinct per-run glyph_run baselines.
    let top_layout = node_by_key(&rt, "top").text_layout.as_ref().unwrap().single().unwrap();
    let mut baselines = Vec::new();
    for line in top_layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(gr) = item {
                baselines.push(gr.baseline());
            }
        }
    }
    assert!(baselines.len() >= 2 && (baselines[0] - baselines[1]).abs() > 1.0, "{baselines:?}");

    // Dynamic mode change invalidates keep_epoch and updates layout height.
    let epoch_before = node_by_key(&rt, "dyn").epoch;
    assert!((h(&rt, "dyn") - h_rel).abs() < 0.25);
    rt.state.mode = LineHeightMode::TopAligned;
    rt.invalidate();
    rt.frame(0.016);
    assert_ne!(node_by_key(&rt, "dyn").epoch, epoch_before);
    assert!((elem_by_key(&rt, "dyn").target[3] - h_top).abs() < 0.25);
    rt.settle_all();
    rt.frame(0.0);
    assert!((h(&rt, "dyn") - h_top).abs() < 0.25);

    // `TextInput::cut` preserves paragraph `line_height_mode` across truncation.
    let tall_style = TextStyle::new(12.0, 400.0).lh(48.0);
    let trunc_el = text("compact text")
        .font(tall_style)
        .line_height_mode(LineHeightMode::FontMetrics)
        .truncate();
    let cut_in = trunc_el.text.as_ref().unwrap().as_text_input(1.0, false);
    let cut_l = rt.text.layout_cut(&cut_in, "comp…", &[], 1.0, None, parley::Alignment::Start, true);
    assert!(cut_l.height() < 28.0, "truncated FontMetrics height={}", cut_l.height());
}

#[test]
fn live_text_keeps_paragraph_mode_and_rejects_span_mode_and_exports_css() {
    struct State {
        live: LiveText,
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tall = TextStyle::new(12.0, 400.0).lh(48.0);
        col()
            .w(300.0)
            .items_start()
            .child(
                text("init")
                    .key("live_fm")
                    .font(tall)
                    .line_height_mode(LineHeightMode::FontMetrics)
                    .live_text(&s.live),
            )
            .child(
                text("hello")
                    .key("live_span_rejected")
                    .font(tall)
                    .span_line_height_mode(0..5, LineHeightMode::Absolute)
                    .live_text(&s.live),
            )
            .child(
                text_input(&s.edit, tall)
                    .key("input")
                    .span_line_height_mode(0..4, LineHeightMode::Absolute),
            )
    }

    let mut rt = Runtime::new(
        State {
            live: LiveText::new("init"),
            edit: TextEdit::new("edit"),
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Paragraph-level mode stays live across single-line ticks (must bypass plain fast-path).
    rt.state.live.set("next");
    rt.frame(0.016);
    let live_l = node_by_key(&rt, "live_fm").text_layout.as_ref().unwrap().single().unwrap();
    assert!(live_l.height() < 28.0, "live_text FontMetrics height={}", live_l.height());

    // Byte-indexed span_line_height_mode disables live_text and is ignored on text_input.
    assert!(node_by_key(&rt, "live_span_rejected").text.as_ref().unwrap().cold.live.is_none());
    assert!(node_by_key(&rt, "input").text.as_ref().unwrap().cold.span_styles.is_empty());

    // Web HTML/CSS export maps FontMetrics to `line-height: normal`.
    let nodes = rt.core().export_nodes();
    let fm_node = nodes.iter().find(|n| n.inner.contains("next")).expect("exported live_fm node");
    assert!(
        fm_node.decls.contains(&("line-height", "normal".into())),
        "expected line-height: normal, got {:?}",
        fm_node.decls
    );
}