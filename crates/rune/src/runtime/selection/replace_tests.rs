use std::ops::Range;

use rune_a11y::{Action as Ak, ActionData, ActionRequest, Role, TextPosition, TextSelection, TreeId};

use crate::{
    Color, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, Span, TextEdit, TextStyle, col,
    text, text_input,
};

struct ReplaceApp {
    edit: TextEdit,
    conceal: Vec<Range<usize>>,
    replacements: Vec<(Range<usize>, String)>,
    spans: Vec<Span>,
    byte_order: bool,
    rtl_parent: bool,
    sel_rects: std::cell::RefCell<Vec<[f32; 4]>>,
    single_line: bool,
}

impl ReplaceApp {
    fn new(text: &str, replacements: Vec<(Range<usize>, &str)>) -> Self {
        let mut edit = TextEdit::new(text);
        edit.focused = true;
        Self {
            edit,
            conceal: Vec::new(),
            replacements: replacements.into_iter().map(|(r, s)| (r, s.to_owned())).collect(),
            spans: Vec::new(),
            byte_order: false,
            rtl_parent: false,
            sel_rects: std::cell::RefCell::new(Vec::new()),
            single_line: false,
        }
    }
}

fn replace_view(s: &ReplaceApp, cx: &mut Cx<ReplaceApp>) -> El {
    *s.sel_rects.borrow_mut() = cx.field_selection_rects("field");
    let mut inp = text_input(&s.edit, TextStyle::new(15.0, 400.0))
        .key("field")
        .on_edit(|s: &mut ReplaceApp| &mut s.edit);
    if !s.conceal.is_empty() {
        inp = inp.conceal(s.conceal.clone());
    }
    if !s.replacements.is_empty() {
        inp = inp.replace_ranges(s.replacements.clone());
    }
    if !s.spans.is_empty() {
        inp = inp.spans(s.spans.clone());
    }
    if s.byte_order {
        inp = inp.text_byte_order(true);
    }
    if s.single_line {
        inp = inp.single_line();
    } else {
        inp = inp.w_full();
    }
    let mut root = col().size(360.0, 240.0);
    if s.rtl_parent {
        root = root.dir(Direction::Rtl);
    }
    root.child(inp)
}

fn press(rt: &mut Runtime<ReplaceApp>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.016);
}

#[test]
fn replace_ranges_measures_at_replacement_width_and_preserves_model_text() {
    struct Pair {
        literal: TextEdit,
        replaced: TextEdit,
    }
    let state = Pair {
        literal: TextEdit::new("aNULb"),
        replaced: TextEdit::new(r"a\x00b"),
    };
    let mut rt = Runtime::new(
        state,
        |s: &Pair, _| {
            let st = TextStyle::new(15.0, 400.0);
            col()
                .size(320.0, 120.0)
                .child(text_input(&s.literal, st).key("literal").single_line())
                .child(
                    text_input(&s.replaced, st)
                        .key("replaced")
                        .single_line()
                        .replace_range(1..5, "NUL"),
                )
        },
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let lit_r = els.iter().find(|e| e.key.as_deref() == Some("literal")).unwrap().rect;
    let rep_r = els.iter().find(|e| e.key.as_deref() == Some("replaced")).unwrap().rect;
    assert!(
        (lit_r[2] - rep_r[2]).abs() < 0.5,
        "replaced width must match literal replacement width: lit={lit_r:?}, rep={rep_r:?}"
    );
    assert_eq!(rt.state.replaced.text, r"a\x00b");
}

#[test]
fn replace_ranges_caret_stepping_touching_and_view_override_isolation() {
    let mut app = ReplaceApp::new(r"a\x0d\x0ab", vec![(1..5, "CR"), (5..9, "LF")]);
    app.edit.set_caret(0);
    let mut rt = Runtime::new(app, replace_view, (360.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Step Right across 'a', "CR", "LF", 'b'.
    let mut stops = vec![rt.state.edit.focus];
    for _ in 0..4 {
        press(&mut rt, Key::Right);
        stops.push(rt.state.edit.focus);
    }
    assert_eq!(stops, vec![0, 1, 5, 9, 10]);

    // Step Left back across 'b', "LF", "CR", 'a'.
    let mut back = vec![rt.state.edit.focus];
    for _ in 0..4 {
        press(&mut rt, Key::Left);
        back.push(rt.state.edit.focus);
    }
    assert_eq!(back, vec![10, 9, 5, 1, 0]);

    // View-only El::replace_ranges must not leak overrides onto the app-owned TextEdit.
    assert!(rt.state.edit.replacements().is_empty());
}

#[test]
fn replace_ranges_hit_testing_snaps_to_edges_and_double_click_selects_atomic_unit() {
    let app = ReplaceApp::new(r"a \x00 b", vec![(2..6, "NUL")]);
    let mut rt = Runtime::new(app, replace_view, (360.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let rect = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;
    let mid_y = rect[1] + 8.0;

    // Measure caret x before and after "NUL" (model bytes 2 and 6).
    rt.update(|s, tx| { s.edit.set_caret(2); tx.instant(); });
    rt.frame(0.016);
    let x_start = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().caret.unwrap()[0];

    rt.update(|s, tx| { s.edit.set_caret(6); tx.instant(); });
    rt.frame(0.016);
    let x_end = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().caret.unwrap()[0];
    assert!(x_end > x_start + 8.0, "NUL label must have visible width: {x_start}..{x_end}");

    // Single click near left quarter of "NUL" snaps to model start (2).
    let left_x = x_start + (x_end - x_start) * 0.15;
    rt.pointer_down(left_x, mid_y);
    rt.pointer_up(left_x, mid_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.focus, 2, "left edge click on NUL must snap to model start 2");

    // Single click near right quarter of "NUL" snaps to model end (6).
    let right_x = x_start + (x_end - x_start) * 0.85;
    rt.pointer_down(right_x, mid_y);
    rt.pointer_up(right_x, mid_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.focus, 6, "right edge click on NUL must snap to model end 6");

    // Double click in the middle of "NUL" selects the entire model range 2..6 atomically.
    let mid_x = (x_start + x_end) * 0.5;
    rt.pointer_down(mid_x, mid_y);
    rt.pointer_up(mid_x, mid_y);
    rt.frame(0.016);
    rt.pointer_down(mid_x, mid_y);
    rt.pointer_up(mid_x, mid_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.range(), (2, 6), "double-click on NUL must select raw model range 2..6");
    assert_eq!(rt.state.edit.selected(), r"\x00");
}

#[test]
fn replace_ranges_selection_styled_spans_and_copy_preserve_model_bytes() {
    let mut app = ReplaceApp::new(r"a\x00b", vec![(1..5, "NUL")]);
    app.spans = vec![Span::new(1, 5).color(Color::WHITE)];
    app.edit.set_selection(1, 5);
    let mut rt = Runtime::new(app, replace_view, (360.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);

    // Styled span on model 1..5 must be mapped onto display 1..4 ("NUL").
    let node = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap();
    let spec = node.text_spec().unwrap();
    assert_eq!(spec.content, "aNULb");
    assert!(
        spec.spans.iter().any(|sp| sp.start == 1 && sp.end == 4),
        "span on model 1..5 must map onto display 1..4: {:?}",
        spec.spans
    );

    // Selection rect covers "NUL" with positive width.
    let boxes = rt.state.sel_rects.borrow().clone();
    assert_eq!(boxes.len(), 1);
    assert!(boxes[0][2] > 8.0, "selection box over NUL must have positive width: {:?}", boxes[0]);

    // Cmd/Ctrl+C copies the original model bytes ("\x00"), NOT "NUL".
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::default() });
    rt.frame(0.016);
    let copied = rt.copy_request.take().expect("copy payload");
    assert_eq!(copied.content().text(), r"\x00");
}

#[test]
fn replace_ranges_composes_with_conceal_and_accesskit_exposes_display_text() {
    let mut app = ReplaceApp::new(r"**\x00**", vec![(2..6, "NUL")]);
    app.conceal = vec![0..2, 6..8];
    app.edit.set_selection(2, 6);
    let mut rt = Runtime::new(app, replace_view, (360.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let (field_id, field_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("field"))
        .expect("field node");
    assert_eq!(field_node.value(), Some("NUL"), "AccessKit must expose composed display text");

    let run_id = *field_node.children().first().expect("TextRun child");
    let run_node = tree
        .nodes
        .iter()
        .find(|(id, _)| *id == run_id)
        .map(|(_, n)| n)
        .expect("TextRun node");
    assert_eq!(run_node.role(), Role::TextRun);
    assert_eq!(run_node.value(), Some("NUL"));

    let sel = field_node.text_selection().expect("selection on field");
    assert_eq!(sel.anchor, TextPosition { node: run_id, character_index: 0 });
    assert_eq!(sel.focus, TextPosition { node: run_id, character_index: 3 });

    // AccessKit SetTextSelection over display 0..3 selects model 2..6 (or outer 8).
    let handled = rt.core_mut().a11y_action(&ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: *field_id,
        data: Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: run_id, character_index: 0 },
            focus: TextPosition { node: run_id, character_index: 3 },
        })),
    });
    assert!(handled);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.range().0, 2);
    assert!(rt.state.edit.range().1 >= 6);
}

#[test]
fn replace_text_byte_order_draws_rlo_and_mixed_bidi_strictly_ltr_with_caret_and_hit_parity() {
    // 1. Static text element with U+202E RLO inside an RTL container stays strictly LTR.
    let mut static_rt = Runtime::new(
        (),
        |_: &(), _| {
            col().size(360.0, 120.0).dir(Direction::Rtl).child(
                text("abc\u{202E}def")
                    .key("static_bo")
                    .font(TextStyle::new(15.0, 400.0))
                    .text_byte_order(true),
            )
        },
        (360.0, 120.0),
        Env::new(true, 1.0),
    );
    static_rt.frame(0.0);
    let snode = static_rt
        .core()
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("static_bo"))
        .unwrap();
    let slayout = snode.text_layout().expect("static layout");
    assert_eq!(slayout.view().flow(), crate::el::Flow::Ltr);

    // 2. Editable text_input with mixed Latin + Hebrew + U+202E inside an RTL parent.
    let sample = "ab\u{202E}cd שלום xy";
    let mut app = ReplaceApp::new(sample, vec![]);
    app.byte_order = true;
    app.rtl_parent = true;
    app.edit.set_caret(0);
    let mut rt = Runtime::new(app, replace_view, (360.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut caret_xs = Vec::new();
    let mut offsets = Vec::new();
    let total_chars = sample.chars().count();
    for _ in 0..=total_chars {
        let el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap();
        let cx = el.caret.expect("caret rect")[0];
        caret_xs.push(cx);
        offsets.push(rt.state.edit.focus);
        press(&mut rt, Key::Right);
    }

    // Offsets must advance monotonically in strict UTF-8 byte order (never reversed by U+202E or Hebrew).
    assert!(
        offsets.windows(2).all(|w| w[0] < w[1]),
        "byte-order Right arrow must advance strictly in logical byte order: {offsets:?}"
    );
    assert_eq!(*offsets.last().unwrap(), sample.len());

    // Visual caret x must be monotonically non-decreasing left-to-right across the entire string!
    assert!(
        caret_xs.windows(2).all(|w| w[1] >= w[0] - 0.5),
        "byte-order visual caret x must never jump left on RTL or U+202E: {caret_xs:?}"
    );
    assert!(
        caret_xs.last().unwrap() > &(caret_xs[0] + 20.0),
        "caret must traverse full positive LTR width: {caret_xs:?}"
    );

    // Mouse hit-test on 'c' and 'd' (after U+202E) places caret in logical byte order (c before d).
    let rect = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;
    let c_idx = offsets.iter().position(|&b| b == sample.find('c').unwrap()).unwrap();
    let d_idx = offsets.iter().position(|&b| b == sample.find('d').unwrap()).unwrap();
    assert!(caret_xs[c_idx] < caret_xs[d_idx], "c must draw strictly left of d despite U+202E");

    let mid_y = rect[1] + 8.0;
    rt.pointer_down(caret_xs[c_idx] + 1.0, mid_y);
    rt.pointer_up(caret_xs[c_idx] + 1.0, mid_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.focus, sample.find('c').unwrap());

    rt.pointer_down(caret_xs[d_idx] + 1.0, mid_y);
    rt.pointer_up(caret_xs[d_idx] + 1.0, mid_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.focus, sample.find('d').unwrap());
    assert!(!rt.state.edit.is_byte_order(), "view-only text_byte_order override must be restored after click");

    // Drag selection across 'c'..'d' also installs and restores byte_order_override cleanly.
    rt.pointer_down(caret_xs[c_idx] + 0.5, mid_y);
    rt.pointer_move(caret_xs[d_idx] + 4.0, mid_y);
    rt.pointer_up(caret_xs[d_idx] + 4.0, mid_y);
    rt.frame(0.016);
    assert!(!rt.state.edit.is_byte_order(), "view-only text_byte_order override must be restored after drag");
    assert!(rt.state.edit.anchor < rt.state.edit.focus);
}

#[test]
fn edit_override_guard_and_panicking_paste_hook_restore_all_overrides() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use crate::runtime::selection::click::{EditOverrideGuard, ViewEditOverrides};
    use crate::{App, AppSpec};

    // 1. Direct `EditOverrideGuard` unwind safety.
    let mut edit = TextEdit::new("abcdef").with_concealed([0..1]).with_replacements([(1..2, "X")]);
    assert!(!edit.is_byte_order());
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let g = EditOverrideGuard::new(
            &mut edit,
            ViewEditOverrides {
                concealed: Some(vec![2..4]),
                replacements: Some(vec![(4..6, "YY".into())]),
                byte_order: Some(true),
                input_budget: None,
                return_inserts_newline: Some(true),
                substitutions: Some(crate::TextSubstitutions::PROSE),
                ..Default::default()
            },
        );
        assert_eq!(g.concealed(), &[2..4]);
        assert_eq!(g.replacements().len(), 1);
        assert!(g.is_byte_order());
        assert!(g.return_inserts_newline());
        panic!("simulated edit panic");
    }));
    assert!(unwound.is_err());
    assert_eq!(edit.concealed(), &[0..1]);
    assert_eq!(edit.replacements(), &[(1..2, "X".to_owned())]);
    assert!(!edit.is_byte_order());
    assert!(!edit.return_inserts_newline());
    assert_eq!(edit.substitutions(), crate::TextSubstitutions::NONE);

    // 2. End-to-end runtime `on_input_paste` panic caught by `recover_panics(true)` restores `s.edit`.
    struct PastePanicState {
        edit: TextEdit,
    }
    let spec = AppSpec::new(
        "paste-panic",
        (320.0, 160.0),
        || {
            let mut edit = TextEdit::new("hello world");
            edit.focused = true;
            PastePanicState { edit }
        },
        |s: &PastePanicState, _| {
            col().size(320.0, 160.0).child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("in")
                    .on_edit(|s: &mut PastePanicState| &mut s.edit)
                    .conceal(vec![0..2])
                    .replace_ranges(vec![(3..5, "ZZ".to_owned())])
                    .text_byte_order(true)
                    .on_input_paste(|_: &mut PastePanicState, _, _| panic!("paste hook exploded")),
            )
        },
    );
    let mut rt = App::new(spec).recover_panics(true).headless_runtime((320.0, 160.0), Env::default());
    rt.frame(0.0);
    assert!(rt.state.edit.concealed().is_empty());
    assert!(rt.state.edit.replacements().is_empty());
    assert!(!rt.state.edit.is_byte_order());

    rt.paste("boom");
    rt.frame(0.016);
    assert!(rt.panic_report().is_some(), "panic recovery caught paste panic");
    assert!(rt.state.edit.concealed().is_empty(), "concealed override must be restored on unwind");
    assert!(rt.state.edit.replacements().is_empty(), "replacements override must be restored on unwind");
    assert!(!rt.state.edit.is_byte_order(), "byte_order override must be restored on unwind");
}
