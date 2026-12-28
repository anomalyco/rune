//! Headless tests for `CodeEditor::line_room`, `CodeEditor::line_button`, and
//! `CodeEditor::on_line_hover`, including editable fields inside rooms of read-only editors.

use rune::rune_json::Value;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, el, text_input};

use super::{CodeEditor, FoldRange, GutterPhase, PAD_Y};
use crate::Kit;

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn line_rooms_stack_shift_gutter_folds_active_line_and_presses_and_skip_hidden() {
    const SRC: &str = "l0\nl1\nl2\nfn f() {\n    body();\n}\nfn g() {\n    more();\n}\n";
    struct S {
        code: TextEdit,
        with_rooms: bool,
        pressed: Vec<usize>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .fold(FoldRange::collapsed(3, 5))
            .fold(FoldRange::expanded(6, 8))
            .on_edit(|st: &mut S| &mut st.code)
            .on_gutter_press(|st: &mut S, ev, _| {
                if ev.phase == GutterPhase::Down {
                    st.pressed.push(ev.line);
                }
                true
            });
        if s.with_rooms {
            ed = ed
                .line_room(1, 30.0, el().key("room-1a"))
                .line_room(1, 20.0, el().key("room-1b"))
                // Inside collapsed fold 3..=5 -> omitted.
                .line_room(4, 40.0, el().key("room-hidden"))
                // Out of bounds and non-positive -> omitted.
                .line_room(99, 40.0, el().key("room-oob"))
                .line_room(0, 0.0, el().key("room-zero"));
        }
        col().w(440.0).h(400.0).child(ed.build(&k))
    }

    let mut code = TextEdit::new(SRC);
    // Place caret on source line 2 (below the rooms under line 1).
    let l2_start = SRC.find("l2").unwrap();
    code.set_selection(l2_start, l2_start);

    let mut rt = Runtime::new(S { code, with_rooms: false, pressed: Vec::new() }, view, (440.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);
    let base_active_y = find(&rt, "active-line").expect("active-line").rect[1];
    let base_gutter_active_y = find(&rt, "gutter-active-line").expect("gutter-active-line").rect[1];
    let base_fold3_y = find(&rt, "fold-3").expect("fold-3").rect[1];
    let base_fold6_y = find(&rt, "fold-6").expect("fold-6").rect[1];
    assert!(find(&rt, "gutter-numbers-0").is_none(), "no split segments when no rooms are used");

    rt.update(|s, _| s.with_rooms = true);
    settle(&mut rt);

    let r1a = find(&rt, "room-1a").expect("room-1a").rect;
    let r1b = find(&rt, "room-1b").expect("room-1b").rect;
    assert!((r1a[3] - 30.0).abs() < 0.5, "room-1a height: {r1a:?}");
    assert!((r1b[3] - 20.0).abs() < 0.5, "room-1b height: {r1b:?}");
    assert!((r1b[1] - (r1a[1] + r1a[3])).abs() < 1.0, "rooms under one line must stack in call order: {r1a:?} {r1b:?}");
    assert!(find(&rt, "room-hidden").is_none(), "room under folded line must be omitted");
    assert!(find(&rt, "room-oob").is_none(), "out-of-bounds room must be omitted");
    assert!(find(&rt, "room-zero").is_none(), "zero-height room must be omitted");

    let shift = 50.0;
    assert!((find(&rt, "active-line").unwrap().rect[1] - (base_active_y + shift)).abs() < 1.0);
    assert!((find(&rt, "gutter-active-line").unwrap().rect[1] - (base_gutter_active_y + shift)).abs() < 1.0);
    assert!((find(&rt, "fold-3").unwrap().rect[1] - (base_fold3_y + shift)).abs() < 1.0);
    assert!((find(&rt, "fold-6").unwrap().rect[1] - (base_fold6_y + shift)).abs() < 1.0);

    let seg0 = find(&rt, "gutter-numbers-0").expect("first number segment");
    let seg1 = find(&rt, "gutter-numbers-1").expect("second number segment");
    assert_eq!(seg0.text.as_deref(), Some("1\n2"));
    assert!(seg1.text.as_deref().is_some_and(|t| t.starts_with("3\n4\n7")), "got {:?}", seg1.text);
    assert!((seg1.rect[1] - find(&rt, "gutter-active-line").unwrap().rect[1]).abs() < 1.0);

    // Gutter press beside the room counts as line 1; press on shifted line 2 hits line 2.
    let gutter = find(&rt, "gutter").expect("gutter").rect;
    let gx = gutter[0] + 6.0;
    let room_mid_y = r1a[1] + 15.0;
    rt.pointer_down(gx, room_mid_y);
    rt.pointer_up(gx, room_mid_y);
    settle(&mut rt);
    let l2_mid_y = find(&rt, "gutter-active-line").unwrap().rect[1] + 4.0;
    rt.pointer_down(gx, l2_mid_y);
    rt.pointer_up(gx, l2_mid_y);
    settle(&mut rt);
    assert_eq!(rt.state.pressed, vec![1, 2]);
}

#[test]
fn line_button_overlays_number_without_widening_gutter_and_receives_press() {
    struct S {
        code: TextEdit,
        show_btn: bool,
        clicks: usize,
        gutter_downs: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .fold(FoldRange::collapsed(2, 3))
            .on_edit(|st: &mut S| &mut st.code)
            .on_gutter_press(|st: &mut S, ev, _| {
                if ev.phase == GutterPhase::Down {
                    st.gutter_downs += 1;
                }
                true
            });
        if s.show_btn {
            let plus = el()
                .key("add-comment")
                .role("button")
                .label("Add comment")
                .size(14.0, 14.0)
                .on_press(|st: &mut S| st.clicks += 1);
            ed = ed
                .line_button(1, plus)
                .line_button(3, el().key("hidden-btn").size(14.0, 14.0))
                .line_button(42, el().key("oob-btn").size(14.0, 14.0));
        }
        col().w(400.0).h(240.0).child(ed.build(&k))
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("a\nb\nc {\n}\nd"), show_btn: false, clicks: 0, gutter_downs: 0 },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let base_w = find(&rt, "gutter").unwrap().rect[2];

    rt.update(|s, _| s.show_btn = true);
    settle(&mut rt);
    let with_w = find(&rt, "gutter").unwrap().rect[2];
    assert!((with_w - base_w).abs() < 0.01, "line_button must not widen gutter: {base_w} vs {with_w}");
    assert!(find(&rt, "hidden-btn").is_none());
    assert!(find(&rt, "oob-btn").is_none());

    let btn = find(&rt, "add-comment").expect("add-comment button").rect;
    let fold2 = find(&rt, "fold-2").expect("fold-2").rect;
    assert!(btn[0] + btn[2] <= fold2[0] + 0.5, "line_button must sit left of the fold lane: btn={btn:?} fold={fold2:?}");

    let (cx, cy) = (btn[0] + btn[2] * 0.5, btn[1] + btn[3] * 0.5);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.state.gutter_downs, 0, "pressing line_button must not trigger gutter press");
}

#[test]
fn on_line_hover_tracks_gutter_text_blank_space_rooms_and_leave() {
    struct S {
        code: TextEdit,
        events: Vec<Option<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().w(440.0).h(320.0).child(
            CodeEditor::new(&s.code)
                .line_room(1, 40.0, el().key("room"))
                .on_line_hover(|st: &mut S, line, _| st.events.push(line))
                .build(&k),
        )
    }

    let k = Kit::neutral(true);
    let line_px = k.ty.mono.line_px();
    let mut rt = Runtime::new(
        S { code: TextEdit::new("a\nb\nc"), events: Vec::new() },
        view,
        (440.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let body = find(&rt, "body").expect("body").rect;
    let gutter = find(&rt, "gutter").expect("gutter").rect;
    let y0 = body[1] + PAD_Y + line_px * 0.5;
    let y1 = body[1] + PAD_Y + line_px * 1.5;
    let y_room = body[1] + PAD_Y + line_px * 2.0 + 20.0;
    let y2 = body[1] + PAD_Y + line_px * 2.0 + 40.0 + line_px * 0.5;

    // Over gutter of line 0.
    rt.pointer_move(gutter[0] + 6.0, y0);
    settle(&mut rt);
    // Same line over trailing blank space -> deduplicated.
    rt.pointer_move(body[0] + body[2] - 20.0, y0);
    settle(&mut rt);
    // Trailing blank space on line 1.
    rt.pointer_move(body[0] + body[2] - 20.0, y1);
    settle(&mut rt);
    // Beside the room under line 1 -> still line 1 (deduplicated).
    rt.pointer_move(gutter[0] + 6.0, y_room);
    settle(&mut rt);
    // Shifted line 2.
    rt.pointer_move(body[0] + body[2] - 20.0, y2);
    settle(&mut rt);
    // Leave editor completely.
    rt.pointer_move(10.0, 310.0);
    settle(&mut rt);

    assert_eq!(rt.state.events, vec![Some(0), Some(1), Some(2), None]);
}

#[test]
fn text_input_inside_room_of_read_only_editor_accepts_text_and_is_not_read_only() {
    struct S {
        code: TextEdit,
        reply: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let composer = text_input(&s.reply, k.ty.mono)
            .key("reply-input")
            .label("Reply")
            .on_edit(|st: &mut S| &mut st.reply);
        col().w(440.0).h(260.0).child(
            CodeEditor::new(&s.code)
                .read_only(true)
                .on_edit(|st: &mut S| &mut st.code)
                .line_room(0, 36.0, composer)
                .build(&k),
        )
    }

    let mut rt = Runtime::new(
        S { code: TextEdit::new("let x = 1;\nlet y = 2;"), reply: TextEdit::new("") },
        view,
        (440.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let r = find(&rt, "reply-input").expect("reply-input").rect;
    rt.pointer_move(r[0] + 10.0, r[1] + r[3] * 0.5);
    rt.pointer_down(r[0] + 10.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 10.0, r[1] + r[3] * 0.5);
    settle(&mut rt);
    assert!(rt.state.reply.focused, "reply field inside room should take focus");

    rt.key(KeyEvent { key: Key::Text("hi".into()), mods: Mods::default() });
    settle(&mut rt);
    assert_eq!(rt.state.reply.text, "hi", "reply field inside read-only editor must accept typing");
    assert_eq!(rt.state.code.text, "let x = 1;\nlet y = 2;", "host editor must remain unchanged");

    let tree = rt.accessibility_json();
    let reply_node = find_a11y(&tree, "reply-input").expect("reply-input in a11y tree");
    let reply_states: Vec<&str> = reply_node["states"]
        .as_array()
        .map_or(Vec::new(), |a| a.iter().filter_map(Value::as_str).collect());
    assert!(!reply_states.contains(&"read-only"), "reply-input must not be reported read-only: {reply_states:?}");
}
