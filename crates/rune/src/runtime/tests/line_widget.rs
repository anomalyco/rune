//! Headless Runtime tests for `El::line_widget` full-width block widgets in `text_input`.

use super::*;
use crate::color::Color;
use crate::el::{col, el, row, text, text_input};
use crate::{Cursor, Env, Ime, Key, KeyEvent, LineWidgetHeight, Live, Mods, ScrollSpec, TextEdit, TextStyle};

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
                .find(|(_, n)| matches!(n.role(), rune_a11y::Role::MultilineTextInput | rune_a11y::Role::TextInput))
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
    let field_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap();
    let flow = field_node.text_layout().unwrap().view();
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

fn sample_table_widget(rows: usize) -> El {
    let mut table = col()
        .key("tbl")
        .fill(WIDGET_BG)
        .padding(8.0)
        .gap(4.0);
    for r in 0..rows {
        let cell_a = text(format!("Row {r} alpha beta gamma delta"))
            .font(body_style())
            .wrap()
            .grow(1.0)
            .shrink()
            .min_w(0.0);
        let cell_b = text(format!("Column B description for item {r} with extra wrapping words"))
            .font(body_style())
            .wrap()
            .grow(1.0)
            .shrink()
            .min_w(0.0);
        table = table.child(
            row()
                .key(format!("trow-{r}"))
                .w_full()
                .gap(8.0)
                .child(cell_a)
                .child(cell_b),
        );
    }
    table
}

#[test]
fn line_widget_auto_measures_wrapped_table_shifts_lines_and_reflows_on_width_change() {
    struct S {
        edit: TextEdit,
        with_widget: bool,
        use_viewport_width: bool,
        width: f32,
    }
    const DOC: &str = "Header line\n| A | B |\nAfter table";
    const LINE1_BYTE: usize = 12;
    const LINE2_BYTE: usize = 22;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut field = text_input(&s.edit, body_style())
            .key("field")
            .padding(10.0);
        field = if s.use_viewport_width {
            field.w_full()
        } else {
            field.w(s.width)
        };
        if s.with_widget {
            field = field.line_widget_auto(LINE1_BYTE, sample_table_widget(3));
        }
        col().key("root").w_full().padding(12.0).child(field)
    }

    for scale in [1.0f32, 2.0f32] {
        let mut rt_plain = Runtime::new(
            S { edit: TextEdit::new(DOC), with_widget: false, use_viewport_width: false, width: 320.0 },
            view,
            (400.0, 600.0),
            Env::new(true, scale),
        );
        rt_plain.frame(0.0);
        let plain_field = find_rect(&rt_plain, "field").unwrap();
        let plain_l1 = rt_plain.text_line("field", LINE1_BYTE).unwrap();
        let plain_l2 = rt_plain.text_line("field", LINE2_BYTE).unwrap();

        let mut rt = Runtime::new(
            S { edit: TextEdit::new(DOC), with_widget: true, use_viewport_width: false, width: 320.0 },
            view,
            (400.0, 600.0),
            Env::new(true, scale),
        );
        // Frame 1 must already reserve the exact measured table height with zero overlap flicker.
        rt.frame(0.0);
        let field = find_rect(&rt, "field").unwrap();
        let l1 = rt.text_line("field", LINE1_BYTE).unwrap();
        let l2 = rt.text_line("field", LINE2_BYTE).unwrap();
        let tbl = find_rect(&rt, "tbl").expect("auto-height table mounted");

        let content_x = field[0] + 10.0;
        let content_w = field[2] - 20.0;
        assert!(tbl[3] > 60.0, "scale {scale}: measured table height should exceed single line: {tbl:?}");
        assert!((tbl[0] - content_x).abs() < 0.5 && (tbl[2] - content_w).abs() < 0.5, "scale {scale}: tbl width: {tbl:?}");
        assert!((l1.rect[1] - plain_l1.rect[1]).abs() < 0.5, "scale {scale}: line 1 unaffected");
        assert!((tbl[1] - (l1.rect[1] + l1.rect[3])).abs() < 0.5, "scale {scale}: tbl sits directly below line 1");
        assert!(
            (l2.rect[1] - (tbl[1] + tbl[3])).abs() < 0.5,
            "scale {scale}: line 2 starts immediately after measured table: l2={:?} tbl={tbl:?}",
            l2.rect,
        );
        assert!(
            (l2.rect[1] - (plain_l2.rect[1] + tbl[3])).abs() < 0.5,
            "scale {scale}: line 2 shifted by exact measured height",
        );
        assert!(
            (field[3] - (plain_field[3] + tbl[3])).abs() < 0.5,
            "scale {scale}: field height grew by exact measured table height",
        );

        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "scale {scale}: PaintKeep zero mismatches");

        // Narrow the field: wrapped table cells take more lines, increasing measured height on the same frame.
        let h_wide = tbl[3];
        rt.update(|s, tx| {
            s.width = 160.0;
            tx.instant();
        });
        rt.frame(2.0 / 60.0);
        let field_narrow = find_rect(&rt, "field").unwrap();
        let l1_narrow = rt.text_line("field", LINE1_BYTE).unwrap();
        let l2_narrow = rt.text_line("field", LINE2_BYTE).unwrap();
        let tbl_narrow = find_rect(&rt, "tbl").unwrap();
        assert!(
            tbl_narrow[3] > h_wide + 20.0,
            "scale {scale}: narrower field wraps cells taller: wide={h_wide} narrow={}",
            tbl_narrow[3],
        );
        assert!((tbl_narrow[2] - (field_narrow[2] - 20.0)).abs() < 0.5);
        assert!((tbl_narrow[1] - (l1_narrow.rect[1] + l1_narrow.rect[3])).abs() < 0.5);
        assert!(
            (l2_narrow.rect[1] - (tbl_narrow[1] + tbl_narrow[3])).abs() < 0.5,
            "scale {scale}: line 2 tracks taller narrow table with zero overlap",
        );
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0);

        // Widen back to 320pt: table shrinks back to original height cleanly.
        rt.update(|s, tx| {
            s.width = 320.0;
            tx.instant();
        });
        rt.frame(3.0 / 60.0);
        let tbl_restored = find_rect(&rt, "tbl").unwrap();
        let l2_restored = rt.text_line("field", LINE2_BYTE).unwrap();
        assert!((tbl_restored[3] - h_wide).abs() < 0.5, "scale {scale}: restored height matches wide");
        assert!((l2_restored.rect[1] - (tbl_restored[1] + tbl_restored[3])).abs() < 0.5);
        assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
    }

    // Viewport resize (`CommitKind::Relayout` with `.w_full()`) re-measures auto-height widgets without view rebuild.
    let mut rt_vp = Runtime::new(
        S { edit: TextEdit::new(DOC), with_widget: true, use_viewport_width: true, width: 320.0 },
        view,
        (360.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_vp.frame(0.0);
    let tbl_vp_wide = find_rect(&rt_vp, "tbl").unwrap();
    rt_vp.set_viewport((180.0, 600.0), 1.0);
    rt_vp.frame(1.0 / 60.0);
    let tbl_vp_narrow = find_rect(&rt_vp, "tbl").unwrap();
    let l2_vp_narrow = rt_vp.text_line("field", LINE2_BYTE).unwrap();
    assert!(tbl_vp_narrow[3] > tbl_vp_wide[3] + 20.0, "viewport relayout re-measured taller table");
    assert!((l2_vp_narrow.rect[1] - (tbl_vp_narrow[1] + tbl_vp_narrow[3])).abs() < 0.5);
    assert_eq!(rt_vp.core().paint.keep_check_mismatches(), 0);
}

#[test]
fn line_widget_auto_caret_selection_hit_test_scroll_dynamic_content_and_guards() {
    struct S {
        edit: TextEdit,
        rows: usize,
        clicks: usize,
        with_fixed_above: bool,
    }
    const DOC: &str = "abcdef\nghijkl\nmnopqr";
    const L1_START: usize = 7;
    const L2_START: usize = 14;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let widget = if s.rows == 0 {
            el().key("auto-w")
        } else {
            let mut body = col().key("auto-w").fill(WIDGET_BG).padding(6.0).gap(4.0);
            body = body.child(
                el().key("wbtn")
                    .w(72.0)
                    .h(26.0)
                    .fill(BTN_BG)
                    .on_press(|st: &mut S| st.clicks += 1)
                    .child(text("Run").font(body_style())),
            );
            for r in 0..s.rows {
                body = body.child(
                    text(format!("Dynamic auto-measured row {r} with wrapping copy"))
                        .font(body_style())
                        .wrap(),
                );
            }
            body
        };

        let mut field = text_input(&s.edit, body_style())
            .key("field")
            .w(240.0)
            .padding(6.0)
            .on_edit(|st: &mut S| &mut st.edit);
        if s.with_fixed_above {
            field = field.line_widget(0, 30.0, el().key("fixed-w").fill(BTN_BG));
        }
        field = field.line_widget_with_height(0, LineWidgetHeight::Auto, widget);

        col()
            .key("scroller")
            .w(240.0)
            .h(220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(field)
    }

    let mut edit = TextEdit::new(DOC);
    edit.focused = true;
    edit.set_caret(3);
    let mut rt = Runtime::new(
        S { edit, rows: 2, clicks: 0, with_fixed_above: false },
        view,
        (280.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let l0 = rt.text_line("field", 0).unwrap().rect;
    let l1 = rt.text_line("field", L1_START).unwrap().rect;
    let auto_r = find_rect(&rt, "auto-w").unwrap();
    let btn_r = find_rect(&rt, "wbtn").unwrap();
    assert!(auto_r[3] > 50.0, "auto widget measured positive height: {auto_r:?}");
    assert!((auto_r[1] - (l0[1] + l0[3])).abs() < 0.5, "auto widget starts directly below line 0");
    assert!((l1[1] - (auto_r[1] + auto_r[3])).abs() < 0.5, "line 1 starts below auto widget");

    // 1. Click button inside auto-height widget fires handler without moving caret.
    rt.pointer_down(btn_r[0] + btn_r[2] * 0.5, btn_r[1] + btn_r[3] * 0.5);
    rt.pointer_up(btn_r[0] + btn_r[2] * 0.5, btn_r[1] + btn_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.state.edit.focus, 3);

    // 2. Up/Down arrow navigation & Shift+Down selection cross the measured gap cleanly.
    send_key(&mut rt, Key::Down, Mods::default());
    assert!(rt.state.edit.focus > L1_START && rt.state.edit.focus < L2_START - 1);
    let on_l1 = rt.state.edit.focus;
    send_key(&mut rt, Key::Up, Mods::default());
    assert_eq!(rt.state.edit.focus, 3);

    send_key(&mut rt, Key::Down, Mods { shift: true, ..Mods::default() });
    assert_eq!(rt.state.edit.anchor, 3);
    assert_eq!(rt.state.edit.focus, on_l1);
    let field_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("field")).unwrap();
    let flow = field_node.text_layout().unwrap().view();
    let sel_boxes = flow.range_boxes(3, on_l1, false);
    assert_eq!(sel_boxes.len(), 2);
    assert!(
        sel_boxes[1].0.y0 - sel_boxes[0].0.y1 >= auto_r[3] - 1.0,
        "selection skips measured gap cleanly: sel={sel_boxes:?} gap_h={}",
        auto_r[3],
    );

    // 3. Clicking shifted line 1 hits inside line 1.
    let l1_now = rt.text_line("field", L1_START).unwrap().rect;
    rt.pointer_down(l1_now[0] + 16.0, l1_now[1] + l1_now[3] * 0.5);
    rt.pointer_up(l1_now[0] + 16.0, l1_now[1] + l1_now[3] * 0.5);
    rt.frame(2.0 / 60.0);
    assert!(rt.state.edit.focus >= L1_START && rt.state.edit.focus < L2_START);

    // 4. Growing child content (with field text & width unchanged) re-measures on same frame & scrolls.
    let h_2rows = auto_r[3];
    rt.update(|s, tx| {
        s.rows = 6;
        tx.instant();
    });
    rt.frame(3.0 / 60.0);
    let auto_tall = find_rect(&rt, "auto-w").unwrap();
    let l1_tall = rt.text_line("field", L1_START).unwrap().rect;
    assert!(auto_tall[3] > h_2rows + 60.0, "growing content re-measured taller: {h_2rows} -> {}", auto_tall[3]);
    assert!((l1_tall[1] - (auto_tall[1] + auto_tall[3])).abs() < 0.5);

    // Wheel scroll moves the tall auto-height widget cleanly inside the scrollport.
    let y_before_scroll = auto_tall[1];
    rt.wheel(120.0, 70.0, -40.0);
    rt.frame(4.0 / 60.0);
    let y_after_scroll = find_rect(&rt, "auto-w").unwrap()[1];
    assert!(y_after_scroll < y_before_scroll - 5.0, "auto widget scrolls with field");

    // 5. Shrinking child to empty zero-height collapses the gap cleanly back to 0 without stale cache.
    rt.update(|s, tx| {
        s.rows = 0;
        tx.instant();
    });
    rt.frame(5.0 / 60.0);
    let auto_zero = find_rect(&rt, "auto-w").unwrap();
    let l0_zero = rt.text_line("field", 0).unwrap().rect;
    let l1_zero = rt.text_line("field", L1_START).unwrap().rect;
    assert!(auto_zero[3].abs() < 0.5, "empty auto widget collapses to 0 height: {auto_zero:?}");
    assert!((l1_zero[1] - (l0_zero[1] + l0_zero[3])).abs() < 0.5, "line 1 returns directly below line 0");
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);

    // 6. Mixing fixed-height and auto-height widgets on the same line stacks them accurately.
    rt.update(|s, tx| {
        s.rows = 2;
        s.with_fixed_above = true;
        tx.instant();
    });
    rt.frame(6.0 / 60.0);
    let fixed_r = find_rect(&rt, "fixed-w").unwrap();
    let stacked_auto = find_rect(&rt, "auto-w").unwrap();
    let l1_stacked = rt.text_line("field", L1_START).unwrap().rect;
    assert!((fixed_r[3] - 30.0).abs() < 0.5);
    assert!((stacked_auto[1] - (fixed_r[1] + 30.0)).abs() < 0.5, "auto widget stacks below fixed widget");
    assert!((l1_stacked[1] - (stacked_auto[1] + stacked_auto[3])).abs() < 0.5);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);

    // 7. No-op guards for auto-height and explicit `LineWidgetHeight::Fixed`.
    let e_plain = TextEdit::new("café");
    assert!(el().line_widget_auto(0, el()).children.is_empty());
    assert!(text("hi").line_widget_auto(0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_auto(4, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_auto(99, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).single_line().line_widget_auto(0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_auto(0, el()).single_line().children.is_empty());
    assert!(text_input(&e_plain, body_style()).secure().line_widget_auto(0, el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_auto(0, el()).secure().children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_with_height(0, LineWidgetHeight::Fixed(0.0), el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_with_height(0, LineWidgetHeight::Fixed(-5.0), el()).children.is_empty());
    assert!(text_input(&e_plain, body_style()).line_widget_with_height(0, LineWidgetHeight::Fixed(f32::INFINITY), el()).children.is_empty());
}

#[test]
fn line_widget_auto_remeasures_during_live_width_resize() {
    struct S {
        edit: TextEdit,
        pane_w: Live<f32>,
    }
    const DOC: &str = "Top\nBottom";
    const BOTTOM_BYTE: usize = 4;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = text_input(&s.edit, body_style())
            .key("field")
            .w_full()
            .padding(8.0)
            .line_widget_auto(0, sample_table_widget(3));
        col().key("root").w_full().h_full().child(
            col()
                .key("pane")
                .w(320.0)
                .live_width(&s.pane_w)
                .child(field),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::new(DOC), pane_w: Live::new(320.0) },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);

    let tbl_wide = find_rect(&rt, "tbl").unwrap();
    let bot_wide = rt.text_line("field", BOTTOM_BYTE).unwrap().rect;
    assert!((bot_wide[1] - (tbl_wide[1] + tbl_wide[3])).abs() < 0.5);

    // Narrow via `Live<f32>` in-place `live_size` pass (no view rebuild).
    rt.state.pane_w.set(160.0);
    rt.frame(1.0 / 60.0);
    let tbl_narrow = find_rect(&rt, "tbl").unwrap();
    let bot_narrow = rt.text_line("field", BOTTOM_BYTE).unwrap().rect;
    assert!(
        tbl_narrow[3] > tbl_wide[3] + 20.0,
        "live_width narrow re-measured taller table: {} -> {}",
        tbl_wide[3],
        tbl_narrow[3],
    );
    assert!((bot_narrow[1] - (tbl_narrow[1] + tbl_narrow[3])).abs() < 0.5);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
}

#[test]
fn line_widget_auto_nested_inside_fixed_height_outer_widget() {
    struct S {
        outer_edit: TextEdit,
        inner_edit: TextEdit,
        width: f32,
    }
    const OUTER_DOC: &str = "Outer top\nOuter bottom";
    const INNER_DOC: &str = "Inner line 0\nInner line 1";
    const INNER_L1: usize = 13;

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let inner_field = text_input(&s.inner_edit, body_style())
            .key("inner-field")
            .w_full()
            .padding(6.0)
            .line_widget_auto(0, sample_table_widget(2));
        let outer_widget = col()
            .key("outer-w")
            .fill(BTN_BG)
            .padding(8.0)
            .gap(6.0)
            .child(inner_field)
            .child(el().key("inner-sib").w_full().h(20.0).fill(WIDGET_BG));
        let outer_field = text_input(&s.outer_edit, body_style())
            .key("outer-field")
            .w(s.width)
            .padding(8.0)
            .line_widget(0, 480.0, outer_widget);
        col().key("root").padding(10.0).child(outer_field)
    }

    let mut rt = Runtime::new(
        S {
            outer_edit: TextEdit::new(OUTER_DOC),
            inner_edit: TextEdit::new(INNER_DOC),
            width: 340.0,
        },
        view,
        (420.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let outer_w = find_rect(&rt, "outer-w").expect("outer fixed widget mounted");
    let inner_field = find_rect(&rt, "inner-field").expect("nested text_input mounted");
    let inner_sib = find_rect(&rt, "inner-sib").expect("sibling below nested field mounted");
    let inner_tbl = find_rect(&rt, "tbl").expect("nested auto table mounted");
    let inner_l0 = rt.text_line("inner-field", 0).unwrap().rect;
    let inner_l1 = rt.text_line("inner-field", INNER_L1).unwrap().rect;

    let expected_inner_content_w = outer_w[2] - 16.0 - 12.0;
    assert!(
        (inner_tbl[2] - expected_inner_content_w).abs() < 0.5,
        "nested auto table measured at inner field width: tbl={inner_tbl:?} expected_w={expected_inner_content_w}",
    );
    assert!(inner_tbl[3] > 40.0, "nested auto table measured positive height: {inner_tbl:?}");
    assert!((inner_tbl[1] - (inner_l0[1] + inner_l0[3])).abs() < 0.5);
    assert!(
        (inner_l1[1] - (inner_tbl[1] + inner_tbl[3])).abs() < 0.5,
        "inner line 1 sits below nested auto table with zero overlap: l1={inner_l1:?} tbl={inner_tbl:?}",
    );
    assert!(
        (inner_sib[1] - (inner_field[1] + inner_field[3] + 6.0)).abs() < 0.5,
        "sibling inside fixed outer widget sits below expanded inner field: sib={inner_sib:?} field={inner_field:?}",
    );
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);

    // Narrow the outer field: inner auto table wraps taller and pushes both inner line 1 and sibling down.
    let h_wide = inner_tbl[3];
    rt.update(|s, tx| {
        s.width = 180.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let inner_field_n = find_rect(&rt, "inner-field").unwrap();
    let inner_sib_n = find_rect(&rt, "inner-sib").unwrap();
    let inner_tbl_n = find_rect(&rt, "tbl").unwrap();
    let inner_l1_n = rt.text_line("inner-field", INNER_L1).unwrap().rect;
    assert!(
        inner_tbl_n[3] > h_wide + 20.0,
        "narrowing outer field re-measured nested auto table taller: {h_wide} -> {}",
        inner_tbl_n[3],
    );
    assert!((inner_l1_n[1] - (inner_tbl_n[1] + inner_tbl_n[3])).abs() < 0.5);
    assert!((inner_sib_n[1] - (inner_field_n[1] + inner_field_n[3] + 6.0)).abs() < 0.5);
    assert_eq!(rt.core().paint.keep_check_mismatches(), 0);
}

#[test]
fn line_widgets_batches_valid_entries_and_skips_invalid_ones() {
    let edit = TextEdit::new("café\nsecond\nthird");
    let second = "café\n".len();
    let batched = text_input(&edit, body_style()).line_widgets([
        (0, LineWidgetHeight::Fixed(24.0), el().key("w0")),
        (4, LineWidgetHeight::Fixed(10.0), el().key("bad-utf8")),
        (99, LineWidgetHeight::Auto, el().key("bad-oob")),
        (0, LineWidgetHeight::Fixed(0.0), el().key("bad-zero")),
        (0, LineWidgetHeight::Fixed(-3.0), el().key("bad-neg")),
        (0, LineWidgetHeight::Fixed(f32::NAN), el().key("bad-nan")),
        (second, LineWidgetHeight::Auto, el().key("w1")),
    ]);
    assert_eq!(batched.children.len(), 2);
    assert!(el().line_widgets([(0, LineWidgetHeight::Fixed(12.0), el())]).children.is_empty());
    assert!(text_input(&edit, body_style()).single_line().line_widgets([(0, LineWidgetHeight::Fixed(12.0), el())]).children.is_empty());
    assert!(text_input(&edit, body_style()).secure().line_widgets([(0, LineWidgetHeight::Fixed(12.0), el())]).children.is_empty());
    assert!(text_input(&edit, body_style()).line_widgets([]).children.is_empty());

    struct S {
        edit: TextEdit,
    }
    let mut rt = Runtime::new(
        S { edit },
        |s, _| {
            let second = "café\n".len();
            col().size(300.0, 300.0).child(
                text_input(&s.edit, body_style())
                    .key("field")
                    .w(300.0)
                    .line_widgets([
                        (0, LineWidgetHeight::Fixed(24.0), el().key("w0")),
                        (second, LineWidgetHeight::Fixed(16.0), el().key("w1")),
                    ]),
            )
        },
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(1.0 / 60.0);
    let w0 = find_rect(&rt, "w0").unwrap();
    let w1 = find_rect(&rt, "w1").unwrap();
    let l1 = rt.text_line("field", second).unwrap().rect;
    let l2 = rt.text_line("field", "café\nsecond\n".len()).unwrap().rect;
    assert!((w0[3] - 24.0).abs() < 0.5);
    assert!((l1[1] - (w0[1] + 24.0)).abs() < 0.5);
    assert!((w1[3] - 16.0).abs() < 0.5);
    assert!((l2[1] - (w1[1] + 16.0)).abs() < 0.5);
}
