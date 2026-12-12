//! Per-frame redraw loop and host frame request application.

use std::{sync::Arc, time::Duration};
use winit::{event_loop::{ActiveEventLoop, EventLoopProxy}, platform::web::WindowExtWebSys, window::Window};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Missed;
use super::{Browser, Running, Wake, after, draw::HandingOver, error, full_faces, gpu::{self, Draw}, page_fonts, web_math::{self, handover_machine::{HandoverEffect, HandoverEvent}}};
pub(super) use super::surface::{CPU_MAX_DIM, ResizeRedraw, band_css, set_band_height};

impl Running {

    pub(super) fn sync_web_images(&mut self) {
        self.web_images.sync(&self.input.handle, self.app.rt().web_images());
    }

    pub(super) fn sync_native_views(&mut self) {
        let (draws, scale, doc_y) = {
            let rt = self.app.rt();
            let (draws, scale) = crate::native_view::present_draws(rt);
            let doc_y = if self.document {
                f64::from(rt.page_offset()) * f64::from(rt.zoom())
            } else {
                0.0
            };
            (draws, scale, doc_y)
        };
        self.native_views.sync(draws, scale, doc_y);
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
            self.native_views.schedule_focus(cmd);
        }
    }

    pub(super) fn drain_native_view_focus(&mut self) -> bool {
        let events = self.native_views.take_focus_events();
        if events.is_empty() {
            return false;
        }
        let changed = self.app.apply_native_view_focus_events(events);
        if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
            self.native_views.schedule_focus(cmd);
        }
        changed
    }

    /// Applies the window and host requests a frame owes, then flushes the clipboard work they
    /// queued. Every path that lands a frame's requests goes through here.
    pub(super) fn commit_requests(&mut self, window: &Window) {
        self.apply_frame_requests(window);
        self.sync_prewarm_shaders();
        self.clipboard.flush_core(self.app.rt_mut());
    }

    /// Drains runtime `Tx::prewarm_shader` requests, merges them into this canvas's retained
    /// prewarm list, and drives compilation on the active GPU renderer so views waiting on
    /// `Cx::shader_status` settle to `Ready` or `Failed` on web.
    pub(super) fn sync_prewarm_shaders(&mut self) {
        let rt = self.app.rt_mut();
        let incoming = rt.take_prewarm_shaders();
        if !incoming.is_empty() {
            rune_render::element_shader::merge_prewarm_specs(
                &mut self.prewarm_shaders,
                incoming.iter().cloned(),
            );
        }
        if let Draw::Gpu(side) = &mut self.draw {
            if !self.prewarm_shaders.is_empty()
                && side.renderer.prewarm_shaders() != self.prewarm_shaders.as_slice()
            {
                side.renderer.set_prewarm_shaders(self.prewarm_shaders.iter().cloned());
            }
            if !self.prewarm_shaders.is_empty() {
                side.renderer.set_frame_wake(rt.live_wake());
                side.renderer.warm_element_shaders(&side.gpu.device);
                for spec in &incoming {
                    side.renderer.prewarm_shader(&side.gpu.device, spec);
                }
                crate::frame::host_step::watch_element_shaders(&mut side.renderer, &side.gpu, rt);
            }
        }
    }

    fn apply_frame_requests(&mut self, window: &Window) {
        let rt = self.app.rt_mut();
        super::file_dialog::flush(rt, &self.input.handle);
        rt.refuse_user_presence();
        if rt.share_requested() {
            let shared = self.shared.clone();
            if let Some(shown) = rt.take_share(std::sync::Arc::new(move || shared.wake_app())) {
                crate::share::web::show(shown);
            }
        }
        crate::haptics::flush_live(rt, false);
        let _ = rt.host.window_color_scheme.take();
        let _ = rt.host.window_backdrop_request.take();
        let _ = rt.host.window_size_limits.take();
        let _ = rt.host.window_aspect_ratio.take();
        if let Some(keep_awake) = rt.host.window_keep_awake.take() {
            super::input::sync_keep_awake(&self.input.handle, keep_awake);
        }
        super::fullscreen::flush(rt, &self.input.handle);
        let _ = rt.host.represented_file.take_change();
        let _ = rt.host.document_edited.take_change();
        let _ = rt.host.system_chrome.take_change();
        if let Some(&confirm) = rt.host.confirm_leave.take_change() {
            self.lifecycle.set_confirm_leave(confirm);
        }
        rt.host.window_opacity = None;
        if !self.embedded && !self.input.click_through.is_enabled()
            && let Some(title) = rt.host.window_title.take_change()
            && let Some(doc) = web_sys::window().and_then(|w| w.document())
        {
            doc.set_title(title);
        }
        // A page's height is the mirror's, which `sync_input` keeps; the canvas stays the band.
        if self.document {
            rt.host.window_frame = None;
        } else if let Some(req) = rt.host.window_frame.take()
            && let Some((_, h)) = req.size
            && let Some(canvas) = window.canvas()
        {
            canvas.style().set_property("height", super::page::fmt_px(h).as_str()).ok();
        }
    }
}

enum WebDrawable {
    Cpu,
    Gpu(wgpu::SurfaceTexture),
}

enum PreparedWeb {
    Cpu,
    HandingOver { gpu: Option<gpu::PreparedGpu>, flipping: bool },
    Gpu(gpu::PreparedGpu),
}

impl<'a> WebFrameHost<'a> {
    fn new(r: &'a mut Running, window: &'a Arc<Window>, proxy: &'a EventLoopProxy<Wake>) -> Self {
        let frame_scope = r.observability.enter_frame(&mut r.frame_reports);
        Self {
            r, window, proxy, frame_scope, first_presented_at: None, non_ambient_drawn_at: None,
            now: None, commits: 0, had_input: false, tick: false, reblend_tried: None,
            touch: web_math::present::WebFrameTouch::Untouched,
            frame_decision: web_math::present::WebFrameDecision::Full,
            pose_plan: None, encoded_present_frame_id: None, pose_only_drawn: false,
            drawn: false, flip_synced_gpu: false, handover_completed: false, retry_handover: false,
            cpu_needs_gpu_at: None, fatal_error: None, should_end: false, try_gpu_came: false,
        }
    }
}

/// Restores `RendererKind::Cpu` and CPU atlas backing (primary + live in-canvas children) if a
/// `ReadyToFlip` frame synced GPU mode before stepping and then deferred or failed presentation.
fn restore_cpu_if_flip_deferred(flip_synced_gpu: &mut bool, app: &mut dyn super::app::WebApp, in_canvas: &mut super::windows::WebWindows) {
    if !std::mem::replace(flip_synced_gpu, false) { return; }
    let rt = app.rt_mut();
    crate::window::cpu_takes_atlases_back(rt);
    rt.set_renderer_kind(crate::RendererKind::Cpu);
    app.frame(0.0);
    if !in_canvas.manager.is_empty() {
        in_canvas.manager.for_each_rt_mut(|c| if c.renderer_kind() != crate::RendererKind::Cpu { crate::window::cpu_takes_atlases_back(c); c.set_renderer_kind(crate::RendererKind::Cpu); });
        let _ = in_canvas.step(0.0);
    }
}

fn capture_cpu_frames(cpu: &super::cpu_canvas::CpuCanvas, rt: &mut RuntimeCore, frame_capture: &crate::frame::capture::CaptureClient) {
    let captures = rt.take_frame_captures();
    let (w, h) = cpu.size();
    if captures.is_empty() || w == 0 || h == 0 { return; }
    crate::frame::capture::capture_cpu_buffer(cpu.pixels(), (w, h), w as usize * 4, cpu.scale(), captures, &mut |id, res| frame_capture.send(id, res));
}

fn paint_handover_cpu(flip_synced_gpu: &mut bool, cpu: &mut super::cpu_canvas::CpuCanvas, app: &mut dyn super::app::WebApp, in_canvas: &mut super::windows::WebWindows, size: (u32, u32), has_comp: bool, drawn: &mut bool, cpu_blocked_on_gpu: &mut bool) {
    restore_cpu_if_flip_deferred(flip_synced_gpu, app, in_canvas);
    let cap_boot = cpu.boot_cap() && !in_canvas.manager.has_visible();
    *drawn = cpu.paint(app.rt_mut(), size, cap_boot, has_comp, false).is_ok();
    if *drawn { cpu.paint_in_canvas(in_canvas, size); *cpu_blocked_on_gpu = false; }
}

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
    tick: bool,
    reblend_tried: Option<bool>,
    touch: web_math::present::WebFrameTouch,
    frame_decision: web_math::present::WebFrameDecision,
    pose_plan: Option<crate::present::PosePlan>,
    encoded_present_frame_id: Option<crate::present::FrameId>,
    pose_only_drawn: bool,
    drawn: bool,
    flip_synced_gpu: bool,
    handover_completed: bool,
    retry_handover: bool,
    cpu_needs_gpu_at: Option<Instant>,
    fatal_error: Option<String>,
    should_end: bool,
    try_gpu_came: bool,
}

impl FrameHost for WebFrameHost<'_> {
    type Drawable = WebDrawable;
    type Prepared = PreparedWeb;

    fn gate(&mut self) -> Gate {
        let kind = self.r.draw.kind();
        if matches!(web_math::web_frame_gate(self.r.suspended, kind, false), Gate::Skip) {
            return Gate::Skip;
        }
        let touch = self.r.frame_touch.take();
        self.touch = touch;
        self.frame_decision = self.r.evaluate_pose_gate(touch);
        let pose_only = self.frame_decision == web_math::present::WebFrameDecision::PoseOnly;
        let quiet_candidate = match &self.r.draw {
            Draw::Gpu(side) if !pose_only && !touch.is_scroll_only() => {
                let rt = self.r.app.rt();
                self.r.last_presented.is_some() && !side.renderer.checking_gpu() && !self.r.app.compositor_draws_own()
                    && !rt.has_busy_retained_layers() && !rt.has_pending_frame_captures()
                    && !rt.has_pending_after_presented() && !self.r.in_canvas.manager.needs_composite_redraw()
                    && !self.r.native_views.has_pending_focus_events()
                    && side.renderer.srgb_blend() == rt.srgb_blend()
            }
            _ => false,
        };
        web_math::web_frame_gate(self.r.suspended, kind, quiet_candidate)
    }

    fn needs_reblend(&self) -> bool {
        matches!(&self.r.draw, Draw::Gpu(side) if side.renderer.srgb_blend() != self.r.app.rt().srgb_blend())
    }

    fn reblend(&mut self) -> bool {
        let target = self.r.app.rt().srgb_blend();
        self.reblend_tried = Some(target);
        if let Draw::Gpu(side) = &mut self.r.draw {
            gpu::reblend(side, self.r.app.rt_mut());
            self.r.last_presented = None;
        }
        true
    }

    fn step_quiet(&mut self) -> StepInfo { crate::runtime::RuntimeCore::with_passive_shape_mode_in(self, |h| h.r.app.rt_mut(), crate::el::PassiveShapeMode::Hold, Self::step_runtime) }
    fn on_quiet_will_draw(&mut self) { if self.r.app.rt_mut().repaint_dirty_versioned_shapes() { self.tick = false; } }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        let Draw::Gpu(side) = &self.r.draw else { return false };
        !self.tick && self.frame_decision != web_math::present::WebFrameDecision::PoseOnly
            && !side.renderer.checking_gpu() && !self.r.app.compositor_draws_own()
            && !self.r.app.compositor_animating() && !self.r.in_canvas.manager.needs_composite_redraw()
            && !self.r.app.rt().has_busy_retained_layers() && side.renderer.srgb_blend() == self.r.app.rt().srgb_blend()
            && self.r.last_presented.as_ref().is_some_and(|p| p.unchanged_core(self.r.app.rt(), &side.config, info.animating, None))
    }

    fn on_unchanged(&mut self, info: &StepInfo) {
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
        if self.r.app.rt_mut().shell_request.take().is_some() {
            self.should_end = true;
            return;
        }
        self.try_gpu_came = self.r.presented;
    }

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
        if let Draw::Gpu(side) = &mut self.r.draw
            && crate::frame::host_step::flush_element_shader_statuses(&mut side.renderer, &side.gpu, self.r.app.rt_mut())
        {
            self.frame_decision = web_math::present::WebFrameDecision::Full;
        }
        let pose_stepped = if self.frame_decision == web_math::present::WebFrameDecision::PoseOnly {
            match self.r.try_step_retained_pose_only(now) {
                Ok(plan) => Some(plan),
                Err(_) => { self.frame_decision = web_math::present::WebFrameDecision::Full; None }
            }
        } else { None };
        if let Some(plan) = pose_stepped {
            self.r.clock.hold(now); self.tick = false; self.pose_plan = Some(plan);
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
                self.r.app.rt_mut().set_renderer_kind(crate::RendererKind::Gpu);
                self.flip_synced_gpu = true;
            }
        }
        if self.r.drain_native_view_focus() {
            self.touch = web_math::present::WebFrameTouch::Full;
        }
        let tick = self.touch.is_untouched() && !self.r.app.rt().has_busy_retained_layers()
            && matches!(&self.r.draw, Draw::Gpu(side) if !side.renderer.checking_gpu())
            && !self.r.app.compositor_animating() && !self.r.app.compositor_draws_own()
            && self.r.app.rt_mut().paint_cycle_tick();
        self.tick = tick;
        let (_, quit) = self.r.drain_in_canvas();
        if quit { self.should_end = true; }
        if self.flip_synced_gpu && self.r.in_canvas.manager.has_visible() {
            self.r.in_canvas.manager.for_each_rt_mut(|child| {
                if child.renderer_kind() != crate::RendererKind::Gpu {
                    child.invalidate_text_atlas();
                    child.set_renderer_kind(crate::RendererKind::Gpu);
                }
            });
        }
        let (animating, dt) = if tick {
            let dt = now.saturating_duration_since(self.r.clock.last()).as_secs_f64(); self.r.clock.hold(now); (false, dt)
        } else {
            let compositing = self.r.app.compositor_animating(); self.r.app.clock_advance(&mut self.r.clock, now, compositing)
        };
        let in_canvas_animating = self.r.in_canvas.step(dt);
        let animating = animating || in_canvas_animating;
        StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
    }

    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        if let Draw::Gpu(side) = &self.r.draw
            && web_math::should_post_step_reblend(
                side.renderer.srgb_blend(),
                self.r.app.rt().srgb_blend(),
                self.reblend_tried,
            )
        {
            PostStepCheck::Reacquire(ReacquireReason::Reblend)
        } else {
            PostStepCheck::Keep
        }
    }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        if let Some(fid) = self.encoded_present_frame_id.take() {
            let was_pose = self.pose_plan.take().is_some();
            self.r.retire_failed_retained_frame(fid, was_pose, crate::present::PoseRejectReason::CompositorOrEffectPass);
            if was_pose { self.r.app.rt_mut().reconcile_retired_pose_frame(); }
        }
        match reason { ReacquireReason::Reblend => self.reblend() }
    }

    fn on_missed(&mut self, missed: Missed, stepped: bool) {
        if let Some(fid) = self.encoded_present_frame_id.take() {
            let was_pose = self.pose_plan.take().is_some();
            self.r.retire_failed_retained_frame(fid, was_pose, crate::present::PoseRejectReason::SubmitFailed);
        }
        self.r.frame_reports.clear_input();
        self.r.last_presented = None;
        match web_math::web_miss_action(missed) {
            web_math::WebMissAction::Fatal => {
                self.fatal_error = Some("WebGPU canvas acquisition failed".into());
            }
            web_math::WebMissAction::CoveredOnly => {
                if !stepped {
                    self.r.app.covered_wake();
                    self.r.clipboard.flush_core(self.r.app.rt_mut());
                }
                crate::haptics::flush_live(self.r.app.rt_mut(), false);
            }
            web_math::WebMissAction::RetryNextFrame => {
                if !stepped {
                    self.r.app.covered_wake();
                    self.r.clipboard.flush_core(self.r.app.rt_mut());
                }
                crate::haptics::flush_live(self.r.app.rt_mut(), false);
                self.r.request_redraw(self.window);
            }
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
        if !self.tick && self.pose_plan.is_none() { self.r.sync_input(false); }
        let rt = self.r.app.rt();
        let skip_cursor = self.pose_plan.is_some() && (rt.pointer().is_none() || rt.is_touch_input());
        if !skip_cursor && !self.r.in_canvas.manager.has_active_pointer() { self.r.cursor.apply(self.window, rt.cursor(), rt.pointer().is_some()); }
        #[cfg(not(feature = "web-video"))]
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
            if pose_only {
                return RenderPrep::Ready(PreparedWeb::Gpu(gpu::prepare_gpu_pose_frame(side, frame, fid)));
            }
            let (dirty, comp_own) = (self.r.in_canvas.manager.needs_composite_redraw(), self.r.app.compositor_draws_own());
            if dirty { side.damage.reset(); }
            let prepared = gpu::prepare_gpu_frame(side, self.r.app.rt_mut(), frame, false, self.tick && !dirty, comp_own, fid,
                |s, rt, sz, img, lp| Running::maybe_stage_arm_retained_pose_on(s, rt, comp_own, sz, img, lp));
            return RenderPrep::Ready(PreparedWeb::Gpu(prepared));
        }
        if matches!(self.r.draw, Draw::HandingOver { .. }) {
            self.r.sync_retained_present_before_render();
            if let Some(side) = self.r.draw.gpu_mut() { side.renderer.clear_staged_pose(); }
        }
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
                let has_in_canvas = self.r.in_canvas.manager.has_visible();
                let rt = self.r.app.rt_mut();
                let gpu = if draw_gpu {
                    if flipping { side.damage.reset(); }
                    match gpu::acquire_texture(side) {
                        Ok(frame) => {
                            let backing_scale = web_math::cpu_canvas::cpu_backing_scale(rt.env.scale, cpu.boot_cap() && !has_in_canvas);
                            let cpu_size = web_math::cpu_canvas::cpu_backing_size(self.r.size, rt.env.scale, backing_scale);
                            let readback = !flipping && gpu::drift_wanted()
                                && web_math::cpu_canvas::should_count_handover_drift_for_size(true, false, cpu_size, (side.config.width, side.config.height));
                            Some(gpu::prepare_gpu_frame(side, rt, frame, readback, false, compositor_draws_own, None, |_, _, _, _, _| false))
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
                            if web_math::web_miss_action(missed) == web_math::WebMissAction::RetryNextFrame {
                                self.retry_handover = true;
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
        let (size, has_comp) = (self.r.size, self.r.app.has_compositor());
        match (&mut self.r.draw, prepared) {
            // Degradable GPU-only features paint live via `Scene::degraded(true)` inside
            // `CpuCanvas::paint`; non-degradable `NeedsGpu` leaves the last frame up and escalates
            // GPU startup so frame 1 cannot deadlock blank.
            (Draw::Cpu { cpu, reason }, PreparedWeb::Cpu) => {
                let reason_caps = web_math::cpu_canvas::cpu_reason_caps_boot_dpr(*reason);
                if !reason_caps {
                    cpu.set_boot_cap(false);
                }
                let cap_boot = reason_caps && !self.r.in_canvas.manager.has_visible();
                match cpu.paint(self.r.app.rt_mut(), size, cap_boot, has_comp, true) {
                    Ok(_) => {
                        cpu.paint_in_canvas(&mut self.r.in_canvas, size);
                        self.drawn = true; self.r.cpu_blocked_on_gpu = false;
                        capture_cpu_frames(cpu, self.r.app.rt_mut(), &self.r.frame_capture);
                    }
                    Err(_) => {
                        self.drawn = false;
                        self.r.cpu_blocked_on_gpu = true;
                        self.cpu_needs_gpu_at = Some(self.now.unwrap_or_else(Instant::now));
                    }
                }
                false
            }
            (Draw::HandingOver(h), PreparedWeb::HandingOver { gpu, flipping }) => {
                let HandingOver { cpu, side, .. } = &mut **h;
                // Keep painting the visible CPU canvas throughout Building, WaitingChecks, and
                // WaitingDone so animations never freeze. On a clean ReadyToFlip frame, skip the
                // redundant CPU paint unless GPU acquisition missed or encoding triggers a new check.
                if !*flipping || gpu.is_none() {
                    paint_handover_cpu(&mut self.flip_synced_gpu, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, has_comp, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
                }
                let comp = gpu.as_mut().is_some_and(|pg| {
                    let c = gpu::encode_gpu_frame(side, &mut *self.r.app, &mut self.r.in_canvas, pg, &self.r.frame_capture, info.dt, info.update_ms);
                    if !*flipping || side.renderer.checking_gpu() { self.r.app.rt_mut().text.atlas.resident_caches.clear(); }
                    c
                });
                if *flipping && gpu.is_some() && side.renderer.checking_gpu() {
                    paint_handover_cpu(&mut self.flip_synced_gpu, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, has_comp, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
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
        let mut complete_handover = false;
        match (&mut self.r.draw, prepared) {
            (Draw::Cpu { cpu, .. }, PreparedWeb::Cpu) => {
                if cpu.capture_pending_subtrees(self.r.app.rt_mut()) { self.r.frame_touch.mark_full(); }
            }
            (Draw::HandingOver(h), PreparedWeb::HandingOver { gpu, flipping }) => {
                let HandingOver { cpu, side, seq, state, barrier } = &mut **h;
                if let Some(prepared_gpu) = gpu {
                    let window = self.window;
                    let submitted = if flipping {
                        gpu::submit_gpu_frame(side, prepared_gpu, &self.r.frame_capture, || window.pre_present_notify())
                    } else {
                        gpu::submit_gpu_frame(side, prepared_gpu, &self.r.frame_capture, || {})
                    };
                    if submitted.present_ok {
                        let mut copy = submitted.copy;
                        let checking_gpu = side.renderer.checking_gpu();
                        let effects = state.step(seq, HandoverEvent::GpuSubmitted {
                            checking_gpu,
                            now: Instant::now(),
                        });
                        if checking_gpu {
                            crate::marks::mark("web.handover.warming");
                        }
                        for effect in effects {
                            match effect {
                                HandoverEffect::ArmFinishWait { attempt, delay } => {
                                    if let Some(copy) = copy.take()
                                        && web_math::cpu_canvas::should_count_handover_drift_for_size(self.drawn, cpu.last_degraded(), cpu.size(), copy.size)
                                    {
                                        copy.count(cpu.pixels().to_vec());
                                    }
                                    *barrier = Some(gpu::when_done(side, self.proxy, Wake::HandoverDone(attempt)));
                                    let proxy = self.proxy.clone();
                                    after(delay, move || { proxy.send_event(Wake::HandoverTimeout(attempt)).ok(); });
                                    crate::marks::mark("web.handover.drawn");
                                }
                                HandoverEffect::Complete => { complete_handover = true; }
                                _ => {}
                            }
                        }
                    } else {
                        // GPU submit/present failed (e.g. device lost mid-submit): never remove
                        // the visible CPU canvas; roll back any flip GPU sync and retry cleanly.
                        if flipping {
                            let (size, has_comp) = (self.r.size, self.r.app.has_compositor());
                            paint_handover_cpu(&mut self.flip_synced_gpu, cpu, &mut *self.r.app, &mut self.r.in_canvas, size, has_comp, &mut self.drawn, &mut self.r.cpu_blocked_on_gpu);
                        }
                        self.retry_handover = true;
                    }
                }
            }
            (Draw::Gpu(side), PreparedWeb::Gpu(prepared_gpu)) => {
                let window = self.window;
                let submitted = gpu::submit_gpu_frame(side, prepared_gpu, &self.r.frame_capture, || window.pre_present_notify());
                if submitted.present_ok {
                    self.drawn = true;
                    self.pose_only_drawn = submitted.pose_only;
                    let rt = self.r.app.rt_mut();
                    if !side.subtree_readbacks.is_empty() && rt.resolve_subtree_captures(side.subtree_readbacks.poll(Some(&side.gpu.device), side.gpu.is_lost())) {
                        self.r.frame_touch.mark_full();
                    }
                    if rt.has_pending_subtree_captures() {
                        let proxy = self.proxy.clone();
                        let resolved_now = rt.submit_gpu_subtree_captures(
                            &mut side.subtree_readbacks, &side.gpu, &mut side.renderer, move || { proxy.send_event(Wake::App).ok(); },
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
        if complete_handover
            && let Some(cpu) = self.r.draw.complete_handover()
        {
            // Flip canvas visibility atomically in the same rAF turn that presented the
            // fresh GPU frame so active animations continue with zero freeze or jump.
            if let Some(c) = self.window.canvas() { c.style().remove_property("opacity").ok(); }
            cpu.remove();
            self.flip_synced_gpu = false;
            self.r.cpu_blocked_on_gpu = false;
            self.r.last_presented = None;
            self.r.app.rt_mut().set_renderer_kind(crate::RendererKind::Gpu);
            self.drawn = true;
            self.handover_completed = true;
            crate::marks::mark("web.handover.done");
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
        let frame_seq = if self.drawn {
            let at = self.r.frame_reports.stamp().map(|_| submitted);
            let cache = if self.tick || self.pose_only_drawn { crate::FrameCacheCounts::default() } else { self.r.app.rt().cache_counts() };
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
            self.r.input.presented();
            // In a task of its own: a click or key that came with the first frame is handled
            // first, not after what the app starts once it shows (about 9 ms in OpenCode's).
            if let Some(mut ready) = self.r.on_ready.take() {
                let key = self.r.window_key.clone();
                after(Duration::ZERO, move || ready(&crate::WindowHandle::new(&key)));
            }
            page_fonts::share_later(self.r.fonts);
            let proxy = self.proxy.clone();
            full_faces::fetch(std::mem::take(&mut self.r.late_fonts), !self.r.document, move || {
                proxy.send_event(Wake::App).ok();
                proxy.send_event(Wake::Islands).ok();
            });
        }
        if self.drawn {
            self.r.app.inspect_frame();
        }
        if self.r.app.rt_mut().shell_request.take().is_some() {
            self.should_end = true;
            return;
        }
        // Async pipeline checks wake the loop directly via `Wake::GpuCheck` when `popErrorScope()`
        // resolves, so `checking` suppresses `last_presented` caching without spinning rAF.
        let checking = self.r.draw.gpu().is_some_and(|side| side.renderer.checking_gpu());
        let handing = matches!(self.r.draw, Draw::HandingOver(_));
        let comp_animating = self.r.app.compositor_animating();
        if let Draw::Gpu(side) = &self.r.draw {
            let rt = self.r.app.rt();
            let moving = info.animating || comp_animating || checking;
            if web_math::present::should_record_presented_with_pose(
                self.drawn, moving, rt.stale(), rt.host.window_frame.is_some(), self.pose_only_drawn, rt.has_busy_retained_layers(),
            ) {
                crate::window::Presented::record_core(&mut self.r.last_presented, rt, &side.config, self.r.app.compositor_draws_own());
            } else {
                self.r.last_presented = None;
            }
        } else {
            self.r.last_presented = None;
        }
        let wants_frame = {
            let rt = self.r.app.rt();
            web_math::handover_machine::web_wants_frame(
                info.animating,
                rt.has_pending_input(),
                rt.live_pending(),
                comp_animating,
            )
        };
        if self.drawn {
            self.r.finish_in_canvas_present();
            let rt = self.r.app.rt_mut();
            for id in rt.take_after_presented() { rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None)); }
            let _ = self.r.step_rest(crate::window::RestEvent::Drew { now, low: false });
        }
        let rest_dirty = self.r.step_rest(crate::window::RestEvent::Woke { now });
        if wants_frame || rest_dirty || self.r.app.rt().retained_present_animating() || self.r.in_canvas.wants_redraw() || self.r.app.rt().has_pending_frame_captures() || self.r.app.rt().has_pending_after_presented() || self.r.app.rt().has_pending_input() || self.retry_handover || self.handover_completed || !self.r.frame_touch.is_untouched() {
            self.r.request_redraw(self.window);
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
) -> (Option<String>, bool) {
    if r.draw.gpu().is_some_and(|side| gpu::drain_configure_retry(side, r.suspended)) {
        r.last_presented = None;
    }
    let mut host = WebFrameHost::new(r, window, proxy);
    let saved = host.frame_scope.saved_attempt();
    let _ = host_step::run(&mut host);
    host.frame_scope.end();
    host.r.frame_reports.end_attempt(saved);
    (host.fatal_error, host.should_end)
}

impl Browser {
    /// Draws a frame through the shared [`host_step::run`] frame sequencer: the runtime steps,
    /// then the CPU paints it, the GPU draws it, or both while handing over.
    pub(super) fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        if super::panic_hook::is_panicked() { event_loop.exit(); return; }
        self.resize_redraw.step(web_math::ResizeRedrawEvent::Drawing);
        if self.lost_device(event_loop) { return; }
        if self.terminal.failed() { return; }
        self.maybe_restore_webgl();
        self.poll_handover_timeout();
        let (fatal_error, should_end, try_gpu_came, handover_completed, first_presented_at, non_ambient_drawn_at, cpu_needs_gpu_at, embedded, document) = {
            let mut running = self.running.borrow_mut();
            let (Some(window), Some(r)) = (&self.window, &mut *running) else { return };
            if r.draw.gpu().is_some_and(|side| gpu::drain_configure_retry(side, r.suspended)) {
                r.last_presented = None;
            }
            let mut host = WebFrameHost::new(r, window, &self.proxy);
            let saved = host.frame_scope.saved_attempt();
            let _ = host_step::run(&mut host);
            host.frame_scope.end();
            host.r.frame_reports.end_attempt(saved);
            (host.fatal_error, host.should_end, host.try_gpu_came, host.handover_completed, host.first_presented_at, host.non_ambient_drawn_at, host.cpu_needs_gpu_at, host.r.embedded, host.r.document)
        };
        if let Some(msg) = fatal_error {
            if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
                self.enter_terminal_gpu_loss(msg);
                return;
            }
            error(&msg, self.window.as_ref().and_then(|w| w.canvas()).as_ref(), embedded, document);
            self.end(event_loop);
            return;
        }
        if should_end {
            self.end(event_loop);
            return;
        }
        if handover_completed {
            self.arm_lose_gpu_harness();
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
