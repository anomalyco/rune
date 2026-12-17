//! Fail-closed descriptor upload caching for physical layer targets and shared buffer slabs.
//!
//! Each physical GPU descriptor slot (shared `LayerSlabs` projection/quad slots and
//! `ScrollFade::blur` strip uniform/quad buffers) tracks its last staged bytes, `Staging::lost()`
//! and uncaptured-error generations, and a lazily allocated lock-free [`SlotSync`] shared with
//! `CommandEncoder::on_submitted_work_done` guards.
//!
//! Staged writes are never treated as resident until their flushing encoder completes on a live
//! attached GPU with zero conflicting outstanding writers (held or in-flight) and matching
//! queue-submission order (`last_submitted_epoch == epoch` and
//! `completed_submit_seq >= required_submit_seq`). Canceled frames, dropped unsubmitted encoders,
//! held encoders, late-submitted conflicting encoders, out-of-order callbacks, trims before flush,
//! rejected submissions, detached renderers, device loss, rebinds, `give_back`, and spare/tile
//! recycling all fail closed and upload unconditionally.

#![cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]

mod registry;
mod slot;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::{Instance, Renderer};

#[doc(hidden)]
pub use registry::{
    OutstandingEncoderGuard, ParkedGuard, ParkedGuards, ParkedGuardsIter,
    TrackedDescriptorRegistry, confirm_tracked_encoder, drop_tracked_encoder,
    register_tracked_encoder,
};
pub use slot::{DescriptorSlot, SlotMeta, SlotSync};

pub const PROJECTION_BYTES: usize = 16;
pub const QUAD_BYTES: usize = 128;
pub const SCROLL_FADE_BLUR_UNIFORM_BYTES: usize = 64;

const _: () = {
    assert!(std::mem::size_of::<[f32; 4]>() == PROJECTION_BYTES);
    assert!(std::mem::size_of::<Instance>() == QUAD_BYTES);
};

/// Per-frame lock-free validity snapshot for descriptor upload caching.
///
/// Like `upload/block_hash.rs`, `Renderer` assumes standard in-order frame submission without
/// caller-swallowed submit errors (such as a manual `push_error_scope` around `queue.submit`
/// that silently suppresses a rejected submission). Within that contract, `lost_gen`,
/// `error_gen`, and `device_lost` keep descriptor reuse fail-closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescriptorCtx {
    /// Monotonic count of dropped unsubmitted staging chunks (`Staging::lost()`).
    pub lost_gen: u64,
    /// Monotonic count of uncaptured GPU device errors (`GpuHost::error_gen()`).
    pub error_gen: u64,
    /// Lock-free fail-closed gate: `true` when `GpuHost::is_lost()` is set OR no `GpuHost` is
    /// attached (preventing detached renderers from skipping without loss/error observability).
    pub device_lost: bool,
}

impl DescriptorCtx {
    /// Captures the lock-free descriptor validity context from `renderer` and `staging`.
    ///
    /// Error-scope safety:
    /// - Surface renderers (`draws_surfaces = true`) install `on_uncaptured_error` via
    ///   `GpuCallbacks`, advancing `error_gen` on any uncaptured validation, OOM, or internal
    ///   error (including rejected submissions whose `on_submitted_work_done` still fires).
    /// - Headless `Gpu` renderers keep wgpu's default panicking uncaptured-error handler outside
    ///   Rune's internal shader/pipeline probing scopes (never around frame `queue.submit`).
    /// - Standalone `Renderer::new` instances without `attach_gpu` (`gpu_host.is_none()`) cannot
    ///   observe device loss or uncaptured errors, so they fail closed (`device_lost = true`).
    /// - Pure unit tests exercise [`DescriptorSlot`] directly with an explicit [`DescriptorCtx`].
    #[inline]
    pub fn from_renderer(renderer: &Renderer, staging: &rune_staging::Staging) -> Self {
        let Some(hooks) = &renderer.host_hooks else {
            return Self {
                lost_gen: staging.lost(),
                error_gen: 0,
                device_lost: true,
            };
        };
        Self {
            lost_gen: staging.lost(),
            error_gen: hooks.error_gen(),
            device_lost: hooks.is_lost(),
        }
    }
}

/// Completion/drop guard attached to one `CommandEncoder::on_submitted_work_done` callback.
pub struct BatchGuard {
    /// Pending submissions `(sync, epoch, submit_seq)`; drained in place by `complete` (making
    /// subsequent `complete` calls and `Drop` no-ops without a separate `completed: bool` flag).
    entries: Vec<(Arc<SlotSync>, u32, u32)>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<BatchGuard>() <= 24);
    assert!(std::mem::size_of::<Option<BatchGuard>>() <= 24);
};

impl BatchGuard {
    #[inline]
    pub fn complete(&mut self) {
        for (sync, epoch, submit_seq) in self.entries.drain(..) {
            sync.on_complete(epoch, submit_seq);
        }
    }
}

impl Drop for BatchGuard {
    fn drop(&mut self) {
        for (sync, epoch, _) in self.entries.drain(..) {
            sync.on_drop(epoch);
        }
    }
}

#[derive(Default)]
struct PendingBatch {
    /// Staged `(sync, epoch, submit_seq)` entries (`submit_seq == 0` until stamped in place by
    /// `DescriptorCommit::take_pending`, avoiding a second `Vec` allocation on flush).
    entries: Vec<(Arc<SlotSync>, u32, u32)>,
}

impl Drop for PendingBatch {
    fn drop(&mut self) {
        for (sync, epoch, _) in self.entries.drain(..) {
            sync.on_drop(epoch);
        }
    }
}

static NEXT_RENDERER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[doc(hidden)]
pub type TrackedDescriptorTable =
    Arc<Mutex<TrackedDescriptorRegistry<crate::layers_core::encode_tracker::EncoderKey>>>;

/// Per-renderer batch tracker for staged layer descriptor writes.
///
/// Pending entries stay intact across trims and invalidations while `Staging` still retains their
/// copies, and drain only when flushed onto a `CommandEncoder` (via [`Self::attach_to_encoder`])
/// or when the owning `Renderer` drops.
pub struct DescriptorCommit {
    renderer_id: u64,
    has_pending: AtomicBool,
    pending: Mutex<PendingBatch>,
    tracked: std::sync::OnceLock<TrackedDescriptorTable>,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub writes: u64,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub skips: u64,
}

impl Default for DescriptorCommit {
    fn default() -> Self {
        Self {
            renderer_id: NEXT_RENDERER_ID.fetch_add(1, Ordering::Relaxed),
            has_pending: AtomicBool::new(false),
            pending: Mutex::new(PendingBatch::default()),
            tracked: std::sync::OnceLock::new(),
            #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
            writes: 0,
            #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
            skips: 0,
        }
    }
}

impl DescriptorCommit {
    /// Process-unique monotonic identity of the `Renderer` owning this descriptor commit tracker.
    #[inline]
    #[doc(hidden)]
    pub fn renderer_id(&self) -> u64 {
        self.renderer_id
    }

    /// Returns this renderer's isolated tracked-encoder descriptor table, creating it lazily on
    /// first use so independent `wgpu::Instance`s / renderers can never collide on `EncoderKey`.
    #[inline]
    #[doc(hidden)]
    pub fn tracked_table(&self) -> TrackedDescriptorTable {
        Arc::clone(
            self.tracked
                .get_or_init(|| Arc::new(Mutex::new(TrackedDescriptorRegistry::default()))),
        )
    }
    /// Records one staged slot write into the current unflushed batch without locking (`&mut self`).
    #[inline]
    pub fn record_write(&mut self, sync: &Arc<SlotSync>, epoch: u32) {
        let batch = self.pending.get_mut().unwrap_or_else(|e| e.into_inner());
        batch.entries.push((Arc::clone(sync), epoch, 0));
        self.has_pending.store(true, Ordering::Release);
    }

    #[inline]
    pub fn note(&mut self, wrote: bool) {
        #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
        if wrote {
            self.writes += 1;
        } else {
            self.skips += 1;
        }
        #[cfg(not(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
        let _ = wrote;
    }

    /// Stages `value`'s raw bytes into `buffer` via `staging` unless those exact bytes are already
    /// proven resident on the GPU for this physical buffer with zero conflicting outstanding writers.
    #[inline]
    pub fn write_pod<const N: usize, T: bytemuck::Pod>(
        &mut self,
        slot: &mut DescriptorSlot<N>,
        staging: &rune_staging::Staging,
        buffer: &rune_gpu::Buffer,
        value: &T,
        ctx: DescriptorCtx,
    ) -> bool {
        let next = bytemuck::bytes_of(value);
        let wrote = if slot.needs_upload(next, ctx, self) {
            staging.write_buffer(buffer, 0, next);
            true
        } else {
            false
        };
        self.note(wrote);
        wrote
    }

    /// Synchronously drains and confirms any staged descriptor batch without attaching an
    /// `encoder.on_submitted_work_done` callback.
    ///
    /// Sound on `wasm32` (where `Staging::write_buffer` dispatches straight to
    /// `GPUQueue.writeBuffer` in submission order ahead of `submit_tracked`) and whenever
    /// synchronous queue submission order already guarantees write visibility.
    #[inline]
    pub fn confirm_pending(&self) -> bool {
        if let Some(mut guard) = self.take_pending() {
            guard.complete();
            true
        } else {
            false
        }
    }

    /// Drains any staged descriptor batch, stamps monotonic `submit_seq` + `last_submitted_epoch`
    /// synchronously, and settles it without redundant completion callbacks:
    /// - On `wasm32`, confirms synchronously (writes already landed in queue order via
    ///   `GPUQueue.writeBuffer`), emitting zero `GPUQueue.onSubmittedWorkDone` JS Promises.
    /// - On native, parks the [`BatchGuard`] on the active `TrackedEncoder` so
    ///   `Renderer::submit_tracked` confirms it synchronously after `Queue::submit` (and
    ///   `TrackedEncoder::drop` aborts it if dropped unsubmitted), avoiding per-frame
    ///   `on_submitted_work_done` callbacks for `clear_quad` and layer slab writes. Unregistered
    ///   raw `wgpu::CommandEncoder`s record a `Weak` handle alongside their
    ///   `encoder.on_submitted_work_done` callback so `Renderer::submit` still confirms them
    ///   synchronously after `Queue::submit`, while dropping the encoder unsubmitted runs
    ///   `BatchGuard::drop` immediately.
    ///
    /// Steady frames with zero staged descriptor writes return after one atomic load.
    #[inline]
    pub fn attach_to_encoder(&self, encoder: &mut rune_gpu::CommandEncoder) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = encoder;
            self.confirm_pending();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(guard) = self.take_pending() {
            let key = crate::layers_core::encode_tracker::EncoderKey::from_encoder(encoder);
            let table = self
                .tracked
                .get_or_init(|| Arc::new(Mutex::new(TrackedDescriptorRegistry::default())));
            let shared = {
                let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
                match reg.try_park(&key, guard) {
                    Ok(()) => None,
                    Err(guard) => Some(reg.park_raw(key, guard)),
                }
            };
            if let Some(arc) = shared {
                encoder.on_submitted_work_done(move || {
                    arc.lock().unwrap_or_else(|e| e.into_inner()).complete();
                });
            }
        }
    }

    /// Tracks `encoder` in `counter` until submitted (`Renderer::submit*` /
    /// `on_submitted_work_done`) or dropped unsubmitted so `Renderer::prepare` rotates GPU vertex
    /// and style buffers whenever any drawn encoder is still held unsubmitted.
    #[inline]
    pub fn track_outstanding_encoder(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        counter: &Arc<AtomicUsize>,
    ) {
        let key = crate::layers_core::encode_tracker::EncoderKey::from_encoder(encoder);
        let table = self
            .tracked
            .get_or_init(|| Arc::new(Mutex::new(TrackedDescriptorRegistry::default())));
        let shared = {
            let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
            if reg.try_park_outstanding(&key, counter) {
                None
            } else {
                reg.park_raw_outstanding(key, counter)
            }
        };
        if let Some(arc) = shared {
            encoder.on_submitted_work_done(move || {
                arc.lock().unwrap_or_else(|e| e.into_inner()).release();
            });
        }
    }

    #[inline]
    pub fn take_pending(&self) -> Option<BatchGuard> {
        if !self.has_pending.load(Ordering::Acquire) {
            return None;
        }
        let mut entries = {
            let mut batch = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            self.has_pending.store(false, Ordering::Release);
            std::mem::take(&mut batch.entries)
        };
        if entries.is_empty() {
            return None;
        }
        for (sync, epoch, seq) in &mut entries {
            *seq = sync.on_submit(*epoch);
        }
        Some(BatchGuard { entries })
    }

    #[inline]
    pub fn has_pending(&self) -> bool {
        self.has_pending.load(Ordering::Acquire)
    }
}

impl Renderer {
    /// Lock-free device-lost check (single `AtomicBool`, never locks the terminal-latch list).
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[inline]
    pub fn device_lost(&self) -> bool {
        self.host_hooks.as_ref().is_some_and(|h| h.is_lost())
    }

    /// Lock-free descriptor cache context combining `Staging::lost()` and uncaptured GPU errors.
    #[inline]
    pub fn descriptor_ctx(&self, staging: &rune_staging::Staging) -> DescriptorCtx {
        DescriptorCtx::from_renderer(self, staging)
    }

    /// Lock-free descriptor validity context sampled from `&self` during draw/encode.
    #[inline]
    #[doc(hidden)]
    pub fn live_descriptor_ctx(&self) -> DescriptorCtx {
        let lost_gen = self.uploads.staging.as_ref().map_or(0, rune_staging::Staging::lost);
        match &self.host_hooks {
            Some(hooks) => DescriptorCtx {
                lost_gen,
                error_gen: hooks.error_gen(),
                device_lost: hooks.is_lost(),
            },
            None => DescriptorCtx {
                lost_gen,
                error_gen: 0,
                device_lost: true,
            },
        }
    }

    /// Residency check tuple `(lost_gen, error_gen, device_lost)` for partial-damage blur reuse.
    #[inline]
    #[doc(hidden)]
    pub fn partial_blur_residency_ctx(&self) -> (u64, u64, bool) {
        let lost_gen = self.uploads.staging.as_ref().map_or(0, rune_staging::Staging::lost);
        match &self.host_hooks {
            Some(hooks) => (lost_gen, hooks.error_gen(), hooks.is_lost()),
            None => (lost_gen, 0, false),
        }
    }
}
