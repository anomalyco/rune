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
}

/// Host conditions allowing an untouched web GPU frame woken only by loops to run
/// `RuntimeCore::loop_step` and `Renderer::arm_loop` instead of a full frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebLoopGate {
    pub(crate) draw: WebDrawKind,
    pub(crate) touch: WebFrameTouch,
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
            && !self.checking_gpu
            && !self.compositor_draws_own
            && !self.compositor_animating
            && self.srgb_matches
            && !self.in_canvas_dirty
            && !self.has_pending_native_view_focus
    }
}

/// Selects [`WebFrameDecision::LoopOnly`] or [`WebFrameDecision::Full`] at
/// `WebFrameHost::gate`, mirroring native `decide_frame_path`.
#[inline]
pub(crate) const fn decide_web_frame_path(loop_gate: WebLoopGate) -> WebFrameDecision {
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
        || gate.checking_gpu
        || gate.compositor_draws_own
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
        || input.checking_gpu
        || input.compositor_draws_own
        || input.compositor_animating
        || input.in_canvas_dirty
        || input.in_canvas_animating
        || !input.srgb_matches
        || input.urgent_frame
        || input.has_pending_native_view_focus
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
    pub(crate) has_pending_input: bool,
    pub(crate) keys_queued: bool,
    pub(crate) drag_ends_pending: bool,
    pub(crate) live_pending: bool,
    pub(crate) families_behind: bool,
    pub(crate) async_fallbacks_ready: bool,
    pub(crate) has_pending_captures: bool,
    pub(crate) has_pending_after_presented: bool,
    pub(crate) has_pending_native_view_focus: bool,
}

/// Classifies how `WebFrameHost::settle` updates `Running::last_presented` after a GPU present.
#[inline]
pub(crate) fn classify_web_presented_record(input: WebPresentedRecordInput) -> WebPresentedRecord {
    let resting_moving = input.animating || input.comp_animating || input.checking_gpu;
    if super::should_record_presented(
        input.drawn,
        resting_moving,
        input.stale,
        input.has_window_frame,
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
        && !input.has_pending_input
        && !input.keys_queued
        && !input.drag_ends_pending
        && !input.live_pending
        && !input.families_behind
        && !input.async_fallbacks_ready
        && !input.has_pending_captures
        && !input.has_pending_after_presented
        && !input.has_pending_native_view_focus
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
/// On `wasm32`, scroll-blit planning is compiled out, partial-damage chunk hints are not wired
/// into `prepare_gpu_frame`, and `AppleTbdr` rejects retained-damage allocation above `8 MiB`, so
/// evaluating active/just-retired non-identity spatial nodes, static whole-frame blockers, and
/// active scroll motion up front avoids diffing content-local coordinates or discarding O(N) work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebGpuDamageGate {
    pub(crate) spatial_whole: bool,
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
    if gate.spatial_whole {
        Some("spatial")
    } else if gate.images_changed {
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

/// Commits a synchronous zero-dt web event frame without charging the prior frame gap to motion
/// started by the event.
///
/// - When neither the runtime nor a custom compositor was animating before the event commit and
///   either becomes active after it, holds `clock` at `now()` (mirroring native
///   `window::step_immediate_input_core`) so the next `rAF`'s `FrameClock::advance_core` does not
///   charge the prior idle or press-hold gap (up to `MAX_GAP`) to newly started tracks.
/// - When motion was already running (`was_animating`), leaves `clock` untouched so running
///   animations keep real elapsed time on the next `rAF`, and records any tracks the commit
///   started or retargeted via `FrameClock::record_event_starts` so `advance_core` delays them
///   past the gap before `now()` (capping their first presented step at `RESUME_STEP`).
#[inline]
pub(crate) fn commit_web_event_frame<T: ?Sized>(
    clock: &mut crate::frame::clock::FrameClock,
    target: &mut T,
    was_animating: bool,
    commit: impl FnOnce(&mut T) -> (bool, &crate::runtime::RuntimeCore),
    now: impl FnOnce() -> crate::time::Instant,
) -> bool {
    let (now_animating, rt) = commit(target);
    if !was_animating && now_animating {
        clock.hold(now());
    } else if was_animating {
        clock.record_event_starts(rt, now);
    }
    now_animating
}

/// Outcome of reconciling an `App::web_document` scroll event with the cached canvas band
/// transform (`Running::band`) and surface coverage state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebPageScrollAction {
    /// Request a browser `rAF` redraw now (`false` while covered so a suppressed redraw cannot
    /// clear `WebRafPhase::Occluded { dirty: true }`).
    pub(crate) request_redraw: bool,
    /// Mark covered state dirty (`Running::note_covered_dirty`) so `Occluded(false)` triggers a
    /// catch-up redraw on both GPU and CPU-canvas backends.
    pub(crate) mark_covered_dirty: bool,
}

/// Reconciles `cached_band` (`Running::band`) and redraw scheduling after `set_page_scroll` for
/// an `App::web_document` scroll event.
///
/// When `bridge.js::keepPageCanvasInView` temporarily moved `canvas.style.transform` to keep an
/// offscreen canvas intersecting the viewport, `cached_band` is cleared so `sync_band` always
/// writes the true `page_offset()` on the next frame (even when `page_offset()` matches the prior
/// cached band) and a redraw or covered-dirty wake is scheduled even when `band_moved` is `false`.
#[inline]
pub(crate) fn reconcile_web_page_scroll(
    cached_band: &mut Option<f32>,
    band_moved: bool,
    canvas_moved: bool,
    covered: bool,
) -> WebPageScrollAction {
    if canvas_moved {
        *cached_band = None;
    }
    let needs_redraw = band_moved || canvas_moved;
    WebPageScrollAction {
        request_redraw: needs_redraw && !covered,
        mark_covered_dirty: needs_redraw && covered,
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
