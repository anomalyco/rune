//! Visible-panel poll decision for [`super::step_lifecycle`].

use rune::machine::Effects;
use rune::time::Instant;

use crate::ui::snapshot::ProcessMetrics;
use crate::{Capture, ProcessHistory};

use super::phase::pick_frozen_process;
use super::{CaptureLease, ControlSync, IdleTimer, LifecycleCounters, PanelEffect, PublishedPhase};

/// Poll inputs for a visible panel, bundled to keep [`poll_visible`] under the argument limit.
pub(super) struct VisiblePoll {
    pub(super) app_changed: bool,
    pub(super) clock: f64,
    pub(super) now: Instant,
    pub(super) capture: Capture,
    pub(super) raw_gen: u64,
    pub(super) ceil_ms: f32,
    pub(super) proc_rev: u64,
    pub(super) fallback_process: Option<ProcessMetrics>,
    pub(super) fallback_history: Option<Box<ProcessHistory>>,
}

/// Decides whether a displayed `Visible` panel publishes, arms a trailing flush, or does nothing.
pub(super) fn poll_visible(
    fx: &mut Effects<PanelEffect>,
    capture_lease: &mut CaptureLease,
    timer: &mut IdleTimer,
    published: &PublishedPhase,
    control_sync: ControlSync,
    counters: &mut LifecycleCounters,
    poll: VisiblePoll,
) {
    let VisiblePoll {
        app_changed,
        clock,
        now,
        capture,
        raw_gen,
        ceil_ms,
        proc_rev,
        fallback_process,
        fallback_history,
    } = poll;
    let trigger_fired =
        counters.last_capture == Capture::ArmedTrigger && capture == Capture::Frozen;
    counters.last_capture = capture;

    if capture == Capture::Frozen {
        if matches!(*capture_lease, CaptureLease::Live) {
            let retained_process = pick_frozen_process(published, fallback_process);
            *capture_lease = CaptureLease::Frozen {
                retained_process,
                retained_history: fallback_history,
            };
            fx.push(PanelEffect::DropLease);
        }
    } else if matches!(*capture_lease, CaptureLease::Frozen { .. }) {
        *capture_lease = CaptureLease::Live;
        fx.push(PanelEffect::AcquireLease);
    }

    let effective_proc_rev = match &*capture_lease {
        CaptureLease::Live => proc_rev,
        CaptureLease::Frozen {
            retained_process, ..
        } => retained_process.revision,
    };
    let has_new_win = raw_gen != counters.last_raw_gen;
    let has_new_proc = effective_proc_rev != counters.last_proc_rev;
    let interval_ok = published.interval_elapsed(now);
    let ceil_rose = published.ceil_rose(ceil_ms);
    let trailing_due = matches!(
        *timer,
        IdleTimer::TrailingFlush { due_clock } if clock + 1e-6 >= due_clock
    );
    let settle_due = matches!(
        *timer,
        IdleTimer::IdleSettle { due_clock } if clock + 1e-6 >= due_clock
    );
    let control_dirty = control_sync == ControlSync::NeedsPublish;
    let activity_dirty = control_sync == ControlSync::ActivityOnly;
    let immediate = matches!(*published, PublishedPhase::Initial)
        || control_dirty
        || trigger_fired
        || ceil_rose;
    // poll_displayed ingests completed samples and requests new ones on host polls.
    // The 1 Hz limit is a ceiling, not a timer: a sleeping host takes no new samples.
    // Keep revisions from other windows or incidental polls pending without a redraw
    // or wake. Activity, rest and controls flush them on the next poll.
    let quiet = *timer == IdleTimer::Quiet;
    if quiet && !has_new_win && !app_changed && !immediate && !activity_dirty {
        return;
    }
    let should_publish = immediate
        || activity_dirty
        || (quiet && has_new_proc)
        || ((has_new_win || has_new_proc) && interval_ok)
        || trailing_due
        || settle_due;

    if should_publish {
        let bump_win_rev = immediate || has_new_win;
        let next_win_rev = if bump_win_rev {
            counters.win_rev.wrapping_add(1)
        } else {
            counters.win_rev
        };
        let only_settle = (settle_due || trailing_due)
            && !immediate
            && !activity_dirty
            && !has_new_win
            && !has_new_proc;
        fx.push(PanelEffect::Publish {
            next_win_rev,
            has_new_win,
            settle_due,
            only_settle,
            self_only_draw: !app_changed,
        });
    } else if (has_new_win || (has_new_proc && published.is_warming()))
        && !interval_ok
        && capture != Capture::Frozen
        && !matches!(*timer, IdleTimer::TrailingFlush { .. })
    {
        let due_clock = published.trailing_due_clock(clock);
        fx.push(PanelEffect::WakeAt(due_clock));
        *timer = IdleTimer::TrailingFlush { due_clock };
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "poll_tests.rs"]
mod tests;
