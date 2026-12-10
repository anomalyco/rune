//! Headless Runtime tests for row baseline alignment (`El::items_baseline`, `El::set_items_baseline`,
//! `El::self_baseline`, `El::set_self_baseline`), leaf first-line baseline reporting, and `--tree`
//! `baseline` output (#4543).

use super::*;
use crate::color::Color;
use crate::el::{col, el, rich, row, text, text_input};
use crate::{Align, Env, LiveText, Span, TextEdit, TextStyle};

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key")
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .expect("element by key")
        .rect
}

/// First visual line's painted alphabetic baseline in window points for a text, rich text, or
/// text input node.
fn painted_first_baseline<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    let n = node_by_key(rt, key);
    let r = rect_of(rt, key);
    let spec = n.text_spec().expect("text spec");
    let flow = n.text_layout().expect("text layout").view();
    let s = rt.env.scale;
    let th = crate::runtime::commit::text_layout::text_height(spec, flow, s) / s;
    let ins = rt.tree.tables.node_inset(n);
    let oy = crate::runtime::commit::text_layout::text_y(spec, r[1] + ins[1], r[1] + r[3] - ins[3], th);
    let base_px = flow.first_baseline().expect("first line baseline");
    oy + base_px / s
}

fn tree_el<'a>(tree: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    tree["elements"]
        .as_array()
        .expect("elements array")
        .iter()
        .find(|e| e["key"].as_str() == Some(key))
        .expect("tree element by key")
}

#[test]
fn struct_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144);
}

#[test]
fn mixed_size_row_chip_and_nested_container_align_at_1x_and_2x() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let title_style = TextStyle::new(20.0, 600.0);
        let body_style = TextStyle::new(13.0, 500.0);
        let chip_bg = Color { r: 0.2, g: 0.2, b: 0.25, a: 1.0 };

        col()
            .size(640.0, 320.0)
            .padding(12.0)
            .gap(16.0)
            .child(
                row()
                    .key("baseline-row")
                    .items_baseline()
                    .gap(8.0)
                    .child(text("Heading").key("title").font(title_style))
                    .child(text("count 12").key("word").font(body_style))
                    .child(
                        row()
                            .key("chip")
                            .px(8.0)
                            .h(30.0)
                            .items_center()
                            .fill(chip_bg)
                            .child(text("Active").key("chip-text").font(body_style)),
                    )
                    .child(
                        row()
                            .key("nested-row")
                            .pt(6.0)
                            .child(
                                col()
                                    .key("nested-col")
                                    .pt(4.0)
                                    .child(text("Nested").key("nested-text").font(body_style))
                                    .child(text("Second line").font(body_style)),
                            ),
                    ),
            )
            .child(
                row()
                    .key("tall-chip-row")
                    .items_baseline()
                    .gap(8.0)
                    .child(text("Heading").key("tall-title").font(title_style))
                    .child(
                        row()
                            .key("tall-chip")
                            .px(10.0)
                            .h(44.0)
                            .items_center()
                            .fill(chip_bg)
                            .child(text("Tall").key("tall-chip-text").font(body_style)),
                    ),
            )
            .child(
                row()
                    .key("center-row")
                    .items_center()
                    .gap(8.0)
                    .child(text("Heading").key("center-title").font(title_style))
                    .child(text("count 12").key("center-word").font(body_style)),
            )
    }

    for scale in [1.0f32, 2.0] {
        let mut rt = Runtime::new((), view, (640.0, 320.0), Env::new(true, scale));
        rt.frame(0.0);

        let b_title = painted_first_baseline(&rt, "title");
        let b_word = painted_first_baseline(&rt, "word");
        let b_chip = painted_first_baseline(&rt, "chip-text");
        let b_nested = painted_first_baseline(&rt, "nested-text");

        assert!(
            (b_title - b_word).abs() <= 0.25,
            "scale={scale}: title={b_title} vs word={b_word}"
        );
        assert!(
            (b_title - b_chip).abs() <= 0.25,
            "scale={scale}: title={b_title} vs chip-text={b_chip}"
        );
        assert!(
            (b_title - b_nested).abs() <= 0.25,
            "scale={scale}: title={b_title} vs nested-text={b_nested}"
        );

        // Tall chip pushes the 20 pt title down so both baselines match.
        let b_tall_title = painted_first_baseline(&rt, "tall-title");
        let b_tall_chip = painted_first_baseline(&rt, "tall-chip-text");
        assert!(
            (b_tall_title - b_tall_chip).abs() <= 0.25,
            "scale={scale}: tall-title={b_tall_title} vs tall-chip-text={b_tall_chip}"
        );
        assert!(
            rect_of(&rt, "tall-title")[1] > rect_of(&rt, "tall-chip")[1],
            "scale={scale}: taller centered chip should push shorter title down"
        );

        // Baseline alignment actually differs from `items_center` for 20 pt vs 13 pt.
        let c_title = painted_first_baseline(&rt, "center-title");
        let c_word = painted_first_baseline(&rt, "center-word");
        assert!(
            (c_title - c_word).abs() > 0.5,
            "scale={scale}: expected items_center to leave 20 pt and 13 pt baselines offset ({c_title} vs {c_word})"
        );

        // `--tree` JSON emits matching resolved window-point baselines.
        let tree = crate::tooling::tree_json(&rt, 0.0);
        let jt = tree_el(&tree, "title")["baseline"].as_f64().expect("title baseline") as f32;
        let jw = tree_el(&tree, "word")["baseline"].as_f64().expect("word baseline") as f32;
        let jct = tree_el(&tree, "chip-text")["baseline"].as_f64().expect("chip-text baseline") as f32;
        assert!((jt - b_title).abs() <= 0.02, "scale={scale}: tree title={jt} vs painted={b_title}");
        assert!((jt - jw).abs() <= 0.02, "scale={scale}: tree title={jt} vs word={jw}");
        assert!((jt - jct).abs() <= 0.02, "scale={scale}: tree title={jt} vs chip-text={jct}");
        #[cfg(not(feature = "baseline-taffy"))]
        {
            let jc = tree_el(&tree, "chip")["baseline"].as_f64().expect("chip baseline") as f32;
            let jn = tree_el(&tree, "nested-row")["baseline"].as_f64().expect("nested-row baseline") as f32;
            assert!((jt - jc).abs() <= 0.02, "scale={scale}: tree title={jt} vs chip={jc}");
            assert!((jt - jn).abs() <= 0.02, "scale={scale}: tree title={jt} vs nested-row={jn}");
        }
    }
}

#[test]
fn rich_text_text_input_and_live_text_align_on_first_baseline() {
    struct State {
        single: TextEdit,
        multi: TextEdit,
        empty: TextEdit,
        live: LiveText,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let title_style = TextStyle::new(22.0, 600.0);
        let small = TextStyle::new(13.0, 400.0);
        let spans = vec![
            Span { size: Some(18.0), ..Span::new(0, 3) },
            Span::new(3, 8),
        ];
        row()
            .size(640.0, 120.0)
            .padding(8.0)
            .gap(8.0)
            .items_baseline()
            .child(text("Title").key("title").font(title_style))
            .child(rich("Bigsmall", spans).key("rich").font(small))
            .child(
                text_input(&s.single, small)
                    .single_line()
                    .key("single-in")
                    .w(90.0)
                    .h(32.0)
                    .px(6.0)
                    .align_y(Align::Center),
            )
            .child(
                text_input(&s.multi, small)
                    .key("multi-in")
                    .w(90.0)
                    .py(4.0)
                    .border(1.0, Color::WHITE),
            )
            .child(text_input(&s.empty, small).single_line().key("empty-in").w(60.0))
            .child(text("000").key("live").font(small).live_text(&s.live))
    }

    let state = State {
        single: TextEdit::new("hello"),
        multi: TextEdit::new("first\nsecond"),
        empty: TextEdit::new(""),
        live: LiveText::new("000"),
    };
    let mut rt = Runtime::new(state, view, (640.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Latch a live text placeholder and re-measure on a second commit.
    assert!(rt.state.live.set("999"));
    rt.frame(1.0 / 60.0);
    rt.set_viewport((620.0, 120.0), 1.0);
    rt.frame(2.0 / 60.0);

    let b_title = painted_first_baseline(&rt, "title");
    for key in ["rich", "single-in", "multi-in", "empty-in", "live"] {
        let b = painted_first_baseline(&rt, key);
        assert!(
            (b_title - b).abs() <= 0.25,
            "{key} baseline {b} drifted from title {b_title}"
        );
    }
}

#[test]
fn padded_bordered_and_align_y_leaf_updates_invalidate_baseline_cache() {
    fn view(align: &Align, _: &mut Cx<Align>) -> El {
        row()
            .size(400.0, 120.0)
            .padding(8.0)
            .gap(8.0)
            .items_baseline()
            .child(text("Title").key("title").font(TextStyle::new(20.0, 600.0)))
            .child(
                text("Padded")
                    .key("padded")
                    .font(TextStyle::new(13.0, 400.0))
                    .pt(7.0)
                    .pb(3.0)
                    .border(2.0, Color::WHITE),
            )
            .child(
                text("Boxed")
                    .key("boxed")
                    .font(TextStyle::new(13.0, 400.0))
                    .h(48.0)
                    .align_y(*align),
            )
    }

    let mut rt = Runtime::new(Align::Start, view, (400.0, 120.0), Env::new(true, 2.0));
    let mut title_ys = Vec::new();
    for align in [Align::Start, Align::Center, Align::End] {
        rt.update(|s, tx| {
            *s = align;
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let bt = painted_first_baseline(&rt, "title");
        let bp = painted_first_baseline(&rt, "padded");
        let bb = painted_first_baseline(&rt, "boxed");
        assert!((bt - bp).abs() <= 0.25, "align={align:?}: title={bt} vs padded={bp}");
        assert!((bt - bb).abs() <= 0.25, "align={align:?}: title={bt} vs boxed={bb}");
        title_ys.push(rect_of(&rt, "title")[1]);
    }
    assert!(
        title_ys[0] < title_ys[1] && title_ys[1] < title_ys[2],
        "changing align_y Start -> Center -> End must move title baseline downward: {title_ys:?}"
    );
}

#[test]
fn truncated_single_line_text_matches_untruncated_baseline() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(18.0, 500.0);
        row()
            .size(480.0, 80.0)
            .padding(8.0)
            .gap(12.0)
            .items_baseline()
            .child(text("Long heading title text").key("full").font(style))
            .child(text("Long heading title text").key("trunc").font(style).w(48.0).truncate())
    }

    for scale in [1.0f32, 2.0] {
        let mut rt = Runtime::new((), view, (480.0, 80.0), Env::new(true, scale));
        rt.frame(0.0);

        let full_n = node_by_key(&rt, "full");
        let trunc_n = node_by_key(&rt, "trunc");
        assert!(trunc_n.text_cut(&rt.tree.tables, scale), "scale={scale}: expected text to be truncated");
        assert_eq!(
            rt.commit.layout.first_baseline(full_n.taffy),
            rt.commit.layout.first_baseline(trunc_n.taffy),
            "scale={scale}: truncated leaf must report identical layout baseline"
        );
        let bf = painted_first_baseline(&rt, "full");
        let bt = painted_first_baseline(&rt, "trunc");
        assert!((bf - bt).abs() <= 0.25, "scale={scale}: full={bf} vs trunc={bt}");
    }
}

#[test]
fn self_baseline_overrides_opt_out_self_auto_and_setters() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let big = TextStyle::new(22.0, 600.0);
        let small = TextStyle::new(12.0, 400.0);
        let mut setter_row = row().key("setter-row").gap(8.0);
        setter_row.set_items_baseline();
        let mut setter_child = text("Small").key("setter-small").font(small);
        setter_child.set_self_baseline();

        col()
            .size(480.0, 240.0)
            .padding(8.0)
            .gap(12.0)
            .child(
                row()
                    .key("start-row")
                    .items_start()
                    .gap(8.0)
                    .child(text("Big").key("sb-big").font(big).self_baseline())
                    .child(text("Small").key("sb-small").font(small).self_baseline())
                    .child(text("Top").key("sb-top").font(small)),
            )
            .child(
                row()
                    .key("base-row")
                    .items_baseline()
                    .gap(8.0)
                    .child(text("Big").key("bo-big").font(big))
                    .child(text("Auto").key("bo-auto").font(small).self_start().self_auto())
                    .child(text("OptOut").key("bo-top").font(small).self_start()),
            )
            .child(
                setter_row
                    .child(text("Big").key("setter-big").font(big))
                    .child(setter_child),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Two `self_baseline` siblings inside `items_start` share a baseline; third stays at top.
    assert!((painted_first_baseline(&rt, "sb-big") - painted_first_baseline(&rt, "sb-small")).abs() <= 0.25);
    let r_row = rect_of(&rt, "start-row");
    assert!((rect_of(&rt, "sb-top")[1] - r_row[1]).abs() <= 0.01);
    assert!(rect_of(&rt, "sb-small")[1] > rect_of(&rt, "sb-top")[1]);

    // Inside `items_baseline`, `.self_start().self_auto()` rejoins baseline; `.self_start()` stays at top.
    assert!((painted_first_baseline(&rt, "bo-big") - painted_first_baseline(&rt, "bo-auto")).abs() <= 0.25);
    let b_row = rect_of(&rt, "base-row");
    assert!((rect_of(&rt, "bo-top")[1] - b_row[1]).abs() <= 0.01);
    assert!(rect_of(&rt, "bo-auto")[1] > rect_of(&rt, "bo-top")[1]);

    // In-place setters `set_items_baseline` / `set_self_baseline` work identically.
    assert!((painted_first_baseline(&rt, "setter-big") - painted_first_baseline(&rt, "setter-small")).abs() <= 0.25);
}

#[test]
fn non_baseline_rows_unchanged_and_no_text_falls_back_to_bottom_edge() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let big = TextStyle::new(20.0, 600.0);
        let small = TextStyle::new(13.0, 500.0);
        col()
            .size(400.0, 280.0)
            .gap(10.0)
            .child(
                row()
                    .key("r-start")
                    .h(40.0)
                    .items_start()
                    .child(text("A").key("st-a").font(big))
                    .child(text("b").key("st-b").font(small)),
            )
            .child(
                row()
                    .key("r-center")
                    .h(40.0)
                    .items_center()
                    .child(text("A").key("ct-a").font(big))
                    .child(text("b").key("ct-b").font(small)),
            )
            .child(
                row()
                    .key("boxes-base")
                    .items_baseline()
                    .gap(6.0)
                    .child(el().key("bb-short").size(24.0, 14.0))
                    .child(el().key("bb-tall").size(24.0, 38.0)),
            )
            .child(
                row()
                    .key("boxes-end")
                    .items_end()
                    .gap(6.0)
                    .child(el().key("be-short").size(24.0, 14.0))
                    .child(el().key("be-tall").size(24.0, 38.0)),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // `items_start` keeps both children flush to row top.
    let rs = rect_of(&rt, "r-start");
    assert!((rect_of(&rt, "st-a")[1] - rs[1]).abs() <= 0.01);
    assert!((rect_of(&rt, "st-b")[1] - rs[1]).abs() <= 0.01);

    // `items_center` keeps both children vertically centered in the 40 pt row.
    let rc = rect_of(&rt, "r-center");
    for k in ["ct-a", "ct-b"] {
        let r = rect_of(&rt, k);
        let expected_y = rc[1] + (rc[3] - r[3]) * 0.5;
        assert!((r[1] - expected_y).abs() <= 0.01, "{k}: y={} expected={expected_y}", r[1]);
    }

    // Elements with no text align on their bottom edges identically to `items_end`.
    let rbb = rect_of(&rt, "boxes-base");
    let rbe = rect_of(&rt, "boxes-end");
    let bbs = rect_of(&rt, "bb-short");
    let bbt = rect_of(&rt, "bb-tall");
    let bes = rect_of(&rt, "be-short");
    let bet = rect_of(&rt, "be-tall");
    assert!(((bbs[1] + bbs[3]) - (bbt[1] + bbt[3])).abs() <= 0.01);
    assert!(((bbs[1] - rbb[1]) - (bes[1] - rbe[1])).abs() <= 0.01);
    assert!(((bbt[1] - rbb[1]) - (bet[1] - rbe[1])).abs() <= 0.01);

    // Plain non-text leaves omit `baseline` from `--tree`.
    let tree = crate::tooling::tree_json(&rt, 0.0);
    assert!(tree_el(&tree, "bb-short").get("baseline").is_none());
}

#[test]
fn system_text_scale_and_mixed_scripts_stay_baseline_aligned_and_secure_omits_tree_baseline() {
    fn view(secret: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
        let ts = cx.system_text_scale();
        col()
            .size(560.0, 200.0)
            .padding(8.0)
            .gap(12.0)
            .child(
                row()
                    .items_baseline()
                    .gap(8.0)
                    .child(text("Title").key("latin").font(TextStyle::new(20.0 * ts, 600.0)))
                    .child(text("日本語").key("cjk").font(TextStyle::new(13.0 * ts, 500.0)))
                    .child(text("العربية").key("arabic").font(TextStyle::new(13.0 * ts, 500.0))),
            )
            .child(
                row()
                    .items_baseline()
                    .gap(8.0)
                    .child(text("secret-value").key("sec-text").font(TextStyle::new(14.0, 400.0)).secure())
                    .child(text_input(secret, TextStyle::new(14.0, 400.0)).single_line().key("sec-in").w(80.0)),
            )
    }

    let secret = TextEdit::new("hunter2").secure();
    let mut rt = Runtime::new(secret, view, (560.0, 200.0), Env::new(true, 1.0));
    for ts in [1.0f32, 1.3, 1.6] {
        rt.set_system_text_scale(ts);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let bl = painted_first_baseline(&rt, "latin");
        let bc = painted_first_baseline(&rt, "cjk");
        let ba = painted_first_baseline(&rt, "arabic");
        assert!((bl - bc).abs() <= 0.5, "ts={ts}: latin={bl} vs cjk={bc}");
        assert!((bl - ba).abs() <= 0.5, "ts={ts}: latin={bl} vs arabic={ba}");
    }

    let tree = crate::tooling::tree_json(&rt, 0.0);
    assert!(tree_el(&tree, "sec-text").get("baseline").is_none());
    assert!(tree_el(&tree, "sec-in").get("baseline").is_none());
}