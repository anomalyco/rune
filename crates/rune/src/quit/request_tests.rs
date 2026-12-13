use crate::machine::Effects;

use super::*;

fn effects(e: Effects<ConsentEffect>) -> Vec<ConsentEffect> {
    e.into_iter().collect()
}

#[test]
fn no_hooks_or_already_quitting_returns_now_and_stays_idle() {
    let mut s = QuitConsentState::Idle;
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: false, quitting: false, reason: QuitReason::User })),
        vec![ConsentEffect::ReturnMacNow],
    );
    assert_eq!(s, QuitConsentState::Idle);
    assert_eq!(s.pending_reason(), None);

    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: true, reason: QuitReason::SessionEnd })),
        vec![ConsentEffect::ReturnMacNow],
    );
    assert_eq!(s, QuitConsentState::Idle);
    assert_eq!(s.pending_reason(), None);
}

#[test]
fn clean_mac_quit_preserves_session_end_reason_and_replies_yes_exactly_once() {
    let mut s = QuitConsentState::Idle;
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd })),
        vec![ConsentEffect::WakeAndReturnMacLater],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac: MacReply::Open,
        },
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::SessionEnd));

    assert_eq!(
        effects(step(&mut s, ConsentEvent::Decided { allow: true })),
        vec![ConsentEffect::ScheduleMacReply],
    );
    assert_eq!(
        s,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::Queued,
        },
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::SessionEnd));

    assert_eq!(
        effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })),
        vec![ConsentEffect::SendMacReply { decision: ReplyDecision::Allow(QuitReason::SessionEnd) }],
    );
    assert_eq!(s, QuitConsentState::Idle);
    assert_eq!(s.pending_reason(), None);

    // A stale flush after replying changes nothing.
    assert!(effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })).is_empty());
    assert_eq!(s, QuitConsentState::Idle);
}

#[test]
fn mac_defer_clears_pending_reason_replies_no_and_allows_second_request() {
    let mut s = QuitConsentState::Idle;
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd })),
        vec![ConsentEffect::WakeAndReturnMacLater],
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::SessionEnd));
    assert_eq!(
        effects(step(&mut s, ConsentEvent::Decided { allow: false })),
        vec![ConsentEffect::ScheduleMacReply],
    );
    assert_eq!(
        s,
        QuitConsentState::Deferred {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac_no: PendingMacNo::Queued,
        },
    );
    assert_eq!(s.pending_reason(), None, "deferred quit must immediately clear pending_reason");
    assert_eq!(
        effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })),
        vec![ConsentEffect::SendMacReply { decision: ReplyDecision::Defer }],
    );
    assert_eq!(
        s,
        QuitConsentState::Deferred {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac_no: PendingMacNo::None,
        },
    );

    // Cancel clears Deferred back to Idle, then a second OS quit (User) runs cleanly.
    assert!(effects(step(&mut s, ConsentEvent::CancelQuit)).is_empty());
    assert_eq!(s, QuitConsentState::Idle);

    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![ConsentEffect::WakeAndReturnMacLater],
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::User));
    assert_eq!(
        effects(step(&mut s, ConsentEvent::Decided { allow: false })),
        vec![ConsentEffect::ScheduleMacReply],
    );
    assert_eq!(
        effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })),
        vec![ConsentEffect::SendMacReply { decision: ReplyDecision::Defer }],
    );
}

#[test]
fn duplicate_os_quits_coalesce_and_promote_reason_without_extra_wakes() {
    let mut s = QuitConsentState::Idle;
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![ConsentEffect::WakeAndReturnMacLater],
    );
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd })),
        vec![ConsentEffect::ReturnMacLater],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac: MacReply::Open,
        },
    );

    let _ = step(&mut s, ConsentEvent::Decided { allow: false });
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User })),
        vec![ConsentEffect::ReturnMacLater],
    );
    assert!(effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Handling })).is_empty());
    assert_eq!(
        s,
        QuitConsentState::Deferred {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac_no: PendingMacNo::WaitingForIdle,
        },
    );
    assert_eq!(effects(step(&mut s, ConsentEvent::LoopIdle)), vec![ConsentEffect::ScheduleMacReply]);
    assert_eq!(
        effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })),
        vec![ConsentEffect::SendMacReply { decision: ReplyDecision::Defer }],
    );
}

#[test]
fn flush_during_handling_waits_for_loop_idle_then_reschedules_once() {
    let mut s = QuitConsentState::Idle;
    let _ = step(&mut s, ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User });
    let _ = step(&mut s, ConsentEvent::Decided { allow: true });

    assert!(effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Handling })).is_empty());
    assert_eq!(
        s,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::User),
            phase: MacFlushPhase::WaitingForIdle,
        },
    );
    assert!(effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })).is_empty());
    assert_eq!(effects(step(&mut s, ConsentEvent::LoopIdle)), vec![ConsentEffect::ScheduleMacReply]);
    assert!(effects(step(&mut s, ConsentEvent::LoopIdle)).is_empty());
    assert_eq!(
        effects(step(&mut s, ConsentEvent::FlushReply { loop_state: Loop::Idle })),
        vec![ConsentEffect::SendMacReply { decision: ReplyDecision::Allow(QuitReason::User) }],
    );
    assert_eq!(s, QuitConsentState::Idle);
}

#[test]
fn clean_update_handoff_approves_and_exits_with_update_reason_without_reasking() {
    // 1. With on_quit_request hooks registered: Asking -> Decided(true) -> HandoffApproved -> quit().
    let mut s = QuitConsentState::Idle;
    let tok = ConsentToken(7);
    assert_eq!(
        effects(step(
            &mut s,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::Update,
                action: ConsentAction::Handoff { token: tok },
            },
        )),
        vec![ConsentEffect::WakeLoop],
    );
    assert_eq!(s.pending_reason(), Some(QuitReason::Update));
    assert_eq!(
        effects(step(&mut s, ConsentEvent::Decided { allow: true })),
        vec![ConsentEffect::ResolveToken { token: tok, allow: true }],
    );
    assert_eq!(
        s,
        QuitConsentState::HandoffApproved {
            reason: QuitReason::Update,
            mac_no: PendingMacNo::None,
        },
    );
    // During normal rendering while updater prepares, quit_reason() is None.
    assert_eq!(s.pending_reason(), None);

    // Updater calls quit() -> carries QuitReason::Update directly into ExecuteAction with zero MacReply.
    assert_eq!(
        effects(step(&mut s, ConsentEvent::ProgrammaticQuit { after: After::Exit })),
        vec![ConsentEffect::ExecuteAction {
            reason: QuitReason::Update,
            action: ConsentAction::Exit,
        }],
    );
    assert_eq!(s, QuitConsentState::Idle);

    // 2. Without hooks: immediately transitions to HandoffApproved and resolves token(true).
    let tok2 = ConsentToken(8);
    assert_eq!(
        effects(step(
            &mut s,
            ConsentEvent::AppQuitRequested {
                has_hooks: false,
                quitting: false,
                reason: QuitReason::Update,
                action: ConsentAction::Handoff { token: tok2 },
            },
        )),
        vec![ConsentEffect::ResolveToken { token: tok2, allow: true }],
    );
    assert_eq!(
        s,
        QuitConsentState::HandoffApproved {
            reason: QuitReason::Update,
            mac_no: PendingMacNo::None,
        },
    );
    // Cancel from HandoffApproved returns cleanly to Idle without re-firing token.
    assert!(effects(step(&mut s, ConsentEvent::CancelQuit)).is_empty());
    assert_eq!(s, QuitConsentState::Idle);
}

#[test]
fn deferred_handoff_preserves_token_across_save_and_quit_chaining_and_cancels_cleanly() {
    let mut s = QuitConsentState::Idle;
    let tok = ConsentToken(42);
    let _ = step(
        &mut s,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
        },
    );
    // Window 2 defers: stay in Deferred, do NOT resolve token, pending_reason == None, no MacReply.
    assert!(effects(step(&mut s, ConsentEvent::Decided { allow: false })).is_empty());
    assert_eq!(
        s,
        QuitConsentState::Deferred {
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
            mac_no: PendingMacNo::None,
        },
    );
    assert_eq!(s.pending_reason(), None);

    // Window 2 saves & calls tx.request_quit() -> resumes Asking with Handoff & Update preserved.
    assert_eq!(
        effects(step(
            &mut s,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::User,
                action: ConsentAction::Exit,
            },
        )),
        vec![ConsentEffect::WakeLoop],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
            mac: MacReply::None,
        },
    );

    // Window 3 is also dirty -> defers again, still keeping token unresolved.
    assert!(effects(step(&mut s, ConsentEvent::Decided { allow: false })).is_empty());

    // Window 3 saves & calls tx.quit() (ProgrammaticQuit) -> resumes Asking with Handoff & SuppressExit.
    assert_eq!(
        effects(step(&mut s, ConsentEvent::ProgrammaticQuit { after: After::Exit })),
        vec![ConsentEffect::WakeLoop, ConsentEffect::SuppressExit],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
            mac: MacReply::None,
        },
    );

    // All windows now allow -> HandoffApproved + ResolveToken(true), zero MacReply.
    assert_eq!(
        effects(step(&mut s, ConsentEvent::Decided { allow: true })),
        vec![ConsentEffect::ResolveToken { token: tok, allow: true }],
    );
    assert_eq!(
        s,
        QuitConsentState::HandoffApproved {
            reason: QuitReason::Update,
            mac_no: PendingMacNo::None,
        },
    );

    // Cancel path from Deferred fires ResolveToken(false) and returns to Idle.
    let mut s2 = QuitConsentState::Idle;
    let tok_cancel = ConsentToken(99);
    let _ = step(
        &mut s2,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok_cancel },
        },
    );
    let _ = step(&mut s2, ConsentEvent::Decided { allow: false });
    assert_eq!(
        effects(step(&mut s2, ConsentEvent::CancelQuit)),
        vec![ConsentEffect::ResolveToken { token: tok_cancel, allow: false }],
    );
    assert_eq!(s2, QuitConsentState::Idle);
}

#[test]
fn deferred_relaunch_upgrades_plain_quit_and_request_quit_into_relaunch() {
    let mut s = QuitConsentState::Idle;
    assert_eq!(
        effects(step(
            &mut s,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::User,
                action: ConsentAction::Relaunch,
            },
        )),
        vec![ConsentEffect::WakeLoop],
    );
    assert!(effects(step(&mut s, ConsentEvent::Decided { allow: false })).is_empty());

    // Resuming with tx.request_quit() keeps ConsentAction::Relaunch.
    assert_eq!(
        effects(step(
            &mut s,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::User,
                action: ConsentAction::Exit,
            },
        )),
        vec![ConsentEffect::WakeLoop],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::User,
            action: ConsentAction::Relaunch,
            mac: MacReply::None,
        },
    );
    // Defer again, then resume via unconditional tx.quit() -> MUST re-enter Asking { Relaunch }
    // (with WakeLoop + SuppressExit) so remaining dirty windows are never skipped!
    let _ = step(&mut s, ConsentEvent::Decided { allow: false });
    assert_eq!(
        effects(step(&mut s, ConsentEvent::ProgrammaticQuit { after: After::Exit })),
        vec![ConsentEffect::WakeLoop, ConsentEffect::SuppressExit],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::User,
            action: ConsentAction::Relaunch,
            mac: MacReply::None,
        },
    );
    // Once remaining hosts allow, Decided(true) executes Relaunch.
    assert_eq!(
        effects(step(&mut s, ConsentEvent::Decided { allow: true })),
        vec![ConsentEffect::ExecuteAction {
            reason: QuitReason::User,
            action: ConsentAction::Relaunch,
        }],
    );
    assert_eq!(s, QuitConsentState::Idle);
}

#[test]
fn session_end_and_superseded_handoff_cancel_pending_token_with_false() {
    // 1. OS SessionEnd (e.g. Windows WM_QUERYENDSESSION) cancels Deferred Handoff token.
    let mut s = QuitConsentState::Idle;
    let tok1 = ConsentToken(11);
    let _ = step(
        &mut s,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok1 },
        },
    );
    let _ = step(&mut s, ConsentEvent::Decided { allow: false });
    assert_eq!(
        effects(step(&mut s, ConsentEvent::OsSessionEnd)),
        vec![ConsentEffect::ResolveToken { token: tok1, allow: false }],
    );
    assert_eq!(s, QuitConsentState::Idle);

    // 2. macOS logout (OsQuitRequested SessionEnd) cancels Deferred Handoff token and never blocks.
    let mut s2 = QuitConsentState::Idle;
    let tok2 = ConsentToken(12);
    let _ = step(
        &mut s2,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok2 },
        },
    );
    let _ = step(&mut s2, ConsentEvent::Decided { allow: false });
    assert_eq!(
        effects(step(
            &mut s2,
            ConsentEvent::OsQuitRequested {
                has_hooks: false,
                quitting: false,
                reason: QuitReason::SessionEnd,
            },
        )),
        vec![
            ConsentEffect::ResolveToken { token: tok2, allow: false },
            ConsentEffect::ReturnMacNow,
        ],
    );
    assert_eq!(s2, QuitConsentState::Idle);

    // 3. Superseded request_quit_then cancels prior Deferred token with false.
    let mut s3 = QuitConsentState::Idle;
    let tok_old = ConsentToken(13);
    let tok_new = ConsentToken(14);
    let _ = step(
        &mut s3,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok_old },
        },
    );
    let _ = step(&mut s3, ConsentEvent::Decided { allow: false });
    assert_eq!(
        effects(step(
            &mut s3,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::Update,
                action: ConsentAction::Handoff { token: tok_new },
            },
        )),
        vec![
            ConsentEffect::ResolveToken { token: tok_old, allow: false },
            ConsentEffect::WakeLoop,
        ],
    );
    assert_eq!(
        s3,
        QuitConsentState::Asking {
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok_new },
            mac: MacReply::None,
        },
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn step_with_cleanup_handles_cleanup_only_and_active_cleanup_interrupts() {
    let mut s = QuitConsentState::Idle;
    assert_eq!(
        effects(step_with_cleanup(
            &mut s,
            ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::SessionEnd },
            false,
            true,
            false,
        )),
        vec![ConsentEffect::ReturnMacNow],
    );
    assert_eq!(s, QuitConsentState::Idle);

    assert_eq!(
        effects(step_with_cleanup(
            &mut s,
            ConsentEvent::OsQuitRequested { has_hooks: true, quitting: false, reason: QuitReason::User },
            false,
            true,
            false,
        )),
        vec![ConsentEffect::WakeAndReturnMacLater],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::User,
            action: ConsentAction::Exit,
            mac: MacReply::Open,
        },
    );

    // Active cleanup + SessionEnd upgrades unflushed Defer to Allow(SessionEnd).
    let mut s3 = QuitConsentState::Deferred {
        reason: QuitReason::User,
        action: ConsentAction::Exit,
        mac_no: PendingMacNo::Queued,
    };
    assert_eq!(
        effects(step_with_cleanup(
            &mut s3,
            ConsentEvent::OsQuitRequested { has_hooks: true, quitting: true, reason: QuitReason::SessionEnd },
            false,
            true,
            true,
        )),
        vec![ConsentEffect::ReturnMacLater],
    );
    assert_eq!(
        s3,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::Queued,
        },
    );
}

#[test]
fn asking_handoff_tx_quit_does_not_approve_ahead_of_remaining_hosts() {
    let mut s = QuitConsentState::Idle;
    let tok = ConsentToken(55);
    let _ = step(
        &mut s,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
        },
    );
    // Window 1 calls tx.quit() during Asking: stay Asking with SuppressExit only (no ResolveToken).
    assert_eq!(
        effects(step(&mut s, ConsentEvent::ProgrammaticQuit { after: After::Exit })),
        vec![ConsentEffect::SuppressExit],
    );
    assert_eq!(
        s,
        QuitConsentState::Asking {
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
            mac: MacReply::None,
        },
    );
    // Window 2 then defers -> transitions to Deferred without firing token.
    assert!(effects(step(&mut s, ConsentEvent::Decided { allow: false })).is_empty());
    assert_eq!(
        s,
        QuitConsentState::Deferred {
            reason: QuitReason::Update,
            action: ConsentAction::Handoff { token: tok },
            mac_no: PendingMacNo::None,
        },
    );
}

#[test]
fn consent_action_merge_resume_precedence() {
    let tok = ConsentToken(5);
    assert_eq!(ConsentAction::Handoff { token: tok }.merge_resume(After::Exit), ConsentAction::Handoff { token: tok });
    assert_eq!(ConsentAction::Handoff { token: tok }.merge_resume(After::Relaunch), ConsentAction::Handoff { token: tok });
    assert_eq!(ConsentAction::Relaunch.merge_resume(After::Exit), ConsentAction::Relaunch);
    assert_eq!(ConsentAction::Exit.merge_resume(After::Relaunch), ConsentAction::Relaunch);
    assert_eq!(ConsentAction::CloseLastWindow { slot: 2 }.merge_resume(After::Relaunch), ConsentAction::Relaunch);
    assert_eq!(ConsentAction::CloseLastWindow { slot: 2 }.merge_resume(After::Exit), ConsentAction::CloseLastWindow { slot: 2 });
    assert_eq!(ConsentAction::Exit.merge_resume(After::Exit), ConsentAction::Exit);
}

#[test]
fn programmatic_relaunch_during_session_end_stays_exit_across_asking_deferred_and_mac_replying() {
    // 1. Asking (MacReply::Open & MacReply::None) with SessionEnd + ProgrammaticQuit(Relaunch) -> Exit.
    let mut asking_open = QuitConsentState::Asking {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac: MacReply::Open,
    };
    assert_eq!(
        effects(step(&mut asking_open, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![
            ConsentEffect::ExecuteAction {
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Exit,
            },
            ConsentEffect::ScheduleMacReply,
            ConsentEffect::SuppressExit,
        ],
    );
    assert_eq!(
        asking_open,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::Queued,
        },
    );

    let mut asking_none = QuitConsentState::Asking {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac: MacReply::None,
    };
    assert_eq!(
        effects(step(&mut asking_none, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![ConsentEffect::ExecuteAction {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
        }],
    );
    assert_eq!(asking_none, QuitConsentState::Idle);

    // 2. Deferred (PendingMacNo::Queued & PendingMacNo::None) with SessionEnd + ProgrammaticQuit(Relaunch) -> Exit.
    let mut deferred_mac = QuitConsentState::Deferred {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac_no: PendingMacNo::Queued,
    };
    assert_eq!(
        effects(step(&mut deferred_mac, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![
            ConsentEffect::ExecuteAction {
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Exit,
            },
            ConsentEffect::SuppressExit,
        ],
    );
    assert_eq!(
        deferred_mac,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::Queued,
        },
    );

    let mut deferred_none = QuitConsentState::Deferred {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac_no: PendingMacNo::None,
    };
    assert_eq!(
        effects(step(&mut deferred_none, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![ConsentEffect::ExecuteAction {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
        }],
    );
    assert_eq!(deferred_none, QuitConsentState::Idle);

    // 3. MacReplying(Allow(SessionEnd)) + ProgrammaticQuit(Relaunch) -> Exit.
    let mut mac_replying = QuitConsentState::MacReplying {
        decision: ReplyDecision::Allow(QuitReason::SessionEnd),
        phase: MacFlushPhase::Queued,
    };
    assert_eq!(
        effects(step(&mut mac_replying, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![
            ConsentEffect::ExecuteAction {
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Exit,
            },
            ConsentEffect::SuppressExit,
        ],
    );
    assert_eq!(
        mac_replying,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::Queued,
        },
    );
}

#[test]
fn mac_replying_defer_promotes_os_session_end_and_clamps_programmatic_relaunch() {
    // Non-SessionEnd duplicate OS quit keeps Defer unchanged.
    let mut keep_defer = QuitConsentState::MacReplying {
        decision: ReplyDecision::Defer,
        phase: MacFlushPhase::Queued,
    };
    assert_eq!(
        effects(step(
            &mut keep_defer,
            ConsentEvent::OsQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::User,
            },
        )),
        vec![ConsentEffect::ReturnMacLater],
    );
    assert_eq!(
        keep_defer,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Defer,
            phase: MacFlushPhase::Queued,
        },
    );

    // Incoming OsQuitRequested(SessionEnd) during MacReplying { Defer } upgrades to Allow(SessionEnd)
    // so a subsequent ProgrammaticQuit(Relaunch) clamps to Exit instead of falling back to User.
    let mut s = QuitConsentState::MacReplying {
        decision: ReplyDecision::Defer,
        phase: MacFlushPhase::WaitingForIdle,
    };
    assert_eq!(
        effects(step(
            &mut s,
            ConsentEvent::OsQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::SessionEnd,
            },
        )),
        vec![ConsentEffect::ReturnMacLater],
    );
    assert_eq!(
        s,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::WaitingForIdle,
        },
    );
    assert_eq!(
        effects(step(&mut s, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![
            ConsentEffect::ExecuteAction {
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Exit,
            },
            ConsentEffect::SuppressExit,
        ],
    );
    assert_eq!(
        s,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::WaitingForIdle,
        },
    );
}

#[test]
fn app_quit_requested_clamps_relaunch_to_exit_on_session_end_across_all_states() {
    // 1. Idle (has_hooks: false & true) with SessionEnd + Relaunch -> Exit.
    let mut idle_no_hooks = QuitConsentState::Idle;
    assert_eq!(
        effects(step(
            &mut idle_no_hooks,
            ConsentEvent::AppQuitRequested {
                has_hooks: false,
                quitting: false,
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Relaunch,
            },
        )),
        vec![ConsentEffect::ExecuteAction {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
        }],
    );

    let mut idle_hooks = QuitConsentState::Idle;
    assert_eq!(
        effects(step(
            &mut idle_hooks,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Relaunch,
            },
        )),
        vec![ConsentEffect::WakeLoop],
    );
    assert_eq!(
        idle_hooks,
        QuitConsentState::Asking {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac: MacReply::None,
        },
    );

    // 2. Asking: SessionEnd + Relaunch (in either order) clamps to Exit.
    let mut asking_session = QuitConsentState::Asking {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac: MacReply::Open,
    };
    assert!(effects(step(
        &mut asking_session,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::User,
            action: ConsentAction::Relaunch,
        },
    ))
    .is_empty());
    assert_eq!(
        asking_session,
        QuitConsentState::Asking {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac: MacReply::Open,
        },
    );

    let mut asking_relaunch = QuitConsentState::Asking {
        reason: QuitReason::User,
        action: ConsentAction::Relaunch,
        mac: MacReply::None,
    };
    assert!(effects(step(
        &mut asking_relaunch,
        ConsentEvent::AppQuitRequested {
            has_hooks: true,
            quitting: false,
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
        },
    ))
    .is_empty());
    assert_eq!(
        asking_relaunch,
        QuitConsentState::Asking {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac: MacReply::None,
        },
    );

    // 3. Deferred: SessionEnd + Relaunch clamps to Exit (both has_hooks: false & true).
    let mut deferred_no_hooks = QuitConsentState::Deferred {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac_no: PendingMacNo::None,
    };
    assert_eq!(
        effects(step(
            &mut deferred_no_hooks,
            ConsentEvent::AppQuitRequested {
                has_hooks: false,
                quitting: false,
                reason: QuitReason::User,
                action: ConsentAction::Relaunch,
            },
        )),
        vec![ConsentEffect::ExecuteAction {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
        }],
    );

    let mut deferred_hooks = QuitConsentState::Deferred {
        reason: QuitReason::SessionEnd,
        action: ConsentAction::Exit,
        mac_no: PendingMacNo::Queued,
    };
    assert_eq!(
        effects(step(
            &mut deferred_hooks,
            ConsentEvent::AppQuitRequested {
                has_hooks: true,
                quitting: false,
                reason: QuitReason::User,
                action: ConsentAction::Relaunch,
            },
        )),
        vec![ConsentEffect::WakeLoop],
    );
    assert_eq!(
        deferred_hooks,
        QuitConsentState::Asking {
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Exit,
            mac: MacReply::Open,
        },
    );

    // 4. MacReplying(Defer) + AppQuitRequested(SessionEnd, Relaunch) promotes to Allow(SessionEnd)
    //    and clamps subsequent ProgrammaticQuit(Relaunch) to Exit.
    let mut mac_replying = QuitConsentState::MacReplying {
        decision: ReplyDecision::Defer,
        phase: MacFlushPhase::Queued,
    };
    assert!(effects(step(
        &mut mac_replying,
        ConsentEvent::AppQuitRequested {
            has_hooks: false,
            quitting: false,
            reason: QuitReason::SessionEnd,
            action: ConsentAction::Relaunch,
        },
    ))
    .is_empty());
    assert_eq!(
        mac_replying,
        QuitConsentState::MacReplying {
            decision: ReplyDecision::Allow(QuitReason::SessionEnd),
            phase: MacFlushPhase::Queued,
        },
    );
    assert_eq!(
        effects(step(&mut mac_replying, ConsentEvent::ProgrammaticQuit { after: After::Relaunch })),
        vec![
            ConsentEffect::ExecuteAction {
                reason: QuitReason::SessionEnd,
                action: ConsentAction::Exit,
            },
            ConsentEffect::SuppressExit,
        ],
    );
}