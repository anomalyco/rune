//! Admission of internal CPU redraws. An idle cooldown has no event-loop deadline
//! until a request arrives. OS exposes, handover and live resize bypass admission.

use crate::time::Instant;
use crate::window::poll_pace::{self, VSyncGrid};

#[derive(Default)]
#[doc(hidden)] pub enum CpuPacing {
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

#[doc(hidden)] pub enum Event {
    Redraw(Instant),
    Due(Instant),
    Settled { until: Instant, idle: bool },
    Stop,
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    None,
    Draw,
}

impl CpuPacing {
    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        match *self {
            Self::Animating { until }
            | Self::Cooldown {
                until,
                pending_redraw: true,
            } => Some(until),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn step(&mut self, event: Event) -> Effect {
        match event {
            Event::Redraw(now) => match self {
                Self::Cooldown {
                    until,
                    pending_redraw,
                } if now < *until => {
                    *pending_redraw = true;
                    Effect::None
                }
                Self::Animating { until } if now < *until => Effect::None,
                _ => {
                    *self = Self::Idle;
                    Effect::Draw
                }
            },
            Event::Due(now) if self.deadline().is_some_and(|at| now >= at) => {
                *self = Self::Idle;
                Effect::Draw
            }
            Event::Due(_) => Effect::None,
            Event::Settled { until, idle } => {
                *self = if idle {
                    Self::Cooldown {
                        until,
                        pending_redraw: false,
                    }
                } else {
                    Self::Animating { until }
                };
                Effect::None
            }
            Event::Stop => {
                *self = Self::Idle;
                Effect::None
            }
        }
    }
}

impl super::Win {
    #[doc(hidden)] pub fn cpu_pace_deadline(&self) -> Option<Instant> {
        match &self.native.mode {
            super::SurfaceMode::Cpu { cpu, .. } | super::SurfaceMode::HandingOver { cpu, .. } => {
                cpu.pacing.deadline()
            }
            _ => None,
        }
    }

    #[doc(hidden)] pub fn take_cpu_pace_due(&mut self, now: Instant) -> bool {
        match &mut self.native.mode {
            super::SurfaceMode::Cpu { cpu, .. } | super::SurfaceMode::HandingOver { cpu, .. } => {
                cpu.pacing.step(Event::Due(now)) == Effect::Draw
            }
            _ => false,
        }
    }

    /// Drop the old monitor's phase and cooldown. Return whether an outstanding
    /// redraw needs rescheduling when the window is still visible.
    #[doc(hidden)] pub fn reset_cpu_pacing(&mut self) -> bool {
        if let super::SurfaceMode::Cpu { cpu, .. } | super::SurfaceMode::HandingOver { cpu, .. } =
            &mut self.native.mode
        {
            let pending = cpu.pacing.deadline().is_some();
            cpu.pacing.step(Event::Stop);
            cpu.grid = RefreshGrid::default();
            return pending;
        }
        false
    }
}

/// Monitor refresh is cached by the window and invalidated on display changes. Keep
/// the more expensive DWM sample for the same TTL, unless the monitor rate changes.
#[derive(Default)]
#[doc(hidden)] pub struct RefreshGrid {
    #[doc(hidden)] pub sample: Option<(Instant, Option<u32>, VSyncGrid)>,
}

impl RefreshGrid {
    #[doc(hidden)] pub fn next(&mut self, now: Instant, monitor_mhz: Option<u32>) -> Instant {
        self.next_with(now, monitor_mhz, crate::platform::win32::vsync_grid)
    }

    #[doc(hidden)] pub fn next_with(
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
