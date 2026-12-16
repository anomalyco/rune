//! Declarative scroll-chrome driver boundary connecting `rune-kit` vertical native scrollbars to
//! `RuntimeCore` and `PresentBridge` without opaque `Fn(ScrollPos)` user callbacks.

#![forbid(unsafe_code)]

use rune_present::VerticalNativeChromeSpec;

/// Certified parameters and visibility snapshot of a mounted vertical native scrollbar at arm or
/// wheel-admission time.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VerticalNativeBarSnapshot {
    pub spec: VerticalNativeChromeSpec,
    /// `true` when content overflows and the thumb is stably visible (`Always`, or `Overlay` held
    /// by `revealed` with `HitGate::Ready`).
    pub visible: bool,
    /// `true` when operating as an overlay scrollbar (`ShowMode::Overlay` or overlay preference).
    pub overlay: bool,
}

/// Declarative scroll-chrome driver registered on a scroll viewport via
/// [`crate::PathBind::native_scroll_chrome`].
#[doc(hidden)]
pub trait ScrollChromeDriver: 'static {
    /// Runs the canonical scrollbar follow transition during normal / fallback frames.
    fn on_normal_scroll(&self, at: crate::ScrollPos, scrolled: bool, instant: bool, now: f64);

    /// A programmatic vertical glide toward the end. Ask for the last drawn
    /// (top, height) only if taking over an unfinished thumb animation.
    fn on_return_scroll(&self, at: crate::ScrollPos, instant: bool, now: f64, _drawn: &dyn Fn() -> Option<[f32; 2]>) {
        self.on_normal_scroll(at, false, instant, now);
    }

    /// Reproject geometry only after a same-frame anchor correction. No new input,
    /// reveal, or observer event. Returns whether live geometry was published.
    fn project_kept_scroll(&self, _at: crate::ScrollPos) -> bool { false }

    /// Snapshots certified vertical native scrollbar parameters if eligible for `PoseOnly` at `now`
    /// (`None` if hidden with no slot, pulsing, gliding, pressed, or non-native).
    fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot>;

    /// Static vertical thumb projection metrics `(min_thumb_pt, device_pixels, clear_border_pt)`
    /// regardless of whether `PoseOnly` is currently armed.
    fn vertical_thumb_metrics(&self, now: f64) -> Option<(f32, f32, f32)> {
        self.snapshot_vertical_native(now).map(|snap| {
            (
                snap.spec.min_thumb,
                snap.spec.device_pixels,
                snap.spec.clear_border,
            )
        })
    }

    /// Commits a `PoseOnly` (or event-time presented) scroll frame's authoritative `ScrollPos`
    /// and local slot/thumb rects into the scrollbar's kept state without triggering a
    /// `Live::notify` window self-wake.
    fn commit_pose_scroll(
        &self,
        at: crate::ScrollPos,
        slot_local_rect: [f32; 4],
        thumb_local_rect: [f32; 4],
        overlay: bool,
        now: f64,
    );

    /// Optional runtime clock deadline (`hold_until`, in seconds) at which an unrevealed
    /// post-`PoseOnly` overlay hold expires and needs one normal frame to start its fade-out.
    fn post_pose_hold_wake_at(&self, _now: f64) -> Option<f64> {
        None
    }

    /// Starts the deferred fade-out when an unrevealed post-`PoseOnly` overlay hold has expired at
    /// `now`, returning `true` when it published a `Live` opacity transition to latch this frame.
    fn poll_expired_pose_hold(&self, _now: f64) -> bool {
        false
    }
}
