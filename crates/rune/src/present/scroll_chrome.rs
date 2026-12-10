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

    /// Snapshots certified vertical native scrollbar parameters if eligible for `PoseOnly` at `now`
    /// (`None` if hidden with no slot, pulsing, gliding, pressed, or non-native).
    fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot>;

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
}
