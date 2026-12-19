//! Explicit scheduling state machine for the web accessibility mirror.
//!
//! In app mode (`document == false`), scrolling defers all mirror builds until scrolling has
//! rested for [`SCROLL_SETTLE`] (150 ms), bounded by [`SCROLL_MAX_DEFER`] (750 ms) anchored at the
//! original `dirty_since` across every deferral and idle transition so periodic scroll bursts
//! (including Safari where `requestIdleCallback` falls back to a 250 ms timer) can never starve
//! the mirror. Rapid non-scroll streaming commits coalesce with a minimum settle cadence of
//! [`COMMIT_COALESCE`] (250 ms) between consecutive flushes, while isolated edits after quiet
//! periods schedule an off-`rAF` idle task immediately (`requestIdleCallback` bounded by
//! [`IDLE_TIMEOUT`] = 250 ms). Assistive-tech and browser consumer triggers (`a11y_press`,
//! `a11y_link`, `focusin` inside the mirror, `beforeprint`, right-click `armMenu`, `Ctrl/Cmd+F`)
//! flush immediately. Document mode (`App::web_document()`) keeps synchronous first-frame and
//! commit updates so `syncPage`/`dropStatic` see the document mirror immediately.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::time::Instant;

/// How long scrolling must stay idle before the mirror schedules its post-scroll flush.
#[doc(hidden)] pub const SCROLL_SETTLE: Duration = Duration::from_millis(150);

/// Bounded timeout for post-frame `requestIdleCallback` so ambient animation cannot starve updates.
#[doc(hidden)] pub const IDLE_TIMEOUT: Duration = Duration::from_millis(250);

/// Minimum cadence between consecutive non-scroll flushes so rapid streaming commits (e.g. 60 Hz
/// token updates) coalesce into bounded off-`rAF` patches instead of rebuilding every frame.
#[doc(hidden)] pub const COMMIT_COALESCE: Duration = Duration::from_millis(250);

/// Hard upper bound on how long a pending mirror update may stay deferred from its original
/// `dirty_since` before refusing further deferral and forcing an off-`rAF` flush.
///
/// Carrying `dirty_since` across `CommitDefer`, `ScrollDefer`, and `IdlePending` guarantees that
/// even repeating 200 ms scroll bursts on browsers without `requestIdleCallback` (250 ms fallback
/// timer) flush within `SCROLL_MAX_DEFER + IDLE_TIMEOUT` and never reset the deadline.
#[doc(hidden)] pub const SCROLL_MAX_DEFER: Duration = Duration::from_millis(750);

/// Mode of the web accessibility mirror scheduler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ScheduleState {
    /// No deferred mirror flush is pending and no recent-flush cooldown window is active.
    #[default]
    Clean,
    /// Mirror is currently clean after flushing at `flushed_at`; a new dirty commit arriving
    /// before `flushed_at + COMMIT_COALESCE` coalesces in [`Self::CommitDefer`].
    Cooldown { flushed_at: Instant },
    /// Rapid non-scroll commits arrived inside the [`COMMIT_COALESCE`] window; mirror work waits
    /// until `due` before scheduling a single off-`rAF` idle flush.
    CommitDefer {
        attempt: Attempt,
        /// When this unflushed dirty cycle first began, anchoring [`SCROLL_MAX_DEFER`].
        dirty_since: Instant,
        /// Target settle deadline (`flushed_at + COMMIT_COALESCE`, capped at `dirty_since + SCROLL_MAX_DEFER`).
        due: Instant,
    },
    /// A scroll viewport is moving or settling; all mirror builds are held until `due`
    /// (capped at `dirty_since + SCROLL_MAX_DEFER`) unless a consumer demands an immediate flush.
    ScrollDefer {
        attempt: Attempt,
        /// When this unflushed dirty cycle first began, anchoring [`SCROLL_MAX_DEFER`].
        dirty_since: Instant,
        /// Next settle deadline (`<= dirty_since + SCROLL_MAX_DEFER`).
        due: Instant,
    },
    /// The mirror is dirty and waiting for a post-frame idle callback to flush off `rAF`.
    IdlePending {
        attempt: Attempt,
        /// When this unflushed dirty cycle first began, carried across `ScrollDefer <-> IdlePending`.
        dirty_since: Instant,
        /// True once [`SCROLL_MAX_DEFER`] forced this off-`rAF` flush so incoming scroll signals
        /// cannot defer it again.
        forced: bool,
    },
    /// An authored live region's spoken text changed; waiting for the `0 ms` post-frame macrotask
    /// (`ScheduleSettle { delay: Duration::ZERO }`) to flush immediately off `rAF`, even during
    /// active motion or cooldown.
    UrgentPending { attempt: Attempt },
}

impl ScheduleState {
    /// True when no settle timer or idle callback is armed.
    #[inline]
    #[doc(hidden)] pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean | Self::Cooldown { .. })
    }
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ScheduleEvent {
    /// End of a runtime step (`sync_input`), built by `RuntimeCore::web_a11y_frame_event`.
    Frame {
        now: Instant,
        /// `App::web_document()` mode: mirror is in document coordinates and flushes synchronously.
        document: bool,
        /// Mirror differs from what was last built (commits, viewport, zoom, scroll, spatial motion, or first build).
        dirty: bool,
        /// Scroll or spatial motion is active now, or scroll / `CommitWhy::VIRTUAL` movement occurred on this frame.
        motion: bool,
        /// A non-virtual commit occurred since the last mirror build.
        non_virtual_commit: bool,
        /// An authored `El::live_region`, `role("alert")`, or `role("status")` node's spoken text changed.
        urgent_live: bool,
    },
    /// The post-motion, commit-coalesce, or `0 ms` urgent-live macrotask timer fired for `attempt`.
    SettleDue {
        attempt: Attempt,
        now: Instant,
        /// Whether scroll or spatial motion is active when the timer fired.
        scrolling: bool,
    },
    /// The post-frame idle callback fired for `attempt`.
    IdleDue {
        attempt: Attempt,
        now: Instant,
        /// Whether scroll or spatial motion is active when the idle callback ran.
        scrolling: bool,
    },
    /// An assistive-tech or browser consumer needs the mirror immediately.
    ConsumerDemand,
}

/// Actions the host performs after [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ScheduleEffect {
    /// Build, diff and send the mirror patch synchronously right now.
    FlushNow,
    /// Arm (or re-arm) the settle timer for `attempt` after `delay`.
    ScheduleSettle { attempt: Attempt, delay: Duration },
    /// Schedule a post-frame idle task (`requestIdleCallback` with `timeout`).
    ScheduleIdle { attempt: Attempt, timeout: Duration },
    /// Cancel any pending settle timer or idle callback.
    CancelTimers,
}

fn schedule_scroll_defer(
    seq: &mut Seq,
    state: &mut ScheduleState,
    dirty_since: Instant,
    now: Instant,
) -> Effects<ScheduleEffect> {
    let cap = dirty_since + SCROLL_MAX_DEFER;
    if now >= cap {
        let next = seq.next();
        *state = ScheduleState::IdlePending { attempt: next, dirty_since, forced: true };
        return Effects::one(ScheduleEffect::ScheduleIdle { attempt: next, timeout: IDLE_TIMEOUT });
    }
    let due = (now + SCROLL_SETTLE).min(cap);
    let delay = due.saturating_duration_since(now);
    let next = seq.next();
    *state = ScheduleState::ScrollDefer { attempt: next, dirty_since, due };
    Effects::one(ScheduleEffect::ScheduleSettle { attempt: next, delay })
}

/// Pure transition for [`ScheduleState`].
#[doc(hidden)] pub fn step(
    seq: &mut Seq,
    state: &mut ScheduleState,
    event: ScheduleEvent,
) -> Effects<ScheduleEffect> {
    match event {
        ScheduleEvent::ConsumerDemand => {
            let had_timers = !state.is_clean();
            *state = ScheduleState::Clean;
            if had_timers {
                Effects::two(ScheduleEffect::CancelTimers, ScheduleEffect::FlushNow)
            } else {
                Effects::one(ScheduleEffect::FlushNow)
            }
        }
        ScheduleEvent::Frame { document: true, dirty, .. } => {
            let had_timers = !state.is_clean();
            *state = ScheduleState::Clean;
            match (had_timers, dirty) {
                (false, false) => Effects::none(),
                (true, false) => Effects::one(ScheduleEffect::CancelTimers),
                (false, true) => Effects::one(ScheduleEffect::FlushNow),
                (true, true) => Effects::two(ScheduleEffect::CancelTimers, ScheduleEffect::FlushNow),
            }
        }
        ScheduleEvent::Frame { document: false, now, dirty, motion, non_virtual_commit, urgent_live } => {
            if urgent_live && dirty {
                if matches!(*state, ScheduleState::UrgentPending { .. }) {
                    return Effects::none();
                }
                let attempt = seq.next();
                *state = ScheduleState::UrgentPending { attempt };
                return Effects::one(ScheduleEffect::ScheduleSettle { attempt, delay: Duration::ZERO });
            }
            if motion {
                if !dirty && state.is_clean() {
                    return Effects::none();
                }
                match *state {
                    ScheduleState::UrgentPending { .. } | ScheduleState::IdlePending { forced: true, .. } => {
                        return Effects::none();
                    }
                    ScheduleState::IdlePending { attempt, dirty_since, forced: false } => {
                        if now >= dirty_since + SCROLL_MAX_DEFER {
                            // Refuse further deferral once max-defer elapsed; keep the already-armed
                            // idle callback and upgrade it to forced so IdleDue flushes immediately.
                            *state = ScheduleState::IdlePending { attempt, dirty_since, forced: true };
                            return Effects::none();
                        }
                        return schedule_scroll_defer(seq, state, dirty_since, now);
                    }
                    ScheduleState::CommitDefer { dirty_since, .. } => {
                        return schedule_scroll_defer(seq, state, dirty_since, now);
                    }
                    ScheduleState::ScrollDefer { attempt, dirty_since, due } => {
                        let cap = dirty_since + SCROLL_MAX_DEFER;
                        if now >= cap {
                            let next = seq.next();
                            *state = ScheduleState::IdlePending { attempt: next, dirty_since, forced: true };
                            return Effects::one(ScheduleEffect::ScheduleIdle { attempt: next, timeout: IDLE_TIMEOUT });
                        }
                        let next_due = (now + SCROLL_SETTLE).min(cap);
                        if now < due {
                            // Extend the settle deadline up to the cap without churning JS timers on every rAF frame.
                            *state = ScheduleState::ScrollDefer { attempt, dirty_since, due: next_due };
                            return Effects::none();
                        }
                        let next = seq.next();
                        let delay = next_due.saturating_duration_since(now);
                        *state = ScheduleState::ScrollDefer { attempt: next, dirty_since, due: next_due };
                        return Effects::one(ScheduleEffect::ScheduleSettle { attempt: next, delay });
                    }
                    ScheduleState::Clean | ScheduleState::Cooldown { .. } => {
                        return schedule_scroll_defer(seq, state, now, now);
                    }
                }
            }
            if !dirty {
                return match *state {
                    ScheduleState::Clean => Effects::none(),
                    ScheduleState::Cooldown { flushed_at } => {
                        if now >= flushed_at + COMMIT_COALESCE {
                            *state = ScheduleState::Clean;
                        }
                        Effects::none()
                    }
                    ScheduleState::UrgentPending { .. }
                    | ScheduleState::CommitDefer { .. }
                    | ScheduleState::ScrollDefer { .. }
                    | ScheduleState::IdlePending { .. } => {
                        *state = ScheduleState::Clean;
                        Effects::one(ScheduleEffect::CancelTimers)
                    }
                };
            }
            match *state {
                ScheduleState::UrgentPending { .. } => Effects::none(),
                ScheduleState::Clean => {
                    let attempt = seq.next();
                    *state = ScheduleState::IdlePending { attempt, dirty_since: now, forced: false };
                    Effects::one(ScheduleEffect::ScheduleIdle { attempt, timeout: IDLE_TIMEOUT })
                }
                ScheduleState::Cooldown { flushed_at } => {
                    let due = flushed_at + COMMIT_COALESCE;
                    let attempt = seq.next();
                    if now >= due {
                        *state = ScheduleState::IdlePending { attempt, dirty_since: now, forced: false };
                        Effects::one(ScheduleEffect::ScheduleIdle { attempt, timeout: IDLE_TIMEOUT })
                    } else {
                        let delay = due.saturating_duration_since(now);
                        *state = ScheduleState::CommitDefer { attempt, dirty_since: now, due };
                        Effects::one(ScheduleEffect::ScheduleSettle { attempt, delay })
                    }
                }
                ScheduleState::CommitDefer { dirty_since, due, .. } => {
                    let cap = dirty_since + SCROLL_MAX_DEFER;
                    if now >= cap {
                        let attempt = seq.next();
                        *state = ScheduleState::IdlePending { attempt, dirty_since, forced: true };
                        Effects::one(ScheduleEffect::ScheduleIdle { attempt, timeout: IDLE_TIMEOUT })
                    } else if now >= due {
                        let attempt = seq.next();
                        *state = ScheduleState::IdlePending { attempt, dirty_since, forced: false };
                        Effects::one(ScheduleEffect::ScheduleIdle { attempt, timeout: IDLE_TIMEOUT })
                    } else {
                        Effects::none()
                    }
                }
                ScheduleState::IdlePending { attempt, dirty_since, forced: false } => {
                    if now >= dirty_since + SCROLL_MAX_DEFER {
                        *state = ScheduleState::IdlePending { attempt, dirty_since, forced: true };
                    }
                    Effects::none()
                }
                ScheduleState::IdlePending { forced: true, .. } => Effects::none(),
                ScheduleState::ScrollDefer { dirty_since, due, .. } => {
                    let cap = dirty_since + SCROLL_MAX_DEFER;
                    if now >= cap {
                        let attempt = seq.next();
                        *state = ScheduleState::IdlePending { attempt, dirty_since, forced: true };
                        Effects::one(ScheduleEffect::ScheduleIdle { attempt, timeout: IDLE_TIMEOUT })
                    } else if non_virtual_commit || now >= due {
                        let attempt = seq.next();
                        *state = ScheduleState::IdlePending { attempt, dirty_since, forced: false };
                        Effects::one(ScheduleEffect::ScheduleIdle { attempt, timeout: IDLE_TIMEOUT })
                    } else {
                        Effects::none()
                    }
                }
            }
        }
        ScheduleEvent::SettleDue { attempt, now, scrolling } => match *state {
            ScheduleState::UrgentPending { attempt: expected } if attempt == expected => {
                *state = ScheduleState::Cooldown { flushed_at: now };
                Effects::one(ScheduleEffect::FlushNow)
            }
            ScheduleState::CommitDefer { attempt: expected, dirty_since, due } if attempt == expected => {
                let cap = dirty_since + SCROLL_MAX_DEFER;
                if now >= cap {
                    let next = seq.next();
                    *state = ScheduleState::IdlePending { attempt: next, dirty_since, forced: true };
                    Effects::one(ScheduleEffect::ScheduleIdle { attempt: next, timeout: IDLE_TIMEOUT })
                } else if scrolling {
                    schedule_scroll_defer(seq, state, dirty_since, now)
                } else if now < due {
                    let remaining = due.saturating_duration_since(now);
                    let next = seq.next();
                    *state = ScheduleState::CommitDefer { attempt: next, dirty_since, due };
                    Effects::one(ScheduleEffect::ScheduleSettle { attempt: next, delay: remaining })
                } else {
                    let next = seq.next();
                    *state = ScheduleState::IdlePending { attempt: next, dirty_since, forced: false };
                    Effects::one(ScheduleEffect::ScheduleIdle { attempt: next, timeout: IDLE_TIMEOUT })
                }
            }
            ScheduleState::ScrollDefer { attempt: expected, dirty_since, due } if attempt == expected => {
                let cap = dirty_since + SCROLL_MAX_DEFER;
                if now >= cap {
                    let next = seq.next();
                    *state = ScheduleState::IdlePending { attempt: next, dirty_since, forced: true };
                    Effects::one(ScheduleEffect::ScheduleIdle { attempt: next, timeout: IDLE_TIMEOUT })
                } else if scrolling {
                    schedule_scroll_defer(seq, state, dirty_since, now)
                } else if now < due {
                    let remaining = due.saturating_duration_since(now);
                    let next = seq.next();
                    *state = ScheduleState::ScrollDefer { attempt: next, dirty_since, due };
                    Effects::one(ScheduleEffect::ScheduleSettle { attempt: next, delay: remaining })
                } else {
                    let next = seq.next();
                    *state = ScheduleState::IdlePending { attempt: next, dirty_since, forced: false };
                    Effects::one(ScheduleEffect::ScheduleIdle { attempt: next, timeout: IDLE_TIMEOUT })
                }
            }
            _ => Effects::none(),
        },
        ScheduleEvent::IdleDue { attempt, now, scrolling } => match *state {
            ScheduleState::IdlePending { attempt: expected, dirty_since, forced } if attempt == expected => {
                if scrolling && !forced && now < dirty_since + SCROLL_MAX_DEFER {
                    schedule_scroll_defer(seq, state, dirty_since, now)
                } else {
                    *state = ScheduleState::Cooldown { flushed_at: now };
                    Effects::one(ScheduleEffect::FlushNow)
                }
            }
            _ => Effects::none(),
        },
    }
}
