//! Pure state transition functions (`step` and `step_with_cleanup`) for [`QuitConsentState`].

#![forbid(unsafe_code)]

use crate::machine::Effects;

use super::{
    ConsentAction, ConsentEffect, ConsentEvent, Loop, MacFlushPhase, MacReply, PendingMacNo,
    QuitConsentState, QuitReason, ReplyDecision,
};

fn push_cancel_token(effects: &mut Effects<ConsentEffect>, action: ConsentAction) {
    if let Some(token) = action.token() {
        effects.push(ConsentEffect::ResolveToken { token, allow: false });
    }
}

const fn merge_deferred_action(prev: ConsentAction, next: ConsentAction) -> ConsentAction {
    match (prev, next) {
        (ConsentAction::Handoff { token }, _) => ConsentAction::Handoff { token },
        (ConsentAction::Relaunch, _) | (_, ConsentAction::Relaunch) => ConsentAction::Relaunch,
        (_, ConsentAction::CloseLastWindow { slot }) => ConsentAction::CloseLastWindow { slot },
        (ConsentAction::CloseLastWindow { slot }, ConsentAction::Exit) => {
            ConsentAction::CloseLastWindow { slot }
        }
        (ConsentAction::Exit, ConsentAction::Exit) => ConsentAction::Exit,
        (_, ConsentAction::Handoff { token }) => ConsentAction::Handoff { token },
    }
}

const fn clamp_action(action: ConsentAction, reason: QuitReason) -> ConsentAction {
    if reason.is_session_end() && matches!(action, ConsentAction::Relaunch) {
        ConsentAction::Exit
    } else {
        action
    }
}

/// The single pure transition function for cross-platform quit consent.
#[doc(hidden)] pub fn step(state: &mut QuitConsentState, event: ConsentEvent) -> Effects<ConsentEffect> {
    use ConsentAction::*;
    use ConsentEffect::*;
    use ConsentEvent::*;
    use QuitConsentState::*;
    use ReplyDecision::{Allow, Defer};

    let mut out = Effects::none();

    match (*state, event) {
        // --- macOS applicationShouldTerminate: ---
        (Idle, OsQuitRequested { has_hooks: false, .. })
        | (Idle, OsQuitRequested { quitting: true, .. }) => {
            out.push(ReturnMacNow);
        }
        (Idle, OsQuitRequested { has_hooks: true, quitting: false, reason }) => {
            *state = Asking { reason, action: Exit, mac: MacReply::Open };
            out.push(WakeAndReturnMacLater);
        }
        (Asking { reason: prev, action, mac }, OsQuitRequested { reason, .. }) => {
            let next_action = if reason.is_session_end() {
                push_cancel_token(&mut out, action);
                Exit
            } else {
                action
            };
            *state = Asking {
                reason: prev.merge(reason),
                action: next_action,
                mac: MacReply::Open,
            };
            out.push(if mac == MacReply::None { WakeAndReturnMacLater } else { ReturnMacLater });
        }
        (Deferred { reason: prev, action, mac_no }, OsQuitRequested { has_hooks, quitting, reason }) => {
            if reason.is_session_end() {
                push_cancel_token(&mut out, action);
                if !has_hooks || quitting {
                    if mac_no.is_open() {
                        *state = MacReplying {
                            decision: Allow(QuitReason::SessionEnd),
                            phase: mac_no.phase(),
                        };
                        out.push(ReturnMacLater);
                    } else {
                        *state = Idle;
                        out.push(ReturnMacNow);
                    }
                } else {
                    *state = Asking {
                        reason: prev.merge(reason),
                        action: Exit,
                        mac: MacReply::Open,
                    };
                    out.push(WakeAndReturnMacLater);
                }
            } else if mac_no.is_open() {
                out.push(ReturnMacLater);
            } else if !has_hooks || quitting {
                push_cancel_token(&mut out, action);
                *state = Idle;
                out.push(ReturnMacNow);
            } else {
                *state = Asking {
                    reason: prev.merge(reason),
                    action,
                    mac: MacReply::Open,
                };
                out.push(WakeAndReturnMacLater);
            }
        }
        (HandoffApproved { reason: prev, mac_no }, OsQuitRequested { has_hooks, quitting, reason }) => {
            if mac_no.is_open() {
                if reason.is_session_end() {
                    *state = MacReplying {
                        decision: Allow(QuitReason::SessionEnd),
                        phase: mac_no.phase(),
                    };
                }
                out.push(ReturnMacLater);
            } else if reason.is_session_end() || !has_hooks || quitting {
                *state = Idle;
                out.push(ReturnMacNow);
            } else {
                *state = Asking {
                    reason: prev.merge(reason),
                    action: Exit,
                    mac: MacReply::Open,
                };
                out.push(WakeAndReturnMacLater);
            }
        }
        (MacReplying { decision: Allow(prev), phase }, OsQuitRequested { reason, .. }) => {
            *state = MacReplying { decision: Allow(prev.merge(reason)), phase };
            out.push(ReturnMacLater);
        }
        (MacReplying { decision: Defer, phase }, OsQuitRequested { reason, .. }) => {
            if reason.is_session_end() {
                *state = MacReplying { decision: Allow(QuitReason::SessionEnd), phase };
            }
            out.push(ReturnMacLater);
        }

        // --- OS SessionEnd (Windows WM_QUERYENDSESSION / WM_ENDSESSION, etc.) ---
        (Idle, OsSessionEnd) => {}
        (Asking { action, mac, .. }, OsSessionEnd) => {
            push_cancel_token(&mut out, action);
            match mac {
                MacReply::None => *state = Idle,
                MacReply::Open => {
                    *state = MacReplying {
                        decision: Allow(QuitReason::SessionEnd),
                        phase: MacFlushPhase::Queued,
                    };
                    out.push(ScheduleMacReply);
                }
            }
        }
        (Deferred { action, mac_no, .. }, OsSessionEnd) => {
            push_cancel_token(&mut out, action);
            if mac_no.is_open() {
                *state = MacReplying {
                    decision: Allow(QuitReason::SessionEnd),
                    phase: mac_no.phase(),
                };
            } else {
                *state = Idle;
            }
        }
        (HandoffApproved { mac_no, .. }, OsSessionEnd) => {
            if mac_no.is_open() {
                *state = MacReplying {
                    decision: Allow(QuitReason::SessionEnd),
                    phase: mac_no.phase(),
                };
            } else {
                *state = Idle;
            }
        }
        (MacReplying { phase, .. }, OsSessionEnd) => {
            *state = MacReplying { decision: Allow(QuitReason::SessionEnd), phase };
        }

        // --- App-initiated consent requests ---
        (_, AppQuitRequested { quitting: true, action, .. }) => {
            push_cancel_token(&mut out, action);
        }
        (Idle, AppQuitRequested { has_hooks: false, quitting: false, reason, action }) => {
            match action {
                Handoff { token } => {
                    *state = HandoffApproved { reason, mac_no: PendingMacNo::None };
                    out.push(ResolveToken { token, allow: true });
                }
                Exit | Relaunch | CloseLastWindow { .. } => {
                    out.push(ExecuteAction { reason, action: clamp_action(action, reason) });
                }
            }
        }
        (Idle, AppQuitRequested { has_hooks: true, quitting: false, reason, action }) => {
            *state = Asking { reason, action: clamp_action(action, reason), mac: MacReply::None };
            out.push(WakeLoop);
        }
        (
            Asking { reason: prev_reason, action: prev_action, mac },
            AppQuitRequested { quitting: false, reason, action, .. },
        ) => {
            let merged_reason = prev_reason.merge(reason);
            match action {
                Handoff { token: new_token } => {
                    push_cancel_token(&mut out, prev_action);
                    if merged_reason.is_session_end() {
                        push_cancel_token(&mut out, Handoff { token: new_token });
                        *state = Asking { reason: merged_reason, action: Exit, mac };
                    } else {
                        *state = Asking {
                            reason: merged_reason,
                            action: Handoff { token: new_token },
                            mac,
                        };
                    }
                }
                other => {
                    *state = Asking {
                        reason: merged_reason,
                        action: clamp_action(merge_deferred_action(prev_action, other), merged_reason),
                        mac,
                    };
                }
            }
        }
        (
            Deferred { reason: prev_reason, action: prev_action, mac_no },
            AppQuitRequested { has_hooks, quitting: false, reason, action },
        ) => match action {
            Handoff { token: new_token } => {
                push_cancel_token(&mut out, prev_action);
                if !has_hooks {
                    *state = HandoffApproved { reason, mac_no };
                    out.push(ResolveToken { token: new_token, allow: true });
                } else {
                    *state = Asking {
                        reason,
                        action: Handoff { token: new_token },
                        mac: mac_no.as_mac_reply(),
                    };
                    out.push(WakeLoop);
                }
            }
            other => {
                let merged_reason = prev_reason.merge(reason);
                let merged_action = clamp_action(merge_deferred_action(prev_action, other), merged_reason);
                if !has_hooks {
                    match merged_action {
                        Handoff { token } => {
                            *state = HandoffApproved { reason: merged_reason, mac_no };
                            out.push(ResolveToken { token, allow: true });
                        }
                        non_handoff => {
                            if mac_no.is_open() {
                                *state = MacReplying {
                                    decision: Allow(merged_reason),
                                    phase: mac_no.phase(),
                                };
                                out.push(ExecuteAction {
                                    reason: merged_reason,
                                    action: non_handoff,
                                });
                                out.push(SuppressExit);
                            } else {
                                *state = Idle;
                                out.push(ExecuteAction {
                                    reason: merged_reason,
                                    action: non_handoff,
                                });
                            }
                        }
                    }
                } else {
                    *state = Asking {
                        reason: merged_reason,
                        action: merged_action,
                        mac: mac_no.as_mac_reply(),
                    };
                    out.push(WakeLoop);
                }
            }
        },
        (
            HandoffApproved { reason: prev_reason, mac_no },
            AppQuitRequested { has_hooks, quitting: false, reason, action },
        ) => match action {
            Handoff { token: new_token } => {
                if !has_hooks {
                    *state = HandoffApproved { reason, mac_no };
                    out.push(ResolveToken { token: new_token, allow: true });
                } else {
                    *state = Asking {
                        reason,
                        action: Handoff { token: new_token },
                        mac: mac_no.as_mac_reply(),
                    };
                    out.push(WakeLoop);
                }
            }
            other => {
                let merged_reason = prev_reason.merge(reason);
                let clamped = clamp_action(other, merged_reason);
                if !has_hooks {
                    if mac_no.is_open() {
                        *state = MacReplying {
                            decision: Allow(merged_reason),
                            phase: mac_no.phase(),
                        };
                        out.push(ExecuteAction { reason: merged_reason, action: clamped });
                        out.push(SuppressExit);
                    } else {
                        *state = Idle;
                        out.push(ExecuteAction { reason: merged_reason, action: clamped });
                    }
                } else {
                    *state = Asking {
                        reason: merged_reason,
                        action: clamped,
                        mac: mac_no.as_mac_reply(),
                    };
                    out.push(WakeLoop);
                }
            }
        },
        (MacReplying { phase, .. }, AppQuitRequested { quitting: false, reason, action, .. }) => {
            push_cancel_token(&mut out, action);
            if reason.is_session_end() {
                *state = MacReplying { decision: Allow(QuitReason::SessionEnd), phase };
            }
        }

        // --- WakeFailed ---
        (Asking { action, mac, .. }, WakeFailed) => {
            *state = Idle;
            push_cancel_token(&mut out, action);
            if mac == MacReply::Open {
                out.push(ReturnMacNow);
            }
        }
        (_, WakeFailed) => {}

        // --- Decided ---
        (Asking { reason, action, mac }, Decided { allow: false }) => {
            let mac_no = match mac {
                MacReply::Open => {
                    out.push(ScheduleMacReply);
                    PendingMacNo::Queued
                }
                MacReply::None => PendingMacNo::None,
            };
            *state = Deferred { reason, action, mac_no };
        }
        (Asking { reason, action: Handoff { token }, mac }, Decided { allow: true }) => {
            let mac_no = match mac {
                MacReply::Open => {
                    out.push(ScheduleMacReply);
                    PendingMacNo::Queued
                }
                MacReply::None => PendingMacNo::None,
            };
            *state = HandoffApproved { reason, mac_no };
            out.push(ResolveToken { token, allow: true });
        }
        (Asking { reason, action, mac }, Decided { allow: true }) => match mac {
            MacReply::Open => {
                *state = MacReplying {
                    decision: Allow(reason),
                    phase: MacFlushPhase::Queued,
                };
                out.push(ScheduleMacReply);
            }
            MacReply::None => {
                *state = Idle;
                out.push(ExecuteAction { reason, action });
            }
        },
        (Idle | Deferred { .. } | HandoffApproved { .. } | MacReplying { .. }, Decided { .. }) => {}

        // --- CancelQuit ---
        (Deferred { action, mac_no, .. }, CancelQuit) => {
            push_cancel_token(&mut out, action);
            if mac_no.is_open() {
                *state = MacReplying { decision: Defer, phase: mac_no.phase() };
            } else {
                *state = Idle;
            }
        }
        (HandoffApproved { mac_no, .. }, CancelQuit) => {
            if mac_no.is_open() {
                *state = MacReplying { decision: Defer, phase: mac_no.phase() };
            } else {
                *state = Idle;
            }
        }
        (Asking { action, mac, .. }, CancelQuit) => {
            push_cancel_token(&mut out, action);
            match mac {
                MacReply::Open => {
                    *state = MacReplying { decision: Defer, phase: MacFlushPhase::Queued };
                    out.push(ScheduleMacReply);
                }
                MacReply::None => *state = Idle,
            }
        }
        (Idle | MacReplying { .. }, CancelQuit) => {}

        // --- ProgrammaticQuit ---
        (Idle, ProgrammaticQuit { .. }) => {}
        (HandoffApproved { reason, mac_no }, ProgrammaticQuit { after }) => {
            let action = if reason.is_session_end() {
                Exit
            } else {
                ConsentAction::from_after(after)
            };
            if mac_no.is_open() {
                *state = MacReplying { decision: Allow(reason), phase: mac_no.phase() };
                out.push(ExecuteAction { reason, action });
                out.push(SuppressExit);
            } else {
                *state = Idle;
                out.push(ExecuteAction { reason, action });
            }
        }
        (Asking { reason, action, mac }, ProgrammaticQuit { after }) => {
            let merged = if reason.is_session_end() {
                push_cancel_token(&mut out, action);
                Exit
            } else {
                action.merge_resume(after)
            };
            match merged {
                Handoff { token } => {
                    // Keep `Asking` active so remaining live hosts are still consulted before
                    // approving the handoff.
                    *state = Asking { reason, action: Handoff { token }, mac };
                    out.push(SuppressExit);
                }
                non_handoff => match mac {
                    MacReply::Open => {
                        *state = MacReplying {
                            decision: Allow(reason),
                            phase: MacFlushPhase::Queued,
                        };
                        out.push(ExecuteAction { reason, action: non_handoff });
                        out.push(ScheduleMacReply);
                        out.push(SuppressExit);
                    }
                    MacReply::None => {
                        *state = Idle;
                        out.push(ExecuteAction { reason, action: non_handoff });
                    }
                },
            }
        }
        (Deferred { reason, action, mac_no }, ProgrammaticQuit { after }) => {
            let merged = if reason.is_session_end() {
                push_cancel_token(&mut out, action);
                Exit
            } else {
                action.merge_resume(after)
            };
            match merged {
                Handoff { .. } | Relaunch => {
                    *state = Asking {
                        reason,
                        action: merged,
                        mac: mac_no.as_mac_reply(),
                    };
                    out.push(WakeLoop);
                    out.push(SuppressExit);
                }
                non_handoff => {
                    if mac_no.is_open() {
                        *state = MacReplying {
                            decision: Allow(reason),
                            phase: mac_no.phase(),
                        };
                        out.push(ExecuteAction { reason, action: non_handoff });
                        out.push(SuppressExit);
                    } else {
                        *state = Idle;
                        out.push(ExecuteAction { reason, action: non_handoff });
                    }
                }
            }
        }
        (MacReplying { decision, phase }, ProgrammaticQuit { after }) => {
            let reason = decision.reason().unwrap_or(QuitReason::User);
            let action = if reason.is_session_end() {
                Exit
            } else {
                ConsentAction::from_after(after)
            };
            *state = MacReplying { decision: Allow(reason), phase };
            out.push(ExecuteAction { reason, action });
            out.push(SuppressExit);
        }

        // --- macOS FlushReply & LoopIdle ---
        (
            MacReplying { decision, phase: MacFlushPhase::Queued },
            FlushReply { loop_state: Loop::Idle },
        ) => {
            *state = Idle;
            out.push(SendMacReply { decision });
        }
        (
            MacReplying { decision, phase: MacFlushPhase::Queued },
            FlushReply { loop_state: Loop::Handling },
        ) => {
            *state = MacReplying { decision, phase: MacFlushPhase::WaitingForIdle };
        }
        (
            Deferred { reason, action, mac_no: PendingMacNo::Queued },
            FlushReply { loop_state: Loop::Idle },
        ) => {
            *state = Deferred { reason, action, mac_no: PendingMacNo::None };
            out.push(SendMacReply { decision: Defer });
        }
        (
            Deferred { reason, action, mac_no: PendingMacNo::Queued },
            FlushReply { loop_state: Loop::Handling },
        ) => {
            *state = Deferred { reason, action, mac_no: PendingMacNo::WaitingForIdle };
        }
        (
            HandoffApproved { reason, mac_no: PendingMacNo::Queued },
            FlushReply { loop_state: Loop::Idle },
        ) => {
            *state = HandoffApproved { reason, mac_no: PendingMacNo::None };
            out.push(SendMacReply { decision: Defer });
        }
        (
            HandoffApproved { reason, mac_no: PendingMacNo::Queued },
            FlushReply { loop_state: Loop::Handling },
        ) => {
            *state = HandoffApproved { reason, mac_no: PendingMacNo::WaitingForIdle };
        }
        (_, FlushReply { .. }) => {}

        (MacReplying { decision, phase: MacFlushPhase::WaitingForIdle }, LoopIdle) => {
            *state = MacReplying { decision, phase: MacFlushPhase::Queued };
            out.push(ScheduleMacReply);
        }
        (Deferred { reason, action, mac_no: PendingMacNo::WaitingForIdle }, LoopIdle) => {
            *state = Deferred { reason, action, mac_no: PendingMacNo::Queued };
            out.push(ScheduleMacReply);
        }
        (HandoffApproved { reason, mac_no: PendingMacNo::WaitingForIdle }, LoopIdle) => {
            *state = HandoffApproved { reason, mac_no: PendingMacNo::Queued };
            out.push(ScheduleMacReply);
        }
        (_, LoopIdle) => {}

        // --- Reset ---
        (Asking { action, .. } | Deferred { action, .. }, Reset) => {
            *state = Idle;
            push_cancel_token(&mut out, action);
        }
        (_, Reset) => {
            *state = Idle;
        }
    }

    out
}

/// Like [`step`], additionally accounting for registered `App::on_quit_cleanup` hooks and an
/// already-active interactive cleanup phase so macOS `applicationShouldTerminate:` can:
/// - enter `Asking` on interactive quits when only `on_quit_cleanup` hooks are registered (while
///   returning `NSTerminateNow` immediately on `QuitReason::SessionEnd`),
/// - coalesce repeated interactive quits during active cleanup via `Asking` -> reply `NO` instead
///   of synchronously terminating the app, and
/// - interrupt active cleanup immediately when `QuitReason::SessionEnd` arrives (including
///   upgrading an un-flushed `Defer` reply to `Allow(SessionEnd)`).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn step_with_cleanup(
    state: &mut QuitConsentState,
    event: ConsentEvent,
    has_request_hooks: bool,
    has_cleanup_hooks: bool,
    cleanup_active: bool,
) -> Effects<ConsentEffect> {
    use ConsentAction::Exit;
    use ConsentEffect::*;
    use ConsentEvent::OsQuitRequested;
    use QuitConsentState::*;
    use ReplyDecision::Allow;

    match event {
        OsQuitRequested { quitting, reason, .. } if cleanup_active => {
            if reason.is_session_end() {
                let mut out = Effects::none();
                match *state {
                    Idle => out.push(ReturnMacNow),
                    Asking { reason: prev, action, mac } => {
                        push_cancel_token(&mut out, action);
                        *state = Asking {
                            reason: prev.merge(reason),
                            action: Exit,
                            mac: MacReply::Open,
                        };
                        out.push(if mac == MacReply::None {
                            WakeAndReturnMacLater
                        } else {
                            ReturnMacLater
                        });
                    }
                    Deferred { action, mac_no, .. } => {
                        push_cancel_token(&mut out, action);
                        if mac_no.is_open() {
                            *state = MacReplying {
                                decision: Allow(QuitReason::SessionEnd),
                                phase: mac_no.phase(),
                            };
                            out.push(ReturnMacLater);
                        } else {
                            *state = Idle;
                            out.push(ReturnMacNow);
                        }
                    }
                    HandoffApproved { mac_no, .. } => {
                        if mac_no.is_open() {
                            *state = MacReplying {
                                decision: Allow(QuitReason::SessionEnd),
                                phase: mac_no.phase(),
                            };
                            out.push(ReturnMacLater);
                        } else {
                            *state = Idle;
                            out.push(ReturnMacNow);
                        }
                    }
                    MacReplying { phase, .. } => {
                        *state = MacReplying { decision: Allow(QuitReason::SessionEnd), phase };
                        out.push(ReturnMacLater);
                    }
                }
                out
            } else {
                match *state {
                    Idle => {
                        *state = Asking { reason, action: Exit, mac: MacReply::Open };
                        Effects::one(WakeAndReturnMacLater)
                    }
                    _ => step(state, OsQuitRequested { has_hooks: true, quitting, reason }),
                }
            }
        }
        OsQuitRequested { quitting, reason, .. } => {
            let effective = has_request_hooks || (has_cleanup_hooks && !reason.is_session_end());
            step(state, OsQuitRequested { has_hooks: effective, quitting, reason })
        }
        other => step(state, other),
    }
}