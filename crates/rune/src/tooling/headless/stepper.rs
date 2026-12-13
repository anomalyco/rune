//! Pull-based deterministic headless frame stepper ([`HeadlessStepper`]) with synchronous raw RGBA
//! readback and structured per-pass CPU/GPU timing capture.

#[path = "stepper/frame.rs"]
mod frame;
#[cfg(test)]
#[path = "stepper/sinks_tests.rs"]
mod sinks_tests;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::app::App;
use crate::compose::Compositor;
use crate::el::Tx;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{HostObservability, StageRegistration, new_host_observability};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
use crate::runtime::{Env, Runtime};
use crate::tooling::record::decode_readback_to_srgb_rgba8;
use crate::tooling::{CaptureEncode, FrameSink};

use super::HeadlessWake;
use super::capture::clamped_dims_px;
use super::gpu_sink::{
    CapturePlan, GpuSinkDriver, make_headless_target_with_binding, resolve_capture_plan,
};
use super::rgba::{
    HeadlessPixelFormat, HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame,
    decode_raw_to_linear_f32,
};
#[cfg(not(target_arch = "wasm32"))]
use super::timings::GpuTimer;
use super::timings::{PassTimings, StageAccumulator};

/// Pull-based deterministic headless frame stepper with synchronous raw RGBA readback and
/// structured per-pass CPU/GPU timing export.
///
/// Owns an app's [`Runtime<S>`], [`Gpu`], [`Renderer`], optional [`Compositor<S>`], and
/// [`Offscreen`] render target so offline video exporters, frame-by-frame golden verification
/// harnesses, and deterministic performance benchmarks can step frames explicitly, settle pending
/// layout and async work, read uncompressed RGBA pixels without PNG/JPEG compression, and inspect
/// or export [`PassTimings`] as JSON.
pub struct HeadlessStepper<S: 'static> {
    rt: Box<Runtime<S>>,
    shared: Arc<crate::app::Shared<S>>,
    wake: HeadlessWake,
    comp: Option<Box<dyn Compositor<S>>>,
    #[allow(clippy::type_complexity)]
    settle_ready: Option<(Duration, Box<dyn FnMut(&S) -> bool>)>,
    window_key: String,
    on_ready: Option<crate::app::OnWindow>,
    reports: FrameReports,
    observability: HostObservability,
    stage_acc: Rc<RefCell<StageAccumulator>>,
    pub(super) gpu: Arc<Gpu>,
    pub(super) renderer: Renderer,
    pub(super) target: Offscreen,
    pub(super) alpha: Option<AlphaSurface>,
    #[cfg(not(target_arch = "wasm32"))]
    gpu_timer: Option<GpuTimer>,
    pub(super) frame_sink: Option<Box<dyn FrameSink>>,
    pub(super) frame_sink_used: bool,
    pub(super) gpu_sink: Option<GpuSinkDriver>,
    pub(super) sink_failed: bool,
    pub(super) sink_frame_index: usize,
    pub(super) config: HeadlessStepperConfig,
    pub(super) target_format: wgpu::TextureFormat,
    size: (f32, f32),
    pub(super) wp: u32,
    pub(super) hp: u32,
    pub(super) frame_index: u64,
    pub(super) time_s: f64,
    pub(super) virtual_clock_s: f64,
    pub(super) shutter_accum: super::shutter::ShutterAccumulator,
    pub(super) rendered_any: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) target_has_readback_frame: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) cached_raw_readback: Option<Vec<u8>>,
    pub(super) last_timings: Option<PassTimings>,
    prev_layer_allocations: u64,
    pub(super) timings_history: Vec<PassTimings>,
    pub(super) record_history: bool,
}

impl<S: 'static> Drop for HeadlessStepper<S> {
    fn drop(&mut self) {
        if !self.sink_failed {
            if let Some(driver) = self.gpu_sink.take() {
                drop(driver.finish_all(&self.gpu.device));
            }
            if let Some(mut sink) = self.frame_sink.take()
                && self.frame_sink_used
            {
                drop(sink.finish());
            }
        }
        if let Some(mut comp) = self.comp.take() {
            comp.release_gpu();
        }
    }
}

impl<S: 'static> App<S> {
    /// Builds a pull-based deterministic [`HeadlessStepper`] for this app, creating a headless
    /// GPU device (or adopting [`App::with_gpu`] when provided).
    pub fn headless_stepper(self, config: HeadlessStepperConfig) -> Result<HeadlessStepper<S>, String> {
        HeadlessStepper::new(self, config)
    }

    /// Builds a pull-based deterministic [`HeadlessStepper`] sharing an existing [`Arc<Gpu>`].
    pub fn headless_stepper_with_gpu(
        self,
        gpu: Arc<Gpu>,
        config: HeadlessStepperConfig,
    ) -> Result<HeadlessStepper<S>, String> {
        HeadlessStepper::with_gpu(self, gpu, config)
    }
}

impl<S: 'static> HeadlessStepper<S> {
    /// Creates a new deterministic headless stepper, using the app's [`App::with_gpu`] device if
    /// installed or creating a fresh headless [`Gpu`] device.
    pub fn new(mut app: App<S>, config: HeadlessStepperConfig) -> Result<Self, String> {
        config.validate()?;
        if let Some(gpu) = app.gpu.take() {
            return Self::with_gpu(app, Arc::new(gpu), config);
        }
        let gpu_sink = app
            .gpu_frame_sink
            .take()
            .map(|sink| GpuSinkDriver::try_new(sink, 1))
            .transpose()?;
        let plan = resolve_stepper_capture_plan(gpu_sink.as_ref(), config.pixel_format, None);
        let comp_features = app.compositor.as_ref().map_or(wgpu::Features::empty(), |c| c.features());
        #[cfg(not(target_arch = "wasm32"))]
        let features = if config.gpu_timestamps && app.compositor.is_some() {
            comp_features
                | wgpu::Features::TIMESTAMP_QUERY
                | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
        } else {
            comp_features
        };
        #[cfg(target_arch = "wasm32")]
        let features = comp_features;
        let (gpu, renderer) = Gpu::for_headless_setup(features, |gpu| {
            Renderer::try_new_classified(&gpu.device, plan.render_format)
                .map_err(crate::render::SurfaceSetupError::from_shader)
        })
        .map_err(|e| e.message)?;
        Self::build(app, Arc::new(gpu), Some(renderer), gpu_sink, config)
    }

    /// Creates a new deterministic headless stepper reusing an existing [`Arc<Gpu>`].
    pub fn with_gpu(
        mut app: App<S>,
        gpu: Arc<Gpu>,
        config: HeadlessStepperConfig,
    ) -> Result<Self, String> {
        config.validate()?;
        if gpu.is_lost() {
            return Err("the provided GPU device was lost before headless stepping started".into());
        }
        let gpu_sink = app
            .gpu_frame_sink
            .take()
            .map(|sink| GpuSinkDriver::try_new(sink, 1))
            .transpose()?;
        Self::build(app, gpu, None, gpu_sink, config)
    }

    fn build(
        mut app: App<S>,
        gpu: Arc<Gpu>,
        prebuilt_renderer: Option<Renderer>,
        gpu_sink: Option<GpuSinkDriver>,
        config: HeadlessStepperConfig,
    ) -> Result<Self, String> {
        let size = config.size.unwrap_or(app.spec.size);
        if !size.0.is_finite() || !size.1.is_finite() || size.0 <= 0.0 || size.1 <= 0.0 {
            return Err(bad_viewport(size));
        }
        let max_dim = gpu.device.limits().max_texture_dimension_2d;
        let (wp, hp) = clamped_dims_px(size, config.scale, max_dim);
        let transparent = config.transparent || app.window_options.transparent;
        let (chrome, titlebar, borderless) = (app.chrome, app.titlebar, app.window_options.borderless);
        let (fit_height, resize_anchor, color_scheme) =
            (app.fit_content_height, app.resize_anchor, app.color_scheme);
        let frame_sink = app.frame_sink.take();
        let comp = app.compositor.take();
        let settle_ready = app.settle_ready.take();
        let window_key = app.primary_window_key().to_owned();
        let on_ready = if config.run_on_ready { app.on_ready.take() } else { None };
        let on_frame_encoded = app.on_frame_encoded.take();
        let mut user_obs = app.observability.take();
        let stage_acc = Rc::new(RefCell::new(StageAccumulator::default()));
        let acc_hook = Rc::clone(&stage_acc);
        let mut prev_stage = user_obs.on_frame_stage.take();
        user_obs.on_frame_stage = Some(StageRegistration {
            gate: None,
            hook: Box::new(move |ev| {
                acc_hook.borrow_mut().observe(ev);
                if let Some(prev) = prev_stage.as_mut()
                    && prev.gate.as_ref().is_none_or(crate::FrameGate::enabled)
                {
                    (prev.hook)(ev);
                }
            }),
        });
        let observability = new_host_observability(user_obs, Some(&window_key));
        let mut reports = FrameReports::with_observability(
            on_frame_encoded,
            observability.wants_stages(),
            observability.observation_slot(),
            Some(&window_key),
        );
        reports.set_refresh(Some(config.fps));

        crate::credentials::note_headless_runtime();
        let wake = HeadlessWake::default();
        let (spec, state, shared, mut runtime_cfg) = app.try_into_parts(config.scene.as_deref())?;
        runtime_cfg.respect_user_font_smoothing = false;
        shared.core.connect(wake.waker());
        let mut rt = crate::tooling::runtime_for_configured(
            &spec,
            state,
            size,
            Env::new(config.dark, config.scale),
            wake.waker(),
            Some(runtime_cfg),
        );
        let plan = resolve_stepper_capture_plan(gpu_sink.as_ref(), config.pixel_format, None);
        let target_format = plan.render_format;
        let srgb_blend = plan.srgb_blend;
        let hdr_encode = plan.needs_hdr_pass;
        rt.core_mut().set_window_key(Some(&window_key));
        rt.core_mut().headless_chrome(chrome, titlebar, borderless);
        rt.core_mut().transparent = transparent;
        rt.core_mut().host.set_fit_height(fit_height);
        rt.core_mut().host.set_color_scheme(color_scheme);
        rt.core_mut().host.set_resize_anchor(resize_anchor);
        rt.core_mut().track_marks = comp.is_some();
        rt.set_srgb_blend(srgb_blend);

        let mut renderer = match prebuilt_renderer {
            Some(r) => r,
            None => Renderer::try_new_classified(&gpu.device, target_format).map_err(|e| e.message)?,
        };
        renderer.attach_gpu(&gpu);
        renderer.set_srgb_blend(srgb_blend);
        renderer.attach_text(&mut rt.core_mut().text.atlas);

        let has_gpu_sink = gpu_sink.is_some();
        let shutter_active = config.shutter.is_some_and(super::shutter::Shutter::is_active);
        let target = make_headless_target_with_binding(
            &gpu.device,
            wp,
            hp,
            target_format,
            has_gpu_sink,
            !has_gpu_sink || frame_sink.is_some() || hdr_encode || shutter_active,
            hdr_encode,
        );
        let alpha = transparent.then(|| AlphaSurface::new(&gpu.device, target_format, (wp, hp)));
        #[cfg(not(target_arch = "wasm32"))]
        let gpu_timer = config.gpu_timestamps.then(|| GpuTimer::new(&gpu)).flatten();
        let prev_layer_allocations = renderer.layer_stats().allocations;

        Ok(Self {
            rt, shared, wake, comp, settle_ready, window_key, on_ready, reports, observability, stage_acc,
            gpu, renderer, target, alpha,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_timer,
            frame_sink, frame_sink_used: false, gpu_sink, sink_failed: false, sink_frame_index: 0,
            config, target_format, size, wp, hp,
            frame_index: 0, time_s: 0.0, virtual_clock_s: 0.0,
            shutter_accum: super::shutter::ShutterAccumulator::new(), rendered_any: false,
            #[cfg(not(target_arch = "wasm32"))]
            target_has_readback_frame: false,
            #[cfg(not(target_arch = "wasm32"))]
            cached_raw_readback: None,
            last_timings: None, prev_layer_allocations,
            timings_history: Vec::new(), record_history: false,
        })
    }

    /// Advances the app by one deterministic virtual frame (`dt = 0.0` on frame 0, then
    /// `dt = 1.0 / fps` on each subsequent frame), settles pending layout and `settle_ready`
    /// work, renders synchronously to the offscreen GPU target, and returns [`PassTimings`].
    pub fn step_frame(&mut self) -> Result<PassTimings, String> {
        if let Some(shutter) = self.active_shutter() { return self.step_frame_shuttered(shutter); }
        let (dt, next_index, next_time) = if !self.rendered_any {
            (0.0, 0, 0.0)
        } else {
            let dt = 1.0 / self.config.fps;
            let idx = self.frame_index.saturating_add(1);
            (dt, idx, idx as f64 * dt)
        };
        self.execute_rendered_frame(dt, next_index, next_time, !self.rendered_any)
    }

    /// Advances the app by `count` consecutive deterministic frames, returning their timings in order.
    pub fn step_frames(&mut self, count: usize) -> Result<Vec<PassTimings>, String> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.step_frame()?);
        }
        Ok(out)
    }

    /// Advances the app by an explicit virtual delta `dt` in seconds (finite, non-negative),
    /// settles pending work, renders synchronously, and returns [`PassTimings`].
    pub fn step_by(&mut self, dt: f64) -> Result<PassTimings, String> {
        if !dt.is_finite() || dt < 0.0 {
            return Err(bad_step_dt(dt));
        }
        if let Some(shutter) = self.active_shutter() {
            return self.step_by_shuttered(shutter, dt);
        }
        if !self.rendered_any {
            if dt <= 1e-12 {
                return self.execute_rendered_frame(0.0, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
            return self.execute_rendered_frame(dt, 1, dt, false);
        }
        let next_index = self.frame_index.saturating_add(1);
        let next_time = self.time_s + dt;
        self.execute_rendered_frame(dt, next_index, next_time, false)
    }

    /// Deterministically advances from the current frame to `target_frame` using fixed
    /// `1.0 / fps` steps, settling pending work and rendering `target_frame` synchronously.
    /// Returns an error if `target_frame` is earlier than the current frame.
    pub fn seek_to_frame(&mut self, target_frame: u64) -> Result<PassTimings, String> {
        if self.rendered_any && target_frame < self.frame_index {
            return Err(seek_back_frame(self.frame_index, target_frame));
        }
        let dt = 1.0 / self.config.fps;
        if let Some(shutter) = self.active_shutter() { return self.seek_to_frame_shuttered(shutter, target_frame); }
        if !self.rendered_any {
            if target_frame == 0 {
                return self.execute_rendered_frame(0.0, 0, 0.0, true);
            }
            self.step_intermediate(0.0, 0, 0.0, true)?;
        } else if target_frame == self.frame_index {
            return self.execute_rendered_frame(0.0, self.frame_index, self.time_s, false);
        }
        while self.frame_index + 1 < target_frame {
            let next_idx = self.frame_index + 1;
            self.step_intermediate(dt, next_idx, next_idx as f64 * dt, false)?;
        }
        self.execute_rendered_frame(dt, target_frame, target_frame as f64 * dt, false)
    }

    /// Deterministically advances from the current virtual time to `target_time_s` (seconds) in
    /// fixed `1.0 / fps` steps (plus any sub-frame remainder), settles pending work, and renders
    /// synchronously at `target_time_s`.
    /// Returns an error if `target_time_s` is non-finite, negative, or earlier than `self.time_s()`.
    pub fn seek_to_time(&mut self, target_time_s: f64) -> Result<PassTimings, String> {
        if !target_time_s.is_finite() || target_time_s < 0.0 {
            return Err(bad_seek_time(target_time_s));
        }
        if self.rendered_any && target_time_s + 1e-12 < self.time_s {
            return Err(seek_back_time(self.time_s, target_time_s));
        }
        if let Some(shutter) = self.active_shutter() { return self.seek_to_time_shuttered(shutter, target_time_s); }
        if !self.rendered_any && target_time_s <= 1e-12 {
            return self.execute_rendered_frame(0.0, 0, 0.0, true);
        }
        if self.rendered_any && (target_time_s - self.time_s).abs() <= 1e-12 {
            return self.execute_rendered_frame(0.0, self.frame_index, self.time_s, false);
        }
        if !self.rendered_any {
            self.step_intermediate(0.0, 0, 0.0, true)?;
        }
        let dt = 1.0 / self.config.fps;
        let delta = (target_time_s - self.time_s).max(0.0);
        let full_steps = ((delta / dt) + 1e-9).floor() as u64;
        let remainder = target_time_s - (self.time_s + full_steps as f64 * dt);
        let has_remainder = remainder > 1e-9;
        if full_steps == 0 {
            let next_idx = self.frame_index.saturating_add(1);
            return self.execute_rendered_frame(delta, next_idx, target_time_s, false);
        }
        let intermediate_steps = if has_remainder { full_steps } else { full_steps.saturating_sub(1) };
        for _ in 0..intermediate_steps {
            let next_idx = self.frame_index.saturating_add(1);
            let next_t = self.time_s + dt;
            self.step_intermediate(dt, next_idx, next_t, false)?;
        }
        let final_dt = if has_remainder { remainder } else { dt };
        let final_idx = self.frame_index.saturating_add(1);
        self.execute_rendered_frame(final_dt, final_idx, target_time_s, false)
    }

    /// Reads back the most recently stepped frame as uncompressed straight sRGB RGBA8 bytes
    /// (`RgbaFrame { width, height, bytes }`) without PNG or JPEG encoding overhead.
    pub fn read_rgba_buffer(&mut self) -> Result<RgbaFrame, String> {
        if let Some(frame) = self.read_shutter_rgba() { return Ok(frame); }
        let (format, premultiplied, width, height) =
            (self.target_format, self.alpha.is_none(), self.wp, self.hp);
        let raw = self.read_raw_target_bytes()?.to_vec();
        let bytes = decode_readback_to_srgb_rgba8(raw, format, premultiplied);
        Ok(RgbaFrame { width, height, bytes })
    }

    /// Reads back the most recently stepped frame as uncompressed linear-light RGBA `f32`
    /// channels alongside the raw GPU texture readback bytes.
    pub fn read_linear_rgba_buffer(&mut self) -> Result<LinearRgbaFrame, String> {
        if let Some(frame) = self.read_shutter_linear() { return Ok(frame); }
        let (format, width, height) = (self.target_format, self.wp, self.hp);
        let raw_bytes = self.read_raw_target_bytes()?.to_vec();
        let rgba = decode_raw_to_linear_f32(&raw_bytes, format);
        Ok(LinearRgbaFrame { width, height, rgba, raw_bytes, format })
    }

    /// Steps one deterministic frame and immediately reads back its raw RGBA8 buffer and timings.
    pub fn step_and_read_rgba(&mut self) -> Result<(RgbaFrame, PassTimings), String> {
        let timings = self.step_frame()?;
        let frame = self.read_rgba_buffer()?;
        Ok((frame, timings))
    }

    /// Resizes the logical viewport and reallocates the offscreen render target.
    pub fn resize(&mut self, size: (f32, f32), scale: f32) -> Result<(), String> {
        if !size.0.is_finite() || !size.1.is_finite() || size.0 <= 0.0 || size.1 <= 0.0
            || !scale.is_finite() || scale <= 0.0
        {
            return Err(bad_resize(size, scale));
        }
        self.config.scale = scale;
        self.size = size;
        self.rt.set_viewport(size, scale);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d;
        let (new_wp, new_hp) = clamped_dims_px(size, scale, max_dim);
        if (new_wp, new_hp) != (self.wp, self.hp) {
            if let Some(driver) = self.gpu_sink.as_mut()
                && let Err(err) = driver.finish_in_flight(&self.gpu.device)
            {
                self.sink_failed = true;
                return Err(err);
            }
            self.wp = new_wp;
            self.hp = new_hp;
            self.target = self.make_target(new_wp, new_hp);
            if self.alpha.is_some() {
                self.alpha = Some(AlphaSurface::new(&self.gpu.device, self.target_format, (new_wp, new_hp)));
            }
        }
        self.shutter_accum.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.target_has_readback_frame = false;
            self.cached_raw_readback = None;
        }
        Ok(())
    }

    /// Flushes and finalizes any attached [`App::gpu_frame_sink`] and [`App::frame_sink`] once
    /// stepping is complete, propagating any sink `finish()` error.
    ///
    /// Sinks are left untouched if zero frames were delivered or if an earlier sink callback
    /// returned an error. Dropping the stepper without calling `finish()` also finalizes
    /// unfinished sinks while discarding finish errors.
    pub fn finish(mut self) -> Result<(), String> {
        let failed = self.sink_failed;
        self.sink_failed = true;
        let gpu_sink = self.gpu_sink.take();
        let frame_sink = self.frame_sink.take();
        if failed {
            return Ok(());
        }
        if let Some(driver) = gpu_sink {
            driver.finish_all(&self.gpu.device)?;
        }
        if let Some(mut sink) = frame_sink
            && self.frame_sink_used
        {
            sink.finish()?;
        }
        Ok(())
    }

    /// Enables or disables accumulating every rendered frame's [`PassTimings`] into [`Self::timings_history`].
    pub fn set_record_history(&mut self, enabled: bool) { self.record_history = enabled; }
    /// Clears recorded [`Self::timings_history`].
    pub fn clear_timings_history(&mut self) { self.timings_history.clear(); }
    /// Returns the most recently rendered frame's [`PassTimings`], if any frame has been rendered.
    #[inline]
    pub fn last_timings(&self) -> Option<&PassTimings> { self.last_timings.as_ref() }
    /// Returns all accumulated [`PassTimings`] recorded while [`Self::set_record_history`] was on.
    #[inline]
    pub fn timings_history(&self) -> &[PassTimings] { &self.timings_history }

    /// Exports recorded [`Self::timings_history`] (or the single [`Self::last_timings`] entry if
    /// history recording is off) as a JSON array string.
    pub fn export_timings_json(&self) -> String {
        if !self.timings_history.is_empty() {
            PassTimings::export_series_json(&self.timings_history)
        } else if let Some(last) = self.last_timings.as_ref() {
            PassTimings::export_series_json(std::slice::from_ref(last))
        } else {
            "[]".to_owned()
        }
    }

    /// Current zero-based frame index.
    #[inline]
    pub const fn frame_index(&self) -> u64 { self.frame_index }
    /// Current virtual timeline timestamp in seconds.
    #[inline]
    pub const fn time_s(&self) -> f64 { self.time_s }
    /// Current physical pixel dimensions `(width, height)`.
    #[inline]
    pub const fn pixel_size(&self) -> (u32, u32) { (self.wp, self.hp) }
    /// Current logical viewport size in points `(width, height)`.
    #[inline]
    pub const fn logical_size(&self) -> (f32, f32) { self.size }
    /// Current device scale factor.
    #[inline]
    pub const fn scale(&self) -> f32 { self.config.scale }
    /// Configured virtual frame rate in frames per second.
    #[inline]
    pub const fn fps(&self) -> f64 { self.config.fps }
    /// Borrows the underlying [`Runtime<S>`].
    #[inline]
    pub fn runtime(&self) -> &Runtime<S> { &self.rt }
    /// Mutably borrows the underlying [`Runtime<S>`] (e.g. to inject input between stepped frames).
    #[inline]
    pub fn runtime_mut(&mut self) -> &mut Runtime<S> { &mut self.rt }
    /// Borrows the app's state `S`.
    #[inline]
    pub fn state(&self) -> &S { &self.rt.state }
    /// Mutably borrows the app's state `S`.
    #[inline]
    pub fn state_mut(&mut self) -> &mut S { &mut self.rt.state }
    /// Runs a state update closure with [`Tx`] against the underlying runtime.
    pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) { self.rt.update(f); }
    /// Borrows the shared [`Gpu`] device.
    #[inline]
    pub fn gpu(&self) -> &Arc<Gpu> { &self.gpu }
    /// Borrows the offscreen [`Renderer`].
    #[inline]
    pub fn renderer(&self) -> &Renderer { &self.renderer }

    #[inline]
    pub(super) fn capture_plan(&self) -> CapturePlan {
        resolve_stepper_capture_plan(
            self.gpu_sink.as_ref(),
            self.config.pixel_format,
            Some(self.rt.srgb_blend()),
        )
    }

    #[inline]
    pub(super) fn gpu_encode(&self) -> CaptureEncode {
        self.gpu_sink.as_ref().map_or(CaptureEncode::Native, GpuSinkDriver::encode)
    }

    #[inline]
    pub(super) fn has_hdr_gpu_encode(&self) -> bool {
        self.gpu_encode().is_hdr()
    }

    pub(super) fn make_target(&self, width: u32, height: u32) -> Offscreen {
        let has_gpu_sink = self.gpu_sink.is_some();
        let hdr_encode = self.has_hdr_gpu_encode();
        let shutter_active = self.active_shutter().is_some();
        let with_readback = !has_gpu_sink || self.frame_sink.is_some() || hdr_encode || shutter_active;
        make_headless_target_with_binding(
            &self.gpu.device,
            width,
            height,
            self.target_format,
            has_gpu_sink,
            with_readback,
            hdr_encode,
        )
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read_raw_target_bytes(&mut self) -> Result<&[u8], String> {
        if !self.rendered_any {
            return Err("no frame has been rendered yet; call step_frame() or seek_to_time() first".into());
        }
        if self.cached_raw_readback.is_none() {
            if !self.target_has_readback_frame || !self.target.has_readback() {
                return Err(
                    "CPU pixel readback is unavailable when rendering directly into a zero-readback GpuFrameSink without a companion FrameSink, HDR encode pass, or shutter"
                        .into(),
                );
            }
            if self.gpu.is_lost() {
                return Err("GPU device was lost before pixel readback".into());
            }
            let raw = self.target.read(&self.gpu.device);
            self.cached_raw_readback = Some(raw);
        }
        self.cached_raw_readback
            .as_deref()
            .ok_or_else(|| "missing cached readback buffer".into())
    }

    #[cfg(target_arch = "wasm32")]
    fn read_raw_target_bytes(&mut self) -> Result<&[u8], String> {
        Err("blocking GPU readback is unsupported on web".into())
    }
}

pub(super) fn resolve_stepper_capture_plan(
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
            render_format: wgpu::TextureFormat::Rgba16Float,
            sink_format: wgpu::TextureFormat::Rgba16Float,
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
#[cold] #[inline(never)]
fn bad_viewport(size: (f32, f32)) -> String {
    format!("headless stepper viewport size must be finite and positive, got ({}, {})", size.0, size.1)
}
#[cold] #[inline(never)]
fn bad_step_dt(dt: f64) -> String { format!("step_by dt must be finite and non-negative, got {dt}") }
#[cold] #[inline(never)]
fn seek_back_frame(from: u64, to: u64) -> String { format!("cannot seek backward from frame {from} to frame {to}") }
#[cold] #[inline(never)]
fn bad_seek_time(t: f64) -> String { format!("seek_to_time target must be finite and non-negative, got {t}") }
#[cold] #[inline(never)]
fn seek_back_time(from: f64, to: f64) -> String { format!("cannot seek backward from {from:.6}s to {to:.6}s") }
#[cold] #[inline(never)]
fn bad_resize(size: (f32, f32), scale: f32) -> String {
    format!("resize requires finite positive size and scale, got size={size:?}, scale={scale}")
}
