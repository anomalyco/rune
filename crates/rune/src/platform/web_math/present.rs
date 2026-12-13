//! Pure-Rust web frame touch classification, GPU pose-only gate decision, and arming/presentation
//! predicates for `platform::web` (tested natively off `wasm32`).

use super::WebDrawKind;

/// What kind of external host activity touched a web canvas since its previous frame.
///
/// Mirrors desktop `window::surface::TouchKind`: a pure scroll event (wheel/trackpad or active
/// single-finger touch-scroll pan) disqualifies loop-only cycle ticks while still admitting
/// `WebFrameDecision::PoseOnly`, whereas any unrelated input, resize, wake, theme change, or
/// subtree capture promotes the turn to `Full` and always wins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WebFrameTouch {
    /// Only frame pacing, timers, or loops woke the canvas.
    #[default]
    Untouched,
    /// Only wheel/trackpad or active single-finger touch-scroll pan events arrived since the last
    /// frame.
    ScrollOnly,
    /// Non-scroll input, resize, wake, theme change, or host request arrived (always wins -> `Full`).
    Full,
}

impl WebFrameTouch {
    /// Marks this frame as requiring a full runtime pass (overrides `Untouched` and `ScrollOnly`).
    #[inline]
    pub(crate) fn mark_full(&mut self) {
        *self = Self::Full;
    }

    /// Marks `Full` when `dirty` is true and returns `dirty`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) fn mark_full_if(&mut self, dirty: bool) -> bool {
        if dirty {
            *self = Self::Full;
        }
        dirty
    }

    /// Records a pure scroll arrival (wheel/trackpad or active single-finger touch-scroll pan)
    /// without overriding an already-latched `Full` touch.
    #[inline]
    pub(crate) fn mark_scroll(&mut self) {
        if *self == Self::Untouched {
            *self = Self::ScrollOnly;
        }
    }

    /// Alias for [`Self::mark_scroll`] used by wheel/trackpad scroll handlers.
    #[inline]
    pub(crate) fn mark_wheel(&mut self) {
        self.mark_scroll();
    }

    /// Consumes and resets the touch state back to `Untouched`.
    #[inline]
    pub(crate) fn take(&mut self) -> Self {
        core::mem::replace(self, Self::Untouched)
    }

    /// Whether no external input or wake has touched this canvas since the previous frame.
    #[inline]
    pub(crate) fn is_untouched(self) -> bool {
        self == Self::Untouched
    }

    /// Whether only scroll-pan/wheel input touched this canvas since the previous frame.
    #[inline]
    pub(crate) fn is_scroll_only(self) -> bool {
        self == Self::ScrollOnly
    }
}

/// Explicit web frame execution decision selected at `WebFrameHost::gate`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WebFrameDecision {
    /// Normal full runtime step (`clock_advance`) and standard draw.
    #[default]
    Full,
    /// Loop-only fast path (`RuntimeCore::loop_step` + `Renderer::arm_loop`).
    LoopOnly,
    /// 16-byte GPU pose-only retained scroll fast path (`view_rebuilds == 0`,
    /// `layer_reencodes == 0`, `0` child-instance uploads).
    PoseOnly,
}

/// Host conditions allowing an untouched web GPU frame woken only by loops to run
/// `RuntimeCore::loop_step` and `Renderer::arm_loop` instead of a full frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebLoopGate {
    pub(crate) draw: WebDrawKind,
    pub(crate) touch: WebFrameTouch,
    pub(crate) has_busy_retained: bool,
    pub(crate) checking_gpu: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) compositor_animating: bool,
    pub(crate) srgb_matches: bool,
    pub(crate) in_canvas_dirty: bool,
    pub(crate) has_pending_native_view_focus: bool,
}

impl WebLoopGate {
    /// Whether this frame may take [`WebFrameDecision::LoopOnly`].
    #[inline]
    pub(crate) const fn allowed(self) -> bool {
        matches!(self.draw, WebDrawKind::Gpu)
            && matches!(self.touch, WebFrameTouch::Untouched)
            && !self.has_busy_retained
            && !self.checking_gpu
            && !self.compositor_draws_own
            && !self.compositor_animating
            && self.srgb_matches
            && !self.in_canvas_dirty
            && !self.has_pending_native_view_focus
    }
}

/// Web host and runtime inputs evaluated at `WebFrameHost::gate` to decide whether the frame may
/// take [`WebFrameDecision::PoseOnly`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebPoseGate {
    pub(crate) draw: WebDrawKind,
    pub(crate) touch: WebFrameTouch,
    pub(crate) has_active_retained: bool,
    pub(crate) runtime_allows_pose: bool,
    pub(crate) checking_gpu: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) compositor_animating: bool,
    pub(crate) srgb_matches: bool,
    pub(crate) in_canvas_dirty: bool,
}

/// Selects [`WebFrameDecision::PoseOnly`] strictly when the page is actively drawing on GPU
/// (`Draw::Gpu`), no unrelated input/wake/reblend/compositor/async-shader-check/in-canvas work is
/// pending, and `RuntimeCore::can_pose_only_frame()` succeeded.
#[inline]
pub(crate) fn decide_web_frame_path(gate: WebPoseGate) -> WebFrameDecision {
    let touch_ok = matches!(
        gate.touch,
        WebFrameTouch::Untouched | WebFrameTouch::ScrollOnly
    );
    if gate.draw == WebDrawKind::Gpu
        && gate.has_active_retained
        && touch_ok
        && gate.runtime_allows_pose
        && !gate.checking_gpu
        && !gate.compositor_draws_own
        && !gate.compositor_animating
        && gate.srgb_matches
        && !gate.in_canvas_dirty
    {
        WebFrameDecision::PoseOnly
    } else {
        WebFrameDecision::Full
    }
}

/// Host-side preconditions for lazily arming `StagedPoseOp::ArmAndDraw` on a web GPU frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebPoseArmGate {
    pub(crate) is_loop_frame: bool,
    pub(crate) has_active_retained: bool,
    pub(crate) has_dirty_images: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) checking_gpu: bool,
    pub(crate) surface_size: (u32, u32),
    pub(crate) has_surfaces: bool,
    pub(crate) has_element_shaders: bool,
    pub(crate) has_layer_masks: bool,
    pub(crate) has_materials: bool,
    pub(crate) has_continuous_pose_blocker: bool,
    pub(crate) has_pending_captures: bool,
    pub(crate) has_pending_input_or_stale: bool,
}

/// Whether `Running::maybe_stage_arm_retained_pose` may ask `PresentBridge` for an arming plan.
#[inline]
pub(crate) fn can_attempt_web_pose_arm(gate: WebPoseArmGate) -> bool {
    !gate.is_loop_frame
        && gate.has_active_retained
        && !gate.has_dirty_images
        && !gate.compositor_draws_own
        && !gate.checking_gpu
        && gate.surface_size.0 > 0
        && gate.surface_size.1 > 0
        && !gate.has_surfaces
        && !gate.has_element_shaders
        && !gate.has_layer_masks
        && !gate.has_materials
        && !gate.has_continuous_pose_blocker
        && !gate.has_pending_captures
        && !gate.has_pending_input_or_stale
}

/// Whether a presented web GPU frame can be cached in `Running::last_presented`.
///
/// Suppresses caching on `PoseOnly` frames and whenever retained layers are busy so `QuietTimer`
/// never compares pre-scroll CPU instances against an already-scrolled GPU pose frame.
#[inline]
pub(crate) fn should_record_presented_with_pose(
    drawn: bool,
    moving: bool,
    stale: bool,
    has_window_frame: bool,
    pose_only: bool,
    has_busy_retained: bool,
) -> bool {
    super::should_record_presented(drawn, moving, stale, has_window_frame)
        && !pose_only
        && !has_busy_retained
}

/// Selects [`WebFrameDecision::PoseOnly`], [`WebFrameDecision::LoopOnly`], or
/// [`WebFrameDecision::Full`] at `WebFrameHost::gate`, mirroring native `decide_frame_path`.
#[inline]
pub(crate) fn decide_web_frame_path_with_loop(
    pose: WebPoseGate,
    has_busy_retained: bool,
    has_pending_native_view_focus: bool,
) -> WebFrameDecision {
    if decide_web_frame_path(pose) == WebFrameDecision::PoseOnly {
        return WebFrameDecision::PoseOnly;
    }
    let loop_gate = WebLoopGate {
        draw: pose.draw,
        touch: pose.touch,
        has_busy_retained,
        checking_gpu: pose.checking_gpu,
        compositor_draws_own: pose.compositor_draws_own,
        compositor_animating: pose.compositor_animating,
        srgb_matches: pose.srgb_matches,
        in_canvas_dirty: pose.in_canvas_dirty,
        has_pending_native_view_focus,
    };
    if loop_gate.allowed() {
        WebFrameDecision::LoopOnly
    } else {
        WebFrameDecision::Full
    }
}

#[cfg(test)]
#[path = "present_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "present_loop_tests.rs"]
mod loop_tests;
