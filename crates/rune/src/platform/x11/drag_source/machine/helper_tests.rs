use super::*;

fn target(window: u32) -> TargetInfo {
    TargetInfo { window, proxy: window, version: 5 }
}

fn session_data(offered_ops: DragOperations) -> SessionData {
    SessionData {
        drag_id: 11,
        origin_window: 1,
        source_window: 2,
        timestamp: 3,
        offered_ops,
        within_app: false,
        offers: Vec::new(),
        max_direct_bytes: 1024,
        incr: Vec::new(),
    }
}

fn hover() -> TargetHover {
    TargetHover {
        target: target(7),
        waiting_status: false,
        in_flight_statuses: 0,
        accepted: false,
        accepted_action: XdndAction::None,
        last_sent_action: XdndAction::Move,
        last_sent_pos: (0, 0),
        suppress_rect: None,
        pending_move: None,
    }
}

#[test]
fn try_send_position_coalesces_while_a_status_is_outstanding() {
    let mut hover = hover();
    hover.waiting_status = true;
    let mut out = Vec::new();
    try_send_position(&mut hover, 2, 10, 20, 30, XdndAction::Copy, &mut out);
    assert!(out.is_empty(), "no position may be sent while a status is outstanding");
    assert_eq!(
        hover.pending_move,
        Some(PendingMove { root_x: 10, root_y: 20, timestamp: 30, action: XdndAction::Copy })
    );
    assert_eq!(hover.last_sent_action, XdndAction::Move, "the coalesced move is not sent yet");
}

#[test]
fn try_send_position_drops_only_a_repeat_inside_the_suppression_rect() {
    let mut hover = hover();
    hover.suppress_rect = Some([0, 0, 100, 100]);
    let mut out = Vec::new();
    try_send_position(&mut hover, 2, 50, 50, 30, XdndAction::Move, &mut out);
    assert!(out.is_empty(), "a repeated action inside the rect is suppressed");
    assert!(!hover.waiting_status);

    try_send_position(&mut hover, 2, 500, 500, 31, XdndAction::Move, &mut out);
    assert_eq!(
        out,
        vec![
            Effect::SendPosition {
                target: target(7),
                source_window: 2,
                root_x: 500,
                root_y: 500,
                timestamp: 31,
                action: XdndAction::Move,
            },
            Effect::ScheduleTimeout(STATUS_TIMEOUT),
            Effect::Flush,
        ]
    );
    assert!(hover.waiting_status);

    out.clear();
    hover.waiting_status = false;
    try_send_position(&mut hover, 2, 50, 50, 32, XdndAction::Copy, &mut out);
    assert_eq!(out.len(), 3, "a changed action is sent even inside the rect");
    assert_eq!(hover.last_sent_action, XdndAction::Copy);
}

#[test]
fn enter_dropped_sends_the_drop_and_asks_for_the_finish_window() {
    let mut state = State::Idle;
    let mut out = Vec::new();
    enter_dropped(&mut state, session_data(DragOperations::ALL), target(7), XdndAction::Copy, 99, &mut out);
    assert_eq!(
        out,
        vec![
            Effect::SendDrop { target: target(7), source_window: 2, timestamp: 99 },
            Effect::ScheduleTimeout(DROP_FINISH_TIMEOUT),
            Effect::Flush,
        ]
    );
    assert!(matches!(state, State::Dropped(_)));

    let mut state = State::Idle;
    let mut out = Vec::new();
    enter_dropped(
        &mut state,
        session_data(DragOperations::ALL.with(DragOperation::Ask)),
        target(7),
        XdndAction::Copy,
        100,
        &mut out,
    );
    assert!(
        out.contains(&Effect::ScheduleTimeout(ASK_FINISH_TIMEOUT)),
        "an offered Ask action opens the longer finish window"
    );
}

#[test]
fn cancel_to_completes_once_and_flushes_only_when_live() {
    let mut state = State::Dragging(DraggingSession {
        data: session_data(DragOperations::COPY),
        hover: None,
    });
    let mut out = Vec::new();
    cancel_to(&mut state, 11, DragOutcome::Cancelled, false, &mut out);
    assert_eq!(out, vec![Effect::Complete { drag_id: 11, outcome: DragOutcome::Cancelled }]);
    assert!(state.is_idle());

    let mut out = Vec::new();
    cancel_to(&mut state, 11, DragOutcome::Copied, true, &mut out);
    assert_eq!(
        out,
        vec![
            Effect::Complete { drag_id: 11, outcome: DragOutcome::Copied },
            Effect::Flush,
        ]
    );
}

#[test]
fn cancel_active_releases_the_grab_and_the_hovered_target_first() {
    let mut state = State::Dragging(DraggingSession {
        data: session_data(DragOperations::COPY),
        hover: Some(hover()),
    });
    let mut out = Vec::new();
    cancel_active(&mut state, DragOutcome::Escaped, true, &mut out);
    assert_eq!(
        out,
        vec![
            Effect::UngrabAndHideIcon,
            Effect::SendLeave { target: target(7), source_window: 2 },
            Effect::Complete { drag_id: 11, outcome: DragOutcome::Escaped },
            Effect::Flush,
        ]
    );
    assert!(state.is_idle());
}
