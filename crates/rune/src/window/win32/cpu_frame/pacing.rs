//! Admission of internal CPU redraws. An idle cooldown has no event-loop deadline
//! until a request arrives. OS exposes, handover and live resize bypass admission.

use crate::time::Instant;
use crate::window::poll_pace::{self, VSyncGrid};

#[derive(Default)]
pub(super) enum CpuPacing {
    #[default]
    Idle,
    Cooldown {
        until: Instant,
        pending_redraw: bool,
    },
    Animating {
        until: Instant,
    },
}

pub(super) enum Event {
    Redraw { now: Instant, armed: bool },
    Settled { until: Instant, idle: bool },
    Stop,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    None,
    Draw,
    WakeAt(Instant),
}

impl CpuPacing {
    pub(super) fn step(&mut self, event: Event) -> Effect {
        match event {
            Event::Redraw { now, armed } => match self {
                Self::Cooldown {
                    until,
                    pending_redraw,
                } if now < *until => {
                    if *pending_redraw && armed {
                        Effect::None
                    } else {
                        *pending_redraw = true;
                        Effect::WakeAt(*until)
                    }
                }
                Self::Animating { until } if now < *until => {
                    if armed {
                        Effect::None
                    } else {
                        Effect::WakeAt(*until)
                    }
                }
                _ => {
                    *self = Self::Idle;
                    Effect::Draw
                }
            },
            Event::Settled { until, idle: true } => {
                *self = Self::Cooldown {
                    until,
                    pending_redraw: false,
                };
                Effect::None
            }
            Event::Settled { until, idle: false } => {
                *self = Self::Animating { until };
                Effect::WakeAt(until)
            }
            Event::Stop => {
                *self = Self::Idle;
                Effect::None
            }
        }
    }
}

/// Monitor refresh is cached by the window and invalidated on display changes. Keep
/// the more expensive DWM sample for the same TTL, unless the monitor rate changes.
#[derive(Default)]
pub(super) struct RefreshGrid {
    sample: Option<(Instant, Option<u32>, VSyncGrid)>,
}

impl RefreshGrid {
    pub(super) fn next(&mut self, now: Instant, monitor_mhz: Option<u32>) -> Instant {
        self.next_with(now, monitor_mhz, crate::platform::win32::vsync_grid)
    }

    fn next_with(
        &mut self,
        now: Instant,
        monitor_mhz: Option<u32>,
        sample: impl FnOnce(Instant, Option<u32>, Option<VSyncGrid>) -> Option<VSyncGrid>,
    ) -> Instant {
        let grid = match self.sample {
            Some((at, rate, grid)) if rate == monitor_mhz && now < at + poll_pace::REFRESH_TTL => {
                grid
            }
            prev => {
                // Do not block first input on a cold DWM timing query as the window opens.
                // The monitor period alone paces the first TTL; re-sampling supplies the phase.
                let grid = prev
                    .and_then(|(_, _, grid)| sample(now, monitor_mhz, Some(grid)))
                    .unwrap_or(VSyncGrid {
                        timebase: now,
                        interval: poll_pace::validated_refresh_interval(monitor_mhz),
                    });
                self.sample = Some((now, monitor_mhz, grid));
                grid
            }
        };
        poll_pace::next_tick(now, grid)
    }
}

#[cfg(test)]
#[path = "pacing_tests.rs"]
mod tests;
