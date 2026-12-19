//! Regression tests for `Tx::forward_wheel_event_to` gesture continuity and
//! `Tx::forward_wheel_with` (`WheelForward` curve scoping and `keep_handler`).

use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::{Env, GesturePhase, ScrollSpec, Spring, WheelCurve, WheelEvent, WheelForward, col, el, row};

const DT: f64 = 1.0 / 60.0;

struct State {
    calls: usize,
    target: &'static str,
    take: bool,
}

fn node_id<S>(rt: &Runtime<S>, key: &str) -> crate::NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key}"))
        .id
}

#[test]
fn forward_wheel_event_to_preserves_subpixel_accumulation_and_axis_lock() {
    fn view(_: &State, _: &mut crate::Cx<State>) -> El {
        row()
            .size(350.0, 300.0)
            .child(
                el().key("proxy")
                    .size(50.0, 300.0)
                    .on_wheel(|s: &mut State, ev, tx| {
                        s.calls += 1;
                        if s.take {
                            return true;
                        }
                        tx.forward_wheel_event_to(s.target, ev);
                        false
                    }),
            )
            .child(
                col()
                    .key("page")
                    .size(300.0, 300.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        col().w_full().h(1000.0).child(
                            col()
                                .key("strip")
                                .w_full()
                                .h(100.0)
                                .scroll_x()
                                .child(el().w(900.0).h(100.0)),
                        ),
                    ),
            )
    }

    for horizontal in [false, true] {
        let mut rt = Runtime::new(
            State {
                calls: 0,
                target: "strip",
                take: false,
            },
            view,
            (350.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().set_trackpad_momentum(false);
        rt.frame(0.0);
        let strip = node_id(&rt, "strip");
        let page = node_id(&rt, "page");

        // First two subpixel diagonal deltas stay below the 1.0pt threshold without scrolling.
        let (dx, dy) = if horizontal {
            (-0.4, -0.1)
        } else {
            (-0.1, -0.4)
        };
        for phase in [GesturePhase::Began, GesturePhase::Moved] {
            rt.wheel_event(
                WheelEvent::new(dx, dy)
                    .at(25.0, 50.0)
                    .precise(true)
                    .phase(phase),
            );
            rt.frame(DT);
            assert_eq!(
                (
                    rt.scroll.scrolls[&strip].x.offset,
                    rt.scroll.scrolls[&page].offset
                ),
                (0.0, 0.0),
                "horizontal={horizontal}: subpixel delta must accumulate before scrolling"
            );
        }

        // Third delta crosses 1.0pt (1.2pt total), retaining all opening subpixel motion and
        // establishing the axis lock.
        rt.wheel_event(
            WheelEvent::new(dx, dy)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        let (sx, sy) = (
            rt.scroll.scrolls[&strip].x.offset,
            rt.scroll.scrolls[&page].offset,
        );
        let moved = if horizontal { sx } else { sy };
        assert!(
            (moved - 1.2).abs() < 0.01,
            "horizontal={horizontal}: expected 1.2pt accumulated scroll, got {moved}"
        );
        assert_eq!(if horizontal { sy } else { sx }, 0.0);

        // A later strongly-skewed diagonal delta must keep the established axis lock.
        let (skew_x, skew_y) = if horizontal {
            (-2.0, -25.0)
        } else {
            (-25.0, -2.0)
        };
        rt.wheel_event(
            WheelEvent::new(skew_x, skew_y)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        let (sx2, sy2) = (
            rt.scroll.scrolls[&strip].x.offset,
            rt.scroll.scrolls[&page].offset,
        );
        let moved2 = if horizontal { sx2 } else { sy2 };
        assert!(
            (moved2 - 3.2).abs() < 0.01,
            "horizontal={horizontal}: expected axis-locked 3.2pt scroll, got {moved2}"
        );
        assert_eq!(
            if horizontal { sy2 } else { sx2 },
            0.0,
            "horizontal={horizontal}: cross-axis must stay locked"
        );
        assert_eq!(
            rt.state.calls, 4,
            "every delta must still pass through on_wheel"
        );

        // Ending the gesture and waiting past MOMENTUM_GAP (50ms) lets the next touch repick.
        rt.wheel_event(
            WheelEvent::new(0.0, 0.0)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Ended),
        );
        rt.frame(0.2);
        let (next_x, next_y) = if horizontal {
            (-0.1, -5.0)
        } else {
            (-5.0, -0.1)
        };
        rt.wheel_event(
            WheelEvent::new(next_x, next_y)
                .at(25.0, 50.0)
                .precise(true)
                .phase(GesturePhase::Began),
        );
        rt.frame(DT);
        let (sx3, sy3) = (
            rt.scroll.scrolls[&strip].x.offset,
            rt.scroll.scrolls[&page].offset,
        );
        let other = if horizontal { sy3 } else { sx3 };
        assert!(
            (other - 5.0).abs() < 0.01,
            "horizontal={horizontal}: new gesture must repick axis afresh, got {other}"
        );
    }
}

fn active_curve_y<S>(rt: &Runtime<S>, key: &str) -> Option<WheelCurve> {
    let id = node_id(rt, key);
    rt.scroll.scrolls[&id].mode.wheel().map(|e| e.kind.curve())
}

fn active_curve_x<S>(rt: &Runtime<S>, key: &str) -> Option<WheelCurve> {
    let id = node_id(rt, key);
    match rt.scroll.scrolls[&id].x.motion {
        crate::runtime::types::XMotion::Wheel(e) => Some(e.kind.curve()),
        _ => None,
    }
}

fn settle<S>(rt: &mut Runtime<S>, max: usize) {
    for _ in 0..max {
        if !rt.frame(DT) {
            break;
        }
    }
}

#[test]
fn forward_wheel_with_default_matches_forward_wheel_to() {
    struct Parity {
        use_with: bool,
        calls: usize,
        builds: Rc<Cell<usize>>,
    }
    fn view(s: &Parity, _: &mut crate::Cx<Parity>) -> El {
        s.builds.set(s.builds.get() + 1);
        row()
            .size(300.0, 200.0)
            .child(el().key("proxy").size(60.0, 200.0).on_wheel(|st: &mut Parity, _, tx| {
                st.calls += 1;
                if st.use_with {
                    tx.forward_wheel_with("article", WheelForward::default());
                } else {
                    tx.forward_wheel_to("article");
                }
                false
            }))
            .child(
                col()
                    .key("article")
                    .size(240.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(2000.0)),
            )
    }
    let make = |use_with: bool| {
        let mut rt = Runtime::new(
            Parity { use_with, calls: 0, builds: Rc::new(Cell::new(0)) },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt
    };
    let mut legacy = make(false);
    let mut modern = make(true);
    let (lb0, mb0) = (legacy.state.builds.get(), modern.state.builds.get());
    let (lid, mid) = (node_id(&legacy, "article"), node_id(&modern, "article"));

    for _ in 0..2 {
        let ev = WheelEvent::new(0.0, -120.0).at(30.0, 100.0).notch(true);
        legacy.wheel_event(ev);
        modern.wheel_event(ev);
        assert!(legacy.frame(DT));
        assert!(modern.frame(DT));
        assert_eq!(modern.scroll.scrolls[&mid].offset, legacy.scroll.scrolls[&lid].offset);
        assert_eq!(modern.state.calls, 1, "default WheelForward is one-shot");
        assert_eq!(legacy.state.calls, 1);
    }
    assert_eq!((modern.state.builds.get(), legacy.state.builds.get()), (mb0, lb0));
    assert_eq!(modern.wheel_curve(), WheelCurve::Chromium);

    settle(&mut legacy, 120);
    settle(&mut modern, 120);
    assert_eq!(modern.scroll.scrolls[&mid].offset, legacy.scroll.scrolls[&lid].offset);
    assert!((modern.scroll.scrolls[&mid].offset - 240.0).abs() < 1e-2);
}

#[test]
fn forward_wheel_with_keep_handler_updates_curve_mid_gesture_without_leaking() {
    #[derive(Clone, Copy)]
    enum Mode {
        Forward(Option<WheelCurve>),
        Decline,
        Release,
    }
    struct Reader {
        mode: Mode,
        live_only: bool,
        calls: usize,
        builds: Rc<Cell<usize>>,
    }
    fn view(s: &Reader, _: &mut crate::Cx<Reader>) -> El {
        s.builds.set(s.builds.get() + 1);
        row()
            .size(600.0, 200.0)
            .child(
                col()
                    .key("article")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .on_wheel(|st: &mut Reader, _, tx| {
                        st.calls += 1;
                        match st.mode {
                            Mode::Forward(curve) => {
                                let mut opts = WheelForward::new().keep_handler(true);
                                if let Some(c) = curve {
                                    opts = opts.curve(c);
                                }
                                // Self-forwarding must not re-invoke on_wheel for the same event.
                                tx.forward_wheel_with("article", opts);
                                if st.live_only {
                                    tx.live_only();
                                    return true;
                                }
                                false
                            }
                            Mode::Decline => false,
                            Mode::Release => {
                                tx.release_wheel_owner();
                                false
                            }
                        }
                    })
                    .child(el().w_full().h(4000.0)),
            )
            .child(
                col()
                    .key("other")
                    .size(300.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(4000.0)),
            )
    }

    let slow = WheelCurve::Spring(Spring::new(0.60, 0.0));
    let fast = WheelCurve::Spring(Spring::new(0.10, 0.0));
    let make = || {
        let mut rt = Runtime::new(
            Reader { mode: Mode::Forward(Some(slow)), live_only: false, calls: 0, builds: Rc::new(Cell::new(0)) },
            view,
            (600.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt
    };
    let mut rt = make();
    let mut ctrl = make();
    let builds0 = rt.state.builds.get();
    let (aid, caid) = (node_id(&rt, "article"), node_id(&ctrl, "article"));

    // Notch 1: both start on slow spring, handler runs once with no view rebuild.
    let notch = WheelEvent::new(0.0, -120.0).at(100.0, 100.0).notch(true);
    rt.wheel_event(notch);
    ctrl.wheel_event(notch);
    assert!(rt.frame(DT));
    assert!(ctrl.frame(DT));
    assert_eq!(rt.state.calls, 1, "self-forwarding must not recurse");
    assert_eq!(rt.state.builds.get(), builds0);
    assert_eq!(active_curve_y(&rt, "article"), Some(slow));
    assert_eq!(rt.wheel_curve(), WheelCurve::Chromium);

    // Notch 2 (within WHEEL_IDLE): handler runs again and stiffens the curve mid-gesture.
    rt.state.mode = Mode::Forward(Some(fast));
    rt.state.live_only = true;
    rt.wheel_event(notch);
    ctrl.wheel_event(notch);
    assert!(rt.frame(DT));
    assert!(ctrl.frame(DT));
    assert_eq!(rt.state.calls, 2, "keep_handler(true) must invoke on_wheel on next notch");
    assert_eq!(rt.state.builds.get(), builds0, "live_only must skip view rebuild");
    assert_eq!(active_curve_y(&rt, "article"), Some(fast));
    assert_eq!(active_curve_y(&ctrl, "article"), Some(slow));
    assert!(
        rt.scroll.scrolls[&aid].offset > ctrl.scroll.scrolls[&caid].offset,
        "stiffer mid-gesture curve must advance faster: {} vs {}",
        rt.scroll.scrolls[&aid].offset,
        ctrl.scroll.scrolls[&caid].offset,
    );
    assert_eq!(rt.wheel_curve(), WheelCurve::Chromium);

    // Notch 3 (within WHEEL_IDLE): omitting curve reverts to runtime-wide Chromium.
    rt.state.mode = Mode::Forward(None);
    rt.state.live_only = false;
    rt.wheel_event(notch);
    assert!(rt.frame(DT));
    assert_eq!(rt.state.calls, 3);
    assert_eq!(active_curve_y(&rt, "article"), Some(WheelCurve::Chromium));

    // Unrelated viewport keeps the default runtime-wide curve.
    rt.frame(0.15);
    rt.wheel_event(WheelEvent::new(0.0, -120.0).at(450.0, 100.0).notch(true));
    assert!(rt.frame(DT));
    assert_eq!(rt.state.calls, 3);
    assert_eq!(active_curve_y(&rt, "other"), Some(WheelCurve::Chromium));
    assert_eq!(rt.wheel_curve(), WheelCurve::Chromium);

    // Declining or releasing after keep_handler(true) does not leak the scoped curve.
    for next_mode in [Mode::Decline, Mode::Release] {
        settle(&mut rt, 180);
        rt.frame(0.15);
        rt.state.mode = Mode::Forward(Some(slow));
        let calls_before = rt.state.calls;
        rt.wheel_event(notch);
        assert!(rt.frame(DT));
        assert_eq!(active_curve_y(&rt, "article"), Some(slow));
        rt.state.mode = next_mode;
        rt.wheel_event(notch);
        assert!(rt.frame(DT));
        assert_eq!(rt.state.calls, calls_before + 2);
        assert_eq!(active_curve_y(&rt, "article"), Some(WheelCurve::Chromium));
    }
}

#[test]
fn forward_wheel_with_one_shot_curve_chaining_horizontal_and_reduced_motion() {
    struct ScopeState {
        inner_h: f32,
        target: &'static str,
        curve: Option<WheelCurve>,
        scale_dy: Option<f32>,
        calls: usize,
    }
    fn view(s: &ScopeState, _: &mut crate::Cx<ScopeState>) -> El {
        col()
            .key("outer")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().w_full().h(2000.0).child(
                    row()
                        .size(300.0, 200.0)
                        .child(el().key("proxy").size(60.0, 200.0).on_wheel(|st: &mut ScopeState, mut ev, tx| {
                            st.calls += 1;
                            let mut opts = WheelForward::new();
                            if let Some(c) = st.curve {
                                opts = opts.curve(c);
                            }
                            if let Some(dy) = st.scale_dy {
                                ev.dy = dy;
                                opts = opts.event(ev);
                            }
                            tx.forward_wheel_with(st.target, opts);
                            false
                        }))
                        .child(
                            col()
                                .key("inner")
                                .size(240.0, 200.0)
                                .scroll(ScrollSpec { stick_bottom: false })
                                .child(
                                    col().w_full().h(s.inner_h).child(
                                        col()
                                            .key("strip")
                                            .w_full()
                                            .h(100.0)
                                            .scroll_x()
                                            .child(el().w(1200.0).h(100.0)),
                                    ),
                                ),
                        ),
                ),
            )
    }

    let fast = WheelCurve::Spring(Spring::new(0.10, 0.0));
    let make = |inner_h: f32, target: &'static str| {
        let mut rt = Runtime::new(
            ScopeState { inner_h, target, curve: Some(fast), scale_dy: None, calls: 0 },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt
    };

    // 1. One-shot curve persists across the forwarded gesture without re-calling on_wheel,
    //    then reverts on the next unforwarded gesture.
    let mut rt = make(1500.0, "inner");
    let notch = WheelEvent::new(0.0, -120.0).at(30.0, 100.0).notch(true);
    rt.wheel_event(notch);
    assert!(rt.frame(DT));
    assert_eq!(rt.state.calls, 1);
    assert_eq!(active_curve_y(&rt, "inner"), Some(fast));
    rt.wheel_event(notch);
    assert!(rt.frame(DT));
    assert_eq!(rt.state.calls, 1, "one-shot curve must keep bypassing on_wheel");
    assert_eq!(active_curve_y(&rt, "inner"), Some(fast));
    assert_eq!(rt.wheel_curve(), WheelCurve::Chromium);
    settle(&mut rt, 120);
    rt.frame(0.15);
    rt.wheel_event(WheelEvent::new(0.0, -120.0).at(150.0, 100.0).notch(true));
    assert!(rt.frame(DT));
    assert_eq!(active_curve_y(&rt, "inner"), Some(WheelCurve::Chromium));

    // 2. Scroll chaining: when inner fits (no room), outer inherits the scoped curve for that
    //    forwarded notch only, and stays on Chromium for subsequent direct wheels.
    let mut chain = make(100.0, "inner");
    let inner_id = node_id(&chain, "inner");
    let outer_id = node_id(&chain, "outer");
    chain.wheel_event(notch);
    assert!(chain.frame(DT));
    assert_eq!(chain.scroll.scrolls[&inner_id].offset, 0.0);
    assert!(chain.scroll.scrolls[&outer_id].offset > 0.0);
    assert_eq!(active_curve_y(&chain, "outer"), Some(fast));
    assert_eq!(chain.wheel_curve(), WheelCurve::Chromium);
    settle(&mut chain, 120);
    chain.frame(0.15);
    chain.wheel_event(WheelEvent::new(0.0, -120.0).at(150.0, 100.0).notch(true));
    assert!(chain.frame(DT));
    assert_eq!(active_curve_y(&chain, "outer"), Some(WheelCurve::Chromium));

    // 3. Horizontal notch forwarding applies the scoped curve without mutating runtime curve.
    let mut horiz = make(100.0, "strip");
    horiz.wheel_event(WheelEvent::new(-120.0, 0.0).at(30.0, 50.0).notch(true));
    assert!(horiz.frame(DT));
    assert_eq!(active_curve_x(&horiz, "strip"), Some(fast));
    assert_eq!(horiz.wheel_curve(), WheelCurve::Chromium);
    settle(&mut horiz, 120);
    horiz.frame(0.15);
    horiz.wheel_event(WheelEvent::new(-120.0, 0.0).at(150.0, 50.0).notch(true));
    assert!(horiz.frame(DT));
    assert_eq!(active_curve_x(&horiz, "strip"), Some(WheelCurve::Chromium));

    // 4. One-shot .event(...) without .keep_handler(true) transforms only the forwarded delta.
    let mut one_ev = make(1500.0, "inner");
    one_ev.state.curve = None;
    one_ev.state.scale_dy = Some(-80.0);
    let one_id = node_id(&one_ev, "inner");
    let step = WheelEvent::new(0.0, -20.0).at(30.0, 100.0).precise(true);
    one_ev.wheel_event(step);
    one_ev.frame(DT);
    assert_eq!(one_ev.state.calls, 1);
    assert!((one_ev.scroll.scrolls[&one_id].offset - 80.0).abs() < 1e-2);
    one_ev.wheel_event(step);
    one_ev.frame(DT);
    assert_eq!(one_ev.state.calls, 1);
    assert!((one_ev.scroll.scrolls[&one_id].offset - 100.0).abs() < 1e-2);

    // 5. Reduced motion still jumps immediately even when a scoped curve is supplied.
    let mut rm = make(1500.0, "inner");
    rm.set_system_reduced_motion(true);
    rm.frame(0.0);
    let rm_id = node_id(&rm, "inner");
    rm.wheel_event(notch);
    assert!(!rm.frame(DT));
    assert_eq!(rm.scroll.scrolls[&rm_id].offset, 120.0);
    assert_eq!(active_curve_y(&rm, "inner"), None);
}

fn scroll_target<S>(rt: &Runtime<S>, id: crate::NodeId, horizontal: bool) -> f64 {
    let st = &rt.scroll.scrolls[&id];
    if horizontal {
        match st.x.motion {
            crate::runtime::types::XMotion::Wheel(e) => e.target(),
            _ => st.x.offset,
        }
    } else {
        st.mode.wheel().map_or(st.offset, |e| e.target())
    }
}

fn scroll_offset<S>(rt: &Runtime<S>, id: crate::NodeId, horizontal: bool) -> f64 {
    let st = &rt.scroll.scrolls[&id];
    if horizontal { st.x.offset } else { st.offset }
}

#[test]
fn forward_wheel_with_keep_handler_unmount_clears_scroll_latch() {
    struct Unmount {
        horizontal: bool,
        show_proxy: bool,
        curve: WheelCurve,
        calls: usize,
    }
    fn view(s: &Unmount, _: &mut crate::Cx<Unmount>) -> El {
        let pane = |key: &'static str| {
            let p = col().key(key).size(200.0, 200.0);
            if s.horizontal {
                p.scroll_x().child(el().size(2000.0, 200.0))
            } else {
                p.scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(el().w_full().h(2000.0))
            }
        };
        let mut root = el().key("root").size(400.0, 200.0).child(
            row()
                .key("panes")
                .w_full()
                .h_full()
                .child(pane("b"))
                .child(pane("a")),
        );
        if s.show_proxy {
            root = root.child(
                el().key("proxy")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .raise()
                    .on_wheel(|st: &mut Unmount, _, tx| {
                        st.calls += 1;
                        tx.forward_wheel_with(
                            "a",
                            WheelForward::new().curve(st.curve).keep_handler(true),
                        );
                        false
                    }),
            );
        }
        root
    }

    let fast = WheelCurve::Spring(Spring::new(0.10, 0.0));
    let make = |horizontal: bool, trackpad: bool| {
        let mut rt = Runtime::new(
            Unmount {
                horizontal,
                show_proxy: true,
                curve: fast,
                calls: 0,
            },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_trackpad_momentum(trackpad);
        rt.frame(0.0);
        rt
    };

    // 1. Notched wheel (vertical and horizontal): unmounting a retained forwarding proxy
    //    clears the latched run/owner and scoped curve so the next notch over `b` scrolls `b`.
    for horizontal in [false, true] {
        let mut rt = make(horizontal, false);
        let (a, b) = (node_id(&rt, "a"), node_id(&rt, "b"));
        let (dx, dy) = if horizontal {
            (-120.0, 0.0)
        } else {
            (0.0, -120.0)
        };
        let ev = WheelEvent::new(dx, dy).at(100.0, 100.0).notch(true);
        rt.wheel_event(ev);
        assert!(rt.frame(DT));
        assert_eq!(rt.state.calls, 1);
        assert!((scroll_target(&rt, a, horizontal) - 120.0).abs() < 1e-2);
        assert_eq!(scroll_offset(&rt, b, horizontal), 0.0);
        let curve_a = if horizontal {
            active_curve_x(&rt, "a")
        } else {
            active_curve_y(&rt, "a")
        };
        assert_eq!(curve_a, Some(fast));

        rt.update(|s, _| s.show_proxy = false);
        rt.frame(DT);
        rt.wheel_event(ev);
        assert!(rt.frame(DT));
        assert_eq!(
            rt.state.calls, 1,
            "horizontal={horizontal}: unmounted proxy must not run"
        );
        assert!(
            (scroll_target(&rt, a, horizontal) - 120.0).abs() < 1e-2,
            "horizontal={horizontal}: gone proxy must not stay latched to sibling a",
        );
        assert!(
            (scroll_target(&rt, b, horizontal) - 120.0).abs() < 1e-2,
            "horizontal={horizontal}: next notch over b must scroll b",
        );
        assert!(scroll_offset(&rt, b, horizontal) > 0.0);
        let curve_b = if horizontal {
            active_curve_x(&rt, "b")
        } else {
            active_curve_y(&rt, "b")
        };
        assert_eq!(curve_b, Some(WheelCurve::Chromium));
    }

    // 2. Phased trackpad pan (synthesized momentum enabled): unmounting the retained proxy
    //    also releases the active pan latch on `a` so the next `Moved` delta scrolls `b`.
    for horizontal in [false, true] {
        let mut rt = make(horizontal, true);
        let (a, b) = (node_id(&rt, "a"), node_id(&rt, "b"));
        let (dx, dy) = if horizontal {
            (-40.0, 0.0)
        } else {
            (0.0, -40.0)
        };
        rt.wheel_event(
            WheelEvent::new(dx, dy)
                .at(100.0, 100.0)
                .precise(true)
                .phase(GesturePhase::Began),
        );
        rt.frame(DT);
        assert_eq!(rt.state.calls, 1);
        assert!((scroll_offset(&rt, a, horizontal) - 40.0).abs() < 1e-2);
        assert_eq!(scroll_offset(&rt, b, horizontal), 0.0);

        rt.update(|s, _| s.show_proxy = false);
        rt.frame(DT);
        rt.wheel_event(
            WheelEvent::new(dx, dy)
                .at(100.0, 100.0)
                .precise(true)
                .phase(GesturePhase::Moved),
        );
        rt.frame(DT);
        assert_eq!(rt.state.calls, 1);
        assert!(
            (scroll_offset(&rt, a, horizontal) - 40.0).abs() < 1e-2,
            "horizontal={horizontal}: trackpad pan latch must clear when proxy unmounts",
        );
        assert!(
            (scroll_offset(&rt, b, horizontal) - 40.0).abs() < 1e-2,
            "horizontal={horizontal}: next trackpad delta must scroll b",
        );
    }
}

#[test]
fn forward_wheel_with_cancellation_and_three_queued_gestures() {
    struct Plan {
        entries: Vec<(&'static str, Option<WheelCurve>, bool)>,
        idx: usize,
    }
    fn view(_: &Plan, _: &mut crate::Cx<Plan>) -> El {
        let pane = |key: &'static str| {
            col()
                .key(key)
                .size(180.0, 200.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(el().w_full().h(4000.0))
        };
        row()
            .key("root")
            .size(600.0, 200.0)
            .child(
                el().key("proxy")
                    .size(60.0, 200.0)
                    .on_wheel(|st: &mut Plan, _, tx| {
                        if let Some(&(target, curve, keep)) = st.entries.get(st.idx) {
                            st.idx += 1;
                            let mut opts = WheelForward::new().keep_handler(keep);
                            if let Some(c) = curve {
                                opts = opts.curve(c);
                            }
                            tx.forward_wheel_with(target, opts);
                        }
                        false
                    }),
            )
            .child(pane("p1"))
            .child(pane("p2"))
            .child(pane("p3"))
    }

    let slow = WheelCurve::Spring(Spring::new(0.60, 0.0));
    let fast = WheelCurve::Spring(Spring::new(0.10, 0.0));
    let make = |entries: Vec<(&'static str, Option<WheelCurve>, bool)>| {
        let mut rt = Runtime::new(
            Plan { entries, idx: 0 },
            view,
            (600.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_trackpad_momentum(false);
        rt.frame(0.0);
        rt.frame(DT);
        rt
    };

    // 1. Cancellation clears forwarding ownership, latch, and scoped curve even when the next
    //    `Began` arrives within `MOMENTUM_GAP` (50 ms).
    for keep in [false, true] {
        let mut rt = make(vec![("p1", Some(fast), keep); 2]);
        let (p1, p2) = (node_id(&rt, "p1"), node_id(&rt, "p2"));
        rt.wheel_event(
            WheelEvent::new(0.0, -120.0)
                .at(30.0, 100.0)
                .notch(true)
                .phase(GesturePhase::Began),
        );
        assert!(rt.frame(DT));
        assert_eq!(active_curve_y(&rt, "p1"), Some(fast));
        assert!((scroll_target(&rt, p1, false) - 120.0).abs() < 1e-2);

        rt.wheel_event(
            WheelEvent::new(0.0, 0.0)
                .at(30.0, 100.0)
                .phase(GesturePhase::Ended)
                .cancelled(true),
        );
        rt.frame(0.02);
        rt.wheel_event(
            WheelEvent::new(0.0, -120.0)
                .at(330.0, 100.0)
                .notch(true)
                .phase(GesturePhase::Began),
        );
        assert!(rt.frame(DT));
        assert!(
            (scroll_target(&rt, p1, false) - 120.0).abs() < 1e-2,
            "keep={keep}: cancelled forward must not continue on p1",
        );
        assert!(
            (scroll_target(&rt, p2, false) - 120.0).abs() < 1e-2,
            "keep={keep}: fresh gesture after cancel must scroll p2",
        );
        assert_eq!(active_curve_y(&rt, "p2"), Some(WheelCurve::Chromium));
        assert_eq!(rt.wheel_curve(), WheelCurve::Chromium);
    }

    // 2. Three distinct gestures queued before a single frame each keep their own scoped curve
    //    and target without leaking across gestures or overflowing `forward_curves`.
    let mut rt = make(vec![
        ("p1", Some(slow), false),
        ("p2", Some(fast), false),
        ("p3", None, false),
    ]);
    let (p1, p2, p3) = (node_id(&rt, "p1"), node_id(&rt, "p2"), node_id(&rt, "p3"));
    let notch = WheelEvent::new(0.0, -120.0).at(30.0, 100.0).notch(true);
    rt.wheel_event(notch);
    rt.wheel_event(notch);
    rt.wheel_began();
    rt.wheel_event(notch);
    rt.wheel_began();
    rt.wheel_event(notch);
    assert!(rt.frame(DT));
    assert_eq!(rt.state.idx, 3);
    assert!((scroll_target(&rt, p1, false) - 240.0).abs() < 1e-2);
    assert!((scroll_target(&rt, p2, false) - 120.0).abs() < 1e-2);
    assert!((scroll_target(&rt, p3, false) - 120.0).abs() < 1e-2);
    assert_eq!(active_curve_y(&rt, "p1"), Some(slow));
    assert_eq!(active_curve_y(&rt, "p2"), Some(fast));
    assert_eq!(active_curve_y(&rt, "p3"), Some(WheelCurve::Chromium));
    assert_eq!(rt.wheel_curve(), WheelCurve::Chromium);
}
