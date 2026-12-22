//! Web GPU quiet-frame gating, unchanged-frame skipping (resting and offscreen text-fill ticks),
//! and `Running::last_presented` reconciliation extracted from `platform/web/frame.rs`.

use rune_window::platform::web::WindowExtWebSys;

use crate::frame::host_step::{FrameHost, Gate, StepInfo};
use crate::window::{Presented, rest};

use super::WebFrameHost;
use super::super::gpu::Draw;
use super::super::web_math::{
    self,
    present::{
        WebFrameDecision, WebFrameTouch, WebLoopGate, WebPresentedRecord, WebPresentedRecordInput,
        WebQuietGate, WebUnchangedInput, classify_web_presented_record, decide_web_frame_path,
        web_frame_unchanged, web_quiet_candidate,
    },
};

pub(super) fn side_has_scheduled_gpu_recovery(side: &super::super::gpu::GpuSide) -> bool {
    side.gpu.is_lost()
        || matches!(
            super::super::gpu::surface_health(side),
            web_math::SurfaceHealth::WaitingRetry { .. } | web_math::SurfaceHealth::Unconfigured
        )
}

impl WebFrameHost<'_> {
    pub(super) fn has_scheduled_gpu_recovery(&self) -> bool {
        match &self.r.draw {
            Draw::Gpu(side) => side_has_scheduled_gpu_recovery(side),
            Draw::ContextLost => true,
            Draw::Cpu { .. } | Draw::HandingOver(_) | Draw::TerminalFailed | Draw::Moving => false,
        }
    }

    pub(super) fn note_cpu_paint_error(
        &mut self,
        why: crate::render::cpu_boot::NeedsGpu,
        size: (u32, u32),
        reason: web_math::draw_mode::CpuReason,
    ) {
        self.drawn = false;
        if !self.r.presented {
            let dpr = f64::from(self.r.current_device_scale(self.window));
            // Matches surface.rs::resize_surface_changed: suspend only when the layout/backing
            // box actually collapses to 0 physical pixels (not on fractional sub-pixel boxes with
            // >= 1 physical px or pure transform: scale(0) with a live client box).
            let live_collapsed = self.window.html_canvas().as_ref().is_none_or(|c| {
                let rect = c.get_bounding_client_rect();
                web_math::cpu_canvas::canvas_live_box_collapsed(
                    super::super::health::canvas_hidden_or_detached(c),
                    (c.client_width(), c.client_height()),
                    (rect.width(), rect.height()),
                    dpr,
                )
            });
            if live_collapsed {
                let was_suspended = self.r.suspended;
                self.r.suspended = true;
                self.r.last_presented = None;
                self.r.reset_idle_surface();
                if let Some(cpu) = self.r.draw.cpu_mut() {
                    cpu.on_host_resized();
                }
                if !was_suspended {
                    self.window.reset_cached_size();
                }
                return;
            }
        }
        self.r.cpu_blocked_on_gpu = true;
        self.r.note_covered_dirty();
        self.cpu_needs_gpu_at = Some(self.now.unwrap_or_else(crate::time::Instant::now));
        if web_math::cpu_canvas::should_fail_cpu_pre_present(
            self.r.presented,
            self.r.suspended,
            self.r.is_covered_now(),
            size,
            reason,
        ) {
            self.fatal_error =
                Some(format!("CPU canvas could not paint initial frame ({})", why.name()));
            self.fatal_kind = super::FrameFatalKind::CpuPaint(reason);
        }
    }

    pub(super) fn quiet_gate(&mut self) -> Gate {
        let kind = self.r.draw.kind();
        if matches!(web_math::web_frame_gate(false, kind, false), Gate::Skip) {
            return Gate::Skip;
        }
        if self.r.suspended || (!self.r.presented && self.r.is_covered_now()) {
            if !self.r.presented {
                let (_, should_end) = self.r.on_covered_frame_skipped(self.window, false);
                if should_end {
                    self.should_end = true;
                }
            }
            return Gate::Skip;
        }
        let touch = self.r.frame_touch.take();
        self.touch = touch;
        self.frame_decision = match &self.r.draw {
            Draw::Gpu(side) => decide_web_frame_path(WebLoopGate {
                draw: kind,
                touch,
                checking_gpu: side.renderer.checking_gpu(),
                compositor_draws_own: self.r.app.compositor_draws_own(),
                compositor_animating: self.r.app.compositor_animating(),
                srgb_matches: side.renderer.srgb_blend() == self.r.app.rt().srgb_blend(),
                in_canvas_dirty: self.r.in_canvas.wants_redraw()
                    || self.r.in_canvas.manager.needs_composite_redraw()
                    || self.r.in_canvas.has_live_pending(),
                has_pending_native_view_focus: self.r.native_views.has_pending_focus_events(),
            }),
            _ => WebFrameDecision::Full,
        };
        let quiet_candidate = match &self.r.draw {
            Draw::Gpu(side) => {
                let rt = self.r.app.rt();
                web_quiet_candidate(WebQuietGate {
                    draw: kind,
                    touch,
                    has_valid_presented: Presented::is_valid(&self.r.last_presented),
                    has_shown_presented: Presented::has_shown(&self.r.last_presented),
                    text_fill_only_animating: rt.text_fill_only_animating(),
                    frame_cap_urgent: self.r.frame_cap.is_urgent(),
                    checking_gpu: side.renderer.checking_gpu(),
                    compositor_draws_own: self.r.app.compositor_draws_own(),
                    compositor_animating: self.r.app.compositor_animating(),
                    in_canvas_dirty: self.r.in_canvas.manager.needs_composite_redraw(),
                    in_canvas_visible: self.r.in_canvas.manager.has_visible(),
                    has_pending_native_view_focus: self.r.native_views.has_pending_focus_events(),
                    srgb_matches: side.renderer.srgb_blend() == rt.srgb_blend()
                        && super::super::draw::under_alpha_matches(&self.r.draw, rt),
                    has_pending_input: rt.has_pending_input(),
                    keys_queued: rt.keys_queued(),
                    drag_ends_pending: rt.drag_ends_pending(),
                    live_pending: rt.live_pending(),
                    urgent_frame: rt.host.urgent_frame,
                    families_behind: rt.text.families_behind(),
                    async_fallbacks_ready: rt.text.async_fallbacks_ready(),
                    stale: rt.stale(),
                    has_window_frame: rt.host.window_frame.is_some(),
                    has_window_opacity: rt.host.window_opacity.is_some(),
                    has_pending_captures: rt.has_pending_frame_captures()
                        || rt.has_pending_subtree_captures(),
                    has_pending_after_presented: rt.has_pending_after_presented(),
                })
            }
            _ => false,
        };
        web_math::web_frame_gate(self.r.suspended, kind, quiet_candidate)
    }

    pub(super) fn quiet_is_unchanged(&mut self, info: &StepInfo) -> bool {
        let Draw::Gpu(side) = &self.r.draw else { return false };
        let rt = self.r.app.rt();
        let touch = if self.r.frame_touch.is_untouched() {
            self.touch
        } else {
            WebFrameTouch::Full
        };
        web_frame_unchanged(
            self.r.last_presented.as_ref(),
            rt,
            &side.config,
            WebUnchangedInput {
                looped: self.looped.is_some(),
                touch,
                animating: info.animating,
                in_canvas_animating: self.in_canvas_animating,
                in_canvas_visible: self.r.in_canvas.manager.has_visible(),
                in_canvas_dirty: self.r.in_canvas.manager.needs_composite_redraw(),
                checking_gpu: side.renderer.checking_gpu(),
                compositor_draws_own: self.r.app.compositor_draws_own(),
                compositor_animating: self.r.app.compositor_animating(),
                srgb_matches: side.renderer.srgb_blend() == rt.srgb_blend()
                    && super::super::draw::under_alpha_matches(&self.r.draw, rt),
                urgent_frame: self.urgent_frame,
                has_pending_native_view_focus: self.r.native_views.has_pending_focus_events(),
            },
        )
    }

    pub(super) fn quiet_on_unchanged(&mut self, info: &StepInfo) {
        self.r.app.rt_mut().restore_unchanged_upload_prefix();
        let mut info = *info;
        self.sync_after_step(&mut info);
        if let Draw::Gpu(side) = &mut self.r.draw {
            crate::frame::host_step::watch_element_shaders(
                &mut side.renderer,
                &side.gpu,
                self.r.app.rt_mut(),
            );
        }
        let saved = self.frame_scope.saved_attempt();
        self.frame_scope.end();
        self.r.frame_reports.record_unchanged_no_report(saved);
        self.r.sync_band(self.window);
        self.r.sync_web_images();
        self.r.sync_native_views();
        if self.r.take_quit_or_consent() {
            self.should_end = true;
            return;
        }
        if self.r.app.rt_mut().apply_pending_cold_trim() {
            if let Some(side) = self.r.draw.gpu_mut() {
                side.renderer.trim_spare_to_warm();
            }
            self.r.publish_gpu_snapshots();
        }
        let now = self.now.unwrap_or_else(crate::time::now);
        let comp_animating = self.r.app.compositor_animating();
        let wants_frame = {
            let rt = self.r.app.rt();
            web_math::handover_machine::web_wants_frame(
                info.animating || rt.tooltip_fading() || rt.text.has_retired_paragraphs(),
                rt.has_pending_input(),
                rt.live_pending(),
                comp_animating,
            )
        };
        let urgent_redraw = self.urgent_frame
            || self.r.app.rt_mut().take_urgent_frame()
            || self.retry_handover
            || self.r.app.rt().has_pending_frame_captures()
            || self.r.app.rt().has_pending_after_presented();
        let active = info.animating
            || wants_frame
            || urgent_redraw
            || self.r.in_canvas.wants_redraw()
            || self.r.app.rt().has_pending_input()
            || !self.r.frame_touch.is_untouched();
        if active {
            Presented::clear_valid(&mut self.r.last_presented);
            self.r.frame_cap.note_unchanged_active(now);
            let rest_now = crate::time::now().max(now);
            let mut rest_redraw = false;
            for event in rest::after_draw_events(rest_now, false) {
                rest_redraw |= self.r.step_rest(event);
            }
            let urgent_now = urgent_redraw
                || self.r.app.rt_mut().take_urgent_frame()
                || self.r.app.rt().has_pending_frame_captures()
                || self.r.app.rt().has_pending_after_presented();
            if urgent_now {
                self.r.request_redraw_uncapped(self.window);
            } else if wants_frame
                || rest_redraw
                || self.r.in_canvas.wants_redraw()
                || self.r.app.rt().has_pending_input()
                || !self.r.frame_touch.is_untouched()
            {
                self.r.request_redraw_capped(self.window, now);
            } else {
                self.r.frame_cap.clear_deferred();
            }
        } else {
            let checking = self.r.draw.gpu().is_some_and(|side| side.renderer.checking_gpu());
            let rt = self.r.app.rt();
            if !comp_animating
                && !checking
                && !rt.stale()
                && rt.host.window_frame.is_none()
                && !self.r.app.compositor_draws_own()
            {
                Presented::mark_valid(&mut self.r.last_presented);
            } else {
                self.r.last_presented = None;
            }
            self.r.frame_cap.clear_deferred();
        }
        self.try_gpu_came = self.r.presented;
    }

    pub(super) fn reconcile_presented_on_settle(
        &mut self,
        info: &StepInfo,
        comp_animating: bool,
        checking_gpu: bool,
    ) {
        if let Draw::Gpu(side) = &self.r.draw {
            let rt = self.r.app.rt();
            let compositor_draws_own = self.r.app.compositor_draws_own();
            match classify_web_presented_record(WebPresentedRecordInput {
                drawn: self.drawn,
                animating: info.animating || rt.tooltip_fading(),
                text_fill_only_animating: rt.text_fill_only_animating(),
                in_canvas_animating: self.in_canvas_animating,
                in_canvas_visible: self.r.in_canvas.manager.has_visible(),
                in_canvas_dirty: self.r.in_canvas.manager.needs_composite_redraw(),
                comp_animating,
                compositor_draws_own,
                checking_gpu,
                stale: rt.stale(),
                has_window_frame: rt.host.window_frame.is_some(),
                has_window_opacity: rt.host.window_opacity.is_some(),
                has_pending_input: rt.has_pending_input(),
                keys_queued: rt.keys_queued(),
                drag_ends_pending: rt.drag_ends_pending(),
                live_pending: rt.live_pending(),
                families_behind: rt.text.families_behind(),
                async_fallbacks_ready: rt.text.async_fallbacks_ready(),
                has_pending_captures: rt.has_pending_frame_captures()
                    || rt.has_pending_subtree_captures(),
                has_pending_after_presented: rt.has_pending_after_presented(),
                has_pending_native_view_focus: self.r.native_views.has_pending_focus_events(),
            }) {
                WebPresentedRecord::RecordResting => {
                    Presented::record_core(
                        &mut self.r.last_presented,
                        rt,
                        &side.config,
                        compositor_draws_own,
                    );
                }
                WebPresentedRecord::RecordTextFillShown => {
                    Presented::record_shown_core(
                        &mut self.r.last_presented,
                        rt,
                        &side.config,
                        compositor_draws_own,
                    );
                }
                WebPresentedRecord::Clear => {
                    self.r.last_presented = None;
                }
            }
        } else {
            self.r.last_presented = None;
        }
    }
}