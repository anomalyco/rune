//! Offscreen frame acquisition, rendering, presentation and capture.

use rune_json::json;

use crate::app::SharedCore;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
    draw_ui, prepare_gpu_resources,
};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{FrameTiming, Shot, crop, tree_json_core};

use super::super::app::{HeadlessApp, HeadlessRenderArgs};
use super::super::report_traffic_light_overlaps;
#[cfg(feature = "frame-profile")]
use super::frame_cpu_ms;
use super::{
    FrameShot, HeadlessFrame, HeadlessLoop, PreparedCpuFrame, PreparedGpuFrame,
    PreparedHeadlessFrame, SETTLE_PASSES, should_skip_raster_frame, step_window_frame,
    take_window_frame,
};

type FrameDeliver<'a> =
    dyn FnMut(FrameShot, crate::tooling::record::DecodedFrame) -> Result<(), String> + 'a;

enum RenderPrepAction {
    Ready(PreparedHeadlessFrame),
    Settle { shot: Shot, want_pixels: bool, first_pixels: bool },
}

/// Stack-borrowed, type-erased view of [`HeadlessFrame`] so heavy [`FrameHost`] stages compile
/// once instead of monomorphizing per delivery closure `F`.
struct ErasedFrame<'a, 'b, 'app> {
    state: &'a mut HeadlessLoop<'b>,
    app: &'a mut (dyn HeadlessApp + 'app),
    shared_core: &'a SharedCore,
    shortcuts: &'a rune_host::app::shell_hooks::ShortcutsGuard,
    menus: &'a mut rune_host::app::shell_hooks::MenuGuard,
    deliver: &'a mut FrameDeliver<'a>,
    k: usize,
    first_frame: bool,
    real_t: f64,
    frame_start: Instant,
    script_had_events: bool,
    requested_place: &'a mut Option<crate::windows::PlaceRequest>,
    want_pixels: &'a mut bool,
    first_pixels: &'a mut bool,
    encoded_stamp: &'a mut Option<Instant>,
    pending_cpu_frame: &'a mut Option<(FrameShot, crate::tooling::record::DecodedFrame)>,
    frame_scope: &'a mut crate::frame::stage::FrameStageScope,
    #[cfg(feature = "frame-profile")]
    fp_alloc0: u64,
    #[cfg(feature = "frame-profile")]
    fp_commits0: u64,
    #[cfg(feature = "frame-profile")]
    fp_cpu0: Option<crate::frame::profile::ThreadCpuMark>,
    #[cfg(feature = "frame-profile")]
    fp_events: usize,
}

impl<'a, 'b, F: FnMut(FrameShot, crate::tooling::record::DecodedFrame) -> Result<(), String>>
    HeadlessFrame<'a, 'b, F>
{
    #[inline]
    fn as_erased(&mut self) -> ErasedFrame<'_, 'b, 'a> {
        ErasedFrame {
            state: self.state,
            app: self.app,
            shared_core: self.shared_core,
            shortcuts: self.shortcuts,
            menus: self.menus,
            deliver: self.deliver,
            k: self.k,
            first_frame: self.first_frame,
            real_t: self.real_t,
            frame_start: self.frame_start,
            script_had_events: self.script_had_events,
            requested_place: &mut self.requested_place,
            want_pixels: &mut self.want_pixels,
            first_pixels: &mut self.first_pixels,
            encoded_stamp: &mut self.encoded_stamp,
            pending_cpu_frame: &mut self.pending_cpu_frame,
            frame_scope: &mut self.frame_scope,
            #[cfg(feature = "frame-profile")]
            fp_alloc0: self.fp_alloc0,
            #[cfg(feature = "frame-profile")]
            fp_commits0: self.fp_commits0,
            #[cfg(feature = "frame-profile")]
            fp_cpu0: self.fp_cpu0,
            #[cfg(feature = "frame-profile")]
            fp_events: self.fp_events,
        }
    }
}

fn lock_clip_crop(s: &mut HeadlessLoop<'_>, rt: &RuntimeCore, k: usize) {
    if s.crop_locked || k < s.start_frame {
        return;
    }
    match crop::clip_rect_for(rt, s.args, s.scale, (s.wp, s.hp), s.has_sink) {
        Ok(rect) => {
            s.clip_crop.set(rect);
            if let Some(trace) = &mut s.trace { trace.crop(rect, s.scale); }
        }
        Err(err) => s.record_error(err),
    }
    s.crop_locked = true;
}

fn update_snap_crop(s: &mut HeadlessLoop<'_>, rt: &RuntimeCore, snap: bool) {
    if !snap {
        return;
    }
    match crop::snap_rect(rt, s.args, s.scale, (s.wp, s.hp)) {
        Ok(rect) => s.snap_crop.set(rect),
        Err(err) => s.record_error(err),
    }
}

impl ErasedFrame<'_, '_, '_> {
    #[inline(never)]
    fn before_acquire(&mut self) {
        let s = &mut *self.state;
        take_window_frame(self.app.rt_mut(), &mut s.frame_anim, self.real_t, &mut s.limits);
        if !s.idle {
            step_window_frame(self.app.rt_mut(), &mut s.frame_anim, self.real_t, s.scale);
        }
        {
            let rt = self.app.rt_mut();
            rt.host.window_resting = s.frame_anim.is_none() && rt.host.window_frame.is_none();
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if let Some(g) = s.gate.as_mut() { self.app.gate_before(g); }
    }

    #[inline(never)]
    fn step_runtime(&mut self) -> StepInfo {
        let _runtime = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Runtime);
        let _ = self.app.rt_mut().paint.take_video_decode_ms();
        let s = &mut *self.state;
        let step = s.step_delta_for(self.first_frame, self.real_t);
        // `RUNE_LOOP_CHECK=1`: every frame asks for a loop-only step first, and the step is
        // compared with the ordinary frame that runs instead, or says why it wouldn't run. A
        // window never asks after a script's kind of event (`LoopFrame::touched`); here the
        // step's own refusal shows for those too, counted apart.
        let asked = (self.app.rt().loop_check_on() && self.k > 0 && s.frame_anim.is_none())
            .then(|| self.app.rt_mut().loop_step(step));
        self.app.tick_overlay(self.real_t);
        let mut animating = self.app.frame(step);
        if let Some(asked) = asked {
            s.loop_check.add(self.real_t, self.script_had_events, asked, self.app.rt_mut().loop_checked());
        }
        s.settle_outcome = None;
        if s.args.settle && s.is_settle_frame(self.k) {
            if let (_, Some(settled)) = self.app.settle_layout_passes(SETTLE_PASSES) {
                animating = settled;
            }
            if !s.has_comp && let Some(timeout) = self.app.settle_ready_timeout() {
                let outcome = super::settle::wait_settle_ready_app(
                    self.app,
                    self.shortcuts,
                    self.menus,
                    &s.wake,
                    self.k,
                    self.real_t,
                    timeout,
                    &mut animating,
                );
                s.settle_outcome = Some(outcome);
                s.settle_summary.record(outcome);
            }
        }
        StepInfo {
            runtime_animating: animating,
            animating,
            dt: step,
            update_ms: 0.0,
            presents_at: None,
        }
    }

    #[inline(never)]
    fn prepare_reacquire(&mut self, reason: ReacquireReason) -> bool {
        match reason {
            ReacquireReason::Reblend => {
                // `Tx::set_srgb_blend`: the same bytes (sRGB-encoded) reach the readback either way.
                self.state.reblend_offscreen(self.app.rt_mut());
                true
            }
            #[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
            ReacquireReason::NativeMaterials => true,
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(any(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")), target_vendor = "apple"))]
            ReacquireReason::SurfaceUsage => true,
            #[allow(unreachable_patterns)]
            _ => true,
        }
    }

    #[inline(never)]
    fn sync_after_step(&mut self, info: &mut StepInfo) {
        let s = &mut *self.state;
        self.app.open_popup_headless();
        // As on macOS, a frame change this commit asked for starts with the springs it
        // started, which have shown a step unless they held for the window.
        if let Some(limits) = self.app.rt_mut().host.window_size_limits.take() {
            s.limits = limits.as_tuple();
        }
        if self.app.rt().host.window_frame.is_some() {
            let shown = if self.app.rt_mut().host.fit.take_held() { 0.0 } else { info.dt };
            take_window_frame(self.app.rt_mut(), &mut s.frame_anim, self.real_t - shown, &mut s.limits);
        }
        s.idle = !info.runtime_animating && s.frame_anim.is_none();
        // Updates, poll and input handlers place too; the latest request this frame wins.
        if let Some(place) = self.shared_core.take_place().or(self.requested_place.take()).or(s.early_place.take()) {
            let (display, frame) = s.desktop.place(&place, s.size);
            self.app.rt_mut().set_window_origin((frame[0], frame[1]));
            let record = json!({ "t": self.real_t, "display": display, "frame": frame });
            println!("rune-placed {record}");
            s.placed = Some(record);
        }
        info.update_ms = self.frame_start.elapsed().as_secs_f64() * 1000.0;
        let mut boot = s.cpu_boot.borrow_mut();
        if let Some(tool) = boot.as_mut() {
            tool.frame(self.app.rt_mut(), (s.wp, s.hp), self.k, (info.update_ms * 1e6) as u64, self.k == s.snap_frame);
        }
    }

    #[inline(never)]
    fn prepare_render(&mut self, info: &StepInfo) -> RenderPrepAction {
        let shot = self.state.frame_shot(self.k);
        let first_pixels = self.state.args.first_pixels && self.k == 0;
        let want_pixels = shot.dump || shot.video || shot.sink || shot.snap || first_pixels;
        let in_gpu_sink_range = self.state.has_gpu_sink()
            && self.k >= self.state.start_frame
            && self.k < self.state.start_frame.saturating_add(self.state.frames);
        let has_pending_captures = self.app.rt().has_pending_frame_captures();
        if should_skip_raster_frame(
            want_pixels,
            in_gpu_sink_range,
            self.state.has_comp,
            has_pending_captures,
            self.state.has_sink,
            self.state.has_gpu_sink(),
            self.state.args,
        ) {
            if let Some(g) = self.state.gpu.as_mut() {
                g.renderer.disarm_damage();
                if let Some((ov, _)) = g.overlay.as_mut() {
                    let _mask = crate::frame::stage::mask_outer_scope();
                    let rt = self.app.rt();
                    let surface_dark = rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), self.state.dark);
                    let _ = ov.frame(self.real_t, info.dt, surface_dark);
                }
            } else if let Some(c) = self.state.cpu.as_mut() {
                c.tick_overlay_only(self.app.rt(), self.real_t, info.dt, self.state.dark);
            }
            *self.want_pixels = false;
            *self.first_pixels = false;
            return RenderPrepAction::Ready(PreparedHeadlessFrame::NoGpu);
        }
        if self.state.gpu.is_none() && self.state.cpu.is_none() {
            let res = if self.state.has_comp && !self.app.compositor_supports_cpu() {
                self.state
                    .ensure_gpu_with_policy(self.app, None, None, true)
                    .map_err(super::HeadlessGpuInitError::into_message)
            } else {
                self.state.ensure_pixel_backend(self.app)
            };
            if let Err(err) = res {
                self.state.record_error(err);
                *self.want_pixels = false;
                *self.first_pixels = false;
                return RenderPrepAction::Ready(PreparedHeadlessFrame::NoGpu);
            }
        }
        let blocker = self.state.cpu.as_mut().and_then(|c| c.prepare_and_check_blocker(self.app.rt_mut()));
        if let Some(hard) = blocker
            && let Err(err) = self.state.promote_cpu_to_gpu(self.app)
        {
            self.state.record_error(format!(
                "CPU renderer cannot draw {} and GPU promotion failed: {err}",
                hard.name()
            ));
            *self.want_pixels = false;
            *self.first_pixels = false;
            return RenderPrepAction::Ready(PreparedHeadlessFrame::NoGpu);
        }
        if self.state.args.settle && self.state.is_settle_frame(self.k) && self.state.has_comp {
            return RenderPrepAction::Settle { shot, want_pixels, first_pixels };
        }
        if self.state.cpu.is_some() {
            let s = &*self.state;
            let chrome = (want_pixels && s.args.chrome_overlay).then(|| self.app.rt().headless_chrome_current());
            *self.want_pixels = want_pixels;
            *self.first_pixels = first_pixels;
            return RenderPrepAction::Ready(PreparedHeadlessFrame::Cpu(PreparedCpuFrame {
                shot: FrameShot { shot, chrome, size: s.size, wp: s.wp, hp: s.hp, time_s: self.real_t },
                prerendered_comp_animating: None,
            }));
        }
        let _upload = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Upload);
        let s = &mut *self.state;
        let (wp, hp) = (s.wp, s.hp);
        let encoder = {
            let g = s.gpu.as_mut().unwrap();
            crate::frame::encoded::begin_sampled_surfaces(&s.reports, &mut g.renderer);
            prepare_gpu_resources(&mut g.renderer, &g.gpu, self.app.rt_mut(), (wp, hp), false);
            g.gpu.device.create_command_encoder(&Default::default())
        };
        let (gpu_frame, copy_for_implicit_snap) = s.acquire_gpu_frame(self.k, self.real_t, want_pixels);
        let chrome = (want_pixels && s.args.chrome_overlay).then(|| self.app.rt().headless_chrome_current());
        *self.want_pixels = want_pixels;
        *self.first_pixels = first_pixels;
        RenderPrepAction::Ready(PreparedHeadlessFrame::Gpu(PreparedGpuFrame {
            encoder,
            shot: FrameShot { shot, chrome, size: s.size, wp, hp, time_s: self.real_t },
            capture: None,
            gpu_frame,
            copy_for_implicit_snap,
            prerendered_comp_animating: None,
        }))
    }

    #[inline(never)]
    fn render(&mut self, prepared: &mut PreparedHeadlessFrame, info: &StepInfo) -> bool {
        let s = &mut *self.state;
        if s.error.is_some() {
            return false;
        }
        let prepared = match prepared {
            PreparedHeadlessFrame::NoGpu => {
                lock_clip_crop(s, self.app.rt(), self.k);
                return false;
            }
            PreparedHeadlessFrame::Cpu(prepared) => {
                let comp_animating = match prepared.prerendered_comp_animating {
                    Some(anim) => anim,
                    None => match s.cpu.as_mut().unwrap().paint_app(self.app, info.dt, info.update_ms) {
                        Ok(anim) => anim,
                        Err(hard) => {
                            s.record_error(format!(
                                "headless CPU renderer could not paint frame ({})",
                                hard.name()
                            ));
                            return false;
                        }
                    },
                };
                #[cfg(any(test, feature = "test-hooks"))]
                super::super::run_pool::note_headless_raster_frame();
                s.target_rendered_frame = Some(self.k);
                {
                    let c = s.cpu.as_ref().unwrap();
                    c.answer_captures(self.app.rt_mut(), s.scale);
                }
                lock_clip_crop(s, self.app.rt(), self.k);
                update_snap_crop(s, self.app.rt(), prepared.shot.shot.snap);
                return comp_animating;
            }
            PreparedHeadlessFrame::Gpu(prepared) => prepared,
        };
        let _encode = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Encode);
        let hdr_encode = s.has_hdr_gpu_encode();
        let (wp, hp, scale, dark, has_comp) = (s.wp, s.hp, s.scale, s.dark, s.has_comp);
        let comp_animating = {
            let g = s.gpu.as_mut().unwrap();
            let (out_texture, out_view) = match prepared.gpu_frame.as_ref() {
                Some(gf) if !hdr_encode => (&gf.texture, &gf.view),
                _ => (g.target.texture(), &g.target.view),
            };
            let view = g.alpha.as_ref().map_or(out_view, |a| &a.view);
            let comp_animating = if let Some(anim) = prepared.prerendered_comp_animating {
                anim
            } else if has_comp {
                self.app.render_compositor(HeadlessRenderArgs {
                    device: &g.gpu.device,
                    queue: &g.gpu.queue,
                    encoder: &mut prepared.encoder,
                    target: view,
                    format: g.target_format,
                    size: (wp, hp),
                    dt: info.dt,
                    update_ms: info.update_ms,
                    ui: &mut g.renderer,
                })
            } else {
                let opacity = self.app.overlay_opacity();
                let rt = self.app.rt_mut();
                let clear = rt.clear_color_for([wp as f32, hp as f32]);
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                if opacity < 1.0 - 1e-4 {
                    crate::overlay::headless::draw_ui_faded(&mut g.renderer, &g.gpu, &mut prepared.encoder, view, rt, (wp, hp), clear, opacity);
                } else {
                    draw_ui(&mut g.renderer, &g.gpu, &mut prepared.encoder, view, rt, (wp, hp), clear);
                }
                #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                {
                    let _ = opacity;
                    draw_ui(&mut g.renderer, &g.gpu, &mut prepared.encoder, view, rt, (wp, hp), clear);
                }
                false
            };
            if let Some((ov, ui)) = g.overlay.as_mut() {
                let _mask = crate::frame::stage::mask_outer_scope();
                let rt = self.app.rt();
                let ort = ov.frame(self.real_t, info.dt, rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), dark));
                if !ort.instances.is_empty() {
                    ui.set_fade_stops(ort.fade_stops());
                    ui.set_dither(ort.dither());
                    ui.set_element_shaders(ort.element_shaders());
                    ui.set_layer_masks(ort.layer_masks());
                    ui.set_layer_motion_blurs(ort.layer_motion_blurs());
                    ui.set_layer_drop_shadows(ort.layer_drop_shadows());
                    ui.set_layer_render_effects(ort.layer_render_effects());
                    ui.set_backdrop_filters(ort.backdrop_filters());
                    ui.set_effect_backdrops(ort.effect_backdrops());
                    ui.set_spatial_nodes(ort.spatial_nodes());
                    ui.prepare_ui(&g.gpu.device, &g.gpu.queue, &mut ort.text.atlas, &ort.instances, (wp, hp));
                    ui.draw_over(&mut prepared.encoder, view);
                }
            }
            let captures = self.app.rt_mut().take_frame_captures();
            if !captures.is_empty() {
                let src_texture = g.alpha.as_ref().map_or(out_texture, |a| a.texture());
                let can_copy = src_texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
                prepared.capture = crate::frame::capture::encode_gpu_captures(
                    &g.gpu.device,
                    &mut prepared.encoder,
                    src_texture,
                    can_copy,
                    g.target_format,
                    self.app.rt().srgb_blend(),
                    (wp, hp),
                    scale,
                    captures,
                    &mut |id, res| self.app.rt_mut().answer_frame_capture(id, res),
                );
            }
            if let Some(alpha) = &g.alpha {
                alpha.draw(&mut prepared.encoder, out_view);
            }
            if prepared.copy_for_implicit_snap && prepared.gpu_frame.is_some() {
                prepared.encoder.copy_texture_to_texture(
                    out_texture.as_image_copy(),
                    g.target.texture().as_image_copy(),
                    rune_gpu::Extent3d { width: wp, height: hp, depth_or_array_layers: 1 },
                );
            }
            comp_animating
        };
        lock_clip_crop(s, self.app.rt(), self.k);
        update_snap_crop(s, self.app.rt(), prepared.shot.shot.snap);
        if *self.want_pixels {
            s.make_readback_room(&mut self.deliver);
            if s.error.is_none()
                && let Some(g) = s.gpu.as_mut()
            {
                let copy_src = if hdr_encode { g.target.texture() } else { prepared.gpu_frame.as_ref().map_or(g.target.texture(), |gf| &gf.texture) };
                if let Some(rb) = g.readback.as_mut() {
                    rb.copy_texture(&mut prepared.encoder, copy_src, prepared.shot);
                }
            }
        }
        s.run_gpu_before_submit(&mut prepared.encoder, prepared.gpu_frame.as_ref());
        #[cfg(any(test, feature = "test-hooks"))]
        super::super::run_pool::note_headless_raster_frame();
        if prepared.gpu_frame.is_none() || hdr_encode || prepared.copy_for_implicit_snap {
            s.target_rendered_frame = Some(self.k);
        }
        comp_animating
    }

    #[inline(never)]
    fn submit_and_present(&mut self, prepared: PreparedHeadlessFrame, info: &StepInfo) -> Instant {
        let s = &mut *self.state;
        if s.error.is_some() {
            return crate::time::now();
        }
        match prepared {
            PreparedHeadlessFrame::NoGpu => {
                *self.encoded_stamp = s.reports.stamp();
            }
            PreparedHeadlessFrame::Cpu(prepared) => {
                *self.encoded_stamp = s.reports.stamp();
                if *self.want_pixels {
                    let opacity = self.app.overlay_opacity();
                    let rgba = {
                        let c = s.cpu.as_mut().unwrap();
                        c.to_srgb_rgba8(self.app.rt(), self.real_t, info.dt, s.dark, opacity)
                    };
                    let frame = crate::tooling::record::DecodedFrame {
                        rgba8: Some(rgba),
                        rgba16le: None,
                        color: crate::image::ColorInfo::default(),
                    };
                    *self.pending_cpu_frame = Some((prepared.shot, frame));
                }
            }
            PreparedHeadlessFrame::Gpu(mut prepared) => {
                {
                    let g = s.gpu.as_mut().unwrap();
                    let submission = {
                        let _submit = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Submit);
                        if let Some((_, ui)) = g.overlay.as_ref() {
                            ui.before_submit(&mut prepared.encoder);
                        }
                        g.renderer.submit(&g.gpu.queue, prepared.encoder)
                    };
                    if let Some((_, ui)) = g.overlay.as_ref() {
                        ui.note_first_frame_submitted();
                    }
                    g.in_flight.push(submission);
                    *self.encoded_stamp = crate::frame::encoded::stamp_encoded(&mut s.reports, &g.renderer);
                }
                s.finish_gpu_submit(prepared.gpu_frame, prepared.shot.shot);
                if *self.want_pixels
                    && let Some(g) = s.gpu.as_mut()
                    && let Some(rb) = g.readback.as_mut()
                {
                    rb.submitted();
                }
                if let Some(batch) = prepared.capture {
                    let g = s.gpu.as_ref().unwrap();
                    for (id, res) in batch.finish_blocking(&g.gpu.device) {
                        self.app.rt_mut().answer_frame_capture(id, res);
                    }
                }
            }
        }
        let rt = self.app.rt_mut();
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if let Some(ov) = self.app.overlay_mut() {
            ov.deliver_committed_headless();
        }
        crate::time::now()
    }

    #[inline(never)]
    fn settle(&mut self, info: &StepInfo) {
        let s = &mut *self.state;
        self.frame_scope.end();
        s.reports.set_cache_counts(self.app.rt().cache_counts());
        s.reports.drawn(*self.encoded_stamp, None, self.frame_start, info.update_ms);
        let ms = self.frame_start.elapsed().as_secs_f64() * 1000.0;
        #[cfg(feature = "frame-profile")]
        {
            // Convert the frame's raw CPU mark before taking phase deltas so that once Windows'
            // cycle rate is known here, `take()` sees the cached rate for every phase too.
            let cpu_ms = frame_cpu_ms(self.fp_cpu0, crate::frame::profile::thread_cpu_since);
            let phases = crate::frame::profile::take();
            let rt = self.app.rt_mut();
            s.profile.push(crate::frame::profile::Row {
                phases,
                update_ms: info.update_ms,
                encode_ms: ms - info.update_ms,
                events: self.fp_events,
                allocations: procwatch::alloc::thread_allocations() - self.fp_alloc0,
                commits: rt.stats.commits - self.fp_commits0,
                // The gate reads and clears the same reasons after the profile.
                why: if s.gate.is_some() { rt.commit.commit_why() } else { rt.take_commit_why() },
                shaped: rt.stats.shaped,
                animating: info.animating,
                cpu_ms,
            });
        }
        let decode_ms = self.app.rt_mut().paint.take_video_decode_ms();
        let ui_ms = (ms - decode_ms).max(0.0);
        s.idle &= !info.animating;
        s.cpu_ms.push(ui_ms);
        if self.k > 0 {
            if info.animating { s.anim_ms.push(ui_ms) } else { s.rest_ms.push(ui_ms) }
        }
        if s.has_comp && let Some(g) = s.gpu.as_mut() {
            // Pace like a display link so a compositor's async readbacks (GPU timers) land between frames.
            rune_gpu::health::poll(&g.gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
            g.in_flight.clear();
        }
        // Cropped traces begin with the captured range so their header has the locked crop.
        if let Some(tr) = s.trace.as_mut() && (!s.args.capture_crop_requested() || s.crop_locked) {
            self.app.rt_mut().paint.add_video_decode_ms(decode_ms);
            tr.frame_timed_core(self.app.rt_mut(), self.real_t * 1000.0, ms, FrameTiming::default());
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if let Some(g) = s.gate.as_mut() { self.app.gate_frame(g, info.animating); }
        if s.error.is_some() {
            return;
        }
        if let Some((shot, frame)) = self.pending_cpu_frame.take() {
            if *self.first_pixels {
                use std::io::Write as _;
                let marker = json!({
                    "headless_ms": s.launched.elapsed().as_secs_f64() * 1000.0,
                    "state_ms": s.state_ms,
                    "runtime_ms": s.runtime_ms,
                    "gpu_init_ms": s.init_ms,
                    "frame_cpu_ms": ms,
                    "readback_ms": 0.0,
                    "pixel_bytes": frame.byte_len(),
                });
                println!("rune-first-pixels {marker}");
                std::io::stdout().flush().ok();
            }
            if let Err(err) = (self.deliver)(shot, frame) {
                s.record_error(err);
            }
        } else if *self.first_pixels {
            s.finish_first_pixels_readback(ms, &mut self.deliver);
        } else if *self.want_pixels {
            s.poll_ready_readbacks(&mut self.deliver);
        }
        if let Some(g) = s.gpu.as_mut() {
            g.in_flight.pace(&g.gpu.device);
        }
        s.poll_gpu_sink();
        if self.k == s.snap_frame
            && s.args.chrome_overlay
            && let Some(lights) = self.app.rt().headless_chrome_current().traffic_light_rects_in(s.size.0, crate::labels::rtl())
        {
            report_traffic_light_overlaps(self.app.rt(), &lights);
        }
        if let Some(base) = &s.args.tree {
            let at_snap = self.k == s.snap_frame;
            let has_extra = s.tree_frames.iter().any(|&(f, _)| f == self.k);
            if at_snap || has_extra {
                let mut tree = tree_json_core(self.app.rt(), self.real_t);
                if let Some(placed) = &s.placed { tree["placed"] = placed.clone(); }
                if let Some(outcome) = s.settle_outcome {
                    tree["settle"] = outcome.to_json();
                }
                crate::tooling::apply_tree_hook(&mut tree);
                crate::tooling::sanitize_non_finite(&mut tree);
                let text = rune_json::to_string_pretty(&tree).unwrap();
                if at_snap && let Err(err) = crate::tooling::try_write_tree_file(base, &text) {
                    s.record_error(err);
                }
                for &(frame, idx) in &s.tree_frames {
                    if frame == self.k
                        && let Err(err) = crate::tooling::try_write_tree_file(&crate::tooling::tree_at_path(base, idx), &text)
                    {
                        s.error.get_or_insert(err);
                    }
                }
            }
        }
    }
}

impl<F: FnMut(FrameShot, crate::tooling::record::DecodedFrame) -> Result<(), String>> FrameHost for HeadlessFrame<'_, '_, F> {
    type Drawable = ();
    type Prepared = PreparedHeadlessFrame;

    #[inline]
    fn gate(&mut self) -> Gate { Gate::Draw }

    #[inline]
    fn before_acquire(&mut self) { self.as_erased().before_acquire(); }

    #[inline]
    fn needs_reblend(&self) -> bool {
        self.state.gpu.as_ref().is_some_and(|g| g.renderer.srgb_blend() != self.app.rt().srgb_blend())
    }

    #[inline]
    fn reblend(&mut self) -> bool {
        self.state.reblend_offscreen(self.app.rt_mut());
        true
    }

    #[inline]
    fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

    #[inline]
    fn step_runtime(&mut self) -> StepInfo { self.as_erased().step_runtime() }

    #[inline]
    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        if self.needs_reblend() {
            PostStepCheck::Reacquire(ReacquireReason::Reblend)
        } else {
            PostStepCheck::Keep
        }
    }

    #[inline]
    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        self.as_erased().prepare_reacquire(reason)
    }

    #[inline]
    fn sync_after_step(&mut self, info: &mut StepInfo) { self.as_erased().sync_after_step(info); }

    #[inline]
    fn prepare_render(&mut self, _drawable: (), info: &mut StepInfo) -> RenderPrep<PreparedHeadlessFrame> {
        match self.as_erased().prepare_render(info) {
            RenderPrepAction::Ready(prepared) => RenderPrep::Ready(prepared),
            RenderPrepAction::Settle { shot, want_pixels, first_pixels } => {
                self.prepare_settled_compositor_frame(shot, want_pixels, first_pixels, info)
            }
        }
    }

    #[inline]
    fn render(&mut self, prepared: &mut PreparedHeadlessFrame, info: &StepInfo) -> bool {
        self.as_erased().render(prepared, info)
    }

    #[inline]
    fn submit_and_present(&mut self, prepared: PreparedHeadlessFrame, info: &StepInfo) -> Instant {
        self.as_erased().submit_and_present(prepared, info)
    }

    #[inline]
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (None, self.app.rt_mut())
    }

    #[inline]
    fn settle(&mut self, _submitted: Instant, info: &StepInfo) { self.as_erased().settle(info); }
}
