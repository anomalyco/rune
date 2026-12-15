use super::*;
use crate::{Cx, El, Env, Ime, Key, KeyEvent, Mods, PhysicalInput, Runtime, TextEdit, TextStyle, col, text_input};

/// 1 where a double-click's word takes the space after it (Windows, `selectable::with_trailing_space`).
const WIN: usize = if cfg!(target_os = "windows") { 1 } else { 0 };

struct Form {
    single: TextEdit,
    multi: TextEdit,
    other: TextEdit,
    secret: TextEdit,
    secret_multi: TextEdit,
    pills: TextEdit,
    show_single: bool,
    presses: usize,
    drags: Vec<Phase>,
}

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn view(s: &Form, _: &mut Cx<Form>) -> El {
    let st = style();
    let mut root = col().w_full().h_full().padding(8.0).gap(8.0);
    if s.show_single {
        root = root.child(
            text_input(&s.single, st)
                .single_line()
                .key("single")
                .size(280.0, 24.0)
                .on_edit(|s: &mut Form| &mut s.single)
                .on_press(|s: &mut Form| s.presses += 1)
                .on_drag(|s: &mut Form, d, _| s.drags.push(d.phase))
                .on_input_key(|s: &mut Form, ev, _| {
                    if ev.key == Key::Function(2) {
                        s.single.insert("!");
                        return true;
                    }
                    false
                }),
        );
    }
    root.child(
        text_input(&s.multi, st)
            .key("multi")
            .size(280.0, 80.0)
            .on_edit(|s: &mut Form| &mut s.multi),
    )
    .child(
        text_input(&s.other, st)
            .single_line()
            .key("other")
            .size(280.0, 24.0)
            .on_edit(|s: &mut Form| &mut s.other),
    )
    .child(
        text_input(&s.secret, st)
            .single_line()
            .secure()
            .key("secret")
            .size(280.0, 24.0)
            .on_edit(|s: &mut Form| &mut s.secret),
    )
    .child(
        text_input(&s.secret_multi, st)
            .secure()
            .key("secret-multi")
            .size(280.0, 48.0)
            .on_edit(|s: &mut Form| &mut s.secret_multi),
    )
    .child(
        text_input(&s.pills, st)
            .single_line()
            .key("pills")
            .size(280.0, 24.0)
            .on_edit(|s: &mut Form| &mut s.pills),
    )
}

fn runtime() -> Runtime<Form> {
    let mut pills = TextEdit::new("").rich();
    pills.insert_pill("u:1", "@maya");
    pills.insert(" hello");
    pills.set_caret(0);
    let state = Form {
        single: TextEdit::new("make the title smaller"),
        multi: TextEdit::new("first line here\nsecond line there\nthird line end"),
        other: TextEdit::new("other words"),
        secret: TextEdit::new("correct horse battery"),
        secret_multi: TextEdit::new("line one secret\nline two secret"),
        pills,
        show_single: true,
        presses: 0,
        drags: Vec::new(),
    };
    let mut rt = Runtime::new(state, view, (320.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn rect_of(rt: &Runtime<Form>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
}

/// Window point `(x, y)` at `frac` (`0.0..1.0`) across the glyph cluster at `byte` in `key`.
fn point_in_cluster(rt: &Runtime<Form>, key: &str, byte: usize, frac: f32) -> (f32, f32) {
    let n = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
    let piece = n.text_layout().unwrap().view().piece_at(byte);
    let (l, byte) = (piece.layout, piece.shaped(byte));
    let s = rt.env.scale;
    let vc = l.lines().flat_map(|ln| ln.visual_clusters()).find(|vc| vc.cluster.text_range().contains(&byte)).unwrap();
    let (x0, adv) = (vc.x0, vc.x1 - vc.x0);
    let cur = crate::text::Cursor::from_byte_index(l, byte, Affinity::Downstream);
    let bb = crate::text::cursor_geometry(&cur, l, 1.0);
    let r = rect_of(rt, key);
    let ins = rt.tree.tables.node_inset(n);
    (
        r[0] + ins[0] + (x0 + adv * frac) / s,
        r[1] + ins[1] + (piece.y + (bb.y0 + bb.y1) * 0.5) / s,
    )
}

fn point_at_byte(rt: &Runtime<Form>, key: &str, byte: usize) -> (f32, f32) {
    point_in_cluster(rt, key, byte, 0.25)
}

fn click(rt: &mut Runtime<Form>, (x, y): (f32, f32)) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn double_and_triple_click_select_word_and_line_in_single_line_input() {
    let mut rt = runtime();
    let r = rect_of(&rt, "single");
    let (x, y) = (r[0] + 12.0, r[1] + r[3] * 0.5);

    // Unfocused first press focuses the input and places the caret inside "make".
    assert!(!rt.state.single.focused);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.single.focused);
    assert!(!rt.kbd.focus.keyboard(), "pointer focus does not turn on keyboard focus ring");
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);
    assert!(rt.state.single.focus > 0 && rt.state.single.focus < 4);

    // Second press within double_click_interval and CLICK_SLOP selects "make" (0..4), and on
    // Windows the space after it (0..5), as Chromium's double-click there does.
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (0, 4 + WIN));
    assert_eq!(rt.state.single.selected(), if WIN == 1 { "make " } else { "make" });

    // Third press selects the whole single-line text; fourth stays at three.
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (0, rt.state.single.text.len()));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (0, rt.state.single.text.len()));
}

#[test]
fn triple_click_in_multiline_input_selects_hard_line_paragraph() {
    let mut rt = runtime();
    let second = rt.state.multi.text.find("second").unwrap();
    let third = rt.state.multi.text.find("third").unwrap();
    let pt = point_at_byte(&rt, "multi", second + 2);

    click(&mut rt, pt);
    click(&mut rt, pt);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second, second + 6 + WIN));
    assert_eq!(rt.state.multi.selected(), if WIN == 1 { "second " } else { "second" });

    click(&mut rt, pt);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second, third));
    assert_eq!(rt.state.multi.selected(), "second line there\n");

    // Fourth click stays at three.
    click(&mut rt, pt);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second, third));
}

#[test]
fn click_drag_double_drag_and_triple_drag_extend_by_unit_in_both_directions() {
    let mut rt = runtime();
    let p_the = point_at_byte(&rt, "single", 6); // inside "the" (5..8)
    let p_smaller = point_at_byte(&rt, "single", 17); // inside "smaller" (15..22)
    let p_make = point_at_byte(&rt, "single", 1); // inside "make" (0..4)

    // Single-click drag selects by characters.
    rt.pointer_down(p_the.0, p_the.1);
    rt.frame(1.0 / 60.0);
    let start = rt.state.single.anchor;
    rt.pointer_move(p_smaller.0, p_smaller.1);
    rt.pointer_up(p_smaller.0, p_smaller.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.single.anchor, start);
    assert!(rt.state.single.focus > 15 && rt.state.single.focus < 22);

    // Wait past double_click_interval, then double-click "the" (5..8) and drag right into "smaller" (15..22).
    rt.frame(1.0);
    click(&mut rt, p_the);
    rt.pointer_down(p_the.0, p_the.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (5, 8 + WIN));
    rt.pointer_move(p_smaller.0, p_smaller.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (5, 22));
    assert_eq!(rt.state.single.selected(), "the title smaller");

    // Dragging back left into "make" (0..4) flips anchor to the far end of "the" (8) and focus to 0.
    rt.pointer_move(p_make.0, p_make.1);
    rt.pointer_up(p_make.0, p_make.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (8 + WIN, 0));
    assert_eq!(rt.state.single.selected(), if WIN == 1 { "make the " } else { "make the" });

    // Triple-click on line 2 of multi ("second line there\n") and drag down to line 3, then up to line 1.
    rt.frame(1.0);
    let second = rt.state.multi.text.find("second").unwrap();
    let third = rt.state.multi.text.find("third").unwrap();
    let len = rt.state.multi.text.len();
    let l1 = point_at_byte(&rt, "multi", 2);
    let l2 = point_at_byte(&rt, "multi", second + 2);
    let l3 = point_at_byte(&rt, "multi", third + 2);

    click(&mut rt, l2);
    click(&mut rt, l2);
    rt.pointer_down(l2.0, l2.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second, third));
    rt.pointer_move(l3.0, l3.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second, len));
    rt.pointer_move(l1.0, l1.1);
    rt.pointer_up(l1.0, l1.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (third, 0));
}

#[test]
fn double_click_drag_extends_by_word_across_paragraphs() {
    let mut rt = runtime();
    let text = &rt.state.multi.text;
    let line = text.find("line").unwrap();
    let second = text.find("second").unwrap();
    let end = text.find("end").unwrap();
    let start = point_at_byte(&rt, "multi", second + 2);
    let forward = point_at_byte(&rt, "multi", end + 1);
    let back = point_at_byte(&rt, "multi", line + 1);

    click(&mut rt, start);
    rt.pointer_down(start.0, start.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(forward.0, forward.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second, end + 3));
    rt.pointer_move(back.0, back.1);
    rt.pointer_up(back.0, back.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.multi.anchor, rt.state.multi.focus), (second + 6 + WIN, line));
}

#[test]
fn shift_click_extends_from_anchor_and_does_not_start_multiclick() {
    let mut rt = runtime();
    let p_make = point_at_byte(&rt, "single", 2);
    let p_title = point_at_byte(&rt, "single", 11);

    click(&mut rt, p_make);
    let anchor = rt.state.single.anchor;
    assert!(anchor > 0 && anchor < 4);

    // Shift+click at the same point right after a click extends (empty at anchor) instead of double-clicking.
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    click(&mut rt, p_make);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (anchor, anchor));

    // Shift+click further right extends from anchor to the clicked byte.
    click(&mut rt, p_title);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    assert_eq!(rt.state.single.anchor, anchor);
    assert!(rt.state.single.focus >= 9 && rt.state.single.focus <= 14);

    // Immediately clicking at p_title without Shift is a single click, not a double-click.
    click(&mut rt, p_title);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);
}

#[test]
fn secure_inputs_select_all_on_double_and_triple_click_and_stay_pristine() {
    let mut rt = runtime();
    assert!(rt.state.secret.is_pristine());
    assert!(rt.state.secret_multi.is_pristine());

    let r1 = rect_of(&rt, "secret");
    let pt1 = (r1[0] + 12.0, r1[1] + r1[3] * 0.5);
    click(&mut rt, pt1);
    assert!(rt.state.secret.is_pristine());
    assert_eq!(rt.state.secret.anchor, rt.state.secret.focus);
    click(&mut rt, pt1);
    assert_eq!((rt.state.secret.anchor, rt.state.secret.focus), (0, rt.state.secret.text.len()));
    assert!(rt.state.secret.is_pristine(), "double-click selection must not mark a secure input edited");
    click(&mut rt, pt1);
    assert_eq!((rt.state.secret.anchor, rt.state.secret.focus), (0, rt.state.secret.text.len()));
    assert!(rt.state.secret.is_pristine());

    let r2 = rect_of(&rt, "secret-multi");
    let pt2 = (r2[0] + 12.0, r2[1] + 12.0);
    click(&mut rt, pt2);
    assert_eq!(
        (rt.state.secret_multi.anchor, rt.state.secret_multi.focus),
        (rt.state.secret_multi.text.len(), rt.state.secret_multi.text.len()),
    );
    click(&mut rt, pt2);
    assert_eq!((rt.state.secret_multi.anchor, rt.state.secret_multi.focus), (0, rt.state.secret_multi.text.len()));
    assert!(rt.state.secret_multi.is_pristine());
    click(&mut rt, pt2);
    assert_eq!((rt.state.secret_multi.anchor, rt.state.secret_multi.focus), (0, rt.state.secret_multi.text.len()));
    assert!(rt.state.secret_multi.is_pristine());
}

#[test]
fn timing_slop_and_target_changes_reset_multiclick_count_and_preedit_ignores_it() {
    let mut rt = runtime();
    let r = rect_of(&rt, "single");
    let pt = (r[0] + 12.0, r[1] + r[3] * 0.5);

    // 1. Waiting longer than double_click_interval resets count to 1.
    click(&mut rt, pt);
    let slow = rt.double_click_interval + 0.05;
    rt.frame(slow);
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus, "press after double_click_interval is a single click");

    // 2. Moving outside CLICK_SLOP resets count to 1.
    rt.frame(1.0);
    click(&mut rt, pt);
    click(&mut rt, (pt.0 + CLICK_SLOP + 1.0, pt.1));
    assert_eq!(rt.state.single.anchor, rt.state.single.focus, "press outside CLICK_SLOP is a single click");

    // 3. Pressing another input in between resets count to 1.
    rt.frame(1.0);
    let r_other = rect_of(&rt, "other");
    let pt_other = (r_other[0] + 12.0, r_other[1] + r_other[3] * 0.5);
    click(&mut rt, pt);
    click(&mut rt, pt_other);
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus, "pressing another input resets the click count");

    // 4. A press mid-composition writes the composition into the text, as a browser's field
    // does, and puts the caret where it landed.
    rt.frame(1.0);
    rt.ime(Ime::Preedit("かん".into(), Some((0, 6)), Vec::new()));
    rt.frame(1.0 / 60.0);
    click(&mut rt, pt);
    assert!(rt.state.single.preedit().is_none());
    assert!(rt.state.single.text.contains("かん"));
}

#[test]
fn right_half_of_char_and_pill_trailing_padding_select_the_hit_word_and_pill() {
    let mut rt = runtime();
    // Byte 3 is the 'e' of "make" in "make the title smaller". Its right half places a single-click
    // caret at byte 4, but double-clicking there must still select "make" (0..4), not " " (4..5).
    let right_of_e = point_in_cluster(&rt, "single", 3, 0.8);
    click(&mut rt, right_of_e);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (4, 4));
    click(&mut rt, right_of_e);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), (0, 4 + WIN));
    assert_eq!(rt.state.single.selected(), if WIN == 1 { "make " } else { "make" });

    // In "pills" ("@maya hello" where 0..5 is a pill), find the trailing inline box of "@maya".
    let n = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("pills")).unwrap();
    let l = n.text_layout().and_then(crate::text::TextLayout::single).unwrap();
    let s = rt.env.scale;
    let line = l.get(0).unwrap();
    let trail = line
        .items()
        .find_map(|it| match it {
            crate::text::PositionedItem::InlineBox(b) if b.id & 1 == 1 => Some(b),
            _ => None,
        })
        .expect("pill trailing inline box");
    let r = rect_of(&rt, "pills");
    let ins = rt.tree.tables.node_inset(n);
    let trail_pt = (r[0] + ins[0] + (trail.x + trail.width * 0.5) / s, r[1] + r[3] * 0.5);

    // Single click on trailing pill padding puts caret at pill end (5); double-click selects the pill (0..5).
    click(&mut rt, trail_pt);
    assert_eq!((rt.state.pills.anchor, rt.state.pills.focus), (5, 5));
    click(&mut rt, trail_pt);
    assert_eq!((rt.state.pills.anchor, rt.state.pills.focus), (0, 5));
    assert_eq!(rt.state.pills.selected(), "@maya");
}

#[test]
fn input_press_and_drag_selection_do_not_fire_on_press_or_on_drag() {
    let mut rt = runtime();
    let p_make = point_at_byte(&rt, "single", 1);
    let p_title = point_at_byte(&rt, "single", 11);

    // Plain click on an input with .on_press and .on_drag focuses and places the caret without firing either.
    click(&mut rt, p_make);
    assert_eq!(rt.state.presses, 0);
    assert!(rt.state.drags.is_empty());

    // Dragging a selection inside the input does not fire .on_press or .on_drag either.
    rt.frame(1.0);
    rt.pointer_down(p_make.0, p_make.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_title.0, p_title.1);
    rt.pointer_up(p_title.0, p_title.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.single.anchor < rt.state.single.focus);
    assert_eq!(rt.state.presses, 0);
    assert!(rt.state.drags.is_empty());
}

#[test]
fn focus_loss_and_input_removal_clear_active_drag_and_drop_queued_drag_steps() {
    let mut rt = runtime();
    let p_make = point_at_byte(&rt, "single", 1);
    let p_the = point_at_byte(&rt, "single", 6);
    let p_smaller = point_at_byte(&rt, "single", 18);

    // 1. Shift-click (which leaves `last = None`) + drag move queued, then focus changes before the drag runs.
    click(&mut rt, p_make);
    let anchor = rt.state.single.anchor;
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_down(p_the.0, p_the.1);
    rt.frame(1.0 / 60.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    let after_shift = (rt.state.single.anchor, rt.state.single.focus);
    assert_eq!(after_shift.0, anchor);
    assert!(rt.edit.input_click.dragging_path().is_some());

    // Queue a drag move, then lose focus before the frame drains the queue: the queued drag step is dropped.
    rt.pointer_move(p_smaller.0, p_smaller.1);
    rt. set_focus(None, false);
    rt.frame(1.0 / 60.0);
    assert!(rt.edit.input_click.dragging_path().is_none());
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), after_shift);
    rt.pointer_up(p_smaller.0, p_smaller.1);
    rt.frame(1.0 / 60.0);

    // 2. Drag past CLICK_SLOP (clearing `last`), then unmount the input mid-drag and remount it while held.
    rt.frame(1.0);
    rt.pointer_down(p_make.0, p_make.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_the.0, p_the.1);
    rt.frame(1.0 / 60.0);
    let before_unmount = (rt.state.single.anchor, rt.state.single.focus);
    assert!(before_unmount.0 < before_unmount.1);

    rt.update(|s, tx| {
        s.show_single = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.edit.input_click.dragging_path().is_none(), "unmounting the dragged input clears dragging");

    rt.update(|s, tx| {
        s.show_single = true;
        s.single.focused = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_smaller.0, p_smaller.1);
    rt.pointer_up(p_smaller.0, p_smaller.1);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.single.anchor, rt.state.single.focus), before_unmount);
}

#[test]
fn cancel_pointer_and_window_focus_loss_clear_multiclick_history() {
    let mut rt = runtime();
    let pt = point_at_byte(&rt, "single", 2);

    // 1. cancel_pointer() between two quick clicks prevents double-click word selection.
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);
    rt.cancel_pointer();
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);

    // 2. Losing and regaining window focus between two quick clicks prevents double-click word selection.
    rt.frame(1.0);
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);
    rt.window_focus(false);
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);
}

#[test]
fn custom_input_on_key_handler_resets_multiclick_history() {
    let mut rt = runtime();
    let pt = point_at_byte(&rt, "single", 2);

    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);

    // Key::Function(2) is consumed by single's custom `.on_key` handler after inserting "!".
    rt.key(KeyEvent { key: Key::Function(2), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.single.text.contains('!'));

    // Clicking again immediately within double_click_interval is a single click, not a word selection.
    click(&mut rt, pt);
    assert_eq!(rt.state.single.anchor, rt.state.single.focus);
}

#[test]
fn presses_land_on_targets_inside_a_scrolled_viewport() {
    fn view(_: &Vec<usize>, _: &mut Cx<Vec<usize>>) -> El {
        let rows = (0..10).map(|i| crate::el().key(format!("row{i}")).w_full().h(50.0).on_press(move |s: &mut Vec<usize>| s.push(i)));
        col().size(200.0, 100.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows))
    }
    let mut rt = Runtime::new(Vec::new(), view, (200.0, 100.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    rt.pointer_move(100.0, 25.0);
    rt.wheel(100.0, 25.0, -200.0);
    for _ in 0..240 {
        rt.frame(1.0 / 120.0);
    }
    rt.pointer_move(100.0, 25.0);
    rt.pointer_down(100.0, 25.0);
    rt.pointer_up(100.0, 25.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [4]);
}

#[test]
fn a_wheel_scroll_cancels_a_press_inside_its_viewport_and_leaves_one_outside_it() {
    fn view(_: &Vec<usize>, _: &mut Cx<Vec<usize>>) -> El {
        let rows = (0..10).map(|i| crate::el().key(format!("row{i}")).w_full().h(50.0).on_press(move |s: &mut Vec<usize>| s.push(i)));
        col().size(200.0, 150.0)
            .child(col().key("list").size(200.0, 100.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows)))
            .child(crate::el().key("out").w_full().h(50.0).on_press(|s: &mut Vec<usize>| s.push(99)))
    }
    let mut rt = Runtime::new(Vec::new(), view, (200.0, 150.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    let settle = |rt: &mut Runtime<Vec<usize>>| for _ in 0..240 { rt.frame(1.0 / 120.0); };
    // Without a scroll, the row's press lands.
    rt.pointer_move(100.0, 25.0);
    rt.pointer_down(100.0, 25.0);
    rt.pointer_up(100.0, 25.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [0]);
    // Scrolling the list under a held row lets the row go: its release presses nothing.
    rt.pointer_down(100.0, 25.0);
    rt.wheel(100.0, 25.0, -10.0);
    settle(&mut rt);
    rt.pointer_up(100.0, 25.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [0], "the scroll cancelled the row's press");
    // Scrolling the list while a press outside it is held leaves that press alone.
    rt.pointer_move(100.0, 125.0);
    rt.pointer_down(100.0, 125.0);
    rt.wheel(100.0, 25.0, -10.0);
    settle(&mut rt);
    rt.pointer_up(100.0, 125.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state, [0, 99], "a press outside the scrolled viewport still lands");
}

#[test]
fn a_field_that_stops_following_its_press_keeps_the_press_until_release() {
    let mut c = InputClick { capture: Capture::Held { dragging: Some("field".into()) }, ..Default::default() };
    c.steps.push_back(("field".into(), Step::Drag));
    c.on_focus_change(Some("other"));
    assert!(c.captured() && c.dragging_path().is_none(), "focus left: the drag stops, the press stays the field's");
    assert!(matches!(c.steps.front(), Some((_, Step::Cancelled))), "its queued drag step does nothing");
    assert!(c.end_press());
    assert!(!c.captured() && !c.end_press(), "the release ends it once");
}

#[test]
fn clicking_centered_end_aligned_rtl_and_multiline_inputs_hits_drawn_glyphs() {
    struct AlignForm {
        centered: TextEdit,
        end: TextEdit,
        rtl: TextEdit,
        multi: TextEdit,
    }
    fn align_view(s: &AlignForm, _: &mut Cx<AlignForm>) -> El {
        let st = style();
        col().w_full().h_full().padding(10.0).gap(8.0)
            .child(text_input(&s.centered, st).single_line().align(crate::Align::Center).px(8.0)
                .key("centered").size(300.0, 32.0).on_edit(|s: &mut AlignForm| &mut s.centered))
            .child(text_input(&s.end, st).single_line().align(crate::Align::End).px(8.0)
                .key("end").size(300.0, 32.0).on_edit(|s: &mut AlignForm| &mut s.end))
            .child(text_input(&s.rtl, st).single_line().dir(crate::Direction::Rtl).px(8.0)
                .key("rtl").size(300.0, 32.0).on_edit(|s: &mut AlignForm| &mut s.rtl))
            .child(text_input(&s.multi, st).px(8.0)
                .key("multi").size(300.0, 80.0).on_edit(|s: &mut AlignForm| &mut s.multi))
    }
    let rtl_text = "مرحبا بالعالم";
    let mut rt = Runtime::new(
        AlignForm {
            centered: TextEdit::new("ABCDEFGH"),
            end: TextEdit::new("ABCDEFGH"),
            rtl: TextEdit::new(rtl_text),
            multi: TextEdit::new("Hello world\nSecond line"),
        },
        align_view,
        (340.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Drawn window coordinates of byte `byte` inside field `key`, computed by the canonical paint rule.
    let drawn_byte_pt = |rt: &Runtime<AlignForm>, key: &str, byte: usize| -> (f32, f32) {
        let i = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap();
        let n = &rt.tree.nodes[i];
        let spec = n.text().unwrap();
        let flow = n.text_layout().unwrap().view();
        let s = rt.env.scale;
        let rect = rt.drawn_box(i);
        let [ox, oy] = links::origin(rt.tree.tables.node_inset(n), spec, flow, rect, s, 1.0);
        let bb = flow.caret(byte, crate::text::Affinity::Downstream, 1.5 * s);
        (ox + bb.x0 as f32 / s + 0.25, oy + ((bb.y0 + bb.y1) * 0.5) as f32 / s)
    };

    // Centered single-line input: click at byte 4.
    let pt = drawn_byte_pt(&rt, "centered", 4);
    rt.pointer_move(pt.0, pt.1);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.centered.focus, 4, "centered single-line click at drawn byte 4");

    // Secondary click (field_menu) on centered input at byte 2 moves caret to byte 2.
    let pt2 = drawn_byte_pt(&rt, "centered", 2);
    rt.pointer_move(pt2.0, pt2.1);
    rt.secondary_down(pt2.0, pt2.1);
    rt.secondary_up(pt2.0, pt2.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.centered.focus, 2, "centered field_menu right-click at drawn byte 2");
    rt.resolve_popup(None).ok();

    // End-aligned single-line input: click at byte 2.
    let pt = drawn_byte_pt(&rt, "end", 2);
    rt.pointer_move(pt.0, pt.1);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.end.focus, 2, "end-aligned single-line click at drawn byte 2");

    // RTL single-line input: click at the byte boundary after "مرحبا " (right-aligned from x1).
    let rtl_byte = "مرحبا ".len();
    let pt = drawn_byte_pt(&rt, "rtl", rtl_byte);
    rt.pointer_move(pt.0, pt.1);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.rtl.focus, rtl_byte, "RTL single-line click at drawn byte {rtl_byte}");

    // Multi-line input ignores any single-line `input_scroll` entry for its path.
    let multi_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("multi")).unwrap().path.clone();
    rt.edit.input_scroll.insert(multi_path.to_string(), 150.0);
    let pt = drawn_byte_pt(&rt, "multi", 2);
    rt.pointer_move(pt.0, pt.1);
    rt.pointer_down(pt.0, pt.1);
    rt.pointer_up(pt.0, pt.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.multi.focus, 2, "multi-line input click must ignore single-line input_scroll");
}
