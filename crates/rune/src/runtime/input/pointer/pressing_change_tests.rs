use std::cell::RefCell;
use std::rc::Rc;

use crate::el::{BoolHandler, Drag, El, Phase, ScrollSpec, Tx, col, el, row};
use crate::runtime::{Env, Node, Runtime};
use crate::{Cx, TouchPhase};

fn thumb_width<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    let idx = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
    let b = rt.drawn_box(idx);
    b[2] - b[0]
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    rt.scroll.scrolls[&id].offset
}

#[test]
fn pressing_change_keeps_el_node_and_tx_sizes_pinned() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Node>() <= 104);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn press_down_and_release_widens_switch_thumb_and_preserves_on_press_activation() {
    #[derive(Default)]
    struct SwitchApp {
        on: bool,
        thumb_wide: bool,
        pressing_events: Vec<bool>,
        press_count: u32,
    }

    fn view(s: &SwitchApp, _: &mut Cx<SwitchApp>) -> El {
        let thumb_w = if s.thumb_wide { 32.0 } else { 24.0 };
        col().size(200.0, 120.0).child(
            row()
                .key("switch")
                .role("switch")
                .size(60.0, 32.0)
                .on_press(|s: &mut SwitchApp| {
                    s.on = !s.on;
                    s.press_count += 1;
                })
                .on_pressing_change(|s: &mut SwitchApp, pressing, _| {
                    s.thumb_wide = pressing;
                    s.pressing_events.push(pressing);
                })
                .child(el().key("thumb").size(thumb_w, 24.0).instant_changes()),
        )
    }

    let mut rt = Runtime::new(SwitchApp::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!((thumb_width(&rt, "thumb") - 24.0).abs() < 0.01);
    assert!(rt.state.pressing_events.is_empty());

    let (sx, sy) = rt.find("switch").unwrap();
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true]);
    assert!(rt.state.thumb_wide);
    assert!(!rt.state.on, "on_press must not activate until release");
    assert_eq!(rt.state.press_count, 0);
    assert!((thumb_width(&rt, "thumb") - 32.0).abs() < 0.01);
    assert!(rt.pressing());

    // Moving while still pressed must not re-fire `true`.
    rt.pointer_move(sx + 2.0, sy + 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true]);

    // Release inside activates `on_press` and fires `false` once.
    rt.pointer_up(sx + 2.0, sy + 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true, false]);
    assert!(!rt.state.thumb_wide);
    assert!(rt.state.on);
    assert_eq!(rt.state.press_count, 1);
    assert!((thumb_width(&rt, "thumb") - 24.0).abs() < 0.01);
    assert!(!rt.pressing());
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Release outside clears pressing without activating `on_press`.
    rt.state.pressing_events.clear();
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true]);
    rt.pointer_move(180.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true], "held press keeps ownership until release or cancel");
    rt.pointer_up(180.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true, false]);
    assert!(!rt.state.thumb_wide);
    assert_eq!(rt.state.press_count, 1, "release outside must not fire on_press");
}

#[test]
fn switch_in_touch_scroll_view_cancels_pressing_on_scroll_and_preserves_tap() {
    #[derive(Default)]
    struct ScrollSwitch {
        toggled: u32,
        thumb_wide: bool,
        pressing_events: Vec<bool>,
    }

    fn view(s: &ScrollSwitch, _: &mut Cx<ScrollSwitch>) -> El {
        let thumb_w = if s.thumb_wide { 32.0 } else { 24.0 };
        col()
            .key("list")
            .size(200.0, 140.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("lead-spacer").w_full().h(80.0))
            .child(
                row()
                    .key("switch")
                    .role("switch")
                    .size(80.0, 40.0)
                    .on_press(|s: &mut ScrollSwitch| s.toggled += 1)
                    .on_pressing_change(|s: &mut ScrollSwitch, pressing, _| {
                        s.thumb_wide = pressing;
                        s.pressing_events.push(pressing);
                    })
                    .child(el().key("thumb").size(thumb_w, 24.0)),
            )
            .children((0..15).map(|i| el().key(format!("spacer-{i}")).w_full().h(40.0)))
    }

    let mut rt = Runtime::new(ScrollSwitch::default(), view, (200.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Touch tap within slop: fires true -> false and activates `on_press` once.
    let (sx, sy) = rt.find("switch").unwrap();
    rt.touch(1, TouchPhase::Started, sx, sy, 0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true]);
    assert!(rt.state.thumb_wide);
    assert_eq!(rt.state.toggled, 0);

    rt.touch(1, TouchPhase::Ended, sx, sy + 2.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true, false]);
    assert!(!rt.state.thumb_wide);
    assert_eq!(rt.state.toggled, 1);
    assert_eq!(scroll_offset(&rt, "list"), 0.0);

    // 2. Vertical drag starting on the switch turns into scroll: loses press ownership -> `false`,
    //    scrolls smoothly, and lifts with zero tap activation and zero duplicate `false`.
    rt.state.pressing_events.clear();
    rt.touch(2, TouchPhase::Started, sx, sy, 0.2);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true]);
    assert!(rt.state.thumb_wide);

    for step in 1..=5 {
        rt.touch(2, TouchPhase::Moved, sx, sy - step as f32 * 12.0, 0.2 + step as f64 * 0.01);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true, false], "scroll takeover must clear pressing once");
    assert!(!rt.state.thumb_wide);
    assert_eq!(rt.state.toggled, 1, "scroll takeover must not activate on_press");
    assert!(scroll_offset(&rt, "list") > 40.0, "scroll view must scroll smoothly: {}", scroll_offset(&rt, "list"));

    rt.touch(2, TouchPhase::Ended, sx, sy - 60.0, 0.26);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing_events, [true, false], "lifting after scroll must not duplicate false");
    assert_eq!(rt.state.toggled, 1);
}

#[test]
fn pointer_cancel_and_touch_cancel_clear_pressing_once_without_activation() {
    #[derive(Default)]
    struct CancelApp {
        taps: u32,
        events: Vec<bool>,
    }

    fn view(_: &CancelApp, _: &mut Cx<CancelApp>) -> El {
        col().size(200.0, 100.0).child(
            el().key("btn")
                .size(80.0, 40.0)
                .on_press(|s: &mut CancelApp| s.taps += 1)
                .on_pressing_change(|s: &mut CancelApp, p, _| s.events.push(p)),
        )
    }

    let mut rt = Runtime::new(CancelApp::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (bx, by) = rt.find("btn").unwrap();

    // Mouse cancel_pointer clears pressing once and skips activation.
    rt.pointer_down(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);
    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.taps, 0);
    assert!(!rt.pressing());

    // Subsequent release does not re-fire `false`.
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.taps, 0);

    // Touch cancel clears pressing once and skips activation.
    rt.state.events.clear();
    rt.touch(7, TouchPhase::Started, bx, by, 0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);
    rt.touch(7, TouchPhase::Cancelled, bx, by, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.taps, 0);
}

#[test]
fn disabled_controls_never_fire_true_and_disabling_while_held_fires_false() {
    #[derive(Default)]
    struct DisabledApp {
        disabled: bool,
        events: Vec<(&'static str, bool)>,
    }

    fn view(s: &DisabledApp, _: &mut Cx<DisabledApp>) -> El {
        col().size(200.0, 160.0)
            .child(
                el().key("always-disabled")
                    .role("switch")
                    .size(80.0, 32.0)
                    .disabled(true)
                    .on_press(|_: &mut DisabledApp| {})
                    .on_pressing_change(|s: &mut DisabledApp, p, _| s.events.push(("always", p))),
            )
            .child(
                col().size(80.0, 32.0).disabled(true).child(
                    el().key("child-of-disabled")
                        .size(80.0, 32.0)
                        .on_press(|_: &mut DisabledApp| {})
                        .on_pressing_change(|s: &mut DisabledApp, p, _| s.events.push(("child", p))),
                ),
            )
            .child(
                el().key("dynamic")
                    .role("switch")
                    .size(80.0, 32.0)
                    .disabled(s.disabled)
                    .on_press(|_: &mut DisabledApp| {})
                    .on_pressing_change(|s: &mut DisabledApp, p, _| s.events.push(("dynamic", p))),
            )
    }

    let mut rt = Runtime::new(DisabledApp::default(), view, (200.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    for key in ["always-disabled", "child-of-disabled"] {
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.events.is_empty(), "disabled controls must never fire: {:?}", rt.state.events);

    // Enabled control held down, then disabled mid-press -> fires `false` once.
    let (dx, dy) = rt.find("dynamic").unwrap();
    rt.pointer_down(dx, dy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [("dynamic", true)]);

    rt.update(|s, _| s.disabled = true);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [("dynamic", true), ("dynamic", false)]);

    // Releasing after disable does not duplicate `false`.
    rt.pointer_up(dx, dy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [("dynamic", true), ("dynamic", false)]);
}

#[test]
fn unmount_while_held_fires_false_once_without_spurious_re_entry() {
    struct MountApp {
        show: bool,
        events: Vec<bool>,
    }

    fn view(s: &MountApp, _: &mut Cx<MountApp>) -> El {
        let mut root = col().size(200.0, 100.0);
        if s.show {
            root = root.child(
                el().key("ephemeral")
                    .size(80.0, 40.0)
                    .on_press(|_: &mut MountApp| {})
                    .on_pressing_change(|s: &mut MountApp, p, _| s.events.push(p)),
            );
        }
        root
    }

    let mut rt = Runtime::new(MountApp { show: true, events: Vec::new() }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("ephemeral").unwrap();
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);

    rt.update(|s, _| s.show = false);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);

    // Remounting while the pointer button is still down must not spuriously re-fire `true`.
    rt.update(|s, _| s.show = true);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);

    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
}

#[test]
fn passive_observer_never_consumes_input_and_follows_drag_claim_and_erased_handles() {
    #[derive(Default)]
    struct PassiveApp {
        btn_taps: u32,
        overlay_events: Vec<bool>,
        child_events: Vec<bool>,
        pager_events: Vec<bool>,
        pager_drags: u32,
        any_log: Rc<RefCell<Vec<(&'static str, bool)>>>,
    }

    fn view(s: &PassiveApp, _: &mut Cx<PassiveApp>) -> El {
        let log_a = s.any_log.clone();
        let log_b = s.any_log.clone();
        col().size(240.0, 160.0)
            // Passive overlay with ONLY `on_pressing_change` covering a button below: must not consume clicks.
            .child(
                el().key("stack").size(100.0, 50.0)
                    .child(
                        el().key("under-btn")
                            .absolute(0.0, 0.0)
                            .size(100.0, 50.0)
                            .on_press(|s: &mut PassiveApp| s.btn_taps += 1)
                            .on_pressing_change_any(move |p, _| log_a.borrow_mut().push(("any", p)))
                            .chain_on_pressing_change_handler(BoolHandler::any(move |p, _| {
                                log_b.borrow_mut().push(("chain", p));
                            })),
                    )
                    .child(
                        el().key("passive-cover")
                            .absolute(0.0, 0.0)
                            .size(100.0, 50.0)
                            .on_pressing_change(|s: &mut PassiveApp, p, _| s.overlay_events.push(p)),
                    ),
            )
            // Ancestor `claims_drag_axis` steals press ownership from a pressable child.
            .child(
                row().key("pager")
                    .size(200.0, 60.0)
                    .on_drag(|s: &mut PassiveApp, d: &mut Drag, _| {
                        if d.phase == Phase::Down { s.pager_drags += 1; }
                    })
                    .claims_drag_axis(true)
                    .on_pressing_change_handler(BoolHandler::new(|s: &mut PassiveApp, p, _| {
                        s.pager_events.push(p);
                    }))
                    .child(
                        el().key("card")
                            .size(100.0, 60.0)
                            .on_press(|_: &mut PassiveApp| {})
                            .on_pressing_change(|s: &mut PassiveApp, p, _| s.child_events.push(p)),
                    ),
            )
    }

    let mut rt = Runtime::new(PassiveApp::default(), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Click through passive cover reaches `under-btn` and fires chained erased/any observers.
    let (ux, uy) = rt.find("under-btn").unwrap();
    rt.pointer_down(ux, uy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(ux, uy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.btn_taps, 1, "passive cover must not swallow clicks");
    assert!(rt.state.overlay_events.is_empty(), "passive cover without press ownership must never fire");
    assert_eq!(
        *rt.state.any_log.borrow(),
        [("any", true), ("chain", true), ("any", false), ("chain", false)]
    );

    // 2. Horizontal drag past threshold transfers ownership from `card` to `pager`.
    let (cx, cy) = rt.find("card").unwrap();
    rt.pointer_down(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.child_events, [true]);
    assert!(rt.state.pager_events.is_empty());

    rt.pointer_move(cx + 20.0, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pager_drags, 1);
    assert_eq!(rt.state.child_events, [true, false], "claimed child loses press ownership");
    assert_eq!(rt.state.pager_events, [true], "claiming ancestor gains press ownership");

    rt.pointer_up(cx + 20.0, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.child_events, [true, false]);
    assert_eq!(rt.state.pager_events, [true, false]);
}

#[test]
fn rebind_press_path_before_queued_true_drains_delivers_balanced_true_then_false() {
    #[derive(Default)]
    struct RebindApp {
        insert_banner: bool,
        events: Vec<bool>,
        presses: u32,
    }

    fn view(s: &RebindApp, _: &mut Cx<RebindApp>) -> El {
        let mut root = col().size(200.0, 220.0);
        if s.insert_banner {
            // Unkeyed sibling shifts the unkeyed wrapper below, exercising `rebind_press_path`.
            root = root.child(el().h(40.0));
        }
        root.child(col().child(
            el().key("btn")
                .size(100.0, 40.0)
                .on_press(|s: &mut RebindApp| s.presses += 1)
                .on_pressing_change(|s: &mut RebindApp, p, _| s.events.push(p)),
        ))
    }

    let mut rt = Runtime::new(RebindApp::default(), view, (200.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Direct commit while `Action::PressingChange(old_path, true, id)` is still in `frame.queue`.
    let old_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.to_string();
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    assert!(rt.state.events.is_empty());

    rt.state.insert_banner = true;
    let mut tx = Tx::default();
    tx.instant();
    rt.commit(&tx);
    let new_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.to_string();
    assert_ne!(new_path, old_path, "unkeyed sibling insertion must shift the held button path");
    assert!(
        rt.core().frame.queue.iter().any(|a| matches!(
            a,
            crate::runtime::input::action::Action::PressingChange(p, true, _) if p == &new_path
        )),
        "queued PressingChange(true) must rebind to the shifted path",
    );
    assert!(rt.state.events.is_empty(), "commit alone must not drain queued actions");

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true], "rebound queued true must still deliver");

    let (nx, ny) = rt.find("btn").unwrap();
    rt.pointer_up(nx, ny);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.presses, 1);

    // 2. Host settle commit (`settle_before_input`) after `frame.queue` was already taken out for draining.
    rt.update(|s, tx| {
        s.insert_banner = false;
        s.events.clear();
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let old_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.to_string();
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.update(|s, tx| {
        s.insert_banner = true;
        tx.instant();
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let new_path = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("btn")).unwrap().path.to_string();
    assert_ne!(new_path, old_path);
    assert_eq!(rt.state.events, [true], "settle_before_input path shift must still deliver true");

    let (nx, ny) = rt.find("btn").unwrap();
    rt.pointer_up(nx, ny);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.presses, 2);
}

#[test]
fn clear_for_stage_teardown_balances_delivered_true_and_drops_undelivered_true() {
    #[derive(Default)]
    struct StageApp {
        events: Vec<bool>,
    }

    struct StoryState {
        events: Rc<RefCell<Vec<bool>>>,
    }

    fn app_view(_: &StageApp, _: &mut Cx<StageApp>) -> El {
        col().size(200.0, 120.0).child(
            el().key("app-btn")
                .size(80.0, 40.0)
                .on_press(|_: &mut StageApp| {})
                .on_pressing_change(|s: &mut StageApp, p, _| s.events.push(p)),
        )
    }

    fn story_view(_: &StoryState, _: &mut Cx<StoryState>) -> El {
        col().size(200.0, 120.0).child(
            el().key("story-btn")
                .size(80.0, 40.0)
                .on_press(|_: &mut StoryState| {})
                .on_pressing_change(|s: &mut StoryState, p, _| s.events.borrow_mut().push(p)),
        )
    }

    let story_events = Rc::new(RefCell::new(Vec::new()));
    let story_log = story_events.clone();
    let playground = crate::Playground::<StageApp>::new()
        .enabled(true)
        .story(crate::Story::new("StageA", move || StoryState { events: story_log.clone() }, story_view));
    let spec = crate::AppSpec::new("pressing-stage", (800.0, 500.0), StageApp::default, app_view);
    let mut rt = Runtime::new(StageApp::default(), app_view, (800.0, 500.0), Env::new(true, 1.0));
    crate::playground::attach(&mut rt, Some(playground), &spec, Some(Some("StageA".into())), None, false).unwrap();
    rt.frame(0.0);

    // 1. Holding a playground story button after delivered `true`, then closing playground -> balanced `false` on story state.
    let (sx, sy) = rt.find("story-btn").unwrap();
    rt.pointer_down(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(*story_events.borrow(), [true]);

    rt.update(|_, tx| tx.close_playground());
    rt.frame(1.0 / 60.0);
    assert_eq!(*story_events.borrow(), [true, false], "closing playground stage while held must emit false");

    rt.pointer_up(sx, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(*story_events.borrow(), [true, false], "lifting after stage swap must not duplicate false");

    // 2. Holding an app button after delivered `true`, then opening playground -> balanced `false` on app state.
    let (ax, ay) = rt.find("app-btn").unwrap();
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);

    rt.update(|_, tx| tx.open_playground());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false], "opening playground stage while held must emit false");

    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);

    // 3. Direct `clear_pointer_for_stage` (panic-recovery path) after delivered `true` emits balanced `false`.
    rt.update(|_, tx| tx.close_playground());
    rt.frame(1.0 / 60.0);
    rt.state.events.clear();

    let (ax, ay) = rt.find("app-btn").unwrap();
    rt.pointer_down(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);

    rt.core_mut().clear_pointer_for_stage();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false], "clear_pointer_for_stage after delivered true must emit false");

    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);

    // 4. Undelivered `true` cleared before drain emits neither orphan `true` nor orphan `false`.
    rt.state.events.clear();
    rt.pointer_down(ax, ay);
    rt.core_mut().clear_pointer_for_stage();
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty(), "undelivered true cleared before drain must not emit orphan events");

    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.events.is_empty());
}

#[test]
fn pressing_tracks_bounds_emits_drag_out_reenter_and_still_fires_on_press_past_slop() {
    #[derive(Default)]
    struct State {
        events: Vec<bool>,
        presses: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 200.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .pressing_tracks_bounds()
                .on_pressing_change(|s: &mut State, down, _| {
                    s.events.push(down);
                })
                .on_press(|s: &mut State| {
                    s.presses += 1;
                }),
        )
    }
    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);

    // Drag well past CLICK_SLOP outside the button bounds.
    rt.pointer_move(200.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);

    // Re-enter and release inside: active turns true, then false, and on_press still fires.
    rt.pointer_move(50.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false, true]);

    rt.pointer_up(50.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false, true, false]);
    assert_eq!(rt.state.presses, 1);

    // Releasing outside does not emit a duplicate false.
    rt.state.events.clear();
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(200.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(200.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.presses, 1);
}

#[test]
fn press_group_and_reduced_motion_snap_and_inset_scope_to_inner_face() {
    use crate::runtime::motion::props::{P_PRESS_SCALE, P_PRESS_SCALE_Y};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            row()
                .key("outer")
                .size(140.0, 40.0)
                .press_group()
                .on_press(|_: &mut ()| {})
                .child(
                    el().key("face")
                        .size(100.0, 40.0)
                        .group_press_inset(2.0, 1.0)
                        .press_scale_snap_reduced_motion(true),
                )
                .child(el().key("label").size(40.0, 20.0)),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    let id_of = |r: &Runtime<()>, k: &str| {
        r.tree.iter_nodes().find(|n| n.key.as_deref() == Some(k)).unwrap().id
    };
    let (outer, face, label) = (id_of(&rt, "outer"), id_of(&rt, "face"), id_of(&rt, "label"));

    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.frame(0.0);
    let sx = rt.core().scene.get(face, P_PRESS_SCALE).unwrap_or(1.0);
    let sy = rt.core().scene.get(face, P_PRESS_SCALE_Y).unwrap_or(1.0);
    assert!((sx - 0.96).abs() < 1e-4, "expected sx=0.96 for 2pt inset on 100pt width, got {sx}");
    assert!((sy - 0.95).abs() < 1e-4, "expected sy=0.95 for 1pt inset on 40pt height, got {sy}");
    assert_eq!(rt.core().scene.get(outer, P_PRESS_SCALE).unwrap_or(1.0), 1.0);
    assert_eq!(rt.core().scene.get(label, P_PRESS_SCALE).unwrap_or(1.0), 1.0);

    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.get(face, P_PRESS_SCALE).unwrap_or(1.0), 1.0);
    assert_eq!(rt.core().scene.get(face, P_PRESS_SCALE_Y).unwrap_or(1.0), 1.0);
}

#[test]
fn pressing_tracks_bounds_drains_same_frame_drag_out_reenter_release() {
    #[derive(Default)]
    struct State {
        events: Vec<bool>,
        presses: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 200.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .pressing_tracks_bounds()
                .on_pressing_change(|s: &mut State, down, _| s.events.push(down))
                .on_press(|s: &mut State| s.presses += 1),
        )
    }
    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);

    // Queue false -> true -> false before the next frame drains.
    rt.pointer_move(200.0, 20.0);
    rt.pointer_move(50.0, 20.0);
    rt.pointer_up(50.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false, true, false]);
    assert_eq!(rt.state.presses, 1);

    // Queue drag-out + release outside within one frame: must not emit duplicate false.
    rt.state.events.clear();
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(200.0, 20.0);
    rt.pointer_up(200.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.presses, 1);
}

#[test]
fn press_scale_inset_rejects_invalid_dims_and_clears_active_scale_track() {
    use crate::runtime::motion::props::{P_PRESS_SCALE, P_PRESS_SCALE_Y};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .press_scale_inset(2.0, 1.0)
                .press_scale_snap_reduced_motion(true)
                .on_press(|_: &mut ()| {}),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    let idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("btn")).unwrap();
    let id = rt.tree.node(idx).id;
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.frame(0.0);
    assert!(rt.core().scene.get(id, P_PRESS_SCALE).unwrap_or(1.0) < 1.0);
    assert!(rt.core().scene.get(id, P_PRESS_SCALE_Y).unwrap_or(1.0) < 1.0);

    for bad in [
        [0.0, 0.0, f32::INFINITY, 40.0],
        [0.0, 0.0, 100.0, f32::INFINITY],
        [0.0, 0.0, f32::NAN, 40.0],
        [0.0, 0.0, 0.0, 40.0],
        [20.0, 0.0, 10.0, 40.0],
    ] {
        assert_eq!(rt.core().tree.node(idx).press_scale_opt(bad), None, "bad={bad:?}");
    }
    let mut active = vec![id];
    { let c = rt.core_mut(); c.tree.root_origins[idx] = [0.0, 0.0]; let mut ov = std::mem::take(&mut c.tree.local_overrides); crate::runtime::types::set_local_override(&mut ov, c.tree.node_mut(idx), crate::runtime::MRect::new(0.0, 0.0, f32::INFINITY, 40.0)); c.tree.local_overrides = ov; }
    assert!(rt.core_mut().apply_node_press_tracks(idx, true, &mut active));
    assert_eq!(rt.core().scene.get(id, P_PRESS_SCALE).unwrap_or(1.0), 1.0);
    assert_eq!(rt.core().scene.get(id, P_PRESS_SCALE_Y).unwrap_or(1.0), 1.0);
}
