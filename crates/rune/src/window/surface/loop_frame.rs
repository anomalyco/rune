//! A frame only a loop asked for: a spinner's next dot, a shimmer's next step. The runtime
//! samples the loops into the instances they drew and nothing else runs (`Runtime::loop_step`:
//! no poll, view, layout or paint), and the window redraws and presents only where they draw
//! (`Renderer::arm_loop`). Anything that reached the window since its last frame (input, a
//! request, an assistive client's action, or a wake whose poll needs a frame) makes the next
//! one an ordinary frame, so nothing waits behind a loop. A no-op app wake leaves it alone.
//!
//! Alongside `LoopOnly` and `Full`, [`FrameDecision::PoseOnly`] routes eligible retained-layer
//! wheel/pose frames without ever exempting wheel events from dirtying `LoopFrame` or altering
//! `LoopOnly` eligibility: any unrelated input, wake, or commit promotes the turn to `Other` and
//! forces `FrameDecision::Full`.

/// What kind of external host activity touched the window since its previous frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum TouchKind {
    /// Only the window's own frame pacing/loops woke it.
    #[default]
    Untouched,
    /// Only wheel/trackpad scroll events arrived (still disqualifies `LoopOnly`, may allow `PoseOnly`).
    WheelOnly,
    /// Any other input, wake, resize, focus, or request arrived (always wins -> `Full`).
    Other,
}

#[derive(Default)]
pub(in crate::window) struct LoopFrame {
    touch: TouchKind,
}

impl LoopFrame {
    /// Something other than the window's own frames reached it (always forces `Full`).
    pub(in crate::window) fn touched(&mut self) {
        self.touch = TouchKind::Other;
    }

    /// A wheel event reached the window: still dirties `LoopFrame` (`only_loops() == false`) so
    /// loop-only eligibility is unchanged, while preserving `WheelOnly` distinction for `PoseOnly`
    /// unless any other event also touched the window.
    pub(in crate::window) fn touched_wheel(&mut self) {
        if self.touch == TouchKind::Untouched {
            self.touch = TouchKind::WheelOnly;
        }
    }

    /// Whether nothing external has touched this window since its last frame.
    #[inline]
    pub(in crate::window) fn is_untouched(&self) -> bool {
        self.touch == TouchKind::Untouched
    }

    /// Consumes and resets this frame's touch classification.
    pub(in crate::window) fn take_touch(&mut self) -> TouchKind {
        std::mem::replace(&mut self.touch, TouchKind::Untouched)
    }

    /// A frame begins: whether only its loops asked for it since the last. Counts afresh.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::window) fn only_loops(&mut self) -> bool {
        matches!(self.take_touch(), TouchKind::Untouched)
    }
}

/// Explicit frame execution decision selected at `WindowFrame::gate`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum FrameDecision {
    /// Normal full runtime step (`clock_advance` / `frame`) and standard GPU upload/draw.
    #[default]
    Full,
    /// Loop-only fast path (`Runtime::loop_step` + `Renderer::arm_loop`).
    LoopOnly,
    /// 16-byte GPU pose-only retained scroll fast path (`view_rebuilds == 0`,
    /// `layer_reencodes == 0`, `0` child-instance uploads).
    PoseOnly,
}

/// Host conditions that allow a frame woken only by loops to run `Runtime::loop_step` and
/// `Renderer::arm_loop` instead of an ordinary full frame (Windows, macOS, and Linux).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct LoopGate {
    pub(in crate::window) untouched: bool,
    pub(in crate::window) app_wake_pending: bool,
    pub(in crate::window) hidden: bool,
    pub(in crate::window) live_resize: bool,
    pub(in crate::window) tracing: bool,
    pub(in crate::window) window_frame_pending: bool,
    pub(in crate::window) frame_moving: bool,
    pub(in crate::window) compositor_animating: bool,
    pub(in crate::window) native_blocking: bool,
}

impl LoopGate {
    /// Whether this frame may take the loop-only fast path.
    pub(in crate::window) fn allowed(self) -> bool {
        self.untouched
            && !self.app_wake_pending
            && !self.hidden
            && !self.live_resize
            && !self.tracing
            && !self.window_frame_pending
            && !self.frame_moving
            && !self.compositor_animating
            && !self.native_blocking
    }
}

/// Additional retained-layer conditions evaluated for [`FrameDecision::PoseOnly`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct PoseGate {
    pub(in crate::window) touch: TouchKind,
    pub(in crate::window) has_active_retained: bool,
    pub(in crate::window) has_busy_retained: bool,
    pub(in crate::window) runtime_allows_pose: bool,
    pub(in crate::window) compositor_draws_own: bool,
    pub(in crate::window) srgb_matches: bool,
}

/// Selects the explicit [`FrameDecision`] (`LoopOnly`, `PoseOnly`, or `Full`).
///
/// Guarantees:
/// - `PoseOnly` requires `has_active_retained`, `TouchKind::Untouched | TouchKind::WheelOnly`,
///   no unrelated app wake/resize/hidden/tracing/compositor/native-blocking state, and
///   `runtime_allows_pose`.
/// - `LoopOnly` eligibility is 100% unchanged (`loop_gate.allowed() && !has_busy_retained`),
///   allowing idle settled retained layers to keep loop-only spinner fast paths while blocking
///   busy retained layers and wheel-touched frames.
/// - Any unrelated input, wake, or commit always wins and returns [`FrameDecision::Full`].
pub(in crate::window) fn decide_frame_path(loop_gate: LoopGate, pose_gate: PoseGate) -> FrameDecision {
    if pose_gate.has_active_retained {
        let host_clean = !loop_gate.app_wake_pending
            && !loop_gate.hidden
            && !loop_gate.live_resize
            && !loop_gate.tracing
            && !loop_gate.window_frame_pending
            && !loop_gate.frame_moving
            && !loop_gate.compositor_animating
            && !loop_gate.native_blocking;
        let touch_ok = matches!(pose_gate.touch, TouchKind::Untouched | TouchKind::WheelOnly);
        if host_clean
            && touch_ok
            && pose_gate.runtime_allows_pose
            && !pose_gate.compositor_draws_own
            && pose_gate.srgb_matches
        {
            return FrameDecision::PoseOnly;
        }
    }
    if loop_gate.allowed() && !pose_gate.has_busy_retained {
        FrameDecision::LoopOnly
    } else {
        FrameDecision::Full
    }
}

/// frame-profile, `RUNE_MISS_LOOP_FRAMES=<n>`: this loop-only frame is the nth since the last
/// forced miss, and acts as if its drawable never came (a diagnostic).
#[cfg(feature = "frame-profile")]
pub(in crate::window) fn forced_miss() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let every = *EVERY.get_or_init(|| rune_core::env::var("RUNE_MISS_LOOP_FRAMES").and_then(|v| v.parse().ok()).unwrap_or(0));
    every > 0 && SEEN.fetch_add(1, Ordering::Relaxed) % every == every - 1
}

#[cfg(test)]
#[path = "loop_frame_tests.rs"]
mod tests;
