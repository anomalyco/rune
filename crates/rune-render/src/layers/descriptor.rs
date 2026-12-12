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

mod slot;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::super::{Instance, LayerSpec, LayerTransform, Renderer};
use super::{CompositeGlobalsState, Layers, Target};

pub use slot::{DescriptorSlot, SlotMeta, SlotSync};

pub const PROJECTION_BYTES: usize = 16;
pub const QUAD_BYTES: usize = 128;
pub const SCROLL_FADE_BLUR_UNIFORM_BYTES: usize = 64;

const _: () = {
    assert!(std::mem::size_of::<[f32; 4]>() == PROJECTION_BYTES);
    assert!(std::mem::size_of::<Instance>() == QUAD_BYTES);
    assert!(
        std::mem::size_of::<super::scroll_fade_blur::ScrollFadeBlurUniforms>()
            == SCROLL_FADE_BLUR_UNIFORM_BYTES
    );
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

/// Per-renderer batch tracker for staged layer descriptor writes.
///
/// Pending entries stay intact across trims and invalidations while `Staging` still retains their
/// copies, and drain only when flushed onto a `CommandEncoder` (via [`Self::attach_to_encoder`])
/// or when the owning `Renderer` drops.
#[derive(Default)]
pub struct DescriptorCommit {
    has_pending: AtomicBool,
    pending: Mutex<PendingBatch>,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub writes: u64,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub skips: u64,
}

impl DescriptorCommit {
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
        buffer: &wgpu::Buffer,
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

    /// Drains any staged descriptor batch, stamps monotonic `submit_seq` + `last_submitted_epoch`
    /// synchronously, and attaches a [`BatchGuard`] to `encoder.on_submitted_work_done`.
    /// Steady frames with zero staged descriptor writes return after one atomic load.
    #[inline]
    pub fn attach_to_encoder(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Some(mut guard) = self.take_pending() {
            encoder.on_submitted_work_done(move || {
                guard.complete();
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

impl Target {
    /// Resets cached identity, render-reuse, blur scratch, and page bindings before recycling
    /// this physical target into `spare` or `recycled`.
    #[inline]
    pub fn recycle(&mut self) {
        self.cache = None;
        self.cached_images.clear();
        self.invalidate_render_reuse();
        self.clear_page_bindings();
        self.blur = None;
        if self.composite_globals.take().is_some() {
            self.composite_globals_state = CompositeGlobalsState::Stale;
        }
    }
}

impl Layers {
    /// Invalidates cached GPU descriptor confirmation on every live/retained/spare slab slot and
    /// scroll-fade-blur strip without clearing `descriptor_commit` (pending writes remain tracked
    /// as long as `Staging` retains their copies).
    pub fn forget_descriptors(&mut self) {
        self.slabs.invalidate_all();
        self.scroll_fade_blur.forget_descriptors();
        if let Some(m) = &mut self.mask {
            m.forget_descriptors();
        }
        if let Some(c) = &mut self.cutout {
            c.forget_descriptors();
        }
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare) {
            if let Some((_, cached)) = &mut t.composite_globals {
                *cached = [u32::MAX; 8];
            }
        }
    }

    /// Resets all layer content, reuse, blur-uniform, and descriptor caches after `Staging::lost()` grows.
    pub fn on_upload_loss(&mut self) {
        self.bump_atlas_structural_gen();
        self.bump_image_content_gen();
        self.invalidate_all_render_reuse();
        self.forget_blur_uniforms();
        self.forget_descriptors();
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn descriptor_writes(&self) -> u64 {
        self.descriptor_commit.writes
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn descriptor_skips(&self) -> u64 {
        self.descriptor_commit.skips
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

    /// Builds and stages the composite quad descriptor for layer `index` (`Cached` or `Render`).
    #[inline]
    pub fn write_layer_quad(
        &mut self,
        index: usize,
        rect: [f32; 4],
        cached_uv: bool,
        ctx: DescriptorCtx,
    ) {
        let layers = &mut self.layers;
        let l = layers.plan[index];
        let Some(t) = layers.targets[index].as_ref() else {
            return;
        };
        let mut quad = Instance::begin_layer(
            rect,
            l.clip,
            LayerSpec {
                opacity: l.opacity,
                blend: l.blend,
                ..Default::default()
            },
        );
        quad.fade = l.fade;
        if cached_uv {
            if (t.content_size[0] - rect[2]).abs() > 0.5
                || (t.content_size[1] - rect[3]).abs() > 0.5
            {
                quad.uv = [0.0, 0.0, t.content_size[0], t.content_size[1]];
            }
        } else {
            quad.radii = l.hole;
        }
        if let Some(lt) = l.turn {
            quad = quad.with_layer_transform(lt);
            if l.hw_bilinear && matches!(lt, LayerTransform::Affine(_)) {
                quad.fill[0] = 1.0;
            }
        }
        layers.slabs.write_quad_cached(
            t.slab_slot.index(),
            &quad,
            ctx,
            &mut layers.descriptor_commit,
        );
    }
}
