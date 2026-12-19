//! Per-frame redraw loop and host frame request application.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::platform::web::app::WebAppExt as _;
use std::sync::Arc;
use rune_window::{event_loop::{ActiveEventLoop, EventLoopProxy}, window::Window};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Missed;
use super::{Browser, Running, Wake, after, draw::HandingOver, full_faces, gpu::{self, Draw}, page_fonts, web_math::{self, handover_machine::{HandoverEffect, HandoverEvent, handover_gpu_flip_samples_presented}}};
mod loops;
mod quiet;
pub(super) use super::panic_hook::run_with_island_recovery;
pub(super) use super::surface::{CPU_MAX_DIM, ResizeRedraw, band_css, set_band_height};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameFatalKind { Generic, Swapchain, CpuPaint(web_math::draw_mode::CpuReason) }

enum WebDrawable {
    Cpu,
    Gpu(rune_gpu::SurfaceTexture),
}

enum PreparedWeb {
    Cpu,
    HandingOver { gpu: Option<gpu::PreparedGpu>, flipping: bool },
    Gpu(gpu::PreparedGpu),
}

impl<'a> WebFrameHost<'a> {
    fn new(
        r: &'a mut Running,
        window: &'a Arc<Window>,
        proxy: &'a EventLoopProxy<Wake>,
        in_raf: bool,
        reclaimed_in_raf: bool,
        reclaim_was_untouched: bool,
    ) -> Self {
        let frame_scope = r.observability.enter_frame(&mut r.frame_reports);
        Self {
            r, window, proxy, frame_scope, first_presented_at: None, non_ambient_drawn_at: None,
            now: None, commits: 0, had_input: false, ran_loop_step: false, loop_needs_input_sync: false, urgent_frame: false, in_canvas_animating: false, looped: None, reblend_tried: None,
            touch: web_math::present::WebFrameTouch::Untouched,
            frame_decision: web_math::present::WebFrameDecision::Full,
            pose_plan: None, encoded_present_frame_id: None, pose_only_drawn: false,
            drawn: false, flip_drawn: false, flip_synced_gpu: false, handover_gpu_error: false, retry_handover: false,
            in_raf, reclaimed_in_raf, reclaim_was_untouched, pure_reclaim_stepped: false, gpu_presented_gen: None,
            cpu_needs_gpu_at: None, fatal_error: None, fatal_kind: FrameFatalKind::Generic, should_end: false, try_gpu_came: false,
        }
    }
}

use loops::{capture_cpu_frames, paint_handover_cpu};

struct WebFrameHost<'a> {
    r: &'a mut Running,
    window: &'a Arc<Window>,
    proxy: &'a EventLoopProxy<Wake>,
    frame_scope: crate::frame::stage::FrameStageScope,
    first_presented_at: Option<Instant>,
    non_ambient_drawn_at: Option<Instant>,
    now: Option<Instant>,
    commits: u64,
    had_input: bool,
    ran_loop_step: bool,
    loop_needs_input_sync: bool,
    urgent_frame: bool,
    in_canvas_animating: bool,
    looped: Option<Vec<u32>>,
    reblend_tried: Option<bool>,
    touch: web_math::present::WebFrameTouch,
    frame_decision: web_math::present::WebFrameDecision,
    pose_plan: Option<crate::present::PosePlan>,
    encoded_present_frame_id: Option<crate::present::FrameId>,
    pose_only_drawn: bool,
    drawn: bool,
    flip_drawn: bool,
    flip_synced_gpu: bool,
    handover_gpu_error: bool,
    retry_handover: bool,
    in_raf: bool,
    reclaimed_in_raf: bool,
    reclaim_was_untouched: bool,
    pure_reclaim_stepped: bool,
    gpu_presented_gen: Option<u64>,
    cpu_needs_gpu_at: Option<Instant>,
    fatal_error: Option<String>,
    fatal_kind: FrameFatalKind,
    should_end: bool,
    try_gpu_came: bool,
}

impl FrameHost for WebFrameHost<'_> {
    type Drawable = WebDrawable;
    type Prepared = PreparedWeb;

    fn gate(&mut self) -> Gate { self.quiet_gate() }

    fn needs_reblend(&self) -> bool {
        let rt = self.r.app.rt();
        matches!(&self.r.draw, Draw::Gpu(side) if side.renderer.srgb_blend() != rt.srgb_blend())
            || self.r.draw.needs_under_alpha_reconfigure(rt.transparent, super::draw::draws_need_under_alpha(rt.native_views()))
    }

    fn reblend(&mut self) -> bool {
        self.reblend_tried = Some(self.r.app.rt().srgb_blend());
        if let Draw::Gpu(side) = &mut self.r.draw {
            let rt = self.r.app.rt_mut();
            let want_under = super::draw::draws_need_under_alpha(rt.native_views());
            gpu::reblend(side, rt);
            gpu::sync_under_alpha(side, rt.transparent, want_under);
            self.r.last_presented = None; self.r.reset_idle_surface();
        }
        true
    }

    fn step_quiet(&mut self) -> StepInfo { crate::runtime::RuntimeCore::with_passive_shape_mode_in(self, |h| h.r.app.rt_mut(), crate::el::PassiveShapeMode::Hold, Self::step_runtime) }
    fn on_quiet_will_draw(&mut self) { if self.r.app.rt_mut().repaint_dirty_versioned_shapes() { self.looped = None; self.ran_loop_step = false; } }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool { self.quiet_is_unchanged(info) }

    fn on_unchanged(&mut self, info: &StepInfo) { self.quiet_on_unchanged(info); }

    fn acquire(&mut self) -> Acquire<WebDrawable> {
        let _acquire = StageGuard::enter(FrameStage::Acquire);
        match &mut self.r.draw {
            Draw::Gpu(side) => match gpu::acquire_texture(side) {
                Ok(frame) => Acquire::Ready(WebDrawable::Gpu(frame)),
                Err(missed) => Acquire::Missed(missed),
            },
            Draw::Cpu { .. } | Draw::HandingOver(_) => Acquire::Ready(WebDrawable::Cpu),
            Draw::ContextLost | Draw::TerminalFailed | Draw::Moving => Acquire::Missed(Missed::Unconfigured),
        }
    }

    fn step_runtime(&mut self) -> StepInfo {
        let _phase = super::panic_hook::enter_phase(crate::PanicPhase::View);
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        self.r.frame_reports.latch_input();
        let now = Instant::now();
        self.now = Some(now);
        let (commits, had_input) = {
            let rt = self.r.app.rt();
            (rt.stats.commits, rt.has_pending_input())
        };
        self.commits = commits;
        self.had_input = had_input;
        let mut shaders_changed = false;
        if let Draw::Gpu(side) = &mut self.r.draw
            && crate::frame::host_step::flush_element_shader_statuses(&mut side.renderer, &side.gpu, self.r.app.rt_mut())
        {
            self.frame_decision = web_math::present::WebFrameDecision::Full;
            shaders_changed = true;
        }
        if self.reclaimed_in_raf
            && self.reclaim_was_untouched
            && !shaders_changed
            && self.r.can_skip_poll_on_pure_reclaim(now, had_input)
        {
            self.r.clock.hold(now);
            self.ran_loop_step = false;
            self.loop_needs_input_sync = false;
            self.in_canvas_animating = false;
            self.looped = None;
            self.frame_decision = web_math::present::WebFrameDecision::Full;
            self.pure_reclaim_stepped = true;
            return StepInfo { runtime_animating: false, animating: false, dt: 0.0, update_ms: 0.0, presents_at: None };
        }
        let pose_stepped = if self.frame_decision == web_math::present::WebFrameDecision::PoseOnly {
            match self.r.try_step_retained_pose_only(now) {
                Ok(plan) => Some(plan),
                Err(_) => { self.frame_decision = web_math::present::WebFrameDecision::Full; None }
            }
        } else { None };
        if let Some(plan) = pose_stepped {
            self.r.clock.hold(now); self.ran_loop_step = false; self.in_canvas_animating = false; self.looped = None; self.pose_plan = Some(plan);
            self.encoded_present_frame_id = Some(plan.encoded_frame_id);
            let animating = self.r.app.rt().retained_present_animating() || self.r.app.rt().touch_coast_animating();
            return StepInfo { runtime_animating: animating, animating, dt: 0.0, update_ms: 0.0, presents_at: None };
        }
        if let Draw::HandingOver(h) = &mut self.r.draw {
            let HandingOver { side, seq, state, .. } = &mut **h;
            let _ = side.renderer.poll_breaker_checks(&side.gpu.device);
            let sync_gpu = state
                .step(seq, HandoverEvent::BeginStep { checking_gpu: side.renderer.checking_gpu() })
                .into_iter()
                .any(|e| e == HandoverEffect::SyncGpuRenderer);
            if sync_gpu {
                let adapter_info = std::sync::Arc::new(side.gpu.adapter.get_info());
                super::draw::sync_rt_gpu(self.r.app.rt_mut(), Some(adapter_info));
                self.flip_synced_gpu = true;
            }
        }
        if self.r.drain_native_view_focus() {
            self.touch = web_math::present::WebFrameTouch::Full;
            self.frame_decision = web_math::present::WebFrameDecision::Full;
        }
        let sup = !self.r.draw.supports_under_alpha(self.r.app.rt().transparent);
        self.r.app.rt_mut().paint.set_suppress_under_punch(sup);
        let (_, quit) = self.r.drain_in_canvas();
        if quit { self.should_end = true; }
        if let Draw::Cpu { reason, .. } = &self.r.draw { self.r.in_canvas.set_cpu_render_tier(reason.render_tier()); }
        if self.flip_synced_gpu && self.r.in_canvas.manager.has_visible() {
            self.r.in_canvas.manager.for_each_rt_mut(|child| {
                if child.renderer_kind() != crate::RendererKind::Gpu {
                    child.invalidate_text_atlas();
                    child.set_renderer_kind(crate::RendererKind::Gpu);
                }
            });
        }
        let scroll_before = self.r.app.rt().a11y_scroll_active();
        let stepped = if self.frame_decision == web_math::present::WebFrameDecision::LoopOnly {
            loops::loop_step(&mut self.r.clock, self.r.app.rt_mut(), now)
        } else {
            Err("")
        };
        let (animating, dt) = if let Ok((patched, dt)) = stepped {
            let rt = self.r.app.rt();
            self.ran_loop_step = true;
            self.loop_needs_input_sync =
                scroll_before || rt.a11y_scroll_active() || rt.cycle_shape_spliced();
            self.looped = (!patched.is_empty()).then_some(patched);
            (rt.animating, dt)
        } else {
            self.ran_loop_step = false;
            self.loop_needs_input_sync = false;
            self.looped = None;
            self.frame_decision = web_math::present::WebFrameDecision::Full;
            let compositing = self.r.app.compositor_animating();
            self.r.app.clock_advance(&mut self.r.clock, now, compositing)
        };
        self.urgent_frame = self.r.app.rt_mut().take_urgent_frame();
        let in_canvas_animating = self.r.in_canvas.step(dt);
        self.in_canvas_animating = in_canvas_animating;
        let animating = animating || in_canvas_animating;
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        let rt = self.r.app.rt();
        let need_srgb = matches!(&self.r.draw, Draw::Gpu(side) if web_math::should_post_step_reblend(side.renderer.srgb_blend(), rt.srgb_blend(), self.reblend_tried));
        let need_alpha = self.r.draw.needs_under_alpha_reconfigure(rt.transparent, super::draw::draws_need_under_alpha(rt.native_views()));
        if need_srgb || need_alpha { PostStepCheck::Reacquire(ReacquireReason::Reblend) } else { PostStepCheck::Keep }
    }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        if let Some(fid) = self.encoded_present_frame_id.take() {
            let was_pose = self.pose_plan.take().is_some();
            self.r.retire_failed_retained_frame(fid, was_pose, crate::present::PoseRejectReason::CompositorOrEffectPass);
            if was_pose { self.r.app.rt_mut().reconcile_retired_pose_frame(); }
        }
        #[allow(unreachable_patterns)]
        match reason { ReacquireReason::Reblend => self.reblend(), _ => true }
    }

    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        if let Some(fid) = self.encoded_present_frame_id.take() {
            let was_pose = self.pose_plan.take().is_some();
            self.r.retire_failed_retained_frame(fid, was_pose, crate::present::PoseRejectReason::SubmitFailed);
        }
        self.r.frame_reports.clear_input();
        self.r.last_presented = None;
        let retry = match web_math::web_miss_action(missed) {
            web_math::WebMissAction::Fatal if !web_math::should_suppress_fatal_web_miss(self.r.presented, self.r.is_covered_now(), self.has_scheduled_gpu_recovery()) => {
                self.fatal_error = Some("WebGPU canvas acquisition failed".into());
                self.fatal_kind = FrameFatalKind::Swapchain;
                return;
            }
            web_math::WebMissAction::Fatal | web_math::WebMissAction::CoveredOnly => false,
            web_math::WebMissAction::RetryNextFrame => true,
        };
        let polled = if !retry {
            let (polled, end) = self.r.on_covered_frame_skipped(self.window, stepped);
            self.should_end |= end;
            polled
        } else {
            false
        };
        if !stepped && !polled {
            self.r.app.covered_wake();
            self.r.clipboard.flush_core(self.r.app.rt_mut());
        }
        crate::haptics::flush_live(self.r.app.rt_mut(), false);
        if retry {
            self.r.request_redraw(self.window);
        }
    }

    fn sync_after_step(&mut self, info: &mut StepInfo) {
        let now = self.now.unwrap_or_else(Instant::now);
        info.update_ms = now.elapsed().as_secs_f64() * 1000.0;
        self.r.commit_requests(self.window); if self.r.drain_and_catch_up_in_canvas() { self.should_end = true; }
        // A menu asked for opens as the page's own elements (bridge.js `showMenu`), once the frame
        // that asked has laid out what it anchors to.
        if !self.r.app.rt().popup_waits_for_layout() {
            match self.r.app.rt_mut().take_popup() {
                Some(Some(show)) => {
                    let rt = self.r.app.rt();
                    self.r.input.show_menu(&show, rt.surface_dark());
                }
                Some(None) => { self.r.app.resolve_popup(None).ok(); }
                None => {}
            }
        }
        if (!self.ran_loop_step || self.loop_needs_input_sync) && self.pose_plan.is_none() {
            self.r.sync_input(false);
        } else {
            self.r.sync_focus_a11y();
        }
        let rt = self.r.app.rt();
        let skip_cursor = self.pose_plan.is_some() && (rt.pointer().is_none() || rt.is_touch_input());
        if !skip_cursor && !self.r.in_canvas.manager.has_active_pointer() { self.r.cursor.apply(self.window, rt.cursor(), rt.pointer().is_some()); }
        #[cfg(not(feature = "native-surface"))]
        if !rt.surfaces.is_empty() {
            self.fatal_error = Some("native video surfaces are unsupported on web".into());
        }
    }

    fn prepare_render(&mut self, drawable: WebDrawable, _info: &mut StepInfo) -> RenderPrep<PreparedWeb> {
        let _upload = StageGuard::enter(FrameStage::Upload);
        if self.fatal_error.is_some() {
            if let Some(fid) = self.encoded_present_frame_id.take() {
                let was_pose = self.pose_plan.take().is_some();
                self.r.retire_failed_retained_frame(fid, was_pose, crate::present::PoseRejectReason::SubmitFailed);
            }
            return RenderPrep::Abort;
        }
        self.r.sync_prewarm_shaders();
        if let Draw::Gpu(side) = &self.r.draw {
            let size = (side.config.width, side.config.height);
            let (fid, pose_only) = self.r.prepare_retained_pose_for_render(self.pose_plan.take(), size);
            self.encoded_present_frame_id = fid;
            let (Draw::Gpu(side), WebDrawable::Gpu(frame)) = (&mut self.r.draw, drawable) else {
                return RenderPrep::Abort;
            };
            side.renderer.core.set_collect_sampled_surfaces(self.r.frame_reports.wanted());
            if pose_only {
                return RenderPrep::Ready(PreparedWeb::Gpu(gpu::prepare_gpu_pose_frame(side, frame, self.r.whole_frames, fid)));
            }
            let (dirty, comp_own) = (self.r.in_canvas.manager.needs_composite_redraw(), self.r.app.compositor_draws_own());
            if dirty { side.damage.reset(); }
            let looped = if dirty { None } else { self.looped.take() };
            let prepared = gpu::prepare_gpu_frame(side, self.r.app.rt_mut(), frame, false, looped, comp_own, self.r.whole_frames, fid,
                |s, rt, sz, img, lp| Running::maybe_stage_arm_retained_pose_on(s, rt, comp_own, sz, img, lp));
            return RenderPrep::Ready(PreparedWeb::Gpu(prepared));
        }
        if matches!(self.r.draw, Draw::HandingOver { .. }) {
            self.r.sync_retained_present_before_render();
            if let Some(side) = self.r.draw.gpu_mut() { side.renderer.clear_staged_pose(); }
        }
        let (presented, covered) = (self.r.presented, self.r.is_covered_now());
        match (&mut self.r.draw, drawable) {
            (Draw::Cpu { .. }, WebDrawable::Cpu) => RenderPrep::Ready(PreparedWeb::Cpu),
            (Draw::HandingOver(h), WebDrawable::Cpu) => {
                let HandingOver { cpu, side, seq, state, .. } = &mut **h;
                let _ = side.renderer.poll_breaker_checks(&side.gpu.device);
                let rt = self.r.app.rt_mut();
                gpu::reblend(side, rt);
                let mut draw_gpu = false;
                let mut flipping = false;
                let prep_effects = state.step(seq, HandoverEvent::PrepareFrame {
                    checking_gpu: side.renderer.checking_gpu(),
                });
                for effect in prep_effects {
                    if effect == HandoverEffect::PrecheckFeatures {
                        side.renderer.precheck_layer_features(&side.gpu.device, &rt.instances);
                        for checked in state.step(seq, HandoverEvent::Prechecked {
                            checking_gpu: side.renderer.checking_gpu(),
                        }) {
                            match checked {
                                HandoverEffect::DrawGpuFrame => { draw_gpu = true; }
                                HandoverEffect::DrawFlipFrame => { draw_gpu = true; flipping = true; }
                                _ => {}
                            }
                        }
                    }
                }
                let compositor_draws_own = self.r.app.compositor_draws_own();
                let allow_scaled = !self.r.in_canvas.manager.has_visible() && !(self.r.app.has_compositor() && self.r.app.compositor_supports_cpu());
                let rt = self.r.app.rt_mut();
                let gpu = if draw_gpu {
                    if flipping { side.damage.reset(); }
                    side.renderer.core.set_collect_sampled_surfaces(flipping && self.r.frame_reports.wanted());
                    match gpu::acquire_texture(side) {
                        Ok(frame) => {
                            let paint_native = web_math::cpu_canvas::cpu_effective_native_size(self.r.size, rt.viewport, rt.env.scale);
                            let backing_scale = web_math::cpu_canvas::cpu_backing_scale_for_size(paint_native, rt.env.scale, cpu.cap().effective(allow_scaled));
                            let cpu_size = web_math::cpu_canvas::cpu_backing_size(paint_native, rt.env.scale, backing_scale);
                            let readback = !flipping && gpu::drift_wanted()
                                && web_math::cpu_canvas::should_count_handover_drift_for_size(true, false, cpu_size, (side.config.width, side.config.height));
                            Some(gpu::prepare_gpu_frame(side, rt, frame, readback, None, compositor_draws_own, self.r.whole_frames, None, |_, _, _, _, _| false))
                        }
                        Err(missed) => {
                            let msg = format!("the GPU's hand-over frame wasn't drawn ({missed:?})");
                            web_sys::console::warn_1(&format!("rune: {msg}").into());
                            rune_core::diagnostic::emit(
                                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                                rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                                Some(self.r.window_key.as_str()),
                                &msg,
                            );
                            match web_math::handover_machine::handover_miss_action(missed, presented, covered, quiet::side_has_scheduled_gpu_recovery(side)) {
                                web_math::handover_machine::HandoverMissAction::RetryNextFrame => self.retry_handover = true,
                                web_math::handover_machine::HandoverMissAction::FailHandover => {
                                    self.handover_gpu_error |= state.step(seq, HandoverEvent::GpuError).into_iter().any(|e| e == HandoverEffect::FailGpuError);
                                }
                                web_math::handover_machine::HandoverMissAction::Wait => {}
                            }
                            None
                        }
                    }
                } else {
                    None
                };
                RenderPrep::Ready(PreparedWeb::HandingOver { gpu, flipping })
            }
            _ => RenderPrep::Abort,
        }
    }

    fn render(&mut self, prepared: &mut PreparedWeb, info: &StepInfo) -> bool {
        let _encode = StageGuard::enter(FrameStage::Encode);
        let size = self.r.size;
        match (&mut self.r.draw, prepared) {
            // Degradable GPU-only features paint live via `Scene::degraded(true)` inside
            // `CpuCanvas::paint`; non-degradable `NeedsGpu` leaves the last frame up and escalates
            // GPU startup so frame 1 cannot deadlock blank.
            (Draw::Cpu { cpu, reason }, PreparedWeb::Cpu) => {
                let cap = web_math::cpu_canvas::CpuBackingCap::for_reason(*reason);
                cpu.set_cap(cap);
                let eff_cap = cap.effective(!self.r.in_canvas.manager.has_visible());
                match cpu.paint(&mut *self.r.app, size, eff_cap, true, info.dt, info.update_ms) {
                    Ok((_, comp_anim)) => {
                        cpu.paint_in_canvas(&mut self.r.in_canvas, size);
                        self.drawn = true; self.r.cpu_blocked_on_gpu = false;
                        capture_cpu_frames(cpu, self.r.app.rt_mut(), &self.r.frame_capture);
                        comp_anim
                    }
                    Err(why) => { let reason = *reason; self.note_cpu_paint_error(why, size, reason); false }
                }
            }
            (Draw::HandingOver(h), PreparedWeb::HandingOver { gpu, flipping }) => {
                let HandingOver { cpu, side, .. } = &mut **h;
                // Keep painting the visible CPU canvas throughout Building, WaitingChecks, and
                // WaitingDone so animations never freeze. On a clean ReadyToFlip frame, skip the
                // redundant CPU paint unless GPU acquisition missed or encoding triggers a new check.
                if !*flipping || gpu.is_none() {
                    let mut restore = self.flip_synced_gpu || self.r.app.rt().renderer_kind() != crate::RendererKind::Cpu;
                    paint_handover_cpu(&mut restore, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
                    self.flip_synced_gpu = restore;
                }
                let comp = gpu.as_mut().is_some_and(|pg| {
                    let c = gpu::encode_gpu_frame(side, &mut *self.r.app, &mut self.r.in_canvas, pg, &self.r.frame_capture, info.dt, info.update_ms);
                    self.r.app.rt_mut().text.atlas.resident_caches.clear();
                    c
                });
                if *flipping && gpu.is_some() && side.renderer.checking_gpu() {
                    paint_handover_cpu(&mut self.flip_synced_gpu, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
                }
                if self.drawn && !*flipping {
                    capture_cpu_frames(cpu, self.r.app.rt_mut(), &self.r.frame_capture);
                }
                comp
            }
            (Draw::Gpu(side), PreparedWeb::Gpu(prepared_gpu)) => {
                gpu::encode_gpu_frame(side, &mut *self.r.app, &mut self.r.in_canvas, prepared_gpu, &self.r.frame_capture, info.dt, info.update_ms)
            }
            _ => false,
        }
    }

    fn submit_and_present(&mut self, prepared: PreparedWeb, _info: &StepInfo) -> Instant {
        let _submit = StageGuard::enter(FrameStage::Submit);
        match (&mut self.r.draw, prepared) {
            (Draw::Cpu { cpu, .. }, PreparedWeb::Cpu) => {
                if cpu.capture_pending_subtrees(self.r.app.rt_mut()) { self.r.frame_touch.mark_full(); }
            }
            (Draw::HandingOver(h), PreparedWeb::HandingOver { gpu, flipping }) => {
                let HandingOver { cpu, side, seq, state, baseline_error_gen, barrier } = &mut **h;
                let mut gpu_failed = side.gpu.error_gen() != *baseline_error_gen;
                if !gpu_failed && let Some(prepared_gpu) = gpu {
                    let window = self.window;
                    let submitted = if flipping {
                        gpu::submit_gpu_frame(side, &self.r.in_canvas, prepared_gpu, &self.r.frame_capture, || window.pre_present_notify())
                    } else {
                        gpu::submit_gpu_frame(side, &self.r.in_canvas, prepared_gpu, &self.r.frame_capture, || {})
                    };
                    gpu_failed = side.gpu.error_gen() != *baseline_error_gen;
                    if !gpu_failed && submitted.present_ok {
                        let checking_gpu = side.renderer.checking_gpu();
                        if handover_gpu_flip_samples_presented(flipping, checking_gpu, self.drawn) {
                            crate::frame::encoded::collect_sampled_surfaces(&mut self.r.frame_reports, &side.renderer); self.flip_drawn = true;
                        } else if flipping { side.renderer.core.set_collect_sampled_surfaces(false); }
                        if side.backend == rune_gpu::Backend::BrowserWebGpu {
                            self.gpu_presented_gen = Some(side.surface_generation());
                        }
                        let mut copy = submitted.copy;
                        let effects = state.step(seq, HandoverEvent::GpuSubmitted {
                            checking_gpu,
                            now: Instant::now(),
                        });
                        if checking_gpu {
                            crate::marks::mark("web.handover.warming");
                        }
                        for effect in effects {
                            if let HandoverEffect::ArmFinishWait { attempt, delay } = effect {
                                if let Some(copy) = copy.take()
                                    && web_math::cpu_canvas::should_count_handover_drift_for_size(self.drawn, cpu.last_degraded(), cpu.size(), copy.size)
                                {
                                    copy.count(cpu.pixels().to_vec());
                                }
                                *barrier = Some(gpu::when_done(side, self.proxy, Wake::HandoverDone(attempt)));
                                let proxy = self.proxy.clone();
                                after(delay, move || { proxy.send_event(Wake::HandoverTimeout(attempt)).ok(); });
                                if !flipping {
                                    crate::marks::mark("web.handover.drawn");
                                }
                            }
                        }
                    } else if !gpu_failed {
                        // GPU submit/present failed (e.g. device lost mid-submit): never remove
                        // the visible CPU canvas; roll back any flip GPU sync and retry cleanly.
                        if flipping {
                            let size = self.r.size;
                            paint_handover_cpu(&mut self.flip_synced_gpu, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
                        }
                        self.retry_handover = true;
                    }
                }
                if gpu_failed {
                    if state.step(seq, HandoverEvent::GpuError).into_iter().any(|e| e == HandoverEffect::FailGpuError) {
                        self.handover_gpu_error = true;
                    }
                    if flipping {
                        let size = self.r.size;
                        paint_handover_cpu(&mut self.flip_synced_gpu, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
                    }
                }
            }
            (Draw::Gpu(side), PreparedWeb::Gpu(prepared_gpu)) => {
                let window = self.window;
                let submitted = gpu::submit_gpu_frame(side, &self.r.in_canvas, prepared_gpu, &self.r.frame_capture, || window.pre_present_notify());
                if submitted.present_ok {
                    crate::frame::encoded::collect_sampled_surfaces(&mut self.r.frame_reports, &side.renderer);
                    if side.backend == rune_gpu::Backend::BrowserWebGpu {
                        self.gpu_presented_gen = Some(side.surface_generation());
                    }
                    self.drawn = true;
                    self.pose_only_drawn = submitted.pose_only;
                    let rt = self.r.app.rt_mut();
                    if !side.subtree_readbacks.is_empty() && rt.resolve_subtree_captures(side.subtree_readbacks.poll(Some(&side.gpu.device), side.gpu.is_lost())) {
                        self.r.frame_touch.mark_full();
                    }
                    if rt.has_pending_subtree_captures() {
                        let proxy = self.proxy.clone();
                        let resolved_now =
                            crate::render::runtime_hooks::submit_gpu_subtree_captures(
                                rt,
                                &mut side.subtree_readbacks,
                                &side.gpu,
                                &mut side.renderer,
                                move || {
                                    proxy.send_event(Wake::App).ok();
                                },
                            );
                        if resolved_now || (web_math::needs_device_poll(side.backend) && !side.subtree_readbacks.is_empty()) {
                            self.r.frame_touch.mark_full();
                        }
                    }
                    if submitted.pose_only && let Some(fid) = submitted.encoded_present_frame_id {
                        self.r.note_retained_pose_submit_succeeded(fid);
                    }
                    self.encoded_present_frame_id = submitted.encoded_present_frame_id;
                } else {
                    self.drawn = false;
                    self.encoded_present_frame_id = None;
                    if let Some(fid) = submitted.encoded_present_frame_id {
                        self.r.retire_failed_retained_frame(fid, submitted.pose_only, crate::present::PoseRejectReason::SurfaceOrDeviceLost);
                    }
                }
            }
            _ => {}
        }
        Instant::now()
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.r.clock), self.r.app.rt_mut())
    }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) {
        let now = self.now.unwrap_or(submitted);
        // Close `Redraw` and the thread-local stage scope before encoded delivery and before
        // post-report work (`sync_band`, `sync_web_images`, `inspect_frame`, `on_ready`).
        let saved = self.frame_scope.saved_attempt();
        self.frame_scope.end();
        let frame_seq = if self.drawn || self.flip_drawn {
            let at = self.r.frame_reports.stamp().map(|_| submitted);
            let cache = if self.ran_loop_step || self.pose_only_drawn { crate::FrameCacheCounts::default() } else { self.r.app.rt().cache_counts() };
            self.r.frame_reports.set_cache_counts(cache);
            self.r.frame_reports.drawn(at, None, now, info.update_ms)
        } else {
            self.r.frame_reports.clear_input();
            self.r.frame_reports.end_attempt(saved);
            None
        };
        if self.drawn {
            self.r.note_retained_frame_presented(self.encoded_present_frame_id.take(), frame_seq);
        }
        // In the same commit as the frame: the canvas moves to where this frame drew it.
        self.r.sync_band(self.window);
        if !self.pose_only_drawn { self.r.sync_web_images(); self.r.sync_native_views(); }
        // Only an ambient loop's step (a frame its wake asked for, no commit, nothing else moving).
        let ambient = {
            let rt = self.r.app.rt();
            !self.had_input && !info.runtime_animating && rt.stats.commits == self.commits && rt.ambient.is_some()
        };
        if self.drawn && !ambient { self.non_ambient_drawn_at = Some(now); }
        if self.drawn && !self.r.presented {
            self.r.presented = true;
            self.first_presented_at = Some(now);
            crate::marks::mark("web.first.presented");
            self.r.input.presented(&self.r.shared);
            self.r.on_first_frame_presented();
            page_fonts::share_later(self.r.fonts, self.r.shared.clone());
            let proxy = self.proxy.clone();
            full_faces::fetch(
                std::mem::take(&mut self.r.late_fonts),
                !self.r.document,
                Some(self.r.window_key.clone()),
                move || {
                    proxy.send_event(Wake::App).ok();
                    proxy.send_event(Wake::Islands).ok();
                },
            );
        }
        if self.drawn {
            self.r.publish_frame_gpu_snapshots_if_enabled();
        }
        if self.drawn && !self.r.app.rt().is_panicked() {
            self.r.app.inspect_frame();
        }
        if self.r.take_quit_or_consent() {
            self.should_end = true;
            return;
        }
        // Async pipeline checks wake the loop directly via `Wake::GpuCheck` when `popErrorScope()`
        // resolves, so `checking` suppresses `last_presented` caching without spinning rAF.
        let checking = self.r.draw.gpu().is_some_and(|side| side.renderer.checking_gpu());
        let handing = matches!(self.r.draw, Draw::HandingOver(_));
        let comp_animating = self.r.app.compositor_animating();
        self.reconcile_presented_on_settle(info, comp_animating, checking);
        let wants_frame = {
            let rt = self.r.app.rt();
            web_math::handover_machine::web_wants_frame(
                info.animating || rt.tooltip_fading(),
                rt.has_pending_input(),
                rt.live_pending(),
                comp_animating,
            )
        };
        let pure_reclaim = self.pure_reclaim_stepped
            || (self.reclaimed_in_raf
                && self.reclaim_was_untouched
                && !self.had_input
                && !info.animating
                && !comp_animating
                && self.r.app.rt().stats.commits == self.commits);
        if let Some(configure_gen) = self.gpu_presented_gen.take() {
            self.r.note_idle_surface_presented(now, configure_gen);
        }
        let mut rest_redraw = false;
        if self.drawn {
            if !pure_reclaim {
                self.r.frame_cap.note_presented(now, submitted);
                let present_now = crate::time::now().max(submitted).max(now);
                for event in crate::window::rest::after_draw_events(present_now, false) {
                    rest_redraw |= self.r.step_rest(event);
                }
            }
            self.r.finish_in_canvas_present();
            let rt = self.r.app.rt_mut();
            for id in rt.take_after_presented() { rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None)); }
        }
        if self.r.app.rt_mut().apply_pending_cold_trim() {
            if let Some(side) = self.r.draw.gpu_mut() {
                side.renderer.trim_spare_to_warm();
            }
            self.r.publish_gpu_snapshots();
        }
        let urgent_redraw = self.urgent_frame || self.r.app.rt_mut().take_urgent_frame() || self.retry_handover || self.r.app.rt().has_pending_frame_captures() || self.r.app.rt().has_pending_after_presented() || (!self.in_raf && self.r.idle_surface.is_pending_reclaim());
        if self.r.suspended {
            self.r.frame_cap.clear_deferred();
        } else if urgent_redraw {
            self.r.request_redraw_uncapped(self.window);
        } else if wants_frame || rest_redraw || self.r.app.rt().text.has_retired_paragraphs() || self.r.app.rt().retained_present_animating() || self.r.in_canvas.wants_redraw() || self.r.app.rt().has_pending_input() || !self.r.frame_touch.is_untouched() {
            self.r.request_redraw_capped(self.window, submitted);
        } else {
            self.r.frame_cap.clear_deferred();
        }
        self.try_gpu_came = (self.r.presented || self.r.cpu_blocked_on_gpu) && !handing;
    }
}

/// Runs one frame for an embedded island `Running` instance through the shared `WebFrameHost`.
/// Returns `(fatal_error, should_unmount)`.
pub(super) fn redraw_island(
    r: &mut Running,
    window: &Arc<Window>,
    proxy: &EventLoopProxy<Wake>,
    in_raf: bool,
) -> (Option<String>, bool) {
    run_with_island_recovery(r, window, crate::PanicPhase::View, |r| {
        r.ensure_webgpu_surface_configured();
        if r.draw.gpu().is_some_and(|side| gpu::drain_configure_retry(side, r.suspended)) {
            r.last_presented = None;
            r.reset_idle_surface();
        }
        let (reclaimed_in_raf, reclaim_was_untouched) = if in_raf {
            r.prepare_idle_surface_reclaim_in_raf()
        } else {
            (false, false)
        };
        let mut host = WebFrameHost::new(r, window, proxy, in_raf, reclaimed_in_raf, reclaim_was_untouched);
        let saved = host.frame_scope.saved_attempt();
        let _ = host_step::run(&mut host);
        host.frame_scope.end();
        host.r.frame_reports.end_attempt(saved);
        (host.fatal_error, host.should_end)
    })
    .unwrap_or((None, false))
}

impl Browser {
    /// Draws a frame through the shared [`host_step::run`] frame sequencer: the runtime steps,
    /// then the CPU paints it, the GPU draws it, or both while handing over.
    pub(super) fn redraw(&mut self, event_loop: &ActiveEventLoop, in_raf: bool) {
        if super::panic_hook::is_panicked() { event_loop.exit(); return; }
        self.resize_redraw.step(web_math::ResizeRedrawEvent::Drawing);
        if self.lost_device(event_loop) { return; }
        if self.terminal.failed() { return; }
        self.maybe_restore_webgl();
        self.poll_handover_timeout();
        let Some((fatal_error, fatal_kind, should_end, try_gpu_came, handover_gpu_error, first_presented_at, non_ambient_drawn_at, cpu_needs_gpu_at, embedded, document)) = ({
            let mut running = self.running.borrow_mut();
            let (Some(window), Some(r)) = (&self.window, &mut *running) else { return };
            run_with_island_recovery(r, window, crate::PanicPhase::View, |r| {
                r.ensure_webgpu_surface_configured();
                if r.draw.gpu().is_some_and(|side| gpu::drain_configure_retry(side, r.suspended)) {
                    r.last_presented = None;
                    r.reset_idle_surface();
                }
                if r.draw.cpu_mut().is_some_and(|c| c.is_gl_lost()) {
                    r.last_presented = None;
                    r.frame_touch.mark_full();
                }
                let (reclaimed_in_raf, reclaim_was_untouched) = if in_raf {
                    r.prepare_idle_surface_reclaim_in_raf()
                } else {
                    (false, false)
                };
                let mut host = WebFrameHost::new(r, window, &self.proxy, in_raf, reclaimed_in_raf, reclaim_was_untouched);
                let saved = host.frame_scope.saved_attempt();
                let _ = host_step::run(&mut host);
                host.frame_scope.end();
                host.r.frame_reports.end_attempt(saved);
                (host.fatal_error, host.fatal_kind, host.should_end, host.try_gpu_came, host.handover_gpu_error, host.first_presented_at, host.non_ambient_drawn_at, host.cpu_needs_gpu_at, host.r.embedded, host.r.document)
            })
        }) else { return };
        if let Some(msg) = fatal_error {
            self.finish_frame_fatal(event_loop, fatal_kind, msg, embedded, document);
            return;
        }
        if should_end {
            self.end(event_loop);
            return;
        }
        if handover_gpu_error {
            self.fail_handover_gpu_error();
        }
        if self.start.is_cpu_first() {
            if let Some(at) = cpu_needs_gpu_at {
                self.on_cpu_needs_gpu(at);
            } else if let Some(at) = first_presented_at {
                self.on_first_cpu_frame(at);
            } else if let Some(at) = non_ambient_drawn_at {
                self.on_cpu_frame_drawn(at);
            }
        }
        // A GPU that came before the first frame is taken up after it.
        if try_gpu_came { self.gpu_came(); }
    }
}
