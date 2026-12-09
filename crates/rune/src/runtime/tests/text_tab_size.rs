//! Headless Runtime tests for `El::mono_tab_columns` / `El::set_mono_tab_columns` (issue #3586).

use std::num::NonZeroU8;

use super::*;
use crate::color::Color;
use crate::el::{col, text, text_input};
use crate::{Family, LiveText, OpticalSize, TextEdit, TextHighlight, TextStyle};

fn nz(n: u8) -> NonZeroU8 {
    NonZeroU8::new(n).expect("non-zero tab columns")
}

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key")
}

#[test]
fn text_style_literal_construction_remains_unchanged() {
    // Compile-time guard: `TextStyle` is literal-built by apps (`AGENTS.md`).
    let s = TextStyle {
        size: 13.0,
        weight: 400.0,
        family: Family::Mono,
        line_height: 18.0,
        tracking: 0.0,
        variations: "",
        features: "",
        optical_size: OpticalSize::Auto,
        italic: false,
    };
    assert_eq!(s.family, Family::Mono);
}

#[test]
fn mono_tab_columns_builder_avoids_cold_alloc_for_default_and_clears_shape_key() {
    let default_el = text("\tlet x = 1;").mono_tab_columns(crate::text::DEFAULT_MONO_TAB_COLUMNS);
    assert!(
        default_el.text.as_ref().unwrap().cold.is_empty(),
        "default tab width (4) must not allocate TextCold on plain text"
    );

    let mut el = text("\tlet x = 1;");
    el.text.as_mut().unwrap().key_shape(1.0);
    assert!(el.text.as_ref().unwrap().shape().is_some());

    // Setting the already-active default keeps the cached shape key.
    el.set_mono_tab_columns(nz(4));
    assert!(el.text.as_ref().unwrap().shape().is_some());

    // Changing to 2 allocates cold state and drops the stale shape key.
    el.set_mono_tab_columns(nz(2));
    let spec = el.text.as_ref().unwrap();
    assert_eq!(spec.cold.mono_tab_columns, nz(2));
    assert!(spec.shape().is_none());

    // Re-key and reset back to 4; shape key drops again.
    el.text.as_mut().unwrap().key_shape(1.0);
    el.set_mono_tab_columns(nz(4));
    assert_eq!(el.text.as_ref().unwrap().cold.mono_tab_columns, nz(4));
    assert!(el.text.as_ref().unwrap().shape().is_none());
}

#[test]
fn el_mono_tab_columns_measures_highlights_copies_and_exposes_raw_tabs_in_a11y() {
    const SRC: &str = "\tlet\tx = 1;";
    let x_byte = SRC.find('x').unwrap();
    let style = TextStyle::new(14.0, 400.0).family(Family::Mono);

    struct State {
        tabs: NonZeroU8,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
        let x_byte = SRC.find('x').unwrap();
        let hl = TextHighlight::new(x_byte..x_byte + 1, Color::WHITE);
        col()
            .key("root")
            .w(600.0)
            .items_start()
            .child(text(SRC).key("t1").font(style).mono_tab_columns(nz(1)).selectable(true).text_highlight(hl.clone()))
            .child(text(SRC).key("t2").font(style).mono_tab_columns(nz(2)).selectable(true).text_highlight(hl.clone()))
            .child(text(SRC).key("t4").font(style).selectable(true).text_highlight(hl.clone()))
            .child(text(SRC).key("t8").font(style).mono_tab_columns(nz(8)).selectable(true).text_highlight(hl.clone()))
            .child(text("  let x = 1;").key("ref2").font(style))
            .child(text("    let x = 1;").key("ref4").font(style))
            .child(text("        let     x = 1;").key("ref8").font(style))
            .child(text(SRC).key("dyn").font(style).mono_tab_columns(s.tabs))
    }

    let mut rt = Runtime::new(State { tabs: nz(4) }, view, (640.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let w = |rt: &Runtime<State>, k: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(k))
            .expect("element by key")
            .rect[2]
    };
    let (w1, w2, w4, w8) = (w(&rt, "t1"), w(&rt, "t2"), w(&rt, "t4"), w(&rt, "t8"));
    assert!(w1 < w2 && w2 < w4 && w4 < w8, "widths must strictly increase: {w1}, {w2}, {w4}, {w8}");
    assert!((w2 - w(&rt, "ref2")).abs() < 0.75, "tab=2 width {w2} != spaced {}", w(&rt, "ref2"));
    assert!((w4 - w(&rt, "ref4")).abs() < 0.75, "tab=4 width {w4} != spaced {}", w(&rt, "ref4"));
    assert!((w8 - w(&rt, "ref8")).abs() < 0.75, "tab=8 width {w8} != spaced {}", w(&rt, "ref8"));

    // Highlight byte offsets stay on authored bytes and shift geometrically with tab width.
    let x_pos = |k: &str| {
        let layout = node_by_key(&rt, k).text_layout.as_ref().unwrap().single().unwrap();
        let boxes = crate::text::range_boxes(layout, x_byte, x_byte + 1, false);
        assert_eq!(boxes.len(), 1);
        boxes[0].0.x0 as f32
    };
    let (x2, x4, x8) = (x_pos("t2"), x_pos("t4"), x_pos("t8"));
    assert!(x2 < x4 && x4 < x8, "'x' highlight rect must move right with tab size: {x2}, {x4}, {x8}");

    // Authored content and copy slice keep raw `\t` intact.
    for key in ["t1", "t2", "t4", "t8"] {
        let spec = node_by_key(&rt, key).text.as_ref().unwrap();
        assert_eq!(spec.content, SRC);
        assert_eq!(spec.copy_slice(0, spec.content.len() as u32).as_deref(), Some(SRC));
        assert_eq!(spec.cold.highlights[0].start as usize, x_byte);
        assert_eq!(spec.cold.highlights[0].end as usize, x_byte + 1);
    }

    // Accessibility tree labels preserve raw `\t` verbatim.
    let tree = rt.accessibility_tree();
    let raw_tab_labels = tree
        .nodes
        .iter()
        .filter_map(|(_, n)| (n.role() == accesskit::Role::Label).then(|| n.value()).flatten())
        .filter(|&v| v == SRC)
        .count();
    assert!(raw_tab_labels >= 5, "a11y labels must preserve raw tabs: count={raw_tab_labels}");

    // Changing `mono_tab_columns` invalidates `keep_epoch` and updates rendered width.
    let epoch_before = node_by_key(&rt, "dyn").epoch;
    let width_before = w(&rt, "dyn");
    assert!((width_before - w4).abs() < 0.25);
    rt.state.tabs = nz(2);
    rt.invalidate();
    rt.frame(0.016);
    assert_ne!(node_by_key(&rt, "dyn").epoch, epoch_before, "epoch must bump when mono_tab_columns changes");
    let target_w = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("dyn"))
        .expect("element by key")
        .target[2];
    assert!((target_w - w2).abs() < 0.25, "updated target width {target_w} != tab=2 width {w2}");
    rt.settle_all();
    rt.frame(0.0);
    assert!((w(&rt, "dyn") - w2).abs() < 0.25, "updated width {} != tab=2 width {w2}", w(&rt, "dyn"));

    // Verify `TextInput::cut` preserves `mono_tab_columns` on truncated text.
    let trunc_el = text(SRC).font(style).mono_tab_columns(nz(8)).truncate();
    let trunc_spec = trunc_el.text.as_ref().unwrap();
    let cut_input = trunc_spec.as_text_input(1.0, false);
    let cut_layout = rt.text.layout_cut(&cut_input, "\tlet", &[], 1.0, None, parley::Alignment::Start, true);
    let ref_layout = rt.text.layout_rich("        let", &[], style, 1.0, None);
    assert!((cut_layout.full_width() - ref_layout.full_width()).abs() < 0.5);
}

#[test]
fn live_text_and_text_input_preserve_custom_mono_tab_columns() {
    struct State {
        live: LiveText,
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).family(Family::Mono);
        col()
            .size(400.0, 120.0)
            .items_start()
            .child(
                text("\tinit")
                    .key("live")
                    .font(style)
                    .mono_tab_columns(nz(2))
                    .live_text(&s.live),
            )
            .child(
                text_input(&s.edit, style)
                    .key("field")
                    .w(300.0)
                    .wrap()
                    .mono_tab_columns(nz(2)),
            )
            .child(text("  next").key("ref_live").font(style))
    }

    let mut rt = Runtime::new(
        State {
            live: LiveText::new("\tinit"),
            edit: TextEdit::new("\tline1\n\tline2".to_string()),
        },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Tick live text; single-line live fast-path must not drop custom `mono_tab_columns`.
    rt.state.live.set("\tnext");
    rt.frame(0.016);
    let live_layout = node_by_key(&rt, "live").text_layout.as_ref().unwrap().single().unwrap();
    let ref_layout = node_by_key(&rt, "ref_live").text_layout.as_ref().unwrap().single().unwrap();
    assert!(
        (live_layout.full_width() - ref_layout.full_width()).abs() < 0.75,
        "live_text width {} != 2-space ref {}",
        live_layout.full_width(),
        ref_layout.full_width()
    );

    // Multi-line `text_input` keeps raw `\t` and positions byte 1 at 2 spaces, not 4.
    let field_node = node_by_key(&rt, "field");
    assert_eq!(field_node.text.as_ref().unwrap().display_str(field_node.input.as_deref()), "\tline1\n\tline2");
    let field_x = field_node
        .text_layout
        .as_ref()
        .unwrap()
        .view()
        .caret(1, parley::Affinity::Downstream, 1.0)
        .x0 as f32;
    let two_spaces_x = rt
        .text
        .layout_rich("  ", &[], TextStyle::new(14.0, 400.0).family(Family::Mono), 1.0, None)
        .full_width();
    assert!(
        (field_x - two_spaces_x).abs() < 0.75,
        "text_input tab=2 caret x {field_x} != 2-space width {two_spaces_x}"
    );
}
