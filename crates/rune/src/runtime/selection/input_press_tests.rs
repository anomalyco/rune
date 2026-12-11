//! Tests for `El::on_input_press` and `InputPress` pre-placement pointer press interception.

use std::mem::size_of;

use crate::runtime::selection::links;
use crate::{
    Cx, El, Env, Ime, InputPress, Link, Mods, PhysicalInput, PointerPress, Runtime, TextEdit,
    TextStyle, TouchPhase, Tx, col, el, text_input,
};

fn node_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node key {key:?}"))
}

fn display_box<S: 'static>(rt: &Runtime<S>, key: &str, start: usize, end: usize) -> [f32; 4] {
    let core = rt.core();
    let i = node_by_key(rt, key);
    let n = &core.tree.nodes[i];
    let input = n.input.as_deref().expect("input spec");
    let z = core.paint.drawn_scale.get(i).copied().unwrap_or(1.0);
    let scroll_x = if input.single_line {
        core.edit.input_scroll.get(n.path.as_str()).copied().unwrap_or(0.0) * z
    } else {
        0.0
    };
    let spec = n.text_spec().expect("text spec");
    let flow = n.text_layout().expect("text layout").view();
    let s = core.env.scale;
    let [ox, oy] = links::origin(core.tree.tables.node_inset(n), spec, flow, core.drawn_box(i), s, z);
    let px = s / z.max(1e-4);
    let (bb, _) = flow
        .range_boxes(start, end, true)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no box for {start}..{end} on {key:?}"));
    [
        ox + bb.x0 as f32 / px - scroll_x,
        oy + bb.y0 as f32 / px,
        ox + bb.x1 as f32 / px - scroll_x,
        oy + bb.y1 as f32 / px,
    ]
}

fn mid(r: [f32; 4]) -> (f32, f32) {
    ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5)
}

#[test]
fn on_input_press_keeps_el_and_tx_size_budgets() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);
    // Calling on_input_press on a non-input element is a harmless no-op.
    let _plain = el().on_input_press(|_: &mut (), _, _| true);
}

#[test]
fn on_input_press_intercepts_inline_range_preserving_caret_selection_focus_and_coords() {
    struct Doc {
        edit: TextEdit,
        seen: Vec<(InputPress, Mods)>,
        sel_moves: Vec<(usize, usize)>,
        toggles: usize,
        focus_on_claim: bool,
        set_live_on_decline: bool,
    }

    const TEXT: &str = "Task [x] visit https://example.com done";
    const TOGGLE: std::ops::Range<usize> = 5..8; // "[x]"
    const URL: std::ops::Range<usize> = 15..34; // "https://example.com"

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().w(420.0).h(140.0).padding(12.0).child(
            text_input(&s.edit, style)
                .key("field")
                .w_full()
                .h(80.0)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_input_press(|s: &mut Doc, press, tx| {
                    s.seen.push((*press, tx.mods()));
                    if press.glyph_offset().is_some_and(|b| TOGGLE.contains(&b)) {
                        s.toggles += 1;
                        if s.focus_on_claim {
                            tx.focus("field", false);
                        }
                        return true;
                    }
                    if press.mods().cmd && press.glyph_offset().is_some_and(|b| URL.contains(&b)) {
                        return true;
                    }
                    if s.set_live_on_decline {
                        tx.live_only();
                    }
                    false
                })
                .on_input_selection(|s: &mut Doc, _| {
                    s.sel_moves.push((s.edit.anchor, s.edit.focus));
                }),
        )
    }

    let mut edit = TextEdit::new(TEXT);
    edit.set_selection(35, 39); // "done"
    let mut rt = Runtime::new(
        Doc {
            edit,
            seen: Vec::new(),
            sel_moves: Vec::new(),
            toggles: 0,
            focus_on_claim: false,
            set_live_on_decline: false,
        },
        view,
        (420.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Unfocused field: clicking inside "[x]" runs handler, keeps focus false & selection intact.
    let toggle_box = display_box(&rt, "field", TOGGLE.start, TOGGLE.end);
    let (tx_x, tx_y) = mid(toggle_box);
    let expected_offset = rt.text_offset_at("field", tx_x, tx_y);
    rt.pointer_move(tx_x, tx_y);
    rt.pointer_down(tx_x, tx_y);
    rt.pointer_up(tx_x, tx_y);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.toggles, 1);
    assert!(!rt.state.edit.focused, "claimed press must not steal focus");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (35, 39), "selection preserved");
    assert!(rt.state.sel_moves.is_empty(), "on_input_selection must not fire on claimed press");
    let (p, tx_mods) = rt.state.seen.pop().expect("recorded InputPress");
    assert_eq!(p.point(), PointerPress { x: tx_x, y: tx_y });
    assert_eq!((p.pointer().window_x, p.pointer().window_y), (tx_x, tx_y));
    assert!((p.pointer().x - (tx_x - 12.0)).abs() < 0.5);
    assert!((p.pointer().y - (tx_y - 12.0)).abs() < 0.5);
    assert_eq!(p.offset(), expected_offset);
    assert!(p.glyph_offset().is_some_and(|b| TOGGLE.contains(&b)));
    assert_eq!(p.mods(), Mods::default());
    assert_eq!(tx_mods, Mods::default());
    assert_eq!(p.clicks(), 1);
    assert!(!p.touch());

    // 2. Trailing half of ']' (byte 7, last char of "[x]") still reports glyph_offset == Some(7)
    //    even when nearest caret offset() snaps to exclusive end 8.
    let close_box = display_box(&rt, "field", 7, 8);
    let close_right_x = close_box[2] - 0.5;
    let close_y = (close_box[1] + close_box[3]) * 0.5;
    rt.pointer_down(close_right_x, close_y);
    rt.pointer_up(close_right_x, close_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.toggles, 2, "trailing half of ']' stays inside toggle range");
    let (p, _) = rt.state.seen.pop().unwrap();
    assert_eq!(p.glyph_offset(), Some(7));
    assert_eq!(p.offset(), Some(8));
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (35, 39));

    // 3. Trailing half of space right before '[' (byte 4) reports glyph_offset == Some(4), NOT 5.
    let space_box = display_box(&rt, "field", 4, 5);
    let space_right_x = space_box[2] - 0.25;
    let space_y = (space_box[1] + space_box[3]) * 0.5;
    rt.state.set_live_on_decline = true;
    rt.pointer_down(space_right_x, space_y);
    rt.pointer_up(space_right_x, space_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.toggles, 2, "space before '[' must not trigger toggle");
    let (p, _) = rt.state.seen.pop().unwrap();
    assert_eq!(p.glyph_offset(), Some(4));
    assert!(rt.state.edit.focused, "declined press focuses field even if live_only was called");
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "declined press moves caret");
    assert!(!rt.state.sel_moves.is_empty());
    rt.state.set_live_on_decline = false;

    // 4. Focused field with active selection: Cmd+click and Cmd+Shift+click on URL both claim
    //    without clearing selection, while plain click moves caret and Shift+click extends.
    rt.update(|s, _| {
        s.edit.set_selection(0, 4); // "Task"
        s.sel_moves.clear();
        s.seen.clear();
    });
    rt.frame(1.0 / 60.0);
    let url_box = display_box(&rt, "field", URL.start, URL.end);
    let (ux, uy) = mid(url_box);

    // Cmd+click (even if Cmd is released before frame() drains Action::Focus!).
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(cmd));
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (0, 4), "Cmd+click keeps selection");
    assert!(rt.state.sel_moves.is_empty());
    let (p, tx_mods) = rt.state.seen.pop().unwrap();
    assert_eq!(p.mods(), cmd, "press captures mods at pointer_down time");
    assert_eq!(tx_mods, cmd, "tx.mods() mirrors press.mods() inside on_input_press");

    // Cmd+Shift+click also reaches on_input_press and can be claimed.
    let cmd_shift = Mods { cmd: true, shift: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(cmd_shift));
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (0, 4));
    assert_eq!(rt.state.seen.pop().unwrap().0.mods(), cmd_shift);

    // Plain Shift+click returns false -> extends selection from anchor 0 to URL offset.
    let shift = Mods { shift: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.anchor, 0);
    assert!(URL.contains(&rt.state.edit.focus), "Shift+click extends selection: {}", rt.state.edit.focus);
    assert_eq!(rt.state.seen.pop().unwrap().0.mods(), shift);

    // 5. Clicking blank trailing space or below the line gives glyph_offset == None.
    let end_box = display_box(&rt, "field", TEXT.len() - 1, TEXT.len());
    rt.pointer_down(end_box[2] + 40.0, (end_box[1] + end_box[3]) * 0.5);
    rt.pointer_up(end_box[2] + 40.0, (end_box[1] + end_box[3]) * 0.5);
    rt.frame(1.0 / 60.0);
    let (blank_right, _) = rt.state.seen.pop().unwrap();
    assert_eq!(blank_right.glyph_offset(), None, "blank trailing space has no glyph_offset");
    assert_eq!(blank_right.offset(), Some(TEXT.len()));

    rt.pointer_down(tx_x, toggle_box[3] + 35.0);
    rt.pointer_up(tx_x, toggle_box[3] + 35.0);
    rt.frame(1.0 / 60.0);
    let (blank_below, _) = rt.state.seen.pop().unwrap();
    assert_eq!(blank_below.glyph_offset(), None, "blank space below text has no glyph_offset");

    // 6. Calling tx.focus("field") explicitly inside a claimed press focuses while keeping selection.
    rt.update(|s, tx| {
        tx.blur();
        s.edit.set_selection(0, 4);
        s.focus_on_claim = true;
        s.sel_moves.clear();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.edit.focused);
    rt.pointer_down(tx_x, tx_y);
    rt.pointer_up(tx_x, tx_y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.focused, "explicit tx.focus works inside claimed on_input_press");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (0, 4));
    assert!(rt.state.sel_moves.is_empty());

    // 7. Idle field with on_input_press asks for zero extra frames.
    while rt.frame(1.0 / 60.0) {}
    assert!(!rt.frame(1.0 / 60.0), "idle field must not keep requesting frames");
}

#[test]
fn on_input_press_drag_and_multi_click_safety() {
    struct Doc {
        edit: TextEdit,
        claim_when: u8, // 0 = never, 1 = always, 2 = only clicks == 2
        clicks_seen: Vec<u32>,
    }

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().w(360.0).h(100.0).child(
            text_input(&s.edit, style)
                .key("f")
                .trailing_space_on_double_click(false)
                .w_full()
                .h(60.0)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_input_press(|s: &mut Doc, press, _| {
                    s.clicks_seen.push(press.clicks());
                    match s.claim_when {
                        1 => true,
                        2 => press.clicks() == 2,
                        _ => false,
                    }
                }),
        )
    }

    let mut edit = TextEdit::new("alpha beta gamma");
    edit.set_selection(11, 16); // "gamma"
    edit.focused = true;
    let mut rt = Runtime::new(
        Doc { edit, claim_when: 1, clicks_seen: Vec::new() },
        view,
        (360.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (ax, ay) = mid(display_box(&rt, "f", 0, 5));
    let (bx, by) = mid(display_box(&rt, "f", 6, 10));

    // 1. Same-frame drag after claimed press does not change selection.
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_move(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (11, 16));

    // 2. Multi-frame drag after claimed press does not change selection.
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (11, 16));

    // 3. Rapid click right after a claimed click resets click count back to 1 (no accidental word select).
    rt.state.clicks_seen.clear();
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.state.claim_when = 0;
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks_seen, vec![1, 1], "claimed click resets multi-click run");
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus, "second click is single-click caret, not word select");

    // 4. Unclaimed double-click selects word and triple-click selects paragraph (clicks 1, 2, 3).
    rt.state.clicks_seen.clear();
    rt.frame(2.0); // expire previous double-click interval
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.05);
    assert_eq!(rt.state.edit.anchor, rt.state.edit.focus);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.05);
    assert_eq!(rt.state.edit.selected(), "beta");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.05);
    assert_eq!(rt.state.edit.selected(), "alpha beta gamma");
    assert_eq!(rt.state.clicks_seen, vec![1, 2, 3]);

    // 5. Claiming only clicks == 2 preserves click 1's caret without word-selecting.
    rt.frame(2.0);
    rt.state.clicks_seen.clear();
    rt.state.claim_when = 2;
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.05);
    let caret_after_one = (rt.state.edit.anchor, rt.state.edit.focus);
    assert_eq!(caret_after_one.0, caret_after_one.1);
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.05);
    assert_eq!(rt.state.clicks_seen, vec![1, 2]);
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), caret_after_one, "claimed double-click kept single caret");
}

#[test]
fn on_input_press_coordinates_with_pill_press_link_and_ime_composition() {
    struct Doc {
        edit: TextEdit,
        pill_claim: bool,
        input_claim: bool,
        log: Vec<&'static str>,
        link_hits: usize,
    }

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let pill_claim = s.pill_claim;
        let input_claim = s.input_claim;
        let link_start = s.edit.text.find("docs").unwrap_or(0);
        let link_end = (link_start + 4).min(s.edit.text.len());
        col().w(380.0).h(120.0).child(
            text_input(&s.edit, style)
                .key("f")
                .w_full()
                .h(60.0)
                .link(Link::new(link_start..link_end, "docs"))
                .on_link(|s: &mut Doc, _, _| s.link_hits += 1)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_pill_press(move |s: &mut Doc, _, _, _| {
                    s.log.push("pill");
                    pill_claim
                })
                .on_input_press(move |s: &mut Doc, _, _| {
                    s.log.push("input");
                    input_claim
                }),
        )
    }

    let mut edit = TextEdit::new("Hi ").rich();
    edit.insert_pill("p0", "@Ada");
    edit.insert(" open docs now");
    edit.set_caret(0);
    let mut rt = Runtime::new(
        Doc { edit, pill_claim: true, input_claim: true, log: Vec::new(), link_hits: 0 },
        view,
        (380.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let pill_range = rt.state.edit.pills().next().unwrap().0;
    let (px, py) = mid(display_box(&rt, "f", pill_range.start, pill_range.end));

    // 1. on_pill_press claiming a pill short-circuits on_input_press.
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["pill"]);

    // 2. When on_pill_press returns false, on_input_press runs next and can still claim it.
    rt.update(|s, _| {
        s.pill_claim = false;
        s.log.clear();
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["pill", "input"]);
    assert_eq!(rt.state.edit.focus, 0);

    // 3. Shift+click on pill bypasses on_pill_press and reaches on_input_press.
    rt.update(|s, _| {
        s.pill_claim = true;
        s.log.clear();
    });
    rt.frame(1.0 / 60.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["input"]);

    // 4. Claiming a press over an inline El::link suppresses on_link activation across press/release frames.
    let link_start = rt.state.edit.text.find("docs").unwrap();
    let (lx, ly) = mid(display_box(&rt, "f", link_start, link_start + 4));
    rt.state.log.clear();
    rt.pointer_down(lx, ly);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["input"]);
    assert_eq!(rt.state.link_hits, 0, "claimed input press suppresses on_link");

    // 5. Active IME composition: on_input_press is skipped (matching on_pill_press) so clicking commits preedit.
    rt.update(|s, tx| {
        s.edit.set_caret(0);
        s.log.clear();
        tx.focus("f", false);
    });
    rt.frame(1.0 / 60.0);
    rt.ime(Ime::Preedit("あ".into(), Some((0, 3)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.preedit().is_some());

    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty(), "active IME preedit skips on_input_press");
    assert!(rt.state.edit.preedit().is_none(), "click finished composition");
    assert!(rt.state.edit.text.starts_with("あ"), "preedit committed into text");

    // After composition finishes, on_input_press fires normally again.
    let after_caret = rt.state.edit.focus;
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec!["input"]);
    assert_eq!(rt.state.edit.focus, after_caret);
}

#[test]
fn on_input_press_touch_scrolled_secure_transforms_utf8_rtl_and_gates() {
    struct Doc {
        scrolled: TextEdit,
        secure: TextEdit,
        empty: TextEdit,
        readonly: TextEdit,
        transformed: TextEdit,
        utf8: TextEdit,
        disabled: TextEdit,
        inert: TextEdit,
        wrapped: TextEdit,
        modal_open: bool,
        hits: Vec<(&'static str, Option<usize>, Option<usize>, bool)>,
    }

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut root = col()
            .w(360.0)
            .h(420.0)
            .gap(4.0)
            .child(
                text_input(&s.scrolled, style)
                    .key("scrolled")
                    .single_line()
                    .w(120.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.scrolled)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("scrolled", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                text_input(&s.secure, style)
                    .key("secure")
                    .secure()
                    .w(180.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.secure)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("secure", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                text_input(&s.empty, style)
                    .key("empty")
                    .placeholder("Placeholder text", crate::Color::WHITE)
                    .w(180.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.empty)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("empty", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                text_input(&s.readonly, style)
                    .key("readonly")
                    .read_only(true)
                    .w(180.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.readonly)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("readonly", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                text_input(&s.transformed, style)
                    .key("transformed")
                    .conceal([4..5, 9..15]) // "[x] [link](url)" -> conceal '[' and '](url)'
                    .replace_range(0..3, "☑") // replace "[x]" with "☑"
                    .w(240.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.transformed)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("transformed", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                text_input(&s.utf8, style)
                    .key("utf8")
                    .w(240.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.utf8)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("utf8", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                text_input(&s.disabled, style)
                    .key("disabled")
                    .disabled(true)
                    .w(180.0)
                    .h(28.0)
                    .on_edit(|s: &mut Doc| &mut s.disabled)
                    .on_input_press(|s: &mut Doc, p, _| {
                        s.hits.push(("disabled", p.offset(), p.glyph_offset(), p.touch()));
                        true
                    }),
            )
            .child(
                col().inert().child(
                    text_input(&s.inert, style)
                        .key("inert")
                        .w(180.0)
                        .h(28.0)
                        .on_edit(|s: &mut Doc| &mut s.inert)
                        .on_input_press(|s: &mut Doc, p, _| {
                            s.hits.push(("inert", p.offset(), p.glyph_offset(), p.touch()));
                            true
                        }),
                ),
            )
            .child(
                col().key("outer_box").role("textbox").w(240.0).h(50.0).pl(60.0).child(
                    text_input(&s.wrapped, style)
                        .key("wrapped")
                        .w(160.0)
                        .h(28.0)
                        .on_edit(|s: &mut Doc| &mut s.wrapped)
                        .on_input_press(|s: &mut Doc, p, _| {
                            s.hits.push(("wrapped", p.offset(), p.glyph_offset(), p.touch()));
                            true
                        }),
                ),
            );
        if s.modal_open {
            root = root.child(
                el().key("modal")
                    .absolute(220.0, 220.0)
                    .size(100.0, 100.0)
                    .modal(false, |_: &mut Doc| {}),
            );
        }
        root
    }

    let long = "word0 word1 word2 word3 word4 TARGET word6 word7";
    let target_start = long.find("TARGET").unwrap();
    let mut scrolled = TextEdit::new(long);
    scrolled.set_caret(target_start + 8);
    scrolled.focused = true;
    let mut rt = Runtime::new(
        Doc {
            scrolled,
            secure: TextEdit::new("hunter2"),
            empty: TextEdit::new(""),
            readonly: TextEdit::new("read only link"),
            transformed: TextEdit::new("[x] [link](url)"),
            utf8: TextEdit::new("☐ café مرحبا"),
            disabled: TextEdit::new("no click"),
            inert: TextEdit::new("no click"),
            wrapped: TextEdit::new("inside"),
            modal_open: false,
            hits: Vec::new(),
        },
        view,
        (360.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Single-line scrolled field: offset + glyph_offset follow scroll_x and scroll stays untouched.
    let si = node_by_key(&rt, "scrolled");
    let spath = rt.tree.nodes[si].path.clone();
    let scroll_x = rt.edit.input_scroll.get(spath.as_str()).copied().unwrap_or(0.0);
    assert!(scroll_x > 50.0, "expected focused single-line field to scroll, got {scroll_x}");
    let (stx, sty) = mid(display_box(&rt, "scrolled", target_start, target_start + 6));
    rt.pointer_down(stx, sty);
    rt.pointer_up(stx, sty);
    rt.frame(1.0 / 60.0);
    let hit_scrolled = rt.state.hits.pop().expect("scrolled hit");
    assert_eq!(hit_scrolled.0, "scrolled");
    assert!(hit_scrolled.2.is_some_and(|b| (target_start..target_start + 6).contains(&b)), "got {hit_scrolled:?}");
    assert_eq!(rt.edit.input_scroll.get(spath.as_str()).copied(), Some(scroll_x), "scroll offset preserved");
    assert_eq!(rt.state.scrolled.focus, target_start + 8, "scrolled caret preserved");

    // 2. Secure field: offset and glyph_offset are both None.
    let (sec_x, sec_y) = rt.find("secure").unwrap();
    rt.pointer_down(sec_x, sec_y);
    rt.pointer_up(sec_x, sec_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits.pop(), Some(("secure", None, None, false)));

    // 3. Empty field with placeholder: glyph_offset is None.
    let (ex, ey) = rt.find("empty").unwrap();
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits.pop(), Some(("empty", Some(0), None, false)));

    // 4. Read-only field fires on_input_press and preserves caret/selection.
    let readonly_before = (rt.state.readonly.anchor, rt.state.readonly.focus);
    let (rx, ry) = mid(display_box(&rt, "readonly", 5, 9));
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    let ro = rt.state.hits.pop().expect("readonly hit");
    assert_eq!(ro.0, "readonly");
    assert!(ro.2.is_some_and(|b| (5..9).contains(&b)));
    assert_eq!((rt.state.readonly.anchor, rt.state.readonly.focus), readonly_before);

    // 5. Display transforms: replacement "[x]" -> "☑" maps to byte 0; concealed "[link](url)" maps inside 5..9.
    let (chk_x, chk_y) = mid(display_box(&rt, "transformed", 0, "☑".len()));
    rt.pointer_down(chk_x, chk_y);
    rt.pointer_up(chk_x, chk_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits.pop().unwrap().2, Some(0), "replacement maps to model span start");
    let link_disp_start = "☑ ".len();
    let (lnk_x, lnk_y) = mid(display_box(&rt, "transformed", link_disp_start, link_disp_start + 4));
    rt.pointer_down(lnk_x, lnk_y);
    rt.pointer_up(lnk_x, lnk_y);
    rt.frame(1.0 / 60.0);
    let lnk_glyph = rt.state.hits.pop().unwrap().2;
    assert!(lnk_glyph.is_some_and(|b| (5..9).contains(&b)), "concealed link glyph mapped to {lnk_glyph:?}");

    // 6. Multi-byte UTF-8 and RTL char boundary safety.
    let box_len = "☐".len();
    let (ux, uy) = mid(display_box(&rt, "utf8", 0, box_len));
    rt.pointer_down(ux, uy);
    rt.pointer_up(ux, uy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits.pop().unwrap().2, Some(0));
    let rtl_start = rt.state.utf8.text.find("مرحبا").unwrap();
    let (arx, ary) = mid(display_box(&rt, "utf8", rtl_start, rt.state.utf8.text.len()));
    rt.pointer_down(arx, ary);
    rt.pointer_up(arx, ary);
    rt.frame(1.0 / 60.0);
    let ar_hit = rt.state.hits.pop().unwrap();
    let ar_g = ar_hit.2.expect("RTL glyph offset");
    assert!(rt.state.utf8.text.is_char_boundary(ar_g));
    assert!((rtl_start..rt.state.utf8.text.len()).contains(&ar_g), "RTL glyph {ar_g} in {rtl_start}..");

    // 7. Touch tap on editable field fires with touch() == true and does not set field_tap when claimed.
    rt.edit.field_tap = false;
    rt.touch(1, TouchPhase::Started, ux, uy, 1.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hits.is_empty(), "touch down waits until tap-up");
    rt.touch(1, TouchPhase::Ended, ux, uy, 1.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits.pop().map(|(k, _, _, t)| (k, t)), Some(("utf8", true)));
    assert!(!rt.edit.field_tap, "claimed touch tap must not request virtual keyboard");

    // 8. Disabled, inert, outer role="textbox" padding, place_caret, and modal-occluded skip on_input_press.
    for key in ["disabled", "inert"] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    let outer_rect = rt.core().drawn_box(node_by_key(&rt, "outer_box"));
    rt.pointer_down(outer_rect[0] + 10.0, outer_rect[1] + 10.0);
    rt.pointer_up(outer_rect[0] + 10.0, outer_rect[1] + 10.0);
    rt.frame(1.0 / 60.0);
    let wi = node_by_key(&rt, "wrapped");
    let (wx, wy) = mid(display_box(&rt, "wrapped", 0, 6));
    rt.core_mut().place_caret(wi, wx, wy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hits.is_empty(), "disabled/inert/wrapper/place_caret must skip on_input_press: {:?}", rt.state.hits);

    // Modal occlusion skips on_input_press on underlying fields.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hits.is_empty(), "modal-occluded field must not fire on_input_press");
}
