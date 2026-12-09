use std::rc::Rc;

use crate::text::{ColumnPolicy, InlineBox, Run, TextLayout};
use crate::{Cx, El, Env, Runtime, TextStyle, col, el, memo, row, text};

use super::relayout::take_lay_out_text_calls;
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

fn snapshot_node(n: &Node) -> TextSnapshot {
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
    TextSnapshot {
        local: [n.local.x.to_bits(), n.local.y.to_bits(), n.local.w.to_bits(), n.local.h.to_bits()],
        target: n.target.map(f32::to_bits),
        inset: n.inset.map(f32::to_bits),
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
        let a = snapshot_node(node_by_key(actual, key));
        let b = snapshot_node(node_by_key(&fresh, key));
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
    rt.frame(0.0);

    let mut memo_keys = Vec::with_capacity(ROWS * 5);
    for i in 0..ROWS {
        memo_keys.push(format!("plain_{i}"));
        memo_keys.push(format!("wrap_{i}"));
        memo_keys.push(format!("trunc_{i}"));
        memo_keys.push(format!("clamp_{i}"));
        memo_keys.push(format!("para_{i}"));
    }

    let before: Vec<(usize, Option<(usize, usize, usize)>, u32, u64, TextSnapshot)> = memo_keys
        .iter()
        .map(|k| {
            let n = node_by_key(&rt, k);
            let addr = n.text_layout().expect("initial layout").address();
            let elided = n.elided.map(|e| (e.head, e.tail, e.ellipsis_len));
            (addr, elided, n.epoch, n.text_epoch(), snapshot_node(n))
        })
        .collect();
    assert!(node_by_key(&rt, "trunc_0").elided.is_some(), "trunc_0 should be elided");
    assert!(node_by_key(&rt, "clamp_0").elided.is_some(), "clamp_0 should be elided");
    let trunc0_before = node_by_key(&rt, "trunc_0").text_layout().unwrap().single().unwrap().clone();
    let wrap0_before = node_by_key(&rt, "wrap_0").text_layout().unwrap().single().unwrap().clone();

    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    let calls = take_lay_out_text_calls();

    assert_eq!(
        calls, 1,
        "only the 1 changing streaming sibling should run lay_out_text, not the {} reused memo text nodes",
        memo_keys.len()
    );
    assert!(
        Rc::ptr_eq(node_by_key(&rt, "trunc_0").text_layout().unwrap().single().unwrap(), &trunc0_before),
        "reused truncated text must keep exact Rc::ptr_eq text_layout"
    );
    assert!(
        Rc::ptr_eq(node_by_key(&rt, "wrap_0").text_layout().unwrap().single().unwrap(), &wrap0_before),
        "reused wrapped text must keep exact Rc::ptr_eq text_layout"
    );

    for (k, (addr, elided, epoch, text_epoch, snap)) in memo_keys.iter().zip(&before) {
        let n = node_by_key(&rt, k);
        assert_eq!(n.text_layout().unwrap().address(), *addr, "{k} must preserve text_layout pointer");
        assert_eq!(n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)), *elided, "{k} must preserve elided");
        assert_eq!(n.epoch, *epoch, "{k} must preserve PaintKeep epoch");
        assert_eq!(n.text_epoch(), *text_epoch, "{k} must preserve text_epoch");
        assert_eq!(snapshot_node(n), *snap, "{k} geometry must stay identical");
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
    rt.frame(0.0);

    let fixed_rc = node_by_key(&rt, "fixed").text_layout().unwrap().single().unwrap().clone();
    let wrapped_ptr_before = Rc::as_ptr(node_by_key(&rt, "wrapped").text_layout().unwrap().single().unwrap());
    let wide_lines = node_by_key(&rt, "wrapped").text_layout().unwrap().single().unwrap().len();
    assert!(node_by_key(&rt, "trunc").elided.is_none(), "trunc should fit at 760pt");

    // 1. Pure Relayout resize (narrowing 760 -> 200):
    //    - `wrapped` re-breaks in place (same Rc ptr, more lines) because preserved layout is
    //      dropped before measurement/layout so TextSystem holds strong_count == 1.
    //    - `fixed` (not width-sensitive) keeps exact Rc::ptr_eq.
    //    - `trunc` and `clamped` become elided and match fresh uncached layout bit-for-bit.
    rt.set_viewport((200.0, 500.0), 2.0);
    rt.frame(1.0 / 60.0);

    let wrapped_narrow = node_by_key(&rt, "wrapped").text_layout().unwrap().single().unwrap();
    assert_eq!(Rc::as_ptr(wrapped_narrow), wrapped_ptr_before, "wrapped paragraph should re-break in place on resize");
    assert!(wrapped_narrow.len() > wide_lines, "narrowing must increase wrapped line count");
    assert!(
        Rc::ptr_eq(node_by_key(&rt, "fixed").text_layout().unwrap().single().unwrap(), &fixed_rc),
        "non-width-sensitive label keeps its Rc across resize"
    );
    assert!(node_by_key(&rt, "trunc").elided.is_some(), "trunc must elide when narrowed to 200pt");
    assert!(node_by_key(&rt, "clamped").elided.is_some(), "clamped must elide when narrowed to 200pt");
    assert_matches_fresh(&rt, State { tick: 0 }, view, (200.0, 500.0), env, &keys);

    // 2. Rebuild + resize simultaneously (widening 200 -> 760 while memo is reused):
    //    - `trunc` and `clamped` must clear elision and match fresh uncached layout bit-for-bit.
    rt.set_viewport((760.0, 500.0), 2.0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(2.0 / 60.0);

    assert!(node_by_key(&rt, "trunc").elided.is_none(), "trunc must clear elision when widened back");
    assert!(node_by_key(&rt, "clamped").elided.is_none(), "clamped must clear elision when widened back");
    assert_matches_fresh(&rt, State { tick: 1 }, view, (760.0, 500.0), env, &keys);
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
    rt.frame(0.0);

    let epoch0 = rt.text.text_epoch();
    // Hold strong refs to old layouts so malloc cannot reuse their RcBox address.
    let head0 = (node_by_key(&rt, "heading").text_layout().unwrap().clone(), node_by_key(&rt, "heading").epoch);
    let para0 = (node_by_key(&rt, "para").text_layout().unwrap().clone(), node_by_key(&rt, "para").epoch);
    assert_eq!(node_by_key(&rt, "heading").text_epoch(), epoch0);
    assert_eq!(node_by_key(&rt, "para").text_epoch(), epoch0);

    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0);

    // Trigger a Rebuild commit where the memo is reused while text_epoch has advanced.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);

    let head1 = node_by_key(&rt, "heading");
    let para1 = node_by_key(&rt, "para");
    assert_eq!(head1.text_epoch(), epoch1);
    assert_eq!(para1.text_epoch(), epoch1);
    assert_ne!(head1.text_layout().unwrap().address(), head0.0.address(), "heading must invalidate on text_epoch bump");
    assert_ne!(para1.text_layout().unwrap().address(), para0.0.address(), "para must invalidate on text_epoch bump");
    assert_ne!(head1.epoch, head0.1, "heading must bump PaintKeep epoch on text_epoch bump");
    assert_ne!(para1.epoch, para0.1, "para must bump PaintKeep epoch on text_epoch bump");

    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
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
    rt.frame(0.0);

    let inline_rc = node_by_key(&rt, "with_inline").text_layout().unwrap().single().unwrap().clone();
    let trailing_rc = node_by_key(&rt, "with_trailing").text_layout().unwrap().single().unwrap().clone();
    let badge_y0 = node_by_key(&rt, "inline_badge").target[1];
    let trail_y0 = node_by_key(&rt, "trailing_label").target[1];

    // Grow sibling header above the memo: memo text nodes shift down by +40pt at identical width.
    // Preserved text_layouts skip lay_out_text, while inline/trailing children MUST re-place.
    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.header_h = 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(take_lay_out_text_calls(), 0, "no text node changed width or content");
    assert!(Rc::ptr_eq(node_by_key(&rt, "with_inline").text_layout().unwrap().single().unwrap(), &inline_rc));
    assert!(Rc::ptr_eq(node_by_key(&rt, "with_trailing").text_layout().unwrap().single().unwrap(), &trailing_rc));
    assert!((node_by_key(&rt, "inline_badge").target[1] - (badge_y0 + 40.0)).abs() < 0.1);
    assert!((node_by_key(&rt, "trailing_label").target[1] - (trail_y0 + 40.0)).abs() < 0.1);
    assert_matches_fresh(&rt, State { header_h: 60.0 }, view, (440.0, 400.0), env, &keys);

    // Narrow viewport so `elided_badge` falls inside the truncation cut, then widen back.
    rt.set_viewport((120.0, 400.0), 2.0);
    rt.frame(2.0 / 60.0);
    let badge_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("elided_badge")).unwrap();
    assert!(super::inline::is_elided_inline_child(&rt.core().tree.nodes, badge_idx));
    assert_matches_fresh(&rt, State { header_h: 60.0 }, view, (120.0, 400.0), env, &keys);

    rt.set_viewport((440.0, 400.0), 2.0);
    rt.frame(3.0 / 60.0);
    let badge_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("elided_badge")).unwrap();
    assert!(!super::inline::is_elided_inline_child(&rt.core().tree.nodes, badge_idx));
    assert_matches_fresh(&rt, State { header_h: 60.0 }, view, (440.0, 400.0), env, &keys);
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

    let secret_layout0 = node_by_key(&rt, "secret_label").text_layout().unwrap().single().unwrap();
    assert_eq!(Rc::strong_count(secret_layout0), 1, "secure layout owned solely by node");

    // Sibling tick while hidden: secure text must still lay out fresh and keep strong_count == 1.
    let _ = take_lay_out_text_calls();
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(take_lay_out_text_calls() >= 2, "secure text must never skip lay_out_text");
    assert_eq!(
        Rc::strong_count(node_by_key(&rt, "secret_label").text_layout().unwrap().single().unwrap()),
        1,
        "secure layout must remain uniquely owned after sibling commit"
    );
    assert_matches_fresh(&rt, State { revealed: false, tick: 1 }, view, viewport, env, &keys);

    // Reveal and conceal transitions match fresh uncached layout identically.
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
        let cols = memo("cols", 1u32, || {
            text(
                "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty.",
            )
            .key("seq_cols")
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
    rt.frame(0.0);
    assert!(node_by_key(&rt, "run_0").run_layout.is_some());
    let cols_before = node_by_key(&rt, "seq_cols").text_layout().unwrap().clone();

    // Unchanged height: `seq_cols` keeps its layout, while `advance_in` restores `run_layout`.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(node_by_key(&rt, "run_0").run_layout.is_some(), "advance_in must restore run_layout on reused node");
    assert!(node_by_key(&rt, "run_1").run_layout.is_some(), "advance_in must restore run_layout on reused node");
    assert_eq!(
        node_by_key(&rt, "seq_cols").text_layout().unwrap().address(),
        cols_before.address(),
        "sequential columns keep layout when both width and height are unchanged"
    );
    assert_matches_fresh(&rt, State { tick: 1, ..initial.clone() }, view, (360.0, 360.0), env, &keys);

    // Height changes while width stays fixed: sequential columns MUST invalidate and re-layout.
    rt.update(|s, _| s.col_h = 44.0);
    rt.frame(2.0 / 60.0);
    assert_ne!(
        node_by_key(&rt, "seq_cols").text_layout().unwrap().address(),
        cols_before.address(),
        "sequential columns must invalidate when container height changes"
    );
    assert_matches_fresh(&rt, State { col_h: 44.0, tick: 1, ..initial }, view, (360.0, 360.0), env, &keys);
}