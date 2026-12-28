use super::lifecycle::{TurnCleanupHostFlags, needs_turn_cleanup};
use super::{
    DeviceEventListenEffect, DeviceEventListenEvent, DeviceEventListenState,
    HoverCoalesceEffect, HoverCoalesceEvent, HoverCoalesceState, PendingDisplayTicks,
    PendingHover, step_device_event_listen, step_hover_coalesce,
};

#[test]
fn pending_display_ticks_deduplicate_per_slot_and_preserve_order() {
    let mut q = PendingDisplayTicks::default();
    assert!(q.take().is_empty());
    q.push(2);
    q.push(0);
    q.push(2);
    q.push(1);
    q.push(0);
    assert_eq!(q.take(), vec![2, 0, 1]);
    assert!(q.take().is_empty(), "take drains the queue");

    q.push(3);
    q.clear();
    assert!(q.take().is_empty(), "clear discards pending ticks");
}

#[test]
fn hover_coalesce_overwrites_same_window_and_flushes_before_other_events() {
    let mut state: HoverCoalesceState<u32, (i32, i32), u64> = HoverCoalesceState::default();
    let hover = |slot, window, position, arrived_at| PendingHover { slot, window, position, arrived_at };

    // Consecutive pure-hover moves on the same window overwrite in place, keeping latest arrival timestamp.
    assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (1, 2), 100))).is_empty());
    assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (3, 4), 101))).is_empty());
    assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (5, 6), 102))).is_empty());

    // Flushing before a click, wheel, leave, or about_to_wait dispatches only the latest move and timestamp.
    let flushed: Vec<_> = step_hover_coalesce(&mut state, HoverCoalesceEvent::Flush).into_iter().collect();
    assert_eq!(flushed, vec![HoverCoalesceEffect::Dispatch(hover(0, 10, (5, 6), 102))]);
    assert_eq!(state, HoverCoalesceState::Idle);
    assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::Flush).is_empty());

    // Moving onto a second window flushes the first window's pending hover in order.
    assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(0, 10, (7, 8), 200))).is_empty());
    let switched: Vec<_> = step_hover_coalesce(&mut state, HoverCoalesceEvent::PureHover(hover(1, 20, (9, 10), 201)))
        .into_iter()
        .collect();
    assert_eq!(switched, vec![HoverCoalesceEffect::Dispatch(hover(0, 10, (7, 8), 200))]);
    assert_eq!(state, HoverCoalesceState::Pending(hover(1, 20, (9, 10), 201)));

    // Discarding on exit drops pending hover without dispatching.
    assert!(step_hover_coalesce(&mut state, HoverCoalesceEvent::Discard).is_empty());
    assert_eq!(state, HoverCoalesceState::Idle);
}

#[test]
fn device_event_listen_transitions_only_when_raw_motion_demand_changes() {
    use winit::event_loop::DeviceEvents;

    let mut state = DeviceEventListenState::default();
    let eff: Vec<_> = step_device_event_listen(
        &mut state,
        DeviceEventListenEvent::Sync { wants_raw_motion: false },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![DeviceEventListenEffect::Set(DeviceEvents::Never)]);
    assert!(
        step_device_event_listen(
            &mut state,
            DeviceEventListenEvent::Sync { wants_raw_motion: false },
        )
        .is_empty(),
        "steady false must not re-register OS raw input",
    );

    let eff: Vec<_> = step_device_event_listen(
        &mut state,
        DeviceEventListenEvent::Sync { wants_raw_motion: true },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![DeviceEventListenEffect::Set(DeviceEvents::WhenFocused)]);
    assert!(
        step_device_event_listen(
            &mut state,
            DeviceEventListenEvent::Sync { wants_raw_motion: true },
        )
        .is_empty(),
        "steady true must not re-register OS raw input",
    );

    let eff: Vec<_> = step_device_event_listen(
        &mut state,
        DeviceEventListenEvent::Sync { wants_raw_motion: false },
    )
    .into_iter()
    .collect();
    assert_eq!(eff, vec![DeviceEventListenEffect::Set(DeviceEvents::Never)]);

    assert!(step_device_event_listen(&mut state, DeviceEventListenEvent::Reset).is_empty());
    assert_eq!(state, DeviceEventListenState::Unknown);
}

#[test]
fn needs_turn_cleanup_reconciles_pending_shared_and_opened_windows_before_waiting() {
    let idle = TurnCleanupHostFlags::default();
    assert!(!needs_turn_cleanup([], false, false, false));
    assert!(!needs_turn_cleanup([idle, idle], false, false, false));

    assert!(needs_turn_cleanup([idle], true, false, false), "open_window queue must trigger cleanup");
    assert!(
        needs_turn_cleanup(
            [idle, TurnCleanupHostFlags { pending_shared_windows: true, ..idle }],
            false,
            false,
            false,
        ),
        "pending shared windows must trigger cleanup before ControlFlow::Wait",
    );
    assert!(needs_turn_cleanup([TurnCleanupHostFlags { finished: true, ..idle }], false, false, false));
    assert!(needs_turn_cleanup([TurnCleanupHostFlags { pending_overlays: true, ..idle }], false, false, false));
    assert!(needs_turn_cleanup([TurnCleanupHostFlags { pending_window_txs: true, ..idle }], false, false, false));
    assert!(needs_turn_cleanup([TurnCleanupHostFlags { pending_focus_window: true, ..idle }], false, false, false));
    assert!(needs_turn_cleanup([idle], false, true, false));
    assert!(needs_turn_cleanup([idle], false, false, true));
}

#[test]
fn display_tick_dispatches_inline_during_win32_size_move_and_defers_otherwise() {
    use std::cell::Cell;
    use std::rc::Rc;

    use winit::event::WindowEvent;
    use winit::event_loop::ActiveEventLoop;
    use winit::window::WindowId;

    use super::super::{AnyHost, WakeEvent};
    use super::{DisplayTickRoute, clear_pending_hover, dispatch_or_defer_display_tick};

    struct SizeMoveHost {
        in_size_move: Rc<Cell<bool>>,
    }

    impl AnyHost for SizeMoveHost {
        fn resumed(&mut self, _: &ActiveEventLoop) {}
        fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
        fn owns(&self, _: WindowId) -> bool { false }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        fn is_in_win32_size_move(&self) -> bool { self.in_size_move.get() }
    }

    fn send(
        hosts: &mut [Option<Box<dyn AnyHost>>],
        slot: usize,
        deferred: &mut PendingDisplayTicks,
        inline_slots: &mut Vec<usize>,
    ) -> DisplayTickRoute {
        dispatch_or_defer_display_tick(
            hosts,
            slot,
            |s| deferred.push(s),
            |host| {
                assert!(host.is_in_win32_size_move());
                inline_slots.push(slot);
            },
        )
    }

    clear_pending_hover();
    let dragging = Rc::new(Cell::new(true));
    let idle = Rc::new(Cell::new(false));
    let mut hosts: Vec<Option<Box<dyn AnyHost>>> = vec![
        Some(Box::new(SizeMoveHost { in_size_move: Rc::clone(&dragging) })),
        Some(Box::new(SizeMoveHost { in_size_move: Rc::clone(&idle) })),
        None,
    ];
    let mut deferred = PendingDisplayTicks::default();
    let mut inline_slots = Vec::new();

    // Host 0 is inside WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE: dispatch inline rather than deferring.
    assert_eq!(send(&mut hosts, 0, &mut deferred, &mut inline_slots), DisplayTickRoute::Inline);
    assert_eq!(inline_slots, vec![0]);
    assert!(deferred.take().is_empty());

    // Host 1 is outside the modal loop: defer and deduplicate until about_to_wait.
    assert_eq!(send(&mut hosts, 1, &mut deferred, &mut inline_slots), DisplayTickRoute::Defer);
    assert_eq!(send(&mut hosts, 1, &mut deferred, &mut inline_slots), DisplayTickRoute::Defer);
    assert_eq!(inline_slots, vec![0]);
    assert_eq!(deferred.take(), vec![1]);

    // Empty and out-of-bounds slots defer safely without invoking dispatch.
    assert_eq!(send(&mut hosts, 2, &mut deferred, &mut inline_slots), DisplayTickRoute::Defer);
    assert_eq!(send(&mut hosts, 9, &mut deferred, &mut inline_slots), DisplayTickRoute::Defer);
    assert_eq!(inline_slots, vec![0]);
    assert_eq!(deferred.take(), vec![2, 9]);

    // Once host 0 leaves the modal loop, ticks resume deferring to about_to_wait.
    dragging.set(false);
    assert_eq!(send(&mut hosts, 0, &mut deferred, &mut inline_slots), DisplayTickRoute::Defer);
    assert_eq!(inline_slots, vec![0]);
    assert_eq!(deferred.take(), vec![0]);
}
