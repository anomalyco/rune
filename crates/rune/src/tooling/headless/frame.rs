//! [`crate::frame::host_step::FrameHost`] adapter for the offscreen headless driver, plus the
//! shared `Tx::resize_window` frame-animation helpers used by both single-window headless runs
//! and the multi-window virtual desktop.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::app::SharedCore;

use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{Args, Chrome, Shot, Trace, loop_check};

use super::app::HeadlessApp;

#[path = "frame/host.rs"]
mod host;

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

/// Offscreen GPU device, renderer, target, readback, and overlay resources.
///
/// Created upfront when pixel output, a sink, a compositor, or an explicit `App::gpu` is
/// requested, or lazily on demand if a dynamically opened window or `Tx::capture_frame*`
/// needs GPU rendering mid-run. Left `None` for `--tree`-only structure runs.
pub(super) struct HeadlessGpu {
    pub(super) gpu: Arc<Gpu>,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) renderer: Renderer,
    pub(super) target: Offscreen,
    pub(super) readback: Option<crate::tooling::record::Readback<FrameShot>>,
    pub(super) gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
    pub(super) in_flight: crate::tooling::record::InFlight,
    pub(super) alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    pub(super) overlay: Option<(crate::input::keycaps::Overlay, Renderer)>,
}

impl HeadlessGpu {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_new(
        initial_gpu: Option<Arc<Gpu>>,
        features: wgpu::Features,
        gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
        rt_srgb_blend: bool,
        size: (f32, f32),
        scale: f32,
        transparent: bool,
        args: &Args,
    ) -> Result<(Self, bool, (u32, u32)), String> {
        #[cfg(test)]
        super::run_pool::note_headless_gpu_init();

        let plan = super::gpu_sink::resolve_driver_plan(gpu_sink.as_ref(), rt_srgb_blend);
        let (target_format, srgb_blend) = (plan.render_format, plan.srgb_blend);
        let (gpu, mut renderer) = match initial_gpu {
            Some(gpu) => {
                if gpu.is_lost() {
                    return Err("the provided GPU device was lost before headless rendering started".into());
                }
                let renderer = Renderer::try_new_classified(&gpu.device, target_format)
                    .map_err(|e| e.message)?;
                (gpu, renderer)
            }
            None => {
                let (gpu, renderer) = Gpu::for_headless_setup(features, |gpu| {
                    Renderer::try_new_classified(&gpu.device, target_format)
                        .map_err(crate::render::SurfaceSetupError::from_shader)
                })
                .map_err(|e| e.message)?;
                (Arc::new(gpu), renderer)
            }
        };
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(srgb_blend);
        let max_dim = gpu.device.limits().max_texture_dimension_2d;
        let (wp, hp) = super::capture::clamped_dims_px(size, scale, max_dim);
        let target = super::gpu_sink::make_initial_target(&gpu.device, wp, hp, plan, args);
        let alpha = transparent.then(|| {
            crate::render::surface_alpha::AlphaSurface::new(&gpu.device, target_format, (wp, hp))
        });
        let overlay = if args.keys.is_some() || args.pointer {
            let mut ov = crate::input::keycaps::Overlay::try_new(size, scale, args.keys, args.keys_theme, args.pointer)?;
            ov.set_srgb_blend(srgb_blend);
            let mut ui = Renderer::try_new(&gpu.device, target_format)?;
            ui.set_srgb_blend(srgb_blend);
            Some((ov, ui))
        } else {
            None
        };
        Ok((
            Self {
                gpu,
                target_format,
                renderer,
                target,
                readback: None,
                gpu_sink,
                in_flight: crate::tooling::record::InFlight::new(crate::tooling::record::DEPTH),
                alpha,
                overlay,
            },
            srgb_blend,
            (wp, hp),
        ))
    }
}

pub(super) struct PreparedGpuFrame {
    encoder: wgpu::CommandEncoder,
    shot: FrameShot,
    capture: Option<crate::frame::capture::GpuCaptureBatch>,
    gpu_frame: Option<super::gpu_sink::AcquiredGpuFrame>,
    copy_for_implicit_snap: bool,
}

pub(super) enum PreparedHeadlessFrame {
    NoGpu,
    Gpu(PreparedGpuFrame),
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
    pub(super) transparent: bool,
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
    pub(super) gpu: Option<HeadlessGpu>,
    pub(super) gpu_only_frames: usize,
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
        should_settle_frame(k, self.start_frame, self.frames, self.snap_frame, &self.tree_frames, self.args, self.has_video, self.has_sink || self.has_gpu_sink())
    }
    pub(super) fn ensure_gpu(
        &mut self,
        app: &mut dyn HeadlessApp,
        initial_gpu: Option<Arc<Gpu>>,
        gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
    ) -> Result<(), String> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let t0 = crate::time::now();
        let (g, srgb_blend, (wp, hp)) = HeadlessGpu::try_new(
            initial_gpu,
            app.compositor_features(),
            gpu_sink,
            app.rt().srgb_blend(),
            self.size,
            self.scale,
            self.transparent,
            self.args,
        )?;
        self.wp = wp;
        self.hp = hp;
        let rt = app.rt_mut();
        rt.set_srgb_blend(srgb_blend);
        g.renderer.attach_text(&mut rt.text.atlas);
        self.init_ms += t0.elapsed().as_secs_f64() * 1000.0;
        self.gpu = Some(g);
        Ok(())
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
