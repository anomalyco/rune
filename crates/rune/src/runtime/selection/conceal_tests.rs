use std::ops::Range;

use rune_a11y::{Action as Ak, ActionData, ActionRequest, Role, TextPosition, TextSelection, TreeId};

use crate::{Color, Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, Span, TextEdit, TextStyle, col, text_input};

struct FieldApp {
    edit: TextEdit,
    conceal: Vec<Range<usize>>,
    spans: Vec<Span>,
    sel_rects: std::cell::RefCell<Vec<[f32; 4]>>,
    single_line: bool,
}

impl FieldApp {
    fn new(text: &str, conceal: Vec<Range<usize>>) -> Self {
        let mut edit = TextEdit::new(text);
        edit.focused = true;
        Self { edit, conceal, spans: Vec::new(), sel_rects: std::cell::RefCell::new(Vec::new()), single_line: false }
    }
}

fn field_view(s: &FieldApp, cx: &mut Cx<FieldApp>) -> El {
    *s.sel_rects.borrow_mut() = cx.field_selection_rects("field");
    let mut inp = text_input(&s.edit, TextStyle::new(15.0, 400.0))
        .key("field")
        .on_edit(|s: &mut FieldApp| &mut s.edit)
        .conceal(s.conceal.clone());
    if !s.spans.is_empty() {
        inp = inp.spans(s.spans.clone());
    }
    if s.single_line {
        inp = inp.single_line();
    } else {
        inp = inp.w_full();
    }
    col().size(320.0, 240.0).child(inp)
}

fn press(rt: &mut Runtime<FieldApp>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.016);
}

#[test]
fn conceal_takes_zero_advance_width_and_preserves_model_text() {
    struct Pair {
        plain: TextEdit,
        masked: TextEdit,
    }
    let state = Pair {
        plain: TextEdit::new("bold"),
        masked: TextEdit::new("**bold**"),
    };
    let mut rt = Runtime::new(
        state,
        |s: &Pair, _| {
            let st = TextStyle::new(15.0, 400.0);
            col().size(320.0, 120.0)
                .child(text_input(&s.plain, st).key("plain").single_line())
                .child(text_input(&s.masked, st).key("masked").single_line().conceal([0..2, 6..8]))
        },
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let plain_r = els.iter().find(|e| e.key.as_deref() == Some("plain")).unwrap().rect;
    let masked_r = els.iter().find(|e| e.key.as_deref() == Some("masked")).unwrap().rect;
    assert!((plain_r[2] - masked_r[2]).abs() < 0.5, "plain={plain_r:?}, masked={masked_r:?}");
    assert_eq!(rt.state.masked.text, "**bold**");
}

#[test]
fn conceal_caret_navigation_steps_over_hidden_ranges_and_up_down_never_traps() {
    let mut app = FieldApp::new("line1\n**bold**\nline3", vec![6..8, 12..14]);
    app.edit.set_caret(0);
    let mut rt = Runtime::new(app, field_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Move Down from line1 col 0 -> start of **bold** (byte 8, before b).
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.edit.focus, 8);

    // Step Right 4 times across "bold" -> lands at outer edge 14 (after closing **).
    for _ in 0..4 {
        press(&mut rt, Key::Right);
        assert_ne!(rt.state.edit.focus, 7, "must never rest inside opening **");
        assert_ne!(rt.state.edit.focus, 13, "must never rest inside closing **");
    }
    assert_eq!(rt.state.edit.focus, 14);

    // Typing at outer edge lands outside the closing **.
    press(&mut rt, Key::Text("!".into()));
    assert_eq!(rt.state.edit.text, "line1\n**bold**!\nline3");

    // View-only El::conceal must not leak stale ranges onto the app-owned TextEdit.
    assert!(rt.state.edit.concealed().is_empty());
}

#[test]
fn conceal_mouse_click_at_line_end_lands_at_outer_edge_after_hidden_markers() {
    let app = FieldApp::new("**bold**", vec![0..2, 6..8]);
    let mut rt = Runtime::new(app, field_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let rect = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;

    // Click well past the right end of "bold" on line 0.
    let end_x = rect[0] + rect[2] - 8.0;
    let mid_y = rect[1] + 8.0;
    rt.pointer_down(end_x, mid_y);
    rt.pointer_up(end_x, mid_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.focus, 8, "click past end of **bold** must land after closing **");

    press(&mut rt, Key::Text("!".into()));
    assert_eq!(rt.state.edit.text, "**bold**!");

    // Click at the very start of the line -> never trapped inside opening ** (byte 1).
    rt.pointer_down(rect[0] + 0.5, mid_y);
    rt.pointer_up(rect[0] + 0.5, mid_y);
    rt.frame(0.016);
    assert_ne!(rt.state.edit.focus, 1);
    assert!(rt.state.edit.focus == 0 || rt.state.edit.focus == 2);
}

#[test]
fn conceal_selection_rects_match_visible_width_and_copy_preserves_model_text() {
    let measure_sel = |conceal: Vec<Range<usize>>| {
        let mut app = FieldApp::new("a**bold**c", conceal);
        app.edit.set_selection(0, 10);
        let mut rt = Runtime::new(app, field_view, (320.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.016);
        let boxes = rt.state.sel_rects.borrow().clone();
        (rt, boxes)
    };

    let (mut rt, concealed_boxes) = measure_sel(vec![1..3, 7..9]);
    assert_eq!(concealed_boxes.len(), 1);
    let concealed_w = concealed_boxes[0][2];

    let (_rt_plain, plain_boxes) = measure_sel(vec![]);
    assert_eq!(plain_boxes.len(), 1);
    assert!(concealed_w < plain_boxes[0][2] - 5.0, "concealed selection width {concealed_w} must be narrower than full {}", plain_boxes[0][2]);

    // Cmd/Ctrl+C copies the real model text including concealed markers.
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::default() });
    rt.frame(0.016);
    let copied = rt.copy_request.take().expect("copy payload");
    assert_eq!(copied.content().text(), "a**bold**c");
}

#[test]
fn conceal_accesskit_omits_hidden_bytes_and_maps_selection_round_trip() {
    let mut app = FieldApp::new("### Decisions", std::iter::once(0..4).collect());
    app.edit.set_selection(4, 13);
    let mut rt = Runtime::new(app, field_view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let (field_id, field_node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("field")).expect("field node");
    assert_eq!(field_node.value(), Some("Decisions"), "AccessKit value must omit concealed prefix");

    let run_id = *field_node.children().first().expect("TextRun child");
    let run_node = tree.nodes.iter().find(|(id, _)| *id == run_id).map(|(_, n)| n).expect("TextRun node");
    assert_eq!(run_node.role(), Role::TextRun);
    assert_eq!(run_node.value(), Some("Decisions"));

    let sel = field_node.text_selection().expect("selection on field");
    assert_eq!(sel.anchor, TextPosition { node: run_id, character_index: 0 });
    assert_eq!(sel.focus, TextPosition { node: run_id, character_index: 9 });

    // AccessKit SetTextSelection over display chars 0..3 ("Dec") maps to model bytes 4..7.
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
    assert_eq!(rt.state.edit.range(), (4, 7));
    assert_eq!(rt.state.edit.selected(), "Dec");
}

#[test]
fn conceal_whole_lines_code_folding_takes_no_height_and_preserves_body_on_edit() {
    let src = "fn f() {\n    body1\n    body2\n}\ntail";
    let fold = "fn f() {\n".len().."fn f() {\n    body1\n    body2\n}\n".len();
    let app = FieldApp::new(src, vec![fold.clone()]);
    let mut rt = Runtime::new(app, field_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let folded_h = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect[3];

    // Unfold: height grows to fit all 5 lines.
    rt.update(|s, tx| { s.conceal.clear(); tx.instant(); });
    rt.frame(0.016);
    let full_h = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect[3];
    assert!(folded_h < full_h * 0.6, "folded height {folded_h} must be much smaller than full {full_h}");

    // Fold again, click on line 1 ("tail"), type "!", verify body is untouched.
    rt.update(|s, tx| { s.conceal = vec![fold.clone()]; tx.instant(); });
    rt.frame(0.016);
    let rect = rt.elements().iter().find(|e| e.key.as_deref() == Some("field")).unwrap().rect;
    // Click on second visible line ("tail").
    let tail_y = rect[1] + folded_h * 0.75;
    rt.pointer_down(rect[0] + 1.0, tail_y);
    rt.pointer_up(rect[0] + 1.0, tail_y);
    rt.frame(0.016);
    assert_eq!(rt.state.edit.focus, fold.end, "click on tail start lands at model fold.end");
    press(&mut rt, Key::Text("!".into()));
    assert_eq!(rt.state.edit.text, "fn f() {\n    body1\n    body2\n}\n!tail");
}

#[test]
fn conceal_works_with_spans_and_ime_preedit() {
    let mut app = FieldApp::new("**bold** end", vec![0..2, 6..8]);
    app.spans = vec![Span::new(0, 8).color(Color::WHITE)];
    app.edit.set_caret(8);
    app.edit.ime(&Ime::Preedit("日本".into(), Some((0, 6)), Vec::new()));
    let mut rt = Runtime::new(app, field_view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let node = rt.core().tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap();
    assert_eq!(node.text_spec().unwrap().content, "bold日本 end");
    // Caret rect is computed without panic and sits inside the field.
    let el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("field")).unwrap();
    let caret = el.caret.expect("caret rect during IME preedit with conceal");
    assert!(caret[0] > el.rect[0] && caret[0] < el.rect[0] + el.rect[2]);
}
