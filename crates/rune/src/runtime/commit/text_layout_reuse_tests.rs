use std::borrow::Cow;
use std::rc::Rc;

use crate::text::{ColumnPolicy, InlineBox, Run, TextColumns, TextLayout};
use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, memo, row, text, text_input};

use super::relayout::take_lay_out_text_calls;
use super::{MRect, can_keep_reused_text_layout, seq_columns_height_changed};
use crate::runtime::tracks;
use crate::runtime::types::Node;

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

#[derive(Debug, PartialEq)]
struct TextSnapshot {
    local: [u32; 4],
    target: [u32; 4],
    inset: [u32; 4],
    elided: Option<(usize, usize, usize)>,
    lines: usize,
    width_bits: u32,
    full_width_bits: u32,
    height_bits: u32,
}

fn snapshot_node(nodes: &[Node], n: &Node, geom: crate::runtime::types::NodeGeom<'_>) -> TextSnapshot {
    let (lines, width_bits, full_width_bits, height_bits) = match n.text_layout() {
        Some(l) => {
            let v = l.view();
            let lines = match l {
                TextLayout::Single(s) => s.len(),
                TextLayout::Columns(c) => c.layout.len(),
                TextLayout::Paragraphs(p) => p.paragraphs.len(),
                TextLayout::Custom(c) => c.measured.lines.len(),
            };
            (lines, v.width().to_bits(), v.full_width().to_bits(), v.height().to_bits())
        }
        None => (0, 0, 0, 0),
    };
    let idx = nodes.iter().position(|x| std::ptr::eq(x, n)).unwrap();
    TextSnapshot {
        local: { let l = geom.local_of(nodes, n); [l.x.to_bits(), l.y.to_bits(), l.w.to_bits(), l.h.to_bits()] },
        target: geom.target(nodes, idx).map(f32::to_bits),
        inset: geom.inset(n).map(f32::to_bits),
        elided: n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)),
        lines,
        width_bits,
        full_width_bits,
        height_bits,
    }
}

fn assert_matches_fresh<S: Clone + 'static>(
    actual: &Runtime<S>,
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    viewport: (f32, f32),
    env: Env,
    keys: &[String],
) {
    let mut fresh = Runtime::new(state, view, viewport, env);
    fresh.frame(0.0);
    for key in keys {
        let a = snapshot_node(&actual.tree.nodes, node_by_key(actual, key), actual.geom());
        let b = snapshot_node(&fresh.tree.nodes, node_by_key(&fresh, key), fresh.geom());
        assert_eq!(a, b, "node {key:?} diverged from fresh uncached layout");
    }
}

#[test]
fn streaming_sibling_update_preserves_reused_text_layouts_and_skips_lay_out_text() {
    const ROWS: usize = 20;

    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = memo("rows", 1u32, || {
            let mut list = col().key("list").w_full().gap(4.0);
            for i in 0..ROWS {
                list = list.child(
                    col()
                        .key(format!("row_{i}"))
                        .w_full()
                        .gap(2.0)
                        .child(text(format!("Heading {i}")).key(format!("plain_{i}")))
                        .child(
                            text(format!(
                                "Row {i}: a wrapped paragraph with enough words to break across multiple lines inside the column."
                            ))
                            .key(format!("wrap_{i}"))
                            .w_full()
                            .wrap(),
                        )
                        .child(
                            text(format!(
                                "Row {i}: truncated single-line label that definitely overflows a narrow box width"
                            ))
                            .key(format!("trunc_{i}"))
                            .w(120.0)
                            .truncate(),
                        )
                        .child(
                            text(format!(
                                "Row {i}: clamped paragraph with plenty of words so max_lines(2) always produces an ellipsis cut on the second line."
                            ))
                            .key(format!("clamp_{i}"))
                            .w(160.0)
                            .wrap()
                            .max_lines(2),
                        )
                        .child(
                            text(format!("line {i}a\nline {i}b\nline {i}c"))
                                .key(format!("para_{i}"))
                                .font(TextStyle::new(12.0, 400.0).mono())
                                .w_full()
                                .wrap()
                                .by_line(),
                        ),
                );
            }
            list
        });

        col()
            .key("root")
            .w_full()
            .padding(8.0)
            .gap(6.0)
            .child(rows)
            .child(text(format!("Streaming token #{}", s.tick)).key("stream").w_full().wrap())
    }

    let viewport = (420.0, 900.0);
    let env = Env::new(true, 2.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, viewport, env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let mut memo_keys = Vec::with_capacity(ROWS * 5);
    for i in 0..ROWS {
        memo_keys.extend([
            format!("plain_{i}"),
            format!("wrap_{i}"),
            format!("trunc_{i}"),
            format!("clamp_{i}"),
            format!("para_{i}"),
        ]);
    }

    let before: Vec<(usize, Option<(usize, usize, usize)>, u32, u64, TextSnapshot)> = memo_keys
        .iter()
        .map(|k| {
            let n = node_by_key(&rt, k);
            let addr = n.text_layout().expect("initial layout").address();
            let elided = n.elided.map(|e| (e.head, e.tail, e.ellipsis_len));
            (addr, elided, n.epoch, n.text_epoch(), snapshot_node(&rt.tree.nodes, n, rt.geom()))
        })
        .collect();
    assert!(node_by_key(&rt, "trunc_0").elided.is_some());
    assert!(node_by_key(&rt, "clamp_0").elided.is_some());
    let trunc0_before = node_by_key(&rt, "trunc_0").text_layout().unwrap().single().unwrap().clone();
    let wrap0_before = node_by_key(&rt, "wrap_0").text_layout().unwrap().single().unwrap().clone();

    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_lay_out_text_calls(), 0, "reused rows and the Taffy-measured wrapped streaming sibling should skip lay_out_text");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(Rc::ptr_eq(node_by_key(&rt, "trunc_0").text_layout().unwrap().single().unwrap(), &trunc0_before));
    assert!(Rc::ptr_eq(node_by_key(&rt, "wrap_0").text_layout().unwrap().single().unwrap(), &wrap0_before));

    for (k, (addr, elided, epoch, text_epoch, snap)) in memo_keys.iter().zip(&before) {
        let n = node_by_key(&rt, k);
        assert_eq!(n.text_layout().unwrap().address(), *addr, "{k} must preserve text_layout pointer");
        assert_eq!(n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)), *elided, "{k} must preserve elided");
        assert_eq!(n.epoch, *epoch, "{k} must preserve PaintKeep epoch");
        assert_eq!(n.text_epoch(), *text_epoch, "{k} must preserve text_epoch");
        assert_eq!(snapshot_node(&rt.tree.nodes, n, rt.geom()), *snap, "{k} geometry must stay identical");
    }

    let mut all_keys = memo_keys;
    all_keys.push("stream".to_owned());
    assert_matches_fresh(&rt, State { tick: 1 }, view, viewport, env, &all_keys);
}

#[test]
fn window_resize_invalidates_reused_wrapped_and_elided_text_and_rebreaks_in_place() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = memo("body", 1u32, || {
            col()
                .key("body")
                .w_full()
                .gap(4.0)
                .child(text("Fixed label").key("fixed"))
                .child(
                    text("A long wrapped paragraph that changes line count whenever the viewport narrows or widens across resizes.")
                        .key("wrapped")
                        .w_full()
                        .wrap(),
                )
                .child(
                    text("A single-line title that fits when wide and truncates with an ellipsis when narrow")
                        .key("trunc")
                        .w_full()
                        .truncate(),
                )
                .child(
                    text("A multi-line clamped description that fits comfortably in two lines when wide but must clamp with an ellipsis when the viewport shrinks.")
                        .key("clamped")
                        .w_full()
                        .wrap()
                        .max_lines(2),
                )
        });
        col()
            .key("root")
            .w_full()
            .padding(8.0)
            .gap(4.0)
            .child(body)
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let env = Env::new(true, 2.0);
    let keys: Vec<String> = ["fixed", "wrapped", "trunc", "clamped", "tick"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut rt = Runtime::new(State { tick: 0 }, view, (760.0, 500.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let fixed_rc = node_by_key(&rt, "fixed").text_layout().unwrap().single().unwrap().clone();
    let wrapped_ptr_before = Rc::as_ptr(node_by_key(&rt, "wrapped").text_layout().unwrap().single().unwrap());
    let wide_lines = node_by_key(&rt, "wrapped").text_layout().unwrap().single().unwrap().len();
    assert!(node_by_key(&rt, "trunc").elided.is_none());

    // 1. Pure Relayout resize (narrowing 760 -> 200).
    rt.set_viewport((200.0, 500.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let wrapped_narrow = node_by_key(&rt, "wrapped").text_layout().unwrap().single().unwrap();
    assert_eq!(Rc::as_ptr(wrapped_narrow), wrapped_ptr_before, "wrapped paragraph should re-break in place on resize");
    assert!(wrapped_narrow.len() > wide_lines);
    assert!(Rc::ptr_eq(node_by_key(&rt, "fixed").text_layout().unwrap().single().unwrap(), &fixed_rc));
    assert!(node_by_key(&rt, "trunc").elided.is_some());
    assert!(node_by_key(&rt, "clamped").elided.is_some());
    assert_matches_fresh(&rt, State { tick: 0 }, view, (200.0, 500.0), env, &keys);

    // 2. Rebuild + resize simultaneously (widening 200 -> 760 while memo is reused).
    rt.set_viewport((760.0, 500.0), 2.0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(node_by_key(&rt, "trunc").elided.is_none());
    assert!(node_by_key(&rt, "clamped").elided.is_none());
    assert_matches_fresh(&rt, State { tick: 1 }, view, (760.0, 500.0), env, &keys);
}

#[test]
fn fast_pathed_layout_survives_rest_and_rebreaks_in_place_on_resize() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let body = memo("para", 1u32, || {
            text("A memoized wrapped paragraph whose shaped layout must survive idle rest after fast-path sibling ticks.")
                .w_full()
                .wrap()
        });
        col()
            .key("root")
            .w_full()
            .padding(8.0)
            .gap(4.0)
            .child(body)
            .child(text(format!("token {}", s.tick)).key("stream"))
    }

    let env = Env::new(true, 2.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, (720.0, 320.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Record raw pointer only (do NOT clone the Rc, so strong_count stays accurate across rest).
    let para_ptr0 = Rc::as_ptr(node_by_key(&rt, "para").text_layout().unwrap().single().unwrap());
    let lines0 = node_by_key(&rt, "para").text_layout().unwrap().single().unwrap().len();

    // Commit 1: streaming sibling tick fast-paths `para` past `lay_out_text` and single-line
    // `stream` keeps its Taffy-measured layout, then window rests.
    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_lay_out_text_calls(), 0);
    assert_eq!(Rc::as_ptr(node_by_key(&rt, "para").text_layout().unwrap().single().unwrap()), para_ptr0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    rt.rest();

    // Post-rest narrow resize must re-break `para` in place with zero reshapes and zero PaintKeep mismatches.
    let shaped_before = rt.text.shaped;
    rt.set_viewport((200.0, 320.0), 2.0);
    rt.frame(2.0 / 60.0);
    let para_after = node_by_key(&rt, "para").text_layout().unwrap().single().unwrap();
    assert_eq!(rt.text.shaped, shaped_before, "post-rest resize must not reshape fast-pathed memo layout");
    assert_eq!(Rc::as_ptr(para_after), para_ptr0, "post-rest resize must re-break in place");
    assert!(para_after.len() > lines0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn scale_change_invalidates_reused_text_layouts_identically_to_uncached() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = memo("card", 1u32, || {
            col()
                .key("card")
                .w(220.0)
                .gap(4.0)
                .child(text("Scale-sensitive wrapped paragraph with multiple words.").key("wrap").w_full().wrap())
                .child(text("Single line text that truncates cleanly at 220pt width with extra trailing words").key("trunc").w_full().truncate())
        });
        col()
            .key("root")
            .w_full()
            .child(card)
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let viewport = (400.0, 300.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, viewport, Env::new(true, 1.0));
    rt.frame(0.0);
    let old_wrap = node_by_key(&rt, "wrap").text_layout().unwrap().clone();
    let old_trunc = node_by_key(&rt, "trunc").text_layout().unwrap().clone();

    rt.set_viewport(viewport, 2.0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);

    assert_ne!(node_by_key(&rt, "wrap").text_layout().unwrap().address(), old_wrap.address());
    assert_ne!(node_by_key(&rt, "trunc").text_layout().unwrap().address(), old_trunc.address());
    assert_eq!(node_by_key(&rt, "wrap").text_spec().unwrap().shape().map(|s| s.0), Some(2.0_f32.to_bits()));

    let keys = vec!["wrap".to_owned(), "trunc".to_owned(), "tick".to_owned()];
    assert_matches_fresh(&rt, State { tick: 1 }, view, viewport, Env::new(true, 2.0), &keys);
}

#[test]
fn text_epoch_bump_invalidates_reused_memo_text_and_bumps_paint_epoch() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let block = memo("block", 1u32, || {
            col()
                .key("block")
                .w(240.0)
                .gap(4.0)
                .child(text("Static memo heading").key("heading"))
                .child(text("Wrapped memo paragraph with multiple words to lay out.").key("para").w_full().wrap())
        });
        col()
            .key("root")
            .w_full()
            .child(block)
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let viewport = (400.0, 300.0);
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, viewport, env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let epoch0 = rt.text.text_epoch();
    let head0 = (node_by_key(&rt, "heading").text_layout().unwrap().clone(), node_by_key(&rt, "heading").epoch);
    let para0 = (node_by_key(&rt, "para").text_layout().unwrap().clone(), node_by_key(&rt, "para").epoch);

    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);

    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let head1 = node_by_key(&rt, "heading");
    let para1 = node_by_key(&rt, "para");
    assert_eq!(head1.text_epoch(), epoch1);
    assert_eq!(para1.text_epoch(), epoch1);
    assert_ne!(head1.text_layout().unwrap().address(), head0.0.address());
    assert_ne!(para1.text_layout().unwrap().address(), para0.0.address());
    assert_ne!(head1.epoch, head0.1);
    assert_ne!(para1.epoch, para0.1);

    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn global_set_language_invalidates_reused_memo_han_label_on_non_text_sibling_update() {
    // Scope language changes to this thread so `solve()` -> `sync_external_fonts()` ->
    // `follow_language()` is tested without mutating process-wide language state on other threads.
    let lang = crate::text::ThreadLanguageGuard::new();

    #[derive(Clone)]
    struct State {
        spacer_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let han = memo("han_label", 1u32, || text("\u{6F22}\u{5B57}"));
        col()
            .key("root")
            .w_full()
            .child(el().key("non_text_sib").size(40.0, s.spacer_h))
            .child(han)
    }

    let mut rt = Runtime::new(State { spacer_h: 10.0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let epoch0 = rt.text.text_epoch();
    let han0 = (node_by_key(&rt, "han_label").text_layout().unwrap().clone(), node_by_key(&rt, "han_label").epoch);
    assert_eq!(node_by_key(&rt, "han_label").text_epoch(), epoch0);

    // Change language externally without calling per-instance `set_language` or touching any text node.
    lang.set(Some("ja"));

    // Only a non-text sibling changes: `solve()` must sync external language before checking text_epoch.
    rt.update(|s, _| s.spacer_h = 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0, "external set_language must advance text_epoch via sync_external_fonts");
    let han1 = node_by_key(&rt, "han_label");
    assert_eq!(han1.text_epoch(), epoch1);
    assert_ne!(han1.text_layout().unwrap().address(), han0.0.address(), "memoized Han label must re-shape");
    assert_ne!(han1.epoch, han0.1, "memoized Han label must bump PaintKeep epoch");
}

#[test]
fn inline_and_trailing_children_reposition_when_preserved_text_shifts_vertically() {
    #[derive(Clone)]
    struct State {
        header_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rich_memo = memo("rich", 1u32, || {
            col()
                .key("rich_box")
                .w_full()
                .gap(6.0)
                .child(
                    text("Status  ready for shipping with badge")
                        .key("with_inline")
                        .w_full()
                        .wrap()
                        .inline(7, InlineBox::new(28.0, 14.0), el().key("inline_badge").size(28.0, 14.0)),
                )
                .child(
                    text("Message body ending with a trailing timestamp")
                        .key("with_trailing")
                        .w_full()
                        .wrap()
                        .trailing_on_last_line(6.0, text("12:34").key("trailing_label")),
                )
                .child(
                    text("Prefix   long suffix that gets truncated when the viewport narrows significantly")
                        .key("elided_inline_parent")
                        .w_full()
                        .truncate()
                        .inline(32, InlineBox::new(20.0, 12.0), el().key("elided_badge").size(20.0, 12.0)),
                )
        });

        col()
            .key("root")
            .w_full()
            .padding(8.0)
            .gap(4.0)
            .child(el().key("spacer").size(100.0, s.header_h))
            .child(rich_memo)
    }

    let env = Env::new(true, 2.0);
    let keys: Vec<String> = [
        "with_inline",
        "inline_badge",
        "with_trailing",
        "trailing_label",
        "elided_inline_parent",
        "elided_badge",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let mut rt = Runtime::new(State { header_h: 20.0 }, view, (440.0, 400.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let inline_rc = node_by_key(&rt, "with_inline").text_layout().unwrap().single().unwrap().clone();
    let trailing_rc = node_by_key(&rt, "with_trailing").text_layout().unwrap().single().unwrap().clone();
    let y_of = |rt: &Runtime<State>, k: &str| rt.node_target(rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(k)).unwrap())[1];
    let badge_y0 = y_of(&rt, "inline_badge");
    let trail_y0 = y_of(&rt, "trailing_label");

    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.header_h = 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_lay_out_text_calls(), 0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(Rc::ptr_eq(node_by_key(&rt, "with_inline").text_layout().unwrap().single().unwrap(), &inline_rc));
    assert!(Rc::ptr_eq(node_by_key(&rt, "with_trailing").text_layout().unwrap().single().unwrap(), &trailing_rc));
    assert!((y_of(&rt, "inline_badge") - (badge_y0 + 40.0)).abs() < 0.1);
    assert!((y_of(&rt, "trailing_label") - (trail_y0 + 40.0)).abs() < 0.1);
    assert_matches_fresh(&rt, State { header_h: 60.0 }, view, (440.0, 400.0), env, &keys);

    rt.set_viewport((120.0, 400.0), 2.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let badge_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("elided_badge")).unwrap();
    assert!(super::inline::is_elided_inline_child(&rt.core().tree.nodes, rt.core().geom(), badge_idx));
    assert_matches_fresh(&rt, State { header_h: 60.0 }, view, (120.0, 400.0), env, &keys);

    rt.set_viewport((440.0, 400.0), 2.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let badge_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("elided_badge")).unwrap();
    assert!(!super::inline::is_elided_inline_child(&rt.core().tree.nodes, rt.core().geom(), badge_idx));
    assert_matches_fresh(&rt, State { header_h: 60.0 }, view, (440.0, 400.0), env, &keys);
}

#[test]
fn by_line_paragraphs_and_line_widgets_resize_and_shift_cleanly() {
    // 1. Memoized `by_line` text keeps its `ParagraphLayout` across vertical shifts and
    //    re-breaks cleanly when narrowed.
    {
        #[derive(Clone)]
        struct State {
            header_h: f32,
        }

        fn view(s: &State, _: &mut Cx<State>) -> El {
            let doc = memo("doc", 1u32, || {
                text("first long wrapped line inside a by_line block with enough words to wrap\nsecond line after break")
                    .font(TextStyle::new(13.0, 400.0).mono())
                    .w_full()
                    .wrap()
                    .by_line()
            });
            col()
                .key("root")
                .w_full()
                .padding(8.0)
                .gap(4.0)
                .child(el().key("hdr").size(40.0, s.header_h))
                .child(doc)
        }

        let env = Env::new(true, 1.0);
        let keys = vec!["doc".to_owned()];
        let mut rt = Runtime::new(State { header_h: 12.0 }, view, (480.0, 320.0), env);
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);

        let doc_addr0 = node_by_key(&rt, "doc").text_layout().unwrap().address();

        let _ = take_lay_out_text_calls();
        rt.update(|s, _| s.header_h = 44.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(take_lay_out_text_calls(), 0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert_eq!(node_by_key(&rt, "doc").text_layout().unwrap().address(), doc_addr0);
        assert_matches_fresh(&rt, State { header_h: 44.0 }, view, (480.0, 320.0), env, &keys);

        rt.set_viewport((180.0, 320.0), 1.0);
        rt.frame(2.0 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert_matches_fresh(&rt, State { header_h: 44.0 }, view, (180.0, 320.0), env, &keys);
    }

    // 2. Multi-line `text_input` with `.line_widget(...)` mounts the widget, repositions it
    //    on vertical shifts, and matches fresh uncached layout across resizes.
    {
        #[derive(Clone)]
        struct InputState {
            header_h: f32,
            edit: TextEdit,
        }

        fn input_view(s: &InputState, _: &mut Cx<InputState>) -> El {
            let editor = text_input(&s.edit, TextStyle::new(13.0, 400.0).mono())
                .key("editor")
                .w_full()
                .line_widget(0, 22.0, el().key("widget_0").w_full().h(22.0));
            col()
                .key("root")
                .w_full()
                .padding(8.0)
                .gap(4.0)
                .child(el().key("hdr").size(40.0, s.header_h))
                .child(editor)
        }

        let env = Env::new(true, 1.0);
        let keys = vec!["editor".to_owned(), "widget_0".to_owned()];
        let edit = TextEdit::new("first long wrapped line inside a by_line block with enough words to wrap\nsecond line after widget");
        let mut rt = Runtime::new(InputState { header_h: 12.0, edit: edit.clone() }, input_view, (480.0, 320.0), env);
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);

        let wy_of = |rt: &Runtime<InputState>| rt.node_target(rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("widget_0")).unwrap())[1];
        let widget_y0 = wy_of(&rt);

        rt.update(|s, _| s.header_h = 44.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert!((wy_of(&rt) - (widget_y0 + 32.0)).abs() < 0.1);
        assert_matches_fresh(&rt, InputState { header_h: 44.0, edit: edit.clone() }, input_view, (480.0, 320.0), env, &keys);

        rt.set_viewport((180.0, 320.0), 1.0);
        rt.frame(2.0 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        assert_matches_fresh(&rt, InputState { header_h: 44.0, edit }, input_view, (180.0, 320.0), env, &keys);
    }
}

#[test]
fn virtual_list_remount_reuses_staying_row_text_layouts() {
    #[derive(Clone)]
    struct State {
        count: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("scroll")
            .size(320.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().key("vlist").w_full().growth(GrowthSpec::default()).virtual_rows(
                    s.count,
                    32.0,
                    |_: &State, i| Cow::Owned(format!("row-{i}")),
                    |_: &State, i| {
                        el().h(32.0)
                            .w_full()
                            .child(text(format!("Virtual row {i} label")).key(format!("vtext-{i}")).w_full().truncate())
                    },
                ),
            )
    }

    let mut rt = Runtime::new(State { count: 80 }, view, (320.0, 160.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // Capture a row that stays mounted across a small scroll step.
    let staying_before = node_by_key(&rt, "vtext-5").text_layout().unwrap().single().unwrap().clone();
    let remounts0 = rt.stats.remounts;

    rt.wheel(160.0, 80.0, -3.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
        if rt.stats.remounts > remounts0 {
            break;
        }
    }
    assert_eq!(rt.paint_keep_mismatches(), 0);
    if let Some(n) = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vtext-5")) {
        assert!(
            Rc::ptr_eq(n.text_layout().unwrap().single().unwrap(), &staying_before),
            "staying virtual row text must keep exact Rc::ptr_eq across Remount"
        );
    }
}

#[test]
fn secure_redacted_text_never_reuses_kept_layout_across_commits() {
    #[derive(Clone)]
    struct State {
        revealed: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let secret_card = memo("secret_card", s.revealed, || {
            col()
                .key("secret_card")
                .w(200.0)
                .child(
                    text("sk-fake-token-0123456789")
                        .key("secret_label")
                        .w_full()
                        .wrap()
                        .secure()
                        .revealed(s.revealed),
                )
        });
        col()
            .key("root")
            .w_full()
            .child(secret_card)
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let viewport = (320.0, 200.0);
    let env = Env::new(true, 1.0);
    let keys = vec!["secret_label".to_owned(), "tick".to_owned()];
    let mut rt = Runtime::new(State { revealed: false, tick: 0 }, view, viewport, env);
    rt.frame(0.0);

    assert_eq!(Rc::strong_count(node_by_key(&rt, "secret_label").text_layout().unwrap().single().unwrap()), 1);

    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(take_lay_out_text_calls() >= 1, "secure text must never skip lay_out_text");
    assert_eq!(Rc::strong_count(node_by_key(&rt, "secret_label").text_layout().unwrap().single().unwrap()), 1);
    assert_matches_fresh(&rt, State { revealed: false, tick: 1 }, view, viewport, env, &keys);

    rt.update(|s, _| s.revealed = true);
    rt.frame(2.0 / 60.0);
    assert_eq!(Rc::strong_count(node_by_key(&rt, "secret_label").text_layout().unwrap().single().unwrap()), 1);
    assert_matches_fresh(&rt, State { revealed: true, tick: 1 }, view, viewport, env, &keys);

    rt.update(|s, _| s.revealed = false);
    rt.frame(3.0 / 60.0);
    assert_eq!(Rc::strong_count(node_by_key(&rt, "secret_label").text_layout().unwrap().single().unwrap()), 1);
    assert_matches_fresh(&rt, State { revealed: false, tick: 1 }, view, viewport, env, &keys);
}

#[test]
fn advance_in_and_sequential_columns_stay_exact_across_memo_reuse() {
    #[derive(Clone)]
    struct State {
        run: Run,
        col_h: f32,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let run = s.run.clone();
        let cells = memo("cells", 1u32, move || {
            row()
                .key("cells")
                .child(text("A").key("run_0").font(style).advance_in(&run, 0))
                .child(text("V").key("run_1").font(style).advance_in(&run, 1))
        });
        let cols = memo("seq_cols", 1u32, || {
            text(
                "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty.",
            )
            .w_full()
            .h_full()
            .wrap()
            .text_columns_with(2, 12.0, ColumnPolicy::Sequential)
        });
        col()
            .key("root")
            .w(320.0)
            .gap(6.0)
            .child(cells)
            .child(el().key("col_box").size(300.0, s.col_h).child(cols))
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let env = Env::new(true, 1.0);
    let keys: Vec<String> = ["run_0", "run_1", "seq_cols", "tick"].into_iter().map(str::to_owned).collect();
    let initial = State { run: Run::new("AV"), col_h: 90.0, tick: 0 };
    let mut rt = Runtime::new(initial.clone(), view, (360.0, 360.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    assert!(node_by_key(&rt, "run_0").run_layout.is_some());
    let cols_before = node_by_key(&rt, "seq_cols").text_layout().unwrap().clone();

    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(node_by_key(&rt, "run_0").run_layout.is_some());
    assert!(node_by_key(&rt, "run_1").run_layout.is_some());
    assert_eq!(node_by_key(&rt, "seq_cols").text_layout().unwrap().address(), cols_before.address());
    assert_matches_fresh(&rt, State { tick: 1, ..initial.clone() }, view, (360.0, 360.0), env, &keys);

    rt.update(|s, _| s.col_h = 44.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_ne!(node_by_key(&rt, "seq_cols").text_layout().unwrap().address(), cols_before.address());
    assert_matches_fresh(&rt, State { col_h: 44.0, tick: 1, ..initial }, view, (360.0, 360.0), env, &keys);
}

#[test]
fn can_keep_reused_text_layout_and_take_moved_direct_invariants() {
    #[derive(Clone)]
    struct S {
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .w(240.0)
            .child(text("Wrapped plain text").key("plain").w_full().wrap())
            .child(text("Secret value").key("sec").secure())
            .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("inp").w(180.0))
    }

    let mut rt = Runtime::new(S { edit: TextEdit::new("hello") }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Baseline valid node.
    let geom = rt.geom();
    let base = node_by_key(&rt, "plain").clone();
    let base_w = geom.w(&base);
    let w = super::content_width(&base, geom);
    assert!(can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w, 1.0, false, None));
    // Stale epoch, scale mismatch, width mismatch, and active/stale ReflowState all reject.
    assert!(!can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w, 1.0, true, None));
    assert!(!can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w, 2.0, false, None));
    assert!(!can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w + 1.0, 1.0, false, None));
    assert!(!can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w, 1.0, false, Some(tracks::ReflowState { width: base_w, live: true })));
    assert!(!can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w, 1.0, false, Some(tracks::ReflowState { width: base_w - 4.0, live: false })));
    assert!(can_keep_reused_text_layout(&base, base.text_spec().unwrap(), &base, geom, geom, w, 1.0, false, Some(tracks::ReflowState { width: base_w, live: false })));

    // Redacted, advance_in, and input reject.
    let mut redacted = base.clone();
    redacted.text_mut().unwrap().redacted = true;
    assert!(!can_keep_reused_text_layout(&redacted, redacted.text_spec().unwrap(), &base, geom, geom, w, 1.0, false, None));

    let mut adv = base.clone();
    adv.text_mut().unwrap().cold.advance_in = Some((Run::new("AB"), 0));
    assert!(!can_keep_reused_text_layout(&adv, adv.text_spec().unwrap(), &base, geom, geom, w, 1.0, false, None));

    let inp = node_by_key(&rt, "inp").clone();
    assert!(!can_keep_reused_text_layout(&inp, inp.text_spec().unwrap(), &inp, geom, geom, super::content_width(&inp, geom), 1.0, false, None));

    // Sequential columns height change rejects; matching height accepts.
    let mut seq = base.clone();
    seq.text_mut().unwrap().cold.text_columns = TextColumns::new(2, 8.0).policy(ColumnPolicy::Sequential);
    let (seq_w, seq_h) = geom.size(&seq);
    let mut taller = seq.clone();
    let mut taller_ov = crate::runtime::HashMap::default();
    crate::runtime::types::set_local_override(&mut taller_ov, &mut taller, MRect::new(0.0, 0.0, seq_w, seq_h + 12.0));
    let taller_geom = crate::runtime::types::NodeGeom::with_overrides(&rt.commit.layout, &taller_ov);
    assert!(!seq_columns_height_changed(seq.text_spec().unwrap(), &seq, &seq, geom, geom));
    assert!(seq_columns_height_changed(seq.text_spec().unwrap(), &seq, &taller, geom, taller_geom));
    assert!(!can_keep_reused_text_layout(&taller, taller.text_spec().unwrap(), &seq, geom, taller_geom, w, 1.0, false, None));

    // Direct Node::take_moved check: non-secure keeps text_layout, secure clears it.
    let mut plain_slot = base.clone();
    let moved_plain = Node::take_moved(&mut plain_slot);
    assert!(plain_slot.is_moved_stub() && plain_slot.text_layout().is_none());
    assert!(moved_plain.text_layout().is_some());

    let mut sec_slot = node_by_key(&rt, "sec").clone();
    assert!(sec_slot.text_layout().is_some());
    let moved_sec = Node::take_moved(&mut sec_slot);
    assert!(sec_slot.is_moved_stub() && sec_slot.text_layout().is_none());
    assert!(moved_sec.text_layout().is_none(), "Node::take_moved must clear text_layout on secure nodes");
    assert!(moved_sec.elided.is_none(), "Node::take_moved must clear elided on secure nodes");
}

#[test]
fn take_moved_inner_preserves_secure_clearing_and_clears_rare_run_layout() {
    #[derive(Clone)]
    struct S {
        edit: TextEdit,
        run: Run,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .w(240.0)
            .child(text("Wrapped plain text").key("plain").w_full().wrap())
            .child(text("Secret value").key("sec").secure())
            .child(text("A").key("run_0").font(style).advance_in(&s.run, 0))
            .child(text("B").key("run_1").font(style).advance_in(&s.run, 1))
            .child(text_input(&s.edit, style).key("sec_inp").w(180.0))
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::new("pw").secure(), run: Run::new("AB") },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().tree.has_secure_nodes);

    let plain = node_by_key(&rt, "plain");
    let sec = node_by_key(&rt, "sec");
    let sec_inp = node_by_key(&rt, "sec_inp");
    assert!(!plain.is_secure());
    assert!(sec.is_secure());
    assert!(sec_inp.is_secure());

    let mut plain_slot = plain.clone();
    let moved_plain = Node::take_moved_inner(&mut plain_slot, false);
    assert!(plain_slot.is_moved_stub() && moved_plain.text_layout().is_some());

    let mut run_slot = node_by_key(&rt, "run_0").clone();
    assert!(run_slot.run_layout.is_some());
    let moved_run = Node::take_moved_inner(&mut run_slot, false);
    assert!(run_slot.is_moved_stub() && moved_run.text_layout().is_some());
    assert!(moved_run.run_layout.is_none());

    let mut sec_run = node_by_key(&rt, "run_0").clone();
    sec_run.cold_mut().a11y.secure = true;
    let moved_sec_run = Node::take_moved_inner(&mut sec_run, true);
    assert!(moved_sec_run.text_layout().is_none() && moved_sec_run.run_layout.is_none());

    let mut sec_slot = sec.clone();
    let moved_sec = Node::take_moved_inner(&mut sec_slot, true);
    assert!(moved_sec.text_layout().is_none() && moved_sec.elided.is_none());

    let mut red_slot = plain.clone();
    red_slot.text_mut().unwrap().redacted = true;
    assert!(red_slot.is_secure());
    let moved_red = Node::take_moved_inner(&mut red_slot, true);
    assert!(moved_red.text_layout().is_none() && moved_red.elided.is_none());

    rt.set_viewport((260.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.has_secure_nodes);
}
