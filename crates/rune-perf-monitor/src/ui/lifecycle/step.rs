//! Pure transition function for [`super::PanelLifecycle`].

use rune::machine::Effects;

use crate::ui::snapshot::ProcessMetrics;
use crate::{Activity, Capture};

use super::phase::pick_frozen_process;
use super::poll::{VisiblePoll, poll_visible};
use super::{
    CaptureLease, ControlSync, IdleTimer, PanelEffect, PanelEvent, PanelLifecycle, PublishedPhase,
};

const IDLE_SETTLE_SECS: f64 = 2.15;

/// Advances [`PanelLifecycle`] without performing I/O, timers, or lease mutation inline.
pub fn step_lifecycle(state: &mut PanelLifecycle, event: PanelEvent) -> Effects<PanelEffect> {
    let mut fx = Effects::none();
    match (std::mem::take(state), event) {
        (PanelLifecycle::Seeded { pub_rev, .. }, PanelEvent::InstallSeeded(next)) => {
            *state = PanelLifecycle::Seeded {
                snapshot: next,
                pub_rev: pub_rev.wrapping_add(1).max(1),
            };
        }
        (prev, PanelEvent::InstallSeeded(next)) => {
            let next_rev = match &prev {
                PanelLifecycle::Hidden { counters, .. }
                | PanelLifecycle::Visible { counters, .. } => {
                    counters.pub_rev.wrapping_add(1).max(1)
                }
                PanelLifecycle::Seeded { pub_rev, .. } => pub_rev.wrapping_add(1).max(1),
            };
            if let PanelLifecycle::Visible { timer, .. } = &prev {
                fx.push(PanelEffect::SetGateVisible(false));
                fx.push(PanelEffect::DropLease);
                if *timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                }
            }
            *state = PanelLifecycle::Seeded {
                snapshot: next,
                pub_rev: next_rev,
            };
        }
        (PanelLifecycle::Seeded { .. }, PanelEvent::Close | PanelEvent::Hide { .. }) => {
            *state = PanelLifecycle::default();
        }
        (seeded @ PanelLifecycle::Seeded { .. }, _) => {
            *state = seeded;
        }
        (
            PanelLifecycle::Hidden {
                retained,
                retained_history,
                counters,
            },
            PanelEvent::Hide { .. },
        ) => {
            *state = PanelLifecycle::Hidden {
                retained,
                retained_history,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                counters,
                ..
            },
            PanelEvent::Hide { fallback_history },
        ) => {
            fx.push(PanelEffect::SetGateVisible(false));
            fx.push(PanelEffect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            let retained_history = match capture_lease {
                CaptureLease::Frozen {
                    retained_history, ..
                } => retained_history.or(fallback_history),
                CaptureLease::Live => None,
            };
            *state = PanelLifecycle::Hidden {
                retained: published.snapshot().cloned(),
                retained_history,
                counters,
            };
        }
        (
            PanelLifecycle::Hidden {
                retained, counters, ..
            },
            PanelEvent::Close,
        ) => {
            *state = PanelLifecycle::Hidden {
                retained,
                retained_history: None,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                timer,
                published,
                counters,
                ..
            },
            PanelEvent::Close,
        ) => {
            fx.push(PanelEffect::SetGateVisible(false));
            fx.push(PanelEffect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            *state = PanelLifecycle::Hidden {
                retained: published.snapshot().cloned(),
                retained_history: None,
                counters,
            };
        }
        (hidden @ PanelLifecycle::Hidden { .. }, PanelEvent::Rest) => {
            *state = hidden;
        }
        (
            PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                control_sync,
                counters,
            },
            PanelEvent::Rest,
        ) => {
            if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                *state = PanelLifecycle::Visible {
                    capture_lease,
                    timer,
                    published,
                    control_sync,
                    counters,
                };
            } else {
                fx.push(PanelEffect::NoteRest);
                if timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                }
                let next_sync = match control_sync {
                    ControlSync::NeedsPublish => ControlSync::NeedsPublish,
                    ControlSync::Clean | ControlSync::ActivityOnly => ControlSync::ActivityOnly,
                };
                // Never schedule a wake from `on_rest`; wait for a real user wake.
                *state = PanelLifecycle::Visible {
                    capture_lease,
                    timer: IdleTimer::Quiet,
                    published,
                    control_sync: next_sync,
                    counters,
                };
            }
        }
        (
            PanelLifecycle::Hidden {
                retained,
                retained_history,
                mut counters,
            },
            PanelEvent::ControlApplied { capture_after, .. },
        ) => {
            counters.last_capture = capture_after;
            let retained_history = if capture_after == Capture::Frozen {
                retained_history
            } else {
                None
            };
            *state = PanelLifecycle::Hidden {
                retained,
                retained_history,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                mut capture_lease,
                mut timer,
                mut published,
                mut counters,
                ..
            },
            PanelEvent::ControlApplied {
                capture_after,
                at,
                raw_gen,
                fallback_process,
                fallback_history,
                frozen_snapshot,
            },
        ) => {
            counters.last_capture = capture_after;
            let mut control_sync = ControlSync::NeedsPublish;
            if capture_after == Capture::Frozen {
                if matches!(capture_lease, CaptureLease::Live) {
                    let retained_process = pick_frozen_process(&published, fallback_process);
                    capture_lease = CaptureLease::Frozen {
                        retained_process,
                        retained_history: fallback_history,
                    };
                    fx.push(PanelEffect::DropLease);
                }
                if timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                    timer = IdleTimer::Quiet;
                }
                if let Some(snap) = frozen_snapshot {
                    let at_clock = match &published {
                        PublishedPhase::Warming { at_clock, .. }
                        | PublishedPhase::Steady { at_clock, .. } => *at_clock,
                        PublishedPhase::Initial => 0.0,
                    };
                    counters.win_rev = snap.window.revision;
                    counters.pub_rev = counters.pub_rev.wrapping_add(1);
                    counters.last_raw_gen = raw_gen;
                    counters.last_proc_rev = snap.process.revision;
                    published = PublishedPhase::from_snapshot(snap, at, at_clock);
                    control_sync = ControlSync::Clean;
                }
            } else if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                capture_lease = CaptureLease::Live;
                fx.push(PanelEffect::AcquireLease);
            }
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                control_sync,
                counters,
            };
        }
        (
            PanelLifecycle::Hidden {
                retained,
                retained_history,
                counters,
            },
            PanelEvent::Poll {
                displayed: false, ..
            },
        ) => {
            *state = PanelLifecycle::Hidden {
                retained,
                retained_history,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                counters,
                ..
            },
            PanelEvent::Poll {
                displayed: false,
                fallback_history,
                ..
            },
        ) => {
            fx.push(PanelEffect::SetGateVisible(false));
            fx.push(PanelEffect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            let retained_history = match capture_lease {
                CaptureLease::Frozen {
                    retained_history, ..
                } => retained_history.or(fallback_history),
                CaptureLease::Live => None,
            };
            *state = PanelLifecycle::Hidden {
                retained: published.snapshot().cloned(),
                retained_history,
                counters,
            };
        }
        (
            PanelLifecycle::Hidden {
                retained,
                retained_history,
                mut counters,
            },
            PanelEvent::Poll {
                displayed: true,
                capture,
                fallback_process,
                fallback_history,
                ..
            },
        ) => {
            fx.push(PanelEffect::SetGateVisible(true));
            counters.last_capture = capture;
            let capture_lease = if capture == Capture::Frozen {
                let retained_process = retained
                    .as_ref()
                    .map(|s| s.process.clone())
                    .or(fallback_process)
                    .unwrap_or_else(ProcessMetrics::empty);
                CaptureLease::Frozen {
                    retained_process,
                    retained_history: retained_history.or(fallback_history),
                }
            } else {
                fx.push(PanelEffect::AcquireLease);
                CaptureLease::Live
            };
            let next_win_rev = counters.win_rev.wrapping_add(1);
            fx.push(PanelEffect::Publish {
                next_win_rev,
                has_new_win: true,
                settle_due: false,
                only_settle: false,
                self_only_draw: false,
            });
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer: IdleTimer::Quiet,
                published: PublishedPhase::Initial,
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                mut capture_lease,
                mut timer,
                published,
                control_sync,
                mut counters,
            },
            PanelEvent::Poll {
                displayed: true,
                app_changed,
                clock,
                now,
                capture,
                raw_gen,
                ceil_ms,
                proc_rev,
                fallback_process,
                fallback_history,
            },
        ) => {
            poll_visible(
                &mut fx,
                &mut capture_lease,
                &mut timer,
                &published,
                control_sync,
                &mut counters,
                VisiblePoll {
                    app_changed,
                    clock,
                    now,
                    capture,
                    raw_gen,
                    ceil_ms,
                    proc_rev,
                    fallback_process,
                    fallback_history,
                },
            );
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                control_sync,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                capture_lease,
                timer: prev_timer,
                mut counters,
                ..
            },
            PanelEvent::Published {
                snapshot,
                now,
                clock,
                raw_gen,
                win_rev,
                has_new_win,
                settle_due,
                self_only_draw,
            },
        ) => {
            let next_activity = snapshot.window.activity;
            let next_capture = snapshot.window.capture;
            let has_frames = snapshot.window.has_frames();
            counters.win_rev = win_rev;
            counters.last_raw_gen = raw_gen;
            counters.last_proc_rev = snapshot.process.revision;
            counters.pub_rev = counters.pub_rev.wrapping_add(1);

            let needs_settle = next_capture != Capture::Frozen
                && match next_activity {
                    Activity::Active { .. } | Activity::PhantomWake { .. } => true,
                    Activity::Unknown => has_frames || has_new_win,
                    Activity::Rest => !settle_due,
                    Activity::Idle => false,
                };
            let timer = if needs_settle {
                match prev_timer {
                    IdleTimer::IdleSettle { due_clock } if due_clock > clock + 1e-6 => {
                        IdleTimer::IdleSettle { due_clock }
                    }
                    _ => {
                        let due_clock = clock + IDLE_SETTLE_SECS;
                        fx.push(PanelEffect::WakeAt(due_clock));
                        IdleTimer::IdleSettle { due_clock }
                    }
                }
            } else {
                if prev_timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                }
                IdleTimer::Quiet
            };
            if self_only_draw {
                fx.push(PanelEffect::SuppressNextSelfDraw);
            }
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer,
                published: PublishedPhase::from_snapshot(snapshot, now, clock),
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                control_sync,
                counters,
            },
            PanelEvent::SettleNoChange,
        ) => {
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer: IdleTimer::Quiet,
                published,
                control_sync,
                counters,
            };
        }
        (other, PanelEvent::Published { .. } | PanelEvent::SettleNoChange) => {
            *state = other;
        }
    }
    fx
}
