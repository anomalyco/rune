//! Approval gate and Linux/Android `Kind::Glyph`-specialized pipeline builder for
//! [`super::FillPipelineCoordinator`].
//!
//! # Lock ordering
//!
//! - `FillApprovalInner::state` is a strict leaf lock: it is never acquired while
//!   `CoordInner::state`, `DevicePipelineCache::store`, or `InFlightFill::outcome` is held, and no
//!   external callback or GPU handle drop runs while it is held.

use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
use super::super::{DevicePipelineCache, types::UberKey};
#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
use super::{FillPublishOutcome, FillWork};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "android", test)),
    allow(dead_code)
)]
enum ApprovalState {
    Pending,
    Approved,
    Rejected,
}

struct FillApprovalInner {
    state: Mutex<ApprovalState>,
    #[cfg(test)]
    waiting: AtomicBool,
    changed: Condvar,
}

impl FillApprovalInner {
    fn set_if_pending(&self, next: ApprovalState) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *state == ApprovalState::Pending {
            *state = next;
            self.changed.notify_all();
        }
    }
}

/// Worker-side handle paired with a [`FillApprovalGuard`].
#[derive(Clone)]
pub(super) struct FillApproval {
    inner: Arc<FillApprovalInner>,
}

/// RAII approval gate returned when submitting an early, speculative fill-pipeline warmup.
///
/// The background worker compiles immediately while this guard is pending, then waits to publish
/// until [`Self::approve`] is called. Dropping the guard without approving (including on main
/// color-pipeline validation failure or unwinding) rejects the speculative build so the worker
/// discards it without publishing.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "android", test)),
    allow(dead_code)
)]
#[must_use = "dropping FillApprovalGuard rejects the speculative fill-pipeline warmup"]
pub(crate) struct FillApprovalGuard {
    inner: Option<Arc<FillApprovalInner>>,
}

impl FillApproval {
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(super) fn new_pair() -> (Self, FillApprovalGuard) {
        let inner = Arc::new(FillApprovalInner {
            state: Mutex::new(ApprovalState::Pending),
            #[cfg(test)]
            waiting: AtomicBool::new(false),
            changed: Condvar::new(),
        });
        (
            Self {
                inner: Arc::clone(&inner),
            },
            FillApprovalGuard { inner: Some(inner) },
        )
    }

    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(super) fn is_rejected(&self) -> bool {
        *self.inner.state.lock().unwrap_or_else(|e| e.into_inner()) == ApprovalState::Rejected
    }

    /// Waits until this gate leaves `Pending` or `cancel` becomes `true`, returning `true` only
    /// when `Approved` and uncancelled.
    ///
    /// Checks `cancel` with `Ordering::Acquire` while holding `FillApprovalInner::state` before
    /// every `Condvar::wait` so paired [`Self::wake_for_cancel`] calls cannot lose a wakeup.
    /// Must be called outside `CoordInner::state` and `DevicePipelineCache::store`.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(super) fn wait_until_decided(&self, cancel: &AtomicBool) -> bool {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            match *state {
                ApprovalState::Approved => return true,
                ApprovalState::Rejected => return false,
                ApprovalState::Pending => {
                    #[cfg(test)]
                    {
                        self.inner.waiting.store(true, Ordering::Release);
                        self.inner.changed.notify_all();
                    }
                    state = self
                        .inner
                        .changed
                        .wait(state)
                        .unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    /// Wakes a worker blocked in [`Self::wait_until_decided`] after `cancel` was stored with
    /// `Ordering::Release`.
    ///
    /// Acquires `FillApprovalInner::state` briefly to close the lost-wakeup window against
    /// `Condvar::wait`. Must be called strictly after releasing `CoordInner::state`.
    pub(super) fn wake_for_cancel(&self) {
        let _state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        self.inner.changed.notify_all();
    }
}

impl FillApprovalGuard {
    /// Permits the speculative fill-pipeline warmup to publish its compiled pipeline.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(crate) fn approve(mut self) {
        if let Some(inner) = self.inner.take() {
            inner.set_if_pending(ApprovalState::Approved);
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_until_worker_blocked_for_test(&self) {
        if let Some(inner) = &self.inner {
            let mut state = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            while *state == ApprovalState::Pending && !inner.waiting.load(Ordering::Acquire) {
                state = inner.changed.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

impl Drop for FillApprovalGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            inner.set_if_pending(ApprovalState::Rejected);
        }
    }
}

/// Attempts `build_specialized` when `specialized_src` is present, falls back to `build_general`
/// when specialization is absent or returns `Err`, and skips compilation whenever `cancel` is set.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "android", test)),
    allow(dead_code)
)]
pub(crate) fn build_with_glyph_fallback<T, E>(
    cancel: &AtomicBool,
    specialized_src: Option<String>,
    build_specialized: impl FnOnce(&str) -> Result<T, E>,
    build_general: impl FnOnce() -> Result<T, E>,
) -> Option<T> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    if let Some(src) = specialized_src {
        if let Ok(pipeline) = build_specialized(&src) {
            return Some(pipeline);
        }
        if cancel.load(Ordering::Acquire) {
            return None;
        }
    }
    build_general().ok()
}

/// Compiles the Windfoil `R8Unorm` atlas fill pipeline on Linux/Android Vulkan, preferring the
/// `Kind::Glyph`-specialized WGSL (`pinned_wgsl`) and falling back to `shader` when unavailable or
/// rejected while uncancelled.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn build_vulkan_fill_pipeline(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    shader: &crate::dxbc::Shaders,
    cancel: &AtomicBool,
) -> Option<rune_gpu::RenderPipeline> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let glyph_wgsl = crate::variant::pinned_wgsl(crate::Kind::Glyph.as_u32());
    build_with_glyph_fallback(
        cancel,
        glyph_wgsl,
        |wgsl| {
            crate::shader_check::checked_sync(device, || {
                let glyph_shader =
                    crate::dxbc::Shaders::from_wgsl(device, Some("uber pinned glyph"), wgsl);
                crate::fill::FillPass::build_pipeline(device, layout, &glyph_shader)
            })
        },
        || {
            crate::shader_check::checked_sync(device, || {
                crate::fill::FillPass::build_pipeline(device, layout, shader)
            })
        },
    )
}

/// Whether Windfoil's `R8Unorm` atlas fill pipeline should warm asynchronously in the background
/// when Windfoil is adopted on this adapter (hardware Vulkan on Linux/Android, hardware DX12 on
/// Windows; skipped on CPU/software rasterizers).
#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
pub(crate) const fn should_warm_fill_pipeline(
    backend: rune_gpu::Backend,
    device_type: rune_gpu::DeviceType,
) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        crate::variant::should_build_vulkan_pinned(backend, device_type)
    }
    #[cfg(target_os = "windows")]
    {
        matches!(backend, rune_gpu::Backend::Dx12)
            && !matches!(device_type, rune_gpu::DeviceType::Cpu)
    }
}

/// Compiles the Windfoil `R8Unorm` atlas fill pipeline on Windows DX12 via
/// `FillPass::build_pipeline` (which prefers the precompiled `Kind::Glyph`-pinned DXBC fragment
/// when fresh and falls back to `shader`), honoring `cancel` before acquiring `DX12_PSO_LOCK`.
#[cfg(target_os = "windows")]
fn build_windows_fill_pipeline(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    shader: &crate::dxbc::Shaders,
    cancel: &AtomicBool,
) -> Option<rune_gpu::RenderPipeline> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    crate::shader_check::checked_sync(device, || {
        crate::fill::FillPass::build_pipeline(device, layout, shader)
    })
    .ok()
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
fn make_fill_warmup_work(
    weak_cache: std::sync::Weak<DevicePipelineCache>,
    key: UberKey,
    device: rune_gpu::Device,
    layout: rune_gpu::PipelineLayout,
    shader: crate::dxbc::Shaders,
) -> FillWork<rune_gpu::RenderPipeline> {
    let device_flush = device.clone();
    FillWork {
        build: Box::new(move |cancel| {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                build_vulkan_fill_pipeline(&device, &layout, &shader, cancel)
            }
            #[cfg(target_os = "windows")]
            {
                build_windows_fill_pipeline(&device, &layout, &shader, cancel)
            }
        }),
        publish: Box::new(move |pipeline| match weak_cache.upgrade() {
            Some(c) => c.put_fill_pipeline_returning_displaced(key, pipeline),
            None => FillPublishOutcome::Rejected(pipeline),
        }),
        post_publish: Box::new(move || {
            super::super::flush_pipeline_cache_async(&device_flush);
        }),
    }
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
impl DevicePipelineCache {
    /// Inserts a compiled fill pipeline into `store.fill_pipelines`, distinguishing concurrent
    /// eviction (`FillPublishOutcome::Rejected`) from a live write
    /// (`FillPublishOutcome::Published`) so GPU handles drop outside all locks.
    pub(crate) fn put_fill_pipeline_returning_displaced(
        &self,
        key: UberKey,
        value: rune_gpu::RenderPipeline,
    ) -> FillPublishOutcome<rune_gpu::RenderPipeline> {
        let mut value = Some(value);
        match self.write(|s| {
            s.note_compiled();
            s.fill_pipelines
                .insert(key, value.take().expect("value taken once"))
        }) {
            Some(displaced) => FillPublishOutcome::Published(displaced),
            None => FillPublishOutcome::Rejected(
                value.expect("value untouched when write rejected by eviction"),
            ),
        }
    }

    /// Submits pre-approved background `R8Unorm` fill-pipeline warmup for `key` onto this device's
    /// single-flight coordinator, preferring `Kind::Glyph`-specialized WGSL and scheduling an
    /// async disk-cache flush on publish.
    pub(crate) fn submit_fill_pipeline_warmup(
        self: &Arc<Self>,
        key: UberKey,
        device: rune_gpu::Device,
        layout: rune_gpu::PipelineLayout,
        shader: crate::dxbc::Shaders,
    ) {
        let cache_check = Arc::clone(self);
        let weak_cache = Arc::downgrade(self);
        self.fill_coordinator.submit(
            key,
            || cache_check.get_fill_pipeline(key),
            move || make_fill_warmup_work(weak_cache, key, device, layout, shader),
        );
    }

    /// Submits speculative background `R8Unorm` fill-pipeline warmup ahead of the main Windfoil
    /// color pipeline on cold Vulkan launches.
    ///
    /// Returns `Some(FillApprovalGuard)` when a new job was enqueued; the worker compiles in
    /// parallel immediately but publishes only after [`FillApprovalGuard::approve`]. Returns
    /// `None` when `key` is already cached, already in flight, shut down, or spawning failed.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn submit_fill_pipeline_warmup_early(
        self: &Arc<Self>,
        key: UberKey,
        device: rune_gpu::Device,
        layout: rune_gpu::PipelineLayout,
        shader: crate::dxbc::Shaders,
    ) -> Option<FillApprovalGuard> {
        let cache_check = Arc::clone(self);
        let weak_cache = Arc::downgrade(self);
        self.fill_coordinator.submit_gated(
            key,
            || cache_check.get_fill_pipeline(key),
            move || make_fill_warmup_work(weak_cache, key, device, layout, shader),
        )
    }
}
