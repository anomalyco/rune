use rune_motion::NodeId;

use super::{TOUCH_PRESS_DELAY, compensated_press_delay_due};
use super::super::hold::{LONG_PRESS, TouchHoldPolicy};
use crate::color::Color;
use crate::runtime::PrimaryPointer;
use crate::runtime::motion::props::{P_PRESS, P_PRESS_OX, P_PRESS_OY, P_PRESS_SCALE};
use crate::{Cx, Drag, El, Env, Phase, Runtime, ScrollSpec, TouchPhase, col, el, row};

const DT: f64 = 1.0 / 60.0;

#[derive(Default)]
struct DelayState {
    taps: Vec<usize>,
    drags: Vec<(Phase, f32)>,
}

fn list_view(_: &DelayState, _: &mut Cx<DelayState>) -> El {
    let list = col()
        .key("list")
        .w_full()
        .h(320.0)
        .scroll(ScrollSpec::default())
        .children((0..20).map(|i| {
            let mut item = el()
                .key(format!("row{i}"))
                .w_full()
                .h(40.0)
                .press(Color::WHITE.alpha(0.3))
                .press_scale(0.9)
                .press_offset(2.0, 3.0)
                .on_press(move |s: &mut DelayState| s.taps.push(i));
            if i == 0 {
                item = item.on_drag(|s: &mut DelayState, d: &mut Drag, _| {
                    s.drags.push((d.phase, d.dx));
                });
            }
            item
        }));
    let short_list = col()
        .key("short_list")
        .w_full()
        .h(80.0)
        .scroll(ScrollSpec::default())
        .child(
            el().key("short_row")
                .w_full()
                .h(40.0)
                .press(Color::WHITE.alpha(0.3))
                .press_scale(0.9)
                .on_press(|s: &mut DelayState| s.taps.push(100)),
        );
    let outside = el()
        .key("outside")
        .w_full()
        .h(40.0)
        .press(Color::WHITE.alpha(0.3))
        .press_scale(0.9)
        .press_offset(2.0, 3.0)
        .on_press(|s: &mut DelayState| s.taps.push(99));
    col()
        .size(200.0, 440.0)
        .child(list)
        .child(short_list)
        .child(outside)
}

fn rig() -> Runtime<DelayState> {
    let mut rt = Runtime::new(DelayState::default(), list_view, (200.0, 440.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    rt
}

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
        .id
}

fn drawn_width<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing drawn element {key}"))
        .rect[2]
}

fn press_tracks<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32, f32, f32) {
    let id = node_id(rt, key);
    (
        rt.scene.get(id, P_PRESS).unwrap_or(0.0),
        rt.scene.get(id, P_PRESS_SCALE).unwrap_or(1.0),
        rt.scene.get(id, P_PRESS_OX).unwrap_or(0.0),
        rt.scene.get(id, P_PRESS_OY).unwrap_or(0.0),
    )
}

fn scroll_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    rt.scroll.scrolls[&node_id(rt, key)].offset
}

fn scroll_x<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    rt.scroll.scrolls[&node_id(rt, key)].x.offset
}

#[test]
fn touch_swipe_inside_scrollable_list_never_flashes_or_shrinks_row() {
    let mut rt = rig();
    let (x, y) = (100.0, 180.0); // row4 (y = 160..200)
    let mut t = 1.0;
    let mut fy = y;
    rt.touch(1, TouchPhase::Started, x, fy, t);
    assert!(
        rt.wake_deadline().is_some(),
        "pending touch on visual row in scrollable list arms press-delay wake"
    );

    for k in 0..12 {
        rt.frame(DT);
        let (tint, scale, ox, oy) = press_tracks(&rt, "row4");
        assert_eq!(tint, 0.0, "frame {k}: swipe must never tint pressed");
        assert_eq!(scale, 1.0, "frame {k}: swipe must never shrink press_scale");
        assert_eq!((ox, oy), (0.0, 0.0), "frame {k}: swipe must never shift press_offset");
        assert_eq!(drawn_width(&rt, "row4"), 200.0, "frame {k}: row4 drawn width must stay at rest");

        t += DT;
        fy -= if k < 2 { 2.0 } else { 15.0 };
        rt.touch(1, TouchPhase::Moved, x, fy, t);
        if k == 3 {
            assert_eq!(
                rt.wake_deadline(),
                None,
                "crossing TOUCH_SLOP into pan must clear press-delay and hold wakes"
            );
        }
    }

    rt.touch(1, TouchPhase::Ended, x, fy, t);
    rt.frame(DT);
    let (tint, scale, ox, oy) = press_tracks(&rt, "row4");
    assert_eq!((tint, scale, ox, oy), (0.0, 1.0, 0.0, 0.0));
    assert!(rt.state.taps.is_empty(), "swipe must never fire on_press");
    assert!(scroll_y(&rt, "list") > 50.0, "swipe must scroll the list");
    assert_eq!(rt.wake_deadline(), None, "lifting after swipe leaves no stale wake");
}

#[test]
fn touch_hold_past_delay_promotes_to_pressed_releases_cleanly_and_snaps_if_scrolled() {
    // 1. Hold still past TOUCH_PRESS_DELAY -> enters pressed, lifts -> fires on_press & releases.
    let mut rt = rig();
    let (x, y) = (100.0, 180.0); // row4
    rt.touch(1, TouchPhase::Started, x, y, 1.0);

    let mut first_pressed = None;
    for k in 0..18 {
        rt.frame(DT);
        let (tint, scale, ox, oy) = press_tracks(&rt, "row4");
        let w = drawn_width(&rt, "row4");
        if (k as f64 + 1.0) * DT < TOUCH_PRESS_DELAY - 1e-6 {
            assert_eq!(tint, 0.0, "frame {k}: must stay unpressed before TOUCH_PRESS_DELAY");
            assert_eq!(scale, 1.0, "frame {k}: scale must stay 1.0 before TOUCH_PRESS_DELAY");
            assert_eq!(w, 200.0, "frame {k}: width must stay 200 before TOUCH_PRESS_DELAY");
        } else if first_pressed.is_none() && (tint > 0.0 || scale < 1.0) {
            first_pressed = Some(k);
            assert!(tint > 0.0, "frame {k}: press tint must engage after delay");
            assert!(scale < 1.0, "frame {k}: press_scale must engage after delay");
            assert!(w < 200.0, "frame {k}: drawn width must shrink after delay");
            assert!(ox > 0.0 && oy > 0.0, "frame {k}: press_offset must engage after delay");
        }
    }
    assert!(
        first_pressed.is_some(),
        "held finger past TOUCH_PRESS_DELAY must promote to visual pressed state"
    );
    let (settled_tint, settled_scale, _, _) = press_tracks(&rt, "row4");
    assert!(settled_tint > 0.95, "held press tint should settle near 1.0, got {settled_tint}");
    assert!(
        (settled_scale - 0.9).abs() < 0.01,
        "held press_scale should settle near 0.9, got {settled_scale}"
    );

    rt.touch(1, TouchPhase::Ended, x, y, 1.3);
    rt.frame(DT);
    assert_eq!(rt.state.taps, [4], "lifting a held tap fires on_press");
    for _ in 0..45 {
        rt.frame(DT);
    }
    let (rest_tint, rest_scale, rest_ox, rest_oy) = press_tracks(&rt, "row4");
    assert!(rest_tint < 1e-3, "press tint must release to rest, got {rest_tint}");
    assert!((rest_scale - 1.0).abs() < 1e-3, "press_scale must release to rest, got {rest_scale}");
    assert!(rest_ox.abs() < 1e-3 && rest_oy.abs() < 1e-3, "press_offset must release to rest");

    // 2. Hold past delay (row pressed), then swipe past slop -> snaps back immediately without firing.
    rt.state.taps.clear();
    rt.touch(2, TouchPhase::Started, x, y, 2.0);
    for _ in 0..14 {
        rt.frame(DT);
    }
    assert!(press_tracks(&rt, "row4").0 > 0.9, "row4 is visually pressed after hold");
    rt.touch(2, TouchPhase::Moved, x, y - 30.0, 2.25);
    rt.frame(DT);
    let (after_tint, after_scale, after_ox, after_oy) = press_tracks(&rt, "row4");
    assert_eq!(
        (after_tint, after_scale, after_ox, after_oy),
        (0.0, 1.0, 0.0, 0.0),
        "pan taking an already-pressed row snaps press tracks back to rest"
    );
    rt.touch(2, TouchPhase::Ended, x, y - 30.0, 2.28);
    rt.frame(DT);
    assert!(rt.state.taps.is_empty(), "swiping after hold must not fire on_press");
}

#[test]
fn quick_touch_tap_inside_scroll_fires_press_flashes_and_returns_to_rest() {
    let mut rt = rig();
    let (x, y) = (100.0, 180.0); // row4
    rt.touch(1, TouchPhase::Started, x, y, 1.0);

    // Hold for 2 frames (~33 ms < TOUCH_PRESS_DELAY): still unpressed.
    for k in 0..2 {
        rt.frame(DT);
        let (tint, scale, _, _) = press_tracks(&rt, "row4");
        assert_eq!((tint, scale), (0.0, 1.0), "frame {k}: quick tap stays unpressed before lift");
    }

    // Lift before delay expires: fires on_press immediately AND flashes pressed on the tap frame.
    rt.touch(1, TouchPhase::Ended, x, y, 1.04);
    assert_eq!(rt.wake_deadline(), None, "lift clears press-delay wake immediately");
    rt.frame(DT);
    assert_eq!(rt.state.taps, [4], "quick tap must fire on_press on the exact release frame");
    let (flash_tint, flash_scale, flash_ox, flash_oy) = press_tracks(&rt, "row4");
    assert!(flash_tint > 0.0, "quick tap should flash press tint on lift, got {flash_tint}");
    assert!(flash_scale < 1.0, "quick tap should flash press_scale on lift, got {flash_scale}");
    assert!(drawn_width(&rt, "row4") < 200.0, "quick tap drawn width should briefly shrink");
    assert!(flash_ox > 0.0 && flash_oy > 0.0, "quick tap should flash press_offset on lift");

    // Subsequent frames spring smoothly back to rest without sticking.
    for _ in 0..45 {
        rt.frame(DT);
    }
    let (rest_tint, rest_scale, rest_ox, rest_oy) = press_tracks(&rt, "row4");
    assert!(rest_tint < 1e-3, "quick tap press tint must settle to 0, got {rest_tint}");
    assert!((rest_scale - 1.0).abs() < 1e-3, "quick tap press_scale must settle to 1, got {rest_scale}");
    assert!(rest_ox.abs() < 1e-3 && rest_oy.abs() < 1e-3, "quick tap press_offset must settle to 0");
    assert_eq!(rt.wake_deadline(), None);

    // Lifting off the edge of a fresh row (still within TOUCH_SLOP) neither fires on_press nor flashes.
    rt.state.taps.clear();
    rt.touch(2, TouchPhase::Started, 100.0, 202.0, 2.0); // 2 pt below row5 top edge (y = 200)
    rt.frame(DT);
    rt.touch(2, TouchPhase::Ended, 100.0, 196.0, 2.03); // 6 pt up -> outside row5, within 8 pt slop
    rt.frame(DT);
    assert!(rt.state.taps.is_empty(), "lift outside row must not fire on_press");
    assert_eq!(
        press_tracks(&rt, "row5"),
        (0.0, 1.0, 0.0, 0.0),
        "lift outside row must not flash pressed"
    );
}

#[test]
fn touch_outside_scroll_non_scrolling_list_mouse_pen_and_drag_highlight_immediately() {
    // 1. Touch on a button outside any scroll container highlights on frame 0.
    let mut rt = rig();
    rt.touch(1, TouchPhase::Started, 100.0, 420.0, 1.0); // outside (y = 400..440)
    rt.frame(DT);
    let (tint, scale, ox, oy) = press_tracks(&rt, "outside");
    assert!(tint > 0.0 && scale < 1.0 && ox > 0.0 && oy > 0.0, "outside button highlights immediately");
    assert!(drawn_width(&rt, "outside") < 200.0);
    rt.touch(1, TouchPhase::Ended, 100.0, 420.0, 1.03);
    rt.frame(DT);
    assert_eq!(rt.state.taps, [99]);

    // 2. Touch on a row inside a non-scrolling scroll container (max == 0) highlights on frame 0.
    let mut rt = rig();
    assert_eq!(rt.scroll.scrolls[&node_id(&rt, "short_list")].max, 0.0);
    rt.touch(2, TouchPhase::Started, 100.0, 340.0, 1.0); // short_row (y = 320..360)
    rt.frame(DT);
    let (tint, scale, _, _) = press_tracks(&rt, "short_row");
    assert!(
        tint > 0.0 && scale < 1.0,
        "row inside non-scrolling viewport (max == 0) must highlight immediately"
    );
    rt.touch(2, TouchPhase::Ended, 100.0, 340.0, 1.03);
    rt.frame(DT);
    assert_eq!(rt.state.taps, [100]);

    // 3. Mouse click inside a scrollable list highlights immediately on frame 0.
    let mut rt = rig();
    rt.pointer_move(100.0, 180.0);
    rt.pointer_down(100.0, 180.0);
    rt.frame(DT);
    let (tint, scale, _, _) = press_tracks(&rt, "row4");
    assert!(tint > 0.0 && scale < 1.0, "mouse press inside scroll list must highlight immediately");
    rt.pointer_up(100.0, 180.0);
    rt.frame(DT);
    assert_eq!(rt.state.taps, [4]);

    // 4. Pen / stylus via touch_with_pointer(PrimaryPointer::Hover) highlights immediately on frame 0.
    let mut rt = rig();
    {
        let (core, mut app) = rt.split_mut();
        core.touch_with_pointer(&mut app, 3, TouchPhase::Started, 100.0, 180.0, 1.0, PrimaryPointer::Hover);
    }
    rt.frame(DT);
    let (tint, scale, _, _) = press_tracks(&rt, "row4");
    assert!(tint > 0.0 && scale < 1.0, "pen/stylus press inside scroll list must highlight immediately");
    {
        let (core, mut app) = rt.split_mut();
        core.touch_with_pointer(&mut app, 3, TouchPhase::Ended, 100.0, 180.0, 1.03, PrimaryPointer::Hover);
    }
    rt.frame(DT);
    assert_eq!(rt.state.taps, [4]);

    // 5. Direct drag control (`on_drag` row0) inside a scrollable list highlights immediately on frame 0.
    let mut rt = rig();
    rt.touch(4, TouchPhase::Started, 100.0, 20.0, 1.0); // row0 has on_drag
    rt.frame(DT);
    let (tint, scale, _, _) = press_tracks(&rt, "row0");
    assert!(tint > 0.0 && scale < 1.0, "on_drag control inside scroll list must highlight immediately");
    rt.touch(4, TouchPhase::Moved, 140.0, 20.0, 1.02);
    rt.touch(4, TouchPhase::Ended, 140.0, 20.0, 1.04);
    rt.frame(DT);
    assert!(rt.state.drags.iter().any(|&(p, _)| p == Phase::Move), "on_drag control drags normally");
    assert_eq!(scroll_y(&rt, "list"), 0.0, "dragging on_drag control must not scroll list");
}

#[test]
fn touch_inside_horizontal_scroll_strip_delays_press_and_cancels_on_swipe() {
    fn strip_view(_: &DelayState, _: &mut Cx<DelayState>) -> El {
        row()
            .key("strip")
            .size(200.0, 80.0)
            .scroll_x()
            .children((0..10).map(|i| {
                el().key(format!("card{i}"))
                    .size(80.0, 80.0)
                    .press(Color::WHITE.alpha(0.3))
                    .press_scale(0.9)
                    .on_press(move |s: &mut DelayState| s.taps.push(i))
            }))
    }
    let mut rt = Runtime::new(DelayState::default(), strip_view, (200.0, 80.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    assert!(rt.scroll.scrolls[&node_id(&rt, "strip")].x.max > 0.0);

    let mut x = 120.0; // card1 (x = 80..160)
    let mut t = 1.0;
    rt.touch(1, TouchPhase::Started, x, 40.0, t);
    for k in 0..8 {
        rt.frame(DT);
        let (tint, scale, _, _) = press_tracks(&rt, "card1");
        assert_eq!((tint, scale), (0.0, 1.0), "frame {k}: horizontal swipe must not flash card1");
        t += DT;
        x -= if k < 2 { 2.0 } else { 15.0 };
        rt.touch(1, TouchPhase::Moved, x, 40.0, t);
    }
    rt.touch(1, TouchPhase::Ended, x, 40.0, t);
    rt.frame(DT);
    assert!(rt.state.taps.is_empty(), "horizontal swipe must not fire on_press");
    assert!(scroll_x(&rt, "strip") > 40.0, "horizontal swipe must scroll strip");
}

#[test]
fn idle_runtime_wakes_at_exact_touch_press_delay_deadline_without_further_events() {
    let mut rt = Runtime::new(DelayState::default(), list_view, (200.0, 440.0), Env::new(false, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None, "idle runtime starts with no wake scheduled");

    rt.frame.test_clock_mut().unwrap().seek(0.25);
    rt.frame(0.25);
    rt.touch(1, TouchPhase::Started, 100.0, 180.0, 0.25); // row4
    let expected = 0.25 + TOUCH_PRESS_DELAY;
    let got = rt.wake_deadline().expect("touch press delay must arm wake_deadline");
    assert!(
        (got - expected).abs() < 1e-9,
        "wake_deadline should be exact down_time + delay ({expected}), got {got}"
    );

    // Step just before the deadline with zero pointer events: still unpressed, wake unchanged.
    rt.frame.test_clock_mut().unwrap().seek(expected - 0.01);
    rt.frame(TOUCH_PRESS_DELAY - 0.01);
    assert_eq!(press_tracks(&rt, "row4"), (0.0, 1.0, 0.0, 0.0));
    assert!((rt.wake_deadline().unwrap() - expected).abs() < 1e-9);

    // Wake at the exact deadline with zero pointer events: row promotes to visual pressed state.
    rt.frame.test_clock_mut().unwrap().seek(expected);
    rt.frame(0.01);
    let (tint, scale, _, _) = press_tracks(&rt, "row4");
    assert!(tint > 0.0 && scale < 1.0, "idle wake at exact deadline must promote row to pressed");
    assert_eq!(
        rt.pointer.touch_press_delay_deadline(),
        None,
        "expired press-delay deadline must clear once promoted"
    );
    assert_eq!(
        rt.wake_deadline(),
        Some(0.25 + LONG_PRESS),
        "after press delay fires, only the touch hold deadline remains"
    );

    // Cancelling the touch clears all remaining wakes cleanly.
    rt.touch(1, TouchPhase::Cancelled, 100.0, 180.0, expected + 0.02);
    rt.frame(DT);
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn claims_drag_axis_handoff_inside_scroll_clears_press_delay_and_never_flashes_on_release() {
    #[derive(Default)]
    struct ClaimSliderState {
        taps: usize,
        drags: Vec<(Phase, f32)>,
    }

    fn slider_list_view(_: &ClaimSliderState, _: &mut Cx<ClaimSliderState>) -> El {
        let slider_row = el()
            .key("slider")
            .w_full()
            .h(40.0)
            .press(Color::WHITE.alpha(0.3))
            .press_scale(0.95)
            .claims_drag_axis(true)
            .on_drag(|s: &mut ClaimSliderState, d: &mut Drag, _| {
                s.drags.push((d.phase, d.dx));
            })
            .child(
                el().key("thumb")
                    .size(120.0, 40.0)
                    .press(Color::WHITE.alpha(0.3))
                    .press_scale(0.9)
                    .on_press(|s: &mut ClaimSliderState| s.taps += 1),
            );
        let mut list = col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(slider_row);
        for i in 1..15 {
            list = list.child(el().key(format!("filler{i}")).w_full().h(40.0));
        }
        list
    }

    let mut rt = Runtime::new(
        ClaimSliderState::default(),
        slider_list_view,
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.frame(DT);

    // 1. Touch down on pressable child inside claims_drag_axis slider in a scrollable list.
    rt.touch(1, TouchPhase::Started, 60.0, 20.0, 1.0);
    assert!(
        rt.pointer.touch_press_delay_deadline().is_some(),
        "thumb press inside scrollable list arms press delay before drag claim"
    );
    rt.frame(DT);
    assert_eq!(press_tracks(&rt, "thumb"), (0.0, 1.0, 0.0, 0.0));
    assert_eq!(press_tracks(&rt, "slider"), (0.0, 1.0, 0.0, 0.0));

    // 2. Horizontal swipe past TOUCH_SLOP before TOUCH_PRESS_DELAY: slider claims drag and
    //    clears press_visual_due so slider shows pressed during drag and thumb never flashes.
    rt.touch(1, TouchPhase::Moved, 85.0, 20.0, 1.03);
    assert_eq!(
        rt.pointer.touch_press_delay_deadline(),
        None,
        "claims_drag_axis handoff must clear press_visual_due immediately"
    );
    rt.frame(DT);
    let (slider_tint, slider_scale, _, _) = press_tracks(&rt, "slider");
    assert!(
        slider_tint > 0.0 && slider_scale < 1.0,
        "claiming slider must show visual pressed state during drag, got tint={slider_tint} scale={slider_scale}"
    );
    assert_eq!(
        press_tracks(&rt, "thumb"),
        (0.0, 1.0, 0.0, 0.0),
        "handed-off thumb must never flash pressed"
    );

    // 3. Lift while still inside the original TOUCH_PRESS_DELAY window: slider releases smoothly
    //    without a spurious deferred tap flash, and thumb never fires on_press.
    rt.touch(1, TouchPhase::Moved, 110.0, 20.0, 1.05);
    rt.touch(1, TouchPhase::Ended, 110.0, 20.0, 1.06);
    rt.frame(DT);
    assert_eq!(rt.state.taps, 0, "claimed drag must not fire thumb on_press");
    assert_eq!(rt.state.drags.first().map(|d| d.0), Some(Phase::Down));
    assert_eq!(rt.state.drags.last().map(|d| d.0), Some(Phase::Up));
    assert!(
        rt.scene.store().target(node_id(&rt, "slider"), P_PRESS) == Some(0.0),
        "slider must release cleanly after drag end"
    );
    for _ in 0..45 {
        rt.frame(DT);
    }
    assert!(press_tracks(&rt, "slider").0 < 1e-3);
    assert!((press_tracks(&rt, "slider").1 - 1.0).abs() < 1e-3);
}

#[test]
fn same_frame_pan_cancel_and_touch_lift_snaps_promoted_press_without_release_spring() {
    let mut rt = rig();
    let (x, y) = (100.0, 180.0); // row4
    let row4 = node_id(&rt, "row4");

    // Hold past TOUCH_PRESS_DELAY so row4 is fully pressed.
    rt.touch(1, TouchPhase::Started, x, y, 1.0);
    for _ in 0..14 {
        rt.frame(DT);
    }
    let (down_tint, down_scale, down_ox, down_oy) = press_tracks(&rt, "row4");
    assert!(down_tint > 0.9 && down_scale < 0.92 && down_ox > 1.5 && down_oy > 2.0);

    // Cross TOUCH_SLOP into scroll pan AND lift before the next frame runs.
    rt.touch(1, TouchPhase::Moved, x, y - 35.0, 1.25);
    rt.touch(1, TouchPhase::Ended, x, y - 35.0, 1.26);
    rt.frame(DT);

    assert_eq!(
        press_tracks(&rt, "row4"),
        (0.0, 1.0, 0.0, 0.0),
        "same-frame pan+lift must snap promoted press tracks back to rest immediately"
    );
    assert!(
        !rt.scene.store().is_animating(row4, P_PRESS)
            && !rt.scene.store().is_animating(row4, P_PRESS_SCALE),
        "same-frame pan+lift must not play a release spring while the list scrolls"
    );
    assert_eq!(drawn_width(&rt, "row4"), 200.0);
    assert!(rt.state.taps.is_empty(), "panned touch must not fire on_press");
    assert!(scroll_y(&rt, "list") > 25.0, "list must have scrolled");
}

#[test]
fn multitouch_cancels_pending_press_delay_and_long_press_promotes_then_fires() {
    #[derive(Default)]
    struct LongPressListState {
        taps: usize,
        long_presses: usize,
    }

    fn long_press_list_view(_: &LongPressListState, _: &mut Cx<LongPressListState>) -> El {
        col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .children((0..15).map(|i| {
                el().key(format!("row{i}"))
                    .w_full()
                    .h(40.0)
                    .press(Color::WHITE.alpha(0.3))
                    .press_scale(0.9)
                    .on_press(|s: &mut LongPressListState| s.taps += 1)
                    .on_long_press(|s: &mut LongPressListState, _, _| s.long_presses += 1)
            }))
    }

    let mut rt = Runtime::new(
        LongPressListState::default(),
        long_press_list_view,
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);

    // 1. Second finger landing before TOUCH_PRESS_DELAY cancels the pending press and wake cleanly.
    rt.touch(1, TouchPhase::Started, 100.0, 60.0, 0.0); // row1
    assert!(rt.pointer.touch_press_delay_deadline().is_some());
    rt.frame.test_clock_mut().unwrap().seek(0.03);
    rt.frame(0.03);
    assert_eq!(press_tracks(&rt, "row1"), (0.0, 1.0, 0.0, 0.0));

    rt.touch(2, TouchPhase::Started, 140.0, 120.0, 0.03);
    assert_eq!(
        rt.pointer.touch_press_delay_deadline(),
        None,
        "second finger must cancel pending press-delay deadline"
    );
    assert_eq!(rt.wake_deadline(), None, "second finger must clear all pending wakes");
    rt.frame.test_clock_mut().unwrap().seek(0.25);
    rt.frame(0.22);
    assert_eq!(
        press_tracks(&rt, "row1"),
        (0.0, 1.0, 0.0, 0.0),
        "multi-touch cancelled row must never flash pressed past TOUCH_PRESS_DELAY"
    );
    rt.touch(2, TouchPhase::Ended, 140.0, 120.0, 0.26);
    rt.touch(1, TouchPhase::Ended, 100.0, 60.0, 0.27);
    rt.frame.test_clock_mut().unwrap().seek(0.28);
    rt.frame(0.03);
    assert_eq!((rt.state.taps, rt.state.long_presses), (0, 0));

    // 2. Single finger held on an on_long_press row promotes to pressed at TOUCH_PRESS_DELAY,
    //    then fires on_long_press at LONG_PRESS without firing on_press on lift.
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.frame(0.72);
    rt.touch(3, TouchPhase::Started, 100.0, 60.0, 1.0);
    assert!((rt.wake_deadline().unwrap() - (1.0 + TOUCH_PRESS_DELAY)).abs() < 1e-9);

    rt.frame.test_clock_mut().unwrap().seek(1.0 + TOUCH_PRESS_DELAY + 0.02);
    rt.frame(TOUCH_PRESS_DELAY + 0.02);
    let (tint, scale, _, _) = press_tracks(&rt, "row1");
    assert!(tint > 0.0 && scale < 1.0, "held on_long_press row must show pressed after delay");
    assert_eq!(rt.state.long_presses, 0, "on_long_press must not fire before LONG_PRESS");
    assert!((rt.wake_deadline().unwrap() - (1.0 + LONG_PRESS)).abs() < 1e-9);

    rt.frame.test_clock_mut().unwrap().seek(1.0 + LONG_PRESS + 0.01);
    rt.frame(LONG_PRESS - TOUCH_PRESS_DELAY);
    assert_eq!(rt.state.long_presses, 1, "on_long_press must fire once LONG_PRESS elapses");
    assert_eq!(rt.wake_deadline(), None);

    rt.touch(3, TouchPhase::Ended, 100.0, 60.0, 1.55);
    rt.frame.test_clock_mut().unwrap().seek(1.56);
    rt.frame(0.05);
    assert_eq!(rt.state.taps, 0, "lifting after on_long_press must not fire on_press");
}

#[test]
fn web_touch_press_delay_anchors_to_original_mapped_event_timestamp() {
    // Pure deadline compensation checks (mirroring compensated_hold_due).
    assert!(
        (compensated_press_delay_due(0.24, 0.20, TouchHoldPolicy::ConfirmingTimer)
            - (0.20 + TOUCH_PRESS_DELAY))
            .abs()
            < 1e-9
    );
    assert!(
        (compensated_press_delay_due(0.24, 0.20, TouchHoldPolicy::HostContextMenu)
            - (0.20 + TOUCH_PRESS_DELAY))
            .abs()
            < 1e-9
    );
    // Stall >= TOUCH_PRESS_DELAY or future/NaN timestamp or DirectTimer arms full delay from now.
    assert!(
        (compensated_press_delay_due(0.40, 0.20, TouchHoldPolicy::ConfirmingTimer)
            - (0.40 + TOUCH_PRESS_DELAY))
            .abs()
            < 1e-9
    );
    assert!(
        (compensated_press_delay_due(0.20, 0.50, TouchHoldPolicy::ConfirmingTimer)
            - (0.20 + TOUCH_PRESS_DELAY))
            .abs()
            < 1e-9
    );
    assert!(
        (compensated_press_delay_due(0.20, f64::NAN, TouchHoldPolicy::ConfirmingTimer)
            - (0.20 + TOUCH_PRESS_DELAY))
            .abs()
            < 1e-9
    );
    assert!(
        (compensated_press_delay_due(0.24, 0.20, TouchHoldPolicy::DirectTimer)
            - (0.24 + TOUCH_PRESS_DELAY))
            .abs()
            < 1e-9
    );

    // Runtime check: a queued web touch arriving 40 ms after its mapped timestamp wakes at
    // event_time + TOUCH_PRESS_DELAY rather than processing_time + TOUCH_PRESS_DELAY.
    let mut rt = Runtime::new(DelayState::default(), list_view, (200.0, 440.0), Env::new(false, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.core_mut().set_touch_hold_policy(TouchHoldPolicy::ConfirmingTimer);
    rt.frame(0.0);

    rt.frame.test_clock_mut().unwrap().seek(0.24);
    rt.frame(0.24);
    rt.touch(1, TouchPhase::Started, 100.0, 180.0, 0.20); // 40 ms processing delay
    let expected = 0.20 + TOUCH_PRESS_DELAY;
    let got = rt.wake_deadline().expect("queued web touch must arm press-delay wake");
    assert!(
        (got - expected).abs() < 1e-9,
        "queued web touch wake should anchor to event_time + delay ({expected}), got {got}"
    );

    rt.frame.test_clock_mut().unwrap().seek(expected);
    rt.frame(expected - 0.24);
    let (tint, scale, _, _) = press_tracks(&rt, "row4");
    assert!(
        tint > 0.0 && scale < 1.0,
        "queued web touch must promote right at event_time + TOUCH_PRESS_DELAY"
    );
}

#[test]
fn touch_press_delay_and_flash_include_press_group_descendants() {
    fn group_view(_: &DelayState, _: &mut Cx<DelayState>) -> El {
        let list = col()
            .key("list")
            .w_full()
            .h(320.0)
            .scroll(ScrollSpec::default())
            .children((0..20).map(|i| {
                row()
                    .key(format!("grp{i}"))
                    .w_full()
                    .h(40.0)
                    .press_group()
                    .on_press(move |s: &mut DelayState| s.taps.push(i))
                    .child(el().key(format!("face{i}")).size(100.0, 32.0).group_press_scale(0.9))
            }));
        col().size(200.0, 440.0).child(list)
    }
    let mut rt = Runtime::new(DelayState::default(), group_view, (200.0, 440.0), Env::new(false, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.core_mut().host.primary_pointer = PrimaryPointer::Touch;
    rt.frame(0.0);

    // Touch down on press_group (no own press visual) arms delay because face4 scales on press.
    rt.frame.test_clock_mut().unwrap().seek(0.10);
    rt.frame(0.10);
    rt.touch(1, TouchPhase::Started, 100.0, 180.0, 0.10);
    assert!(rt.wake_deadline().is_some(), "press_group descendant must arm touch press delay");
    rt.frame(DT);
    let face = node_id(&rt, "face4");
    assert_eq!(rt.core().scene.store().target(face, P_PRESS_SCALE).unwrap_or(1.0), 1.0);

    // Quick tap before TOUCH_PRESS_DELAY flashes the group_press descendant.
    rt.frame.test_clock_mut().unwrap().seek(0.14);
    rt.touch(1, TouchPhase::Ended, 100.0, 180.0, 0.14);
    assert!(
        rt.core().scene.get(face, P_PRESS_SCALE).unwrap_or(1.0) < 1.0,
        "quick tap must flash group_press descendant"
    );
}