use super::*;
use crate::runtime::selection::additive::multi_caret_click_matches;
use crate::{
    Caret, Ime, Key, KeyEvent, KeyPlatform, Link, Mods, MultiCaretClick, PhysicalInput, TextEdit,
    TextStyle, TouchPhase, col, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
}

/// Window point `(x, y)` at `frac` (`0.0..1.0`) across the glyph cluster at `byte` in `key`.
fn point_in_cluster<S: 'static>(rt: &Runtime<S>, key: &str, byte: usize, frac: f32) -> (f32, f32) {
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap();
    let piece = n.text_layout().unwrap().view().piece_at(byte);
    let (l, shaped_byte) = (piece.layout, piece.shaped(byte));
    let s = rt.env.scale;
    let vc = l.lines().flat_map(|ln| ln.visual_clusters()).find(|vc| vc.cluster.text_range().contains(&shaped_byte)).unwrap();
    let (x0, adv) = (vc.x0, vc.x1 - vc.x0);
    let cur = crate::text::Cursor::from_byte_index(l, shaped_byte, crate::text::Affinity::Downstream);
    let bb = crate::text::cursor_geometry(&cur, l, 1.0);
    let r = rect_of(rt, key);
    let ins = rt.node_inset(n);
    (
        r[0] + ins[0] + (x0 + adv * frac) / s,
        r[1] + ins[1] + (piece.y + (bb.y0 + bb.y1) * 0.5) / s,
    )
}

fn click_with_mods<S: 'static>(rt: &mut Runtime<S>, (x, y): (f32, f32), mods: Mods, dt: f64) {
    rt.physical_input(PhysicalInput::Modifiers(mods));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(dt);
}

#[test]
fn multi_caret_click_enum_from_bool_and_el_size_budget() {
    assert_eq!(MultiCaretClick::default(), MultiCaretClick::Off);
    assert_eq!(MultiCaretClick::from(false), MultiCaretClick::Off);
    assert_eq!(MultiCaretClick::from(true), MultiCaretClick::Primary);
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
}

#[test]
fn multi_caret_click_modifier_truth_table_across_platforms() {
    let none = Mods::default();
    let ctrl = Mods { ctrl: true, ..none };
    let cmd = Mods { cmd: true, ..none };
    let logo = Mods { logo: true, ..none };
    let ctrl_cmd = Mods { ctrl: true, cmd: true, ..none };
    let cmd_logo = Mods { cmd: true, logo: true, ..none };
    let alt = Mods { alt: true, ..none };
    let shift = Mods { shift: true, ..none };
    let ctrl_shift = Mods { ctrl: true, cmd: true, shift: true, ..none };
    let cmd_shift = Mods { cmd: true, logo: true, shift: true, ..none };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..none };
    let cmd_alt = Mods { cmd: true, alt: true, ..none };
    let ctrl_logo = Mods { ctrl: true, logo: true, ..none };
    let alt_shift = Mods { alt: true, shift: true, ..none };

    for platform in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
        for mods in [none, ctrl, cmd, logo, ctrl_cmd, cmd_logo, alt, shift] {
            assert!(!multi_caret_click_matches(MultiCaretClick::Off, mods, platform));
        }
        assert!(multi_caret_click_matches(MultiCaretClick::Alt, alt, platform));
        for rejected in [none, ctrl, cmd, logo, ctrl_cmd, cmd_logo, shift, ctrl_alt, cmd_alt, alt_shift] {
            assert!(!multi_caret_click_matches(MultiCaretClick::Alt, rejected, platform));
        }
    }

    // Mac Primary: Cmd/Logo alone; never Ctrl, Alt, or Shift.
    for ok in [cmd, logo, cmd_logo] {
        assert!(multi_caret_click_matches(MultiCaretClick::Primary, ok, KeyPlatform::Mac));
    }
    for rejected in [none, ctrl, ctrl_cmd, alt, shift, cmd_shift, cmd_alt, ctrl_logo] {
        assert!(!multi_caret_click_matches(MultiCaretClick::Primary, rejected, KeyPlatform::Mac));
    }

    // Windows & Linux Primary: Ctrl (or platform-agnostic cmd without logo); never Logo, Alt, or Shift.
    for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
        for ok in [ctrl, ctrl_cmd, cmd] {
            assert!(multi_caret_click_matches(MultiCaretClick::Primary, ok, platform));
        }
        for rejected in [none, logo, cmd_logo, ctrl_logo, alt, shift, ctrl_shift, ctrl_alt, cmd_alt] {
            assert!(!multi_caret_click_matches(MultiCaretClick::Primary, rejected, platform));
        }
    }
}

#[test]
fn additive_click_double_click_triple_click_modes_and_escape_collapse() {
    struct Doc {
        edit: TextEdit,
        mode: MultiCaretClick,
        sel_events: usize,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w_full().h_full().padding(8.0).child(
            text_input(&s.edit, style())
                .key("ed")
                .size(300.0, 90.0)
                .trailing_space_on_double_click(false)
                .multi_caret_click(s.mode)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_input_selection(|s: &mut Doc, _| s.sel_events += 1),
        )
    }

    let text = "alpha beta gamma\nsecond line here\nthird line end";
    let mut rt = Runtime::new(
        Doc { edit: TextEdit::new(text), mode: MultiCaretClick::Off, sel_events: 0 },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let p0 = point_in_cluster(&rt, "ed", 0, 0.1);
    let p_beta = point_in_cluster(&rt, "ed", 6, 0.1);
    let p_line2 = point_in_cluster(&rt, "ed", 17, 0.1);
    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let logo = Mods { logo: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };

    // Default `Off`: Ctrl+click replaces caret rather than adding.
    click_with_mods(&mut rt, p0, Mods::default(), 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(0)]);
    click_with_mods(&mut rt, p_beta, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6)]);

    // `Primary` on Linux: Ctrl adds caret (making it primary); Logo alone does not.
    rt.update(|s, _| {
        s.mode = MultiCaretClick::Primary;
        s.edit.set_caret(0);
        s.sel_events = 0;
    });
    rt.frame(1.0);
    click_with_mods(&mut rt, p_beta, logo, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6)], "Logo on Linux must not add caret");
    rt.update(|s, _| {
        s.edit.set_caret(0);
        s.sel_events = 0;
    });
    rt.frame(1.0);
    click_with_mods(&mut rt, p_beta, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6), Caret::caret(0)]);
    assert_eq!(rt.state.sel_events, 1, "additive click fires on_input_selection");

    // Escape collapses to the newly added primary caret (6).
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6)]);

    // `Primary` on Mac: Logo/Cmd adds caret; Ctrl does not.
    rt.set_key_platform(KeyPlatform::Mac);
    click_with_mods(&mut rt, p0, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(0)], "Ctrl on Mac must not add caret");
    click_with_mods(&mut rt, p_beta, Mods { cmd: true, logo: true, ..Mods::default() }, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6), Caret::caret(0)]);

    // `Alt` mode: Alt+click adds caret; Cmd/Ctrl does not.
    rt.update(|s, _| {
        s.mode = MultiCaretClick::Alt;
        s.edit.set_caret(0);
    });
    rt.frame(1.0);
    click_with_mods(&mut rt, p_beta, Mods { cmd: true, logo: true, ..Mods::default() }, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6)]);
    rt.update(|s, _| s.edit.set_caret(0));
    rt.frame(1.0);
    click_with_mods(&mut rt, p_beta, alt, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6), Caret::caret(0)]);

    // Additive double-click adds word selection ("beta" = 6..10) while keeping caret at 0.
    rt.set_key_platform(KeyPlatform::Linux);
    rt.update(|s, _| {
        s.mode = MultiCaretClick::Primary;
        s.edit.set_caret(0);
    });
    rt.frame(1.0);
    click_with_mods(&mut rt, p_beta, ctrl, 0.05);
    click_with_mods(&mut rt, p_beta, ctrl, 0.05);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(6, 10), Caret::caret(0)]);

    // Additive triple-click on line 2 selects paragraph including trailing newline ("second line here\n" = 17..34) while keeping caret at 0.
    rt.update(|s, _| s.edit.set_caret(0));
    rt.frame(1.0);
    click_with_mods(&mut rt, p_line2, ctrl, 0.05);
    click_with_mods(&mut rt, p_line2, ctrl, 0.05);
    click_with_mods(&mut rt, p_line2, ctrl, 0.05);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(17, 34), Caret::caret(0)]);
}

#[test]
fn additive_click_toggles_existing_collapsed_caret_including_primary() {
    struct Doc {
        edit: TextEdit,
        sel_events: usize,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w_full().h_full().padding(8.0).child(
            text_input(&s.edit, style())
                .key("ed")
                .size(300.0, 60.0)
                .multi_caret_click(true)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_input_selection(|s: &mut Doc, _| s.sel_events += 1),
        )
    }

    let mut rt = Runtime::new(
        Doc { edit: TextEdit::new("alpha beta gamma"), sel_events: 0 },
        view,
        (320.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let p0 = point_in_cluster(&rt, "ed", 0, 0.1);
    let p6 = point_in_cluster(&rt, "ed", 6, 0.1);
    let p11 = point_in_cluster(&rt, "ed", 11, 0.1);
    let p14 = point_in_cluster(&rt, "ed", 14, 0.1);
    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };

    click_with_mods(&mut rt, p0, Mods::default(), 1.0);
    click_with_mods(&mut rt, p6, ctrl, 1.0);
    click_with_mods(&mut rt, p11, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(11), Caret::caret(0), Caret::caret(6)]);

    // Toggle off secondary caret at 6, even with pointer travel afterward (drop_input_drag stops drag).
    rt.state.sel_events = 0;
    rt.physical_input(PhysicalInput::Modifiers(ctrl));
    rt.pointer_move(p6.0, p6.1);
    rt.pointer_down(p6.0, p6.1);
    rt.pointer_move(p14.0, p14.1);
    rt.pointer_up(p14.0, p14.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(11), Caret::caret(0)]);
    assert_eq!(rt.state.sel_events, 1);

    // Add 6 back so primary=6, secondary=[0, 11], then toggle primary (6) -> promotes last secondary (11).
    click_with_mods(&mut rt, p6, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(6), Caret::caret(0), Caret::caret(11)]);
    click_with_mods(&mut rt, p6, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(11), Caret::caret(0)]);

    // Toggle primary (11) -> promotes 0; toggling last remaining caret (0) keeps it.
    click_with_mods(&mut rt, p11, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(0)]);
    click_with_mods(&mut rt, p0, ctrl, 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(0)]);
}

#[test]
fn additive_drag_extends_only_new_caret_and_restores_crossed_caret_on_drag_back() {
    struct Doc {
        edit: TextEdit,
        sel_events: usize,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w_full().h_full().padding(8.0).child(
            text_input(&s.edit, style())
                .key("ed")
                .size(320.0, 60.0)
                .multi_caret_click(MultiCaretClick::Primary)
                .on_edit(|s: &mut Doc| &mut s.edit)
                .on_input_selection(|s: &mut Doc, _| s.sel_events += 1),
        )
    }

    let mut rt = Runtime::new(
        Doc { edit: TextEdit::new("zero one two three"), sel_events: 0 },
        view,
        (340.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let p1 = point_in_cluster(&rt, "ed", 1, 0.1);
    let p5 = point_in_cluster(&rt, "ed", 5, 0.1);
    let p9 = point_in_cluster(&rt, "ed", 9, 0.1);
    let p13 = point_in_cluster(&rt, "ed", 13, 0.1);
    let p17 = point_in_cluster(&rt, "ed", 17, 0.1);
    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };

    // Initial caret at 5; Ctrl+drag from 13 to 17 extends ONLY the new caret.
    click_with_mods(&mut rt, p5, Mods::default(), 1.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(5)]);
    rt.state.sel_events = 0;
    rt.physical_input(PhysicalInput::Modifiers(ctrl));
    rt.pointer_move(p13.0, p13.1);
    rt.pointer_down(p13.0, p13.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(13), Caret::caret(5)]);

    rt.pointer_move(p17.0, p17.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(13, 17), Caret::caret(5)]);
    assert!(rt.state.sel_events >= 2, "both press and drag fire on_input_selection");

    // Still holding pointer: drag backward across caret 5 to byte 1 -> merges with caret 5.
    rt.pointer_move(p1.0, p1.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(13, 1)]);

    // Still holding pointer: drag forward back to byte 9 -> caret 5 is restored losslessly!
    rt.pointer_move(p9.0, p9.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(13, 9), Caret::caret(5)]);

    rt.pointer_up(p9.0, p9.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(13, 9), Caret::caret(5)]);
}

#[test]
fn additive_multi_caret_suppressed_on_secure_touch_and_preedit() {
    struct Doc {
        plain: TextEdit,
        secret: TextEdit,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col()
            .w_full()
            .h_full()
            .padding(8.0)
            .gap(8.0)
            .child(
                text_input(&s.plain, style())
                    .key("plain")
                    .size(280.0, 32.0)
                    .multi_caret_click(MultiCaretClick::Primary)
                    .on_edit(|s: &mut Doc| &mut s.plain),
            )
            .child(
                text_input(&s.secret, style())
                    .key("secret")
                    .size(280.0, 32.0)
                    .secure()
                    .multi_caret_click(MultiCaretClick::Primary)
                    .on_edit(|s: &mut Doc| &mut s.secret),
            )
    }

    let mut rt = Runtime::new(
        Doc {
            plain: TextEdit::new("alpha beta gamma"),
            secret: TextEdit::new("secret password"),
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };

    // 1. Secure field never adds extra carets.
    let s0 = point_in_cluster(&rt, "secret", 0, 0.1);
    let s6 = point_in_cluster(&rt, "secret", 6, 0.1);
    click_with_mods(&mut rt, s0, Mods::default(), 1.0);
    click_with_mods(&mut rt, s6, ctrl, 1.0);
    assert_eq!(rt.state.secret.carets().len(), 1, "secure field suppresses multi-caret click");

    // 2. Touch tap suppresses multi-caret click even with Ctrl held.
    let p0 = point_in_cluster(&rt, "plain", 0, 0.1);
    let p6 = point_in_cluster(&rt, "plain", 6, 0.1);
    click_with_mods(&mut rt, p0, Mods::default(), 1.0);
    assert_eq!(rt.state.plain.carets(), vec![Caret::caret(0)]);
    rt.physical_input(PhysicalInput::Modifiers(ctrl));
    rt.touch(1, TouchPhase::Started, p6.0, p6.1, 1.0);
    rt.touch(1, TouchPhase::Ended, p6.0, p6.1, 1.05);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0);
    assert_eq!(rt.state.plain.carets().len(), 1, "touch tap suppresses multi-caret click");

    // 3. Active IME preedit suppresses additive placement on Ctrl+click.
    click_with_mods(&mut rt, p0, Mods::default(), 1.0);
    rt.ime(Ime::Preedit("ni".into(), Some((2, 2)), Vec::new()));
    rt.frame(0.05);
    assert!(rt.state.plain.preedit().is_some());
    let p_later = point_in_cluster(&rt, "plain", 10, 0.1);
    click_with_mods(&mut rt, p_later, ctrl, 1.0);
    assert_eq!(rt.state.plain.carets().len(), 1, "active preedit suppresses additive caret");
}

#[test]
fn additive_click_respects_on_input_press_precedence_and_filters_inline_links() {
    struct Doc {
        edit: TextEdit,
        claim_press: bool,
        press_hits: usize,
        link_hits: usize,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w_full().h_full().padding(8.0).child(
            text_input(&s.edit, style())
                .key("ed")
                .size(300.0, 60.0)
                .multi_caret_click(MultiCaretClick::Primary)
                .link(Link::new(6..10, "beta-link"))
                .on_link(|s: &mut Doc, _id, _| s.link_hits += 1)
                .on_input_press(|s: &mut Doc, _press, _| {
                    s.press_hits += 1;
                    s.claim_press
                })
                .on_edit(|s: &mut Doc| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("alpha beta gamma");
    edit.focused = true;
    edit.set_selection(0, 5); // "alpha"
    let mut rt = Runtime::new(
        Doc { edit, claim_press: true, press_hits: 0, link_hits: 0 },
        view,
        (320.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    let p_beta = point_in_cluster(&rt, "ed", 7, 0.2);

    // 1. `on_input_press` returning `true` claims Ctrl+click before additive placement.
    click_with_mods(&mut rt, p_beta, ctrl, 1.0);
    assert_eq!(rt.state.press_hits, 1);
    assert_eq!(rt.state.edit.carets(), vec![Caret::selection(0, 5)]);
    assert_eq!(rt.state.link_hits, 0);

    // 2. `on_input_press` returning `false` falls through to additive placement and suppresses link activation.
    rt.update(|s, _| s.claim_press = false);
    rt.frame(1.0);
    click_with_mods(&mut rt, p_beta, ctrl, 1.0);
    assert_eq!(rt.state.press_hits, 2);
    assert_eq!(rt.state.link_hits, 0, "additive click must filter out inline link activation");
    assert_eq!(rt.state.edit.carets(), vec![Caret::caret(7), Caret::selection(0, 5)]);
}

#[test]
fn additive_drag_bypasses_drag_selection_without_on_input_press() {
    struct Doc {
        edit: TextEdit,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w_full().h_full().padding(8.0).child(
            text_input(&s.edit, style())
                .key("ed")
                .size(300.0, 60.0)
                .multi_caret_click(MultiCaretClick::Primary)
                .on_edit(|s: &mut Doc| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("alpha beta gamma");
    edit.focused = true;
    edit.set_selection(0, 5); // "alpha"
    let mut rt = Runtime::new(Doc { edit }, view, (320.0, 80.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    let p_in_sel = point_in_cluster(&rt, "ed", 2, 0.5);
    let p_gamma = point_in_cluster(&rt, "ed", 14, 0.5);

    // Positive control: without Ctrl, dragging inside the selection arms `drag_selection` and moves text.
    rt.pointer_move(p_in_sel.0, p_in_sel.1);
    rt.pointer_down(p_in_sel.0, p_in_sel.1);
    rt.pointer_move(p_gamma.0, p_gamma.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_some(), "plain drag inside selection arms drag_selection");
    rt.pointer_up(p_gamma.0, p_gamma.1);
    rt.frame(1.0);
    assert_ne!(rt.state.edit.text, "alpha beta gamma", "plain drag inside selection moves text");

    // Reset and repeat with Ctrl held: additive mode must bypass `try_arm_text_drag`.
    rt.update(|s, _| {
        s.edit = TextEdit::new("alpha beta gamma");
        s.edit.focused = true;
        s.edit.set_selection(0, 5);
    });
    rt.frame(1.0);

    let ctrl = Mods { ctrl: true, cmd: true, ..Mods::default() };
    rt.physical_input(PhysicalInput::Modifiers(ctrl));
    rt.pointer_move(p_in_sel.0, p_in_sel.1);
    rt.pointer_down(p_in_sel.0, p_in_sel.1);
    rt.pointer_move(p_gamma.0, p_gamma.1);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().text_drag_drop_caret().is_none(), "additive press must bypass drag_selection arming");
    rt.pointer_up(p_gamma.0, p_gamma.1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0);
    assert_eq!(rt.state.edit.text, "alpha beta gamma", "additive drag must not move text");
}