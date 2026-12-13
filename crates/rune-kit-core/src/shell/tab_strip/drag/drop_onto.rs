//! Drop-onto-tab 25% / 50% / 25% band resolution and hover dwell state shared by in-strip drags
//! and incoming cross-strip drags (`TabDragState::set_incoming`).

use std::time::Duration;

use rune::{Anim, AnimExt};

use super::super::auto_scroll;
use super::TabDragState;

/// Leading and trailing edge-band fraction for drop-onto-enabled tabs (`0.25` leading / `0.50`
/// middle / `0.25` trailing), matching `SortableList`.
const DROP_ONTO_EDGE_FRACTION: f32 = 0.25;

/// Default hover dwell before hovering a tab's middle band latches as a drop-onto target.
pub(in super::super) const DEFAULT_DROP_ONTO_DWELL: Duration = Duration::from_millis(300);

/// Accent tint alpha painted on a latched drop-onto target tab, matching `SortableList`.
pub(in super::super) const DROP_TARGET_FILL_ALPHA: f32 = 0.14;

/// Focus-ring border width painted on a latched drop-onto target tab, matching `SortableList`.
pub(in super::super) const DROP_TARGET_BORDER_WIDTH: f32 = 1.5;

/// Floating-point tolerance (seconds) matching `PressRepeat`'s due check so a dwell scheduled via
/// `Tx::drag_repeat_after` latches on the exact repeat frame without an extra microsecond tick.
const DWELL_EPS_SECS: f64 = 1e-6;

/// Drop-onto dwell state for an active in-strip single-tab reorder drag.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum DropOntoDwell {
    #[default]
    None,
    /// Hovering eligible tab `target`'s middle 50% band since runtime clock `since` (seconds).
    Pending { target: usize, since: f64 },
    /// Dwell elapsed: tab `target` is latched as the drop-onto target.
    Latched { target: usize },
}

impl DropOntoDwell {
    /// Returns the latched drop-onto target index, if dwell has completed.
    #[inline]
    pub(super) fn latched(self) -> Option<usize> {
        match self {
            Self::Latched { target } => Some(target),
            Self::None | Self::Pending { .. } => None,
        }
    }
}

/// Drop-onto dwell state for an incoming cross-strip drag (`TabDragState::set_incoming`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum IncomingDwell {
    #[default]
    Idle,
    /// Waiting for delayed completion `token` on the strip's dwell sentinel for tab `index`.
    Armed { index: usize, token: u64 },
    /// Dwell elapsed (or `Duration::ZERO`): tab `index` is latched as `incoming_target()`.
    Latched { index: usize },
}

/// Outcome of advancing the incoming drop-onto dwell state for one strip build.
pub(in super::super) struct IncomingStep {
    /// `true` when an incoming target is latched (so no incoming gap should open).
    pub latched: bool,
    /// Animation spec for the strip's hidden incoming-dwell sentinel binding.
    pub dwell_anim: Anim,
}

/// Resolves whether pointer position `grab_along + along` (relative to dragged tab `from` inside
/// partition `lo..hi`) falls inside the middle 50% band (`[0.25, 0.75)`) of an eligible other tab.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_in_strip_drop_onto(
    pitches: &[f32],
    drop_onto: &[bool],
    from: usize,
    lo: usize,
    hi: usize,
    gap: f32,
    grab_along: f32,
    along: f32,
) -> Option<usize> {
    if drop_onto.is_empty() || !grab_along.is_finite() || !along.is_finite() {
        return None;
    }
    let len_p = pitches.len();
    let start_i = lo.min(len_p);
    let end_i = hi.min(len_p);
    let from_clamped = from.clamp(start_i, end_i);
    let from_start: f32 = pitches[start_i..from_clamped].iter().copied().sum();
    let pointer_pos = from_start + grab_along + along;
    let mut cursor = 0.0;
    for (j, &pitch) in pitches.iter().enumerate().take(end_i).skip(start_i) {
        if pitch <= 0.0 {
            continue;
        }
        let tab_len = (pitch - gap).max(0.0);
        if j != from && tab_len > 0.0 && drop_onto.get(j).copied().unwrap_or(false) {
            let mid_start = cursor + tab_len * DROP_ONTO_EDGE_FRACTION;
            let mid_end = cursor + tab_len * (1.0 - DROP_ONTO_EDGE_FRACTION);
            if pointer_pos >= mid_start && pointer_pos < mid_end {
                return Some(j);
            }
        }
        cursor += pitch;
    }
    None
}

/// Advances in-strip drop-onto dwell for `candidate` at runtime clock `now` (seconds), returning
/// the next dwell state and optional remaining wait to schedule via `Tx::drag_repeat_after`.
pub(super) fn step_in_strip_dwell(
    prev: DropOntoDwell,
    candidate: Option<usize>,
    dwell: Duration,
    now: f64,
) -> (DropOntoDwell, Option<Duration>) {
    let Some(target) = candidate else {
        return (DropOntoDwell::None, None);
    };
    if dwell.is_zero() {
        return (DropOntoDwell::Latched { target }, None);
    }
    match prev {
        DropOntoDwell::Latched { target: cur } if cur == target => {
            (DropOntoDwell::Latched { target }, None)
        }
        DropOntoDwell::Pending { target: cur, since } if cur == target => {
            let dwell_secs = dwell.as_secs_f64();
            let elapsed = (now - since).max(0.0);
            if elapsed + DWELL_EPS_SECS >= dwell_secs {
                (DropOntoDwell::Latched { target }, None)
            } else {
                let rem = Duration::try_from_secs_f64((dwell_secs - elapsed).max(0.0)).unwrap_or(dwell);
                (DropOntoDwell::Pending { target, since }, Some(rem))
            }
        }
        _ => (DropOntoDwell::Pending { target, since: now }, Some(dwell)),
    }
}

/// Resolves whether an incoming drag at window `point` falls inside the middle 50% band
/// (`[0.25, 0.75)`) of a visible, drop-onto-eligible tab using resting (`N`-tab) pitches.
pub(in super::super) fn resolve_incoming_drop_onto(
    pitches: &[f32],
    room: &[f32],
    gap: f32,
    drop_onto: &[bool],
    point: [f32; 2],
    auto: &auto_scroll::View,
    vertical: bool,
) -> Option<usize> {
    if drop_onto.is_empty() {
        return None;
    }
    let vp = auto_scroll::rect(auto);
    if vp[2] <= 0.0 && vp[3] <= 0.0 {
        return None;
    }
    let a = usize::from(vertical);
    let along = point[a] - vp[a] + auto_scroll::offset(auto, vertical);
    if !along.is_finite() {
        return None;
    }
    let mut start = 0.0;
    for (i, &pitch) in pitches.iter().enumerate() {
        start += room.get(i).copied().unwrap_or(0.0);
        if pitch <= 0.0 {
            continue;
        }
        let tab_len = (pitch - gap).max(0.0);
        if tab_len > 0.0 && drop_onto.get(i).copied().unwrap_or(false) {
            let mid_start = start + tab_len * DROP_ONTO_EDGE_FRACTION;
            let mid_end = start + tab_len * (1.0 - DROP_ONTO_EDGE_FRACTION);
            if along >= mid_start && along < mid_end {
                return Some(i);
            }
        }
        start += pitch;
    }
    None
}

fn dwell_sentinel_anim(dwell: Duration, token: u64) -> Anim {
    let secs = dwell.as_secs_f32().max(1e-6);
    Anim::INSTANT.delay(secs).merge().completion(token)
}

/// Advances incoming drop-onto dwell state for `candidate` and configures the strip's dwell
/// sentinel binding.
pub(in super::super) fn step_incoming_dwell(
    drag: &mut TabDragState,
    candidate: Option<usize>,
    dwell: Duration,
    auto: &auto_scroll::View,
) -> IncomingStep {
    let Some(index) = candidate else {
        drag.set_incoming_dwell(IncomingDwell::Idle);
        auto_scroll::cancel_dwell(auto);
        return IncomingStep { latched: false, dwell_anim: Anim::INSTANT };
    };
    if dwell.is_zero() {
        drag.latch_incoming_target(index);
        auto_scroll::cancel_dwell(auto);
        return IncomingStep { latched: true, dwell_anim: Anim::INSTANT };
    }
    match drag.incoming_dwell() {
        IncomingDwell::Latched { index: cur } if cur == index => {
            drag.latch_incoming_target(index);
            auto_scroll::cancel_dwell(auto);
            IncomingStep { latched: true, dwell_anim: Anim::INSTANT }
        }
        IncomingDwell::Armed { index: cur, token } if cur == index => {
            IncomingStep { latched: false, dwell_anim: dwell_sentinel_anim(dwell, token) }
        }
        _ => {
            let token = auto_scroll::next_dwell_token(auto);
            drag.set_incoming_dwell(IncomingDwell::Armed { index, token });
            auto_scroll::start_dwell(auto);
            IncomingStep { latched: false, dwell_anim: dwell_sentinel_anim(dwell, token) }
        }
    }
}
