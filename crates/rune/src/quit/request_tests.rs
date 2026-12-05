use super::*;

fn effects(e: Effects<RequestEffect>) -> Vec<RequestEffect> {
    e.into_iter().collect()
}

#[test]
fn no_hooks_or_already_quitting_returns_now_and_stays_idle() {
    let mut s = RequestState::Idle;
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: false, quitting: false, reason: QuitReason::User })),
        vec![RequestEffect::ReturnNow],
    );
    assert_eq!(s, RequestState::Idle);
    assert_eq!(s.pending_reason(), None);

    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: true, reason: QuitReason::SessionEnd })),
        vec![RequestEffect::ReturnNow],
    );
    assert_eq!(s, RequestState::Idle);
    assert_eq!(s.pending_reason(), None);
}

#[test]
fn clean_quit_preserves_session_end_reason_and_replies_yes_exactly_once() {
    let mut s = RequestState::Idle;
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd })),
        vec![RequestEffect::WakeAndReturnLater],
    );
    assert_eq!(s, RequestState::Asking { reason: QuitReason::SessionEnd });
    assert_eq!(s.pending_reason(), Some(QuitReason::SessionEnd));

    assert_eq!(
        effects(step(&mut s, RequestEvent::Decided { allow: true })),
        vec![RequestEffect::ScheduleReply],
    );
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Allow(QuitReason::SessionEnd) });
    assert_eq!(s.pending_reason(), Some(QuitReason::SessionEnd));

    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Allow(QuitReason::SessionEnd) }],
    );
    assert_eq!(s, RequestState::Idle);
    assert_eq!(s.pending_reason(), None);

    // A stale flush after replying changes nothing.
    assert!(effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })).is_empty());
    assert_eq!(s, RequestState::Idle);
}

#[test]
fn defer_clears_pending_reason_immediately_replies_no_and_allows_second_request() {
    let mut s = RequestState::Idle;
    // First OS quit (SessionEnd) -> Defer -> pending_reason clears immediately -> reply(NO) -> Idle.
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd })),
        vec![RequestEffect::WakeAndReturnLater],
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::SessionEnd));
    assert_eq!(
        effects(step(&mut s, RequestEvent::Decided { allow: false })),
        vec![RequestEffect::ScheduleReply],
    );
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Defer });
    assert_eq!(s.pending_reason(), None, "deferred quit must immediately clear pending_reason");
    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Defer }],
    );
    assert_eq!(s, RequestState::Idle);

    // Second OS quit (User) -> Defer again.
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![RequestEffect::WakeAndReturnLater],
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::User));
    assert_eq!(
        effects(step(&mut s, RequestEvent::Decided { allow: false })),
        vec![RequestEffect::ScheduleReply],
    );
    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Defer }],
    );
    assert_eq!(s, RequestState::Idle);

    // Later programmatic quit while Idle does not suppress exit or schedule a native reply.
    assert!(effects(step(&mut s, RequestEvent::ProgrammaticQuit)).is_empty());
    assert_eq!(s, RequestState::Idle);
}

#[test]
fn duplicate_os_quit_while_pending_coalesces_and_upgrades_reason_to_session_end() {
    let mut s = RequestState::Idle;
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![RequestEffect::WakeAndReturnLater],
    );
    // Duplicate SessionEnd while Asking upgrades reason without double-waking.
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd })),
        vec![RequestEffect::ReturnLater],
    );
    assert_eq!(s, RequestState::Asking { reason: QuitReason::SessionEnd });

    // Duplicate while ReplyQueued(Defer).
    assert_eq!(
        effects(step(&mut s, RequestEvent::Decided { allow: false })),
        vec![RequestEffect::ScheduleReply],
    );
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![RequestEffect::ReturnLater],
    );
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Defer });

    // Duplicate while WaitingForIdle(Defer).
    assert!(effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Handling })).is_empty());
    assert_eq!(s, RequestState::WaitingForIdle { decision: ReplyDecision::Defer });
    assert_eq!(
        effects(step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![RequestEffect::ReturnLater],
    );
    assert_eq!(s, RequestState::WaitingForIdle { decision: ReplyDecision::Defer });
}

#[test]
fn flush_while_handling_defers_until_outermost_handling_drops_and_replies_once() {
    let mut s = RequestState::Idle;
    let _ = step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User });
    let _ = step(&mut s, RequestEvent::Decided { allow: true });

    // Block fires while winit handler is active: transitions to WaitingForIdle without replying.
    assert!(effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Handling })).is_empty());
    assert_eq!(s, RequestState::WaitingForIdle { decision: ReplyDecision::Allow(QuitReason::User) });

    // A stale flush while WaitingForIdle changes nothing.
    assert!(effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })).is_empty());
    assert_eq!(s, RequestState::WaitingForIdle { decision: ReplyDecision::Allow(QuitReason::User) });

    // Outermost Handling guard drops -> re-schedules common-mode block.
    assert_eq!(
        effects(step(&mut s, RequestEvent::LoopIdle)),
        vec![RequestEffect::ScheduleReply],
    );
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Allow(QuitReason::User) });

    // Second LoopIdle while already ReplyQueued does not double-schedule.
    assert!(effects(step(&mut s, RequestEvent::LoopIdle)).is_empty());

    // Now block runs while Idle -> replies YES once with preserved reason.
    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Allow(QuitReason::User) }],
    );
    assert_eq!(s, RequestState::Idle);
}

#[test]
fn programmatic_quit_overrides_asking_reply_queued_and_waiting_for_idle() {
    // 1. Tx::quit() called inside on_quit_request (while Asking with SessionEnd), before Decided(false).
    let mut s = RequestState::Idle;
    let _ = step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd });
    assert_eq!(
        effects(step(&mut s, RequestEvent::ProgrammaticQuit)),
        vec![RequestEffect::ScheduleReply, RequestEffect::SuppressExit],
    );
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Allow(QuitReason::SessionEnd) });
    // Subsequent Decided(false) from the hook returning Defer cannot downgrade or double-schedule.
    assert!(effects(step(&mut s, RequestEvent::Decided { allow: false })).is_empty());
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Allow(QuitReason::SessionEnd) });
    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Allow(QuitReason::SessionEnd) }],
    );
    assert_eq!(s, RequestState::Idle);

    // 2. ProgrammaticQuit while ReplyQueued(Defer) upgrades to Allow(User) (not stale SessionEnd).
    let _ = step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd });
    let _ = step(&mut s, RequestEvent::Decided { allow: false });
    assert_eq!(
        effects(step(&mut s, RequestEvent::ProgrammaticQuit)),
        vec![RequestEffect::SuppressExit],
    );
    assert_eq!(s, RequestState::ReplyQueued { decision: ReplyDecision::Allow(QuitReason::User) });
    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Allow(QuitReason::User) }],
    );
    assert_eq!(s, RequestState::Idle);

    // 3. ProgrammaticQuit while WaitingForIdle(Defer) upgrades to Allow(User).
    let _ = step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User });
    let _ = step(&mut s, RequestEvent::Decided { allow: false });
    let _ = step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Handling });
    assert_eq!(
        effects(step(&mut s, RequestEvent::ProgrammaticQuit)),
        vec![RequestEffect::SuppressExit],
    );
    assert_eq!(s, RequestState::WaitingForIdle { decision: ReplyDecision::Allow(QuitReason::User) });
    assert_eq!(
        effects(step(&mut s, RequestEvent::LoopIdle)),
        vec![RequestEffect::ScheduleReply],
    );
    assert_eq!(
        effects(step(&mut s, RequestEvent::FlushReply { loop_state: Loop::Idle })),
        vec![RequestEffect::SendReply { decision: ReplyDecision::Allow(QuitReason::User) }],
    );
    assert_eq!(s, RequestState::Idle);
}

#[test]
fn wake_failed_falls_back_to_terminate_now_and_resets_to_idle() {
    let mut s = RequestState::Idle;
    let _ = step(&mut s, RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd });
    assert_eq!(s, RequestState::Asking { reason: QuitReason::SessionEnd });
    assert_eq!(
        effects(step(&mut s, RequestEvent::WakeFailed)),
        vec![RequestEffect::ReturnNow],
    );
    assert_eq!(s, RequestState::Idle);
    assert_eq!(s.pending_reason(), None);
    // WakeFailed in Idle is a no-op.
    assert!(effects(step(&mut s, RequestEvent::WakeFailed)).is_empty());
}

#[test]
fn step_with_cleanup_wakes_only_on_interactive_quit_when_only_cleanup_hooks_exist() {
    let mut s = RequestState::Idle;
    // SessionEnd with only cleanup hooks (no on_quit_request) returns ReturnNow immediately.
    assert_eq!(
        effects(step_with_cleanup(
            &mut s,
            RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd },
            false,
            true,
            false,
        )),
        vec![RequestEffect::ReturnNow],
    );
    assert_eq!(s, RequestState::Idle);

    // Interactive User quit with only cleanup hooks wakes loop and returns NSTerminateLater.
    assert_eq!(
        effects(step_with_cleanup(
            &mut s,
            RequestEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User },
            false,
            true,
            false,
        )),
        vec![RequestEffect::WakeAndReturnLater],
    );
    assert_eq!(s, RequestState::Asking { reason: QuitReason::User });
}

#[test]
fn step_with_cleanup_coalesces_duplicate_interactive_quit_and_lets_session_end_interrupt() {
    // 1. Duplicate interactive Cmd+Q during active cleanup wakes loop to reply NO instead of terminating now.
    let mut s = RequestState::Idle;
    assert_eq!(
        effects(step_with_cleanup(
            &mut s,
            RequestEvent::OsQuitRequested { has_hooks: true, quitting: true, reason: QuitReason::User },
            false,
            true,
            true,
        )),
        vec![RequestEffect::WakeAndReturnLater],
    );
    assert_eq!(s, RequestState::Asking { reason: QuitReason::User });

    // 2. SessionEnd while Idle during active cleanup returns ReturnNow immediately.
    let mut s2 = RequestState::Idle;
    assert_eq!(
        effects(step_with_cleanup(
            &mut s2,
            RequestEvent::OsQuitRequested { has_hooks: true, quitting: true, reason: QuitReason::SessionEnd },
            false,
            true,
            true,
        )),
        vec![RequestEffect::ReturnNow],
    );
    assert_eq!(s2, RequestState::Idle);

    // 3. SessionEnd while a Defer reply is queued during active cleanup upgrades it to Allow(SessionEnd).
    let mut s3 = RequestState::ReplyQueued { decision: ReplyDecision::Defer };
    assert_eq!(
        effects(step_with_cleanup(
            &mut s3,
            RequestEvent::OsQuitRequested { has_hooks: true, quitting: true, reason: QuitReason::SessionEnd },
            false,
            true,
            true,
        )),
        vec![RequestEffect::ReturnLater],
    );
    assert_eq!(s3, RequestState::ReplyQueued { decision: ReplyDecision::Allow(QuitReason::SessionEnd) });
}
