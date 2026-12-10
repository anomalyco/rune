use std::time::Duration;
use crate::time::Instant;

/// A new window's surface keeps two drawables until the window first rests on screen, or for
/// its first second there, then its configured three. CAMetalLayer makes another window-sized
/// drawable whenever a frame is acquired while the others are still held, and keeps it. Launch
/// frames overlap that way, presented before the window server shows the window or while their
/// shaders compile, which left a settled window one drawable (about 12 MB at 980x760) heavier.
/// Raising the count later makes no drawable until a frame needs it.
///
/// On displays whose refresh rate resolves to double-buffering (`desired_maximum_frame_latency
/// == 1`, e.g. `<= 65 Hz`), [`Self::cap`] starts in [`Self::Steady`] and keeps two drawables
/// unless the window moves onto a high-refresh display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDrawables {
    Capped { steady: u32, since: Option<Instant> },
    Steady,
    /// Auto-latency `<= 65 Hz` surface temporarily promoted from 2 to 3 drawables during active
    /// scroll or animation so `nextDrawable()` cannot stall the main thread before `step_runtime`;
    /// drops back to `rest` (`1`) when the window rests (`give_back`).
    Boosted { rest: u32 },
}

/// Pure transition inputs for [`LaunchDrawables`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDrawablesEvent {
    /// A frame finished on screen at `now`; `idle` is true when no further frame is queued.
    Settle { idle: bool, now: Instant },
    /// The window's display refresh rate now resolves to `target` (`1..=2`), while the surface
    /// configuration currently holds `current`.
    DisplayTarget { target: u32, current: u32 },
    /// Active scroll or animation is about to acquire a drawable on an automatic-latency surface.
    BoostForMotion { auto_latency: bool, current: u32 },
    /// The window entered idle rest (`give_back`): release any temporary motion boost.
    Rest { current: u32 },
}

/// Pure transition output for [`LaunchDrawables::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDrawablesEffect {
    /// Reconfigure the surface with this `desired_maximum_frame_latency`.
    Configure(u32),
}

impl LaunchDrawables {
    pub(crate) const LAUNCH: Duration = Duration::from_secs(1);

    /// Caps a new surface's `config` at two drawables.
    pub(crate) fn cap(config: &mut wgpu::SurfaceConfiguration) -> Self {
        if config.desired_maximum_frame_latency <= 1 { return Self::Steady; }
        let steady = std::mem::replace(&mut config.desired_maximum_frame_latency, 1);
        Self::Capped { steady, since: None }
    }

    /// Whether the surface is still under its temporary launch cap.
    pub(crate) const fn is_capped(self) -> bool {
        matches!(self, Self::Capped { .. })
    }

    /// Pure state transition for launch capping, active-motion boost, and display changes.
    pub(crate) fn step(&mut self, event: LaunchDrawablesEvent) -> Option<LaunchDrawablesEffect> {
        match (*self, event) {
            (Self::Capped { steady, since }, LaunchDrawablesEvent::Settle { idle, now }) => {
                let since = since.unwrap_or(now);
                if !idle && now.duration_since(since) < Self::LAUNCH {
                    *self = Self::Capped { steady, since: Some(since) };
                    return None;
                }
                *self = Self::Steady;
                Some(LaunchDrawablesEffect::Configure(steady))
            }
            (Self::Steady | Self::Boosted { .. }, LaunchDrawablesEvent::Settle { .. }) => None,
            (Self::Capped { since, .. }, LaunchDrawablesEvent::DisplayTarget { target, current }) => {
                let target = target.clamp(1, 2);
                if target <= 1 {
                    *self = Self::Steady;
                    (current != target).then_some(LaunchDrawablesEffect::Configure(target))
                } else {
                    *self = Self::Capped { steady: target, since };
                    None
                }
            }
            (Self::Steady, LaunchDrawablesEvent::DisplayTarget { target, current }) => {
                let target = target.clamp(1, 2);
                (target != current).then_some(LaunchDrawablesEffect::Configure(target))
            }
            (Self::Boosted { .. }, LaunchDrawablesEvent::DisplayTarget { target, current }) => {
                let target = target.clamp(1, 2);
                if target >= 2 {
                    *self = Self::Steady;
                    (target != current).then_some(LaunchDrawablesEffect::Configure(target))
                } else {
                    *self = Self::Boosted { rest: target };
                    None
                }
            }
            (Self::Steady, LaunchDrawablesEvent::BoostForMotion { auto_latency: true, current })
                if current <= 1 =>
            {
                *self = Self::Boosted { rest: current.clamp(1, 2) };
                Some(LaunchDrawablesEffect::Configure(2))
            }
            (_, LaunchDrawablesEvent::BoostForMotion { .. }) => None,
            (Self::Boosted { rest }, LaunchDrawablesEvent::Rest { current }) => {
                *self = Self::Steady;
                (current != rest).then_some(LaunchDrawablesEffect::Configure(rest))
            }
            (_, LaunchDrawablesEvent::Rest { .. }) => None,
        }
    }

    /// After a frame on screen: the frame latency to configure, once, when launch ends.
    pub(crate) fn settle(&mut self, idle: bool, now: Instant) -> Option<u32> {
        self.step(LaunchDrawablesEvent::Settle { idle, now })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }

    /// Reconciles the target steady latency after a display change.
    pub(crate) fn sync_target(&mut self, target: u32, current: u32) -> Option<u32> {
        self.step(LaunchDrawablesEvent::DisplayTarget { target, current })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }

    /// Promotes an auto-latency double-buffered (`<= 65 Hz`) surface to 3 drawables before active
    /// scroll/animation acquisition so `nextDrawable()` cannot stall the main thread.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn boost_for_motion(&mut self, auto_latency: bool, current: u32) -> Option<u32> {
        self.step(LaunchDrawablesEvent::BoostForMotion { auto_latency, current })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }

    /// Reverts a temporarily boosted surface back to its resting 2-drawable count on idle rest.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn rest(&mut self, current: u32) -> Option<u32> {
        self.step(LaunchDrawablesEvent::Rest { current })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }
}
