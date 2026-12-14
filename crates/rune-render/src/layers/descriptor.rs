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

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(any(not(target_arch = "wasm32"), test))]
use std::sync::Weak;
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

static NEXT_RENDERER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type TrackedDescriptorTable =
    Arc<Mutex<TrackedDescriptorRegistry<super::encode::EncoderKey>>>;

/// Per-renderer batch tracker for staged layer descriptor writes.
///
/// Pending entries stay intact across trims and invalidations while `Staging` still retains their
/// copies, and drain only when flushed onto a `CommandEncoder` (via [`Self::attach_to_encoder`])
/// or when the owning `Renderer` drops.
pub struct DescriptorCommit {
    renderer_id: u64,
    has_pending: AtomicBool,
    pending: Mutex<PendingBatch>,
    #[cfg(not(target_arch = "wasm32"))]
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
            #[cfg(not(target_arch = "wasm32"))]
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
    pub(crate) fn renderer_id(&self) -> u64 {
        self.renderer_id
    }

    /// Returns this renderer's isolated tracked-encoder descriptor table, creating it lazily on
    /// first use so independent `wgpu::Instance`s / renderers can never collide on `EncoderKey`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn tracked_table(&self) -> TrackedDescriptorTable {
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
    pub fn attach_to_encoder(&self, encoder: &mut wgpu::CommandEncoder) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = encoder;
            self.confirm_pending();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(guard) = self.take_pending() {
            let key = super::encode::EncoderKey::from_encoder(encoder);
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
        encoder: &mut wgpu::CommandEncoder,
        counter: &Arc<AtomicUsize>,
    ) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (encoder, counter);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let key = super::encode::EncoderKey::from_encoder(encoder);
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
        self.bump_image_structural_gen();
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

    /// Lock-free descriptor validity context sampled from `&self` during draw/encode.
    #[inline]
    pub(crate) fn live_descriptor_ctx(&self) -> DescriptorCtx {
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
    pub(crate) fn partial_blur_residency_ctx(&self) -> (u64, u64, bool) {
        let lost_gen = self.uploads.staging.as_ref().map_or(0, rune_staging::Staging::lost);
        match &self.host_hooks {
            Some(hooks) => (lost_gen, hooks.error_gen(), hooks.is_lost()),
            None => (lost_gen, 0, false),
        }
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

#[cfg(any(not(target_arch = "wasm32"), test))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Tracked,
    Raw,
}

/// RAII guard incremented when `flush_uploads` records into an encoder and decremented once
/// that encoder submits (`submit_tracked` / `submit` / `on_submitted_work_done`) or drops.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) struct OutstandingEncoderGuard {
    counter: Option<Arc<AtomicUsize>>,
}

#[cfg(any(not(target_arch = "wasm32"), test))]
impl OutstandingEncoderGuard {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter: Some(Arc::clone(counter)) }
    }

    #[inline]
    pub(crate) fn release(&mut self) {
        if let Some(counter) = self.counter.take() {
            counter.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
impl Drop for OutstandingEncoderGuard {
    #[inline]
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum ParkedGuard {
    Owned(BatchGuard),
    Shared(Weak<Mutex<BatchGuard>>),
    Outstanding(OutstandingEncoderGuard),
    SharedOutstanding(Weak<Mutex<OutstandingEncoderGuard>>),
}

#[cfg(any(not(target_arch = "wasm32"), test))]
impl ParkedGuard {
    #[inline]
    pub(crate) fn complete(&mut self) {
        match self {
            Self::Owned(guard) => guard.complete(),
            Self::Shared(weak) => {
                if let Some(arc) = weak.upgrade() {
                    arc.lock().unwrap_or_else(|e| e.into_inner()).complete();
                }
            }
            Self::Outstanding(guard) => guard.release(),
            Self::SharedOutstanding(weak) => {
                if let Some(arc) = weak.upgrade() {
                    arc.lock().unwrap_or_else(|e| e.into_inner()).release();
                }
            }
        }
    }

    #[inline]
    fn is_live(&self) -> bool {
        match self {
            Self::Owned(_) | Self::Outstanding(_) => true,
            Self::Shared(weak) => weak.strong_count() > 0,
            Self::SharedOutstanding(weak) => weak.strong_count() > 0,
        }
    }
}

/// Per-encoder table parking native [`BatchGuard`]s for live `TrackedEncoder` instances (and
/// weak handles for unregistered raw `wgpu::CommandEncoder`s) so `Renderer::submit_tracked` /
/// `Renderer::submit` confirms them synchronously after `Queue::submit` (and
/// `TrackedEncoder::drop` or raw encoder drop aborts them unconfirmed on unwind or abandonment).
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) struct TrackedDescriptorRegistry<K> {
    entries: Vec<(K, EntryKind, Vec<ParkedGuard>)>,
}

#[cfg(any(not(target_arch = "wasm32"), test))]
impl<K> Default for TrackedDescriptorRegistry<K> {
    #[inline]
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

#[cfg(any(not(target_arch = "wasm32"), test))]
impl<K: Eq> TrackedDescriptorRegistry<K> {
    fn prune_dead_raw(&mut self) {
        self.entries.retain_mut(|(_, kind, guards)| {
            if *kind == EntryKind::Raw {
                guards.retain(ParkedGuard::is_live);
                !guards.is_empty()
            } else {
                true
            }
        });
    }

    #[inline]
    pub(crate) fn register(&mut self, key: K) {
        self.prune_dead_raw();
        if let Some((_, kind, _)) = self.entries.iter_mut().find(|(k, _, _)| *k == key) {
            *kind = EntryKind::Tracked;
        } else {
            self.entries.push((key, EntryKind::Tracked, Vec::new()));
        }
    }

    #[inline]
    pub(crate) fn try_park(&mut self, key: &K, guard: BatchGuard) -> Result<(), BatchGuard> {
        if let Some((_, EntryKind::Tracked, guards)) =
            self.entries.iter_mut().find(|(k, _, _)| k == key)
        {
            guards.push(ParkedGuard::Owned(guard));
            Ok(())
        } else {
            Err(guard)
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn park_raw(&mut self, key: K, guard: BatchGuard) -> Arc<Mutex<BatchGuard>> {
        self.prune_dead_raw();
        let arc = Arc::new(Mutex::new(guard));
        let weak = Arc::downgrade(&arc);
        if let Some((_, _, guards)) = self.entries.iter_mut().find(|(k, _, _)| *k == key) {
            guards.push(ParkedGuard::Shared(weak));
        } else {
            self.entries.push((key, EntryKind::Raw, vec![ParkedGuard::Shared(weak)]));
        }
        arc
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn try_park_outstanding(&mut self, key: &K, counter: &Arc<AtomicUsize>) -> bool {
        if let Some((_, EntryKind::Tracked, guards)) =
            self.entries.iter_mut().find(|(k, _, _)| k == key)
        {
            if !guards.iter().any(|g| {
                matches!(g, ParkedGuard::Outstanding(_) | ParkedGuard::SharedOutstanding(_))
            }) {
                guards.push(ParkedGuard::Outstanding(OutstandingEncoderGuard::acquire(counter)));
            }
            true
        } else {
            false
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn park_raw_outstanding(
        &mut self,
        key: K,
        counter: &Arc<AtomicUsize>,
    ) -> Option<Arc<Mutex<OutstandingEncoderGuard>>> {
        self.prune_dead_raw();
        if let Some((_, _, guards)) = self.entries.iter_mut().find(|(k, _, _)| *k == key) {
            if guards
                .iter()
                .any(|g| matches!(g, ParkedGuard::SharedOutstanding(w) if w.strong_count() > 0))
            {
                return None;
            }
            let arc = Arc::new(Mutex::new(OutstandingEncoderGuard::acquire(counter)));
            guards.push(ParkedGuard::SharedOutstanding(Arc::downgrade(&arc)));
            return Some(arc);
        }
        let arc = Arc::new(Mutex::new(OutstandingEncoderGuard::acquire(counter)));
        self.entries.push((
            key,
            EntryKind::Raw,
            vec![ParkedGuard::SharedOutstanding(Arc::downgrade(&arc))],
        ));
        Some(arc)
    }

    #[inline]
    pub(crate) fn take(&mut self, key: &K) -> Vec<ParkedGuard> {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| k == key) {
            self.entries.swap_remove(pos).2
        } else {
            Vec::new()
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn register_tracked_encoder(
    table: &TrackedDescriptorTable,
    key: super::encode::EncoderKey,
) {
    let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
    reg.register(key);
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn confirm_tracked_encoder(
    table: &TrackedDescriptorTable,
    key: &super::encode::EncoderKey,
) {
    let guards = {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.take(key)
    };
    for mut guard in guards {
        guard.complete();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn drop_tracked_encoder(
    table: &TrackedDescriptorTable,
    key: &super::encode::EncoderKey,
) {
    let guards = {
        let mut reg = table.lock().unwrap_or_else(|e| e.into_inner());
        reg.take(key)
    };
    drop(guards);
}

#[cfg(test)]
#[path = "descriptor_tests.rs"]
mod descriptor_tests;
