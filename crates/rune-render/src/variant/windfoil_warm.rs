//! Off-thread Windfoil uber + `FillPass` warming coordinator for Android cold launch and
//! zero-invalidation atlas adoption when glyph atlas pages already carry `RENDER_ATTACHMENT`.

use super::{Atlas, Event, Renderer};
#[cfg(any(target_os = "android", test))]
use super::{Uber, register_windfoil_render};
use crate::{ATLAS_PAGE0_START_ROWS, ATLAS_SIZE, ATLAS_START_ROWS};

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

#[cfg(not(target_arch = "wasm32"))]
use crate::pipelines::cache::{self, DevicePipelineCache};

/// Whether newly allocated glyph atlas pages should include `TextureUsages::RENDER_ATTACHMENT`.
///
/// Android starts Frame 1 on `Classic` and upgrades to `Windfoil` after Frame 1 presents;
/// pre-enabling `RENDER_ATTACHMENT` on Frame-1 Android `R8Unorm` pages lets the upgrade reuse
/// every already-uploaded glyph texel with zero `atlas.invalidate()` or visual pop.
#[inline]
pub(crate) const fn atlas_needs_render_attachment(is_windfoil: bool) -> bool {
    cfg!(target_os = "android") || is_windfoil
}

/// Returns `true` when a glyph atlas page texture must be recreated before Windfoil `FillPass`
/// can render into it (`RENDER_ATTACHMENT` missing).
#[inline]
pub(crate) fn atlas_needs_replacement(usage: rune_gpu::TextureUsages) -> bool {
    !usage.contains(rune_gpu::TextureUsages::RENDER_ATTACHMENT)
}

/// Adopts Windfoil on `renderer`, preserving existing `self.atlas` and `self.atlas_pages`
/// textures (and avoiding `atlas.invalidate()`) whenever their usage already includes
/// `TextureUsages::RENDER_ATTACHMENT`.
pub(crate) fn adopt_windfoil_preserving_atlas(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    atlas: &mut Atlas,
) -> (bool, bool, bool) {
    if !renderer.select_without_rebind(device, Event::OutlinesWanted) {
        return (false, false, false);
    }
    let mut glyph_dropped_or_replaced = false;
    let mut atlas_changed = false;
    if renderer.atlas_pages.len() > atlas.pages.len() {
        renderer.atlas_pages.truncate(atlas.pages.len());
        renderer.uploads.atlas_external_rows.truncate(1 + atlas.pages.len());
        renderer.layers.truncate_glyph_versions(atlas.pages.len());
        glyph_dropped_or_replaced = true;
        atlas_changed = true;
    }
    let page_height = |page: usize, cur: u32, ext: u32| {
        let min_rows = if page == 0 { ATLAS_PAGE0_START_ROWS } else { ATLAS_START_ROWS };
        let rows = atlas.page_rows(page);
        if rows == 0 && ext == 0 {
            min_rows
        } else {
            cur.max(rows.next_power_of_two().clamp(min_rows, ATLAS_SIZE))
        }
    };
    let mut replaced_any = false;
    if atlas_needs_replacement(renderer.atlas.usage()) {
        let h0 = page_height(0, renderer.atlas.height(), renderer.uploads.external_atlas_rows(0));
        renderer.atlas = Renderer::atlas_texture(device, true, h0).into();
        replaced_any = true;
    }
    for (i, page) in renderer.atlas_pages.iter_mut().enumerate() {
        if atlas_needs_replacement(page.0.usage()) {
            let hi = page_height(i + 1, page.0.height(), renderer.uploads.external_atlas_rows(i + 1));
            page.0 = Renderer::atlas_texture(device, true, hi).into();
            replaced_any = true;
            glyph_dropped_or_replaced = true;
        }
    }
    if replaced_any {
        renderer.uploads.atlas_page_epochs.clear();
    }
    renderer.layers.bump_all_glyph_versions(renderer.atlas_pages.len());
    renderer.rebind_all(device);
    if replaced_any {
        atlas.invalidate();
    }
    (true, glyph_dropped_or_replaced, atlas_changed)
}

/// Lifecycle phase of per-device background Windfoil uber + `FillPass` warming.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindfoilWarmPhase {
    #[default]
    Idle,
    Warming,
    Ready,
    Failed,
    Shutdown,
}

/// Inputs driving [`step_windfoil_warm`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindfoilWarmEvent {
    FirstFrameFinished { already_cached: bool },
    WorkerFinished { published: bool },
    Shutdown,
}

/// Side effect returned by [`step_windfoil_warm`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindfoilWarmAction {
    None,
    SpawnWorker,
}

/// Pure state transition for [`WindfoilWarmCoordinator`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn step_windfoil_warm(
    phase: &mut WindfoilWarmPhase,
    event: WindfoilWarmEvent,
) -> WindfoilWarmAction {
    match (*phase, event) {
        (WindfoilWarmPhase::Idle, WindfoilWarmEvent::FirstFrameFinished { already_cached: true }) => {
            *phase = WindfoilWarmPhase::Ready;
            WindfoilWarmAction::None
        }
        (WindfoilWarmPhase::Idle, WindfoilWarmEvent::FirstFrameFinished { already_cached: false }) => {
            *phase = WindfoilWarmPhase::Warming;
            WindfoilWarmAction::SpawnWorker
        }
        (WindfoilWarmPhase::Warming, WindfoilWarmEvent::WorkerFinished { published: true }) => {
            *phase = WindfoilWarmPhase::Ready;
            WindfoilWarmAction::None
        }
        (WindfoilWarmPhase::Warming, WindfoilWarmEvent::WorkerFinished { published: false }) => {
            *phase = WindfoilWarmPhase::Failed;
            WindfoilWarmAction::None
        }
        (_, WindfoilWarmEvent::Shutdown) => {
            *phase = WindfoilWarmPhase::Shutdown;
            WindfoilWarmAction::None
        }
        _ => WindfoilWarmAction::None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct CoordState {
    phase: WindfoilWarmPhase,
    cancel: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    spawning: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct CoordInner {
    state: Mutex<CoordState>,
    cv: Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
struct WorkerFinishGuard {
    inner: Arc<CoordInner>,
    armed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WorkerFinishGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.cancel = None;
            step_windfoil_warm(&mut st.phase, WindfoilWarmEvent::WorkerFinished { published: false });
            self.inner.cv.notify_all();
        }
    }
}

/// Per-device single-flight coordinator that compiles `UberKey::Windfoil` and chains
/// `FillPass` warmup off the UI thread after Frame 1 submits on Android hardware Vulkan.
///
/// Owned by [`DevicePipelineCache`] and joined on `Drop` ahead of `wgpu::Device`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct WindfoilWarmCoordinator {
    inner: Arc<CoordInner>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindfoilWarmCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(CoordInner {
                state: Mutex::new(CoordState::default()),
                cv: Condvar::new(),
            }),
        }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn phase(&self) -> WindfoilWarmPhase {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).phase
    }

    pub(crate) fn mark_shutdown(&self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        step_windfoil_warm(&mut st.phase, WindfoilWarmEvent::Shutdown);
        if let Some(cancel) = &st.cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(worker) = &st.worker {
            worker.thread().unpark();
        }
        self.inner.cv.notify_all();
    }

    pub(crate) fn shutdown_and_join(&self) {
        self.mark_shutdown();
        let cur_tid = std::thread::current().id();
        loop {
            let handle = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                while st.spawning {
                    st = self.inner.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                match st.worker.take() {
                    Some(h) if h.thread().id() == cur_tid => {
                        drop(h);
                        continue;
                    }
                    Some(h) => Some(h),
                    None => None,
                }
            };
            match handle {
                Some(h) => {
                    h.thread().unpark();
                    h.join().ok();
                }
                None => return,
            }
        }
    }

    /// Submits one-shot background work if still `Idle`, deduplicating concurrent callers and
    /// transitioning immediately to `Ready` when `already_cached` is true.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn submit_work(
        &self,
        already_cached: bool,
        work: impl FnOnce(&Arc<AtomicBool>) -> bool + Send + 'static,
    ) -> bool {
        let cancel = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let action = step_windfoil_warm(
                &mut st.phase,
                WindfoilWarmEvent::FirstFrameFinished { already_cached },
            );
            if action != WindfoilWarmAction::SpawnWorker {
                return false;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            st.cancel = Some(Arc::clone(&cancel));
            st.spawning = true;
            cancel
        };
        let inner = Arc::clone(&self.inner);
        let thread_cancel = Arc::clone(&cancel);
        let spawn = std::thread::Builder::new()
            .name("rune-windfoil-warm".into())
            .spawn(move || {
                let mut guard = WorkerFinishGuard { inner: Arc::clone(&inner), armed: true };
                let published = !thread_cancel.load(Ordering::Acquire) && work(&thread_cancel);
                guard.armed = false;
                let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.cancel = None;
                step_windfoil_warm(&mut st.phase, WindfoilWarmEvent::WorkerFinished { published });
                inner.cv.notify_all();
            });
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.spawning = false;
        let ok = match spawn {
            Ok(handle) => {
                if st.phase == WindfoilWarmPhase::Shutdown {
                    cancel.store(true, Ordering::Release);
                }
                st.worker = Some(handle);
                true
            }
            Err(_) => {
                st.cancel = None;
                step_windfoil_warm(&mut st.phase, WindfoilWarmEvent::WorkerFinished { published: false });
                false
            }
        };
        self.inner.cv.notify_all();
        ok
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WindfoilWarmCoordinator {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// Returns `true` only when `UberKey::Windfoil`, its frame `RenderPipeline`, and its `R8Unorm`
/// `FillPass` pipeline are all already published in `DevicePipelineCache`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn is_windfoil_cache_ready(
    has_uber: bool,
    has_uber_pipeline: bool,
    has_fill_pipeline: bool,
) -> bool {
    has_uber && has_uber_pipeline && has_fill_pipeline
}

/// Returns `true` when Android may adopt Windfoil at the start-of-frame boundary without blocking.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn should_adopt_windfoil_on_android(
    is_classic: bool,
    first_frame_submitted: bool,
    cache_ready: bool,
) -> bool {
    is_classic && first_frame_submitted && cache_ready
}

/// Copyable snapshot of `EffectWarm` configuration passed to the background Windfoil worker so
/// effect pipelines warm directly against Windfoil's 7-binding layout on an idle renderer without
/// requiring a subsequent user frame or interaction.
#[cfg(all(not(target_arch = "wasm32"), any(target_os = "android", test)))]
#[cfg_attr(test, allow(dead_code))]
#[derive(Clone, Copy)]
pub(crate) struct DeferredEffectPlan {
    pub(crate) wanted: crate::effect_warm::PrewarmEffects,
    pub(crate) format: rune_gpu::TextureFormat,
    pub(crate) layer_format: rune_gpu::TextureFormat,
    pub(crate) prefer_backdrop_blit: bool,
    pub(crate) observer_id: Option<u64>,
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "android", test)))]
fn run_chained_effect_warm(
    device: rune_gpu::Device,
    built: &super::Built,
    uber_key: cache::UberKey,
    plan: DeferredEffectPlan,
    cancel: &Arc<AtomicBool>,
) {
    if plan.wanted.is_empty() || cancel.load(Ordering::Acquire) {
        return;
    }
    let Some(hooks) = crate::effect_warm::hooks::get() else {
        return;
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    let job = crate::effect_warm::WarmJob {
        device: device.clone(),
        layout: built.layout.clone(),
        bind_layout: built.bind_layout.clone(),
        shader: plan.wanted.needs_uber_shader().then(|| built.shader.clone()).flatten(),
        uber_key,
        format: plan.format,
        layer_format: plan.layer_format,
        vertex_entry: "vs",
        plan: plan.wanted,
        cancel: Arc::clone(cancel),
        link: Arc::new(crate::effect_warm::pace::Link::default()),
        rest: (std::time::Duration::ZERO, std::time::Duration::ZERO),
        sender,
        timing: Arc::new(Mutex::new(None)),
        observer_id: plan.observer_id,
        #[cfg(any(test, feature = "test-hooks"))]
        refuse: None,
        #[cfg(any(test, feature = "test-hooks"))]
        on_step: None,
        #[cfg(any(test, feature = "test-hooks"))]
        on_build: None,
    };
    // Keep `receiver` alive across `run_worker` so each `sender.send(part)` succeeds and every
    // built effect populates `DevicePipelineCache` + `vk-*.bin` even while the renderer is idle.
    (hooks.run_worker_for_cache)(job, plan.prefer_backdrop_blit);
    while receiver.try_recv().is_ok() {}
    drop(receiver);
    cache::flush_pipeline_cache_async(&device);
}

#[cfg(not(target_arch = "wasm32"))]
impl DevicePipelineCache {
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn windfoil_warm_phase(&self) -> WindfoilWarmPhase {
        self.windfoil_coordinator.phase()
    }

    #[cfg(any(target_os = "android", test))]
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn submit_windfoil_warmup(
        self: &Arc<Self>,
        device: rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        effect_plan: Option<DeferredEffectPlan>,
    ) -> bool {
        let uber_key = cache::UberKey::Windfoil { precompiled: cache::windfoil_precompiled() };
        let pipe_key = cache::UberPipelineKey {
            uber: uber_key,
            format,
            vertex_entry: "vs",
            blend: crate::Blend::SourceOver,
        };
        let has_effects = effect_plan.is_some_and(|p| !p.wanted.is_empty());
        let already_cached = is_windfoil_cache_ready(
            self.get_uber(uber_key).is_some(),
            self.get_uber_pipeline(pipe_key).is_some(),
            self.get_fill_pipeline(uber_key).is_some(),
        ) && !has_effects;
        let weak_cache = Arc::downgrade(self);
        self.windfoil_coordinator.submit_work(already_cached, move |cancel| {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            let Some(c) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                return false;
            };
            let built = if let (Some(u), Some(p)) = (c.get_uber(uber_key), c.get_uber_pipeline(pipe_key)) {
                super::Built {
                    bind_layout: u.bind_layout,
                    layout: u.layout,
                    shader: u.shader,
                    pipeline: p,
                    source: u.source,
                }
            } else {
                drop(c);
                let Ok(built) = Renderer::build_windfoil_only(&device, format, "vs") else {
                    return false;
                };
                if cancel.load(Ordering::Acquire) {
                    drop(built);
                    return false;
                }
                let Some(c) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                    drop(built);
                    return false;
                };
                c.put_uber(
                    uber_key,
                    cache::CachedUber {
                        bind_layout: built.bind_layout.clone(),
                        layout: built.layout.clone(),
                        shader: built.shader.clone(),
                        source: built.source,
                    },
                );
                c.put_uber_pipeline(pipe_key, built.pipeline.clone());
                built
            };
            if cancel.load(Ordering::Acquire) {
                drop(built);
                return false;
            }
            let Some(c) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                drop(built);
                return false;
            };
            // Compile/publish `FillPass` (`R8Unorm`) before finishing so cache-gated adoption never
            // triggers synchronous `FillPass` compilation on the UI thread.
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if c.get_fill_pipeline(uber_key).is_none() {
                let shader = built.shader.clone().unwrap_or_else(|| {
                    crate::dxbc::Shaders::from_wgsl(&device, Some("uber"), super::windfoil_wgsl())
                });
                c.submit_fill_pipeline_warmup(
                    uber_key,
                    device.clone(),
                    built.layout.clone(),
                    shader,
                );
                if c.join_fill_pipeline(uber_key).is_none() || cancel.load(Ordering::Acquire) {
                    drop(built);
                    return false;
                }
            }
            drop(c);
            cache::flush_pipeline_cache_async(&device);
            // Chain `EffectWarm` directly from this worker against Windfoil's 7-binding layout so
            // an idle renderer still warms effect pipelines into `DevicePipelineCache` + `vk-*.bin`.
            if let Some(plan) = effect_plan {
                run_chained_effect_warm(device, &built, uber_key, plan, cancel);
            }
            true
        })
    }
}

impl Renderer {
    /// Returns `true` when `UberKey::Windfoil`, its frame `RenderPipeline`, and its `R8Unorm`
    /// `FillPass` pipeline are all already published in `DevicePipelineCache`, guaranteeing O(1)
    /// adoption with zero synchronous uber or fill shader compilation.
    #[inline]
    pub(crate) fn has_cached_windfoil_ready(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(c) = self.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) else {
                return false;
            };
            let uber_key = cache::UberKey::Windfoil { precompiled: cache::windfoil_precompiled() };
            let pipe_key = cache::UberPipelineKey {
                uber: uber_key,
                format: self.format,
                vertex_entry: self.vertex_entry,
                blend: crate::Blend::SourceOver,
            };
            is_windfoil_cache_ready(
                c.get_uber(uber_key).is_some(),
                c.get_uber_pipeline(pipe_key).is_some(),
                c.get_fill_pipeline(uber_key).is_some(),
            )
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Opportunistically adopts already-warmed Windfoil on a `Classic` renderer without blocking.
    ///
    /// Must be called ONLY at the start-of-frame boundary (`upload.rs` before `prepare_ui` /
    /// layer preparation), never mid-frame from `warm_effects`.
    #[cfg(any(target_os = "android", test))]
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn try_adopt_warmed_windfoil(
        &mut self,
        device: &rune_gpu::Device,
        atlas: &mut Atlas,
    ) -> (bool, bool, bool) {
        if !should_adopt_windfoil_on_android(
            matches!(self.uber, Uber::Classic),
            self.first_frame_submitted(),
            self.has_cached_windfoil_ready(),
        ) || self.vertex_entry != "vs"
        {
            return (false, false, false);
        }
        register_windfoil_render();
        adopt_windfoil_preserving_atlas(self, device, atlas)
    }

    /// Coordinates Android post-Frame-1 Windfoil warming with `EffectWarm`: kicks off off-thread
    /// Windfoil + `FillPass` + chained `EffectWarm` compilation on hardware Vulkan, and defers
    /// Classic-layout `EffectWarm` without mutating `self.uber` mid-frame.
    #[cfg(target_os = "android")]
    pub(crate) fn defer_effects_for_android_windfoil(&mut self, device: &rune_gpu::Device) -> bool {
        if !matches!(self.uber, Uber::Classic)
            || self.is_software_adapter
            || self.vertex_entry != "vs"
        {
            return false;
        }
        let info = device.adapter_info();
        if !super::should_build_vulkan_pinned(info.backend, info.device_type) {
            return false;
        }
        let Some(c) = cache::for_device(device) else {
            return false;
        };
        let effect_plan = (!self.effect_warm.wanted.is_empty()).then(|| DeferredEffectPlan {
            wanted: self.effect_warm.wanted.without(self.built_effects()),
            format: self.format,
            layer_format: self.layer_format(),
            prefer_backdrop_blit: self.prefer_backdrop_blit,
            observer_id: crate::build_obs::current_observer_id(),
        });
        let phase = match c.windfoil_warm_phase() {
            WindfoilWarmPhase::Idle => {
                c.submit_windfoil_warmup(device.clone(), self.format, effect_plan);
                c.windfoil_warm_phase()
            }
            p => p,
        };
        // Never adopt Windfoil here (`warm_effects` runs after layer prep in `upload.rs`):
        // adoption runs strictly at the start-of-frame boundary in `adopt_windfoil_for_atlas`.
        // Defer Classic-layout `EffectWarm` while warming or already warmed (chained worker
        // warms effects against Windfoil's 7-binding layout even while the renderer stays idle).
        matches!(
            phase,
            WindfoilWarmPhase::Idle | WindfoilWarmPhase::Warming | WindfoilWarmPhase::Ready
        )
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "windfoil_warm_tests.rs"]
mod tests;
