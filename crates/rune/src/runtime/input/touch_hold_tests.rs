use super::*;
use crate::{ScrollSpec, col, el, row};

#[derive(Default)]
struct HoldNoMenuState {
    button_taps: usize,
    row_taps: Vec<usize>,
}

fn plain_view(_: &HoldNoMenuState, _: &mut Cx<HoldNoMenuState>) -> El {
    col()
        .size(390.0, 500.0)
        .child(
            el().key("button")
                .size(390.0, 100.0)
                .on_press(|s: &mut HoldNoMenuState| s.button_taps += 1),
        )
        .child(
            col()
                .key("list")
                .size(390.0, 400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children((0..30usize).map(|i| {
                    el().key(format!("row{i}"))
                        .size(390.0, 60.0)
                        .on_press(move |s: &mut HoldNoMenuState| s.row_taps.push(i))
                })),
        )
}

fn list_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    rt.scroll.scrolls[&id].offset
}

#[test]
fn touch_hold_without_context_menu_still_taps_and_pans() {
    let mut rt = Runtime::new(HoldNoMenuState::default(), plain_view, (390.0, 500.0), Env::default());
    rt.frame(0.0);

    // 1. Holding >= 0.5 s on a plain button and lifting in place still taps.
    rt.touch(1, TouchPhase::Started, 100.0, 50.0, 0.0);
    rt.frame(LONG_PRESS + 0.2);
    assert!(!rt.core().touch_in_menu(), "hold with no secondary target must not enter Mode::Menu");
    assert_eq!(rt.wake_deadline(), None, "spent hold must not schedule further wakes");
    assert_eq!(rt.state.button_taps, 0, "press fires on lift, not while held");
    rt.touch(1, TouchPhase::Ended, 100.0, 50.0, 0.7);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.button_taps, 1, "lifting after a long hold on a plain button still taps");
    assert!(!rt.touching());
    assert_eq!(rt.wake_deadline(), None);

    // 2. Holding >= 0.5 s on a plain scroll row and then lifting without moving still taps the row.
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, 195.0, 130.0, t1);
    rt.frame(LONG_PRESS + 0.2);
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.wake_deadline(), None);
    rt.touch(2, TouchPhase::Ended, 195.0, 130.0, t1 + 0.7);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.row_taps, [0], "lifting after a long hold on a plain row still taps");

    // 3. Holding >= 0.5 s on a plain scroll row and then dragging still pans and coasts without tapping.
    rt.state.row_taps.clear();
    let t2 = rt.core().clock;
    let start_y = 350.0;
    rt.touch(3, TouchPhase::Started, 195.0, start_y, t2);
    rt.frame(LONG_PRESS + 0.2);
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.wake_deadline(), None);
    let drag_dy = -200.0;
    for step in 1..=12 {
        let now = rt.core().clock;
        rt.touch(3, TouchPhase::Moved, 195.0, start_y + drag_dy * step as f32 / 12.0, now);
        rt.frame(1.0 / 60.0);
    }
    let end_t = rt.core().clock;
    rt.touch(3, TouchPhase::Ended, 195.0, start_y + drag_dy, end_t);
    rt.frame(1.0 / 60.0);
    let lifted = list_offset(&rt, "list");
    assert!(lifted >= 180.0, "list must follow the drag after a long hold: offset={lifted}");
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        list_offset(&rt, "list") > lifted + 50.0,
        "list must coast after dragging following a long hold: {} after {lifted}",
        list_offset(&rt, "list")
    );
    assert!(rt.state.row_taps.is_empty(), "panning after a long hold must not tap the row");
}

#[derive(Default)]
struct HoldWithMenuState {
    menu_taps: usize,
    menus: usize,
    ancestor_child_taps: usize,
    ancestor_menus: usize,
    long_press_taps: usize,
    long_presses: usize,
    list_row_taps: usize,
    list_row_menus: usize,
}

fn with_menu_view(_: &HoldWithMenuState, _: &mut Cx<HoldWithMenuState>) -> El {
    col()
        .size(390.0, 500.0)
        .child(
            row()
                .size(390.0, 100.0)
                .child(
                    el().key("with_menu")
                        .size(130.0, 100.0)
                        .on_press(|s: &mut HoldWithMenuState| s.menu_taps += 1)
                        .on_secondary_press(|s: &mut HoldWithMenuState, _, _| s.menus += 1),
                )
                .child(
                    el().key("ancestor")
                        .size(130.0, 100.0)
                        .on_secondary_press(|s: &mut HoldWithMenuState, _, _| s.ancestor_menus += 1)
                        .child(
                            el().key("ancestor_child")
                                .size(130.0, 100.0)
                                .on_press(|s: &mut HoldWithMenuState| s.ancestor_child_taps += 1),
                        ),
                )
                .child(
                    el().key("with_long_press")
                        .size(130.0, 100.0)
                        .on_press(|s: &mut HoldWithMenuState| s.long_press_taps += 1)
                        .on_long_press(|s: &mut HoldWithMenuState, _, _| s.long_presses += 1),
                ),
        )
        .child(
            col()
                .key("menu_list")
                .size(390.0, 400.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children((0..30usize).map(|i| {
                    el().key(format!("mrow{i}"))
                        .size(390.0, 60.0)
                        .on_press(|s: &mut HoldWithMenuState| s.list_row_taps += 1)
                        .on_secondary_press(|s: &mut HoldWithMenuState, _, _| s.list_row_menus += 1)
                })),
        )
}

#[test]
fn touch_hold_with_context_menu_or_long_press_triggers_without_tap_or_pan() {
    let mut rt = Runtime::new(HoldWithMenuState::default(), with_menu_view, (390.0, 500.0), Env::default());
    rt.frame(0.0);

    // 1. Direct on_secondary_press: hold triggers menu, enters Mode::Menu, lift does not tap.
    rt.touch(1, TouchPhase::Started, 65.0, 50.0, 0.0);
    rt.frame(LONG_PRESS + 0.2);
    assert!(rt.core().touch_in_menu());
    assert_eq!((rt.state.menus, rt.state.menu_taps), (1, 0));
    rt.touch(1, TouchPhase::Ended, 65.0, 50.0, 0.7);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.menus, rt.state.menu_taps), (1, 0));

    // 2. Ancestor on_secondary_press: hold triggers ancestor menu, lift does not tap child.
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, 195.0, 50.0, t1);
    rt.frame(LONG_PRESS + 0.2);
    assert!(rt.core().touch_in_menu());
    assert_eq!((rt.state.ancestor_menus, rt.state.ancestor_child_taps), (1, 0));
    rt.touch(2, TouchPhase::Ended, 195.0, 50.0, t1 + 0.7);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.ancestor_menus, rt.state.ancestor_child_taps), (1, 0));

    // 3. Explicit on_long_press: hold triggers on_long_press, enters Mode::Menu, lift does not tap.
    let t2 = rt.core().clock;
    rt.touch(3, TouchPhase::Started, 325.0, 50.0, t2);
    rt.frame(LONG_PRESS + 0.2);
    assert!(rt.core().touch_in_menu());
    assert_eq!((rt.state.long_presses, rt.state.long_press_taps), (1, 0));
    rt.touch(3, TouchPhase::Ended, 325.0, 50.0, t2 + 0.7);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.long_presses, rt.state.long_press_taps), (1, 0));

    // 4. Scroll row with on_secondary_press: hold triggers menu, subsequent move does not pan or tap.
    let t3 = rt.core().clock;
    rt.touch(4, TouchPhase::Started, 195.0, 350.0, t3);
    rt.frame(LONG_PRESS + 0.2);
    assert!(rt.core().touch_in_menu());
    assert_eq!(rt.state.list_row_menus, 1);
    for step in 1..=6 {
        let now = rt.core().clock;
        rt.touch(4, TouchPhase::Moved, 195.0, 350.0 - 20.0 * step as f32, now);
        rt.frame(1.0 / 60.0);
    }
    let end_t = rt.core().clock;
    rt.touch(4, TouchPhase::Ended, 195.0, 230.0, end_t);
    rt.frame(1.0 / 60.0);
    assert_eq!(list_offset(&rt, "menu_list"), 0.0, "moving after menu opened must not pan");
    assert_eq!((rt.state.list_row_menus, rt.state.list_row_taps), (1, 0));
}

#[test]
fn touch_hold_without_context_menu_under_web_policies_stays_pending_and_taps() {
    // 1. ConfirmingTimer (web iOS/iPadOS/macOS/Windows): confirm_touch_hold returns false and
    //    leaves the finger pending so lifting still taps.
    let mut rt = Runtime::new(HoldNoMenuState::default(), plain_view, (390.0, 500.0), Env::default());
    rt.core_mut().set_touch_hold_policy(TouchHoldPolicy::ConfirmingTimer);
    rt.frame(0.0);

    rt.touch(1, TouchPhase::Started, 100.0, 50.0, 0.0);
    rt.frame(LONG_PRESS + 0.05);
    let Some(TouchHoldCommand::Confirm(attempt)) = rt.core_mut().take_touch_hold_command() else {
        panic!("expected ConfirmHold command");
    };
    let fired = {
        let (core, app) = rt.split_mut();
        core.confirm_touch_hold(&app, attempt)
    };
    assert!(!fired, "confirm_touch_hold must return false when nothing takes a secondary click");
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.wake_deadline(), None);
    rt.touch(1, TouchPhase::Ended, 100.0, 50.0, 0.6);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.button_taps, 1);

    // 2. HostContextMenu (web Android/Linux/ChromeOS): host_touch_hold returns false, clears
    //    fallback wake, and leaves the finger pending so lifting still taps.
    rt.core_mut().set_touch_hold_policy(TouchHoldPolicy::HostContextMenu);
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, 100.0, 50.0, t1);
    assert!(rt.wake_deadline().is_some());
    let host_fired = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 2)
    };
    assert!(!host_fired, "host_touch_hold must return false when nothing takes a secondary click");
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.wake_deadline(), None, "spent host hold must clear fallback wake");
    rt.touch(2, TouchPhase::Ended, 100.0, 50.0, t1 + 0.6);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.button_taps, 2);
}
