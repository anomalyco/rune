//! Post-step unchanged drawable drop gate for acquire-first Windows DX12 and macOS Metal frames.

#[cfg(any(target_os = "windows", target_os = "macos"))]
use super::*;

/// Pure pre-check for dropping an acquired Windows DX12 or macOS Metal drawable when the frame
/// step produces no visual change.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) const fn post_step_unchanged_allowed(
    backend_ready: bool, frame_blocked: bool, ran_loop_step: bool, has_pose: bool,
    pending_callbacks: bool, host_or_surface_busy: bool, pending_dcomp_commit: bool, rebinding: bool,
) -> bool {
    backend_ready && !frame_blocked && !ran_loop_step && !has_pose
        && !pending_callbacks && !host_or_surface_busy && !pending_dcomp_commit && !rebinding
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl WindowFrame<'_> {
    pub(super) fn can_drop_unchanged_post_step(&self) -> bool {
        let (Some(l), Some((gpu, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref()) else { return false };
        if !Presented::has_shown(&l.presented) { return false; }
        let (h, s, rt) = (&self.host, &self.state, self.host.app.rt());
        #[cfg(target_os = "windows")]
        let expected_backend = rune_gpu::Backend::Dx12;
        #[cfg(target_os = "macos")]
        let expected_backend = rune_gpu::Backend::Metal;
        let backend_ready = gpu.backend() == expected_backend && !gpu.is_lost() && !renderer.async_pipelines_pending();
        let frame_blocked = s.hidden || s.quiet_step.is_some() || s.urgent_admitted || (cfg!(target_os = "macos") && s.live_resize);
        let has_pose = false;
        let pending_cb = !h.after_presented.is_empty() || rt.has_pending_after_presented() || !h.subtree_readbacks.is_empty();
        let busy = h.in_unsolicited_os_paint() || h.is_tracing() || h.virtual_clock_enabled()
            || h.window_motion_moving() || h.window_motion_pending() || h.opacity_moving()
            || rt.stale() || !self.quiet_surface_matches_window(l);
        #[cfg(target_os = "windows")]
        let (pending_dcomp, rebinding) = {
            let now = s.now.unwrap_or_else(crate::time::now);
            (
                l.native.under_dcomp_pending_commit.is_some() || l.native.under_alpha.opaque_due(now),
                matches!(l.native.mode, crate::window::win32::handover::SurfaceMode::Rebinding { .. }),
            )
        };
        #[cfg(target_os = "macos")]
        let (pending_dcomp, rebinding) = (false, false);
        post_step_unchanged_allowed(
            backend_ready, frame_blocked, s.ran_loop_step, has_pose, pending_cb, busy, pending_dcomp, rebinding,
        ) && self.check_shown_unchanged(l, renderer, false)
    }
}

#[cfg(test)]
mod tests {
    use super::post_step_unchanged_allowed;

    #[test]
    fn allows_only_when_backend_ready_and_all_blockers_clear() {
        assert!(post_step_unchanged_allowed(true, false, false, false, false, false, false, false));
        // Unsupported backend, lost GPU, or pending async pipeline.
        assert!(!post_step_unchanged_allowed(false, false, false, false, false, false, false, false));
        // Hidden launcher, already quiet-stepped, urgent-admitted, or macOS live-resize frame.
        assert!(!post_step_unchanged_allowed(true, true, false, false, false, false, false, false));
        // `ran_loop_step` must not abort as unchanged.
        assert!(!post_step_unchanged_allowed(true, false, true, false, false, false, false, false));
        // `pose_plan` / `encoded_present_frame_id` must not abort as unchanged.
        assert!(!post_step_unchanged_allowed(true, false, false, true, false, false, false, false));
        // `after_presented` or `subtree_readbacks` must not abort as unchanged.
        assert!(!post_step_unchanged_allowed(true, false, false, false, true, false, false, false));
        // Unsolicited OS paint, tracing, virtual clock, window motion, stale rt, or size/scale mismatch.
        assert!(!post_step_unchanged_allowed(true, false, false, false, false, true, false, false));
        // Pending DirectComposition `native_view_under` commit must not be skipped.
        assert!(!post_step_unchanged_allowed(true, false, false, false, false, false, true, false));
        // `SurfaceMode::Rebinding` must still submit so handover commit can complete or retry.
        assert!(!post_step_unchanged_allowed(true, false, false, false, false, false, false, true));
    }
}
