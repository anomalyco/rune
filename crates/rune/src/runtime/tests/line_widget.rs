//! Headless Runtime tests for `El::line_widget` full-width block widgets in `text_input`.

use super::*;
use crate::color::Color;
use crate::el::{col, el, row, text, text_input};
use crate::{Cursor, Env, Ime, Key, KeyEvent, Mods, ScrollSpec, TextEdit, TextStyle};

const WIDGET_BG: Color = Color { r: 0.2, g: 0.4, b: 0.7, a: 1.0 };
const BTN_BG: Color = Color { r: 0.8, g: 0.3, b: 0.2, a: 1.0 };

fn body_style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn find_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

#[test]
fn line_widget_reserves_gap_shifts_lines_and_mounts_child_at_exact_rect() {
    struct S {
        edit: TextEdit,
        with_widgets: bool,
    }
    const DOC: &str = "alpha\nbeta\ngamma";
    const LINE1_BYTE: usize = 6;
    const LINE2_BYTE: usize = 11;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut field = text_input(&s.edit, body_style())
            .key("field")
            .w(300.0)
            .padding(10.0);
        if s.with_widgets {
            field = field
                .line_widget(0, 80.0, el().key("w0").fill(WIDGET_BG))
                .line_widget(LINE1_BYTE, 48.0, el().key("w1").fill(BTN_BG));
        }
        col().key("root").padding(12.0).child(field)
    }

    for scale in [1.0f32, 2.0f32] {
        let mut rt_plain = Runtime::new(
            S { edit: TextEdit::new(DOC), with_widgets: false },
            view,
            (400.0, 400.0),
            Env::new(true, scale),
        );
        rt_plain.frame(0.0);
        let plain_field = find_rect(&rt_plain, "field").unwrap();
        let plain_l0 = rt_plain.text_line("field", 0).unwrap();
        let plain_l1 = rt_plain.text_line("field", LINE1_BYTE).unwrap();
        let plain_l2 = rt_plain.text_line("field", LINE2_BYTE).unwrap();

        let mut rt = Runtime::new(
            S { edit: TextEdit::new(DOC), with_widgets: true },
            view,
            (400.0, 400.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        let field = find_rect(&rt, "field").unwrap();
        let l0 = rt.text_line("field", 0).unwrap();
        let l1 = rt.text_line("field", LINE1_BYTE).unwrap();
        let l2 = rt.text_line("field", LINE2_BYTE).unwrap();
        let w0 = find_rect(&rt, "w0").expect("w0 mounted");
        let w1 = find_rect(&rt, "w1").expect("w1 mounted");

        // Line 0 stays in place; line 1 shifts by +80; line 2 shifts by +128.
        assert!((l0.rect[1] - plain_l0.rect[1]).abs() < 0.5, "scale {scale}: l0 y unchanged");
        assert!((l1.rect[1] - (plain_l1.rect[1] + 80.0)).abs() < 0.5, "scale {scale}: l1 shifted by 80");
        assert!((l2.rect[1] - (plain_l2.rect[1] + 128.0)).abs() < 0.5, "scale {scale}: l2 shifted by 128");
        assert!((field[3] - (plain_field[3] + 128.0)).abs() < 0.5, "scale {scale}: field grew by 128");

        // Widgets occupy the exact full-width content box immediately below their anchor lines.
        let content_x = field[0] + 10.0;
        let content_w = field[2] - 20.0;
        assert!((w0[0] - content_x).abs() < 0.5 && (w0[2] - content_w).abs() < 0.5, "w0 full width: {w0:?}");
        assert!((w0[1] - (l0.rect[1] + l0.rect[3])).abs() < 0.5 && (w0[3] - 80.0).abs() < 0.5, "w0 y/h: {w0:?} l0={:?}", l0.rect);
        assert!((w1[0] - content_x).abs() < 0.5 && (w1[2] - content_w).abs() < 0.5, "w1 full width: {w1:?}");
        assert!((w1[1] - (l1.rect[1] + l1.rect[3])).abs() < 0.5 && (w1[3] - 48.0).abs() < 0.5, "w1 y/h: {w1:?} l1={:?}", l1.rect);

        // Text model and accessible value are completely unchanged.
        assert!(rt.state.edit.is_plain());
        assert_eq!(rt.state.edit.history_len(), (0, 0));
        let a11y_val = |r: &Runtime<S>| {
            r.accessibility_tree()
                .nodes
                .into_iter()
                .find(|(_, n)| matches!(n.role(), accesskit::Role::MultilineTextInput | accesskit::Role::TextInput))
                .and_then(|(_, n)| n.value().map(str::to_owned))
        };
        assert_eq!(a11y_val(&rt), a11y_val(&rt_plain));

        // Steady frame verifies PaintKeep has zero mismatches with line widgets.
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "scale {scale}: PaintKeep zero mismatches");
    }
}

#[test]
fn line_widget_pointer_clicks_reach_child_and_hit_test_lines_below_gap() {
    struct S {
        edit: TextEdit,
        clicks: usize,
    }
    const DOC: &str = "first line\nsecond line\nthird line";
    const LINE1_START: usize = 11;
    const LINE2_START: usize = 23;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let btn = el()
            .key("wbtn")
            .w(80.0)
            .h(32.0)
            .fill(BTN_BG)
            .on_press(|st: &mut S| st.clicks += 1)
            .child(text("Action").font(body_style()));
        let widget = row()
            .key("widget")
            .fill(WIDGET_BG)
            .padding(8.0)
            .child(btn);
        let field = text_input(&s.edit, body_style())
            .key("field")
            .w(300.0)
            .padding(8.0)
            .on_edit(|st: &mut S| &mut st.edit)
            .line_widget(0, 90.0, widget);
        col().key("root").padding(10.0).child(field)
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::new(DOC), clicks: 0 },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let l0 = rt.text_line("field", 0).unwrap().rect;
    let l1 = rt.text_line("field", LINE1_START).unwrap().rect;
    let l2 = rt.text_line("field", LINE2_START).unwrap().rect;
    let widget_r = find_rect(&rt, "widget").unwrap();
    let btn_r = find_rect(&rt, "wbtn").unwrap();

    // 1. Click on line 0 places caret on line 0.
    rt.pointer_down(l0[0] + 18.0, l0[1] + l0[3] * 0.5);
    rt.pointer_up(l0[0] + 18.0, l0[1] + l0[3] * 0.5);
    rt.frame(1.0 / 60.0);
    let caret_on_l0 = rt.state.edit.focus;
    assert!(caret_on_l0 > 0 && caret_on_l0 < LINE1_START, "caret on line 0: {caret_on_l0}");

    // 2. Hovering text shows I-beam; hovering widget gap shows non-Text cursor.
    rt.pointer_move(l0[0] + 10.0, l0[1] + l0[3] * 0.5);
    assert_eq!(rt.cursor(), Cursor::Text);
    rt.pointer_move(widget_r[0] + widget_r[2] - 12.0, widget_r[1] + widget_r[3] * 0.5);
    assert_ne!(rt.cursor(), Cursor::Text, "widget gap must not show I-beam text cursor");

    // 3. Clicking the button inside the widget fires its handler and leaves caret untouched.
    let bx = btn_r[0] + btn_r[2] * 0.5;
    let by = btn_r[1] + btn_r[3] * 0.5;
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1, "button inside widget received click");
    assert_eq!(rt.state.edit.focus, caret_on_l0, "clicking widget button must not move caret");

    // 4. Clicking non-interactive background inside the widget gap also does not move caret.
    let bg_x = widget_r[0] + widget_r[2] - 12.0;
    let bg_y = widget_r[1] + widget_r[3] * 0.5;
    rt.pointer_down(bg_x, bg_y);
    rt.pointer_up(bg_x, bg_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.state.edit.focus, caret_on_l0, "clicking widget background must not move caret");

    // 5. Clicking line 1 (below the 90pt gap) hits the exact character range on line 1.
    rt.pointer_down(l1[0] + 24.0, l1[1] + l1[3] * 0.5);
    rt.pointer_up(l1[0] + 24.0, l1[1] + l1[3] * 0.5);
    rt.frame(1.0 / 60.0);
    let caret_on_l1 = rt.state.edit.focus;
    assert!(
        caret_on_l1 > LINE1_START && caret_on_l1 < LINE2_START - 1,
        "click on shifted line 1 must hit inside 'second line', got {caret_on_l1} (range {LINE1_START}..{LINE2_START})",
    );

    // 6. Clicking line 2 hits inside 'third line'.
    rt.pointer_down(l2[0] + 20.0, l2[1] + l2[3] * 0.5);
    rt.pointer_up(l2[0] + 20.0, l2[1] + l2[3] * 0.5);
    rt.frame(1.0 / 60.0);
    let caret_on_l2 = rt.state.edit.focus;
    assert!(
        caret_on_l2 > LINE2_START && caret_on_l2 < DOC.len(),
        "click on shifted line 2 must hit inside 'third line', got {caret_on_l2}",
    );
}

#[test]
fn line_widget_up_down_arrow_navigation_crosses_gap_cleanly() {
    struct S {
        edit: TextEdit,
    }
    const DOC: &str = "abcdef\nghijkl\nmnopqr";
    const L1_START: usize = 7;
    const L2_START: usize = 14;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = text_input(&s.edit, body_style())
            .key("field")
            .w(280.0)
            .padding(6.0)
            .on_edit(|st: &mut S| &mut st.edit)
            .line_widget(0, 80.0, el().key("gap0").fill(WIDGET_BG))
            .line_widget(L1_START, 60.0, el().key("gap1").fill(BTN_BG));
        col().key("root").child(field)
    }

    let mut edit = TextEdit::new(DOC);
    edit.focused = true;
    edit.set_caret(3); // "abc|def"
    let mut rt = Runtime::new(S { edit }, view, (320.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Down across 80pt gap: line 0 -> line 1.
    send_key(&mut rt, Key::Down, Mods::default());
    assert!(
        rt.state.edit.focus > L1_START && rt.state.edit.focus < L2_START - 1,
        "Down crossed gap0 onto line 1: focus={}",
        rt.state.edit.focus,
    );
    let on_l1 = rt.state.edit.focus;

    // Down across 60pt gap: line 1 -> line 2.
    send_key(&mut rt, Key::Down, Mods::default());
    assert!(
        rt.state.edit.focus > L2_START && rt.state.edit.focus < DOC.len(),
        "Down crossed gap1 onto line 2: focus={}",
        rt.state.edit.focus,
    );

    // Up across 60pt gap: line 2 -> line 1.
    send_key(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.edit.focus, on_l1, "Up crossed gap1 back to exact column on line 1");

    // Up across 80pt gap: line 1 -> line 0.
    send_key(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.edit.focus, 3, "Up crossed gap0 back to byte 3 on line 0");

    // Shift+Down selects across gap0 without painting selection rects inside the gap.
    send_key(&mut rt, Key::Down, Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.edit.anchor, 3);
    assert_eq!(rt.state.edit.focus, on_l1);
    let field_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("field")).unwrap();
    let flow = field_node.text_layout.as_ref().unwrap().view();
    let sel_boxes = flow.range_boxes(3, on_l1, false);
    assert_eq!(sel_boxes.len(), 2, "selection across gap spans 2 text lines");
    assert!(sel_boxes[0].0.y1 <= 21.0, "line 0 selection stops before gap: {:?}", sel_boxes[0].0);
    assert!(sel_boxes[1].0.y0 >= 99.0, "line 1 selection starts after 80pt gap: {:?}", sel_boxes[1].0);
}

#[test]
fn line_widget_wrapped_paragraph_interior_gap_and_reflow() {
    struct S {
        edit: TextEdit,
        width: f32,
    }
    const DOC: &str = "one two three four five six seven eight nine ten eleven twelve";
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = text_input(&s.edit, body_style())
            .key("field")
            .w(s.width)
            .on_edit(|st: &mut S| &mut st.edit)
            .line_widget(0, 64.0, el().key("mid").fill(WIDGET_BG));
        col().key("root").child(field)
    }

    let mut edit = TextEdit::new(DOC);
    edit.focused = true;
    edit.set_caret(2);
    let mut rt = Runtime::new(S { edit, width: 120.0 }, view, (360.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let l0 = rt.text_line("field", 0).unwrap();
    let l1_byte = l0.next.expect("wrapped paragraph has a second visual line");
    let l1 = rt.text_line("field", l1_byte).unwrap();
    let mid = find_rect(&rt, "mid").unwrap();

    // Widget sits directly below visual line 0, and visual line 1 shifts down by 64pt.
    assert!((mid[1] - (l0.rect[1] + l0.rect[3])).abs() < 0.5, "mid below visual line 0: mid={mid:?} l0={:?}", l0.rect);
    assert!((mid[2] - 120.0).abs() < 0.5 && (mid[3] - 64.0).abs() < 0.5, "mid size: {mid:?}");
    assert!((l1.rect[1] - (mid[1] + 64.0)).abs() < 0.5, "visual line 1 below mid: l1={:?} mid={mid:?}", l1.rect);

    // Down arrow steps across interior gap from visual line 0 to visual line 1, Up steps back.
    send_key(&mut rt, Key::Down, Mods::default());
    assert!(rt.state.edit.focus >= l1_byte, "Down crossed interior gap onto visual line 1: {}", rt.state.edit.focus);
    send_key(&mut rt, Key::Up, Mods::default());
    assert!(rt.state.edit.focus < l1_byte, "Up crossed interior gap back to visual line 0: {}", rt.state.edit.focus);

    // Mouse click on visual line 1 below the gap hits inside visual line 1.
    rt.pointer_down(l1.rect[0] + 16.0, l1.rect[1] + l1.rect[3] * 0.5);
    rt.pointer_up(l1.rect[0] + 16.0, l1.rect[1] + l1.rect[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.focus >= l1_byte, "click on shifted visual line 1 hit >= {l1_byte}, got {}", rt.state.edit.focus);

    // Widening the field reflows and resizes the widget to the new full width.
    rt.update(|s, tx| {
        s.width = 240.0;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    let mid_wide = find_rect(&rt, "mid").unwrap();
    let l0_wide = rt.text_line("field", 0).unwrap();
    assert!((mid_wide[2] - 240.0).abs() < 0.5, "reflowed widget widened to 240: {mid_wide:?}");
    assert!((mid_wide[1] - (l0_wide.rect[1] + l0_wide.rect[3])).abs() < 0.5);
}

#[test]
fn line_widget_ime_preedit_concealed_stacking_scroll_and_noop_guards() {
    // 1. IME preedit shifts widget byte offsets cleanly so a widget on line 1 stays below line 1.
    struct ImeS {
        edit: TextEdit,
    }
    fn ime_view(s: &ImeS, _: &mut Cx<ImeS>) -> El {
        let l1 = s.edit.text.find("world").unwrap();
        let field = text_input(&s.edit, body_style())
            .key("field")
            .w(280.0)
            .on_edit(|st: &mut ImeS| &mut st.edit)
            .line_widget(l1, 50.0, el().key("w-ime").fill(WIDGET_BG));
        col().key("root").child(field)
    }
    let mut e = TextEdit::new("hello\nworld");
    e.focused = true;
    e.set_caret(2);
    let mut rt = Runtime::new(ImeS { edit: e }, ime_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let w_before = find_rect(&rt, "w-ime").unwrap();
    rt.ime(Ime::Preedit("日本語".to_owned(), Some((9, 9)), Vec::new()));
    rt.frame(1.0 / 60.0);
    let l1_during = rt.text_line("field", 6).unwrap().rect;
    let w_during = find_rect(&rt, "w-ime").unwrap();
    assert!((w_during[1] - (l1_during[1] + l1_during[3])).abs() < 0.5, "widget stayed below line 1 during IME preedit: w={w_during:?} l1={l1_during:?}");
    assert!((w_during[1] - w_before[1]).abs() < 0.5);

    // 2. Concealed range (#127) + line_widget (Obsidian Live Preview image syntax hidden).
    let mut ce = TextEdit::new("![alt](pic.png)\nBody line");
    ce.set_concealed(std::iter::once(0..15));
    fn conceal_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let field = text_input(s, body_style())
            .key("field")
            .w(260.0)
            .line_widget(0, 72.0, el().key("img-preview").fill(WIDGET_BG));
        col().key("root").child(field)
    }
    let mut rt_c = Runtime::new(ce, conceal_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_c.frame(0.0);
    let img_r = find_rect(&rt_c, "img-preview").unwrap();
    let body_l = rt_c.text_line("field", 16).unwrap().rect;
    assert!((img_r[3] - 72.0).abs() < 0.5);
    assert!((body_l[1] - (img_r[1] + 72.0)).abs() < 0.5, "Body line shifted below concealed-source image widget");

    // 3. Multiple widgets on same line stack in order + trailing empty line + scroll lockstep.
    fn scroll_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
        let field = text_input(s, body_style())
            .key("field")
            .w(240.0)
            .line_widget(0, 30.0, el().key("s0").fill(WIDGET_BG))
            .line_widget(0, 45.0, el().key("s1").fill(BTN_BG))
            .line_widget(4, 40.0, el().key("tail").fill(WIDGET_BG));
        col()
            .key("scroller")
            .w(240.0)
            .h(80.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(field)
    }
    let mut rt_s = Runtime::new(TextEdit::new("top\n"), scroll_view, (260.0, 120.0), Env::new(true, 1.0));
    rt_s.frame(0.0);
    let s0 = find_rect(&rt_s, "s0").unwrap();
    let s1 = find_rect(&rt_s, "s1").unwrap();
    let tail = find_rect(&rt_s, "tail").unwrap();
    assert!((s1[1] - (s0[1] + 30.0)).abs() < 0.5, "second widget on same line stacks below first: s0={s0:?} s1={s1:?}");
    assert!(tail[1] > s1[1] + 45.0, "trailing empty line widget mounts below trailing line: tail={tail:?}");
    rt_s.wheel(100.0, 40.0, -30.0);
    rt_s.frame(1.0 / 60.0);
    let s0_after = find_rect(&rt_s, "s0").unwrap();
    assert!(s0_after[1] < s0[1] - 5.0, "widget scrolls with field: {} -> {}", s0[1], s0_after[1]);

    // 4. No-op guards & builder-order safety.
    let e_plain = TextEdit::new("café");
    assert!(el().line_widget(0, 40.0, el()).children.is_empty());
    assert!(text("hi").line_widget(0, 40.0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget(0, 0.0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget(0, -10.0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget(0, f32::NAN, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget(4, 40.0, el()).children.is_empty()); // inside 'é'
    assert!(text_input(&e_plain, body_style()).line_widget(99, 40.0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).single_line().line_widget(0, 40.0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget(0, 40.0, el()).single_line().children.is_empty());
    assert!(text_input(&e_plain, body_style()).secure().line_widget(0, 40.0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget(0, 40.0, el()).secure().children.is_empty());
}
