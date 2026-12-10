//! [`crate::frame::host_step::FrameHost`] adapter for the offscreen headless driver, plus the
//! shared `Tx::resize_window` frame-animation helpers used by both single-window headless runs
//! and the multi-window virtual desktop.

use std::cell::{Cell, RefCell};
use std::io::Write;

use serde_json::{Value, json};

use crate::app::SharedCore;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo,
    draw_ui, prepare_gpu_resources,
};
use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{
    Args, Chrome, FrameTiming, Shot, Trace, crop, loop_check, tree_json_core,
};

use super::app::{HeadlessApp, HeadlessRenderArgs};
use super::report_traffic_light_overlaps;

/// Bound on extra zero-dt layout-callback passes `--settle` runs at the capture frame.
pub(in crate::tooling) const SETTLE_PASSES: usize = 3;

/// Maximum sleep interval between readiness polls when a background worker does not call `wake()`.
const SETTLE_POLL_STEP: std::time::Duration = std::time::Duration::from_millis(2);

/// Outcome of an `App::settle_ready` wait during headless `--settle`.
#[derive(Clone, Copy, Debug)]
pub(super) struct SettleReadyOutcome {
    pub(super) ready: bool,
    pub(super) timed_out: bool,
    pub(super) wait_ms: f64,
}

impl SettleReadyOutcome {
    pub(super) fn to_json(self) -> Value {
        json!({
            "ready": self.ready,
            "timedOut": self.timed_out,
            "waitMs": round_ms(self.wait_ms),
        })
    }
}

/// Aggregate `App::settle_ready` statistics across settled capture frames in a headless run.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct SettleSummary {
    pub(super) frames: usize,
    pub(super) timeouts: usize,
    pub(super) total_wait_ms: f64,
    pub(super) max_wait_ms: f64,
}

impl SettleSummary {
    pub(super) fn record(&mut self, outcome: SettleReadyOutcome) {
        self.frames += 1;
        if outcome.timed_out {
            self.timeouts += 1;
        }
        self.total_wait_ms += outcome.wait_ms;
        self.max_wait_ms = self.max_wait_ms.max(outcome.wait_ms);
    }

    pub(super) fn timeout_summary_line(&self) -> Option<String> {
        (self.timeouts > 0).then(|| format!(
            "rune: --settle timed out on {} of {} frame(s) (total wait {:.1} ms, max {:.1} ms)",
            self.timeouts, self.frames, self.total_wait_ms, self.max_wait_ms,
        ))
    }

    pub(super) fn to_json(&self) -> Option<Value> {
        (self.frames > 0).then(|| json!({
            "frames": self.frames,
            "timeouts": self.timeouts,
            "totalWaitMs": round_ms(self.total_wait_ms),
            "maxWaitMs": round_ms(self.max_wait_ms),
        }))
    }
}

#[inline]
fn round_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

pub(super) fn shot_for(
    k: usize,
    start_frame: usize,
    frames: usize,
    snap_frame: usize,
    args: &Args,
    has_video: bool,
    has_sink: bool,
) -> Shot {
    let in_range = k >= start_frame && k < start_frame.saturating_add(frames);
    Shot {
        k,
        dump: in_range
            && (args.out.is_some() || args.strip.is_some())
            && (k - start_frame).is_multiple_of(args.every),
        video: in_range && has_video,
        sink: in_range && has_sink,
        snap: k == snap_frame && args.snap.is_some(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn should_settle_frame(
    k: usize,
    start_frame: usize,
    frames: usize,
    snap_frame: usize,
    tree_frames: &[(usize, usize)],
    args: &Args,
    has_video: bool,
    has_sink: bool,
) -> bool {
    let shot = shot_for(k, start_frame, frames, snap_frame, args, has_video, has_sink);
    let tree_at_snap = k == snap_frame && args.tree.is_some();
    let tree_extra = tree_frames.iter().any(|&(f, _)| f == k);
    let in_range = k >= start_frame && k < start_frame.saturating_add(frames);
    let bare_frames = in_range
        && args.frames.is_some()
        && !has_video
        && !has_sink
        && args.out.is_none()
        && args.strip.is_none();
    shot.snap || shot.video || shot.dump || shot.sink || tree_at_snap || tree_extra || bare_frames
}

/// A frame readback's destination and, when `--chrome` is active, the resolved macOS chrome on
/// that frame so asynchronous readbacks paint the traffic lights that frame drew with.
#[derive(Clone, Copy)]
pub(super) struct FrameShot {
    pub(super) shot: Shot,
    pub(super) chrome: Option<Chrome>,
    pub(super) size: (f32, f32),
    pub(super) wp: u32,
    pub(super) hp: u32,
    pub(super) time_s: f64,
}

pub(super) struct PreparedHeadlessFrame {
    encoder: wgpu::CommandEncoder,
    shot: FrameShot,
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
    gpu_frame: Option<super::gpu_sink::AcquiredGpuFrame>,
    copy_for_implicit_snap: bool,
}

/// Persistent offscreen rendering resources and frame-to-frame state owned by `run_headless`.
pub(super) struct HeadlessLoop<'a> {
    pub(super) launched: Instant,
    pub(super) state_ms: f64,
    pub(super) runtime_ms: f64,
    pub(super) init_ms: f64,
    pub(super) args: &'a Args,
    pub(super) dark: bool,
    pub(super) scale: f32,
    pub(super) size: (f32, f32),
    pub(super) wp: u32,
    pub(super) hp: u32,
    pub(super) limits: ((f32, f32), Option<(f32, f32)>),
    pub(super) has_comp: bool,
    pub(super) has_video: bool,
    pub(super) has_sink: bool,
    pub(super) start_frame: usize,
    pub(super) frames: usize,
    pub(super) snap_frame: usize,
    pub(super) tree_frames: Vec<(usize, usize)>,
    pub(super) dt: f64,
    pub(super) virtual_clock_s: f64,
    pub(super) shutter_accum: super::shutter::ShutterAccumulator,
    pub(super) desktop: &'a crate::desktop::displays::VirtualDesktop,
    pub(super) gpu: &'a Gpu,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) renderer: Renderer,
    pub(super) target: Offscreen,
    pub(super) readback: Option<crate::tooling::record::Readback<FrameShot>>,
    pub(super) gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
    pub(super) gpu_only_frames: usize,
    pub(super) in_flight: crate::tooling::record::InFlight,
    pub(super) alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    pub(super) overlay: Option<(crate::input::keycaps::Overlay, Renderer)>,
    pub(super) reports: crate::frame::encoded::FrameReports,
    pub(super) trace: Option<Trace>,
    pub(super) gate: Option<crate::motion_gate::Sampler>,
    pub(super) frame_anim: Option<crate::window::frame::FrameAnim>,
    pub(super) idle: bool,
    pub(super) early_place: Option<crate::windows::PlaceRequest>,
    pub(super) placed: Option<Value>,
    pub(super) wake: super::HeadlessWake,
    pub(super) settle_outcome: Option<SettleReadyOutcome>,
    pub(super) settle_summary: SettleSummary,
    pub(super) crop_locked: bool,
    pub(super) clip_crop: &'a Cell<Option<[u32; 4]>>,
    pub(super) snap_crop: &'a Cell<Option<[u32; 4]>>,
    pub(super) cpu_boot: &'a RefCell<Option<crate::render::cpu_boot::tool::Tool>>,
    pub(super) loop_check: loop_check::Tally,
    pub(super) cpu_ms: Vec<f64>,
    pub(super) anim_ms: Vec<f64>,
    pub(super) rest_ms: Vec<f64>,
    pub(super) error: Option<String>,
    #[cfg(feature = "frame-profile")]
    pub(super) profile: crate::frame::profile::Log,
}

impl HeadlessLoop<'_> {
    pub(super) fn record_error(&mut self, err: String) {
        self.error.get_or_insert(err);
    }
    #[inline]
    pub(super) fn frame_shot(&self, k: usize) -> Shot {
        shot_for(k, self.start_frame, self.frames, self.snap_frame, self.args, self.has_video, self.has_sink)
    }
    #[inline]
    pub(super) fn is_settle_frame(&self, k: usize) -> bool {
        should_settle_frame(k, self.start_frame, self.frames, self.snap_frame, &self.tree_frames, self.args, self.has_video, self.has_sink || self.gpu_sink.is_some())
    }
}

/// Per-frame borrow view driving one headless iteration through [`crate::frame::host_step::run`].
pub(super) struct HeadlessFrame<'a, 'b, F> {
    pub(super) state: &'a mut HeadlessLoop<'b>,
    pub(super) app: &'a mut dyn HeadlessApp,
    pub(super) shared_core: &'a SharedCore,
    pub(super) shortcuts: &'a crate::shortcuts::Guard,
    pub(super) menus: &'a mut crate::native_menu::MenuGuard,
    pub(super) deliver: &'a mut F,
    pub(super) k: usize,
    pub(super) first_frame: bool,
    pub(super) real_t: f64,
    pub(super) frame_start: Instant,
    pub(super) script_had_events: bool,
    pub(super) requested_place: Option<crate::windows::PlaceRequest>,
    pub(super) want_pixels: bool,
    pub(super) first_pixels: bool,
    pub(super) encoded_stamp: Option<Instant>,
    pub(super) frame_scope: crate::frame::stage::FrameStageScope,
    #[cfg(feature = "frame-profile")]
    pub(super) fp_alloc0: u64,
    #[cfg(feature = "frame-profile")]
    pub(super) fp_commits0: u64,
    #[cfg(feature = "frame-profile")]
    pub(super) fp_cpu0: Option<crate::frame::profile::ThreadCpuMark>,
    #[cfg(feature = "frame-profile")]
    pub(super) fp_events: usize,
}

impl<F> HeadlessFrame<'_, '_, F> {
    fn wait_settle_ready(&mut self, timeout: std::time::Duration, animating: &mut bool) -> SettleReadyOutcome {
        let start = crate::time::now();
        if self.app.is_settle_ready() {
            return SettleReadyOutcome { ready: true, timed_out: false, wait_ms: 0.0 };
        }
        let deadline = start.checked_add(timeout);
        loop {
            let remaining = deadline.map(|d| d.saturating_duration_since(crate::time::now()));
            match remaining {
                Some(r) if r.is_zero() => {}
                Some(r) => { self.state.wake.wait_timeout(r.min(SETTLE_POLL_STEP)); }
                None => { self.state.wake.wait_timeout(SETTLE_POLL_STEP); }
            }
            self.shortcuts.drain();
            self.menus.drain();
            self.app.drain_updates(self.menus);
            let ready_before = self.app.is_settle_ready();
            *animating = self.app.frame(0.0);
            if let (_, Some(settled)) = self.app.settle_layout_passes(SETTLE_PASSES) {
                *animating = settled;
            }
            if ready_before {
                return SettleReadyOutcome {
                    ready: true,
                    timed_out: false,
                    wait_ms: start.elapsed().as_secs_f64() * 1000.0,
                };
            }
            if self.app.is_settle_ready() {
                // Ready flipped during or right before the drain/frame above: run one
                // final zero-dt pass so any state published alongside readiness is built.
                self.shortcuts.drain();
                self.menus.drain();
                self.app.drain_updates(self.menus);
                *animating = self.app.frame(0.0);
                if let (_, Some(settled)) = self.app.settle_layout_passes(SETTLE_PASSES) {
                    *animating = settled;
                }
                return SettleReadyOutcome {
                    ready: true,
                    timed_out: false,
                    wait_ms: start.elapsed().as_secs_f64() * 1000.0,
                };
            }
            if deadline.is_some_and(|d| crate::time::now() >= d) {
                let wait_ms = start.elapsed().as_secs_f64() * 1000.0;
                eprintln!(
                    "rune: --settle timed out on frame {} (t={:.3}s) after {wait_ms:.1} ms waiting for settle_ready (capture may be incomplete)",
                    self.k, self.real_t
                );
                return SettleReadyOutcome { ready: false, timed_out: true, wait_ms };
            }
        }
    }
}

impl<F: FnMut(FrameShot, Vec<u8>) -> Result<(), String>> FrameHost for HeadlessFrame<'_, '_, F> {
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
        if let Some(tool) = s.cpu_boot.borrow_mut().as_mut() {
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
            let clear = rt.clear_color();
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
            let device = &s.gpu.device;
            let (wp, hp, fmt, premul) = (s.wp, s.hp, s.target_format, s.alpha.is_none());
            let room = s.readback.get_or_insert_with(|| {
                crate::tooling::record::Readback::with_format(device, wp, hp, fmt, premul, crate::tooling::record::DEPTH)
            }).try_make_room(device);
            match room {
                Ok(done) => {
                    for (shot, px) in done {
                        if let Err(err) = (self.deliver)(shot, px) { s.record_error(err); }
                    }
                    if s.error.is_none() {
                        let copy_src = if hdr_encode { s.target.texture() } else { prepared.gpu_frame.as_ref().map_or(s.target.texture(), |g| &g.texture) };
                        if let Some(rb) = s.readback.as_mut() {
                            rb.copy_texture(&mut prepared.encoder, copy_src, prepared.shot);
                        }
                    }
                }
                Err(err) => s.record_error(err),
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
        s.idle &= !info.animating;
        s.cpu_ms.push(ms);
        if self.k > 0 {
            if info.animating { s.anim_ms.push(ms) } else { s.rest_ms.push(ms) }
        }
        if s.has_comp {
            // Pace like a display link so a compositor's async readbacks (GPU timers) land between frames.
            rune_gpu::health::poll(&s.gpu.device, wgpu::PollType::wait_indefinitely()).ok();
            s.in_flight.clear();
        }
        // Cropped traces begin with the captured range so their header has the locked crop.
        if let Some(tr) = s.trace.as_mut() && (!s.args.capture_crop_requested() || s.crop_locked) {
            tr.frame_timed_core(self.app.rt_mut(), self.real_t * 1000.0, ms, FrameTiming::default());
        }
        if let Some(g) = s.gate.as_mut() { self.app.gate_frame(g, info.animating); }
        if s.error.is_some() {
            return;
        }
        if self.first_pixels && let Some(rb) = s.readback.as_mut() {
            let wait = crate::time::now();
            match rb.try_finish(&s.gpu.device) {
                Ok(done) => {
                    s.in_flight.clear();
                    let marker = json!({
                        "headless_ms": s.launched.elapsed().as_secs_f64() * 1000.0,
                        "state_ms": s.state_ms, "runtime_ms": s.runtime_ms, "gpu_init_ms": s.init_ms,
                        "frame_cpu_ms": ms, "readback_ms": wait.elapsed().as_secs_f64() * 1000.0,
                        "pixel_bytes": done.last().map_or(0, |(_, px)| px.len()),
                    });
                    println!("rune-first-pixels {marker}");
                    std::io::stdout().flush().unwrap();
                    for (shot, px) in done {
                        if let Err(err) = (self.deliver)(shot, px) { s.error.get_or_insert(err); }
                    }
                }
                Err(err) => { s.error.get_or_insert(err); }
            }
        } else if self.want_pixels && let Some(rb) = s.readback.as_mut() {
            match rb.try_ready(&s.gpu.device) {
                Ok(done) => {
                    for (shot, px) in done {
                        if let Err(err) = (self.deliver)(shot, px) { s.error.get_or_insert(err); }
                    }
                }
                Err(err) => { s.error.get_or_insert(err); }
            }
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

/// Takes the size handlers asked for a headless window, inside the limits the app set; its
/// viewport moves there on the virtual clock from `start`. Centring has nothing to centre on.
pub(super) fn take_window_frame(
    rt: &mut RuntimeCore,
    anim: &mut Option<crate::window::frame::FrameAnim>,
    start: f64,
    limits: &mut ((f32, f32), Option<(f32, f32)>),
) {
    use crate::window::frame::{FrameAnim, clamp_size};
    if let Some(next) = rt.host.window_size_limits.take() {
        *limits = next.as_tuple();
    }
    rt.host.window_opacity = None;
    rt.host.fit.take_held();
    let Some(request) = rt.host.window_frame.take() else { return };
    if !request.has_frame_change() { return; }
    let (ox, oy) = rt.host.window_origin();
    let (vw, vh) = rt.window_viewport();
    let from = [ox, oy, vw, vh];
    if request.origin.is_none() && request.size.is_none() {
        if request.notifies() {
            rt.push_frame_landed(crate::FrameLanded { frame: from, superseded: false });
        }
        return;
    }
    let explicit_origin = request.origin.is_some() && !request.center;
    let (tx, ty) = request.origin.filter(|_| !request.center).unwrap_or((ox, oy));
    let (tw, th) = request.size.map_or((vw, vh), |s| clamp_size(s, limits.0, limits.1));
    if let Some(prev) = anim.as_ref().filter(|p| p.notify) {
        let cur = prev.sample(start).0;
        rt.push_frame_landed(crate::FrameLanded { frame: cur, superseded: true });
    }
    *anim = Some(
        FrameAnim::retarget(anim.as_ref(), request.spring, start, from, [tx, ty, tw, th])
            .with_meta(request.notifies(), explicit_origin),
    );
}

#[cfg(feature = "frame-profile")]
fn frame_cpu_ms(
    start: Option<crate::frame::profile::ThreadCpuMark>,
    since: impl FnOnce(crate::frame::profile::ThreadCpuMark) -> Option<f64>,
) -> Option<f64> {
    start.and_then(since).map(|ns| ns / 1e6)
}

/// Moves a headless window's viewport one frame along, before the frame lays out.
pub(super) fn step_window_frame(
    rt: &mut RuntimeCore,
    anim: &mut Option<crate::window::frame::FrameAnim>,
    now: f64,
    scale: f32,
) {
    let Some(moving) = *anim else { return };
    let rect = if moving.explicit_origin {
        crate::window::frame::snap_edges(moving.sample(now).0, scale)
    } else {
        crate::window::frame::snap(moving.sample(now).0, scale)
    };
    rt.step_viewport((rect[2], rect[3]), scale);
    if moving.explicit_origin {
        rt.set_window_origin((rect[0], rect[1]));
    }
    if moving.done(now) {
        *anim = None;
        if moving.notify {
            rt.push_frame_landed(crate::FrameLanded { frame: rect, superseded: false });
        }
    }
}

#[cfg(all(test, feature = "frame-profile"))]
#[path = "frame_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "settle_tests.rs"]
mod settle_tests;
