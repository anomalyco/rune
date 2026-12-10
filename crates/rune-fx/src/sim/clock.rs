//! Fixed-timestep clock and amortized warmup scheduler for fire simulation grids.

use super::{DT, MAX_STEPS, WARMUP_STEPS};

/// Whether a planned run continues from the grid's last state or clears it on the first step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Start {
    Continue,
    Reset,
}

impl Start {
    pub(super) fn is_reset(self) -> bool {
        matches!(self, Start::Reset)
    }
}

/// Per-grid simulation time state, committed only when `Sims::record` encodes the planned steps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct SimClock {
    /// Sim time of `views[cur]`; `None` until the first step is recorded.
    pub(super) t: Option<f32>,
    /// Last scheduled target time (or initial anchor while frozen during warmup), used to detect
    /// backwards time jumps even mid-warmup while `t < target`.
    pub(super) target: Option<f32>,
    /// Remaining fixed `DT` warmup steps before entering steady-state `MAX_STEPS` cadence.
    pub(super) warmup_remaining: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Scheduled {
    pub(super) steps: usize,
    pub(super) start: Start,
    /// Anchor time such that step `k` (`0..steps`) runs at `step_time(anchor, tail_steps, k)`.
    pub(super) anchor: f32,
    /// Steps remaining until `anchor` before this batch (`>= steps`).
    pub(super) tail_steps: usize,
    /// Clock state to commit once the planned steps are recorded.
    pub(super) next: SimClock,
}

#[cfg(test)]
impl Scheduled {
    /// Sim time immediately before the first step in this batch.
    pub(super) fn t0(self) -> f32 {
        self.anchor - self.tail_steps as f32 * DT
    }
}

/// Sim time passed to `firesim.wgsl` for step `k` (`0..steps`).
/// Computing backwards from `anchor` guarantees 0-ULP identical timestamps whether a 72-step warmup
/// runs in one synchronous pass or across multiple amortized frames at a fixed anchor time.
#[inline]
pub(super) fn step_time(anchor: f32, tail_steps: usize, k: usize) -> f32 {
    anchor - (tail_steps - 1 - k) as f32 * DT
}

fn warmup_batch(start: Start, anchor: f32, tail_steps: usize, budget: usize) -> Scheduled {
    let steps = tail_steps.min(budget);
    let rem = tail_steps - steps;
    let t_end = anchor - rem as f32 * DT;
    Scheduled {
        steps,
        start,
        anchor,
        tail_steps,
        next: SimClock {
            t: Some(t_end),
            target: Some(anchor),
            warmup_remaining: rem,
        },
    }
}

/// Steps to run for a grid at `clock` to reach `target`, honoring `warmup_budget` per frame.
/// New grids and backwards time jumps reset and warm up for `WARMUP_STEPS` (72 fixed 1/60 s steps =
/// 1.2 s), emitting at most `warmup_budget` steps per frame (`6` by default, `72` when synchronous
/// warmup is enabled). Frozen (`reduced_motion`) grids report `is_animating() == false` so
/// event-driven hosts stop ticking after frame 1 and should not animate a rising warmup ramp: they
/// always settle in a single pass using the full `WARMUP_STEPS` budget and then stop. Non-finite
/// `target` values fall back to the last finite clock time (or `0.0`) to prevent poisoning. Once
/// settled (`warmup_remaining == 0`), hitches run at most `MAX_STEPS` and skip the rest.
pub(super) fn schedule(
    clock: SimClock,
    target: f32,
    frozen: bool,
    warmup_budget: usize,
) -> Scheduled {
    let target = if target.is_finite() {
        target
    } else {
        clock
            .target
            .filter(|v| v.is_finite())
            .or_else(|| clock.t.filter(|v| v.is_finite()))
            .unwrap_or(0.0)
    };
    let budget = if frozen {
        WARMUP_STEPS
    } else {
        warmup_budget.clamp(1, WARMUP_STEPS)
    };
    match (clock.t, clock.target) {
        (Some(t), _) if frozen && clock.warmup_remaining == 0 => Scheduled {
            steps: 0,
            start: Start::Continue,
            anchor: t,
            tail_steps: 0,
            next: clock,
        },
        (Some(t), tgt) if frozen => {
            let tail = clock.warmup_remaining;
            let anchor = tgt
                .filter(|v| v.is_finite())
                .unwrap_or(t + tail as f32 * DT);
            warmup_batch(Start::Continue, anchor, tail, budget)
        }
        (Some(_), Some(pt)) if clock.warmup_remaining > 0 && target >= pt - 1e-4 => warmup_batch(
            Start::Continue,
            target.max(pt),
            clock.warmup_remaining,
            budget,
        ),
        (Some(t), _) if clock.warmup_remaining == 0 && target >= t - 1e-4 => {
            let steps = (((target - t) / DT + 1e-3).floor().max(0.0) as usize).min(MAX_STEPS);
            let next = if steps == 0 {
                clock
            } else {
                SimClock {
                    t: Some(target),
                    target: Some(target),
                    warmup_remaining: 0,
                }
            };
            Scheduled {
                steps,
                start: Start::Continue,
                anchor: target,
                tail_steps: steps,
                next,
            }
        }
        _ => warmup_batch(Start::Reset, target, WARMUP_STEPS, budget),
    }
}
