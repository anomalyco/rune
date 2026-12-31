//! Pull-based deterministic headless frame stepper ([`HeadlessStepper`]) with synchronous raw RGBA
//! readback and structured per-pass CPU/GPU timing capture.

use std::sync::Arc;

use crate::app::App;
use crate::render::Gpu;

use super::rgba::HeadlessStepperConfig;

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
use std::{cell::RefCell, rc::Rc, time::Duration};
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
use crate::{
    compose::Compositor,
    el::Tx,
    frame::{encoded::FrameReports, stage::HostObservability},
    render::{
        OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, surface_alpha::AlphaSurface,
    },
    runtime::{Env, Runtime},
    app::{CaptureEncode, FrameSink},
};
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
use super::{
    HeadlessWake,
    gpu_sink::{CapturePlan, GpuSinkDriver, resolve_capture_plan},
    rgba::{HeadlessPixelFormat, LinearRgbaFrame, RgbaFrame},
    timings::{PassTimings, StageAccumulator},
};
#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
use super::timings::GpuTimer;

/// Pull-based deterministic headless frame stepper with synchronous raw RGBA readback and
/// structured per-pass CPU/GPU timing export.
///
/// Owns an app's [`Runtime<S>`], [`Gpu`], [`Renderer`], optional [`Compositor<S>`], and
/// [`Offscreen`] render target so offline video exporters, frame-by-frame golden verification
/// harnesses, and deterministic performance benchmarks can step frames explicitly, settle pending
/// layout and async work, read uncompressed RGBA pixels without PNG/JPEG compression, and inspect
/// or export [`PassTimings`] as JSON.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
pub struct HeadlessStepper<S: 'static> {
    #[doc(hidden)] pub inner: Box<StepperInner<S>>,
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub struct StepperInner<S: 'static> {
    rt: Box<Runtime<S>>,
    #[doc(hidden)] pub shared: Arc<crate::app::Shared<S>>,
    wake: HeadlessWake,
    comp: Option<Box<dyn Compositor<S>>>,
    #[allow(clippy::type_complexity)]
    settle_ready: Option<(Duration, Box<dyn FnMut(&S) -> bool>)>,
    window_key: String,
    on_ready: Option<crate::app::OnWindow>,
    #[doc(hidden)] pub reports: FrameReports,
    #[doc(hidden)] pub observability: HostObservability,
    stage_acc: Rc<RefCell<StageAccumulator>>,
    /// Declared before `gpu` so renderer background workers join before `Gpu` drops.
    #[doc(hidden)] pub renderer: Box<Renderer>,
    #[doc(hidden)] pub gpu: Arc<Gpu>,
    #[doc(hidden)] pub target: Offscreen,
    #[doc(hidden)] pub alpha: Option<AlphaSurface>,
    #[cfg(not(target_arch = "wasm32"))]
    gpu_timer: Option<GpuTimer>,
    #[doc(hidden)] pub frame_sink: Option<Box<dyn FrameSink>>,
    #[doc(hidden)] pub frame_sink_used: bool,
    #[doc(hidden)] pub gpu_sink: Option<GpuSinkDriver>,
    #[doc(hidden)] pub sink_failed: bool,
    #[doc(hidden)] pub sink_frame_index: usize,
    #[doc(hidden)] pub config: HeadlessStepperConfig,
    #[doc(hidden)] pub target_format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub wp: u32,
    #[doc(hidden)] pub hp: u32,
    #[doc(hidden)] pub frame_index: u64,
    #[doc(hidden)] pub time_s: f64,
    #[doc(hidden)] pub virtual_clock_s: f64,
    #[doc(hidden)] pub shutter_accum: super::shutter::ShutterAccumulator,
    #[doc(hidden)] pub rendered_any: bool,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub target_has_readback_frame: bool,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub cached_raw_readback: Option<Vec<u8>>,
    #[doc(hidden)] pub last_timings: Option<PassTimings>,
    prev_layer_allocations: u64,
    #[doc(hidden)] pub timings_history: Vec<PassTimings>,
    #[doc(hidden)] pub record_history: bool,
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
impl<S: 'static> Drop for StepperInner<S> {
    fn drop(&mut self) {
        core::drop_sinks_core(
            self.sink_failed, &mut self.gpu_sink, &mut self.frame_sink, self.frame_sink_used, &self.gpu.device,
        );
        if let Some(mut comp) = self.comp.take() { comp.release_gpu(); }
    }
}

#[cfg(all(
    target_pointer_width = "64",
    any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"),
))]
const _: () = assert!(
    std::mem::size_of::<HeadlessStepper<[u8; 65_536]>>() == std::mem::size_of::<usize>()
);

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
mod core;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod frame;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod render;
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod shutter;
#[cfg(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
mod stub;
#[cfg(not(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
pub use stub::HeadlessStepper;

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
impl<S: 'static> HeadlessStepper<S> {
    /// Creates a new deterministic headless stepper, using the app's [`App::with_gpu`] device if
    /// installed or creating a fresh headless [`Gpu`] device.
    pub fn new(mut app: App<S>, config: HeadlessStepperConfig) -> Result<Self, String> {
        config.validate()?;
        if let Some(gpu) = app.gpu.take() {
            return Self::with_gpu(app, Arc::new(gpu), config);
        }
        let gpu_sink = core::take_gpu_sink_core(app.gpu_frame_sink.take())?;
        let comp_features = app
            .compositor
            .as_ref()
            .map_or(rune_gpu::Features::empty(), |c| c.features());
        let (gpu, renderer) = core::create_headless_gpu_and_renderer(
            gpu_sink.as_ref(),
            &config,
            comp_features,
            app.compositor.is_some(),
        )?;
        Self::build(app, gpu, Some(renderer), gpu_sink, config)
    }

    /// Creates a new deterministic headless stepper reusing an existing [`Arc<Gpu>`].
    pub fn with_gpu(
        mut app: App<S>,
        gpu: Arc<Gpu>,
        config: HeadlessStepperConfig,
    ) -> Result<Self, String> {
        core::validate_existing_gpu(&config, &gpu)?;
        let gpu_sink = core::take_gpu_sink_core(app.gpu_frame_sink.take())?;
        Self::build(app, gpu, None, gpu_sink, config)
    }

    #[doc(hidden)] pub fn build(
        mut app: App<S>,
        gpu: Arc<Gpu>,
        prebuilt_renderer: Option<Box<Renderer>>,
        gpu_sink: Option<GpuSinkDriver>,
        config: HeadlessStepperConfig,
    ) -> Result<Self, String> {
        let size = config.size.unwrap_or(app.spec.size);
        let (wp, hp) = core::validated_dims_px(size, config.scale, &gpu)?;
        let transparent = config.transparent || app.window_options.transparent;
        let (chrome, titlebar, borderless) = (app.chrome, app.titlebar, app.window_options.borderless);
        let (fit_height, resize_anchor, color_scheme) =
            (app.fit_content_height, app.resize_anchor, app.color_scheme);
        let layer_cache_budget = app.layer_cache_budget;
        let frame_sink = app.frame_sink.take();
        let comp = app.compositor.take();
        let settle_ready = app.settle_ready.take();
        let window_key = app.primary_window_key().to_owned();
        let on_ready = if config.run_on_ready { app.on_ready.take() } else { None };
        let on_frame_encoded = app.on_frame_encoded.take();
        let user_obs = app.observability.take();
        let (stage_acc, observability, reports) =
            core::setup_observability_core(user_obs, on_frame_encoded, &window_key, config.fps);

        crate::app::headless_run::note_headless_runtime();
        crate::app::headless_run::set_headless_popup_viewport(Some((size.0, size.1, config.scale)));
        let wake = HeadlessWake::default();
        let (spec, state, shared, mut runtime_cfg) = app.try_into_parts(config.scene.as_deref())?;
        runtime_cfg.respect_user_font_smoothing = false;
        shared.core.connect(wake.waker());
        let mut rt = crate::app::runtime_for_configured(
            &spec,
            state,
            size,
            Env::new(config.dark, config.scale),
            wake.waker(),
            Some(runtime_cfg),
        );
        let setup = core::init_gpu_stepper_core(
            rt.core_mut(),
            &gpu,
            prebuilt_renderer,
            gpu_sink.as_ref(),
            frame_sink.is_some(),
            &config,
            core::InitStepperCoreArgs {
                window_key: &window_key,
                chrome,
                titlebar,
                borderless,
                transparent,
                fit_height,
                color_scheme,
                resize_anchor,
                layer_cache_budget,
                has_comp: comp.is_some(),
                wp,
                hp,
            },
        )?;

        Ok(Self {
            inner: Box::new(StepperInner {
                rt,
                shared,
                wake,
                comp,
                settle_ready,
                window_key,
                on_ready,
                reports,
                observability,
                stage_acc,
                renderer: setup.renderer,
                gpu,
                target: setup.target,
                alpha: setup.alpha,
                #[cfg(not(target_arch = "wasm32"))]
                gpu_timer: setup.gpu_timer,
                frame_sink,
                frame_sink_used: false,
                gpu_sink,
                sink_failed: false,
                sink_frame_index: 0,
                config,
                target_format: setup.target_format,
                size,
                wp,
                hp,
                frame_index: 0,
                time_s: 0.0,
                virtual_clock_s: 0.0,
                shutter_accum: super::shutter::ShutterAccumulator::new(),
                rendered_any: false,
                #[cfg(not(target_arch = "wasm32"))]
                target_has_readback_frame: false,
                #[cfg(not(target_arch = "wasm32"))]
                cached_raw_readback: None,
                last_timings: None,
                prev_layer_allocations: setup.prev_layer_allocations,
                timings_history: Vec::new(),
                record_history: false,
            }),
        })
    }

    /// Advances the app by one deterministic virtual frame (`dt = 0.0` on frame 0, then
    /// `dt = 1.0 / fps` on each subsequent frame), settles pending layout and `settle_ready`
    /// work, renders synchronously to the offscreen GPU target, and returns [`PassTimings`].
    #[inline]
    pub fn step_frame(&mut self) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        step_frame_dyn(&mut s, &mut ops)
    }

    /// Advances the app by `count` consecutive deterministic frames, returning their timings in order.
    #[inline]
    pub fn step_frames(&mut self, count: usize) -> Result<Vec<PassTimings>, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        step_frames_dyn(&mut s, &mut ops, count)
    }

    /// Advances the app by an explicit virtual delta `dt` in seconds (finite, non-negative),
    /// settles pending work, renders synchronously, and returns [`PassTimings`].
    #[inline]
    pub fn step_by(&mut self, dt: f64) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        step_by_dyn(&mut s, &mut ops, dt)
    }

    /// Deterministically advances from the current frame to `target_frame` using fixed
    /// `1.0 / fps` steps, settling pending work and rendering `target_frame` synchronously.
    /// Returns an error if `target_frame` is earlier than the current frame.
    #[inline]
    pub fn seek_to_frame(&mut self, target_frame: u64) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        seek_to_frame_dyn(&mut s, &mut ops, target_frame)
    }

    /// Deterministically advances from the current virtual time to `target_time_s` (seconds) in
    /// fixed `1.0 / fps` steps (plus any sub-frame remainder), settles pending work, and renders
    /// synchronously at `target_time_s`.
    /// Returns an error if `target_time_s` is non-finite, negative, or earlier than `self.time_s()`.
    #[inline]
    pub fn seek_to_time(&mut self, target_time_s: f64) -> Result<PassTimings, String> {
        let (mut s, mut ops) = self.split_stepper_parts();
        seek_to_time_dyn(&mut s, &mut ops, target_time_s)
    }

    /// Reads back the most recently stepped frame as uncompressed straight sRGB RGBA8 bytes
    /// (`RgbaFrame { width, height, bytes }`) without PNG or JPEG encoding overhead.
    #[inline]
    pub fn read_rgba_buffer(&mut self) -> Result<RgbaFrame, String> {
        if let Some(frame) = self.read_shutter_rgba() { return Ok(frame); }
        let (format, premultiplied, width, height) =
            (self.inner.target_format, self.inner.alpha.is_none(), self.inner.wp, self.inner.hp);
        let raw = self.read_raw_target_bytes()?;
        Ok(core::decode_rgba_frame_core(raw, format, premultiplied, width, height))
    }

    /// Reads back the most recently stepped frame as uncompressed linear-light RGBA `f32`
    /// channels alongside the raw GPU texture readback bytes.
    #[inline]
    pub fn read_linear_rgba_buffer(&mut self) -> Result<LinearRgbaFrame, String> {
        if let Some(frame) = self.read_shutter_linear() { return Ok(frame); }
        let (format, width, height) = (self.inner.target_format, self.inner.wp, self.inner.hp);
        let raw = self.read_raw_target_bytes()?;
        Ok(core::decode_linear_rgba_frame_core(raw, format, width, height))
    }

    /// Steps one deterministic frame and immediately reads back its raw RGBA8 buffer and timings.
    pub fn step_and_read_rgba(&mut self) -> Result<(RgbaFrame, PassTimings), String> {
        let timings = self.step_frame()?;
        let frame = self.read_rgba_buffer()?;
        Ok((frame, timings))
    }

    /// Resizes the logical viewport and reallocates the offscreen render target.
    #[inline]
    pub fn resize(&mut self, size: (f32, f32), scale: f32) -> Result<(), String> {
        let shutter_active = self.active_shutter().is_some();
        core::resize_stepper_core(
            self.inner.rt.core_mut(),
            &self.inner.gpu,
            &mut self.inner.config,
            &mut self.inner.size,
            &mut self.inner.wp,
            &mut self.inner.hp,
            &mut self.inner.target,
            &mut self.inner.alpha,
            self.inner.target_format,
            &mut self.inner.gpu_sink,
            self.inner.frame_sink.is_some(),
            &mut self.inner.sink_failed,
            &mut self.inner.shutter_accum,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.inner.target_has_readback_frame,
            #[cfg(not(target_arch = "wasm32"))]
            &mut self.inner.cached_raw_readback,
            shutter_active,
            size,
            scale,
        )
    }

    /// Flushes and finalizes any attached [`App::gpu_frame_sink`] and [`App::frame_sink`] once
    /// stepping is complete, propagating any sink `finish()` error.
    ///
    /// Sinks are left untouched if zero frames were delivered or if an earlier sink callback
    /// returned an error. Dropping the stepper without calling `finish()` also finalizes
    /// unfinished sinks while discarding finish errors.
    #[inline]
    pub fn finish(mut self) -> Result<(), String> {
        let failed = self.inner.sink_failed;
        self.inner.sink_failed = true;
        let gpu_sink = self.inner.gpu_sink.take();
        let frame_sink = self.inner.frame_sink.take();
        core::finish_sinks_core(failed, gpu_sink, frame_sink, self.inner.frame_sink_used, &self.inner.gpu.device)
    }

    /// Enables or disables accumulating every rendered frame's [`PassTimings`] into [`Self::timings_history`].
    #[inline]
    pub fn set_record_history(&mut self, enabled: bool) { self.inner.record_history = enabled; }
    /// Clears recorded [`Self::timings_history`].
    #[inline]
    pub fn clear_timings_history(&mut self) { self.inner.timings_history.clear(); }
    /// Returns the most recently rendered frame's [`PassTimings`], if any frame has been rendered.
    #[inline]
    pub fn last_timings(&self) -> Option<&PassTimings> { self.inner.last_timings.as_ref() }
    /// Returns all accumulated [`PassTimings`] recorded while [`Self::set_record_history`] was on.
    #[inline]
    pub fn timings_history(&self) -> &[PassTimings] { &self.inner.timings_history }

    /// Exports recorded [`Self::timings_history`] (or the single [`Self::last_timings`] entry if
    /// history recording is off) as a JSON array string.
    #[inline]
    pub fn export_timings_json(&self) -> String {
        core::export_timings_json_core(&self.inner.timings_history, self.inner.last_timings.as_ref())
    }

    /// Current zero-based frame index.
    #[inline]
    pub const fn frame_index(&self) -> u64 { self.inner.frame_index }
    /// Current virtual timeline timestamp in seconds.
    #[inline]
    pub const fn time_s(&self) -> f64 { self.inner.time_s }
    /// Current physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn pixel_size(&self) -> (u32, u32) { (self.inner.wp, self.inner.hp) }
    /// Current logical viewport size in points `(width, height)`.
    #[inline]
    pub const fn logical_size(&self) -> (f32, f32) { self.inner.size }
    /// Current device scale factor.
    #[inline]
    pub const fn scale(&self) -> f32 { self.inner.config.scale }
    /// Configured virtual frame rate in frames per second.
    #[inline]
    pub const fn fps(&self) -> f64 { self.inner.config.fps }
    /// Borrows the underlying [`Runtime<S>`].
    #[inline]
    pub fn runtime(&self) -> &Runtime<S> { &self.inner.rt }
    /// Mutably borrows the underlying [`Runtime<S>`] (e.g. to inject input between stepped frames).
    #[inline]
    pub fn runtime_mut(&mut self) -> &mut Runtime<S> { &mut self.inner.rt }
    /// Borrows the app's state `S`.
    #[inline]
    pub fn state(&self) -> &S { &self.inner.rt.state }
    /// Mutably borrows the app's state `S`.
    #[inline]
    pub fn state_mut(&mut self) -> &mut S { &mut self.inner.rt.state }
    /// Runs a state update closure with [`Tx`] against the underlying runtime.
    #[inline]
    pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) { self.inner.rt.update(f); }
    /// Borrows the shared [`Gpu`] device.
    #[inline]
    pub fn gpu(&self) -> &Arc<Gpu> { &self.inner.gpu }
    /// Borrows the offscreen [`Renderer`].
    #[inline]
    pub fn renderer(&self) -> &Renderer { &self.inner.renderer }

    #[inline]
    #[doc(hidden)] pub fn gpu_encode(&self) -> CaptureEncode {
        self.inner.gpu_sink.as_ref().map_or(CaptureEncode::Native, GpuSinkDriver::encode)
    }

    #[inline]
    #[doc(hidden)] pub fn has_hdr_gpu_encode(&self) -> bool {
        self.gpu_encode().is_hdr()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn read_raw_target_bytes(&mut self) -> Result<&[u8], String> {
        core::read_raw_target_bytes_core(
            self.inner.rendered_any,
            self.inner.target_has_readback_frame,
            &self.inner.target,
            &self.inner.gpu,
            &mut self.inner.cached_raw_readback,
        )
    }

    #[cfg(target_arch = "wasm32")]
    fn read_raw_target_bytes(&mut self) -> Result<&[u8], String> {
        Err("blocking GPU readback is unsupported on web".into())
    }
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn resolve_stepper_capture_plan(
    driver: Option<&GpuSinkDriver>,
    pixel_format: HeadlessPixelFormat,
    rt_srgb_blend: Option<bool>,
) -> CapturePlan {
    if let Some(driver) = driver {
        let encode = driver.encode();
        let requested = driver.requested_format();
        if encode.is_hdr() || requested.is_some() {
            let srgb = rt_srgb_blend.unwrap_or_else(|| pixel_format.srgb_blend());
            return resolve_capture_plan(requested, encode, srgb);
        }
    }
    if pixel_format == HeadlessPixelFormat::LinearRgba16F {
        return CapturePlan {
            render_format: rune_gpu::TextureFormat::Rgba16Float,
            sink_format: rune_gpu::TextureFormat::Rgba16Float,
            srgb_blend: false,
            needs_hdr_pass: false,
        };
    }
    let srgb_blend = rt_srgb_blend.unwrap_or_else(|| pixel_format.srgb_blend());
    let format = if srgb_blend { OFFSCREEN_FORMAT } else { OFFSCREEN_FORMAT_LINEAR };
    CapturePlan {
        render_format: format,
        sink_format: format,
        srgb_blend,
        needs_hdr_pass: false,
    }
}

// Error text for the per-frame entry points, outlined so their hot paths stay small.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn bad_viewport(size: (f32, f32)) -> String {
    format!("headless stepper viewport size must be finite and positive, got ({}, {})", size.0, size.1)
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
fn render_unshuttered_dyn(
    s: &mut frame::StepperRefs<'_>,
    ops: &mut dyn frame::StepperRuntimeOps,
    dt: f64,
    frame_index: u64,
    time_s: f64,
    is_first_frame: bool,
) -> Result<PassTimings, String> {
    s.shutter_accum.clear();
    frame::execute_rendered_frame_dyn(
        s,
        ops,
        frame::StepperFrameParams {
            step: frame::StepperStepParams { dt, frame_index, time_s, is_first_frame },
            record: true,
            deliver_sinks: true,
        },
    )
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[inline(never)]
fn step_frame_dyn(
    s: &mut frame::StepperRefs<'_>,
    ops: &mut dyn frame::StepperRuntimeOps,
) -> Result<PassTimings, String> {
    if let Some(shutter) = s.active_shutter() { return shutter::step_frame_shuttered_dyn(s, ops, shutter); }
    let is_first = !*s.rendered_any;
    let (dt, next_index, next_time) = if is_first {
        (0.0, 0, 0.0)
    } else {
        let dt = 1.0 / s.config.fps;
        let idx = s.frame_index.saturating_add(1);
        (dt, idx, idx as f64 * dt)
    };
    render_unshuttered_dyn(s, ops, dt, next_index, next_time, is_first)
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[inline(never)]
fn step_frames_dyn(
    s: &mut frame::StepperRefs<'_>,
    ops: &mut dyn frame::StepperRuntimeOps,
    count: usize,
) -> Result<Vec<PassTimings>, String> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count { out.push(step_frame_dyn(s, ops)?); }
    Ok(out)
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[inline(never)]
fn step_by_dyn(
    s: &mut frame::StepperRefs<'_>,
    ops: &mut dyn frame::StepperRuntimeOps,
    dt: f64,
) -> Result<PassTimings, String> {
    if !dt.is_finite() || dt < 0.0 { return Err(bad_step_dt(dt)); }
    if let Some(shutter) = s.active_shutter() { return shutter::step_by_shuttered_dyn(s, ops, shutter, dt); }
    if !*s.rendered_any {
        if dt <= 1e-12 { return render_unshuttered_dyn(s, ops, 0.0, 0, 0.0, true); }
        frame::step_intermediate_dyn(s, ops, frame::StepperStepParams { dt: 0.0, frame_index: 0, time_s: 0.0, is_first_frame: true })?;
        return render_unshuttered_dyn(s, ops, dt, 1, dt, false);
    }
    let (next_index, next_time) = (s.frame_index.saturating_add(1), *s.time_s + dt);
    render_unshuttered_dyn(s, ops, dt, next_index, next_time, false)
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[inline(never)]
fn seek_to_frame_dyn(
    s: &mut frame::StepperRefs<'_>,
    ops: &mut dyn frame::StepperRuntimeOps,
    target_frame: u64,
) -> Result<PassTimings, String> {
    if *s.rendered_any && target_frame < *s.frame_index { return Err(seek_back_frame(*s.frame_index, target_frame)); }
    let dt = 1.0 / s.config.fps;
    if let Some(shutter) = s.active_shutter() { return shutter::seek_to_frame_shuttered_dyn(s, ops, shutter, target_frame); }
    if !*s.rendered_any {
        if target_frame == 0 { return render_unshuttered_dyn(s, ops, 0.0, 0, 0.0, true); }
        frame::step_intermediate_dyn(s, ops, frame::StepperStepParams { dt: 0.0, frame_index: 0, time_s: 0.0, is_first_frame: true })?;
    } else if target_frame == *s.frame_index {
        let (idx, t) = (*s.frame_index, *s.time_s);
        return render_unshuttered_dyn(s, ops, 0.0, idx, t, false);
    }
    while *s.frame_index + 1 < target_frame {
        let next_idx = *s.frame_index + 1;
        frame::step_intermediate_dyn(s, ops, frame::StepperStepParams { dt, frame_index: next_idx, time_s: next_idx as f64 * dt, is_first_frame: false })?;
    }
    render_unshuttered_dyn(s, ops, dt, target_frame, target_frame as f64 * dt, false)
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[inline(never)]
fn seek_to_time_dyn(
    s: &mut frame::StepperRefs<'_>,
    ops: &mut dyn frame::StepperRuntimeOps,
    target_time_s: f64,
) -> Result<PassTimings, String> {
    if !target_time_s.is_finite() || target_time_s < 0.0 { return Err(bad_seek_time(target_time_s)); }
    if *s.rendered_any && target_time_s + 1e-12 < *s.time_s { return Err(seek_back_time(*s.time_s, target_time_s)); }
    if let Some(shutter) = s.active_shutter() { return shutter::seek_to_time_shuttered_dyn(s, ops, shutter, target_time_s); }
    if !*s.rendered_any && target_time_s <= 1e-12 { return render_unshuttered_dyn(s, ops, 0.0, 0, 0.0, true); }
    if *s.rendered_any && (target_time_s - *s.time_s).abs() <= 1e-12 {
        let (idx, t) = (*s.frame_index, *s.time_s);
        return render_unshuttered_dyn(s, ops, 0.0, idx, t, false);
    }
    let dt = 1.0 / s.config.fps;
    let from_s = if *s.rendered_any { *s.time_s } else { 0.0 };
    let (delta, full_steps, remainder, has_remainder) = checked_seek_steps(from_s, target_time_s, dt)?;
    if !*s.rendered_any {
        frame::step_intermediate_dyn(s, ops, frame::StepperStepParams { dt: 0.0, frame_index: 0, time_s: 0.0, is_first_frame: true })?;
    }
    if full_steps == 0 {
        let next_idx = s.frame_index.saturating_add(1);
        return render_unshuttered_dyn(s, ops, delta, next_idx, target_time_s, false);
    }
    let intermediate_steps = if has_remainder { full_steps } else { full_steps.saturating_sub(1) };
    for _ in 0..intermediate_steps {
        let (next_idx, next_t) = (s.frame_index.saturating_add(1), *s.time_s + dt);
        frame::step_intermediate_dyn(s, ops, frame::StepperStepParams { dt, frame_index: next_idx, time_s: next_t, is_first_frame: false })?;
    }
    let final_dt = if has_remainder { remainder } else { dt };
    let final_idx = s.frame_index.saturating_add(1);
    render_unshuttered_dyn(s, ops, final_dt, final_idx, target_time_s, false)
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
fn bad_step_dt(dt: f64) -> String {
    format!("step_by dt must be finite and non-negative, got {dt}")
}
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
fn seek_back_frame(from: u64, to: u64) -> String {
    format!("cannot seek backward from frame {from} to frame {to}")
}
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
const MAX_SEEK_STEPS: u64 = 10_000_000;

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[doc(hidden)] pub fn checked_seek_steps(
    from_s: f64,
    target_s: f64,
    dt: f64,
) -> Result<(f64, u64, f64, bool), String> {
    let delta = target_s - from_s;
    if !delta.is_finite() || delta < 0.0 || !dt.is_finite() || dt <= 0.0 {
        return Err(bad_seek_time(target_s));
    }
    let steps = ((delta / dt) + 1e-9).floor();
    if !steps.is_finite() || steps < 0.0 || steps > MAX_SEEK_STEPS as f64 {
        return Err(seek_too_many_steps(from_s, target_s, steps));
    }
    let full_steps = steps as u64;
    let remainder = target_s - (from_s + full_steps as f64 * dt);
    let has_remainder = remainder > 1e-9;
    let total_steps = full_steps + u64::from(has_remainder);
    if total_steps > MAX_SEEK_STEPS {
        return Err(seek_too_many_steps(from_s, target_s, total_steps as f64));
    }
    Ok((delta, full_steps, remainder, has_remainder))
}

#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
fn bad_seek_time(t: f64) -> String {
    format!("seek_to_time target must be finite and non-negative, got {t}")
}
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
fn seek_too_many_steps(from: f64, to: f64, steps: f64) -> String {
    format!("seek_to_time from {from:.6}s to {to:.6}s requires {steps} steps, exceeding the {MAX_SEEK_STEPS} limit")
}
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
fn seek_back_time(from: f64, to: f64) -> String {
    format!("cannot seek backward from {from:.6}s to {to:.6}s")
}
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn bad_resize(size: (f32, f32), scale: f32) -> String {
    format!("resize requires finite positive size and scale, got size={size:?}, scale={scale}")
}