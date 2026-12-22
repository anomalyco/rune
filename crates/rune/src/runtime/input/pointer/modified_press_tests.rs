//! Headless tests for pointer-only modifier-chord presses (`El::on_press_with`).

use std::rc::Rc;

use rune_a11y::{Action as Ak, ActionRequest, Role, TreeId};

use super::{P_PRESS, P_PRESS_SCALE};
use crate::color::Color;
use crate::runtime::{Env, Runtime};
use crate::{
    Cx, El, KeyPlatform, Mods, PhysicalInput, PointerButton, Tx, TxHandler, col, el, memo, row,
    text,
};

fn click_with<S: 'static>(rt: &mut Runtime<S>, mods: Mods, x: f32, y: f32) {
    rt.physical_input(PhysicalInput::Modifiers(mods));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    rt.frame(0.0);
}

#[test]
fn modified_press_preserves_el_and_node_sizes_and_cold_storage() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
    }

    // Empty Mods::NONE is a no-op and allocates neither Handlers nor HandlersRare.
    let noop = el().on_press_with(Mods::NONE, |_: &mut ()| {});
    assert!(noop.handlers.is_empty(), "Mods::NONE must not allocate Handlers");

    // Plain on_press still keeps HandlersRare unallocated.
    let plain = el().on_press(|_: &mut ()| {});
    assert!(plain.handlers.get().unwrap().rare.is_empty());

    // on_press_with stores behind Cold<HandlersRare>, preserves TxHandler Rc identity,
    // and never promotes a default group role to button.
    let handler = TxHandler::any(|_| {});
    let chord = el().on_press_with(Mods::ALT, handler.clone());
    assert!(chord.role == crate::el::RoleTag::GROUP);
    let h = chord.handlers.get().expect("on_press_with allocates Handlers");
    assert!(!h.rare.is_empty(), "on_press_with lives in HandlersRare");
    let entries = h.modified_presses.as_deref().expect("entry stored");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].mods, Mods::ALT);
    assert!(Rc::ptr_eq(&entries[0].handler, &handler.0));
}

#[test]
fn alt_cmd_and_ctrl_shift_chords_fire_without_hijacking_plain_on_press() {
    #[derive(Default)]
    struct S {
        events: Vec<&'static str>,
        last_button: Option<PointerButton>,
        last_mods: Option<Mods>,
        last_point: Option<(f32, f32)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(240.0, 120.0).child(
            el().key("row")
                .size(200.0, 60.0)
                .on_press(|s: &mut S| s.events.push("plain"))
                .on_press_with(Mods::ALT, |s: &mut S, tx: &mut Tx| {
                    s.events.push("alt-replaced");
                    s.last_mods = Some(tx.mods());
                })
                .on_press_with(Mods::ALT, |s: &mut S, tx: &mut Tx| {
                    s.events.push("alt");
                    s.last_button = Some(tx.button());
                    s.last_mods = Some(tx.mods());
                    s.last_point = tx.press_point().map(|p| (p.x, p.y));
                })
                .on_press_with(Mods::CMD, |s: &mut S| s.events.push("cmd"))
                .on_press_with(Mods::CTRL | Mods::SHIFT, |s: &mut S| s.events.push("ctrl-shift")),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);

    // 1. Plain click runs only on_press.
    click_with(&mut rt, Mods::NONE, 40.0, 20.0);
    assert_eq!(rt.state.events, ["plain"]);

    // 2. Alt+click runs the latest Alt chord handler, skips plain on_press, and carries
    //    Primary button, local press_point, and arrival-time Mods::ALT.
    rt.state.events.clear();
    click_with(&mut rt, Mods::ALT, 40.0, 20.0);
    assert_eq!(rt.state.events, ["alt"]);
    assert_eq!(rt.state.last_button, Some(PointerButton::Primary));
    assert_eq!(rt.state.last_mods, Some(Mods::ALT));
    assert_eq!(rt.state.last_point, Some((40.0, 20.0)));

    // 3. On macOS, Cmd (and Logo) match Mods::CMD, while plain Ctrl does not; Ctrl+Shift matches
    //    Mods::CTRL | Mods::SHIFT; unmatched Shift+click falls back to plain on_press.
    rt.state.events.clear();
    click_with(&mut rt, Mods::CMD, 40.0, 20.0);
    click_with(&mut rt, Mods::LOGO, 40.0, 20.0);
    click_with(&mut rt, Mods::CTRL | Mods::SHIFT, 40.0, 20.0);
    click_with(&mut rt, Mods::SHIFT, 40.0, 20.0);
    assert_eq!(rt.state.events, ["cmd", "cmd", "ctrl-shift", "plain"]);

    // 4. On Linux/Windows, Ctrl folds to primary and matches Mods::CMD.
    rt.set_key_platform(KeyPlatform::Linux);
    rt.state.events.clear();
    click_with(&mut rt, Mods::CTRL, 40.0, 20.0);
    click_with(&mut rt, Mods::CMD, 40.0, 20.0);
    click_with(&mut rt, Mods::CTRL | Mods::SHIFT, 40.0, 20.0);
    assert_eq!(rt.state.events, ["cmd", "cmd", "ctrl-shift"]);

    // 5. Releasing outside the element cancels the modified press without running either handler.
    rt.state.events.clear();
    rt.physical_input(PhysicalInput::Modifiers(Mods::ALT));
    rt.pointer_move(40.0, 20.0);
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(220.0, 100.0);
    rt.pointer_up(220.0, 100.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    rt.frame(0.0);
    assert!(rt.state.events.is_empty());
}

#[test]
fn modified_press_only_element_has_no_accesskit_click_or_button_role_promotion() {
    #[derive(Default)]
    struct S {
        alt_only: u32,
        plain_and_alt_plain: u32,
        plain_and_alt_alt: u32,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                row()
                    .key("chord_labelled")
                    .label("Chord Row")
                    .focusable(true)
                    .size(200.0, 40.0)
                    .on_press_with(Mods::ALT, |s: &mut S| s.alt_only += 1),
            )
            .child(
                row()
                    .key("chord_unlabelled")
                    .size(200.0, 40.0)
                    .on_press_with(Mods::ALT, |s: &mut S| s.alt_only += 10)
                    .child(text("Plain Label")),
            )
            .child(
                row()
                    .key("both_row")
                    .label("Both Row")
                    .size(200.0, 40.0)
                    .on_press(|s: &mut S| s.plain_and_alt_plain += 1)
                    .on_press_with(Mods::ALT, |s: &mut S| s.plain_and_alt_alt += 1),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();

    // Labelled chord-only row keeps Role::Group and exposes NO Action::Click.
    let (labelled_id, labelled_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("chord_labelled"))
        .expect("labelled group enters accessibility tree");
    assert_eq!(labelled_node.role(), Role::Group);
    assert!(
        !labelled_node.supports_action(Ak::Click),
        "chord-only element must not advertise AccessKit Action::Click"
    );

    // Invoking AccessKit Click on the chord-only node is rejected and fires nothing.
    let reject_click = ActionRequest {
        action: Ak::Click,
        target_tree: TreeId::ROOT,
        target_node: *labelled_id,
        data: None,
    };
    assert!(!rt.a11y_action(&reject_click));
    rt.frame(0.0);
    assert_eq!(rt.state.alt_only, 0);

    // Unlabelled chord-only row is not promoted to Role::Button and adds no Action::Click.
    assert!(
        tree.nodes
            .iter()
            .all(|(_, n)| n.author_id() != Some("chord_unlabelled") || (n.role() != Role::Button && !n.supports_action(Ak::Click))),
        "unlabelled chord-only element must not promote to button or Click"
    );

    // Row with both on_press and on_press_with advertises Click, and AccessKit Click runs ONLY on_press.
    let (both_id, both_node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("both_row"))
        .expect("row with on_press enters accessibility tree");
    assert_eq!(both_node.role(), Role::Button);
    assert!(both_node.supports_action(Ak::Click));
    let click_both = ActionRequest {
        action: Ak::Click,
        target_tree: TreeId::ROOT,
        target_node: *both_id,
        data: None,
    };
    assert!(rt.a11y_action(&click_both));
    rt.frame(0.0);
    assert_eq!((rt.state.plain_and_alt_plain, rt.state.plain_and_alt_alt), (1, 0));
}

#[test]
fn child_button_occlusion_focus_and_press_paint_isolation() {
    #[derive(Default)]
    struct S {
        show_popup: bool,
        show_modal: bool,
        row_disabled: bool,
        events: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut row_el = row()
            .key("row")
            .size(240.0, 60.0)
            .focusable(true)
            .press(Color::WHITE.alpha(0.3))
            .press_scale(0.9)
            .on_press(|s: &mut S| s.events.push("row-plain"))
            .on_press_with(Mods::ALT, |s: &mut S| s.events.push("row-alt"))
            .child(
                el().key("btn")
                    .size(60.0, 40.0)
                    .on_press(|s: &mut S| s.events.push("child-btn")),
            )
            .child(text("Row Body").size(160.0, 40.0));
        if s.row_disabled {
            row_el = row_el.disabled(true);
        }

        let mut root = col()
            .size(300.0, 200.0)
            .child(
                el().key("anchor")
                    .size(100.0, 30.0)
                    .focusable(true)
                    .on_press(|s: &mut S| s.events.push("anchor")),
            )
            .child(row_el)
            .child(
                el().key("outer")
                    .size(200.0, 50.0)
                    .on_press(|s: &mut S| s.events.push("outer-plain"))
                    .child(
                        el().key("inner_chord")
                            .size(100.0, 50.0)
                            .on_press_with(Mods::ALT, |s: &mut S| s.events.push("inner-alt")),
                    ),
            );

        if s.show_popup {
            root = root.child(
                el().key("popup")
                    .absolute(0.0, 30.0)
                    .size(240.0, 60.0)
                    .transition(crate::Transition::none())
                    .hit(),
            );
        }
        if s.show_modal {
            root = root.child(
                el().key("modal")
                    .absolute(200.0, 120.0)
                    .size(80.0, 60.0)
                    .modal(true, |s: &mut S| {
                        s.show_modal = false;
                        s.events.push("modal-dismiss");
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Focus the anchor first.
    let (ax, ay) = rt.find("anchor").unwrap();
    click_with(&mut rt, Mods::NONE, ax, ay);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
        Some("anchor")
    );
    rt.state.events.clear();

    // 1. Alt+click on the row body (outside the child button): fires row-alt, skips row-plain,
    //    keeps focus on anchor, and never triggers P_PRESS or P_PRESS_SCALE paint tracks.
    let row_id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("row")).unwrap().id;
    rt.physical_input(PhysicalInput::Modifiers(Mods::ALT));
    rt.pointer_move(140.0, 55.0);
    rt.pointer_down(140.0, 55.0);
    rt.frame(0.15);
    assert_eq!(rt.scene.get(row_id, P_PRESS).unwrap_or(0.0), 0.0, "no press paint on modified press");
    assert_eq!(rt.scene.get(row_id, P_PRESS_SCALE).unwrap_or(1.0), 1.0, "no press_scale on modified press");
    rt.pointer_up(140.0, 55.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["row-alt"]);
    assert_eq!(
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
        Some("anchor"),
        "modified press must not steal focus"
    );

    // 2. Both plain click and Alt+click on the child button run only the child button.
    rt.state.events.clear();
    let (bx, by) = rt.find("btn").unwrap();
    click_with(&mut rt, Mods::NONE, bx, by);
    click_with(&mut rt, Mods::ALT, bx, by);
    assert_eq!(rt.state.events, ["child-btn", "child-btn"]);

    // 3. Chord-only child inside plain-press parent: plain click falls through to parent,
    //    Alt+click fires child chord only.
    rt.state.events.clear();
    let (ix, iy) = rt.find("inner_chord").unwrap();
    click_with(&mut rt, Mods::NONE, ix, iy);
    click_with(&mut rt, Mods::ALT, ix, iy);
    assert_eq!(rt.state.events, ["outer-plain", "inner-alt"]);

    // 4. Sibling popup drawn over the row blocks Alt+click behind it.
    rt.state.events.clear();
    rt.update(|s, _| s.show_popup = true);
    rt.frame(0.0);
    click_with(&mut rt, Mods::ALT, 140.0, 55.0);
    assert!(rt.state.events.is_empty(), "overlying popup must block Alt+click");

    // 5. Active modal blocks Alt+click behind it (dismissing the modal instead).
    rt.update(|s, _| {
        s.show_popup = false;
        s.show_modal = true;
    });
    rt.frame(0.0);
    click_with(&mut rt, Mods::ALT, 140.0, 55.0);
    assert_eq!(rt.state.events, ["modal-dismiss"]);

    // 6. Disabled row ignores Alt+click.
    rt.state.events.clear();
    rt.update(|s, _| s.row_disabled = true);
    rt.frame(0.0);
    click_with(&mut rt, Mods::ALT, 140.0, 55.0);
    assert!(rt.state.events.is_empty(), "disabled row must ignore Alt+click");
}

#[test]
fn modified_press_updates_across_memo_reuse_and_keep_epoch() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        None,
        Alt,
        Cmd,
    }
    struct S {
        mode: Mode,
        hits: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Constant memo key while toggling/changing on_press_with on the memo root verifies both
        // memo_reuse::same_handlers and keep_epoch::handler_eq detect chord changes.
        let mut target = memo("chord-memo", (), || el().size(200.0, 80.0));
        target = match s.mode {
            Mode::None => target,
            Mode::Alt => target.on_press_with(Mods::ALT, |s: &mut S| s.hits.push("alt")),
            Mode::Cmd => target.on_press_with(Mods::CMD, |s: &mut S| s.hits.push("cmd")),
        };
        el().size(200.0, 80.0).child(target)
    }

    let mut rt = Runtime::new(
        S { mode: Mode::None, hits: Vec::new() },
        view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);

    click_with(&mut rt, Mods::ALT, 50.0, 40.0);
    assert!(rt.state.hits.is_empty());

    rt.update(|s, tx| {
        s.mode = Mode::Alt;
        tx.instant();
    });
    rt.frame(0.0);
    click_with(&mut rt, Mods::ALT, 50.0, 40.0);
    assert_eq!(rt.state.hits, ["alt"]);

    rt.update(|s, tx| {
        s.mode = Mode::Cmd;
        tx.instant();
    });
    rt.frame(0.0);
    click_with(&mut rt, Mods::ALT, 50.0, 40.0);
    click_with(&mut rt, Mods::CMD, 50.0, 40.0);
    assert_eq!(rt.state.hits, ["alt", "cmd"]);

    rt.update(|s, tx| {
        s.mode = Mode::None;
        tx.instant();
    });
    rt.frame(0.0);
    click_with(&mut rt, Mods::CMD, 50.0, 40.0);
    assert_eq!(rt.state.hits, ["alt", "cmd"]);
}

#[test]
fn latest_registered_aliased_modifier_chord_always_wins() {
    #[derive(Default)]
    struct S {
        events: Vec<&'static str>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(240.0, 180.0)
            .child(
                // Re-registering CMD after CTRL must move CMD to the latest slot so CMD wins
                // over CTRL on Linux/Windows where both fold to PRIMARY, while keeping CTRL
                // distinct on macOS.
                el().key("cmd_ctrl_cmd")
                    .size(200.0, 50.0)
                    .on_press_with(Mods::CMD, |s: &mut S| s.events.push("cmd-1"))
                    .on_press_with(Mods::CTRL, |s: &mut S| s.events.push("ctrl-2"))
                    .on_press_with(Mods::CMD, |s: &mut S| s.events.push("cmd-3")),
            )
            .child(
                // Symmetric: CTRL -> CMD -> CTRL keeps CTRL as the latest aliased winner off macOS.
                el().key("ctrl_cmd_ctrl")
                    .size(200.0, 50.0)
                    .on_press_with(Mods::CTRL, |s: &mut S| s.events.push("ctrl-1"))
                    .on_press_with(Mods::CMD, |s: &mut S| s.events.push("cmd-2"))
                    .on_press_with(Mods::CTRL, |s: &mut S| s.events.push("ctrl-3")),
            )
            .child(
                // On macOS, CMD and LOGO alias to PRIMARY; re-registering CMD after LOGO must win.
                el().key("cmd_logo_cmd")
                    .size(200.0, 50.0)
                    .on_press_with(Mods::CMD, |s: &mut S| s.events.push("cmd-1"))
                    .on_press_with(Mods::LOGO, |s: &mut S| s.events.push("logo-2"))
                    .on_press_with(Mods::CMD, |s: &mut S| s.events.push("cmd-3")),
            )
    }

    // Deduplication: re-registering an exact chord keeps one entry per distinct Mods.
    let dedup = el()
        .on_press_with(Mods::CMD, |_: &mut S| {})
        .on_press_with(Mods::CTRL, |_: &mut S| {})
        .on_press_with(Mods::CMD, |_: &mut S| {});
    let entries = dedup
        .handlers
        .get()
        .and_then(|h| h.modified_presses.as_deref())
        .expect("entries stored");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].mods, Mods::CTRL);
    assert_eq!(entries[1].mods, Mods::CMD);

    let mut rt = Runtime::new(S::default(), view, (240.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let (x1, y1) = rt.find("cmd_ctrl_cmd").unwrap();
    let (x2, y2) = rt.find("ctrl_cmd_ctrl").unwrap();
    let (x3, y3) = rt.find("cmd_logo_cmd").unwrap();

    // Linux & Windows: CMD and CTRL alias to PRIMARY; latest registration wins.
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.state.events.clear();
        click_with(&mut rt, Mods::CTRL, x1, y1);
        click_with(&mut rt, Mods::CMD, x1, y1);
        click_with(&mut rt, Mods::CMD, x2, y2);
        click_with(&mut rt, Mods::CTRL, x2, y2);
        click_with(&mut rt, Mods::CMD, x3, y3);
        click_with(&mut rt, Mods::LOGO, x3, y3);
        assert_eq!(
            rt.state.events,
            ["cmd-3", "cmd-3", "ctrl-3", "ctrl-3", "cmd-3", "logo-2"]
        );
    }

    // macOS: CMD and LOGO alias to PRIMARY while CTRL stays distinct.
    rt.set_key_platform(KeyPlatform::Mac);
    rt.state.events.clear();
    click_with(&mut rt, Mods::CMD, x1, y1);
    click_with(&mut rt, Mods::CTRL, x1, y1);
    click_with(&mut rt, Mods::CMD, x2, y2);
    click_with(&mut rt, Mods::CTRL, x2, y2);
    click_with(&mut rt, Mods::LOGO, x3, y3);
    click_with(&mut rt, Mods::CMD, x3, y3);
    assert_eq!(
        rt.state.events,
        ["cmd-3", "ctrl-2", "cmd-2", "ctrl-3", "cmd-3", "cmd-3"]
    );
}
