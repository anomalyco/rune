//! Poll, capture-control and effect-execution methods of [`PerfPanelState`].

use std::rc::Rc;

use rune::machine::Effects;
use rune::time::Instant;

use crate::ui::lifecycle::{
    CaptureLease, PanelEffect, PanelEvent, PanelLifecycle, pick_frozen_process, step_lifecycle,
};
use crate::ui::observer::{
    PerfProcessFeed, SelfDraw, WakeSlot, active_budget_ms, extract_published_host_spans,
};
use crate::ui::ring::{CeilEvent, base_ceil_for_budget, step_ceil};
use crate::ui::snapshot::project_live_snapshot_with_origin;
use crate::{Capture, Control};

use super::{PanelPollOutcome, PerfPanelState};

impl PerfPanelState {
    pub(super) fn poll_displayed(
        &mut self,
        displayed: bool,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
        app_changed: bool,
    ) -> PanelPollOutcome {
        if matches!(self.lifecycle, PanelLifecycle::Seeded { .. }) {
            return PanelPollOutcome::default();
        }
        let mut outcome = PanelPollOutcome {
            cancel_wake: self.take_cancel_wake(),
            ..PanelPollOutcome::default()
        };
        if !displayed && matches!(self.lifecycle, PanelLifecycle::Hidden { .. }) {
            return outcome;
        }

        let (capture, raw_gen, ceil_ms) = {
            let c = self.observer.core.borrow();
            (
                c.monitor.snapshot(now).capture(),
                c.raw_gen,
                c.ceil_state.rung_ms(),
            )
        };
        if capture != Capture::Frozen
            && let Some(lease) = &self.lease
        {
            feed.ingest_latest();
            feed.request_if_due(lease, now);
        }
        let needs_frozen_fallback = capture == Capture::Frozen
            && match &self.lifecycle {
                PanelLifecycle::Visible {
                    capture_lease: CaptureLease::Live,
                    ..
                } => true,
                PanelLifecycle::Hidden {
                    retained,
                    retained_history,
                    ..
                } => displayed && (retained.is_none() || retained_history.is_none()),
                _ => false,
            };
        let fallback_process = needs_frozen_fallback.then(|| feed.metrics());
        let fallback_history = needs_frozen_fallback.then(|| Box::new(feed.history().clone()));

        let fx = step_lifecycle(
            &mut self.lifecycle,
            PanelEvent::Poll {
                displayed,
                app_changed,
                clock,
                now,
                capture,
                raw_gen,
                ceil_ms,
                proc_rev: feed.revision(),
                fallback_process,
                fallback_history,
            },
        );
        self.run_poll_effects(fx, feed, now, clock, &mut outcome);
        outcome
    }

    /// Applies an explicit capture [`Control`] command (`Arm`, `Freeze`, `Resume`, `Clear`).
    ///
    /// Releases the [`crate::SamplingLease`] immediately on [`Control::Freeze`] and re-acquires it on
    /// [`Control::Resume`] / [`Control::Arm`] while visible.
    pub fn control(&mut self, cmd: Control, at: Instant, feed: &PerfProcessFeed) {
        let (capture_after, next_fp, next_spans, raw_gen) = {
            let mut core = self.observer.core.borrow_mut();
            core.monitor.control(cmd, at);
            if cmd == Control::Clear {
                let base = base_ceil_for_budget(active_budget_ms(&core));
                core.live_ring.clear();
                step_ceil(&mut core.ceil_state, CeilEvent::Clear { base_ceil: base });
            }
            if matches!(cmd, Control::Clear | Control::Resume) {
                self.observer.reset_live_chart_pace(&mut core);
            }
            core.raw_gen = core.raw_gen.wrapping_add(1);
            let snap = core.monitor.snapshot(at);
            let spans = extract_published_host_spans(&core.monitor, at).map(Rc::new);
            (
                snap.capture(),
                snap.fast_paths().map(Rc::new),
                spans,
                core.raw_gen,
            )
        };
        self.fast_paths = next_fp;
        self.host_spans = next_spans;
        let entering_frozen = capture_after == Capture::Frozen
            && matches!(
                self.lifecycle,
                PanelLifecycle::Visible {
                    capture_lease: CaptureLease::Live,
                    ..
                }
            );
        let fallback_process = entering_frozen.then(|| feed.metrics());
        let fallback_history = entering_frozen.then(|| Box::new(feed.history().clone()));
        // Project the frozen snapshot immediately (with full `frames`) so switching `Live -> Frozen`
        // never renders a stale-empty `frames` slice between `control(Control::Freeze)` and poll.
        let frozen_snapshot = if capture_after == Capture::Frozen
            && let PanelLifecycle::Visible {
                capture_lease,
                published,
                counters,
                ..
            } = &self.lifecycle
        {
            let process = match capture_lease {
                CaptureLease::Frozen {
                    retained_process, ..
                } => retained_process.clone(),
                CaptureLease::Live => pick_frozen_process(published, fallback_process.clone()),
            };
            let next_win_rev = counters.win_rev.wrapping_add(1);
            let core = self.observer.core.borrow();
            Some(Rc::new(project_live_snapshot_with_origin(
                &core.monitor,
                at,
                core.origin,
                next_win_rev,
                core.ceil_state.rung_ms(),
                process,
            )))
        } else {
            None
        };
        for effect in step_lifecycle(
            &mut self.lifecycle,
            PanelEvent::ControlApplied {
                capture_after,
                at,
                raw_gen,
                fallback_process,
                fallback_history,
                frozen_snapshot,
            },
        ) {
            match effect {
                PanelEffect::AcquireLease if self.lease.is_none() => {
                    self.lease = Some(feed.sampler().subscribe());
                }
                other => self.apply_common_effect(other, None, None),
            }
        }
    }

    pub(super) fn take_cancel_wake(&mut self) -> bool {
        if self.wake_slot == WakeSlot::CancelPending {
            self.wake_slot = WakeSlot::Synced;
            true
        } else {
            false
        }
    }

    pub(super) fn step_non_publish(&mut self, event: PanelEvent, rest_at: Option<Instant>) {
        for effect in step_lifecycle(&mut self.lifecycle, event) {
            self.apply_common_effect(effect, rest_at, None);
        }
    }

    fn apply_common_effect(
        &mut self,
        effect: PanelEffect,
        rest_at: Option<Instant>,
        outcome: Option<&mut PanelPollOutcome>,
    ) {
        match effect {
            PanelEffect::SetGateVisible(vis) => {
                let mut core = self.observer.core.borrow_mut();
                core.monitor.set_visible(vis);
                if !vis {
                    core.self_draw = SelfDraw::Normal;
                }
            }
            PanelEffect::DropLease => {
                self.lease = None;
                self.observer.core.borrow_mut().self_draw = SelfDraw::Normal;
            }
            PanelEffect::NoteRest => {
                if let Some(at) = rest_at {
                    self.with_monitor(|m| m.rest(at));
                }
            }
            PanelEffect::WakeAt(due) => {
                if let Some(out) = outcome {
                    out.wake_at = Some(due);
                    out.cancel_wake = false;
                }
            }
            PanelEffect::CancelWake => match outcome {
                Some(out) if out.wake_at.is_none() => out.cancel_wake = true,
                Some(_) => {}
                None => self.wake_slot = WakeSlot::CancelPending,
            },
            PanelEffect::SuppressNextSelfDraw if outcome.is_some() => {
                self.observer.core.borrow_mut().self_draw = SelfDraw::IgnoreNextUnprompted;
            }
            _ => {}
        }
    }

    fn run_poll_effects(
        &mut self,
        fx: Effects<PanelEffect>,
        feed: &mut PerfProcessFeed,
        now: Instant,
        clock: f64,
        outcome: &mut PanelPollOutcome,
    ) {
        for effect in fx {
            match effect {
                PanelEffect::AcquireLease if self.lease.is_none() => {
                    let lease = feed.sampler().subscribe();
                    feed.request_if_due(&lease, now);
                    self.lease = Some(lease);
                }
                PanelEffect::Publish {
                    next_win_rev,
                    has_new_win,
                    settle_due,
                    only_settle,
                    self_only_draw,
                } => {
                    let process = match &self.lifecycle {
                        PanelLifecycle::Visible {
                            capture_lease:
                                CaptureLease::Frozen {
                                    retained_process, ..
                                },
                            ..
                        } => retained_process.clone(),
                        _ => feed.metrics(),
                    };
                    let (snap, next_fp, next_spans, raw_gen) = {
                        let core = self.observer.core.borrow();
                        let s = project_live_snapshot_with_origin(
                            &core.monitor,
                            now,
                            core.origin,
                            next_win_rev,
                            core.ceil_state.rung_ms(),
                            process,
                        );
                        let fp = core.monitor.snapshot(now).fast_paths().map(Rc::new);
                        let spans = extract_published_host_spans(&core.monitor, now).map(Rc::new);
                        (Rc::new(s), fp, spans, core.raw_gen)
                    };
                    let unchanged_settle = only_settle
                        && matches!(
                            &self.lifecycle,
                            PanelLifecycle::Visible { published, .. }
                                if published
                                    .snapshot()
                                    .is_some_and(|p| p.window.activity == snap.window.activity)
                        );
                    let post_fx = if unchanged_settle {
                        step_lifecycle(&mut self.lifecycle, PanelEvent::SettleNoChange)
                    } else {
                        self.fast_paths = next_fp;
                        self.host_spans = next_spans;
                        self.observer.flush_live_chart_pace(now);
                        outcome.changed = true;
                        step_lifecycle(
                            &mut self.lifecycle,
                            PanelEvent::Published {
                                snapshot: snap,
                                now,
                                clock,
                                raw_gen,
                                win_rev: next_win_rev,
                                has_new_win,
                                settle_due,
                                self_only_draw,
                            },
                        )
                    };
                    for e in post_fx {
                        self.apply_common_effect(e, None, Some(outcome));
                    }
                }
                other => self.apply_common_effect(other, Some(now), Some(outcome)),
            }
        }
    }
}
