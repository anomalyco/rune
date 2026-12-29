use super::*;
use crate::runtime::selection::touch_ui::HandleDrag;
use crate::{
    Cx, El, Env, GesturePhase, MagnifyEvent, PointerButton, RotateEvent, Runtime, ScrollSpec,
    TextEdit, TextStyle, TouchPhase, TouchSelectionHandle, Tx, WheelEvent, col, el, text_input,
};

fn scroll_y<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let i = rt.tree.find_slot(|n| n.named(key)).expect("scroll viewport");
    rt.scroll.scrolls.get(&rt.tree.node(i).id).expect("scroll state").offset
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

    // 4. Same-frame queued Began (completed paired sample) + cancel_pointer() before frame() keeps
    //    Began/Ended paired, while an unpaired buffered half-sample is discarded without activating.
    prt.state.magnifies.clear();
    prt.state.wheels.clear();
    prt.touch(4, TouchPhase::Started, 100.0, 150.0, 0.10);
    prt.touch(5, TouchPhase::Started, 160.0, 150.0, 0.11);
    prt.touch(4, TouchPhase::Moved, 100.0, 150.0, 0.12);
    prt.touch(5, TouchPhase::Moved, 210.0, 150.0, 0.12);
    prt.cancel_pointer();
    assert_eq!(prt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    prt.frame(1.0 / 60.0);
    assert_eq!(prt.state.magnifies.first().map(|e| (e.phase, e.cancelled)), Some((GesturePhase::Began, false)));
    assert_eq!(prt.state.magnifies.last().map(|e| (e.phase, e.cancelled)), Some((GesturePhase::Ended, true)));
    assert_eq!(prt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);

    prt.state.magnifies.clear();
    prt.state.wheels.clear();
    prt.touch(6, TouchPhase::Started, 100.0, 150.0, 0.20);
    prt.touch(7, TouchPhase::Started, 160.0, 150.0, 0.21);
    prt.touch(7, TouchPhase::Moved, 210.0, 150.0, 0.22);
    prt.cancel_pointer();
    prt.frame(1.0 / 60.0);
    assert!(prt.state.magnifies.is_empty() && prt.state.wheels.is_empty());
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

#[test]
fn modal_open_delivers_cancelled_gesture_end_behind_modal_while_blocking_other_phases() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
        wheels: Vec<(GesturePhase, bool)>,
        magnifies: Vec<(GesturePhase, bool)>,
        rotates: Vec<(GesturePhase, bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let chart = el()
            .key("chart")
            .size(400.0, 400.0)
            .on_wheel(|s: &mut S, ev: WheelEvent, _| {
                s.wheels.push((ev.phase, ev.cancelled));
                true
            })
            .on_magnify(|s: &mut S, ev: MagnifyEvent, _| {
                s.magnifies.push((ev.phase, ev.cancelled));
                true
            })
            .on_rotate(|s: &mut S, ev: RotateEvent, _| {
                s.rotates.push((ev.phase, ev.cancelled));
                true
            });
        let modal = s.modal_open.then(|| {
            el().key("dlg")
                .absolute(100.0, 100.0)
                .size(200.0, 120.0)
                .modal(true, |s: &mut S| s.modal_open = false)
        });
        el().w_full().h_full().child(chart).children(modal)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Activate pan, pinch, and rotate together (matching gesture_cancel_tests geometry).
    rt.touch(1, TouchPhase::Started, 120.0, 200.0, 0.0);
    rt.touch(2, TouchPhase::Started, 200.0, 200.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 150.0, 230.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 260.0, 140.0, 0.03);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Owned(_)));
    assert!(matches!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Owned(_)));
    assert!(matches!(rt.pointer.gesture_owners.rotate, capture::GestureOwner::Owned(_)));

    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.rotate, capture::GestureOwner::Idle);
    assert!(rt.touching(), "pre-modal two-finger contacts must drain until lifted");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels.last(), Some(&(GesturePhase::Ended, true)));
    assert_eq!(rt.state.magnifies.last(), Some(&(GesturePhase::Ended, true)));
    assert_eq!(rt.state.rotates.last(), Some(&(GesturePhase::Ended, true)));
    assert_eq!(rt.state.wheels.iter().filter(|e| e.0 == GesturePhase::Ended).count(), 1);
    assert_eq!(rt.state.magnifies.iter().filter(|e| e.0 == GesturePhase::Ended).count(), 1);
    assert_eq!(rt.state.rotates.iter().filter(|e| e.0 == GesturePhase::Ended).count(), 1);

    // Draining fingers and new/unpaired gestures behind the modal stay blocked.
    let counts = (rt.state.wheels.len(), rt.state.magnifies.len(), rt.state.rotates.len());
    rt.touch(1, TouchPhase::Moved, 180.0, 260.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 180.0, 260.0, 0.05);
    rt.touch(2, TouchPhase::Ended, 260.0, 140.0, 0.06);
    rt.magnify_event(MagnifyEvent::new(0.0).at(50.0, 50.0).phase(GesturePhase::Began));
    rt.magnify_event(MagnifyEvent::new(0.2).at(50.0, 50.0).phase(GesturePhase::Moved));
    rt.magnify_event(MagnifyEvent::new(0.0).at(50.0, 50.0).phase(GesturePhase::Ended));
    rt.rotate_event(RotateEvent::new(15.0).at(50.0, 50.0).phase(GesturePhase::Ended));
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.wheels.len(), rt.state.magnifies.len(), rt.state.rotates.len()), counts);
    assert!(!rt.touching());

    // An owned phased gesture behind a newly opened modal still blocks non-cancelled Ended.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.magnify_event(MagnifyEvent::new(0.0).at(50.0, 50.0).phase(GesturePhase::Began));
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Owned(_)));
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    let m_before = rt.state.magnifies.len();
    rt.magnify_event(MagnifyEvent::new(0.0).at(50.0, 50.0).phase(GesturePhase::Ended));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.magnifies.len(), m_before, "non-cancelled Ended must remain blocked behind modal");
    assert_eq!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
}

#[test]
fn reentrant_cancel_pointer_in_on_wheel_began_drops_pending_magnify_and_rotate() {
    #[derive(Default)]
    struct S {
        cancel_wheel_began: bool,
        cancel_magnify_began: bool,
        wheels: Vec<(GesturePhase, bool)>,
        magnifies: Vec<(GesturePhase, bool)>,
        rotates: Vec<(GesturePhase, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("chart")
            .size(400.0, 400.0)
            .on_wheel(|s: &mut S, ev: WheelEvent, tx: &mut Tx| {
                s.wheels.push((ev.phase, ev.cancelled));
                if ev.phase == GesturePhase::Began && s.cancel_wheel_began {
                    s.cancel_wheel_began = false;
                    tx.cancel_pointer();
                }
                true
            })
            .on_magnify(|s: &mut S, ev: MagnifyEvent, tx: &mut Tx| {
                s.magnifies.push((ev.phase, ev.cancelled));
                if ev.phase == GesturePhase::Began && s.cancel_magnify_began {
                    s.cancel_magnify_began = false;
                    tx.cancel_pointer();
                }
                true
            })
            .on_rotate(|s: &mut S, ev: RotateEvent, _| {
                s.rotates.push((ev.phase, ev.cancelled));
                true
            })
    }

    // 1. tx.cancel_pointer() inside on_wheel(Began) delivers cancelled TouchWheel(Ended) and drops
    //    un-dispatched Magnify/Rotate Began+Moved already moved into pending_actions.
    let mut rt = Runtime::new(
        S { cancel_wheel_began: true, ..S::default() },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 120.0, 200.0, 0.0);
    rt.touch(2, TouchPhase::Started, 200.0, 200.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 150.0, 230.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels, vec![(GesturePhase::Began, false), (GesturePhase::Ended, true)]);
    assert!(rt.state.magnifies.is_empty(), "pending Magnify must not get orphan Ended or late Began: {:?}", rt.state.magnifies);
    assert!(rt.state.rotates.is_empty(), "pending Rotate must not get orphan Ended or late Began: {:?}", rt.state.rotates);
    assert_eq!(rt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.rotate, capture::GestureOwner::Idle);
    assert!(!rt.touching());

    // 2. tx.cancel_pointer() inside on_magnify(Began) after TouchWheel(Began+Moved) closes both
    //    already-owned channels with cancelled Ended while dropping pending Rotate(Began+Moved).
    rt.update(|s, _| {
        s.wheels.clear();
        s.magnifies.clear();
        s.rotates.clear();
        s.cancel_magnify_began = true;
    });
    rt.frame(1.0 / 60.0);
    rt.touch(3, TouchPhase::Started, 120.0, 200.0, 0.10);
    rt.touch(4, TouchPhase::Started, 200.0, 200.0, 0.11);
    rt.touch(3, TouchPhase::Moved, 150.0, 230.0, 0.12);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels.first(), Some(&(GesturePhase::Began, false)));
    assert_eq!(rt.state.wheels.last(), Some(&(GesturePhase::Ended, true)));
    assert_eq!(rt.state.magnifies, vec![(GesturePhase::Began, false), (GesturePhase::Ended, true)]);
    assert!(rt.state.rotates.is_empty(), "pending Rotate must not fire after cancel: {:?}", rt.state.rotates);
    assert_eq!(rt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.rotate, capture::GestureOwner::Idle);

    // 3. When both fingers lift before frame dispatch (TouchState already Idle), tx.cancel_pointer()
    //    inside on_wheel(Began) still delivers the queued Ended (marked cancelled) to on_wheel while
    //    dropping unmatched pending Magnify/Rotate Began+Moved+Ended.
    rt.update(|s, _| {
        s.wheels.clear();
        s.magnifies.clear();
        s.rotates.clear();
        s.cancel_wheel_began = true;
    });
    rt.frame(1.0 / 60.0);
    rt.touch(5, TouchPhase::Started, 120.0, 200.0, 0.20);
    rt.touch(6, TouchPhase::Started, 200.0, 200.0, 0.21);
    rt.touch(5, TouchPhase::Moved, 150.0, 230.0, 0.22);
    rt.touch(5, TouchPhase::Ended, 150.0, 230.0, 0.23);
    rt.touch(6, TouchPhase::Ended, 200.0, 200.0, 0.24);
    assert!(!rt.touching(), "both fingers lifted before frame dispatch");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels, vec![(GesturePhase::Began, false), (GesturePhase::Ended, true)]);
    assert!(rt.state.magnifies.is_empty(), "pending Magnify must stay dropped: {:?}", rt.state.magnifies);
    assert!(rt.state.rotates.is_empty(), "pending Rotate must stay dropped: {:?}", rt.state.rotates);
    assert_eq!(rt.pointer.gesture_owners.touch_wheel, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.magnify, capture::GestureOwner::Idle);
    assert_eq!(rt.pointer.gesture_owners.rotate, capture::GestureOwner::Idle);
}

#[test]
fn modal_open_during_touch_preserves_mouse_buttons_and_pointer_pos() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let modal = s.modal_open.then(|| {
            el().key("dlg")
                .absolute(100.0, 80.0)
                .size(200.0, 120.0)
                .modal(true, |s: &mut S| s.modal_open = false)
        });
        el().w_full()
            .h_full()
            .child(el().key("bg").size(400.0, 300.0).on_press(|_: &mut S| {}))
            .children(modal)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Pressed single-finger touch (TouchEffect::CancelPointer) preserves held mouse secondary
    //    button and pointer.pos when a modal opens.
    rt.secondary_down(40.0, 25.0);
    rt.touch(1, TouchPhase::Started, 200.0, 200.0, 0.0);
    rt.pointer_move(40.0, 25.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.touching(), "pressed finger drains behind modal");
    assert!(rt.core().any_button_down(), "held secondary mouse button must survive modal touch cancel");
    assert_eq!(rt.pointer(), Some((40.0, 25.0)), "pointer.pos must survive modal touch cancel");
    rt.touch(1, TouchPhase::Ended, 200.0, 200.0, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert!(rt.core().any_button_down(), "secondary mouse button stays held until mouse release");
    rt.secondary_up(40.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().any_button_down());

    // 2. Non-pressed MultiPending touch (TouchEffect::PointerLeave) preserves middle button and pos.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.touch(2, TouchPhase::Started, 200.0, 200.0, 1.0);
    rt.touch(3, TouchPhase::Started, 220.0, 200.0, 1.01);
    rt.button_down(60.0, 35.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().any_button_down(), "held middle mouse button must survive modal PointerLeave");
    assert_eq!(rt.pointer(), Some((60.0, 35.0)), "pointer.pos must survive modal PointerLeave");
    rt.touch(2, TouchPhase::Ended, 200.0, 200.0, 1.02);
    rt.touch(3, TouchPhase::Ended, 220.0, 200.0, 1.03);
    rt.button_up(60.0, 35.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching() && !rt.core().any_button_down());

    // 3. Independently held mouse primary press also survives modal cancel of a concurrent touch.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.touch(4, TouchPhase::Started, 200.0, 200.0, 2.0);
    rt.pointer_down(40.0, 25.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().any_button_down(), "held mouse primary press must survive modal touch cancel");
    assert_eq!(rt.pointer(), Some((40.0, 25.0)));
    rt.touch(4, TouchPhase::Ended, 200.0, 200.0, 2.02);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert!(rt.core().any_button_down());
    rt.pointer_up(40.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().any_button_down());

    // 4. Mouse primary down followed by touch down replaces press_held() with the touch capture;
    //    modal cancellation must still preserve the held mouse button and pointer.pos.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(40.0, 25.0);
    rt.touch(5, TouchPhase::Started, 200.0, 200.0, 3.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.pointer.press_held().is_some_and(|h| h.touch), "touch should replace press_held()");
    let pos_before = rt.pointer();
    assert!(pos_before.is_some());
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.touching());
    assert!(rt.core().any_button_down(), "mouse primary held before touch-down must survive modal cancel");
    assert_eq!(rt.pointer(), pos_before, "pointer.pos must survive modal cancel");
    rt.touch(5, TouchPhase::Ended, 200.0, 200.0, 3.02);
    rt.frame(1.0 / 60.0);
    assert!(!rt.touching());
    assert!(rt.core().any_button_down(), "mouse primary stays held after draining touch lifts");
    rt.pointer_up(40.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().any_button_down());
}

#[test]
fn modal_open_with_full_and_overflow_extra_contacts_drains_until_primary_lifts() {
    #[derive(Default)]
    struct S {
        modal_open: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let modal = s.modal_open.then(|| {
            el().key("dlg")
                .size(200.0, 120.0)
                .modal(true, |s: &mut S| s.modal_open = false)
        });
        el().w_full().h_full().children(modal)
    }

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Primary + 12 extras (full ExtraContacts): stray unknown lift and lifting all 12 extras
    //    must keep TouchState::Draining active until the primary finger lifts.
    rt.touch(1, TouchPhase::Started, 10.0, 10.0, 0.0);
    for id in 2u64..=13 {
        rt.touch(id, TouchPhase::Started, 10.0 + id as f32 * 5.0, 10.0, id as f64 * 0.001);
    }
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.touching());
    rt.touch(999, TouchPhase::Ended, 0.0, 0.0, 0.05);
    for id in 2u64..=13 {
        rt.touch(id, TouchPhase::Ended, 10.0, 10.0, 0.1 + id as f64 * 0.001);
    }
    assert!(rt.touching(), "primary finger must stay tracked after lifting all 12 extras and a stray id");
    assert!(rt.core().touch_suppresses_activation());
    rt.touch(1, TouchPhase::Ended, 10.0, 10.0, 0.2);
    assert!(!rt.touching(), "lifting final primary finger returns TouchState to Idle");

    // 2. Primary + 14 extras (overflow beyond inline capacity): stays draining until every finger lifts.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.touch(100, TouchPhase::Started, 10.0, 10.0, 1.0);
    for id in 101u64..=114 {
        rt.touch(id, TouchPhase::Started, 20.0, 10.0, 1.0 + (id - 100) as f64 * 0.001);
    }
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    for id in 101u64..=114 {
        rt.touch(id, TouchPhase::Ended, 20.0, 10.0, 1.1 + (id - 100) as f64 * 0.001);
    }
    assert!(rt.touching(), "primary finger must stay tracked after lifting 14 extras");
    rt.touch(100, TouchPhase::Ended, 10.0, 10.0, 1.2);
    assert!(!rt.touching(), "lifting final primary finger after overflow returns TouchState to Idle");

    // 3. Stray unknown lifts (and duplicate lifts) must NOT prematurely exit Draining while an
    //    overflow finger remains down.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(1.0 / 60.0);
    rt.touch(200, TouchPhase::Started, 10.0, 10.0, 2.0);
    for id in 201u64..=214 {
        rt.touch(id, TouchPhase::Started, 20.0, 10.0, 2.0 + (id - 200) as f64 * 0.001);
    }
    rt.update(|s, _| s.modal_open = true);
    rt.frame(1.0 / 60.0);
    for stray in [999u64, 998, 997] {
        rt.touch(stray, TouchPhase::Ended, 0.0, 0.0, 2.05);
    }
    rt.touch(200, TouchPhase::Ended, 10.0, 10.0, 2.06);
    for id in 201u64..=213 {
        rt.touch(id, TouchPhase::Ended, 20.0, 10.0, 2.1 + (id - 200) as f64 * 0.001);
    }
    rt.touch(996, TouchPhase::Ended, 0.0, 0.0, 2.2);
    rt.touch(201, TouchPhase::Ended, 20.0, 10.0, 2.21);
    assert!(rt.touching(), "stray and duplicate lifts must not clear remaining overflow finger 214");
    rt.touch(214, TouchPhase::Ended, 20.0, 10.0, 2.3);
    assert!(!rt.touching(), "lifting final overflow finger returns TouchState to Idle");
}

#[test]
fn tap_while_native_text_menu_is_open_clears_selectable_text_selection() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            crate::text("hello world here")
                .font(TextStyle::new(14.0, 400.0))
                .key("t")
                .selectable(true),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    let r = rt.presented("t").expect("selectable text").0;
    let (wx, wy) = (r[0] + 10.0, r[1] + r[3] * 0.5);

    // Long-press a word to select it and open the native text menu (as on iOS).
    let t0 = rt.core().clock;
    rt.touch(1, TouchPhase::Started, wx, wy, t0);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, wx, wy, t0 + 0.6);
    rt.frame(0.05);
    assert_eq!(rt.selected_text().as_deref(), Some("hello"));
    assert!(rt.core_mut().take_text_menu().is_some(), "native text menu opens");
    assert!(rt.core().front_is_text_menu());

    // Tap elsewhere and hold across frames (30-150 ms); touch down dismisses the native text menu.
    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, 200.0, 150.0, t1);
    assert!(!rt.core().front_is_text_menu(), "touch down must dismiss open native text menu");
    assert!(rt.core().host.popups.is_empty());
    rt.frame(0.05);
    rt.frame(0.05);
    assert!(rt.touching(), "open native text menu must not cancel the dismissing touch");

    // Lifting the finger commits the tap and clears the selection.
    rt.touch(2, TouchPhase::Ended, 200.0, 150.0, t1 + 0.1);
    assert!(rt.resolve_popup(None).is_err(), "native text menu was already dismissed on touch down");
    rt.frame(0.0);
    assert_eq!(rt.selected_text(), None, "dismissing tap must clear the selection");
}

#[test]
fn touch_down_dismisses_queued_native_text_menu_only() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            crate::text("hello world here")
                .font(TextStyle::new(14.0, 400.0))
                .key("t")
                .selectable(true),
        )
    }

    // 1. Queued (not yet taken) native text menu is dismissed on touch down.
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);
    let r = rt.presented("t").expect("selectable text").0;
    let (wx, wy) = (r[0] + 10.0, r[1] + r[3] * 0.5);
    let t0 = rt.core().clock;
    rt.touch(1, TouchPhase::Started, wx, wy, t0);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, wx, wy, t0 + 0.6);
    assert!(rt.core().front_is_text_menu(), "native text menu is queued");
    assert!(!rt.core().host.popups.is_open(), "host has not taken the menu yet");

    let t1 = rt.core().clock;
    rt.touch(2, TouchPhase::Started, 200.0, 150.0, t1);
    assert!(!rt.core().front_is_text_menu(), "touch down must dismiss queued native text menu");
    assert!(rt.core_mut().take_text_menu().is_none());
    rt.touch(2, TouchPhase::Ended, 200.0, 150.0, t1 + 0.02);
    rt.frame(0.0);

    // 2. Non-text popups on a native text-menu host stay queued on touch down.
    rt.update(|_, tx| {
        tx.popup_menu(
            crate::PopupMenu::new().item(crate::PopupItem::new("a", "A")),
            (20.0, 20.0),
            |_: &mut (), _, _| {},
        );
    });
    assert!(!rt.core().host.popups.is_empty());
    assert!(!rt.core().front_is_text_menu());
    let t2 = rt.core().clock;
    rt.touch(3, TouchPhase::Started, 200.0, 150.0, t2);
    assert!(!rt.core().host.popups.is_empty(), "non-text popup must remain on touch down");
    rt.touch(3, TouchPhase::Ended, 200.0, 150.0, t2 + 0.02);
    rt.resolve_popup(None).expect("dismiss non-text popup");

    // 3. Hosts without native text menus keep fallback text menus so item taps reach them.
    let mut fallback = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    assert!(!fallback.core().host.text_menus);
    fallback.frame(0.0);
    let fr = fallback.presented("t").expect("selectable text").0;
    let (fx, fy) = (fr[0] + 10.0, fr[1] + fr[3] * 0.5);
    let ft0 = fallback.core().clock;
    fallback.touch(1, TouchPhase::Started, fx, fy, ft0);
    fallback.frame(0.6);
    fallback.touch(1, TouchPhase::Ended, fx, fy, ft0 + 0.6);
    assert!(fallback.core().front_popup_is_text_menu(), "fallback text menu is queued");
    let ft1 = fallback.core().clock;
    fallback.touch(2, TouchPhase::Started, 200.0, 150.0, ft1);
    assert!(
        fallback.core().front_popup_is_text_menu(),
        "fallback text menu must stay open on touch down when host.text_menus is false"
    );
    fallback.touch(2, TouchPhase::Ended, 200.0, 150.0, ft1 + 0.02);
    fallback.resolve_popup(None).expect("dismiss fallback text menu");
}
