//! A small native-pointer mailbox. Global movement outside the canvas wakes the owner only
//! on exit, a followed-display change, or continuous pointer tracking. No application state or
//! native API runs under its lock.
use std::sync::Mutex;

/// How globally observed pointer motion outside the overlay's own canvas should wake the owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum FollowMode {
    /// Wake only while the pointer is on the canvas (or on its exit).
    #[default]
    None,
    /// Wake when the pointer moves onto another display (`OverlayOptions::follow_pointer`).
    DisplayChange,
    /// Wake on every new pointer coordinate (`OverlayPlacement::FollowPointer`), coalesced to
    /// at most one wake per `take()` cycle via `WakeGate`.
    Continuous,
}

impl FollowMode {
    /// Derives the tracking mode from `OverlayOptions`.
    #[inline]
    #[doc(hidden)] pub fn from_options(options: &crate::OverlayOptions) -> Self {
        if options
            .placement
            .is_some_and(crate::OverlayPlacement::is_follow_pointer)
        {
            Self::Continuous
        } else if options.follow_pointer {
            Self::DisplayChange
        } else {
            Self::None
        }
    }

    /// Whether global pointer motion outside the overlay's canvas must be observed.
    #[inline]
    #[doc(hidden)] pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether `Observer` needs per-display bounds to detect display transitions.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub const fn needs_displays(self) -> bool {
        matches!(self, Self::DisplayChange)
    }
}

/// Where the pointer was at the last observation, and the last display it was seen in. The
/// display outlives the observation that found it, so a move through the gap between displays
/// only wakes its owner when it reaches the next one.
#[cfg_attr(all(not(any(test, feature = "test-hooks")), target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Presence {
    /// Off the canvas, and in no display yet.
    #[default]
    Outside,
    /// Off the canvas, in `display` or in the gap after it.
    OffCanvas { display: usize },
    /// On the canvas, in `display` when the canvas sits in one.
    OnCanvas { display: Option<usize> },
}

/// Whether `point` is inside the rectangle.
#[cfg_attr(all(not(any(test, feature = "test-hooks")), target_os = "macos"), allow(dead_code))]
fn contains(r: &[i32; 4], point: (i32, i32)) -> bool {
    point.0 >= r[0] && point.1 >= r[1] && point.0 < r[2] && point.1 < r[3]
}

#[cfg_attr(all(not(any(test, feature = "test-hooks")), target_os = "macos"), allow(dead_code))]
impl Presence {
    /// What observing `point` makes of the pointer, and whether that observation wakes its
    /// owner: it is on the canvas, has just left it, reached another display while following
    /// displays, or moved anywhere while continuously tracking the pointer.
    fn step(
        self,
        point: (i32, i32),
        canvas: [i32; 4],
        displays: &[[i32; 4]],
        follow: FollowMode,
    ) -> (Self, bool) {
        let on_canvas = contains(&canvas, point);
        let display = displays
            .iter()
            .position(|d| contains(d, point))
            .or_else(|| self.display());
        let changed = match follow {
            FollowMode::None => false,
            FollowMode::DisplayChange => display != self.display(),
            FollowMode::Continuous => true,
        };
        let next = match (on_canvas, display) {
            (true, display) => Self::OnCanvas { display },
            (false, Some(display)) => Self::OffCanvas { display },
            (false, None) => Self::Outside,
        };
        (next, on_canvas || self.on_canvas() || changed)
    }

    /// The last display the pointer was seen in.
    fn display(self) -> Option<usize> {
        match self {
            Self::Outside => None,
            Self::OffCanvas { display } => Some(display),
            Self::OnCanvas { display } => display,
        }
    }

    /// Whether the pointer was on the canvas at the last observation.
    fn on_canvas(self) -> bool {
        matches!(self, Self::OnCanvas { .. })
    }
}

#[cfg_attr(all(not(any(test, feature = "test-hooks")), target_os = "macos"), allow(dead_code))]
#[derive(Default)]
#[doc(hidden)] pub struct Sample {
    canvas: [i32; 4],
    displays: Vec<[i32; 4]>,
    follow: FollowMode,
    presence: Presence,
    last: Option<(i32, i32)>,
    pending: Option<(i32, i32)>,
}

#[cfg_attr(all(not(any(test, feature = "test-hooks")), target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub struct Observer {
    sample: Mutex<Sample>,
    gate: crate::window::WakeGate,
    wake: Option<crate::Waker>,
}

#[cfg_attr(all(not(any(test, feature = "test-hooks")), target_os = "macos"), allow(dead_code))]
impl Observer {
    pub fn new(wake: Option<crate::Waker>) -> Self {
        let gate = crate::window::WakeGate::new();
        let wake = wake.map(|w| {
            gate.waker(move || {
                w();
                true
            })
        });
        Self { sample: Mutex::default(), gate, wake }
    }

    pub fn needs_geometry(&self, canvas: [i32; 4], follow: FollowMode) -> bool {
        let s = crate::sync::lock_unpoisoned(&self.sample);
        s.canvas != canvas || s.follow != follow
    }

    pub fn configure(&self, canvas: [i32; 4], displays: Vec<[i32; 4]>, follow: FollowMode) {
        let mut s = crate::sync::lock_unpoisoned(&self.sample);
        if s.canvas != canvas || s.displays != displays || s.follow != follow {
            s.last = None;
        }
        s.canvas = canvas;
        s.displays = displays;
        s.follow = follow;
    }

    pub fn take(&self) -> Option<(i32, i32)> {
        let mut s = crate::sync::lock_unpoisoned(&self.sample);
        self.gate.clear();
        s.pending.take()
    }

    pub fn observe(&self, point: (i32, i32)) {
        let wake = {
            let mut s = crate::sync::lock_unpoisoned(&self.sample);
            let (presence, interested) = s.presence.step(point, s.canvas, &s.displays, s.follow);
            s.presence = presence;
            if interested && s.last != Some(point) {
                s.last = Some(point);
                s.pending = Some(point);
                true
            } else {
                false
            }
        };
        if wake && let Some(wake) = &self.wake {
            wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_observation_sleeps_outside_canvas_and_preserves_gap_display() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let observer = Observer::new(Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        })));
        observer.configure(
            [10, 10, 30, 30],
            vec![[0, 0, 100, 100], [200, 0, 300, 100]],
            FollowMode::DisplayChange,
        );
        observer.observe((5, 5)); // Initial display resolution.
        assert_eq!(observer.take(), Some((5, 5)));
        for x in 31..100 {
            observer.observe((x, 5));
        }
        assert!(observer.take().is_none());
        observer.observe((15, 15));
        assert_eq!(observer.take(), Some((15, 15)));
        observer.observe((50, 50)); // One exit.
        assert_eq!(observer.take(), Some((50, 50)));
        observer.observe((150, 50)); // Gap retains the previous display.
        assert!(observer.take().is_none());
        observer.observe((250, 50));
        assert_eq!(observer.take(), Some((250, 50)));
        observer.observe((260, 50));
        assert!(observer.take().is_none());
        assert_eq!(wakes.load(Ordering::Relaxed), 4);
        assert!(observer.needs_geometry([240, 40, 280, 60], FollowMode::DisplayChange));
        observer.configure(
            [240, 40, 280, 60],
            vec![[0, 0, 100, 100], [200, 0, 300, 100]],
            FollowMode::DisplayChange,
        );
        observer.observe((260, 50));
        assert_eq!(
            observer.take(),
            Some((260, 50)),
            "moving the canvas under a stationary pointer must wake"
        );
    }

    #[test]
    fn continuous_follow_coalesces_high_rate_packets_to_one_wake_per_turn() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let observer = Observer::new(Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        })));
        observer.configure([0, 0, 0, 0], Vec::new(), FollowMode::Continuous);

        // 100 rapid mouse packets before the event loop drains coalesce into one wake with the
        // latest coordinate.
        for i in 1..=100 {
            observer.observe((i * 4, i * 2));
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 1, "burst must coalesce to one wake");
        assert_eq!(observer.take(), Some((400, 200)), "take returns latest coordinates");
        assert_eq!(observer.take(), None);

        // Duplicate stationary sample must not re-wake.
        observer.observe((400, 200));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(observer.take(), None);

        // Next movement after take arms a fresh wake.
        observer.observe((412, 208));
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        assert_eq!(observer.take(), Some((412, 208)));
    }
}
