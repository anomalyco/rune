use super::*;
use crate::runtime::selection::touch_ui::HandleDrag;
use crate::{
    Cx, El, Env, GesturePhase, MagnifyEvent, PointerButton, Runtime, ScrollSpec, TextEdit,
    TextStyle, TouchPhase, TouchSelectionHandle, WheelEvent, col, el, text_input,
};

fn scroll_y<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let i = rt.tree.nodes.iter().position(|n| n.named(key)).expect("scroll viewport");
    rt.scroll.scrolls.get(&rt.tree.nodes[i].id).expect("scroll state").offset
}

#[test]
fn cancel_pointer_clears_touch_pan_pinch_and_handle_drag_while_delivering_cancelled_end() {
    struct PanState {
        taps: usize,
        edit: TextEdit,
    }
    fn pan_view(s: &PanState, _: &mut Cx<PanState>) -> El {
        col()
            .size(400.0, 300.0)
            .child(el().key("btn").size(100.0, 40.0).on_press(|s: &mut PanState| s.taps += 1))
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("ed")
                    .on_edit(|s: &mut PanState| &mut s.edit)
                    .size(260.0, 32.0),
            )
            .child(
                col()
                    .key("list")
                    .size(400.0, 228.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(1200.0)),
            )
    }

    let mut edit = TextEdit::new("alpha beta");
    edit.focused = true;
    edit.set_selection(0, 5);
    let mut rt = Runtime::new(PanState { taps: 0, edit }, pan_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Active field handle drag is released by cancel_pointer().
    let snap = rt.core().touch_selection_snapshot().expect("field range snapshot");
    let mid_y = (snap.start.top + snap.start.bottom) * 0.5;
    assert!(rt.touch_handle_grab(TouchSelectionHandle::End, snap.end.expect("end handle").x, mid_y));
    assert!(rt.core().edit.handle_drag.is_active());
    rt.cancel_pointer();
    assert!(!rt.core().edit.handle_drag.is_active());

    // 2. Single-finger touch pan + host handle drag both clear on cancel_pointer(), ignoring stale
    //    moves/lifts and allowing a fresh touch tap and pan afterward.
    rt.touch(1, TouchPhase::Started, 200.0, 240.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 200.0, 170.0, 0.02);
    rt.frame(1.0 / 60.0);
    let off = scroll_y(&rt, "list");
    assert!(off > 40.0, "expected touch pan to scroll list, got {off}");
    assert!(rt.touching());
    assert!(rt.pointer.touch.scroll.is_some_and(|ts| !ts.coasting()));

    rt.core_mut().edit.handle_drag = HandleDrag::host("root/g", (10.0, 10.0));
    rt.cancel_pointer();
    assert!(!rt.touching());
    assert!(!rt.pointer.touch.scroll.is_some_and(|ts| !ts.coasting()));
    assert!(!rt.core().edit.handle_drag.is_active());

    rt.touch(1, TouchPhase::Moved, 200.0, 90.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 200.0, 90.0, 0.06);
    rt.frame(1.0 / 60.0);
    assert!((scroll_y(&rt, "list") - off).abs() < 1.0, "stale finger must not keep panning");
    assert_eq!(rt.state.taps, 0);

    rt.touch(2, TouchPhase::Started, 50.0, 20.0, 0.10);
    rt.touch(2, TouchPhase::Ended, 50.0, 20.0, 0.12);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1, "fresh single-finger tap works after cancel_pointer");

    rt.touch(3, TouchPhase::Started, 200.0, 240.0, 0.15);
    rt.touch(3, TouchPhase::Moved, 200.0, 180.0, 0.17);
    rt.frame(1.0 / 60.0);
    assert!(scroll_y(&rt, "list") > off + 30.0, "fresh single-finger pan works after cancel_pointer");
    rt.touch(3, TouchPhase::Ended, 200.0, 180.0, 0.19);
    rt.frame(1.0 / 60.0);

    // 3. Active two-finger pinch/pan resets gesture_owners synchronously to Idle while still
    //    delivering cancelled GesturePhase::Ended to the owning handler on the next frame().
    #[derive(Default)]
    struct PinchState {
        magnifies: Vec<MagnifyEvent>,
        wheels: Vec<WheelEvent>,
    }
    fn pinch_view(_: &PinchState, _: &mut Cx<PinchState>) -> El {
        el().key("chart")
            .size(300.0, 300.0)
            .on_magnify(|s: &mut PinchState, ev: MagnifyEvent, _| {
                s.magnifies.push(ev);
                true
            })
            .on_wheel(|s: &mut PinchState, ev: WheelEvent, _| {
                s.wheels.push(ev);
                true
            })
    }

    let mut prt = Runtime::new(PinchState::default(), pinch_view, (300.0, 300.0), Env::new(true, 1.0));
    prt.frame(0.0);
    prt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    prt.touch(2, TouchPhase::Started, 160.0, 150.0, 0.01);
    prt.touch(2, TouchPhase::Moved, 210.0, 150.0, 0.02);
    prt.frame(1.0 / 60.0);
    assert!(matches!(prt.pointer.gesture_owners.magnify, capture::GestureOwner::Owned(_)));
    assert!(matches!(prt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Owned(_)));

    prt.cancel_pointer();
    assert!(!prt.touching());
    assert_eq!(prt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    assert_eq!(prt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Idle);
    prt.frame(1.0 / 60.0);
    assert_eq!(prt.state.magnifies.last().map(|e| (e.phase, e.cancelled)), Some((GesturePhase::Ended, true)));
    assert_eq!(prt.state.wheels.last().map(|e| (e.phase, e.cancelled)), Some((GesturePhase::Ended, true)));

    // 4. Same-frame queued Began + cancel_pointer() before frame() keeps Began/Ended paired.
    prt.state.magnifies.clear();
    prt.state.wheels.clear();
    prt.touch(4, TouchPhase::Started, 100.0, 150.0, 0.10);
    prt.touch(5, TouchPhase::Started, 160.0, 150.0, 0.11);
    prt.touch(5, TouchPhase::Moved, 210.0, 150.0, 0.12);
    prt.cancel_pointer();
    assert_eq!(prt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    prt.frame(1.0 / 60.0);
    assert_eq!(prt.state.magnifies.first().map(|e| (e.phase, e.cancelled)), Some((GesturePhase::Began, false)));
    assert_eq!(prt.state.magnifies.last().map(|e| (e.phase, e.cancelled)), Some((GesturePhase::Ended, true)));
    assert_eq!(prt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
}

#[test]
fn modal_open_cancels_autoscroll_tint_and_background_touch_pan() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
        modal_clicks: usize,
        bg_clicks: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let list = col()
            .key("list")
            .size(400.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(1600.0));
        let bg_btn = el()
            .key("bg_btn")
            .absolute(10.0, 10.0)
            .size(80.0, 32.0)
            .on_press(|s: &mut S| s.bg_clicks += 1);
        let modal = s.modal_open.then(|| {
            col()
                .key("dialog")
                .absolute(100.0, 80.0)
                .size(200.0, 120.0)
                .modal(true, |s: &mut S| s.modal_open = false)
                .child(el().key("ok").size(200.0, 120.0).on_press(|s: &mut S| s.modal_clicks += 1))
        });
        el().w_full().h_full().child(list).child(bg_btn).children(modal)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.core_mut().set_autoscroll_enabled(true);
    rt.frame(0.0);

    // 1. Latched middle-click autoscroll is cancelled on modal open, stops scrolling, preserves
    //    pointer.pos, and lets the first click inside the modal fire immediately.
    rt.button_down(200.0, 100.0, PointerButton::Middle);
    rt.button_up(200.0, 100.0, PointerButton::Middle);
    rt.pointer_move(200.0, 220.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().autoscroll_active());

    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().autoscroll_active());
    assert_eq!(rt.pointer(), Some((200.0, 220.0)));
    let off_after_open = scroll_y(&rt, "list");
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    assert!((scroll_y(&rt, "list") - off_after_open).abs() < 1e-6);

    rt.pointer_down(180.0, 140.0);
    rt.pointer_up(180.0, 140.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.modal_clicks, 1, "first modal click must not be swallowed by autoscroll");

    // 2. Active non-primary tint and handle drag clear on modal open while keeping mouse
    //    buttons_down and pointer.pos intact.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.secondary_down(40.0, 25.0);
    rt.core_mut().edit.handle_drag = HandleDrag::host("root/g", (40.0, 25.0));
    assert!(rt.pointer.tint_path().is_some());
    assert!(rt.core().any_button_down());

    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.pointer.tint_path().is_none());
    assert!(!rt.core().edit.handle_drag.is_active());
    assert!(rt.core().any_button_down(), "modal open must preserve mouse buttons_down");
    assert_eq!(rt.pointer(), Some((40.0, 25.0)), "modal open must preserve mouse pointer.pos");
    rt.secondary_up(40.0, 25.0);
    rt.frame(1.0 / 60.0);

    // 3. Active touch pan stops scrolling behind the modal and drains the finger until lift
    //    without leaking mouse compatibility or dismissing the modal.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.touch(10, TouchPhase::Started, 200.0, 250.0, 1.0);
    rt.touch(10, TouchPhase::Moved, 200.0, 170.0, 1.02);
    rt.frame(1.0 / 60.0);
    let pan_off = scroll_y(&rt, "list");
    assert!(pan_off > off_after_open + 40.0, "expected touch pan scroll, got {pan_off}");

    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.touching(), "pre-modal finger must stay in Draining until lifted");
    assert!(rt.core().touch_suppresses_activation());
    assert!(!rt.pointer.touch.scroll.is_some_and(|ts| !ts.coasting()));

    rt.touch(10, TouchPhase::Moved, 200.0, 20.0, 1.04);
    rt.frame(1.0 / 60.0);
    assert!((scroll_y(&rt, "list") - pan_off).abs() < 1.0, "draining finger must not scroll behind modal");
    assert!(rt.state.modal_open);

    rt.touch(10, TouchPhase::Ended, 200.0, 20.0, 1.06);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching(), "lifting final draining finger returns TouchState to Idle");
    assert!(!rt.core().any_button_down());
    assert!(rt.state.modal_open, "lifting pre-modal draining finger must not dismiss modal");
}
