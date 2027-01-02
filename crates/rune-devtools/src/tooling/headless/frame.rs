//! [`crate::frame::host_step::FrameHost`] adapter for the offscreen headless driver, plus the
//! shared `Tx::resize_window` frame-animation helpers used by both single-window headless runs
//! and the multi-window virtual desktop.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use rune_json::Value;

use crate::app::SharedCore;

use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::{Args, Chrome, Shot, Trace, loop_check};

use super::app::HeadlessApp;

#[path = "frame/cpu.rs"]
#[doc(hidden)] pub mod cpu;
#[path = "frame/host.rs"]
#[doc(hidden)] pub mod host;
#[path = "frame/settle.rs"]
#[doc(hidden)] pub mod settle;

#[doc(hidden)] pub use cpu::{
    HeadlessCpu, HeadlessGpuInitError, allow_headless_software_gl,
    classify_headless_gpu_setup_error, headless_cpu_eligible, report_headless_cpu_fallback,
};
#[doc(hidden)] pub use settle::{SettleReadyOutcome, SettleSummary};

/// Bound on extra zero-dt layout-callback passes `--settle` runs at the capture frame.
#[doc(hidden)] pub use super::SETTLE_PASSES;

#[doc(hidden)] pub fn shot_for(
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
#[doc(hidden)] pub fn should_settle_frame(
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

/// Whether frame `k` produces no pixels and can skip GPU/CPU rasterization (stepping only the
/// runtime, layout, popups, placement, and traces), matching `HeadlessStepper::seek_to_frame`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn should_skip_raster_frame(
    want_pixels: bool,
    in_gpu_sink_range: bool,
    has_comp: bool,
    has_pending_captures: bool,
    has_sink: bool,
    has_gpu_sink: bool,
    args: &Args,
) -> bool {
    let bare_frames_benchmark = args.snap.is_none()
        && args.tree.is_none()
        && args.video.is_none()
        && args.out.is_none()
        && args.strip.is_none()
        && !has_sink
        && !has_gpu_sink;
    !want_pixels
        && !in_gpu_sink_range
        && !has_comp
        && !has_pending_captures
        && args.cpu_boot.is_none()
        && !bare_frames_benchmark
}

/// Whether headless GPU setup may claim the startup prewarm slot instead of building a second
/// device behind `GPU_INIT`.
///
/// Production builds adopt an in-flight or parked prewarm automatically; `test` / `test-hooks`
/// builds opt in only under `--first-pixels` so unit tests stay isolated on
/// `SHARED_TEST_HEADLESS_GPU` and do not steal another test's prewarm slot.
#[doc(hidden)] pub const fn should_adopt_prewarm(first_pixels: bool, is_test_build: bool) -> bool {
    first_pixels || !is_test_build
}

/// Whether a GPU claimed from the startup prewarm slot satisfies a headless run's liveness,
/// feature, backend, policy-epoch, instance-currency, and software-GL requirements.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub const fn prewarmed_gpu_compatible(
    is_lost: bool,
    has_features: bool,
    backend_serves: bool,
    policy_epoch_matches: bool,
    instance_current: bool,
    allow_software_gl: bool,
    is_software_gl: bool,
) -> bool {
    !is_lost
        && has_features
        && backend_serves
        && policy_epoch_matches
        && instance_current
        && (allow_software_gl || !is_software_gl)
}

/// A frame readback's destination and, when `--chrome` is active, the resolved macOS chrome on
/// that frame so asynchronous readbacks paint the traffic lights that frame drew with.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct FrameShot {
    #[doc(hidden)] pub shot: Shot,
    #[doc(hidden)] pub chrome: Option<Chrome>,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub wp: u32,
    #[doc(hidden)] pub hp: u32,
    #[doc(hidden)] pub time_s: f64,
}

/// Offscreen GPU device, renderer, target, readback, and overlay resources.
///
/// Created upfront when pixel output, a sink, a compositor, or an explicit `App::gpu` is
/// requested, or lazily on demand if a dynamically opened window or `Tx::capture_frame*`
/// needs GPU rendering mid-run. Left `None` for `--tree`-only structure runs.
#[doc(hidden)] pub struct HeadlessGpu {
    #[doc(hidden)] pub gpu: Arc<Gpu>,
    #[doc(hidden)] pub target_format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub renderer: Renderer,
    #[doc(hidden)] pub target: Offscreen,
    #[doc(hidden)] pub readback: Option<crate::tooling::record::Readback<FrameShot>>,
    #[doc(hidden)] pub gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
    #[doc(hidden)] pub in_flight: crate::tooling::record::InFlight,
    #[doc(hidden)] pub alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    #[doc(hidden)] pub overlay: Option<(crate::input::keycaps::Overlay, Renderer)>,
}

impl HeadlessGpu {
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_new_with_policy(
        initial_gpu: Option<Arc<Gpu>>,
        features: rune_gpu::Features,
        gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
        rt_srgb_blend: bool,
        size: (f32, f32),
        scale: f32,
        transparent: bool,
        args: &Args,
        allow_software_gl: bool,
    ) -> Result<(Box<Self>, bool, (u32, u32)), HeadlessGpuInitError> {
        #[cfg(any(test, feature = "test-hooks"))]
        super::run_pool::note_headless_gpu_init();

        let plan = super::gpu_sink::resolve_driver_plan(gpu_sink.as_ref(), rt_srgb_blend);
        let (target_format, srgb_blend) = (plan.render_format, plan.srgb_blend);
        let (gpu, mut renderer) = match initial_gpu {
            Some(gpu) => {
                crate::render::discard_prewarm();
                if gpu.is_lost() {
                    return Err(HeadlessGpuInitError::Fatal(
                        "the provided GPU device was lost before headless rendering started".into(),
                    ));
                }
                let renderer = Renderer::try_new_classified(&gpu.device, target_format)
                    .map_err(|e| HeadlessGpuInitError::Fatal(e.message))?;
                (gpu, renderer)
            }
            None => {
                #[cfg(not(target_arch = "wasm32"))]
                let prewarmed = if should_adopt_prewarm(
                    args.first_pixels,
                    cfg!(any(test, feature = "test-hooks")),
                ) {
                    crate::render::warmup::take_prewarmed_gpu().and_then(|(gpu, mut renderer)| {
                        let is_software_gl = gpu.backend() == rune_gpu::Backend::Gl
                            && crate::gpu::pick::is_software_info(&gpu.adapter.get_info());
                        if !prewarmed_gpu_compatible(
                            gpu.is_lost(),
                            gpu.device.features().contains(features),
                            crate::gpu::backend::serves(&gpu.device, features),
                            gpu.policy_epoch() == crate::gpu::selector::policy_epoch(),
                            crate::gpu::health::instance_is_current(&gpu.instance),
                            allow_software_gl,
                            is_software_gl,
                        ) {
                            crate::render::discard_prewarm();
                            return None;
                        }
                        gpu.install_headless_error_policy();
                        if renderer.try_set_format(&gpu.device, target_format).is_err() {
                            crate::render::discard_prewarm();
                            return None;
                        }
                        Some((Arc::new(gpu), renderer))
                    })
                } else {
                    None
                };
                #[cfg(target_arch = "wasm32")]
                let prewarmed: Option<(Arc<Gpu>, Renderer)> = None;
                match prewarmed {
                    Some(pair) => pair,
                    None => {
                        Gpu::for_headless_setup_with_policy(features, allow_software_gl, |gpu| {
                            Renderer::try_new_classified(&gpu.device, target_format)
                                .map_err(crate::render::SurfaceSetupError::from_shader)
                        })
                        .map_err(classify_headless_gpu_setup_error)?
                    }
                }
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
            let mut ov = crate::input::keycaps::Overlay::try_new(size, scale, args.keys, args.keys_theme, args.pointer)
                .map_err(HeadlessGpuInitError::Fatal)?;
            ov.set_srgb_blend(srgb_blend);
            let mut ui = Renderer::try_new(&gpu.device, target_format)
                .map_err(HeadlessGpuInitError::Fatal)?;
            ui.set_srgb_blend(srgb_blend);
            Some((ov, ui))
        } else {
            None
        };
        Ok((
            Box::new(Self {
                gpu,
                target_format,
                renderer,
                target,
                readback: None,
                gpu_sink,
                in_flight: crate::tooling::record::InFlight::new(crate::tooling::record::DEPTH),
                alpha,
                overlay,
            }),
            srgb_blend,
            (wp, hp),
        ))
    }

    /// Publishes this GPU adapter's renderer kind, settled [`crate::RenderTier`], and adapter
    /// identity to `rt` so `Cx::render_tier`, `Cx::gpu_adapter_info`, and `BlurPolicy::Auto`
    /// classify software-GPU and GL adapters consistently with windowed hosts.
    #[doc(hidden)] pub fn publish_runtime_adapter(&self, rt: &mut RuntimeCore) {
        let info = self.gpu.adapter.get_info();
        rt.set_renderer_kind(crate::RendererKind::Gpu);
        rt.set_render_tier(Some(crate::render::render_tier_for_adapter(&info)));
        if rune_gpu::present_policy::disables_spatial_nodes(&info) {
            rt.set_spatial_nodes_enabled(false);
        }
        rt.set_gpu_adapter_info(Some(Arc::new(info)));
    }
}

#[doc(hidden)] pub struct PreparedGpuFrame {
    #[doc(hidden)] pub encoder: rune_gpu::CommandEncoder,
    #[doc(hidden)] pub shot: FrameShot,
    #[doc(hidden)] pub capture: Option<crate::frame::capture::GpuCaptureBatch>,
    #[doc(hidden)] pub gpu_frame: Option<super::gpu_sink::AcquiredGpuFrame>,
    #[doc(hidden)] pub copy_for_implicit_snap: bool,
    #[doc(hidden)] pub prerendered_comp_animating: Option<bool>,
}

#[doc(hidden)] pub struct PreparedCpuFrame {
    #[doc(hidden)] pub shot: FrameShot,
    #[doc(hidden)] pub prerendered_comp_animating: Option<bool>,
}

#[doc(hidden)] pub enum PreparedHeadlessFrame {
    NoGpu,
    Cpu(PreparedCpuFrame),
    Gpu(PreparedGpuFrame),
}

/// Persistent offscreen rendering resources and frame-to-frame state owned by `run_headless`.
#[doc(hidden)] pub struct HeadlessLoop<'a> {
    #[doc(hidden)] pub launched: Instant,
    #[doc(hidden)] pub state_ms: f64,
    #[doc(hidden)] pub runtime_ms: f64,
    #[doc(hidden)] pub init_ms: f64,
    #[doc(hidden)] pub args: &'a Args,
    #[doc(hidden)] pub dark: bool,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub wp: u32,
    #[doc(hidden)] pub hp: u32,
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub limits: ((f32, f32), Option<(f32, f32)>),
    #[doc(hidden)] pub has_comp: bool,
    #[doc(hidden)] pub has_video: bool,
    #[doc(hidden)] pub has_sink: bool,
    #[doc(hidden)] pub start_frame: usize,
    #[doc(hidden)] pub frames: usize,
    #[doc(hidden)] pub snap_frame: usize,
    #[doc(hidden)] pub tree_frames: Vec<(usize, usize)>,
    #[doc(hidden)] pub dt: f64,
    #[doc(hidden)] pub virtual_clock_s: f64,
    #[doc(hidden)] pub shutter_accum: super::shutter::ShutterAccumulator,
    #[doc(hidden)] pub desktop: &'a crate::desktop::displays::VirtualDesktop,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[doc(hidden)] pub gpu: Option<Box<HeadlessGpu>>,
    #[doc(hidden)] pub cpu: Option<Box<HeadlessCpu>>,
    #[doc(hidden)] pub target_rendered_frame: Option<usize>,
    #[doc(hidden)] pub gpu_only_frames: usize,
    #[doc(hidden)] pub reports: crate::frame::encoded::FrameReports,
    #[doc(hidden)] pub trace: Option<Box<Trace>>,
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub gate: Option<Box<crate::motion_gate::Sampler>>,
    #[doc(hidden)] pub frame_anim: Option<crate::window::frame::FrameAnim>,
    #[doc(hidden)] pub idle: bool,
    #[doc(hidden)] pub early_place: Option<crate::windows::PlaceRequest>,
    #[doc(hidden)] pub placed: Option<Value>,
    #[doc(hidden)] pub wake: super::HeadlessWake,
    #[doc(hidden)] pub settle_outcome: Option<SettleReadyOutcome>,
    #[doc(hidden)] pub settle_summary: SettleSummary,
    #[doc(hidden)] pub crop_locked: bool,
    #[doc(hidden)] pub clip_crop: &'a Cell<Option<[u32; 4]>>,
    #[doc(hidden)] pub snap_crop: &'a Cell<Option<[u32; 4]>>,
    #[doc(hidden)] pub cpu_boot: &'a RefCell<Option<crate::render::cpu_boot::tool::Tool>>,
    #[doc(hidden)] pub loop_check: loop_check::Tally,
    #[doc(hidden)] pub cpu_ms: Vec<f64>,
    #[doc(hidden)] pub anim_ms: Vec<f64>,
    #[doc(hidden)] pub rest_ms: Vec<f64>,
    #[doc(hidden)] pub error: Option<String>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub profile: crate::frame::profile::Log,
}

impl HeadlessLoop<'_> {
    #[doc(hidden)] pub fn record_error(&mut self, err: String) {
        self.error.get_or_insert(err);
    }
    #[inline]
    #[doc(hidden)] pub fn frame_shot(&self, k: usize) -> Shot {
        shot_for(k, self.start_frame, self.frames, self.snap_frame, self.args, self.has_video, self.has_sink)
    }
    #[inline]
    #[doc(hidden)] pub fn is_settle_frame(&self, k: usize) -> bool {
        should_settle_frame(k, self.start_frame, self.frames, self.snap_frame, &self.tree_frames, self.args, self.has_video, self.has_sink || self.has_gpu_sink())
    }
    #[doc(hidden)] pub fn ensure_gpu_with_policy(
        &mut self,
        app: &mut dyn HeadlessApp,
        initial_gpu: Option<Arc<Gpu>>,
        gpu_sink: Option<super::gpu_sink::GpuSinkDriver>,
        allow_software_gl: bool,
    ) -> Result<(), HeadlessGpuInitError> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let t0 = crate::time::now();
        let (g, srgb_blend, (wp, hp)) = HeadlessGpu::try_new_with_policy(
            initial_gpu,
            app.compositor_features(),
            gpu_sink,
            app.rt().srgb_blend(),
            self.size,
            self.scale,
            self.transparent,
            self.args,
            allow_software_gl,
        )?;
        self.wp = wp;
        self.hp = hp;
        let rt = app.rt_mut();
        g.publish_runtime_adapter(rt);
        rt.set_srgb_blend(srgb_blend);
        g.renderer.attach_text(&mut rt.text.atlas);
        self.init_ms += t0.elapsed().as_secs_f64() * 1000.0;
        self.gpu = Some(g);
        Ok(())
    }

    #[doc(hidden)] pub fn ensure_pixel_backend(&mut self, app: &mut dyn HeadlessApp) -> Result<(), String> {
        if self.gpu.is_some() || self.cpu.is_some() {
            return Ok(());
        }
        let has_gpu_only_comp = self.has_comp && !app.compositor_supports_cpu();
        let cpu_eligible = cfg!(feature = "cpu-boot")
            && headless_cpu_eligible(
                has_gpu_only_comp,
                false,
                false,
                self.args.cpu_boot.is_some(),
                false,
            );
        if cpu_eligible && self.cpu_first == crate::CpuFirst::Only {
            let t0 = crate::time::now();
            let (cpu, (wp, hp)) = HeadlessCpu::try_new(self.size, self.scale, self.args)?;
            self.wp = wp;
            self.hp = hp;
            cpu.attach_runtime(app.rt_mut());
            self.init_ms += t0.elapsed().as_secs_f64() * 1000.0;
            self.cpu = Some(cpu);
            return Ok(());
        }
        let allow_fallback_to_cpu = cpu_eligible && self.cpu_first != crate::CpuFirst::Off;
        let allow_software_gl = allow_headless_software_gl(allow_fallback_to_cpu);
        match self.ensure_gpu_with_policy(app, None, None, allow_software_gl) {
            Ok(()) => Ok(()),
            Err(HeadlessGpuInitError::NoAdapter(gpu_err))
                if allow_fallback_to_cpu && !allow_software_gl =>
            {
                let t0 = crate::time::now();
                let (cpu, (wp, hp)) = HeadlessCpu::try_new(self.size, self.scale, self.args)?;
                report_headless_cpu_fallback(&gpu_err);
                self.wp = wp;
                self.hp = hp;
                cpu.attach_runtime(app.rt_mut());
                self.init_ms += t0.elapsed().as_secs_f64() * 1000.0;
                self.cpu = Some(cpu);
                Ok(())
            }
            Err(gpu_err) => Err(gpu_err.into_message()),
        }
    }

    /// Lazily promotes an active `HeadlessCpu` session to `HeadlessGpu` (with
    /// `allow_software_gl = true`) when a non-degradable hard `NeedsGpu` blocker appears.
    ///
    /// Disarms damage, clears CPU `El::cache()` residency entries, invalidates, and runs a fresh
    /// zero-dt paint pass so no CPU-elided cached layer reaches the brand-new GPU renderer.
    #[doc(hidden)] pub fn promote_cpu_to_gpu(&mut self, app: &mut dyn HeadlessApp) -> Result<(), String> {
        self.cpu = None;
        self.target_rendered_frame = None;
        self.ensure_gpu_with_policy(app, None, None, true)
            .map_err(HeadlessGpuInitError::into_message)?;
        if let Some(g) = self.gpu.as_deref_mut() {
            g.renderer.disarm_damage();
        }
        {
            let rt = app.rt_mut();
            rt.set_renderer_kind(crate::RendererKind::Gpu);
            rt.text.atlas.resident_caches.clear();
            rt.text.atlas.resident_cache_tiles.clear();
            rt.invalidate();
        }
        let _ = app.frame(0.0);
        Ok(())
    }

    /// Returns straight sRGB RGBA8 pixels for `last_rendered`, rendering it once if intermediate
    /// rasterization skipped `last_rendered` before an `--until-idle` early stop.
    #[doc(hidden)] pub fn capture_last_frame_srgb_rgba8(
        &mut self,
        win: &mut super::windows::HostedWindow,
        k: usize,
    ) -> Result<Vec<u8>, String> {
        let real_t = k as f64 * self.dt;
        if self.target_rendered_frame != Some(k) {
            if self.gpu.is_none() && self.cpu.is_none() {
                self.ensure_pixel_backend(win.app.as_mut())?;
            }
            let blocker = self.cpu.as_deref_mut().and_then(|c| c.prepare_and_check_blocker(win.app.rt_mut()));
            if let Some(hard) = blocker {
                self.promote_cpu_to_gpu(win.app.as_mut())
                    .map_err(|err| format!("CPU renderer cannot draw {} and GPU promotion failed: {err}", hard.name()))?;
            }
            if let Some(c) = self.cpu.as_deref_mut() {
                c.paint_app(win.app.as_mut(), 0.0, 0.0)
                    .map_err(|why| format!("headless CPU renderer could not paint final snapshot ({})", why.name()))?;
                #[cfg(any(test, feature = "test-hooks"))]
                super::run_pool::note_headless_raster_frame();
                self.target_rendered_frame = Some(k);
                let opacity = win.app.overlay_opacity();
                return Ok(c.to_srgb_rgba8(win.app.rt(), real_t, 0.0, self.dark, opacity));
            }
            let (wp, hp, dark, has_comp) = (self.wp, self.hp, self.dark, self.has_comp);
            let g = self.gpu.as_deref_mut().ok_or_else(|| "internal error: --snap requires GPU or CPU resources".to_owned())?;
            crate::frame::host_step::prepare_gpu_resources(&mut g.renderer, &g.gpu, win.app.rt_mut(), (wp, hp), false);
            let mut encoder = g.gpu.device.create_command_encoder(&Default::default());
            let out_view = &g.target.view;
            let view = g.alpha.as_ref().map_or(out_view, |a| &a.view);
            if has_comp {
                let _ = win.app.render_compositor(super::app::HeadlessRenderArgs {
                    device: &g.gpu.device,
                    queue: &g.gpu.queue,
                    encoder: &mut encoder,
                    target: view,
                    format: g.target_format,
                    size: (wp, hp),
                    dt: 0.0,
                    update_ms: 0.0,
                    ui: &mut g.renderer,
                });
            } else {
                let opacity = win.app.overlay_opacity();
                let rt = win.app.rt_mut();
                let clear = rt.clear_color_for([wp as f32, hp as f32]);
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                if opacity < 1.0 - 1e-4 {
                    crate::overlay::headless::draw_ui_faded(&mut g.renderer, &g.gpu, &mut encoder, view, rt, (wp, hp), clear, opacity);
                } else {
                    crate::frame::host_step::draw_ui(&mut g.renderer, &g.gpu, &mut encoder, view, rt, (wp, hp), clear);
                }
                #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                {
                    let _ = opacity;
                    crate::frame::host_step::draw_ui(&mut g.renderer, &g.gpu, &mut encoder, view, rt, (wp, hp), clear);
                }
            }
            let mut overlay_drawn = false;
            if let Some((ov, ui)) = g.overlay.as_mut() {
                let _mask = crate::frame::stage::mask_outer_scope();
                let rt = win.app.rt();
                let ort = ov.frame(real_t, 0.0, rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), dark));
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
                    ui.prepare_ui(&g.gpu.device, &g.gpu.queue, &mut ort.text.atlas, &ort.instances, (wp, hp));
                    ui.draw_over(&mut encoder, view);
                    overlay_drawn = true;
                }
            }
            if let Some(alpha) = &g.alpha {
                alpha.draw(&mut encoder, out_view);
            }
            g.target.copy(&mut encoder);
            if overlay_drawn && let Some((_, ui)) = g.overlay.as_ref() {
                ui.before_submit(&mut encoder);
            }
            let submission = g.renderer.submit(&g.gpu.queue, encoder);
            g.in_flight.push(submission);
            #[cfg(any(test, feature = "test-hooks"))]
            super::run_pool::note_headless_raster_frame();
            self.target_rendered_frame = Some(k);
            let raw = g.target.read(&g.gpu.device);
            g.in_flight.clear();
            return Ok(crate::tooling::record::decode_readback_to_srgb_rgba8(raw, g.target_format, g.alpha.is_none()));
        }
        if let Some(c) = self.cpu.as_deref_mut() {
            let opacity = win.app.overlay_opacity();
            return Ok(c.to_srgb_rgba8(win.app.rt(), real_t, 0.0, self.dark, opacity));
        }
        let g = self.gpu.as_deref().ok_or_else(|| "internal error: --snap requires GPU or CPU resources".to_owned())?;
        let mut encoder = g.gpu.device.create_command_encoder(&Default::default());
        g.target.copy(&mut encoder);
        g.gpu.queue.submit([encoder.finish()]);
        Ok(crate::tooling::record::decode_readback_to_srgb_rgba8(
            g.target.read(&g.gpu.device),
            g.target_format,
            g.alpha.is_none(),
        ))
    }
}

/// Per-frame borrow view driving one headless iteration through [`crate::frame::host_step::run`].
#[doc(hidden)] pub struct HeadlessFrame<'a, 'b, F> {
    #[doc(hidden)] pub state: &'a mut HeadlessLoop<'b>,
    #[doc(hidden)] pub app: &'a mut dyn HeadlessApp,
    #[doc(hidden)] pub shared_core: &'a SharedCore,
    #[doc(hidden)] pub shortcuts: &'a rune_host::app::shell_hooks::ShortcutsGuard,
    #[doc(hidden)] pub menus: &'a mut rune_host::app::shell_hooks::MenuGuard,
    #[doc(hidden)] pub deliver: &'a mut F,
    #[doc(hidden)] pub k: usize,
    #[doc(hidden)] pub first_frame: bool,
    #[doc(hidden)] pub real_t: f64,
    #[doc(hidden)] pub frame_start: Instant,
    #[doc(hidden)] pub script_had_events: bool,
    #[doc(hidden)] pub requested_place: Option<crate::windows::PlaceRequest>,
    #[doc(hidden)] pub want_pixels: bool,
    #[doc(hidden)] pub first_pixels: bool,
    #[doc(hidden)] pub encoded_stamp: Option<Instant>,
    #[doc(hidden)] pub pending_cpu_frame: Option<(FrameShot, crate::tooling::record::DecodedFrame)>,
    #[doc(hidden)] pub frame_scope: crate::frame::stage::FrameStageScope,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub fp_alloc0: u64,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub fp_commits0: u64,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub fp_cpu0: Option<crate::frame::profile::ThreadCpuMark>,
    #[cfg(feature = "frame-profile")]
    #[doc(hidden)] pub fp_events: usize,
}

/// Takes the size handlers asked for a headless window, inside the limits the app set; its
/// viewport moves there on the virtual clock from `start`. Centring has nothing to centre on.
#[doc(hidden)] pub fn take_window_frame(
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
#[doc(hidden)] pub fn frame_cpu_ms(
    start: Option<crate::frame::profile::ThreadCpuMark>,
    since: impl FnOnce(crate::frame::profile::ThreadCpuMark) -> Option<f64>,
) -> Option<f64> {
    start.and_then(since).map(|ns| ns / 1e6)
}

/// Moves a headless window's viewport one frame along, before the frame lays out.
#[doc(hidden)] pub fn step_window_frame(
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
