//! Off-thread Windfoil uber + `FillPass` + chained `EffectWarm` coordinator for Android cold
//! launch and zero-invalidation atlas adoption when glyph atlas pages already carry
//! `RENDER_ATTACHMENT`.

use super::{Event, GlyphAtlas, Renderer};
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

/// Rounds `rows` up to the next power of two and clamps to `min_rows.min(ATLAS_SIZE)..=ATLAS_SIZE`
/// without overflowing `u32::next_power_of_two` for inputs above `1 << 31`.
#[inline]
pub(crate) fn checked_atlas_rows_pow2(rows: u32, min_rows: u32) -> u32 {
    rows.checked_next_power_of_two()
        .unwrap_or(ATLAS_SIZE)
        .clamp(min_rows.min(ATLAS_SIZE), ATLAS_SIZE)
}

#[inline]
fn windfoil_page_height(page: usize, cur: u32, ext: u32, rows: u32) -> u32 {
    let min_rows = if page == 0 { ATLAS_PAGE0_START_ROWS } else { ATLAS_START_ROWS };
    if rows == 0 && ext == 0 { min_rows } else { cur.max(checked_atlas_rows_pow2(rows, min_rows)) }
}

/// Adopts Windfoil on `renderer`, preserving existing `self.atlas` and `self.atlas_pages`
/// textures (and avoiding `atlas.invalidate()`) whenever their usage already includes
/// `TextureUsages::RENDER_ATTACHMENT`.
pub(crate) fn adopt_windfoil_preserving_atlas(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    atlas: &mut dyn GlyphAtlas,
) -> (bool, bool, bool) {
    if !renderer.select_without_rebind(device, Event::OutlinesWanted) {
        return (false, false, false);
    }
    let mut glyph_dropped_or_replaced = false;
    let mut atlas_changed = false;
    if renderer.atlas_pages.len() > atlas.overflow_page_count() {
        renderer.atlas_pages.truncate(atlas.overflow_page_count());
        renderer.uploads.atlas_external_rows.truncate(1 + atlas.overflow_page_count());
        renderer.layers.truncate_glyph_versions(atlas.overflow_page_count());
        glyph_dropped_or_replaced = true;
        atlas_changed = true;
    }
    let page_height = |page: usize, cur: u32, ext: u32| {
        windfoil_page_height(page, cur, ext, atlas.page_rows(page))
    };
    let need_rt = !renderer.cpu_atlas_fills;
    let allow_t2t = renderer.allow_atlas_t2t_copy;
    let mut replaced_any = false;
    if need_rt && atlas_needs_replacement(renderer.atlas.usage()) {
        let h0 = page_height(0, renderer.atlas.height(), renderer.uploads.external_atlas_rows(0));
        renderer.atlas = Renderer::atlas_texture_for(device, true, allow_t2t, h0).into();
        replaced_any = true;
    }
    for (i, page) in renderer.atlas_pages.iter_mut().enumerate() {
        if need_rt && atlas_needs_replacement(page.0.usage()) {
            let hi = page_height(i + 1, page.0.height(), renderer.uploads.external_atlas_rows(i + 1));
            page.0 = Renderer::atlas_texture_for(device, true, allow_t2t, hi).into();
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

/// Lifecycle phase of per-device background Windfoil uber + `FillPass` + chained `EffectWarm`.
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

/// Type-erased bundle of chained warmed effect pipelines stored on [`WindfoilWarmCoordinator`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) trait ErasedWarmedEffects: std::any::Any + Send {
    fn is_empty(&self) -> bool;
    fn prune(&mut self, built: crate::effect_warm::PrewarmEffects, blur_atlas: bool);
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send>;
}
#[cfg(all(not(target_arch = "wasm32"), any(feature = "layer-effects", test)))]
impl ErasedWarmedEffects for crate::effect_warm::WarmedEffects {
    fn is_empty(&self) -> bool { Self::is_empty(self) }
    fn prune(&mut self, built: crate::effect_warm::PrewarmEffects, blur_atlas: bool) { Self::prune(self, built, blur_atlas); }
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> { self }
}

/// Chained `WarmedEffects` retained on [`WindfoilWarmCoordinator`] until a renderer adopts
/// Windfoil and installs them directly into its [`crate::effect_warm::EffectWarm`] state,
/// preventing a duplicate `rune-effect-warm` worker from rebuilding secondary pipelines.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) struct RetainedWarmedEffects {
    pub(crate) format: rune_gpu::TextureFormat,
    pub(crate) layer_format: rune_gpu::TextureFormat,
    pub(crate) effects: Box<dyn ErasedWarmedEffects>,
}

/// Outcome returned by a [`WindfoilWarmCoordinator`] background job.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) enum WarmWorkResult {
    /// Build failed, was cancelled, or device was evicted.
    Failed,
    /// Windfoil + `FillPass` published; optionally carries chained `WarmedEffects` for harvest.
    Published {
        warmed_effects: Option<RetainedWarmedEffects>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct CoordState {
    phase: WindfoilWarmPhase,
    cancel: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    spawning: bool,
    warmed_effects: Option<RetainedWarmedEffects>,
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

/// Per-device single-flight coordinator that compiles `UberKey::Windfoil`, chains `FillPass`
/// warmup, and runs chained `EffectWarm` off the UI thread after Frame 1 submits on Android
/// hardware Vulkan, retaining the resulting `WarmedEffects` until harvested.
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

    #[cfg(test)]
    pub(crate) fn has_retained_effects(&self) -> bool {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).warmed_effects.is_some()
    }

    /// Harvests retained chained `WarmedEffects` whenever `(format, layer_format)` matches,
    /// without brittle exact-`wanted` equality (overlapping or subset masks still harvest all
    /// already-warmed pipelines cleanly). Non-matching formats leave the bundle intact.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn take_warmed_effects_for(
        &self,
        format: rune_gpu::TextureFormat,
        layer_format: rune_gpu::TextureFormat,
    ) -> Option<Box<dyn ErasedWarmedEffects>> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches = st
            .warmed_effects
            .as_ref()
            .is_some_and(|r| r.format == format && r.layer_format == layer_format);
        if matches { st.warmed_effects.take().map(|r| r.effects) } else { None }
    }

    pub(crate) fn mark_shutdown(&self) {
        let dropped_effects = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            step_windfoil_warm(&mut st.phase, WindfoilWarmEvent::Shutdown);
            if let Some(cancel) = &st.cancel {
                cancel.store(true, Ordering::Release);
            }
            if let Some(worker) = &st.worker {
                worker.thread().unpark();
            }
            let dropped = st.warmed_effects.take();
            self.inner.cv.notify_all();
            dropped
        };
        drop(dropped_effects);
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
        work: impl FnOnce(&Arc<AtomicBool>) -> WarmWorkResult + Send + 'static,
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
                let result = if thread_cancel.load(Ordering::Acquire) {
                    WarmWorkResult::Failed
                } else {
                    work(&thread_cancel)
                };
                guard.armed = false;
                let (published, mut warmed_effects) = match result {
                    WarmWorkResult::Published { warmed_effects } => (true, warmed_effects),
                    WarmWorkResult::Failed => (false, None),
                };
                let discarded = {
                    let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.cancel = None;
                    let discarded = if published && st.phase != WindfoilWarmPhase::Shutdown {
                        st.warmed_effects.take().or_else(|| {
                            st.warmed_effects = warmed_effects.take();
                            None
                        })
                    } else {
                        warmed_effects.take()
                    };
                    step_windfoil_warm(&mut st.phase, WindfoilWarmEvent::WorkerFinished { published });
                    inner.cv.notify_all();
                    discarded
                };
                drop((discarded, warmed_effects));
            });
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.spawning = false;
        let ok = match spawn {
            Ok(handle) => {
                if st.phase == WindfoilWarmPhase::Shutdown {
                    cancel.store(true, Ordering::Release);
                    handle.thread().unpark();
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

/// Pure outline-support gate shared with [`Renderer::effective_outline_support`]: on Android,
/// any renderer still on `Classic` reports `Support::Unavailable` (even if `DevicePipelineCache`
/// is already warm) until Windfoil is actually adopted at the start-of-frame boundary.
#[inline]
pub(crate) const fn effective_outline_support_for(
    base: rune_paint::atlas::OutlineSupport,
    is_android_classic: bool,
    retain_cpu: bool,
) -> rune_paint::atlas::OutlineSupport {
    if is_android_classic {
        rune_paint::atlas::OutlineSupport::Unavailable
    } else if retain_cpu && base.draws_outlines() {
        rune_paint::atlas::OutlineSupport::MasksOnly
    } else {
        base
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

/// Returns `true` when normal `EffectWarm` should defer: either the renderer is still `Classic`
/// while Windfoil warming is active/ready, or Windfoil was just adopted while the chained
/// `EffectWarm` stage on `"rune-windfoil-warm"` is still running (`Warming`).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub(crate) const fn should_defer_effect_warm_for_android(
    is_classic: bool,
    phase: WindfoilWarmPhase,
) -> bool {
    if is_classic {
        matches!(
            phase,
            WindfoilWarmPhase::Idle | WindfoilWarmPhase::Warming | WindfoilWarmPhase::Ready
        )
    } else {
        matches!(phase, WindfoilWarmPhase::Warming)
    }
}

/// Harvests retained chained `WarmedEffects` matching `(format, layer_format)`, prunes any
/// pipelines already built on the renderer's active layout, and installs the remainder directly
/// into `effect_warm` (`State::Ready` or `State::Consumed`) so normal `EffectWarm` never spawns
/// a duplicate worker.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn harvest_retained_effects_into(
    coord: &WindfoilWarmCoordinator,
    effect_warm: &mut crate::effect_warm::EffectWarm,
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    built: crate::effect_warm::PrewarmEffects,
    has_blur_atlas: bool,
) -> bool {
    #[cfg(any(feature = "layer-effects", test))]
    {
        if !matches!(effect_warm.state, crate::effect_warm::State::Idle) || effect_warm.wanted.is_empty() {
            return false;
        }
        let Some(mut warmed) = coord.take_warmed_effects_for(format, layer_format) else {
            return false;
        };
        warmed.prune(built, has_blur_atlas);
        effect_warm.state = if warmed.is_empty() {
            crate::effect_warm::State::Consumed
        } else {
            let Ok(warmed) = warmed.into_any().downcast::<crate::effect_warm::WarmedEffects>() else { return false };
            crate::effect_warm::State::Ready(*warmed)
        };
        true
    }
    #[cfg(not(any(feature = "layer-effects", test)))]
    {
        let _ = (coord, effect_warm, format, layer_format, built, has_blur_atlas);
        false
    }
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
) -> Option<RetainedWarmedEffects> {
    #[cfg(not(any(feature = "layer-effects", test)))]
    {
        let _ = (device, built, uber_key, plan, cancel);
        None
    }
    #[cfg(any(feature = "layer-effects", test))]
    {
        if plan.wanted.is_empty() || cancel.load(Ordering::Acquire) {
            return None;
        }
        let hooks = crate::effect_warm::hooks::get()?;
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
        (hooks.run_worker_for_cache)(job, plan.prefer_backdrop_blit);
        let mut merged = crate::effect_warm::WarmedEffects::default();
        while let Ok(part) = receiver.try_recv() {
            merged.merge(part);
        }
        drop(receiver);
        cache::flush_pipeline_cache_async(&device);
        (!cancel.load(Ordering::Acquire)).then(|| RetainedWarmedEffects {
            format: plan.format,
            layer_format: plan.layer_format,
            effects: Box::new(merged),
        })
    }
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
                return WarmWorkResult::Failed;
            }
            let Some(c) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                return WarmWorkResult::Failed;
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
                    return WarmWorkResult::Failed;
                };
                if cancel.load(Ordering::Acquire) {
                    drop(built);
                    return WarmWorkResult::Failed;
                }
                let Some(c) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                    drop(built);
                    return WarmWorkResult::Failed;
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
                return WarmWorkResult::Failed;
            }
            let Some(c) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                drop(built);
                return WarmWorkResult::Failed;
            };
            if c.get_fill_pipeline(uber_key).is_none() {
                let shader = built.shader.clone().unwrap_or_else(|| {
                    crate::dxbc::Shaders::from_wgsl(&device, Some("uber"), super::windfoil_wgsl())
                });
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    c.submit_fill_pipeline_warmup(uber_key, device.clone(), built.layout.clone(), shader);
                    if c.join_fill_pipeline(uber_key).is_none() || cancel.load(Ordering::Acquire) {
                        drop(built);
                        return WarmWorkResult::Failed;
                    }
                }
                #[cfg(all(test, not(any(target_os = "linux", target_os = "android"))))]
                {
                    let Ok(fill_pipe) = crate::shader_check::checked_sync(&device, || {
                        crate::fill::FillPass::build_pipeline(&device, &built.layout, &shader)
                    }) else {
                        drop(built);
                        return WarmWorkResult::Failed;
                    };
                    c.put_fill_pipeline(uber_key, fill_pipe);
                }
            }
            drop(c);
            cache::flush_pipeline_cache_async(&device);
            let warmed_effects = effect_plan.and_then(|plan| {
                run_chained_effect_warm(device, &built, uber_key, plan, cancel)
            });
            WarmWorkResult::Published { warmed_effects }
        })
    }
}

impl Renderer {
    /// Returns `true` when `UberKey::Windfoil`, its frame `RenderPipeline`, and its `R8Unorm`
    /// `FillPass` pipeline are all already published in `DevicePipelineCache`, guaranteeing O(1)
    /// adoption with zero synchronous uber or fill shader compilation.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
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

    /// Harvests any retained chained `WarmedEffects` from `DevicePipelineCache`'s coordinator and
    /// installs them directly into `self.effect_warm` so normal `EffectWarm` never spawns twice.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn harvest_chained_warmed_effects(&mut self, device: &rune_gpu::Device) -> bool {
        let Some(c) = cache::for_device(device) else {
            return false;
        };
        let format = self.format;
        let layer_format = self.layer_format();
        let built = self.built_effects();
        #[cfg(any(feature = "layer-effects", test))]
        let has_blur_atlas = self.layers.blur_atlas.pipelines.is_some();
        #[cfg(not(any(feature = "layer-effects", test)))]
        let has_blur_atlas = false;
        harvest_retained_effects_into(
            &c.windfoil_coordinator,
            &mut self.effect_warm,
            format,
            layer_format,
            built,
            has_blur_atlas,
        )
    }

    /// Opportunistically adopts already-warmed Windfoil on a `Classic` renderer without blocking,
    /// and harvests any chained `WarmedEffects` directly into `self.effect_warm`.
    ///
    /// Must be called ONLY at the start-of-frame boundary (`upload.rs` before `prepare_ui` /
    /// layer preparation), never mid-frame from `warm_effects`.
    #[cfg(any(target_os = "android", test))]
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn try_adopt_warmed_windfoil(
        &mut self,
        device: &rune_gpu::Device,
        atlas: &mut dyn GlyphAtlas,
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
        let outcome = adopt_windfoil_preserving_atlas(self, device, atlas);
        #[cfg(not(target_arch = "wasm32"))]
        if outcome.0 {
            self.harvest_chained_warmed_effects(device);
        }
        outcome
    }

    /// Coordinates Android post-Frame-1 Windfoil warming with `EffectWarm`: kicks off off-thread
    /// Windfoil + `FillPass` + chained `EffectWarm` compilation on hardware Vulkan, defers
    /// Classic-layout or duplicate `EffectWarm` without mutating `self.uber` mid-frame, and
    /// harvests retained chained `WarmedEffects` once Windfoil is adopted.
    #[cfg(target_os = "android")]
    pub(crate) fn defer_effects_for_android_windfoil(&mut self, device: &rune_gpu::Device) -> bool {
        if self.is_software_adapter || self.vertex_entry != "vs" {
            return false;
        }
        let info = device.adapter_info();
        if !super::should_build_vulkan_pinned(info.backend, info.device_type) {
            return false;
        }
        let Some(c) = cache::for_device(device) else {
            return false;
        };
        let is_classic = matches!(self.uber, Uber::Classic);
        let phase = match c.windfoil_warm_phase() {
            WindfoilWarmPhase::Idle if is_classic => {
                let effect_plan = (!self.effect_warm.wanted.is_empty()).then(|| DeferredEffectPlan {
                    wanted: self.effect_warm.wanted,
                    format: self.format,
                    layer_format: self.layer_format(),
                    prefer_backdrop_blit: self.prefer_backdrop_blit,
                    observer_id: crate::build_obs::current_observer_id(),
                });
                c.submit_windfoil_warmup(device.clone(), self.format, effect_plan);
                c.windfoil_warm_phase()
            }
            p => p,
        };
        if !is_classic && phase == WindfoilWarmPhase::Ready {
            self.harvest_chained_warmed_effects(device);
        }
        should_defer_effect_warm_for_android(is_classic, phase)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "windfoil_warm_tests.rs"]
mod tests;
