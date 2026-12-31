//! Interactive `PopupHost` touch routing unit tests: tapping buttons at fractional scale,
//! touch-panning scroll containers, touch cancellation, ancestor touch unwinding child submenus,
//! and capturing `PopupInputKind::Touch` grab serials.

use std::cell::Cell;

use crate::{
    PointerKind, ScrollSpec, TouchPhase, col, el, oklch, text,
};

use super::super::{PopupAction, PopupContext, PopupInputKind};
use super::*;

fn push_ev(shared: &Rc<RefCell<MockShared>>, ev: BackendEvent) {
    shared.borrow_mut().pending_events.push_back(ev);
}

fn push_tap(
    shared: &Rc<RefCell<MockShared>>,
    id: PopupId,
    seat: u32,
    serial: u32,
    touch_id: u64,
    x: f32,
    y: f32,
) {
    let mut s = shared.borrow_mut();
    s.pending_events.push_back(BackendEvent::Touch {
        id,
        seat,
        serial,
        touch_id,
        phase: TouchPhase::Started,
        x,
        y,
    });
    s.pending_events.push_back(BackendEvent::Touch {
        id,
        seat,
        serial: serial + 1,
        touch_id,
        phase: TouchPhase::Ended,
        x,
        y,
    });
}

#[test]
fn touch_tap_activates_popup_button_at_fractional_scale_with_touch_telemetry() {
    let (mut host, shared) = host_with_mock();
    let seen_kinds: Rc<RefCell<Vec<PointerKind>>> = Rc::default();
    let kinds_cb = Rc::clone(&seen_kinds);

    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), move |ctx| {
            let sender = ctx.sender();
            let kinds = Rc::clone(&kinds_cb);
            el().w_full()
                .h_full()
                .fill(oklch(0.55, 0.15, 150.0))
                .child(
                    el().key("Cut")
                        .role("button")
                        .absolute(20.0, 20.0)
                        .size(120.0, 30.0)
                        .fill(oklch(0.42, 0.03, 255.0))
                        .on_any_press(move |_: &mut PopupContext, _, ev, _| {
                            kinds.borrow_mut().push(ev.pointer_kind());
                        })
                        .on_press(sender.on_press("cut"))
                        .child(text("Cut")),
                )
        })
        .into_handle()
        .expect("open_interactive");

    push_ev(
        &shared,
        BackendEvent::Configured {
            id: popup.id(),
            serial: 1,
            rect: PopupAnchorRect::new(0.0, 0.0, 200.0, 100.0),
        },
    );
    push_ev(
        &shared,
        BackendEvent::PreferredFractionalScale {
            id: popup.id(),
            scale_factor: 1.25,
        },
    );
    let _ = host.poll_events();

    // Tap inside "Cut" at logical (80, 35) — three separate taps like the issue repro.
    for i in 0..3u32 {
        push_tap(&shared, popup.id(), 1, 10 + i * 2, 100 + u64::from(i), 80.0, 35.0);
        let _ = host.poll_events();
    }
    assert_eq!(
        host.drain_actions(),
        vec![
            PopupAction::new(popup.id(), "cut"),
            PopupAction::new(popup.id(), "cut"),
            PopupAction::new(popup.id(), "cut"),
        ]
    );
    assert_eq!(
        seen_kinds.borrow().as_slice(),
        &[PointerKind::Touch, PointerKind::Touch, PointerKind::Touch]
    );
    assert!(!host.content_touching(popup.id()));
}

#[test]
fn touch_cancel_aborts_press_without_activating_button() {
    let (mut host, shared) = host_with_mock();
    let presses = Rc::new(Cell::new(0u32));
    let press_cb = Rc::clone(&presses);

    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), move |_| {
            let p = Rc::clone(&press_cb);
            el().w_full().h_full().child(
                el().key("item")
                    .size(160.0, 40.0)
                    .on_press(move |_: &mut PopupContext| p.set(p.get() + 1)),
            )
        })
        .into_handle()
        .expect("open_interactive");

    map_popup(
        &mut host,
        &shared,
        popup.id(),
        PopupAnchorRect::new(0.0, 0.0, 160.0, 80.0),
        1,
    );

    push_ev(
        &shared,
        BackendEvent::Touch {
            id: popup.id(),
            seat: 1,
            serial: 20,
            touch_id: 7,
            phase: TouchPhase::Started,
            x: 40.0,
            y: 20.0,
        },
    );
    let _ = host.poll_events();
    assert!(host.content_touching(popup.id()));

    push_ev(
        &shared,
        BackendEvent::Touch {
            id: popup.id(),
            seat: 1,
            serial: 0,
            touch_id: 7,
            phase: TouchPhase::Cancelled,
            x: 40.0,
            y: 20.0,
        },
    );
    let _ = host.poll_events();
    assert!(!host.content_touching(popup.id()));
    assert_eq!(presses.get(), 0);
}

#[test]
fn touch_down_on_ancestor_records_touch_serial_and_unwinds_child_submenu() {
    let (mut host, shared) = host_with_mock();
    host.record_input_serial(1, 5, PopupInputKind::Touch);

    let root = host
        .open_interactive(
            &PopupSpec::new(sample_placement()).grab(PopupGrabPolicy::RequireGrab),
            |ctx| {
                let sender = ctx.sender();
                el().w_full().h_full().child(
                    el().key("root-row")
                        .size(180.0, 40.0)
                        .on_press(sender.on_press("root-row")),
                )
            },
        )
        .into_handle()
        .expect("root grabbed popup");
    map_popup(
        &mut host,
        &shared,
        root.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );

    let child = host
        .open(
            &PopupSpec::nested(root.id(), sample_placement())
                .grab(PopupGrabPolicy::RequireGrab),
        )
        .into_handle()
        .expect("child grabbed popup");
    map_popup(
        &mut host,
        &shared,
        child.id(),
        PopupAnchorRect::new(180.0, 0.0, 160.0, 80.0),
        2,
    );

    // Tap on the root popup unwinds the child submenu, fires root-row, and records a fresh Touch serial.
    push_tap(&shared, root.id(), 1, 77, 42, 50.0, 20.0);
    let notes = host.poll_events();
    assert!(notes.iter().any(|n| matches!(
        n,
        PopupNotification::Dismissed {
            id,
            reason: PopupDismissReason::OutsideClick
        } if *id == child.id()
    )));
    assert_eq!(host.state(child.id()), None);
    assert!(host.state(root.id()).is_some_and(PopupState::is_mapped));
    assert_eq!(
        host.drain_actions(),
        vec![PopupAction::new(root.id(), "root-row")]
    );
    let latest = host.latest_serial().expect("touch serial recorded");
    assert_eq!(latest.seat(), 1);
    assert_eq!(latest.serial(), 77);
    assert_eq!(latest.kind(), PopupInputKind::Touch);
}

#[test]
fn touch_pan_scrolls_scrollable_popup_content() {
    let (mut host, shared) = host_with_mock();
    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), |_| {
            let mut list = col().w_full();
            for i in 0..12 {
                list = list.child(el().key(format!("row-{i}")).size(180.0, 30.0));
            }
            col().key("menu-scroll")
                .size(180.0, 120.0)
                .scroll(ScrollSpec::default())
                .child(list)
        })
        .into_handle()
        .expect("open_interactive");

    map_popup(
        &mut host,
        &shared,
        popup.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );

    assert_eq!(host.content_scroll_offset_f64(popup.id(), "menu-scroll"), Some((0.0, 0.0)));
    push_ev(
        &shared,
        BackendEvent::Touch {
            id: popup.id(),
            seat: 1,
            serial: 30,
            touch_id: 9,
            phase: TouchPhase::Started,
            x: 90.0,
            y: 100.0,
        },
    );
    push_ev(
        &shared,
        BackendEvent::Touch {
            id: popup.id(),
            seat: 1,
            serial: 0,
            touch_id: 9,
            phase: TouchPhase::Moved,
            x: 90.0,
            y: 80.0,
        },
    );
    push_ev(
        &shared,
        BackendEvent::Touch {
            id: popup.id(),
            seat: 1,
            serial: 0,
            touch_id: 9,
            phase: TouchPhase::Moved,
            x: 90.0,
            y: 40.0,
        },
    );
    push_ev(
        &shared,
        BackendEvent::Touch {
            id: popup.id(),
            seat: 1,
            serial: 31,
            touch_id: 9,
            phase: TouchPhase::Ended,
            x: 90.0,
            y: 40.0,
        },
    );
    let _ = host.poll_events();
    let (_, sy) = host
        .content_scroll_offset_f64(popup.id(), "menu-scroll")
        .expect("scroll offset");
    assert!(sy > 20.0, "expected touch pan to scroll popup content down, got {sy}");
}
