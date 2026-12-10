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

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::super::{Instance, LayerSpec, LayerTransform, Renderer};
use super::{Layers, Target};

pub const PROJECTION_BYTES: usize = 16;
pub const QUAD_BYTES: usize = 128;
pub const SCROLL_FADE_BLUR_UNIFORM_BYTES: usize = 64;

const STATE_EMPTY: u8 = 0;
const STATE_INVALIDATED: u8 = 1;
const STATE_VALID: u8 = 2;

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

/// Lock-free per-physical-slot synchronization shared between one [`SlotMeta`] and the
/// `on_submitted_work_done` guards of encoders that wrote to that physical GPU buffer slot.
///
/// Allocated lazily once per physical GPU slot and retained across invalidation and target
/// recycling so held encoders targeting the same physical GPU memory are never forgotten.
#[derive(Default)]
pub struct SlotSync {
    /// Total staged writes to this physical slot whose flushing encoder has neither completed on
    /// the GPU nor dropped unsubmitted.
    total_outstanding: AtomicU32,
    /// Monotonic non-zero submission sequence counter stamped synchronously at attach/submit time.
    /// Saturates to `0` (fail-closed) at `u32::MAX`.
    next_submit_seq: AtomicU32,
    /// Packed `(current_value_epoch << 32) | same_epoch_outstanding`.
    epoch_and_same: AtomicU64,
    /// Packed `(required_submit_seq << 32) | last_submitted_epoch`, stamped synchronously in
    /// `on_submit` (before any completion callback can run). Consecutive same-epoch submissions
    /// preserve `required_submit_seq` at the start of the uninterrupted run so pipelined frames
    /// converge once the earliest same-epoch encoder completes; any epoch switch overwrites both
    /// fields synchronously. `last_submitted_epoch == 0` means cleared/invalidated (fail closed).
    last_submitted: AtomicU64,
    /// Highest `submit_seq` whose `on_submitted_work_done` callback has completed on the GPU.
    completed_submit_seq: AtomicU32,
}

impl SlotSync {
    #[inline]
    fn pack(hi: u32, lo: u32) -> u64 {
        (u64::from(hi) << 32) | u64::from(lo)
    }

    #[inline]
    fn current_epoch(&self) -> u32 {
        (self.epoch_and_same.load(Ordering::Acquire) >> 32) as u32
    }

    /// Returns `Some(required_submit_seq)` iff zero conflicting unsubmitted or in-flight writers
    /// remain (`total == same` at `epoch`) and the most recent submission on this slot actually
    /// wrote `epoch` (`req_seq != 0 && last_submitted_epoch == epoch`).
    #[inline]
    fn submitted_req_seq(&self, epoch: u32) -> Option<u32> {
        if epoch == 0 {
            return None;
        }
        // Acquire `total_outstanding` first (paired with `on_complete`/`on_drop`'s final Release
        // fetch_sub): observing zero conflicting writers guarantees `last_submitted` and
        // `completed_submit_seq` reflect every prior completion.
        let total = self.total_outstanding.load(Ordering::Acquire);
        let packed = self.epoch_and_same.load(Ordering::Acquire);
        let same = packed as u32;
        let submitted = self.last_submitted.load(Ordering::Acquire);
        let req_seq = (submitted >> 32) as u32;
        let last_sub_epoch = submitted as u32;
        (total == same
            && (packed >> 32) as u32 == epoch
            && req_seq != 0
            && last_sub_epoch == epoch)
            .then_some(req_seq)
    }

    #[inline]
    fn is_submitted(&self, epoch: u32) -> bool {
        self.submitted_req_seq(epoch).is_some()
    }

    /// True iff [`Self::is_submitted`] holds AND a submission at or after the latest transition to
    /// `epoch` has completed on the GPU (`completed_submit_seq >= required_submit_seq`).
    #[inline]
    fn is_confirmed(&self, epoch: u32) -> bool {
        self.submitted_req_seq(epoch)
            .is_some_and(|req_seq| self.completed_submit_seq.load(Ordering::Acquire) >= req_seq)
    }

    #[inline]
    fn begin_same_epoch(&self, epoch: u32) {
        self.total_outstanding.fetch_add(1, Ordering::AcqRel);
        let mut cur = self.epoch_and_same.load(Ordering::Acquire);
        loop {
            debug_assert_eq!((cur >> 32) as u32, epoch);
            let next = Self::pack(epoch, (cur as u32).saturating_add(1));
            match self.epoch_and_same.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn begin_new_epoch(&self, new_epoch: u32) {
        self.total_outstanding.fetch_add(1, Ordering::AcqRel);
        self.epoch_and_same
            .store(Self::pack(new_epoch, 1), Ordering::Release);
    }

    #[inline]
    fn clear_confirmed(&self) {
        self.last_submitted.store(0, Ordering::Release);
    }

    /// Stamps queue submission order synchronously when the batch is attached to an encoder.
    #[inline]
    fn on_submit(&self, batch_epoch: u32) -> u32 {
        let seq = loop {
            let cur = self.next_submit_seq.load(Ordering::Relaxed);
            if cur == u32::MAX {
                self.last_submitted.store(0, Ordering::Release);
                return 0;
            }
            let next = cur + 1;
            if self
                .next_submit_seq
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break next;
            }
        };
        let mut cur = self.last_submitted.load(Ordering::Acquire);
        loop {
            let cur_seq = (cur >> 32) as u32;
            let cur_epoch = cur as u32;
            if cur_epoch == batch_epoch && cur_seq != 0 {
                break;
            }
            let next = Self::pack(seq, batch_epoch);
            match self.last_submitted.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        seq
    }

    #[inline]
    fn decrement_same_if_matching(&self, batch_epoch: u32) {
        let mut cur = self.epoch_and_same.load(Ordering::Acquire);
        while (cur >> 32) as u32 == batch_epoch {
            let same = cur as u32;
            if same == 0 {
                break;
            }
            let next = Self::pack(batch_epoch, same - 1);
            match self.epoch_and_same.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn on_complete(&self, batch_epoch: u32, submit_seq: u32) {
        if submit_seq != 0 {
            let cur = self.last_submitted.load(Ordering::Acquire);
            let cur_epoch = cur as u32;
            if cur_epoch == batch_epoch {
                self.completed_submit_seq
                    .fetch_max(submit_seq, Ordering::Release);
            } else if cur_epoch != 0 {
                // A conflicting epoch completed while another epoch was last submitted (for
                // example a held encoder submitted late out of attach order): fail closed so the
                // overwritten epoch re-uploads unconditionally.
                let _cleared = self.last_submitted.compare_exchange(
                    cur,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        self.decrement_same_if_matching(batch_epoch);
        self.total_outstanding.fetch_sub(1, Ordering::Release);
    }

    #[inline]
    fn on_drop(&self, batch_epoch: u32) {
        self.decrement_same_if_matching(batch_epoch);
        self.total_outstanding.fetch_sub(1, Ordering::Release);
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

/// Shared fail-closed confirmation metadata for one physical descriptor slot (either inline in
/// [`DescriptorSlot`] or parallel to contiguous CPU mirrors in `LayerSlabs`).
#[derive(Default)]
pub struct SlotMeta {
    lost_gen: u64,
    error_gen: u64,
    epoch: u32,
    state: u8,
    sync: Option<Arc<SlotSync>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SlotMeta>() <= 32);
};

impl SlotMeta {
    #[inline]
    pub const fn new() -> Self {
        Self {
            lost_gen: 0,
            error_gen: 0,
            epoch: 0,
            state: STATE_EMPTY,
            sync: None,
        }
    }

    #[inline]
    pub fn has_bytes(&self) -> bool {
        self.state != STATE_EMPTY
    }

    #[inline]
    pub fn is_valid_for(&self, ctx: DescriptorCtx) -> bool {
        !ctx.device_lost
            && self.state == STATE_VALID
            && self.lost_gen == ctx.lost_gen
            && self.error_gen == ctx.error_gen
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: DescriptorCtx) -> bool {
        self.is_valid_for(ctx)
            && self
                .sync
                .as_ref()
                .is_some_and(|s| s.is_confirmed(self.epoch))
    }

    /// True iff this physical slot is valid for `ctx`, has no conflicting-epoch writers, and its
    /// most recent submission wrote `self.epoch`.
    #[inline]
    pub fn is_submitted_for(&self, ctx: DescriptorCtx) -> bool {
        self.is_valid_for(ctx)
            && self
                .sync
                .as_ref()
                .is_some_and(|s| s.is_submitted(self.epoch))
    }

    /// Invalidates confirmation while retaining cached bytes and `sync` (for held encoders).
    #[inline]
    pub fn invalidate(&mut self) {
        if self.state == STATE_VALID {
            self.state = STATE_INVALIDATED;
        }
        if let Some(sync) = &self.sync {
            sync.clear_confirmed();
        }
    }

    /// Marks that this slot holds staged bytes while forcing it unconfirmed (`STATE_INVALIDATED`)
    /// so slab growth still re-uploads it and `is_confirmed_for` remains `false`.
    #[inline]
    pub fn mark_unconfirmed_bytes(&mut self) {
        self.state = STATE_INVALIDATED;
        if let Some(sync) = &self.sync {
            sync.clear_confirmed();
        }
    }

    /// Resets cached identity when recycling a physical target/slot while retaining `sync` and
    /// monotonic `epoch` so held encoders targeting the same physical GPU slot still invalidate it.
    #[inline]
    pub fn reset(&mut self) {
        self.state = STATE_EMPTY;
        if let Some(sync) = &self.sync {
            sync.clear_confirmed();
        }
    }

    /// Detaches the old physical buffer's `SlotSync` after slab growth allocates a fresh GPU buffer.
    #[inline]
    pub fn on_new_buffer(&mut self) {
        self.sync = None;
    }

    #[inline]
    fn next_epoch(&mut self) -> u32 {
        let mut next = self.epoch.wrapping_add(1);
        if next == 0 {
            next = 1;
        }
        self.epoch = next;
        next
    }

    /// Advances this slot to a fresh valid epoch for newly staged bytes.
    #[inline]
    pub fn stage_new_value(&mut self, ctx: DescriptorCtx) -> u32 {
        self.lost_gen = ctx.lost_gen;
        self.error_gen = ctx.error_gen;
        self.state = STATE_VALID;
        self.next_epoch()
    }

    /// Records a physical GPU write flushed into `staging` for this slot (including coalesced
    /// neighbor or gap slots inside a slab dirty range).
    #[inline]
    pub fn record_flushed_write(&mut self, ctx: DescriptorCtx, commit: &mut DescriptorCommit) {
        if self.is_valid_for(ctx) {
            let sync = self
                .sync
                .get_or_insert_with(|| Arc::new(SlotSync::default()));
            if sync.current_epoch() == self.epoch {
                sync.begin_same_epoch(self.epoch);
            } else {
                sync.begin_new_epoch(self.epoch);
            }
            commit.record_write(sync, self.epoch);
        } else {
            let gap_epoch = self.next_epoch();
            let sync = self
                .sync
                .get_or_insert_with(|| Arc::new(SlotSync::default()));
            sync.begin_new_epoch(gap_epoch);
            commit.record_write(sync, gap_epoch);
        }
    }
}

/// Exact-byte upload cache for one fixed-size physical GPU descriptor buffer (`N` bytes).
pub struct DescriptorSlot<const N: usize> {
    bytes: [u8; N],
    meta: SlotMeta,
}

impl<const N: usize> Default for DescriptorSlot<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> DescriptorSlot<N> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            bytes: [0u8; N],
            meta: SlotMeta::new(),
        }
    }

    /// Invalidates confirmation while retaining `sync` for held encoders targeting this buffer.
    #[inline]
    pub fn invalidate(&mut self) {
        self.meta.invalidate();
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: DescriptorCtx) -> bool {
        self.meta.is_confirmed_for(ctx)
    }

    /// Returns `true` when `next` (`N` exact raw bytes) must be uploaded to the GPU buffer.
    #[inline]
    pub fn needs_upload(
        &mut self,
        next: &[u8],
        ctx: DescriptorCtx,
        commit: &mut DescriptorCommit,
    ) -> bool {
        if ctx.device_lost || next.len() != N {
            self.meta.invalidate();
            return true;
        }
        let same_value = self.meta.is_valid_for(ctx) && self.bytes.as_slice() == next;
        if same_value {
            if self.meta.is_confirmed_for(ctx) {
                return false;
            }
            let sync = self
                .meta
                .sync
                .get_or_insert_with(|| Arc::new(SlotSync::default()));
            if sync.current_epoch() == self.meta.epoch {
                sync.begin_same_epoch(self.meta.epoch);
            } else {
                sync.begin_new_epoch(self.meta.epoch);
            }
            commit.record_write(sync, self.meta.epoch);
            return true;
        }
        self.bytes.copy_from_slice(next);
        let epoch = self.meta.stage_new_value(ctx);
        let sync = self
            .meta
            .sync
            .get_or_insert_with(|| Arc::new(SlotSync::default()));
        sync.begin_new_epoch(epoch);
        commit.record_write(sync, epoch);
        true
    }
}

impl Target {
    /// Resets cached identity, render-reuse, and page bindings before recycling this physical
    /// target into `spare` or `recycled`.
    #[inline]
    pub fn recycle(&mut self) {
        self.cache = None;
        self.cached_images.clear();
        self.invalidate_render_reuse();
        self.clear_page_bindings();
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
    }

    /// Resets all layer content, reuse, blur-uniform, and descriptor caches after `Staging::lost()` grows.
    pub fn on_upload_loss(&mut self) {
        self.bump_atlas_content_gen();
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
