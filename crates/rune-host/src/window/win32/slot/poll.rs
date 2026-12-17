//! Claim swap-chain permits and settle asynchronous wait completions.

use super::*;

impl Slot {
    #[doc(hidden)] pub fn poll_or_arm(
        &mut self,
        waitable: Option<HANDLE>,
        timeout_ms: u32,
        wake_override: Option<SlotWake>,
        preserve_ready: bool,
    ) -> Take {
        let Some(object) = waitable else {
            self.clear_to_free();
            return Take::Draw;
        };
        // Claims, waits, probes, and unpaid debt belong strictly to one kernel semaphore object
        // (`CompareObjectHandles`). In-place `ResizeBuffers` duplicates match; a replaced kernel
        // object drops stale claims/debt cleanly before proceeding on the new swap chain.
        if self
            .bound
            .as_ref()
            .is_some_and(|b| !b.matches_object(object))
        {
            let was_owed_take = !preserve_ready && matches!(self.state, SlotState::Owed { .. });
            self.clear_to_free();
            if was_owed_take {
                self.state = SlotState::Owed {
                    wait: OwedWait::Fresh,
                    probes: 0,
                    surplus: 0,
                };
            }
        }
        match self.state {
            SlotState::Free => {
                if !preserve_ready {
                    self.last_wait_us = None;
                    if !self.ensure_bound(object) {
                        self.clear_to_free();
                        return Take::Draw;
                    }
                    match poll_once(object) {
                        PollOnce::Signalled => self.state = SlotState::Claimed,
                        PollOnce::TimedOut => self.bound = None,
                        PollOnce::Failed => self.clear_to_free(),
                    }
                }
                Take::Draw
            }
            SlotState::Ready => {
                if !preserve_ready {
                    self.state = SlotState::Claimed;
                }
                Take::Draw
            }
            SlotState::Claimed | SlotState::Probing { .. } => Take::Draw,
            SlotState::Waiting { .. } => {
                if self.tp.as_ref().is_some_and(|tp| tp.matches_object(object)) {
                    Take::Later
                } else {
                    self.clear_to_free();
                    Take::Draw
                }
            }
            SlotState::Owed {
                wait,
                probes,
                surplus,
            } => {
                if !self.ensure_bound(object) {
                    self.clear_to_free();
                    return Take::Draw;
                }
                // Repay all unpaid probe/direct-present debt (`surplus`) BEFORE claiming a permit
                // for the next draw so late releases never authorize an over-budget draw.
                let (effective_wait, effective_probes, debt_just_cleared) =
                    match repay_surplus(object, surplus) {
                        RepayResult::Failed => {
                            self.clear_to_free();
                            return Take::Draw;
                        }
                        RepayResult::Pending {
                            remaining,
                            repaid_any,
                        } => {
                            let (w, p) = if repaid_any {
                                (wait.reset_timeouts(), 0)
                            } else {
                                (wait, probes)
                            };
                            let (timeouts, started) = w.timeouts_and_started();
                            return self.arm_waiting(
                                object,
                                timeout_ms,
                                wake_override,
                                WaitKind::Normal {
                                    timeouts,
                                    probes: p,
                                    surplus: remaining,
                                },
                                started,
                            );
                        }
                        RepayResult::Cleared { repaid_any } => {
                            if repaid_any {
                                (wait.reset_timeouts(), 0, true)
                            } else {
                                (wait, probes, false)
                            }
                        }
                    };
                match poll_once(object) {
                    PollOnce::Signalled => {
                        self.last_wait_us = effective_wait.elapsed_us(crate::time::now());
                        self.state = if preserve_ready {
                            SlotState::Ready
                        } else {
                            SlotState::Claimed
                        };
                        Take::Draw
                    }
                    PollOnce::TimedOut => {
                        let (kind, started) = if debt_just_cleared {
                            (
                                WaitKind::AfterDebtPaid { timeouts: 0 },
                                effective_wait.started_or_now(),
                            )
                        } else if let OwedWait::AfterDebtPaid { timeouts, started } = effective_wait
                        {
                            (WaitKind::AfterDebtPaid { timeouts }, started)
                        } else {
                            let (timeouts, started) = effective_wait.timeouts_and_started();
                            (
                                WaitKind::Normal {
                                    timeouts,
                                    probes: effective_probes,
                                    surplus: 0,
                                },
                                started,
                            )
                        };
                        self.arm_waiting(object, timeout_ms, wake_override, kind, started)
                    }
                    PollOnce::Failed => {
                        self.clear_to_free();
                        Take::Draw
                    }
                }
            }
        }
    }

    /// The armed wait came back for `ticket`.
    #[doc(hidden)] pub fn came_back(&mut self, ticket: u64) -> CameBack {
        let SlotState::Waiting {
            ticket: active,
            kind,
            started,
        } = self.state
        else {
            return CameBack::Stale;
        };
        if ticket == 0 || ticket != active {
            return CameBack::Stale;
        }
        let Some(tp) = self.tp.as_ref() else {
            self.clear_to_free();
            return CameBack::Failed;
        };
        let (done_ticket, outcome) = unpack_result(tp.context().completed.load(Ordering::Acquire));
        if done_ticket != active || outcome == WAIT_PENDING {
            return CameBack::Stale;
        }
        match outcome {
            WAIT_SIGNALLED => match kind {
                WaitKind::AfterDebtPaid { .. } | WaitKind::Normal { surplus: 0, .. } => {
                    self.last_wait_us = Some(elapsed_us(started, crate::time::now()));
                    self.state = SlotState::Ready;
                    CameBack::Ready
                }
                WaitKind::Normal { surplus, .. } => {
                    // The signalled threadpool wait already consumed one permit: apply it to
                    // `surplus` first, repay any extra available debt, and only authorize `Ready`
                    // if debt reaches 0 AND one more permit is available for the new draw.
                    let remaining = match repay_surplus(tp.dup, surplus - 1) {
                        RepayResult::Cleared { .. } => 0,
                        RepayResult::Pending { remaining, .. } => remaining,
                        RepayResult::Failed => {
                            self.clear_to_free();
                            return CameBack::Failed;
                        }
                    };
                    if remaining == 0 {
                        match poll_once(tp.dup) {
                            PollOnce::Signalled => {
                                self.last_wait_us = Some(elapsed_us(started, crate::time::now()));
                                self.state = SlotState::Ready;
                                return CameBack::Ready;
                            }
                            PollOnce::TimedOut => {}
                            PollOnce::Failed => {
                                self.clear_to_free();
                                return CameBack::Failed;
                            }
                        }
                    }
                    let wait = if remaining == 0 {
                        OwedWait::AfterDebtPaid {
                            timeouts: 0,
                            started,
                        }
                    } else {
                        OwedWait::Continuing {
                            timeouts: 0,
                            started,
                        }
                    };
                    self.state = SlotState::Owed {
                        wait,
                        probes: 0,
                        surplus: remaining,
                    };
                    CameBack::DebtPaid
                }
            },
            WAIT_TIMED_OUT => match kind {
                WaitKind::AfterDebtPaid { timeouts } => {
                    const AFTER_DEBT_RECOVERY_TIMEOUTS: u32 = 5;
                    let next = timeouts.saturating_add(1);
                    if next >= AFTER_DEBT_RECOVERY_TIMEOUTS {
                        // Probe retired and 500 ms passed with no older signal: ask the host to
                        // recreate the swap chain with a fresh semaphore (never mint an uncharged permit).
                        self.last_wait_us = Some(elapsed_us(started, crate::time::now()));
                        self.state = SlotState::Owed {
                            wait: OwedWait::Continuing {
                                timeouts: 0,
                                started,
                            },
                            probes: 0,
                            surplus: 0,
                        };
                        CameBack::RecreateSurface
                    } else {
                        self.state = SlotState::Owed {
                            wait: OwedWait::AfterDebtPaid {
                                timeouts: next,
                                started,
                            },
                            probes: 0,
                            surplus: 0,
                        };
                        CameBack::TimedOut
                    }
                }
                WaitKind::Normal {
                    timeouts,
                    probes,
                    surplus,
                } => {
                    let next_timeouts = timeouts.saturating_add(1);
                    if next_timeouts >= timeout_budget(probes) {
                        self.state = SlotState::Probing {
                            probes: probes.saturating_add(1),
                            surplus,
                        };
                        CameBack::Probe
                    } else {
                        self.state = SlotState::Owed {
                            wait: OwedWait::Continuing {
                                timeouts: next_timeouts,
                                started,
                            },
                            probes,
                            surplus,
                        };
                        CameBack::TimedOut
                    }
                }
            },
            _ => {
                self.clear_to_free();
                CameBack::Failed
            }
        }
    }
}
