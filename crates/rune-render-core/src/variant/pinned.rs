//! Background compilation and lifecycle management for per-kind pinned pipelines.
//!
//! `Renderer::start_pinned` compiles specialized per-kind fragment pipelines (`rune-pinned-pipelines`)
//! on a background thread (shipped DXBC on Windows; `wgpu::PipelineCache`-backed WGSL on hardware
//! Vulkan on Linux/Android; precompiled `builtin_native.metallib` `rect_fast` on macOS Metal) while
//! the general uber pipeline draws immediately.
//!
//! [`PinnedState`] retains every worker's `JoinHandle` and shared cancellation flag so dropping a
//! [`Renderer`] or `WarmRenderer` cancels remaining slots and joins every worker before GPU
//! resources or the process tear down — preventing detached threads from calling into Vulkan/DX12
//! drivers after teardown begins.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

use super::super::Renderer;
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
use super::super::Blend;
#[cfg(target_os = "windows")]
use super::super::dxbc;
#[cfg(any(target_os = "android", target_os = "linux"))]
use super::super::Kind;
#[cfg(not(target_arch = "wasm32"))]
use super::coord::{PinnedCoordinator, SharedJob};
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
use super::coord::{PinnedKey, PinnedWork, PublishOutcome, SubmitOutcome};
#[cfg(any(target_os = "windows", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
use super::DXBC_PINNED;
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
use super::PINNED_SLOTS;
#[cfg(target_os = "windows")]
use super::Source;
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
use super::{PINNED_SLOT_RECT_FAST, Uber, compile_flat, rect_fast_wgsl};
#[cfg(any(target_os = "windows", target_os = "android", target_os = "linux"))]
use super::{
    PINNED_SLOT_IMAGE_FAST, PINNED_SLOT_LAYER, PINNED_SLOT_LAYER_OPAQUE, PINNED_SLOT_RECT_OPAQUE,
    compile, image_fast_wgsl, rect_opaque_wgsl,
};
#[cfg(any(target_os = "android", target_os = "linux"))]
use super::{
    PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_GRADIENT, PINNED_SLOT_IMAGE, PINNED_SLOT_RECT,
    PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE, pinned_classic_wgsl, pinned_wgsl,
    should_build_vulkan_pinned,
};

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        test,
        feature = "test-hooks"
    )),
    allow(dead_code)
)]
struct PinnedJob {
    format: rune_gpu::TextureFormat,
    done: mpsc::Receiver<Vec<Option<rune_gpu::RenderPipeline>>>,
    cancel: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[cfg(not(target_arch = "wasm32"))]
enum ActivePinned {
    /// Standalone per-renderer worker (used when `DevicePipelineCache` is absent/bypassed, or
    /// when tests invoke `PinnedState::spawn` directly).
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            target_os = "macos",
            test,
            feature = "test-hooks"
        )),
        allow(dead_code)
    )]
    Local(PinnedJob),
    /// Shared per-device job running on `DevicePipelineCache`'s single `PinnedCoordinator` worker.
    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "linux",
            target_os = "macos",
            test
        )),
        allow(dead_code)
    )]
    Shared {
        format: rune_gpu::TextureFormat,
        coord: Arc<PinnedCoordinator<Vec<Option<rune_gpu::RenderPipeline>>>>,
        job: Arc<SharedJob<Vec<Option<rune_gpu::RenderPipeline>>>>,
    },
}

/// Owns the active `rune-pinned-pipelines` background worker (or shared per-device build ticket)
/// and any cancelled/finished handles awaiting join. Declared immediately after `effect_warm` on
/// [`Renderer`] and `WarmRenderer` so [`Drop`] cancels and joins every worker before GPU
/// resources on the renderer drop.
#[derive(Default)]
pub struct PinnedState {
    #[cfg(not(target_arch = "wasm32"))]
    active: Option<ActivePinned>,
    /// Cancelled or completed standalone workers retained so `Drop` / `wait_pinned` joins every
    /// spawned thread without stalling the UI thread during format changes or frame polling.
    #[cfg(not(target_arch = "wasm32"))]
    draining: Vec<JoinHandle<()>>,
    /// Per-device coordinators previously used by this renderer, retained until idle so `Drop` /
    /// `wait_pinned` joins any retired shared worker before GPU teardown.
    #[cfg(not(target_arch = "wasm32"))]
    shared_draining: Vec<Arc<PinnedCoordinator<Vec<Option<rune_gpu::RenderPipeline>>>>>,
    #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
    pub(crate) warp: super::lcd::warp_spatial::WarpSpatialState,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PinnedState {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

impl PinnedState {
    /// Marks whether this renderer's adapter is Windows DX12 WARP.
    #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
    #[inline]
    pub(crate) fn for_warp(is_dx12_warp: bool) -> Self {
        let mut s = Self::default();
        s.warp = super::lcd::warp_spatial::WarpSpatialState::for_warp(is_dx12_warp);
        s
    }

    /// Whether a pinned-pipeline background worker is currently active.
    pub fn is_building(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        { self.active.is_some() }
        #[cfg(target_arch = "wasm32")]
        { false }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn track_shared(&mut self, coord: Arc<PinnedCoordinator<Vec<Option<rune_gpu::RenderPipeline>>>>) {
        if !self.shared_draining.iter().any(|c| Arc::ptr_eq(c, &coord)) {
            self.shared_draining.push(coord);
        }
    }

    /// Cancels any active worker (or detaches from a shared build, cancelling it only when this
    /// renderer was the last waiter) without blocking the UI thread, reaping finished handles.
    pub fn cancel_active(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.active.take() {
                Some(ActivePinned::Local(job)) => {
                    job.cancel.store(true, Ordering::Release);
                    drop(job.done);
                    self.draining.push(job.thread);
                }
                Some(ActivePinned::Shared { coord, job, .. }) => {
                    coord.detach_waiter(&job, true);
                    self.track_shared(coord);
                }
                None => {}
            }
            self.reap_finished();
        }
    }

    /// Cancels any active worker (or detaches from a shared build) and joins every owned worker
    /// plus any idle shared coordinator worker before returning.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn cancel_and_join(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.active.take() {
                Some(ActivePinned::Local(job)) => {
                    job.cancel.store(true, Ordering::Release);
                    drop(job.done);
                    job.thread.join().ok();
                }
                Some(ActivePinned::Shared { coord, job, .. }) => {
                    coord.detach_waiter(&job, true);
                    self.track_shared(coord);
                }
                None => {}
            }
            for handle in self.draining.drain(..) {
                handle.join().ok();
            }
            for coord in self.shared_draining.drain(..) {
                coord.join_if_idle();
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn reap_finished(&mut self) {
        let mut i = 0;
        while i < self.draining.len() {
            if self.draining[i].is_finished() {
                self.draining.swap_remove(i).join().ok();
            } else {
                i += 1;
            }
        }
        let mut j = 0;
        while j < self.shared_draining.len() {
            self.shared_draining[j].reap_finished();
            if self.shared_draining[j].is_idle() {
                self.shared_draining.swap_remove(j);
            } else {
                j += 1;
            }
        }
    }

    #[cfg(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))
    ))]
    pub fn spawn(
        &mut self,
        format: rune_gpu::TextureFormat,
        work: impl FnOnce(Arc<AtomicBool>, mpsc::Sender<Vec<Option<rune_gpu::RenderPipeline>>>) + Send + 'static,
    ) -> bool {
        self.cancel_active();
        let (sent, done) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let Ok(thread) = std::thread::Builder::new()
            .name("rune-pinned-pipelines".into())
            .spawn(move || work(worker_cancel, sent))
        else {
            return false;
        };
        self.active = Some(ActivePinned::Local(PinnedJob { format, done, cancel, thread }));
        true
    }

    #[cfg(any(
        target_os = "windows",
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        all(test, not(target_arch = "wasm32"))
    ))]
    pub(crate) fn attach_shared(
        &mut self,
        format: rune_gpu::TextureFormat,
        coord: Arc<PinnedCoordinator<Vec<Option<rune_gpu::RenderPipeline>>>>,
        job: Arc<SharedJob<Vec<Option<rune_gpu::RenderPipeline>>>>,
    ) {
        self.cancel_active();
        self.active = Some(ActivePinned::Shared { format, coord, job });
    }
}

/// Compiles `count` pinned pipeline slots sequentially via `build`, checking `cancel` before each
/// slot and once after the final slot. Returns `None` as soon as cancellation is observed so
/// callers skip remaining compilations, cache insertion, and async disk cache flushes.
#[cfg(any(
    target_os = "windows",
    target_os = "android",
    target_os = "linux",
    target_os = "macos",
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))
))]
pub fn compile_slots<T>(
    count: usize,
    cancel: &AtomicBool,
    mut build: impl FnMut(usize) -> Option<T>,
) -> Option<Vec<Option<T>>> {
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        out.push(build(index));
    }
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    Some(out)
}

impl Renderer {
    /// Submits (or attaches to) a background pinned-pipeline build for `key`, returning `true`
    /// once `self.pinned` was populated from cache, deferred (`defer_bg`), or scheduled onto a
    /// background worker.
    #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
    fn start_pinned_with(
        &mut self,
        device: &rune_gpu::Device,
        key: PinnedKey,
        defer_bg: bool,
        flush_cache: bool,
        make: fn(
            &rune_gpu::Device,
            &rune_gpu::PipelineLayout,
            rune_gpu::TextureFormat,
            &AtomicBool,
        ) -> Option<Vec<Option<rune_gpu::RenderPipeline>>>,
    ) -> bool {
        let PinnedKey { format, precompiled, windfoil } = key;
        if let Some(cache) = super::super::pipelines::cache::for_device(device) {
            if let Some(cached) = cache.get_pinned(format, precompiled, windfoil) {
                self.pinned = Some(cached);
                return true;
            }
            if defer_bg {
                return true;
            }
            let coord = cache.pinned_coordinator();
            let cache_check = Arc::clone(&cache);
            let weak_cache = Arc::downgrade(&cache);
            let layout = &self.layout;
            match coord.submit(
                key,
                || cache_check.get_pinned(format, precompiled, windfoil),
                || {
                    let (device_w, device_flush, layout_w) =
                        (device.clone(), flush_cache.then(|| device.clone()), layout.clone());
                    PinnedWork {
                        build: Box::new(move |cancel| make(&device_w, &layout_w, format, cancel)),
                        publish: Box::new(move |pinned| match weak_cache.upgrade() {
                            Some(c) if pinned.is_empty() => {
                                if c.is_evicted() {
                                    PublishOutcome::Rejected(pinned)
                                } else {
                                    PublishOutcome::Published(None)
                                }
                            }
                            Some(c) => {
                                c.put_pinned_returning_displaced(format, precompiled, windfoil, pinned)
                            }
                            None => PublishOutcome::Rejected(pinned),
                        }),
                        post_publish: Box::new(move || {
                            if let Some(device_flush) = device_flush {
                                super::super::pipelines::cache::flush_pipeline_cache_async(
                                    &device_flush,
                                );
                            }
                        }),
                    }
                },
            ) {
                SubmitOutcome::Hit(cached) => {
                    self.pinned = Some(cached);
                    true
                }
                SubmitOutcome::InFlight(job) => {
                    self.pinned_building.attach_shared(format, coord, job);
                    true
                }
                SubmitOutcome::Unavailable => false,
            }
        } else {
            if defer_bg {
                return true;
            }
            let (device, layout) = (device.clone(), self.layout.clone());
            self.pinned_building.spawn(format, move |cancel, sent| {
                let Some(pinned) = make(&device, &layout, format, &cancel) else { return; };
                if flush_cache {
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    super::super::pipelines::cache::flush_pipeline_cache_async(&device);
                }
                sent.send(pinned).ok();
            })
        }
    }

    /// Spawns background compilation of per-kind pinned pipelines (shipped DXBC on Windows;
    /// `wgpu::PipelineCache`-backed WGSL on hardware Vulkan; precompiled `builtin_native.metallib`
    /// `rect_fast` on macOS Metal). General shader draws until ready.
    ///
    /// When `device` has a registered [`super::super::pipelines::cache::DevicePipelineCache`],
    /// concurrent renderers requesting the same `(format, precompiled, windfoil)` share one
    /// in-flight build and distinct keys serialize onto one on-demand `rune-pinned-pipelines`
    /// worker thread.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos")),
        allow(unused_variables)
    )]
    pub fn start_pinned(&mut self, device: &rune_gpu::Device) {
        self.pinned = None;
        self.pinned_building.cancel_active();
        // Defer background 10-PSO compilation during Frame 1's `prepare()` so the worker never
        // contends on `wgpu::Device`'s compiler mutex while Frame 1 is encoding/submitting.
        // Cached hits still attach in O(1); direct calls before any `prepare()` (`prepare_seq == 0`)
        // and Windows DX12 WARP (which routes Frame 1 draws onto smaller pinned DXBC shaders to
        // avoid JIT-compiling the monolithic Windfoil uber shader) start immediately.
        let defer_bg = !self.avoid_warp_uber_for_spatial()
            && !self.first_frame_submitted()
            && self.uploads.prepare_seq > 0;
        #[cfg(not(any(target_os = "windows", target_os = "android", target_os = "linux")))]
        let _ = defer_bg;
        #[cfg(any(target_os = "windows", target_os = "android", target_os = "linux", target_os = "macos"))]
        let format = self.format;
        #[cfg(target_os = "windows")]
        if (matches!(self.uber, Uber::Windfoil { source: Source::Precompiled, .. })
            || (matches!(self.uber, Uber::Windfoil { .. })
                && dxbc::enabled()
                && dxbc::skips_precompiled_uber(device)))
            && self.vertex_entry == "vs"
        {
            let key = PinnedKey { format, precompiled: true, windfoil: true };
            if self.start_pinned_with(device, key, defer_bg, true, make_pinned_windows) {
                return;
            }
        }
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if matches!(self.uber, Uber::Windfoil { .. })
            && self.vertex_entry == "vs"
            && builds_vulkan_pinned(device)
        {
            let key = PinnedKey { format, precompiled: false, windfoil: true };
            if self.start_pinned_with(device, key, defer_bg, true, make_pinned_vulkan) {
                return;
            }
        }
        // macOS builds a single precompiled `builtin_native.metallib` PSO (`rect_fast`) on direct
        // `MTLDevice` (no `wgpu::Device` compiler mutex), so do not defer past Frame 1: starting on
        // Frame 1 keeps `self.pinned` settled when `warm_effects` drops startup shader modules.
        #[cfg(target_os = "macos")]
        if matches!(self.uber, Uber::Classic | Uber::Unavailable | Uber::Windfoil { .. })
            && self.vertex_entry == "vs"
            && super::super::metallib::metallib_enabled()
            && super::super::metallib::native(device)
        {
            let key = PinnedKey {
                format,
                precompiled: true,
                windfoil: matches!(self.uber, Uber::Windfoil { .. }),
            };
            if self.start_pinned_with(device, key, false, true, make_pinned_macos) {
                return;
            }
        }
        self.pinned = Some(Vec::new());
    }

    /// Takes the pinned pipelines once their thread has made them for this format (one made for a
    /// format the renderer has since left is dropped, and that format's next use starts again).
    pub fn take_pinned(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            enum PollOutcome {
                Pending,
                LocalReady(Vec<Option<rune_gpu::RenderPipeline>>),
                LocalDisconnected,
                SharedReady(Vec<Option<rune_gpu::RenderPipeline>>),
                SharedAborted,
            }

            let Some(active) = &self.pinned_building.active else {
                self.pinned_building.reap_finished();
                return;
            };
            // Frame-profile builds with `RUNE_PINNED=all` wait for them, so a capture's every
            // frame draws pinned (the screen comparison forces the split on); every other build
            // never waits.
            #[cfg(feature = "frame-profile")]
            let forced = super::super::pinned_forced() == Some(true);
            #[cfg(not(feature = "frame-profile"))]
            let forced = false;

            let polled = match active {
                ActivePinned::Local(job) => {
                    let got = if forced {
                        job.done.recv().map_err(|_| mpsc::TryRecvError::Disconnected)
                    } else {
                        job.done.try_recv()
                    };
                    match got {
                        Ok(pinned) => PollOutcome::LocalReady(pinned),
                        Err(mpsc::TryRecvError::Disconnected) => PollOutcome::LocalDisconnected,
                        Err(mpsc::TryRecvError::Empty) => PollOutcome::Pending,
                    }
                }
                ActivePinned::Shared { job, .. } => {
                    let got = if forced { Some(job.wait()) } else { job.try_take() };
                    match got {
                        Some(Some(pinned)) => PollOutcome::SharedReady(pinned),
                        Some(None) => PollOutcome::SharedAborted,
                        None => PollOutcome::Pending,
                    }
                }
            };

            match polled {
                PollOutcome::LocalReady(pinned) => {
                    let Some(ActivePinned::Local(job)) = self.pinned_building.active.take() else { return; };
                    if job.format == self.format {
                        self.pinned = Some(pinned);
                    }
                    self.pinned_building.draining.push(job.thread);
                    self.pinned_building.reap_finished();
                }
                PollOutcome::LocalDisconnected => {
                    let Some(ActivePinned::Local(job)) = self.pinned_building.active.take() else { return; };
                    self.pinned = Some(Vec::new());
                    self.pinned_building.draining.push(job.thread);
                    self.pinned_building.reap_finished();
                }
                PollOutcome::SharedReady(pinned) => {
                    let Some(ActivePinned::Shared { format, coord, job }) = self.pinned_building.active.take() else {
                        return;
                    };
                    coord.detach_waiter(&job, false);
                    if format == self.format {
                        self.pinned = Some(pinned);
                    }
                    self.pinned_building.track_shared(coord);
                    self.pinned_building.reap_finished();
                }
                PollOutcome::SharedAborted => {
                    let Some(ActivePinned::Shared { coord, job, .. }) = self.pinned_building.active.take() else {
                        return;
                    };
                    coord.detach_waiter(&job, false);
                    self.pinned = Some(Vec::new());
                    self.pinned_building.track_shared(coord);
                    self.pinned_building.reap_finished();
                }
                PollOutcome::Pending => {
                    self.pinned_building.reap_finished();
                }
            }
        }
    }

    /// Waits for the pinned pipelines a thread is making (`start_pinned`) and joins every spawned
    /// pinned-pipeline worker: a process that only warms the driver's cache has no later frame to
    /// take them in.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn wait_pinned(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.pinned_building.active.take() {
                Some(ActivePinned::Local(job)) => {
                    let pinned = job.done.recv().unwrap_or_default();
                    job.thread.join().ok();
                    if job.format == self.format {
                        self.pinned = Some(pinned);
                    }
                }
                Some(ActivePinned::Shared { format, coord, job }) => {
                    let pinned = job.wait().unwrap_or_default();
                    coord.detach_waiter(&job, false);
                    if format == self.format {
                        self.pinned = Some(pinned);
                    }
                    self.pinned_building.track_shared(coord);
                }
                None => {}
            }
            for handle in self.pinned_building.draining.drain(..) {
                handle.join().ok();
            }
            for coord in self.pinned_building.shared_draining.drain(..) {
                coord.join_if_idle();
            }
        }
    }
}

/// Places compiled DX12 pinned items (in `DXBC_PINNED` order) into a `PINNED_SLOTS`-sized table
/// keyed by each entry's runtime slot, leaving non-DX12 slots `None`.
#[cfg(any(target_os = "windows", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
pub fn scatter_dxbc_slots<T>(built: Vec<Option<T>>) -> Vec<Option<T>> {
    let mut slots: Vec<Option<T>> = (0..PINNED_SLOTS).map(|_| None).collect();
    for (spec, item) in DXBC_PINNED.iter().zip(built) {
        slots[spec.slot] = item;
    }
    slots
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn make_pinned_windows(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    cancel: &AtomicBool,
) -> Option<Vec<Option<rune_gpu::RenderPipeline>>> {
    // Below normal, as the CPU frame's helpers are: on a two-core machine a cold driver cache makes this a
    // 150 ms compile, which mustn't compete with the first input.
    // SAFETY: this thread's pseudo-handle.
    unsafe {
        rune_win32::Win32::System::Threading::SetThreadPriority(
            rune_win32::Win32::System::Threading::GetCurrentThread(),
            rune_win32::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL,
        )
    };
    // Let any in-flight Windfoil atlas fill-pipeline warmup finish before this below-normal
    // thread contends on `DX12_PSO_LOCK` for the optional pinned PSOs.
    if let Some(c) = super::super::pipelines::cache::for_device(device) {
        let key = super::super::pipelines::cache::UberKey::Windfoil {
            precompiled: super::super::pipelines::cache::windfoil_precompiled(),
        };
        let _ = c.join_fill_pipeline(key);
    }
    make_pinned(device, layout, format, cancel)
}

/// The pinned pipelines for `format` (`Renderer::start_pinned`'s thread): none taken (refused, or
/// every fragment stale) is none at all, so nothing is split. Aborts early when `cancel` is set.
/// Results are placed by explicit runtime slot (`DXBC_PINNED[i].slot`), including outline-free
/// `GlyphAtlas` (slot 5), `Image` (slot 3), and `Layer` (slot 6), plus standalone DXBC passes
/// for `RectOpaque` (slot 8), `RectFast` (slot 9), and `ImageFast` (slot 4).
#[cfg(target_os = "windows")]
fn make_pinned(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    cancel: &AtomicBool,
) -> Option<Vec<Option<rune_gpu::RenderPipeline>>> {
    #[cfg(feature = "frame-profile")]
    let started = rune_core::time::now();
    let built = compile_slots(DXBC_PINNED.len(), cancel, |i| {
        let spec = DXBC_PINNED[i];
        dxbc::uber_pinned_slot(device, spec.slot, |shader| {
            Renderer::pipeline_with_aux_blend(device, layout, shader, format, "vs", "uber", Some(super::super::blend_state(Blend::SourceOver)))
        })
        .map(|(_, p)| p)
    })?;
    let mut pinned = scatter_dxbc_slots(built);
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let make_opaque = |shader: &dxbc::Shaders| {
        Renderer::pipeline_with_aux_blend(device, layout, shader, format, "vs", "uber pinned rect opaque", None)
    };
    pinned[PINNED_SLOT_RECT_OPAQUE] = dxbc::rect_opaque(device, rect_opaque_wgsl(), &make_opaque)
        .map(|(_, p)| p)
        .or_else(|| compile(device, rect_opaque_wgsl(), &make_opaque).ok().map(|(_, p)| p));
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let src_over = Some(super::super::blend_state(Blend::SourceOver));
    let make_fast = |shader: &dxbc::Shaders| {
        Renderer::pipeline_with_aux_blend(device, layout, shader, format, "vs", "uber pinned rect fast", src_over)
    };
    pinned[PINNED_SLOT_RECT_FAST] = dxbc::rect_fast(device, rect_fast_wgsl(), &make_fast)
        .map(|(_, p)| p)
        .or_else(|| compile_flat(device, rect_fast_wgsl(), &make_fast).ok().map(|(_, p)| p));
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let make_image_fast = |shader: &dxbc::Shaders| {
        Renderer::pipeline_with_aux_blend(device, layout, shader, format, "vs", "uber pinned image fast", src_over)
    };
    pinned[PINNED_SLOT_IMAGE_FAST] = dxbc::image_fast(device, image_fast_wgsl(), &make_image_fast)
        .map(|(_, p)| p)
        .or_else(|| compile(device, image_fast_wgsl(), &make_image_fast).ok().map(|(_, p)| p));
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    pinned[PINNED_SLOT_LAYER_OPAQUE] = dxbc::uber_pinned_slot(device, PINNED_SLOT_LAYER, |shader| {
        Renderer::pipeline_with_aux_blend(device, layout, shader, format, "vs", "uber pinned layer opaque", None)
    })
    .map(|(_, p)| p);
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    // Frame-profile builds: what making them costs, and what the run-time freshness check before
    // `PINNED_FRESH` cost (each `pinned_wgsl` and its hash).
    #[cfg(feature = "frame-profile")]
    {
        let made = started.elapsed();
        let checked = rune_core::time::now();
        let old: usize = DXBC_PINNED.iter().filter_map(|&spec| super::pinned_spec_wgsl_blake3(spec)).map(|h| h.len()).sum();
        rune_core::eprintln_lossy!(
            "rune-warm pinned pipelines: {:.0} us to make {} of {} on their thread (the run-time check they replace: {:.0} us, {old} hex)",
            made.as_secs_f64() * 1e6,
            pinned.iter().filter(|p| p.is_some()).count(),
            PINNED_SLOTS,
            checked.elapsed().as_secs_f64() * 1e6,
        );
    }
    Some(if pinned.iter().any(Option::is_some) { pinned } else { Vec::new() })
}

/// Whether `device` gets Vulkan pinned pipelines. `adapter_info()` returns an owned
/// `AdapterInfo` (several `String`s), so it is read once for both fields.
#[cfg(any(target_os = "android", target_os = "linux"))]
fn builds_vulkan_pinned(device: &rune_gpu::Device) -> bool {
    let info = device.adapter_info();
    should_build_vulkan_pinned(info.backend, info.device_type)
        && !crate::pipelines::vulkan_cache::is_slow_embedded_vulkan_adapter(info.backend, &info.name)
}

/// Builds Vulkan pinned pipelines (`Rect`, `Shadow`, Windfoil `Glyph`, `Image`, `image_fast`,
/// outline-free `GlyphAtlas`, outline-free `Layer`, Windfoil `Triangle`) on a background thread using
/// `wgpu::PipelineCache`, aborting immediately between slots if `cancel` is set.
#[cfg(any(target_os = "android", target_os = "linux"))]
fn make_pinned_vulkan(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    cancel: &AtomicBool,
) -> Option<Vec<Option<rune_gpu::RenderPipeline>>> {
    let slot_blend = |wgsl: &str, label: &str, blend: Option<rune_gpu::BlendState>| {
        compile(device, wgsl, |s| Renderer::pipeline_with_aux_blend(device, layout, s, format, "vs", label, blend))
            .ok()
            .map(|(_, p)| p)
    };
    let slot = |wgsl: &str, label: &str| slot_blend(wgsl, label, Some(super::super::blend_state(Blend::SourceOver)));
    let pinned = compile_slots(PINNED_SLOTS, cancel, |index| match index {
        PINNED_SLOT_RECT => pinned_classic_wgsl(Kind::Rect.as_u32()).and_then(|w| slot(&w, "uber pinned rect")),
        PINNED_SLOT_SHADOW => pinned_classic_wgsl(Kind::Shadow.as_u32()).and_then(|w| slot(&w, "uber pinned shadow")),
        PINNED_SLOT_GLYPH => pinned_wgsl(Kind::Glyph.as_u32()).and_then(|w| slot(&w, "uber pinned glyph")),
        PINNED_SLOT_IMAGE => pinned_classic_wgsl(Kind::Image.as_u32()).and_then(|w| slot(&w, "uber pinned image")),
        PINNED_SLOT_IMAGE_FAST => slot(image_fast_wgsl(), "uber pinned image fast"),
        PINNED_SLOT_GLYPH_ATLAS => pinned_classic_wgsl(Kind::Glyph.as_u32()).and_then(|w| slot(&w, "uber pinned glyph atlas")),
        PINNED_SLOT_LAYER => pinned_classic_wgsl(Kind::Layer.as_u32()).and_then(|w| slot(&w, "uber pinned layer")),
        PINNED_SLOT_TRIANGLE => pinned_wgsl(Kind::Triangle.as_u32()).and_then(|w| slot(&w, "uber pinned triangle")),
        PINNED_SLOT_RECT_OPAQUE => slot_blend(rect_opaque_wgsl(), "uber pinned rect opaque", None),
        PINNED_SLOT_RECT_FAST => compile_flat(device, rect_fast_wgsl(), |s| {
            Renderer::pipeline_with_aux_blend(device, layout, s, format, "vs", "uber pinned rect fast", Some(super::super::blend_state(Blend::SourceOver)))
        })
        .ok()
        .map(|(_, p)| p),
        PINNED_SLOT_LAYER_OPAQUE => pinned_classic_wgsl(Kind::Layer.as_u32()).and_then(|w| slot_blend(&w, "uber pinned layer opaque", None)),
        PINNED_SLOT_GRADIENT => pinned_classic_wgsl(Kind::Gradient.as_u32()).and_then(|w| slot(&w, "uber pinned gradient")),
        _ => None,
    })?;
    Some(if pinned.iter().any(Option::is_some) { pinned } else { Vec::new() })
}

/// Builds the precompiled macOS Metal pinned pipeline set (`PINNED_SLOT_RECT_FAST` from
/// `builtin_native.metallib`) on a background thread, aborting if `cancel` is set.
///
/// `PINNED_SLOT_RECT_OPAQUE` (`blend: None`) and `PINNED_SLOT_IMAGE_FAST` remain `None` until
/// `rect_opaque.wgsl` and `image_fast.wgsl` are precompiled into `builtin_native*.metallib` via
/// `scripts/precompile-metal-shaders.sh` and exposed on non-test macOS in `uber_wgsl_gen.rs.inc`.
#[cfg(target_os = "macos")]
fn make_pinned_macos(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    cancel: &AtomicBool,
) -> Option<Vec<Option<rune_gpu::RenderPipeline>>> {
    let pinned = compile_slots(PINNED_SLOTS, cancel, |index| match index {
        PINNED_SLOT_RECT_FAST => compile_flat(device, rect_fast_wgsl(), |s| {
            Renderer::pipeline_with(
                device,
                layout,
                s,
                format,
                "vs",
                "uber pinned rect fast",
                super::super::blend_state(Blend::SourceOver),
            )
        })
        .ok()
        .map(|(_, p)| p),
        _ => None,
    })?;
    Some(if pinned.iter().any(Option::is_some) { pinned } else { Vec::new() })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "pinned_tests.rs"]
mod tests;
