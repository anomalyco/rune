//! Offscreen frame acquisition, rendering, presentation and capture.

use serde_json::json;

use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
    draw_ui, prepare_gpu_resources,
};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{FrameTiming, crop, tree_json_core};

use super::super::app::HeadlessRenderArgs;
use super::super::report_traffic_light_overlaps;
#[cfg(feature = "frame-profile")]
use super::frame_cpu_ms;
use super::{FrameShot, HeadlessFrame, PreparedHeadlessFrame, SETTLE_PASSES, step_window_frame, take_window_frame};

impl<F: FnMut(FrameShot, crate::tooling::record::DecodedFrame) -> Result<(), String>> FrameHost for HeadlessFrame<'_, '_, F> {
    type Drawable = ();
    type Prepared = PreparedHeadlessFrame;

    #[inline]
    fn gate(&mut self) -> Gate { Gate::Draw }

    #[inline]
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
        if let Some(g) = s.gate.as_mut() { self.app.gate_before(g); }
    }

    #[inline]
    fn needs_reblend(&self) -> bool {
        self.state.renderer.srgb_blend() != self.app.rt().srgb_blend()
    }

    #[inline]
    fn reblend(&mut self) -> bool {
        self.state.reblend_offscreen(self.app.rt_mut());
        true
    }

    #[inline]
    fn acquire(&mut self) -> Acquire<()> { Acquire::Ready(()) }

    #[inline]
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
            if let Some(timeout) = self.app.settle_ready_timeout() {
                let outcome = self.wait_settle_ready(timeout, &mut animating);
                self.state.settle_outcome = Some(outcome);
                self.state.settle_summary.record(outcome);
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

    #[inline]
    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
        if self.state.renderer.srgb_blend() != self.app.rt().srgb_blend() {
            PostStepCheck::Reacquire(ReacquireReason::Reblend)
        } else {
            PostStepCheck::Keep
        }
    }

    #[inline]
    fn prepare_reacquire(&mut self, reason: ReacquireReason, _info: &mut StepInfo) -> bool {
        match reason {
            ReacquireReason::Reblend => {
                // `Tx::set_srgb_blend`: the same bytes (sRGB-encoded) reach the readback either way.
                self.state.reblend_offscreen(self.app.rt_mut());
                true
            }
            #[cfg(any(test, target_os = "macos", all(target_os = "windows", feature = "windows-system-material")))]
            ReacquireReason::NativeMaterials => true,
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(any(all(test, not(target_arch = "wasm32")), target_vendor = "apple"))]
            ReacquireReason::SurfaceUsage => true,
        }
    }

    #[inline]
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

    #[inline]
    fn prepare_render(&mut self, _drawable: (), _info: &mut StepInfo) -> RenderPrep<PreparedHeadlessFrame> {
        let _upload = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Upload);
        let s = &mut *self.state;
        prepare_gpu_resources(&mut s.renderer, s.gpu, self.app.rt_mut(), (s.wp, s.hp), false);
        let encoder = s.gpu.device.create_command_encoder(&Default::default());
        let shot = s.frame_shot(self.k);
        let first_pixels = s.args.first_pixels && self.k == 0;
        let want_pixels = shot.dump || shot.video || shot.sink || shot.snap || first_pixels;
        let (gpu_frame, copy_for_implicit_snap) = s.acquire_gpu_frame(self.k, self.real_t, want_pixels);
        let chrome = (want_pixels && s.args.chrome_overlay).then(|| self.app.rt().headless_chrome_current());
        self.want_pixels = want_pixels;
        self.first_pixels = first_pixels;
        RenderPrep::Ready(PreparedHeadlessFrame {
            encoder,
            shot: FrameShot { shot, chrome, size: s.size, wp: s.wp, hp: s.hp, time_s: self.real_t },
            capture: None,
            gpu_frame,
            copy_for_implicit_snap,
        })
    }

    #[inline]
    fn render(&mut self, prepared: &mut PreparedHeadlessFrame, info: &StepInfo) -> bool {
        let _encode = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Encode);
        let s = &mut *self.state;
        if s.error.is_some() {
            return false;
        }
        let hdr_encode = s.has_hdr_gpu_encode();
        let (out_texture, out_view) = match prepared.gpu_frame.as_ref() {
            Some(g) if !hdr_encode => (&g.texture, &g.view),
            _ => (s.target.texture(), &s.target.view),
        };
        let view = s.alpha.as_ref().map_or(out_view, |a| &a.view);
        let comp_animating = if s.has_comp {
            self.app.render_compositor(HeadlessRenderArgs {
                device: &s.gpu.device,
                queue: &s.gpu.queue,
                encoder: &mut prepared.encoder,
                target: view,
                format: s.target_format,
                size: (s.wp, s.hp),
                dt: info.dt,
                update_ms: info.update_ms,
                ui: &mut s.renderer,
            })
        } else {
            let opacity = self.app.overlay_opacity();
            let rt = self.app.rt_mut();
            let clear = rt.clear_color_for([s.wp as f32, s.hp as f32]);
            #[cfg(not(target_arch = "wasm32"))]
            if opacity < 1.0 - 1e-4 {
                crate::overlay::headless::draw_ui_faded(&mut s.renderer, s.gpu, &mut prepared.encoder, view, rt, (s.wp, s.hp), clear, opacity);
            } else {
                draw_ui(&mut s.renderer, s.gpu, &mut prepared.encoder, view, rt, (s.wp, s.hp), clear);
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = opacity;
                draw_ui(&mut s.renderer, s.gpu, &mut prepared.encoder, view, rt, (s.wp, s.hp), clear);
            }
            false
        };
        if let Some((ov, ui)) = s.overlay.as_mut() {
            let _mask = crate::frame::stage::mask_outer_scope();
            let rt = self.app.rt();
            let ort = ov.frame(self.real_t, info.dt, rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), s.dark));
            if !ort.instances.is_empty() {
                ui.set_fade_stops(ort.fade_stops());
                ui.set_element_shaders(ort.element_shaders());
                ui.set_layer_masks(ort.layer_masks());
                ui.set_layer_motion_blurs(ort.layer_motion_blurs());
                ui.set_layer_drop_shadows(ort.layer_drop_shadows());
                ui.set_backdrop_filters(ort.backdrop_filters());
                ui.prepare_ui(&s.gpu.device, &s.gpu.queue, &mut ort.text.atlas, &ort.instances, (s.wp, s.hp));
                ui.draw_over(&mut prepared.encoder, view);
            }
        }
        let captures = self.app.rt_mut().take_frame_captures();
        if !captures.is_empty() {
            let src_texture = s.alpha.as_ref().map_or(out_texture, |a| a.texture());
            let can_copy = src_texture.usage().contains(wgpu::TextureUsages::COPY_SRC);
            prepared.capture = crate::frame::capture::encode_gpu_captures(
                &s.gpu.device,
                &mut prepared.encoder,
                src_texture,
                can_copy,
                s.target_format,
                self.app.rt().srgb_blend(),
                (s.wp, s.hp),
                s.scale,
                captures,
                &mut |id, res| self.app.rt_mut().answer_frame_capture(id, res),
            );
        }
        if let Some(alpha) = &s.alpha {
            alpha.draw(&mut prepared.encoder, out_view);
        }
        if prepared.copy_for_implicit_snap && prepared.gpu_frame.is_some() {
            prepared.encoder.copy_texture_to_texture(
                out_texture.as_image_copy(),
                s.target.texture().as_image_copy(),
                wgpu::Extent3d { width: s.wp, height: s.hp, depth_or_array_layers: 1 },
            );
        }
        if !s.crop_locked && self.k >= s.start_frame {
            match crop::clip_rect_for(self.app.rt(), s.args, s.scale, (s.wp, s.hp), s.has_sink) {
                Ok(rect) => {
                    s.clip_crop.set(rect);
                    if let Some(trace) = &mut s.trace { trace.crop(rect, s.scale); }
                }
                Err(err) => s.record_error(err),
            }
            s.crop_locked = true;
        }
        if prepared.shot.shot.snap {
            match crop::snap_rect(self.app.rt(), s.args, s.scale, (s.wp, s.hp)) {
                Ok(rect) => s.snap_crop.set(rect),
                Err(err) => s.record_error(err),
            }
        }
        if self.want_pixels {
            s.make_readback_room(self.deliver);
            if s.error.is_none() {
                let copy_src = if hdr_encode { s.target.texture() } else { prepared.gpu_frame.as_ref().map_or(s.target.texture(), |g| &g.texture) };
                if let Some(rb) = s.readback.as_mut() {
                    rb.copy_texture(&mut prepared.encoder, copy_src, prepared.shot);
                }
            }
        }
        s.run_gpu_before_submit(&mut prepared.encoder, prepared.gpu_frame.as_ref());
        comp_animating
    }

    #[inline]
    fn submit_and_present(&mut self, prepared: PreparedHeadlessFrame, _info: &StepInfo) -> Instant {
        let s = &mut *self.state;
        if s.error.is_some() {
            return crate::time::now();
        }
        let submission = {
            let _submit = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Submit);
            s.renderer.submit(&s.gpu.queue, prepared.encoder)
        };
        s.in_flight.push(submission);
        self.encoded_stamp = s.reports.stamp();
        s.finish_gpu_submit(prepared.gpu_frame, prepared.shot.shot);
        if self.want_pixels && let Some(rb) = s.readback.as_mut() {
            rb.submitted();
        }
        if let Some(batch) = prepared.capture {
            for (id, res) in batch.finish_blocking(&s.gpu.device) {
                self.app.rt_mut().answer_frame_capture(id, res);
            }
        }
        let rt = self.app.rt_mut();
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        crate::time::now()
    }

    #[inline]
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (None, self.app.rt_mut())
    }

    #[inline]
    fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
        let s = &mut *self.state;
        self.frame_scope.end();
        s.reports.set_cache_counts(self.app.rt().cache_counts());
        s.reports.drawn(self.encoded_stamp, None, self.frame_start, info.update_ms);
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
                why: rt.take_commit_why(),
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
        if s.has_comp {
            // Pace like a display link so a compositor's async readbacks (GPU timers) land between frames.
            rune_gpu::health::poll(&s.gpu.device, wgpu::PollType::wait_indefinitely()).ok();
            s.in_flight.clear();
        }
        // Cropped traces begin with the captured range so their header has the locked crop.
        if let Some(tr) = s.trace.as_mut() && (!s.args.capture_crop_requested() || s.crop_locked) {
            self.app.rt_mut().paint.add_video_decode_ms(decode_ms);
            tr.frame_timed_core(self.app.rt_mut(), self.real_t * 1000.0, ms, FrameTiming::default());
        }
        if let Some(g) = s.gate.as_mut() { self.app.gate_frame(g, info.animating); }
        if s.error.is_some() {
            return;
        }
        if self.first_pixels {
            s.finish_first_pixels_readback(ms, self.deliver);
        } else if self.want_pixels {
            s.poll_ready_readbacks(self.deliver);
        }
        s.in_flight.pace(&s.gpu.device);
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
                let text = serde_json::to_string_pretty(&tree).unwrap();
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
