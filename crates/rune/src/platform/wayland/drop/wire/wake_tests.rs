use std::os::unix::net::UnixStream;
use std::sync::{Arc, mpsc};

use rune_core::linux_wayland::Connection;

use super::super::app_drag::{AppDragStep, Event as AdEvent};
use super::{
    CONTROLLERS, Controller, QueueState, WakePool, has_pending_wayland_events, needs_wayland_wake,
};
use crate::app_drag::alloc_drag_id;
use crate::window::{FileStep, wayland_wake};

fn make_controller(display_ptr: usize) -> std::io::Result<(Controller, UnixStream)> {
    let (client, server) = UnixStream::pair()?;
    let conn = Connection::from_socket(client).expect("socket connection");
    let queue = conn.new_event_queue::<QueueState>();
    let (reply_tx, reply_rx) = mpsc::channel();
    let state = QueueState::new(reply_tx, WakePool::default());
    let ctrl = Controller {
        display_ptr,
        conn,
        globals: None,
        queue,
        state,
        reply_rx,
        clipboard_holds: Vec::new(),
        clipboard_token: 1 << 63,
        clipboard_rx: None,
        display_clipboard: false,
        clipboard_serial: None,
        dead: false,
    };
    Ok((ctrl, server))
}

#[test]
fn dead_controller_with_pending_app_drag_end_or_file_step_still_reports_pending_events()
-> std::io::Result<()> {
    const DISPLAY_PTR: usize = 0xdead_0001;
    let (mut ctrl, _server) = make_controller(DISPLAY_PTR)?;
    let token = ctrl.register(10, Arc::new(|| {}));
    assert!(ctrl.needs_wayland_wake());
    assert!(!ctrl.has_pending_wayland_events());

    let drag_id = alloc_drag_id();
    ctrl.state.step_app_drag(AdEvent::Start {
        drag_id,
        mime: "application/x-rune-app-drag-test".into(),
        seat: 1,
        origin_surface: 10,
        origin_token: token,
        serial: 7,
        manager_version: 3,
    });
    assert!(ctrl.state.app_drag.is_active());

    // Mid-turn display loss marks the controller dead and queues terminal AppDragStep::End.
    ctrl.mark_dead_and_abandon_clipboard(true);
    ctrl.state.on_app_drag_display_lost();
    assert!(ctrl.is_dead());
    assert!(!ctrl.needs_wayland_wake());
    assert!(
        ctrl.has_pending_wayland_events(),
        "queued AppDragStep::End on dead controller must still report pending events",
    );

    CONTROLLERS.with(|map| {
        map.borrow_mut().insert(DISPLAY_PTR, ctrl);
    });
    assert!(!needs_wayland_wake());
    assert!(has_pending_wayland_events());

    // wayland_wake disarms wake_on_wayland_read while still sending one LayerPending wake to drain.
    let mut wake_state = wayland_wake::State::Watching;
    let effects: Vec<_> = wayland_wake::step(
        &mut wake_state,
        wayland_wake::Event::AboutToWait {
            wake_on_read: needs_wayland_wake(),
            has_pending_events: has_pending_wayland_events(),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        effects,
        vec![wayland_wake::Effect::SetWakeOnRead(false), wayland_wake::Effect::SendWake],
    );
    assert_eq!(wake_state, wayland_wake::State::Inactive);

    assert_eq!(
        super::app_drag::take_app_drag_for_display(DISPLAY_PTR, 10),
        vec![AppDragStep::End { drag_id, outside: false }],
    );
    assert!(!has_pending_wayland_events());

    // Pending FileStep on a dead controller must likewise keep has_pending_wayland_events() true.
    CONTROLLERS.with(|map| {
        let mut map = map.borrow_mut();
        let c = map.get_mut(&DISPLAY_PTR).expect("controller");
        assert!(c.state.windows.push(10, token, FileStep::Leave));
    });
    assert!(!needs_wayland_wake());
    assert!(
        has_pending_wayland_events(),
        "queued FileStep on dead controller must still report pending events",
    );
    assert_eq!(
        super::app_drag::take_file_steps_for_display(DISPLAY_PTR, 10),
        vec![FileStep::Leave],
    );
    assert!(!has_pending_wayland_events());

    CONTROLLERS.with(|map| {
        map.borrow_mut().remove(&DISPLAY_PTR);
    });
    Ok(())
}
