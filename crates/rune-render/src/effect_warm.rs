//! Background warming of the optional effect GPU pipelines an app names ([`PrewarmEffects`]).
//!
//! Isolated layers (`Rgba16Float` uber target and composites), `Blend::PlusLighter`, Gaussian
//! layer blur, and backdrop blur are otherwise compiled synchronously on the first frame that uses
//! them, a hitch of many frames on the UI thread while the driver compiles. On native targets,
//! once a renderer's first frame is done and its window rests, `EffectWarm` compiles the named,
//! still-unbuilt effect pipelines on one low-priority worker thread from cloned `wgpu` handles
//! inside error scopes, and hands each one over as soon as it is built, held aside until first
//! use. A frame that needs an effect earlier takes it if built, builds it itself if the worker
//! has not begun it (the worker then skips it), and waits for the rest of the build if the
//! worker is in the middle of it (`pace`): no pipeline is compiled twice.
//!
//! Holding the warmed `Rgba16Float` uber pipeline inside `EffectWarm` (rather than inserting
//! `Rgba16Float` into `Renderer::extra` ahead of time) ensures glass-only frames never allocate
//! an extra window-sized `Rgba16Float` backdrop texture.

pub mod hooks;
#[cfg(not(target_arch = "wasm32"))]
pub mod pace;
pub mod set;
pub mod worker;

pub use hooks::{register_effect_warm, register_for_effects};
#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::effect_warm_registered;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

#[cfg(not(target_arch = "wasm32"))]
use rune_core::machine::Effects;

pub use set::PrewarmEffects;

use super::{Blend, Renderer, backdrop_blur, breaker, layer_blur, layers};
#[cfg(not(target_arch = "wasm32"))]
use super::{BlendMode, dxbc};

/// Warmed pipelines for isolated layers (`breaker::Feature::Isolation`).
#[cfg(not(target_arch = "wasm32"))]
pub struct WarmedIsolation {
    /// Uber pipeline targeting `Renderer::layer_format()`.
    pub target: rune_gpu::RenderPipeline,
    /// Layer composite pipelines using the `"vs"` vertex entry; empty when `vertex_entry == "vs"`
    /// because the renderer clones its main / `extra` pipelines instead of compiling duplicates.
    pub composites: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
}

/// Pipelines the background worker has handed over so far, held aside until first use. The
/// worker sends each primary effect immediately, then optional secondary passes separately so
/// `warmed_for` never stalls an ordinary opacity or blur frame on affine/mask/scroll-fade compiles.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct WarmedEffects {
    /// Primary effects the worker has answered for, built or failed.
    pub reported: PrewarmEffects,
    pub isolation: Option<Result<WarmedIsolation, String>>,
    pub plus_lighter: Option<Result<(rune_gpu::RenderPipeline, rune_gpu::RenderPipeline), String>>,
    pub layer_blur: Option<Result<layer_blur::Pipeline, String>>,
    pub backdrop_blur: Option<backdrop_blur::WarmedBackdropBlur>,
    /// Optional secondary pipelines built after primary `ISOLATION` / `LAYER_BLUR` are published.
    pub affine: Option<layers::affine::AffinePipelines>,
    pub mask: Option<layers::mask::MaskPipelines>,
    pub scroll_fade_blur: Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines>,
    pub blur_atlas: Option<layers::blur_atlas::BlurAtlasPipelines>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub refused: Option<breaker::Feature>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WarmedEffects {
    pub fn is_empty(&self) -> bool {
        self.isolation.is_none()
            && self.plus_lighter.is_none()
            && self.layer_blur.is_none()
            && self.backdrop_blur.is_none()
            && self.affine.is_none()
            && self.mask.is_none()
            && self.scroll_fade_blur.is_none()
            && self.blur_atlas.is_none()
    }

    /// Takes in what the worker handed over for one more effect or secondary pass.
    pub(crate) fn merge(&mut self, part: WarmedEffects) {
        self.reported |= part.reported;
        if part.isolation.is_some() { self.isolation = part.isolation; }
        if part.plus_lighter.is_some() { self.plus_lighter = part.plus_lighter; }
        if part.layer_blur.is_some() { self.layer_blur = part.layer_blur; }
        if part.backdrop_blur.is_some() { self.backdrop_blur = part.backdrop_blur; }
        if part.affine.is_some() { self.affine = part.affine; }
        if part.mask.is_some() { self.mask = part.mask; }
        if part.scroll_fade_blur.is_some() { self.scroll_fade_blur = part.scroll_fade_blur; }
        if part.blur_atlas.is_some() { self.blur_atlas = part.blur_atlas; }
        #[cfg(any(test, feature = "test-hooks"))]
        if part.refused.is_some() { self.refused = part.refused; }
    }

    /// Drops what the renderer built itself meanwhile.
    pub(crate) fn prune(&mut self, built: PrewarmEffects, blur_atlas: bool) {
        if built.contains(PrewarmEffects::ISOLATION) { self.isolation = None; }
        if built.contains(PrewarmEffects::PLUS_LIGHTER) { self.plus_lighter = None; }
        if built.contains(PrewarmEffects::LAYER_BLUR) { self.layer_blur = None; }
        if built.contains(PrewarmEffects::BACKDROP_BLUR) { self.backdrop_blur = None; }
        if built.contains(PrewarmEffects::AFFINE) { self.affine = None; }
        if built.contains(PrewarmEffects::MASK) { self.mask = None; }
        if built.contains(PrewarmEffects::SCROLL_FADE_BLUR) { self.scroll_fade_blur = None; }
        if blur_atlas { self.blur_atlas = None; }
    }
}

/// The effect a breaker feature's pipelines belong to.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn effect_of(feature: breaker::Feature) -> PrewarmEffects {
    match feature {
        breaker::Feature::Isolation => PrewarmEffects::ISOLATION,
        breaker::Feature::PlusLighter => PrewarmEffects::PLUS_LIGHTER,
        breaker::Feature::LayerBlur => PrewarmEffects::LAYER_BLUR,
    }
}

/// Explicit lifecycle state of post-first-frame effect pipeline warming.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub enum State<W = WarmedEffects, H = JoinHandle<()>> {
    /// Not started for the current shader (before the first frame finishes, or after a
    /// Classic -> Windfoil shader swap).
    #[default]
    Idle,
    /// One background worker waits for the window to rest, then compiles the named, unbuilt
    /// effect pipelines for the current shader, handing each over as it is built.
    Warming {
        cancel: Arc<AtomicBool>,
        receiver: mpsc::Receiver<W>,
        thread: H,
    },
    /// Worker finished; unharvested pipelines sit here until their feature is first used.
    Ready(W),
    /// All warmed pipelines were harvested (or warming was not needed / abandoned for this shader).
    Consumed,
}

/// Inputs to [`step`].
#[cfg(not(target_arch = "wasm32"))]
pub enum Event<W = WarmedEffects, H = JoinHandle<()>> {
    /// The first frame (or first frame after a shader swap) finished.
    FirstFrameFinished { has_work: bool },
    /// The background worker thread started.
    WorkerSpawned {
        cancel: Arc<AtomicBool>,
        receiver: mpsc::Receiver<W>,
        thread: H,
    },
    /// Spawning the background worker failed.
    SpawnFailed,
    /// The background worker ended: everything it handed over (or nothing).
    WorkerFinished(Option<W>),
    /// Every item in `State::Ready` has been harvested or pruned.
    AllConsumed,
    /// The uber shader changed (Classic -> Windfoil): cancel any in-flight worker, drop stale
    /// pipelines, and return to `Idle`.
    ShaderChanged,
    /// The renderer is dropping: cancel and join any active worker before GPU handles drop.
    Shutdown,
}

/// Side effects returned by [`step`] for [`EffectWarm`] to execute.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, PartialEq, Eq)]
pub enum Effect<H = JoinHandle<()>> {
    /// Spawn the background warming worker and report `WorkerSpawned` or `SpawnFailed`.
    SpawnWorker,
    /// Retain `H` to reap non-blockingly once finished (and join on `Drop`).
    Drain(H),
    /// Join `H` immediately (used only during `Shutdown` / `Drop`).
    JoinNow(H),
}

/// One-shot per-shader lifecycle for dropping retained `wgpu::ShaderModule`s (and DX12 HAL
/// `shader_cache` COM blobs) immediately after startup `pinned` + `effect_warm` settle.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartupShaderDrop {
    /// Startup warming has not yet settled for the current shader.
    #[default]
    Pending,
    /// Startup shader modules were already dropped for the current shader.
    Dropped,
}

/// Events driving [`StartupShaderDrop`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupShaderDropEvent {
    /// Both `pinned` and `effect_warm` have settled (`Ready` or `Consumed`).
    Settled,
    /// The active uber shader or warming plan changed; re-arm for the next settled state.
    ShaderChanged,
}

/// Effect returned by [`StartupShaderDrop::step`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupShaderDropEffect {
    None,
    DropShaderModules,
}

#[cfg(not(target_arch = "wasm32"))]
impl StartupShaderDrop {
    pub fn step(&mut self, event: StartupShaderDropEvent) -> StartupShaderDropEffect {
        match (*self, event) {
            (Self::Pending, StartupShaderDropEvent::Settled) => {
                *self = Self::Dropped;
                StartupShaderDropEffect::DropShaderModules
            }
            (Self::Dropped, StartupShaderDropEvent::Settled) => StartupShaderDropEffect::None,
            (_, StartupShaderDropEvent::ShaderChanged) => {
                *self = Self::Pending;
                StartupShaderDropEffect::None
            }
        }
    }
}

/// Pure state transition for [`EffectWarm`].
#[cfg(not(target_arch = "wasm32"))]
pub fn step<W, H>(state: &mut State<W, H>, event: Event<W, H>) -> Effects<Effect<H>> {
    match event {
        Event::FirstFrameFinished { has_work } => match state {
            State::Idle if has_work => Effects::one(Effect::SpawnWorker),
            State::Idle => {
                *state = State::Consumed;
                Effects::none()
            }
            State::Warming { .. } | State::Ready(_) | State::Consumed => Effects::none(),
        },
        Event::WorkerSpawned { cancel, receiver, thread } => match state {
            State::Idle => {
                *state = State::Warming { cancel, receiver, thread };
                Effects::none()
            }
            State::Warming { .. } | State::Ready(_) | State::Consumed => {
                cancel.store(true, Ordering::Release);
                Effects::one(Effect::Drain(thread))
            }
        },
        Event::SpawnFailed => {
            if matches!(state, State::Idle) {
                *state = State::Consumed;
            }
            Effects::none()
        }
        Event::WorkerFinished(result) => {
            if !matches!(state, State::Warming { .. }) {
                return Effects::none();
            }
            let next = match result {
                Some(warmed) => State::Ready(warmed),
                None => State::Consumed,
            };
            let State::Warming { thread, .. } = std::mem::replace(state, next) else { unreachable!() };
            Effects::one(Effect::Drain(thread))
        }
        Event::AllConsumed => {
            if matches!(state, State::Ready(_)) {
                *state = State::Consumed;
            }
            Effects::none()
        }
        Event::ShaderChanged => match std::mem::replace(state, State::Idle) {
            State::Idle | State::Ready(_) | State::Consumed => Effects::none(),
            State::Warming { cancel, thread, .. } => {
                cancel.store(true, Ordering::Release);
                Effects::one(Effect::Drain(thread))
            }
        },
        Event::Shutdown => match std::mem::replace(state, State::Consumed) {
            State::Warming { cancel, thread, .. } => {
                cancel.store(true, Ordering::Release);
                Effects::one(Effect::JoinNow(thread))
            }
            State::Idle | State::Ready(_) | State::Consumed => Effects::none(),
        },
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct WarmJob {
    pub device: rune_gpu::Device,
    pub layout: rune_gpu::PipelineLayout,
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub shader: Option<dxbc::Shaders>,
    pub uber_key: super::pipelines::cache::UberKey,
    pub format: rune_gpu::TextureFormat,
    pub layer_format: rune_gpu::TextureFormat,
    pub vertex_entry: &'static str,
    /// The named effects still unbuilt when the worker starts.
    pub plan: PrewarmEffects,
    pub cancel: Arc<AtomicBool>,
    pub link: Arc<pace::Link>,
    /// How long the window must rest before the worker compiles, and the longest it waits.
    pub rest: (std::time::Duration, std::time::Duration),
    pub sender: mpsc::Sender<WarmedEffects>,
    pub timing: Arc<Mutex<Option<(f64, f64)>>>,
    pub observer_id: Option<u64>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub refuse: Option<breaker::Feature>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_step: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_build: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Owner of background effect-pipeline warming on [`Renderer`].
///
/// Drains any active or cancelled worker threads on [`Drop`] so no background thread outlives
/// the renderer or holds GPU handles across shutdown.
#[cfg(not(target_arch = "wasm32"))]
pub struct EffectWarm {
    /// The effects the app named (`Renderer::set_prewarm_effects`).
    pub wanted: PrewarmEffects,
    pub state: State,
    /// One-shot post-startup shader-module drop state, reset on `Event::ShaderChanged`.
    pub startup_shader_drop: StartupShaderDrop,
    /// `State::Warming` only: what the worker has handed over so far.
    pub partial: WarmedEffects,
    /// `State::Warming` only: what the frames and that worker share.
    pub link: Option<Arc<pace::Link>>,
    /// How long the window must rest before a worker compiles, and the longest it waits
    /// (`pace::QUIET`, `pace::LIMIT`; tests start with no wait).
    pub rest: (std::time::Duration, std::time::Duration),
    /// Finished or cancelled workers kept so `Drop` joins every spawned thread without blocking
    /// the UI thread during rendering or shader swaps.
    pub draining: Vec<JoinHandle<()>>,
    /// Last worker run's `(wall_ms, cpu_ms)` of compiling (the rest before it left out), read by
    /// hidden perf benchmarks.
    pub timing: Arc<Mutex<Option<(f64, f64)>>>,
    /// Test-only hook invoked on the worker before each build step, while a frame can still
    /// claim the effect (for deterministic fallback and cancellation tests).
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_step: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test-only hook invoked on the worker once it has begun an effect, before it builds it
    /// (for a frame that meets the worker mid-build).
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_build: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test-only hook invoked on the frame's thread as it begins to wait for an effect the
    /// worker is in the middle of.
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_wait: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for EffectWarm {
    fn default() -> Self {
        Self {
            wanted: PrewarmEffects::NONE,
            state: State::default(),
            startup_shader_drop: StartupShaderDrop::default(),
            partial: WarmedEffects::default(),
            link: None,
            rest: (if cfg!(test) { std::time::Duration::ZERO } else { pace::QUIET }, pace::LIMIT),
            draining: Vec::new(),
            timing: Arc::new(Mutex::new(None)),
            #[cfg(any(test, feature = "test-hooks"))]
            on_step: None,
            #[cfg(any(test, feature = "test-hooks"))]
            on_build: None,
            #[cfg(any(test, feature = "test-hooks"))]
            on_wait: None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for EffectWarm {
    fn drop(&mut self) {
        if matches!(self.state, State::Idle | State::Consumed) && self.draining.is_empty() {
            return;
        }
        if let Some(h) = hooks::get() {
            (h.drop_active)(self);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl EffectWarm {
    /// Non-blockingly reaps any worker handles that have already finished.
    fn reap_finished(&mut self) {
        let mut i = 0;
        while i < self.draining.len() {
            if self.draining[i].is_finished() {
                let handle = self.draining.swap_remove(i);
                handle.join().ok();
            } else {
                i += 1;
            }
        }
    }

    fn apply_effects(&mut self, effects: Effects<Effect>) -> bool {
        let mut spawn = false;
        for effect in effects {
            match effect {
                Effect::SpawnWorker => spawn = true,
                Effect::Drain(thread) => {
                    // Wakes a cancelled worker that still waits for the window to rest.
                    thread.thread().unpark();
                    self.draining.push(thread);
                }
                Effect::JoinNow(thread) => {
                    thread.thread().unpark();
                    thread.join().ok();
                }
            }
        }
        if !matches!(self.state, State::Warming { .. }) {
            self.partial = WarmedEffects::default();
            self.link = None;
        }
        self.reap_finished();
        spawn
    }

    pub(crate) fn drop_active_impl(&mut self) {
        for effect in step(&mut self.state, Event::Shutdown) {
            match effect {
                Effect::JoinNow(thread) | Effect::Drain(thread) => {
                    // A worker still waiting for the window to rest ends at once; one inside the
                    // driver ends after the pipeline it is compiling.
                    thread.thread().unpark();
                    thread.join().ok();
                }
                Effect::SpawnWorker => {}
            }
        }
        for thread in self.draining.drain(..) {
            thread.join().ok();
        }
    }

    pub fn set_wanted(&mut self, wanted: PrewarmEffects) {
        if self.wanted == wanted { return; }
        self.wanted = wanted;
        // Cancel any in-flight worker and drop unharvested pipelines without blocking the UI
        // thread; the next finished frame plans again from the new set.
        self.shader_changed();
    }

    #[inline]
    pub fn shader_changed(&mut self) {
        self.startup_shader_drop.step(StartupShaderDropEvent::ShaderChanged);
        if matches!(self.state, State::Idle) && self.draining.is_empty() {
            return;
        }
        if let Some(h) = hooks::get() {
            (h.shader_changed)(self);
        } else {
            self.state = State::Idle;
        }
    }

    pub(crate) fn shader_changed_impl(&mut self) {
        let effects = step(&mut self.state, Event::ShaderChanged);
        self.apply_effects(effects);
    }

    pub fn step_startup_shader_drop(&mut self, event: StartupShaderDropEvent) -> StartupShaderDropEffect {
        self.startup_shader_drop.step(event)
    }

    /// The worker ended: everything it handed over becomes `Ready`.
    fn worker_ended(&mut self) {
        let warmed = std::mem::take(&mut self.partial);
        let effects = step(&mut self.state, Event::WorkerFinished(Some(warmed)));
        self.apply_effects(effects);
        self.finish_if_empty();
    }

    /// Takes in, without blocking, what an in-flight worker has handed over, and transitions
    /// `Warming -> Ready` once it has ended.
    fn poll(&mut self) {
        self.reap_finished();
        let State::Warming { receiver, .. } = &self.state else { return };
        let ended = loop {
            match receiver.try_recv() {
                Ok(part) => self.partial.merge(part),
                Err(mpsc::TryRecvError::Empty) => break false,
                Err(mpsc::TryRecvError::Disconnected) => break true,
            }
        };
        if ended { self.worker_ended(); }
    }

    /// The warmed pipelines a frame that needs `effect` now may take it from, if the worker
    /// built it or is building it. `None` leaves the frame to build it itself: the worker never
    /// planned it, or had not begun it and now skips it.
    ///
    /// Blocks only while the worker is in the middle of `effect`, for the rest of that build
    /// and with the frame's priority lent to the worker, since building it a second time here
    /// would take at least as long.
    fn warmed_for(&mut self, effect: PrewarmEffects) -> Option<&mut WarmedEffects> {
        self.poll();
        if let State::Warming { receiver, thread, .. } = &self.state
            && !self.partial.reported.contains(effect)
        {
            if !self.link.as_ref().is_some_and(|link| link.begun_or_claim(effect)) { return None; }
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(hook) = &self.on_wait { hook(); }
            let ended = {
                let _lift = pace::lift(thread);
                loop {
                    match receiver.recv() {
                        Ok(part) => self.partial.merge(part),
                        Err(_) => break true,
                    }
                    if self.partial.reported.contains(effect) { break false; }
                }
            };
            if ended { self.worker_ended(); }
        }
        match &mut self.state {
            State::Warming { .. } => Some(&mut self.partial),
            State::Ready(warmed) => Some(warmed),
            State::Idle | State::Consumed => None,
        }
    }

    /// Non-claiming peek into already-delivered warmed effects without blocking or claiming an
    /// unstarted effect away from the background worker.
    fn peek_warmed(&mut self) -> Option<&mut WarmedEffects> {
        self.poll();
        match &mut self.state {
            State::Warming { .. } => Some(&mut self.partial),
            State::Ready(warmed) => Some(warmed),
            State::Idle | State::Consumed => None,
        }
    }

    fn finish_if_empty(&mut self) {
        if matches!(&self.state, State::Ready(w) if w.is_empty()) {
            let _ = step(&mut self.state, Event::AllConsumed);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_warming(&self) -> bool {
        matches!(self.state, State::Warming { .. })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_consumed(&self) -> bool {
        matches!(self.state, State::Consumed)
    }

    /// Blocks until an in-flight worker finishes (tests and hidden perf benchmarks only).
    pub fn wait(&mut self) {
        let State::Warming { receiver, .. } = &self.state else { return };
        while let Ok(part) = receiver.recv() {
            self.partial.merge(part);
        }
        self.worker_ended();
        for handle in self.draining.drain(..) {
            handle.join().ok();
        }
    }
}

/// Default optional effect pipelines warmed asynchronously on browser WebGPU (`Isolation`,
/// `BackdropBlur`, and `LayerBlur` + `BlurAtlas`) so Frame-1 fades, blurs, and popovers hit
/// `DevicePipelineCache` instead of stalling the browser main thread synchronously.
pub const WEB_ASYNC_DEFAULT: PrewarmEffects = PrewarmEffects::ISOLATION
    .with(PrewarmEffects::BACKDROP_BLUR)
    .with(PrewarmEffects::LAYER_BLUR);

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct EffectWarm {
    pub wanted: PrewarmEffects,
}

#[cfg(target_arch = "wasm32")]
impl EffectWarm {
    pub fn set_wanted(&mut self, wanted: PrewarmEffects) {
        self.wanted = wanted;
    }

    pub fn shader_changed(&mut self) {}
}

impl Renderer {
    /// Returns the optional effect pipelines to warm asynchronously on browser WebGPU.
    #[doc(hidden)]
    pub fn web_async_prewarm_effects(&self) -> PrewarmEffects {
        self.effect_warm.wanted.with(WEB_ASYNC_DEFAULT)
    }

    /// Builds (and caches in `DevicePipelineCache` unless bypassed via `without_pipeline_cache`)
    /// the named optional effect pipelines (`ISOLATION`, `PLUS_LIGHTER`, `BACKDROP_BLUR`,
    /// `LAYER_BLUR`) so browser WebGPU async warming can pre-compile them off the main thread.
    #[doc(hidden)]
    pub fn prewarm_effect_pipelines_for_cache(
        &mut self,
        device: &rune_gpu::Device,
        effects: PrewarmEffects,
    ) {
        use crate::pipelines::cache;
        let layer_fmt = self.layer_format();
        let device_cache = cache::for_device(device);
        if effects.contains(PrewarmEffects::ISOLATION)
            || effects.contains(PrewarmEffects::PLUS_LIGHTER)
        {
            let mut shader = self.shader.clone();
            let mut ensure_uber = |fmt: rune_gpu::TextureFormat, entry: &'static str, blend: Blend| {
                let key = cache::UberPipelineKey {
                    uber: self.uber_key,
                    format: fmt,
                    vertex_entry: entry,
                    blend,
                };
                if device_cache
                    .as_ref()
                    .and_then(|c| c.get_uber_pipeline(key))
                    .is_some()
                {
                    return;
                }
                let (pipe, rebuilt) = Self::build_uber_pipeline_lazy(
                    device,
                    self.uber_key,
                    &self.layout,
                    &mut shader,
                    fmt,
                    entry,
                    blend,
                );
                if rebuilt
                    && let Some(s) = &shader
                    && let Some(c) = &device_cache
                {
                    c.set_uber_shader(self.uber_key, s.clone());
                }
                if let Some(c) = &device_cache {
                    c.put_uber_pipeline(key, pipe);
                }
            };
            if effects.contains(PrewarmEffects::ISOLATION) {
                if layer_fmt != self.format {
                    ensure_uber(layer_fmt, self.vertex_entry, Blend::SourceOver);
                }
                if self.vertex_entry != "vs" {
                    ensure_uber(self.format, "vs", Blend::SourceOver);
                    if layer_fmt != self.format {
                        ensure_uber(layer_fmt, "vs", Blend::SourceOver);
                    }
                }
            }
            if effects.contains(PrewarmEffects::PLUS_LIGHTER) {
                ensure_uber(layer_fmt, self.vertex_entry, Blend::PlusLighter);
                if self.vertex_entry != "vs" {
                    ensure_uber(layer_fmt, "vs", Blend::PlusLighter);
                }
            }
            if self.shader.is_none() && shader.is_some() {
                self.shader = shader;
            }
        }
        if effects.contains(PrewarmEffects::BACKDROP_BLUR) {
            backdrop_blur::register_backdrop_blur();
            if let Some(h) = backdrop_blur::hooks::get() {
                (h.prewarm_backdrop_blur_for_cache)(self, device);
            }
        }
        if effects.contains(PrewarmEffects::LAYER_BLUR) {
            layers::register_layer_effects();
            if let Some(h) = layers::hooks::get() {
                (h.prewarm_layer_blur_for_cache)(self, device);
            }
        }
    }

    pub(crate) fn prewarm_backdrop_blur_for_cache_impl(&mut self, device: &rune_gpu::Device) {
        let layer_fmt = self.layer_format();
        let mut blur = backdrop_blur::WarmedBackdropBlur::new(
            device,
            &self.bind_layout,
            self.uber_key,
            layer_fmt,
        );
        blur.ensure_composite(device, self.format);
        if layer_fmt != self.format {
            blur.ensure_composite(device, layer_fmt);
        }
        blur.drop_shader_module();
    }

    pub(crate) fn prewarm_layer_blur_for_cache_impl(&mut self, device: &rune_gpu::Device) {
        let layer_fmt = self.layer_format();
        let _ = layer_blur::Pipeline::new(device, layer_fmt);
    }

    /// Builds `BlurAtlasPipelines` for this renderer's layer and surface formats; when `install`
    /// is true (Pass-2 replay), attaches them directly onto `self.layers.blur_atlas.pipelines`
    /// so the first blurred frame skips synchronous compilation.
    #[doc(hidden)]
    #[inline]
    pub fn prewarm_blur_atlas_for_cache(&mut self, device: &rune_gpu::Device, install: bool) {
        layers::register_layer_effects();
        if let Some(h) = layers::hooks::get() {
            (h.prewarm_blur_atlas_for_cache)(self, device, install);
        }
    }

    pub(crate) fn prewarm_blur_atlas_for_cache_impl(&mut self, device: &rune_gpu::Device, install: bool) {
        let layer_fmt = self.layer_format();
        let mut ba = layers::blur_atlas::BlurAtlasPipelines::new(device, &self.bind_layout);
        ba.ensure_blur(device, layer_fmt);
        ba.ensure_for_format(device, self.format);
        if layer_fmt != self.format {
            ba.ensure_for_format(device, layer_fmt);
        }
        ba.drop_shader_modules();
        if install && self.layers.blur_atlas.pipelines.is_none() {
            self.layers.blur_atlas.pipelines = Some(ba);
        }
    }

    /// Warms only backdrop-blur (and optionally colour-matrix filter) pipelines into the device
    /// pipeline cache without allocating `Backdrop` copy or `Pyramid` textures, for handover
    /// `warm_frame`.
    #[doc(hidden)]
    #[inline]
    pub fn warm_backdrop_blur_pipelines(&mut self, device: &rune_gpu::Device, include_filter: bool) {
        if let Some(h) = backdrop_blur::hooks::get() {
            (h.warm_backdrop_blur_pipelines)(self, device, include_filter);
        } else {
            debug_assert!(
                false,
                "warm_backdrop_blur_pipelines called without BACKDROP_BLUR_HOOK registered"
            );
        }
    }

    pub(crate) fn warm_backdrop_blur_pipelines_impl(&mut self, device: &rune_gpu::Device, include_filter: bool) {
        let layer_fmt = self.layer_format();
        let mut blur = backdrop_blur::WarmedBackdropBlur::new(
            device,
            &self.bind_layout,
            self.uber_key,
            layer_fmt,
        );
        blur.ensure_composite(device, self.format);
        if layer_fmt != self.format {
            blur.ensure_composite(device, layer_fmt);
        }
        for (fmt, _) in &self.extra {
            blur.ensure_composite(device, *fmt);
        }
        blur.drop_shader_module();
        if include_filter {
            let mut formats = Vec::with_capacity(2 + self.extra.len());
            formats.push(self.format);
            formats.push(layer_fmt);
            for (fmt, _) in &self.extra {
                formats.push(*fmt);
            }
            backdrop_blur::filter::BackdropFilterGpu::warm_pipelines(
                device,
                &self.bind_layout,
                self.uber_key,
                &formats,
            );
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "effect_warm/startup_drop_tests.rs"]
mod startup_drop_tests;
