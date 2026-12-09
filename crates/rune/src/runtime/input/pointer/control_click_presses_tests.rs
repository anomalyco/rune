use crate::input::host_events::{ButtonAction, MouseButtonInput, is_control_click, mouse_button_core};
use crate::runtime::Runtime;
use crate::{Cx, Drag, El, Env, Mods, Phase, PointerButton, TextEdit, TextStyle, Tx, col, el, memo, row, text_input};

fn send_button<S: 'static>(
    rt: &mut Runtime<S>,
    x: f32,
    y: f32,
    button: PointerButton,
    pressed: bool,
    mods: Mods,
    ctrl_click_is_secondary: bool,
    control_click: &mut bool,
) -> ButtonAction {
    rt.physical_input(crate::PhysicalInput::Modifiers(mods));
    let (core, mut app) = rt.split_mut();
    mouse_button_core(
        core,
        &mut app,
        MouseButtonInput {
            x,
            y,
            button,
            pressed,
            mods,
            ctrl_click_is_secondary,
            queue_mods_on_primary_down: true,
        },
        control_click,
    )
}

#[test]
fn control_click_presses_keeps_macos_ctrl_primary_click_and_drag_primary_with_ctrl_mod() {
    #[derive(Default)]
    struct S {
        field: TextEdit,
        canvas_press_mods: Vec<Mods>,
        canvas_double: usize,
        canvas_secondary: usize,
        canvas_drag: Vec<(Phase, PointerButton, bool)>,
        any_buttons: Vec<PointerButton>,
        list_press: usize,
        list_secondary: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 200.0)
            .on_any_press(|s: &mut S, b, _, _| s.any_buttons.push(b))
            .children([
                text_input(&s.field, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(300.0, 40.0)
                    .on_edit(|s: &mut S| &mut s.field),
                row().size(300.0, 160.0).children([
                    el().key("canvas")
                        .size(200.0, 160.0)
                        .control_click_presses()
                        .on_press(|s: &mut S, tx: &mut Tx| s.canvas_press_mods.push(tx.mods()))
                        .on_double_press(|s: &mut S| s.canvas_double += 1)
                        .on_secondary_press(|s: &mut S, _, _| s.canvas_secondary += 1)
                        .on_drag(|s: &mut S, d: &mut Drag, tx| {
                            s.canvas_drag.push((d.phase, tx.button(), tx.mods().ctrl));
                        }),
                    el().key("layers")
                        .size(100.0, 160.0)
                        .on_press(|s: &mut S| s.list_press += 1)
                        .on_secondary_press(|s: &mut S, _, _| s.list_secondary += 1),
                ]),
            ])
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    // Focus the text field first so we verify Ctrl+primary click on the canvas blurs it.
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.pointer_up(50.0, 20.0);
    rt.frame(0.0);
    assert!(rt.state.field.focused);
    rt.state.any_buttons.clear();

    let ctrl = Mods { ctrl: true, ..Default::default() };
    let mut control_click = false;

    // 1. Stationary Ctrl + primary click on opted-in canvas stays primary, carries ctrl=true,
    //    blurs the text field, and does not trigger on_secondary_press.
    rt.pointer_move(100.0, 100.0);
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::PrimaryDown,
    );
    assert!(!control_click);
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Primary, false, ctrl, true, &mut control_click),
        ButtonAction::PrimaryUp,
    );
    rt.frame(0.0);
    assert!(!rt.state.field.focused, "primary Ctrl+click on canvas blurs focused text field");
    assert_eq!(rt.state.canvas_press_mods.len(), 1);
    assert!(rt.state.canvas_press_mods[0].ctrl);
    assert_eq!(rt.state.canvas_secondary, 0);
    assert_eq!(rt.state.any_buttons, vec![PointerButton::Primary]);

    // 2. Second stationary Ctrl + primary click within double-click slop counts as double-press.
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::PrimaryDown,
    );
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Primary, false, ctrl, true, &mut control_click),
        ButtonAction::PrimaryUp,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.canvas_double, 1);
    assert_eq!(rt.state.canvas_secondary, 0);

    // 3. Ctrl + primary drag starting on canvas stays primary even after dragging outside the
    //    canvas and releasing Ctrl before mouse-up.
    rt.state.canvas_drag.clear();
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::PrimaryDown,
    );
    rt.pointer_move(250.0, 100.0);
    rt.frame(0.0);
    assert_eq!(
        send_button(&mut rt, 250.0, 100.0, PointerButton::Primary, false, Mods::default(), true, &mut control_click),
        ButtonAction::PrimaryUp,
    );
    rt.frame(0.0);
    assert!(
        rt.state.canvas_drag.iter().any(|&(p, b, c)| p == Phase::Down && b == PointerButton::Primary && c),
        "drag down saw Primary with ctrl=true: {:?}",
        rt.state.canvas_drag,
    );
    assert!(
        rt.state.canvas_drag.iter().any(|&(p, b, _)| p == Phase::Up && b == PointerButton::Primary),
        "drag up paired as Primary even outside canvas: {:?}",
        rt.state.canvas_drag,
    );
    assert_eq!(rt.state.canvas_secondary, 0);

    // 4. Real secondary button on the same canvas still reaches on_secondary_press.
    rt.pointer_move(100.0, 100.0);
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Secondary, true, Mods::default(), true, &mut control_click),
        ButtonAction::SecondaryDown,
    );
    assert_eq!(
        send_button(&mut rt, 100.0, 100.0, PointerButton::Secondary, false, Mods::default(), true, &mut control_click),
        ButtonAction::SecondaryUp,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.canvas_secondary, 1);

    // 5. Sibling without control_click_presses keeps default macOS Ctrl+click -> secondary click,
    //    and pairs release as secondary even if pointer moves over the opted-in canvas and Ctrl lifts.
    rt.pointer_move(250.0, 100.0);
    assert_eq!(
        send_button(&mut rt, 250.0, 100.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::SecondaryDown,
    );
    assert!(control_click);
    rt.pointer_move(250.0, 100.0);
    assert_eq!(
        send_button(&mut rt, 250.0, 100.0, PointerButton::Primary, false, Mods::default(), true, &mut control_click),
        ButtonAction::SecondaryUp,
    );
    assert!(!control_click);
    rt.frame(0.0);
    assert_eq!(rt.state.list_press, 0);
    assert_eq!(rt.state.list_secondary, 1);
}

#[test]
fn control_click_presses_inherits_to_descendants_and_respects_overlapping_siblings() {
    #[derive(Default)]
    struct S {
        grip_press: usize,
        grip_secondary: usize,
        toolbar_press: usize,
        toolbar_secondary: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(300.0, 200.0).children([
            // Bare container with ONLY control_click_presses (no other handler on itself) plus a child grip.
            el().key("canvas")
                .size(300.0, 200.0)
                .control_click_presses()
                .child(
                    el().key("grip")
                        .absolute(20.0, 20.0)
                        .size(60.0, 60.0)
                        .on_press(|s: &mut S, tx: &mut Tx| {
                            if tx.mods().ctrl { s.grip_press += 1; }
                        })
                        .on_secondary_press(|s: &mut S, _, _| s.grip_secondary += 1),
                ),
            // Sibling floating toolbar painted above the canvas without control_click_presses.
            el().key("toolbar")
                .absolute(150.0, 20.0)
                .size(100.0, 60.0)
                .on_press(|s: &mut S| s.toolbar_press += 1)
                .on_secondary_press(|s: &mut S, _, _| s.toolbar_secondary += 1),
        ])
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    let ctrl = Mods { ctrl: true, ..Default::default() };
    let mut control_click = false;

    // Bare opted-in container registers a hit rect over its empty background.
    assert!(rt.core().control_click_presses_at(20.0, 150.0));
    assert!(!is_control_click(rt.core(), Some((20.0, 150.0)), true, true));

    // Descendant grip inherits control_click_presses from its canvas ancestor.
    rt.pointer_move(40.0, 40.0);
    assert_eq!(
        send_button(&mut rt, 40.0, 40.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::PrimaryDown,
    );
    assert_eq!(
        send_button(&mut rt, 40.0, 40.0, PointerButton::Primary, false, ctrl, true, &mut control_click),
        ButtonAction::PrimaryUp,
    );
    rt.frame(0.0);
    assert_eq!((rt.state.grip_press, rt.state.grip_secondary), (1, 0));

    // Real right-click on the descendant grip still reaches on_secondary_press.
    assert_eq!(
        send_button(&mut rt, 40.0, 40.0, PointerButton::Secondary, true, Mods::default(), true, &mut control_click),
        ButtonAction::SecondaryDown,
    );
    assert_eq!(
        send_button(&mut rt, 40.0, 40.0, PointerButton::Secondary, false, Mods::default(), true, &mut control_click),
        ButtonAction::SecondaryUp,
    );
    rt.frame(0.0);
    assert_eq!((rt.state.grip_press, rt.state.grip_secondary), (1, 1));

    // Overlapping sibling toolbar painted after the canvas does NOT inherit control_click_presses.
    assert!(!rt.core().control_click_presses_at(180.0, 40.0));
    rt.pointer_move(180.0, 40.0);
    assert_eq!(
        send_button(&mut rt, 180.0, 40.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::SecondaryDown,
    );
    assert_eq!(
        send_button(&mut rt, 180.0, 40.0, PointerButton::Primary, false, ctrl, true, &mut control_click),
        ButtonAction::SecondaryUp,
    );
    rt.frame(0.0);
    assert_eq!((rt.state.toolbar_press, rt.state.toolbar_secondary), (0, 1));
}

#[test]
fn control_click_presses_respects_modals_inert_and_off_macos() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
        inert_canvas: bool,
        modal_secondary: usize,
        dismissed: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut canvas = el().key("canvas").size(300.0, 200.0).control_click_presses();
        if s.inert_canvas {
            canvas = canvas.inert();
        }
        if s.modal_open {
            canvas = canvas.child(
                el().key("dialog")
                    .absolute(80.0, 40.0)
                    .size(140.0, 120.0)
                    .modal(true, |s: &mut S| {
                        s.modal_open = false;
                        s.dismissed += 1;
                    })
                    .child(
                        el().key("item")
                            .size(140.0, 60.0)
                            .on_secondary_press(|s: &mut S, _, _| s.modal_secondary += 1),
                    ),
            );
        }
        canvas
    }

    let mut rt = Runtime::new(S { modal_open: true, ..Default::default() }, view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    let ctrl = Mods { ctrl: true, ..Default::default() };
    let mut control_click = false;

    // 1. Inside a modal child of an opted-in canvas, the ancestor walk stops at the modal.
    assert!(!rt.core().control_click_presses_at(100.0, 60.0));
    rt.pointer_move(100.0, 60.0);
    assert_eq!(
        send_button(&mut rt, 100.0, 60.0, PointerButton::Primary, true, ctrl, true, &mut control_click),
        ButtonAction::SecondaryDown,
    );
    assert_eq!(
        send_button(&mut rt, 100.0, 60.0, PointerButton::Primary, false, ctrl, true, &mut control_click),
        ButtonAction::SecondaryUp,
    );
    rt.frame(0.0);
    assert_eq!(rt.state.modal_secondary, 1);

    // 2. Outside the modal (over the blocked canvas behind it), control_click_presses_at is false.
    assert!(!rt.core().control_click_presses_at(20.0, 20.0));
    assert!(is_control_click(rt.core(), Some((20.0, 20.0)), true, true));

    // 3. Off macOS (ctrl_click_is_secondary = false), is_control_click is always false.
    assert!(!is_control_click(rt.core(), Some((20.0, 20.0)), true, false));
    assert!(!is_control_click(rt.core(), None, true, false));

    // 4. Inert opted-in element does not intercept control-click.
    rt.update(|s, _| {
        s.modal_open = false;
        s.inert_canvas = true;
    });
    rt.frame(0.0);
    assert!(!rt.core().control_click_presses_at(20.0, 20.0));

    // When no longer inert (and modal closed), the canvas intercepts control-click again.
    rt.update(|s, _| s.inert_canvas = false);
    rt.frame(0.0);
    assert!(rt.core().control_click_presses_at(20.0, 20.0));
}

#[test]
fn control_click_presses_updates_across_memo_reuse() {
    #[derive(Default)]
    struct S {
        opt_in: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Constant memo dep key with .control_click_presses() toggled on the memo root:
        // memo_reuse::same_handlers must detect the flag change.
        let mut box_el = memo("canvas-memo", (), || el().size(200.0, 200.0).hit());
        if s.opt_in {
            box_el = box_el.control_click_presses();
        }
        el().size(200.0, 200.0).child(box_el)
    }

    let mut rt = Runtime::new(S { opt_in: false }, view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    assert!(!rt.core().control_click_presses_at(50.0, 50.0));

    rt.update(|s, tx| {
        s.opt_in = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.core().control_click_presses_at(50.0, 50.0));

    rt.update(|s, tx| {
        s.opt_in = false;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(!rt.core().control_click_presses_at(50.0, 50.0));
}