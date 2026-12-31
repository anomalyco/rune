//! Unit tests for routing `BackendEvent::Touch` into a native popup's retained `Runtime`.

use std::cell::Cell;
use std::time::Duration;

use crate::{Cx, El, TouchPhase, Tx, el, text};

use super::*;

struct CutState {
    presses: Rc<Cell<u32>>,
}

fn cut_view(_: &CutState, _: &mut Cx<CutState>) -> El {
    el().w_full().h_full().child(
        el().key("Cut")
            .role("button")
            .absolute(20.0, 20.0)
            .size(120.0, 30.0)
            .child(text("Cut"))
            .on_press(|s: &mut CutState, _: &mut Tx| {
                s.presses.set(s.presses.get() + 1);
            }),
    )
}

fn push_touch(
    shared: &Rc<RefCell<MockShared>>,
    id: PopupId,
    touch_id: u64,
    serial: u32,
    phase: TouchPhase,
    x: f32,
    y: f32,
) {
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Touch {
            id,
            touch_id,
            seat: 3,
            serial,
            phase,
            x,
            y,
        });
}

#[test]
fn touch_taps_activate_popup_button_and_cancel_does_not() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    let presses = Rc::new(Cell::new(0u32));
    let presses_init = Rc::clone(&presses);

    let popup = host
        .open_stateful(
            &PopupSpec::new(PopupPlacement::at_point(20.0, 70.0, (200.0, 100.0))),
            move |_| CutState {
                presses: presses_init,
            },
            cut_view,
        )
        .into_handle()
        .expect("open_stateful");
    map_popup(
        &mut host,
        &shared,
        popup.id(),
        PopupAnchorRect::new(20.0, 70.0, 200.0, 100.0),
        1,
    );

    // Three taps inside "Cut" (20..140, 20..50) each fire `on_press` and record touch serials.
    for i in 0..3u32 {
        let serial = 100 + i * 2;
        push_touch(&shared, popup.id(), 1, serial, TouchPhase::Started, 60.0, 35.0);
        let _ = host.poll_events();
        clock.set(clock.get() + Duration::from_millis(20));
        push_touch(&shared, popup.id(), 1, serial + 1, TouchPhase::Ended, 60.0, 35.0);
        let _ = host.poll_events();
        clock.set(clock.get() + Duration::from_millis(20));
    }
    assert_eq!(presses.get(), 3);
    let latest = host.latest_serial().expect("touch serial recorded");
    assert_eq!(latest.seat(), 3);
    assert_eq!(latest.serial(), 104);
    assert_eq!(latest.kind(), PopupInputKind::Touch);

    // A cancelled touch must not activate `on_press`, and a following tap still succeeds.
    push_touch(&shared, popup.id(), 2, 200, TouchPhase::Started, 60.0, 35.0);
    let _ = host.poll_events();
    clock.set(clock.get() + Duration::from_millis(20));
    push_touch(&shared, popup.id(), 2, 0, TouchPhase::Cancelled, 60.0, 35.0);
    let _ = host.poll_events();
    assert_eq!(presses.get(), 3);

    clock.set(clock.get() + Duration::from_millis(20));
    push_touch(&shared, popup.id(), 3, 202, TouchPhase::Started, 60.0, 35.0);
    let _ = host.poll_events();
    clock.set(clock.get() + Duration::from_millis(20));
    push_touch(&shared, popup.id(), 3, 203, TouchPhase::Ended, 60.0, 35.0);
    let _ = host.poll_events();
    assert_eq!(presses.get(), 4);
}

#[test]
fn touch_start_on_ancestor_dismisses_outside_click_child_popup() {
    let (mut host, shared) = host_with_mock();
    let root = host
        .open_stateful(
            &PopupSpec::new(PopupPlacement::at_point(0.0, 0.0, (200.0, 100.0))),
            |_| CutState {
                presses: Rc::new(Cell::new(0)),
            },
            cut_view,
        )
        .into_handle()
        .expect("root popup");
    map_popup(
        &mut host,
        &shared,
        root.id(),
        PopupAnchorRect::new(0.0, 0.0, 200.0, 100.0),
        1,
    );

    let child = host
        .open(&PopupSpec::nested(
            root.id(),
            PopupPlacement::at_point(200.0, 0.0, (120.0, 80.0)),
        ))
        .into_handle()
        .expect("child popup");
    map_popup(
        &mut host,
        &shared,
        child.id(),
        PopupAnchorRect::new(200.0, 0.0, 120.0, 80.0),
        2,
    );

    push_touch(&shared, root.id(), 1, 300, TouchPhase::Started, 60.0, 35.0);
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: child.id(),
        reason: PopupDismissReason::OutsideClick,
    }));
    assert!(host.state(root.id()).is_some_and(PopupState::is_open));
}
