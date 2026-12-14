use std::time::Duration;
use crate::time::Instant;

/// A new window's surface keeps two drawables until the window first rests on screen, or for
/// its first second there, then its configured three. CAMetalLayer makes another window-sized
/// drawable whenever a frame is acquired while the others are still held, and keeps it. Launch
/// frames overlap that way, presented before the window server shows the window or while their
/// shaders compile, which left a settled window one drawable (about 12 MB at 980x760) heavier.
/// Raising the count later makes no drawable until a frame needs it.
///
/// When a caller explicitly opts into double-buffering (`.frame_latency(1)`, so
/// `desired_maximum_frame_latency == 1`, e.g. for an auxiliary window), [`Self::cap`] starts in
/// [`Self::Steady`] and keeps two drawables throughout the window's lifetime. Automatic macOS
/// main windows default to `desired_maximum_frame_latency = 2` (3 drawables across all refresh
/// rates, including 60 Hz, where 2 drawables stall `nextDrawable()` for 11–14 ms and drop
/// continuous trackpad scrolling to 30 Hz), staying capped at 2 during launch until settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDrawables {
    Capped { steady: u32, since: Option<Instant> },
    Steady,
    /// True idle rest on macOS: temporarily trims `CAMetalLayer.maximumDrawableCount` from 3
    /// back to 2 (`desired_maximum_frame_latency = 1`) to release the spare ~12 MB drawable
    /// while idle, restoring `steady` (3 drawables) immediately on motion or non-idle frames.
    IdleRest { steady: u32 },
}

/// Pure transition inputs for [`LaunchDrawables`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchDrawablesEvent {
    /// A frame finished on screen at `now`; `idle` is true when no further frame is queued.
    Settle { idle: bool, now: Instant },
    /// The surface's steady target latency is `target` (`1..=2`), while the surface
    /// configuration currently holds `current`.
    DisplayTarget { target: u32, current: u32 },
    /// Window entered true idle rest (`Rest::Idle`); drop back to 2 drawables (`latency = 1`)
    /// when `current > 1` and remember `current` to restore immediately on motion.
    RestIdle { current: u32 },
    /// Active motion or interaction resumed: restore 3 drawables immediately when trimmed at rest.
    WakeMotion,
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

    /// Whether the surface is currently trimmed to 2 drawables at true idle rest.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) const fn is_idle_trimmed(self) -> bool {
        matches!(self, Self::IdleRest { .. })
    }

    /// Pure state transition for launch capping, idle drawable trim, and target latency sync.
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
            (Self::IdleRest { steady }, LaunchDrawablesEvent::Settle { idle: false, .. })
            | (Self::IdleRest { steady }, LaunchDrawablesEvent::WakeMotion) => {
                *self = Self::Steady;
                Some(LaunchDrawablesEffect::Configure(steady))
            }
            (Self::Steady | Self::IdleRest { .. }, LaunchDrawablesEvent::Settle { .. })
            | (Self::Capped { .. } | Self::Steady, LaunchDrawablesEvent::WakeMotion) => None,
            (Self::Steady, LaunchDrawablesEvent::RestIdle { current }) => {
                let steady = current.clamp(1, 2);
                if steady <= 1 {
                    return None;
                }
                *self = Self::IdleRest { steady };
                Some(LaunchDrawablesEffect::Configure(1))
            }
            (Self::Capped { .. } | Self::IdleRest { .. }, LaunchDrawablesEvent::RestIdle { .. }) => {
                None
            }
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
            (Self::IdleRest { .. }, LaunchDrawablesEvent::DisplayTarget { target, current }) => {
                let target = target.clamp(1, 2);
                if target <= 1 {
                    *self = Self::Steady;
                    (current != target).then_some(LaunchDrawablesEffect::Configure(target))
                } else {
                    *self = Self::IdleRest { steady: target };
                    (current != 1).then_some(LaunchDrawablesEffect::Configure(1))
                }
            }
            (Self::Steady, LaunchDrawablesEvent::DisplayTarget { target, current }) => {
                let target = target.clamp(1, 2);
                (target != current).then_some(LaunchDrawablesEffect::Configure(target))
            }
        }
    }

    /// After a frame on screen: the frame latency to configure, once, when launch ends or motion resumes.
    pub(crate) fn settle(&mut self, idle: bool, now: Instant) -> Option<u32> {
        self.step(LaunchDrawablesEvent::Settle { idle, now })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }

    /// Trims macOS drawables from 3 back to 2 (`desired_maximum_frame_latency = 1`) at true idle rest.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn enter_idle_rest(&mut self, current: u32) -> Option<u32> {
        self.step(LaunchDrawablesEvent::RestIdle { current })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }

    /// Restores 3 drawables immediately when motion or active scrolling resumes from idle rest.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn wake_motion(&mut self) -> Option<u32> {
        self.step(LaunchDrawablesEvent::WakeMotion)
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }

    /// Reconciles the target steady latency after a display change.
    pub(crate) fn sync_target(&mut self, target: u32, current: u32) -> Option<u32> {
        self.step(LaunchDrawablesEvent::DisplayTarget { target, current })
            .map(|LaunchDrawablesEffect::Configure(latency)| latency)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_rest_trims_to_two_drawables_and_wake_motion_restores_three_immediately() {
        let mut ld = LaunchDrawables::Steady;
        assert!(!ld.is_idle_trimmed());
        // Explicit double-buffered windows (`current = 1`) stay untouched at rest.
        assert_eq!(ld.enter_idle_rest(1), None);
        assert_eq!(ld, LaunchDrawables::Steady);

        // Main macOS window (`current = 2`, 3 drawables) drops to 2 drawables at true idle rest.
        assert_eq!(ld.enter_idle_rest(2), Some(1));
        assert!(ld.is_idle_trimmed());
        assert_eq!(ld.enter_idle_rest(1), None, "idempotent while already trimmed");

        // Motion restores 3 drawables immediately so 60 Hz nextDrawable() never stalls to 30 Hz.
        assert_eq!(ld.wake_motion(), Some(2));
        assert!(!ld.is_idle_trimmed());
        assert_eq!(ld.wake_motion(), None, "idempotent once steady");

        // Non-idle settle also restores 3 drawables; display target changes respect idle trim.
        assert_eq!(ld.enter_idle_rest(2), Some(1));
        assert_eq!(ld.sync_target(2, 1), None, "stays trimmed while idle");
        assert_eq!(ld.settle(true, crate::time::now()), None, "idle frame stays trimmed");
        assert_eq!(ld.settle(false, crate::time::now()), Some(2), "active frame restores 3 drawables");
        assert_eq!(ld, LaunchDrawables::Steady);
    }
}
