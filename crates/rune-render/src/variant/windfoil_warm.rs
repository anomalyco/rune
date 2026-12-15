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
        work: impl FnOnce(&AtomicBool) -> bool + Send + 'static,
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

#[cfg(not(target_arch = "wasm32"))]
impl DevicePipelineCache {
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn windfoil_warm_phase(&self) -> WindfoilWarmPhase {
        self.windfoil_coordinator.phase()
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn submit_windfoil_warmup(
        self: &Arc<Self>,
        device: rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        let uber_key = cache::UberKey::Windfoil { precompiled: cache::windfoil_precompiled() };
        let pipe_key = cache::UberPipelineKey {
            uber: uber_key,
            format,
            vertex_entry: "vs",
            blend: crate::Blend::SourceOver,
        };
        let already_cached =
            self.get_uber(uber_key).is_some() && self.get_uber_pipeline(pipe_key).is_some();
        let weak_cache = Arc::downgrade(self);
        self.windfoil_coordinator.submit_work(already_cached, move |cancel| {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            if weak_cache.upgrade().is_none_or(|c| c.is_evicted()) {
                return false;
            }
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
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if let Some(shader) = built.shader.as_ref()
                && c.get_fill_pipeline(uber_key).is_none()
            {
                c.submit_fill_pipeline_warmup(
                    uber_key,
                    device.clone(),
                    built.layout.clone(),
                    shader.clone(),
                );
            }
            cache::flush_pipeline_cache_async(&device);
            true
        })
    }
}

impl Renderer {
    /// Returns `true` when `UberKey::Windfoil` and its matching frame pipeline are already cached
    /// on this device so adopting Windfoil completes in O(1) without synchronous compilation.
    #[inline]
    pub(crate) fn has_cached_windfoil_uber(&self) -> bool {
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
            c.get_uber(uber_key).is_some() && c.get_uber_pipeline(pipe_key).is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Opportunistically adopts already-warmed Windfoil on a `Classic` renderer without blocking.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn try_adopt_warmed_windfoil(
        &mut self,
        device: &rune_gpu::Device,
        atlas: &mut Atlas,
    ) -> (bool, bool, bool) {
        if !matches!(self.uber, Uber::Classic)
            || self.vertex_entry != "vs"
            || !self.has_cached_windfoil_uber()
        {
            return (false, false, false);
        }
        register_windfoil_render();
        adopt_windfoil_preserving_atlas(self, device, atlas)
    }

    /// Coordinates Android post-Frame-1 Windfoil warming with `EffectWarm`: kicks off off-thread
    /// Windfoil + `FillPass` compilation on hardware Vulkan, defers `EffectWarm` until Windfoil
    /// publishes (avoiding duplicate effect compiles against Classic's 6-binding layout), and
    /// adopts Windfoil in O(1) once ready.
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
        let phase = match c.windfoil_warm_phase() {
            WindfoilWarmPhase::Idle => {
                c.submit_windfoil_warmup(device.clone(), self.format);
                c.windfoil_warm_phase()
            }
            p => p,
        };
        match phase {
            WindfoilWarmPhase::Idle | WindfoilWarmPhase::Warming => true,
            WindfoilWarmPhase::Ready => {
                let all_renderable = !atlas_needs_replacement(self.atlas.usage())
                    && self.atlas_pages.iter().all(|(t, _)| !atlas_needs_replacement(t.usage()));
                if all_renderable && self.has_cached_windfoil_uber() {
                    register_windfoil_render();
                    if self.select_without_rebind(device, Event::OutlinesWanted) {
                        self.layers.bump_all_glyph_versions(self.atlas_pages.len());
                        self.rebind_all(device);
                    }
                }
                false
            }
            WindfoilWarmPhase::Failed | WindfoilWarmPhase::Shutdown => false,
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "windfoil_warm_tests.rs"]
mod tests;
