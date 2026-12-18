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

/// Host and runtime inputs evaluated at `WebFrameHost::gate` to decide whether a web GPU frame
/// may take `Gate::QuietTimer` (stepping before acquiring a canvas texture).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebQuietGate {
    pub(crate) draw: WebDrawKind,
    pub(crate) touch: WebFrameTouch,
    pub(crate) pose_only: bool,
    pub(crate) has_valid_presented: bool,
    pub(crate) has_shown_presented: bool,
    pub(crate) text_fill_only_animating: bool,
    pub(crate) frame_cap_urgent: bool,
    pub(crate) checking_gpu: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) compositor_animating: bool,
    pub(crate) in_canvas_dirty: bool,
    pub(crate) in_canvas_visible: bool,
    pub(crate) has_pending_native_view_focus: bool,
    pub(crate) srgb_matches: bool,
    pub(crate) has_busy_retained: bool,
    pub(crate) wants_pending_pose_arm: bool,
    pub(crate) has_pending_input: bool,
    pub(crate) keys_queued: bool,
    pub(crate) drag_ends_pending: bool,
    pub(crate) live_pending: bool,
    pub(crate) urgent_frame: bool,
    pub(crate) families_behind: bool,
    pub(crate) async_fallbacks_ready: bool,
    pub(crate) stale: bool,
    pub(crate) has_window_frame: bool,
    pub(crate) has_window_opacity: bool,
    pub(crate) has_pending_captures: bool,
    pub(crate) has_pending_after_presented: bool,
}

/// Whether `WebFrameHost::gate` may route a web GPU frame through `Gate::QuietTimer`:
/// either the surface already rests on a valid snapshot, or it has a shown snapshot while
/// deferred offscreen text shaping (`AnimSource::TEXT_FILL`) is the sole active motion on an
/// untouched frame with zero pending host or runtime side effects.
#[inline]
pub(crate) fn web_quiet_candidate(gate: WebQuietGate) -> bool {
    if gate.draw != WebDrawKind::Gpu
        || gate.pose_only
        || gate.checking_gpu
        || gate.compositor_draws_own
        || gate.has_busy_retained
        || gate.has_pending_captures
        || gate.has_pending_after_presented
        || gate.in_canvas_dirty
        || gate.has_pending_native_view_focus
        || !gate.srgb_matches
    {
        return false;
    }
    if gate.has_valid_presented && !gate.touch.is_scroll_only() {
        return true;
    }
    gate.has_shown_presented
        && gate.text_fill_only_animating
        && gate.touch.is_untouched()
        && !gate.frame_cap_urgent
        && !gate.compositor_animating
        && !gate.in_canvas_visible
        && !gate.wants_pending_pose_arm
        && !gate.has_pending_input
        && !gate.keys_queued
        && !gate.drag_ends_pending
        && !gate.live_pending
        && !gate.urgent_frame
        && !gate.families_behind
        && !gate.async_fallbacks_ready
        && !gate.stale
        && !gate.has_window_frame
        && !gate.has_window_opacity
}

/// Host and step inputs evaluated in `WebFrameHost::is_unchanged` after `step_quiet()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebUnchangedInput {
    pub(crate) looped: bool,
    pub(crate) pose_only: bool,
    pub(crate) touch: WebFrameTouch,
    pub(crate) animating: bool,
    pub(crate) in_canvas_animating: bool,
    pub(crate) in_canvas_visible: bool,
    pub(crate) in_canvas_dirty: bool,
    pub(crate) checking_gpu: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) compositor_animating: bool,
    pub(crate) srgb_matches: bool,
    pub(crate) urgent_frame: bool,
    pub(crate) has_pending_native_view_focus: bool,
}

/// Whether a web `Gate::QuietTimer` frame produced identical pixels and may skip acquiring and
/// presenting a canvas texture.
///
/// Resting frames (`!animating`, valid snapshot) use `Presented::unchanged_core`. Active
/// offscreen text-fill ticks (`text_fill_only_animating`) and the completion tick where text fill
/// just ended (`!animating`, `shown = true, valid = false`) require an untouched frame with zero
/// pending host/runtime side effects and pass `Presented::unchanged_tick_core` (full 128-bit
/// instance digest, surface metadata, and clean glyph/image atlases).
pub(crate) fn web_frame_unchanged(
    presented: Option<&crate::window::Presented>,
    rt: &crate::runtime::RuntimeCore,
    config: &rune_gpu::SurfaceConfiguration,
    input: WebUnchangedInput,
) -> bool {
    let Some(presented) = presented else {
        return false;
    };
    if input.looped
        || input.pose_only
        || input.checking_gpu
        || input.compositor_draws_own
        || input.compositor_animating
        || input.in_canvas_dirty
        || input.in_canvas_animating
        || !input.srgb_matches
        || input.urgent_frame
        || input.has_pending_native_view_focus
        || rt.has_busy_retained_layers()
        || rt.host.urgent_frame
        || rt.stale()
        || rt.text.families_behind()
    {
        return false;
    }
    if !input.animating {
        if presented.unchanged_core(rt, config, false, None) {
            return true;
        }
        return input.touch.is_untouched()
            && !input.in_canvas_visible
            && presented.unchanged_tick_core(rt, config);
    }
    input.touch.is_untouched()
        && !input.in_canvas_visible
        && rt.text_fill_only_animating()
        && presented.unchanged_tick_core(rt, config)
}

/// How `WebFrameHost::settle` updates `Running::last_presented` after presenting a web GPU frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebPresentedRecord {
    /// Drop any cached snapshot so the next frame always acquires and presents.
    Clear,
    /// Record a valid resting snapshot (`valid = true, shown = true`).
    RecordResting,
    /// Record only the shown snapshot (`valid = false, shown = true`) while deferred offscreen
    /// text shaping (`AnimSource::TEXT_FILL`) is the sole active motion.
    RecordTextFillShown,
}

/// Inputs evaluated in `WebFrameHost::settle` to classify how `Running::last_presented` updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebPresentedRecordInput {
    pub(crate) drawn: bool,
    pub(crate) animating: bool,
    pub(crate) text_fill_only_animating: bool,
    pub(crate) in_canvas_animating: bool,
    pub(crate) in_canvas_visible: bool,
    pub(crate) in_canvas_dirty: bool,
    pub(crate) comp_animating: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) checking_gpu: bool,
    pub(crate) stale: bool,
    pub(crate) has_window_frame: bool,
    pub(crate) has_window_opacity: bool,
    pub(crate) pose_only: bool,
    pub(crate) has_busy_retained: bool,
    pub(crate) has_pending_input: bool,
    pub(crate) keys_queued: bool,
    pub(crate) drag_ends_pending: bool,
    pub(crate) live_pending: bool,
    pub(crate) families_behind: bool,
    pub(crate) async_fallbacks_ready: bool,
    pub(crate) has_pending_captures: bool,
    pub(crate) has_pending_after_presented: bool,
    pub(crate) has_pending_native_view_focus: bool,
    pub(crate) wants_pending_pose_arm: bool,
}

/// Classifies how `WebFrameHost::settle` updates `Running::last_presented` after a GPU present.
#[inline]
pub(crate) fn classify_web_presented_record(input: WebPresentedRecordInput) -> WebPresentedRecord {
    let resting_moving = input.animating || input.comp_animating || input.checking_gpu;
    if should_record_presented_with_pose(
        input.drawn,
        resting_moving,
        input.stale,
        input.has_window_frame,
        input.pose_only,
        input.has_busy_retained,
    ) {
        return WebPresentedRecord::RecordResting;
    }
    if input.drawn
        && input.animating
        && input.text_fill_only_animating
        && !input.in_canvas_animating
        && !input.in_canvas_visible
        && !input.in_canvas_dirty
        && !input.comp_animating
        && !input.compositor_draws_own
        && !input.checking_gpu
        && !input.stale
        && !input.has_window_frame
        && !input.has_window_opacity
        && !input.pose_only
        && !input.has_busy_retained
        && !input.has_pending_input
        && !input.keys_queued
        && !input.drag_ends_pending
        && !input.live_pending
        && !input.families_behind
        && !input.async_fallbacks_ready
        && !input.has_pending_captures
        && !input.has_pending_after_presented
        && !input.has_pending_native_view_focus
        && !input.wants_pending_pose_arm
    {
        WebPresentedRecord::RecordTextFillShown
    } else {
        WebPresentedRecord::Clear
    }
}

/// Whether a web GPU frame should release an existing retained-damage `"last frame"` texture
/// before entering pose-only, pose-arming, or whole-frame branches.
#[inline]
pub(crate) const fn should_release_retained_for_whole_frames(
    force_whole_frames: bool,
    has_retained_damage: bool,
) -> bool {
    force_whole_frames && has_retained_damage
}

/// Pre-planning inputs for deciding whether `platform::web::gpu::prepare_gpu_frame` should
/// short-circuit to whole-frame rendering before scanning instances for partial damage.
///
/// On `wasm32`, scroll-blit planning is compiled out and `AppleTbdr` rejects retained-damage
/// allocation above `8 MiB`, so evaluating static whole-frame blockers and active scroll motion
/// up front avoids running an O(N) damage diff whose result would be discarded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebGpuDamageGate {
    pub(crate) images_changed: bool,
    pub(crate) has_surfaces: bool,
    pub(crate) compositor_draws_own: bool,
    pub(crate) gpu_whole_reason: Option<&'static str>,
    pub(crate) force_whole_frames: bool,
    pub(crate) supports_clear: bool,
    pub(crate) size_cap_reason: Option<&'static str>,
    pub(crate) scroll_active: bool,
}

/// Returns the highest-priority reason a web GPU frame must draw whole without running
/// partial-damage planning, or `None` when loop-patching / partial-damage diffing may proceed.
#[inline]
pub(crate) const fn web_gpu_whole_damage_reason(gate: WebGpuDamageGate) -> Option<&'static str> {
    if gate.images_changed {
        Some("image")
    } else if gate.has_surfaces {
        Some("surface")
    } else if gate.compositor_draws_own {
        Some("compositor")
    } else if let Some(why) = gate.gpu_whole_reason {
        Some(why)
    } else if gate.force_whole_frames {
        Some("whole frames")
    } else if !gate.supports_clear {
        Some("translucent clear")
    } else if let Some(why) = gate.size_cap_reason {
        Some(why)
    } else if gate.scroll_active {
        Some("scrolling")
    } else {
        None
    }
}

#[cfg(test)]
#[path = "present_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "present_loop_tests.rs"]
mod loop_tests;
#[cfg(test)]
#[path = "text_fill_skip_tests.rs"]
mod text_fill_skip_tests;
#[cfg(test)]
#[path = "present_damage_tests.rs"]
mod present_damage_tests;
