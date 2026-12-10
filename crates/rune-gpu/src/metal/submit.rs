//! Submission: values on the shared event, the held frame buffer, staged writes, retirement of
//! what command buffers used, and the callbacks that wait on it.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{
    MTLAccelerationStructureCommandEncoder, MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLEvent, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLSharedEvent,
};
use objc2_quartz_core::CAMetalDrawable;
use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
use parking_lot::{Condvar, Mutex, MutexGuard};
use wgpu::custom::*;

use rune_core::machine::Effects;

use crate::lazy_init::{Effect, Subresource};
use super::encode::clear_subresource;
use super::resource::TextureRaw;
use super::{Obj, Shared};

/// Total `MTLBlitCommandEncoder` instances created across Metal devices in this process.
static BLIT_ENCODERS_CREATED: AtomicU64 = AtomicU64::new(0);

fn gpu_log_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| rune_core::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0"))
}

/// What a command buffer uses, kept alive until it completes, plus in-flight shared texture
/// usage guards decremented when the buffer retires or is dropped.
#[derive(Debug, Default)]
pub(super) struct Keep {
    objects: Vec<Arc<dyn Any + Send + Sync>>,
    texture_uses: Vec<Arc<AtomicUsize>>,
}

impl Keep {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Keep { objects: Vec::with_capacity(capacity), texture_uses: Vec::new() }
    }

    pub(super) fn push(&mut self, item: Arc<dyn Any + Send + Sync>) {
        self.objects.push(item);
    }

    pub(super) fn extend(&mut self, items: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>) {
        self.objects.extend(items);
    }

    pub(super) fn use_texture(&mut self, uses: &Arc<AtomicUsize>) {
        uses.fetch_add(1, Ordering::AcqRel);
        self.texture_uses.push(uses.clone());
    }

    pub(super) fn texture_use_count(&self, uses: &Arc<AtomicUsize>) -> usize {
        self.texture_uses.iter().filter(|u| Arc::ptr_eq(u, uses)).count()
    }

    pub(super) fn uses_texture(&self, uses: &Arc<AtomicUsize>) -> bool {
        self.texture_uses.iter().any(|u| Arc::ptr_eq(u, uses))
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        self.objects.append(&mut other.objects);
        self.texture_uses.append(&mut other.texture_uses);
    }

    pub(super) fn clear(&mut self) {
        for uses in self.texture_uses.drain(..) {
            uses.fetch_sub(1, Ordering::AcqRel);
        }
        self.objects.clear();
    }

    pub(super) fn capacity(&self) -> usize {
        self.objects.capacity() + self.texture_uses.capacity()
    }

    #[cfg(test)]
    pub(super) fn as_ptr(&self) -> *const Arc<dyn Any + Send + Sync> {
        self.objects.as_ptr()
    }
}

impl Drop for Keep {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Frames the CPU may run ahead of the GPU by default (3-drawable triple buffering).
pub(super) const IN_FLIGHT: usize = 2;

/// Slice length used by the off-thread pace waiter so device loss, command-buffer errors, or
/// teardown wake promptly without polling busy loops.
const PACE_WAIT_SLICE_MS: u64 = 50;

/// A presented frame tracked for per-surface in-flight pacing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FrameEntry {
    pub(super) surface_id: u64,
    pub(super) value: u64,
}

/// Optional wake callback registered on a `MetalSurface` and snapshotted at arm time into an
/// [`ArmedPaceWake`].
#[derive(Clone)]
pub(super) enum PaceWake {
    Plain(Arc<dyn Fn() + Send + Sync>),
    /// Captures the live retry ticket at `arm_pace_wake` time so a completion leaving `PaceWaiter`
    /// before a fallback acquire advances the ticket can only ever post the ticket it armed on.
    Ticketed {
        ticket: Arc<AtomicU64>,
        wake: Arc<dyn Fn(u64) + Send + Sync>,
    },
}

/// Arm-time snapshot of a [`PaceWake`] stored in `PaceWaitTarget` and fired off-thread.
pub(super) enum ArmedPaceWake {
    Plain(Arc<dyn Fn() + Send + Sync>),
    Ticketed {
        ticket: u64,
        wake: Arc<dyn Fn(u64) + Send + Sync>,
    },
}

impl PaceWake {
    pub(super) fn new(f: Arc<dyn Fn() + Send + Sync>) -> Self { Self::Plain(f) }

    pub(super) fn ticketed(ticket: Arc<AtomicU64>, wake: Arc<dyn Fn(u64) + Send + Sync>) -> Self {
        Self::Ticketed { ticket, wake }
    }

    /// Captures the active ticket (if ticketed) at the moment the waiter is armed.
    pub(super) fn arm(&self) -> ArmedPaceWake {
        match self {
            Self::Plain(f) => ArmedPaceWake::Plain(Arc::clone(f)),
            Self::Ticketed { ticket, wake } => ArmedPaceWake::Ticketed {
                ticket: ticket.load(Ordering::Acquire),
                wake: Arc::clone(wake),
            },
        }
    }
}

impl ArmedPaceWake {
    fn run(&self) {
        match self {
            Self::Plain(f) => f(),
            Self::Ticketed { ticket, wake } => wake(*ticket),
        }
    }
}

impl std::fmt::Debug for PaceWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PaceWake")
    }
}

struct PaceWaitTarget {
    surface_id: u64,
    value: u64,
    wake: Option<ArmedPaceWake>,
}

#[derive(Default)]
struct PaceWaiterInner {
    waiters: Vec<PaceWaitTarget>,
    closed: bool,
}

/// Lazily spawned off-thread completion waiter shared by surfaces on one device. Never holds an
/// `Arc<Shared>` across waits and never nests its lock with `Shared::state`.
struct PaceWaiter {
    inner: Mutex<PaceWaiterInner>,
    ready: Condvar,
}

impl PaceWaiter {
    fn new() -> Self {
        Self { inner: Mutex::new(PaceWaiterInner::default()), ready: Condvar::new() }
    }

    fn arm(&self, surface_id: u64, value: u64, wake: Option<ArmedPaceWake>) {
        let mut inner = self.inner.lock();
        if inner.closed { return }
        if let Some(existing) = inner.waiters.iter_mut().find(|w| w.surface_id == surface_id) {
            if value < existing.value { existing.value = value; }
            if wake.is_some() { existing.wake = wake; }
        } else {
            inner.waiters.push(PaceWaitTarget { surface_id, value, wake });
        }
        self.ready.notify_one();
    }

    /// Moves every waiter whose target satisfies `cleared` into `ready`; returns `false` if closed.
    fn take_ready(&self, cleared: impl Fn(u64) -> bool, ready: &mut Vec<ArmedPaceWake>) -> bool {
        ready.clear();
        let mut inner = self.inner.lock();
        if inner.closed { return false }
        let mut i = 0;
        while i < inner.waiters.len() {
            if cleared(inner.waiters[i].value) {
                if let Some(wake) = inner.waiters.swap_remove(i).wake {
                    ready.push(wake);
                }
            } else {
                i += 1;
            }
        }
        true
    }

    fn cancel(&self, surface_id: u64) {
        let mut inner = self.inner.lock();
        inner.waiters.retain(|w| w.surface_id != surface_id);
    }

    fn close(&self) {
        let mut inner = self.inner.lock();
        inner.closed = true;
        inner.waiters.clear();
        self.ready.notify_all();
    }
}

fn pace_waiter_loop(weak: Weak<Shared>, event: Obj<dyn MTLSharedEvent>, waiter: Arc<PaceWaiter>) {
    let mut ready: Vec<ArmedPaceWake> = Vec::new();
    loop {
        let target = {
            let mut inner = waiter.inner.lock();
            loop {
                if inner.closed { return }
                if let Some(min_val) = inner.waiters.iter().map(|w| w.value).min() {
                    break min_val;
                }
                waiter.ready.wait(&mut inner);
            }
        };
        let signaled = event.signaledValue() >= target
            || event.waitUntilSignaledValue_timeoutMS(target, PACE_WAIT_SLICE_MS);
        let Some(shared) = weak.upgrade() else { return };
        if signaled {
            shared.wait_cbs_through(target);
            shared.retire_inner(true, false);
        } else if shared.lost.lock().message.is_none() {
            let any_done = {
                let st = shared.lock();
                st.retire.iter().any(|p| p.value <= target && completed(&p.cb))
            };
            if any_done {
                shared.retire_inner(true, false);
            }
        }
        let now_signaled = event.signaledValue();
        let (retired, oldest_pending, lost_now) = {
            let mut st = shared.lock();
            st.prune_retired_frames(now_signaled);
            let lost = shared.lost.lock().message.is_some();
            (st.retired, st.retire.front().map(|p| p.value), lost)
        };
        drop(shared);
        let cleared = |val: u64| {
            lost_now || val <= retired || (val <= now_signaled && oldest_pending.is_none_or(|p| val < p))
        };
        if !cleared(target) {
            continue;
        }
        if !waiter.take_ready(cleared, &mut ready) {
            return;
        }
        for wake in ready.drain(..) {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake.run())).is_err() {
                eprintln!("rune-gpu: Metal pace wake callback panicked");
            }
        }
    }
}

/// Emptied keep lists kept for the next encoders, so a steady frame allocates none.
const SPARE_KEEPS: usize = 8;

pub(super) enum Callback {
    Map(BufferMapCallback),
    Done(BoxSubmittedWorkDoneCallback),
    BlasCompact(Arc<super::ray_query::BlasRaw>, u64, BlasCompactCallback),
    /// The device's loss, heard before the callbacks of what failed.
    Lost(BoxDeviceLostCallback, wgpu::DeviceLostReason, String),
}

/// A committed command buffer and the resources it references without retaining.
pub(super) struct Pending {
    pub(super) value: u64,
    pub(super) cb: Obj<dyn MTLCommandBuffer>,
    pub(super) keep: Keep,
    pub(super) drawable: Option<Obj<dyn CAMetalDrawable>>,
    pub(super) has_external_wait: bool,
}

/// A frame's command buffer waiting for `present` so `presentDrawable` lands on the same buffer.
pub(super) struct Held {
    pub(super) cb: Obj<dyn MTLCommandBuffer>,
    pub(super) value: u64,
    pub(super) keep: Keep,
    pub(super) has_external_wait: bool,
}

#[derive(Default)]
pub(crate) struct State {
    /// The value the last submitted command buffer signals when it completes.
    pub(super) last: u64,
    /// The highest value whose command buffer has reached `Completed` or `Error` and been retired.
    retired: u64,
    /// A frame's command buffer waiting for its drawable's present. While one is held it is the
    /// last assigned value, and every other commit commits it first.
    pub(super) held: Option<Held>,
    clears: Option<Clears>,
    uploads: Option<Uploads>,
    retire: VecDeque<Pending>,
    pub(super) callbacks: VecDeque<(u64, Callback)>,
    /// Callbacks popped from `callbacks` and currently executing outside the state lock.
    running: usize,
    pub(super) frames: VecDeque<FrameEntry>,
    pub(super) spare: Vec<Keep>,
    pace_waiter: Option<Arc<PaceWaiter>>,
}

impl State {
    /// Whether no submitted or held GPU work remains and no callbacks are queued or running.
    fn queue_empty(&self) -> bool {
        self.retire.is_empty() && self.held.is_none() && self.callbacks.is_empty() && self.running == 0
    }

    /// Drops front presented-frame entries whose command buffers have already been retired (and
    /// thus whose `CAMetalDrawable`s are already back in the layer pool).
    fn prune_retired_frames(&mut self, signaled: u64) {
        let retired = self.retired;
        let oldest_pending = self.retire.front().map(|p| p.value);
        while self.frames.front().is_some_and(|f| {
            f.value <= retired
                || (f.value <= signaled && oldest_pending.is_none_or(|p| f.value < p))
        }) {
            self.frames.pop_front();
        }
    }

    /// Counts unretired frames for `surface_id` (or across all surfaces when `None`) and returns
    /// the oldest matching submission value.
    fn in_flight_frames(&self, surface_id: Option<u64>) -> (usize, Option<u64>) {
        let mut count = 0usize;
        let mut oldest = None;
        for f in &self.frames {
            if surface_id.is_none_or(|id| f.surface_id == id) {
                count += 1;
                if oldest.is_none() { oldest = Some(f.value); }
            }
        }
        (count, oldest)
    }
}

/// Decrements `State::running` when a dispatched callback returns or unwinds.
struct RunningCallback<'a>(&'a Shared);

impl Drop for RunningCallback<'_> {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        debug_assert!(st.running > 0);
        st.running -= 1;
    }
}

/// Lazy render-pass clears queued since the last submit, committed before `uploads` and any
/// submitted command buffers, with no blit encoder.
struct Clears {
    cb: Obj<dyn MTLCommandBuffer>,
    keep: Keep,
}

/// Writes staged since the last submit, committed ahead of it.
struct Uploads {
    blit: Obj<dyn MTLBlitCommandEncoder>,
    cb: Obj<dyn MTLCommandBuffer>,
    keep: Keep,
}

/// `cb`'s error, when it ended with one: the device is lost, whatever the error, as in Dawn and
/// WebGPU ("lose the device"). Work that failed, a buffer the GPU discarded while recovering from a
/// hang included, didn't run, and a GPU that timed out on a queue ignores what it commits after.
fn failed(cb: &ProtocolObject<dyn MTLCommandBuffer>) -> Option<String> {
    if cb.status() != MTLCommandBufferStatus::Error { return None }
    Some(cb.error().map_or_else(|| "a Metal command buffer failed".to_owned(), |e| e.localizedDescription().to_string()))
}

fn completed(cb: &ProtocolObject<dyn MTLCommandBuffer>) -> bool {
    matches!(cb.status(), MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error)
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("last", &self.last)
            .field("held", &self.held.is_some())
            .field("running", &self.running)
            .finish_non_exhaustive()
    }
}

impl Shared {
    pub(super) fn lock(&self) -> MutexGuard<'_, State> { self.state.lock() }

    /// Records an `MTLBlitCommandEncoder` creation. When multiple operations share one open blit
    /// encoder (`Rec::blit` or `Shared::upload`), `reason` names the first caller that opened it.
    fn note_blit_encoder(&self, reason: &'static str) {
        let total = BLIT_ENCODERS_CREATED.fetch_add(1, Ordering::Relaxed) + 1;
        let device = self.blit_encoders.fetch_add(1, Ordering::Relaxed) + 1;
        if gpu_log_enabled() {
            eprintln!("rune: metal blit encoder #{total} ({reason}, device #{device})");
        }
    }

    #[cfg(test)]
    pub(super) fn blit_encoders(&self) -> u64 {
        self.blit_encoders.load(Ordering::Relaxed)
    }

    /// A command buffer that doesn't retain what it uses, or `None` when Metal refuses to create
    /// one. Made in a pool of its own, so the buffer is freed when its last owner here drops it
    /// rather than when the thread's pool drains.
    pub(super) fn command_buffer(&self) -> Option<Obj<dyn MTLCommandBuffer>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::COMMAND_BUFFER) { return None }
        autoreleasepool(|_| self.queue.commandBufferWithUnretainedReferences())
    }

    pub(super) fn blit_encoder(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        reason: &'static str,
    ) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::BLIT_ENCODER) { return None }
        let blit = autoreleasepool(|_| cb.blitCommandEncoder())?;
        self.note_blit_encoder(reason);
        Some(blit)
    }

    pub(super) fn blit_encoder_with_descriptor(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        d: &MTLBlitPassDescriptor,
        reason: &'static str,
    ) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::BLIT_ENCODER) { return None }
        let blit = autoreleasepool(|_| cb.blitCommandEncoderWithDescriptor(d))?;
        self.note_blit_encoder(reason);
        Some(blit)
    }

    pub(super) fn clear_encoder(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>, d: &MTLRenderPassDescriptor) -> Option<Obj<dyn MTLRenderCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::CLEAR_ENCODER) { return None }
        autoreleasepool(|_| cb.renderCommandEncoderWithDescriptor(d))
    }

    pub(super) fn render_encoder(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>, d: &MTLRenderPassDescriptor) -> Option<Obj<dyn MTLRenderCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::RENDER_ENCODER) { return None }
        autoreleasepool(|_| cb.renderCommandEncoderWithDescriptor(d))
    }

    pub(super) fn compute_encoder(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>, d: &MTLComputePassDescriptor) -> Option<Obj<dyn MTLComputeCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::COMPUTE_ENCODER) { return None }
        autoreleasepool(|_| cb.computeCommandEncoderWithDescriptor(d))
    }

    pub(super) fn accel_encoder(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>) -> Option<Obj<dyn MTLAccelerationStructureCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::ACCEL_ENCODER) { return None }
        autoreleasepool(|_| cb.accelerationStructureCommandEncoder())
    }

    /// An empty keep list, reusing one a retired command buffer emptied.
    pub(super) fn keep_list(&self) -> Keep {
        self.lock().spare.pop().unwrap_or_else(|| Keep::with_capacity(32))
    }

    /// Empties `keep`, releasing what it held, and saves it for a later encoder.
    pub(super) fn recycle(&self, mut keep: Keep) {
        keep.clear();
        if keep.capacity() == 0 { return }
        let mut st = self.lock();
        if st.spare.len() < SPARE_KEEPS { st.spare.push(keep); }
    }

    /// Signals `value` on the shared event, commits `cb`, and tracks `cb` with its unretained
    /// resources until Metal marks `cb` completed.
    pub(super) fn commit_pending(&self, st: &mut State, pending: Pending) {
        pending.cb.encodeSignalEvent_value(ProtocolObject::<dyn MTLEvent>::from_ref(&*self.event), pending.value);
        pending.cb.commit();
        st.retire.push_back(pending);
    }

    pub(super) fn flush_held(&self, st: &mut State) {
        if let Some(Held { cb, value, keep, has_external_wait }) = st.held.take() {
            self.commit_pending(st, Pending { value, cb, keep, drawable: None, has_external_wait });
        }
    }

    /// Commits a held buffer whose drawable was dropped or never presented.
    pub(super) fn flush(&self) {
        let mut st = self.lock();
        self.flush_held(&mut st);
    }

    pub(super) fn commit_clears(&self, st: &mut State) {
        let Some(Clears { cb, keep }) = st.clears.take() else { return };
        st.last += 1;
        let value = st.last;
        self.commit_pending(st, Pending { value, cb, keep, drawable: None, has_external_wait: false });
    }

    pub(super) fn commit_uploads(&self, st: &mut State) {
        let Some(Uploads { blit, cb, keep }) = st.uploads.take() else { return };
        blit.endEncoding();
        st.last += 1;
        let value = st.last;
        self.commit_pending(st, Pending { value, cb, keep, drawable: None, has_external_wait: false });
    }

    /// Encodes lazy clear-only render passes into the pre-submit clears command buffer.
    pub(super) fn clear_effects(&self, texture: &Arc<TextureRaw>, effects: Effects<Effect>) {
        if effects.is_empty() { return }
        self.clear_subresources(texture, effects.into_iter().filter_map(|effect| match effect {
            Effect::ClearSubresource(sub) => Some(sub),
            Effect::PromoteLoadToClear => None,
        }));
    }

    /// Encodes clear-only render passes for `subresources` into the pre-submit clears command buffer.
    pub(super) fn clear_subresources(&self, texture: &Arc<TextureRaw>, subresources: impl IntoIterator<Item = Subresource>) {
        if !texture.is_valid() { return }
        let mut iter = subresources.into_iter().peekable();
        if iter.peek().is_none() { return }
        let dispatch = {
            let mut st = self.lock();
            if st.clears.is_none() {
                let Some(cb) = self.command_buffer() else {
                    let lost = self.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a command buffer".to_owned());
                    drop(st);
                    if lost { self.dispatch(); }
                    return;
                };
                #[cfg(debug_assertions)]
                cb.setLabel(Some(&NSString::from_str("rune metal lazy clears")));
                let keep = st.spare.pop().unwrap_or_else(|| Keep::with_capacity(8));
                st.clears = Some(Clears { cb, keep });
            }
            let mut failed = false;
            if let Some(clears) = st.clears.as_mut() {
                for sub in iter {
                    if !clear_subresource(self, &clears.cb, texture, sub.mip, sub.layer) {
                        failed = true;
                        break;
                    }
                }
                if !failed {
                    clears.keep.push(texture.clone());
                }
            }
            if failed {
                if let Some(Clears { cb, mut keep }) = st.clears.take() {
                    drop(cb);
                    keep.clear();
                }
                self.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a clear render encoder".to_owned())
            } else {
                false
            }
        };
        if dispatch { self.dispatch(); }
    }

    /// Encodes a staged write into the blit buffer the next submit commits first.
    pub(super) fn upload(
        &self,
        reason: &'static str,
        encode: impl FnOnce(&ProtocolObject<dyn MTLBlitCommandEncoder>),
        keep: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>,
        texture_use: Option<&Arc<AtomicUsize>>,
    ) {
        let dispatch = {
            let mut st = self.lock();
            if st.uploads.is_none() {
                let Some(cb) = self.command_buffer() else {
                    let lost = self.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a command buffer".to_owned());
                    drop(st);
                    if lost { self.dispatch(); }
                    return;
                };
                let Some(blit) = self.blit_encoder(&cb, reason) else {
                    drop(cb);
                    let lost = self.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a blit encoder".to_owned());
                    drop(st);
                    if lost { self.dispatch(); }
                    return;
                };
                #[cfg(debug_assertions)]
                {
                    cb.setLabel(Some(&NSString::from_str("rune metal uploads")));
                    blit.setLabel(Some(&NSString::from_str("rune metal uploads blit")));
                }
                let keep = st.spare.pop().unwrap_or_else(|| Keep::with_capacity(8));
                st.uploads = Some(Uploads { blit, cb, keep });
            }
            if let Some(uploads) = st.uploads.as_mut() {
                encode(&uploads.blit);
                uploads.keep.extend(keep);
                if let Some(uses) = texture_use { uploads.keep.use_texture(uses); }
            }
            false
        };
        if dispatch { self.dispatch(); }
    }

    /// Queues a BLAS compaction-size readback callback once submitted GPU work finishes.
    pub(super) fn after_blas_compact(
        &self,
        blas: Arc<super::ray_query::BlasRaw>,
        generation: u64,
        callback: BlasCompactCallback,
    ) {
        self.after(Callback::BlasCompact(blas, generation, callback));
    }

    /// Commits a standalone acceleration-structure command buffer (for `Queue::compact_blas`),
    /// strictly ordered after prior clears, uploads, and held work.
    pub(super) fn submit_accel_command(
        &self,
        encode: impl FnOnce(&ProtocolObject<dyn MTLAccelerationStructureCommandEncoder>),
        keep: impl IntoIterator<Item = Arc<dyn Any + Send + Sync>>,
    ) -> bool {
        let mut st = self.lock();
        self.flush_held(&mut st);
        self.commit_clears(&mut st);
        self.commit_uploads(&mut st);
        let Some(cb) = self.command_buffer() else {
            let lost = self.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a command buffer".to_owned());
            drop(st);
            if lost { self.dispatch(); }
            return false;
        };
        let Some(as_enc) = self.accel_encoder(&cb) else {
            let lost = self.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create an acceleration structure command encoder".to_owned());
            drop(st);
            if lost { self.dispatch(); }
            return false;
        };
        #[cfg(debug_assertions)]
        cb.setLabel(Some(&NSString::from_str("rune metal compact blas")));
        encode(&as_enc);
        as_enc.endEncoding();
        let mut k = st.spare.pop().unwrap_or_else(|| Keep::with_capacity(4));
        k.extend(keep);
        st.last += 1;
        let value = st.last;
        self.commit_pending(&mut st, Pending { value, cb, keep: k, drawable: None, has_external_wait: false });
        true
    }

    /// `callback` once the work submitted so far finished; at once (in order) on a lost device.
    pub(super) fn after(&self, callback: Callback) {
        let lost = {
            let mut st = self.lock();
            let at = st.last;
            st.callbacks.push_back((at, callback));
            self.lost.lock().message.is_some()
        };
        if lost { self.dispatch(); }
    }

    /// Releases what completed command buffers used and runs the callbacks waiting on them.
    /// One at a time, outside the lock: callbacks may call back into the device. Returns the
    /// value it retired up to.
    pub(super) fn retire(&self) -> u64 { self.retire_inner(false, true) }

    /// Releases what completed command buffers used, as `retire` does, but leaves the callbacks
    /// waiting on them queued for the next `Device::poll` or `Queue::submit`: for writes
    /// (`Queue::write_buffer`, `Queue::write_texture`, `Staging`'s in-place writers) that only
    /// need completed buffers' keep lists gone, whose caller may hold a lock a callback takes.
    pub(super) fn reap(&self) -> u64 { self.retire_inner(false, false) }

    /// Waits for committed command buffers referencing `uses` to complete, then reaps them without
    /// running callbacks so an Apple Silicon shared texture can be updated via `replaceRegion`
    /// without opening a `MTLBlitCommandEncoder`.
    ///
    /// Returns `false` immediately without waiting when any reference is held outside submitted
    /// work (an open encoder, finished-unsubmitted command buffer, or queued `Uploads` blit).
    pub(super) fn wait_texture_idle(&self, uses: &Arc<AtomicUsize>) -> bool {
        if uses.load(Ordering::Acquire) == 0 {
            return true;
        }
        self.reap();
        if uses.load(Ordering::Acquire) == 0 {
            return true;
        }
        let target = {
            let mut st = self.lock();
            let total = uses.load(Ordering::Acquire);
            if total == 0 {
                return true;
            }
            let in_retire: usize = st.retire.iter().map(|p| p.keep.texture_use_count(uses)).sum();
            let in_held: usize = st.held.as_ref().map_or(0, |h| h.keep.texture_use_count(uses));
            let submitted = in_retire + in_held;
            if submitted == 0 || total > submitted {
                return false;
            }
            // Refuse to block when any pending or held buffer up to `target` waits on an
            // external `MTLEvent`: its signaler may live on another queue or API, so blocking
            // here could stall unboundedly; fall back to staging instead.
            if in_held > 0 {
                let Some(held) = st.held.as_ref() else { return false };
                if held.has_external_wait || st.retire.iter().any(|p| p.has_external_wait && !completed(&p.cb)) {
                    return false;
                }
                let value = held.value;
                self.flush_held(&mut st);
                value
            } else {
                let Some(value) = st.retire.iter().rev().find(|p| p.keep.uses_texture(uses)).map(|p| p.value) else {
                    return false;
                };
                if st.retire.iter().any(|p| p.value <= value && p.has_external_wait && !completed(&p.cb)) {
                    return false;
                }
                value
            }
        };
        self.wait_cbs_through(target);
        self.retire_inner(true, false);
        uses.load(Ordering::Acquire) == 0
    }

    /// The front command buffer, taken off once complete (`check_unsignaled`: see
    /// `retire_inner`). One that failed loses the device under the same lock where the retired
    /// value moves past it: no one sees the work retired before the loss, and the loss's callback
    /// goes first in line.
    fn pop_completed(&self, st: &mut State, signaled: u64) -> Option<Pending> {
        if !st.retire.front().is_some_and(|p| p.value <= signaled && completed(&p.cb)) { return None }
        let p = st.retire.pop_front()?;
        if let Some(message) = failed(&p.cb) {
            self.record_lost(st, wgpu::DeviceLostReason::Unknown, message);
        }
        st.retired = st.retired.max(p.value);
        Some(p)
    }

    /// Retires completed command buffers from the front of `st.retire`. When `check_unsignaled`
    /// is false, skips `cb.status()` on command buffers whose shared-event value has not yet
    /// signaled (a command buffer cannot complete before its signal); after `waitUntilCompleted`
    /// it checks every entry so an errored buffer that skipped its signal still retires. Runs the
    /// callbacks retired work owes only when `run_callbacks` (`reap` leaves them queued).
    fn retire_inner(&self, check_unsignaled: bool, run_callbacks: bool) -> u64 {
        let signaled = if check_unsignaled { u64::MAX } else { self.event.signaledValue() };
        let mut emptied: Option<Keep> = None;
        let done = loop {
            let pending = {
                let mut st = self.lock();
                if let Some(keep) = emptied.take()
                    && st.spare.len() < SPARE_KEEPS
                {
                    st.spare.push(keep);
                }
                match self.pop_completed(&mut st, signaled) {
                    Some(p) => p,
                    None => break st.retired,
                }
            };
            let Pending { cb, mut keep, drawable, .. } = pending;
            // Drop the completed command buffer before any object it referenced without retaining.
            drop(cb);
            drop(drawable);
            keep.clear();
            if keep.capacity() > 0 { emptied = Some(keep); }
        };
        if run_callbacks { self.dispatch(); }
        done
    }

    /// Runs the callbacks retired work owes, in order, outside the state lock (they may call back
    /// into the device), on one thread at a time: one that finds another (or itself, from a
    /// callback) running them leaves them to it, which runs what retires meanwhile too. On a lost
    /// device every one runs, as WebGPU's "lose the device" completes what waits on it: work-done
    /// callbacks as done, mappings failing (their data can't be right).
    pub(super) fn dispatch(&self) {
        let Some(_turn) = self.dispatch.try_lock() else { return };
        loop {
            let (next, lost) = {
                let mut st = self.lock();
                let (retired, lost) = (st.retired, self.lost.lock().message.is_some());
                let next = if st.callbacks.front().is_some_and(|(at, _)| lost || *at <= retired) {
                    st.running += 1;
                    st.callbacks.pop_front()
                } else {
                    None
                };
                (next, lost)
            };
            let Some((_, callback)) = next else { break };
            let _running = RunningCallback(self);
            match callback {
                Callback::Map(f) => f(if lost { Err(wgpu::BufferAsyncError) } else { Ok(()) }),
                Callback::Done(f) => f(),
                Callback::BlasCompact(blas, generation, f) => super::ray_query::finish_prepare_compact(&blas, generation, lost, f),
                Callback::Lost(f, reason, message) => f(reason, message),
            }
        }
    }

    pub(super) fn poll(&self, poll: wgpu::wgt::PollType<u64>) -> Result<wgpu::PollStatus, wgpu::PollError> {
        let wgpu::wgt::PollType::Wait { submission_index, timeout } = poll else {
            // Empty only as of the value retire ran callbacks up to: work finishing after it
            // still has callbacks to run, so the caller polls again.
            let done = self.retire();
            self.trim_spares(false);
            let st = self.lock();
            let idle = done >= st.last && st.queue_empty();
            return Ok(if idle { wgpu::PollStatus::QueueEmpty } else { wgpu::PollStatus::Poll });
        };
        let last = {
            let mut st = self.lock();
            self.flush_held(&mut st);
            st.last
        };
        let target = submission_index.unwrap_or(last);
        if target > last { return Err(wgpu::PollError::WrongSubmissionIndex(target, last)); }
        if let Some(t) = timeout {
            if t.is_zero() {
                let done = self.retire();
                if done < target {
                    self.trim_spares(false);
                    return Err(wgpu::PollError::Timeout);
                }
                self.trim_spares(submission_index.is_none());
                let st = self.lock();
                return Ok(if st.queue_empty() { wgpu::PollStatus::QueueEmpty } else { wgpu::PollStatus::WaitSucceeded });
            }
            let ms = u64::try_from(t.as_millis()).unwrap_or(u64::MAX).max(1);
            if self.event.signaledValue() < target && !self.event.waitUntilSignaledValue_timeoutMS(target, ms) {
                return Err(wgpu::PollError::Timeout);
            }
        }
        // Wait until Metal marks every command buffer through `target` completed: the shared event
        // signals on the GPU before Metal finishes completing the command buffer, so retiring or
        // dropping resources on the event alone frees them while the command buffer still tracks them.
        self.wait_cbs_through(target);
        self.retire_inner(true, true);
        self.trim_spares(submission_index.is_none());
        let st = self.lock();
        Ok(if st.queue_empty() { wgpu::PollStatus::QueueEmpty } else { wgpu::PollStatus::WaitSucceeded })
    }

    /// Waits until Metal marks every pending command buffer through `target` completed.
    fn wait_cbs_through(&self, target: u64) {
        loop {
            let cb = {
                let st = self.lock();
                st.retire.iter().find(|p| p.value <= target && !completed(&p.cb)).map(|p| p.cb.clone())
            };
            let Some(cb) = cb else { break };
            cb.waitUntilCompleted();
        }
    }

    /// Blocking in-flight pacing for synchronous `presentsWithTransaction = YES` frames and
    /// offscreen benchmarks: waits until fewer than `max_in_flight` frames remain unretired, then
    /// retires completed command buffers so their `CAMetalDrawable`s return before `nextDrawable`.
    fn pace_wait_surface(&self, surface_id: Option<u64>, max_in_flight: usize) {
        let limit = max_in_flight.max(1);
        let oldest = {
            let signaled = self.event.signaledValue();
            let mut st = self.lock();
            if self.lost.lock().message.is_some() {
                st.frames.clear();
                return;
            }
            st.prune_retired_frames(signaled);
            let (count, oldest) = st.in_flight_frames(surface_id);
            if count < limit { return }
            oldest
        };
        let Some(at) = oldest else { return };
        if self.event.signaledValue() < at && !self.event.waitUntilSignaledValue_timeoutMS(at, 1000) {
            let any_done = {
                let st = self.lock();
                st.retire.iter().any(|p| p.value <= at && completed(&p.cb))
            };
            if any_done {
                self.retire_inner(true, false);
                let signaled = self.event.signaledValue();
                self.lock().prune_retired_frames(signaled);
            }
            return;
        }
        self.wait_cbs_through(at);
        self.retire_inner(true, false);
        let signaled = self.event.signaledValue();
        self.lock().prune_retired_frames(signaled);
    }

    /// Blocking pacing across the device queue (used by offscreen benchmarks).
    pub(super) fn pace(&self) { self.pace_wait_surface(None, IN_FLIGHT); }

    /// Blocking per-surface pacing for synchronous `presentsWithTransaction = YES` frames.
    pub(super) fn pace_surface(&self, surface_id: u64, max_in_flight: usize) {
        self.pace_wait_surface(Some(surface_id), max_in_flight);
    }

    /// Non-blocking per-surface in-flight gate: returns `Ok(())` when `surface_id` has room for
    /// another in-flight frame, or `Err(oldest_value)` without blocking when `max_in_flight`
    /// presented frames have not yet retired.
    pub(super) fn try_pace_surface(&self, surface_id: u64, max_in_flight: usize) -> Result<(), u64> {
        let signaled = self.event.signaledValue();
        let mut st = self.lock();
        if self.lost.lock().message.is_some() {
            st.frames.clear();
            return Ok(());
        }
        st.prune_retired_frames(signaled);
        let (count, oldest) = st.in_flight_frames(Some(surface_id));
        if count < max_in_flight.max(1) {
            return Ok(());
        }
        match oldest {
            Some(at) => Err(at),
            None => Ok(()),
        }
    }

    /// Oldest unretired presented frame value for `surface_id`, if any.
    pub(super) fn oldest_in_flight_surface(&self, surface_id: u64) -> Option<u64> {
        let signaled = self.event.signaledValue();
        let mut st = self.lock();
        if self.lost.lock().message.is_some() {
            st.frames.clear();
            return None;
        }
        st.prune_retired_frames(signaled);
        st.in_flight_frames(Some(surface_id)).1
    }

    /// Arms off-thread retirement and optional wake notification when `surface_id`'s oldest
    /// in-flight submission (`target`) finishes on the GPU.
    pub(super) fn arm_pace_wake(self: &Arc<Self>, surface_id: u64, target: u64, wake: Option<ArmedPaceWake>) {
        let waiter = {
            let mut st = self.lock();
            if let Some(existing) = &st.pace_waiter {
                Arc::clone(existing)
            } else {
                let waiter = Arc::new(PaceWaiter::new());
                let weak = Arc::downgrade(self);
                let event = self.event.clone();
                let thread_waiter = Arc::clone(&waiter);
                if std::thread::Builder::new()
                    .name("rune-metal-pace".into())
                    .spawn(move || pace_waiter_loop(weak, event, thread_waiter))
                    .is_err()
                {
                    return;
                }
                st.pace_waiter = Some(Arc::clone(&waiter));
                waiter
            }
        };
        waiter.arm(surface_id, target, wake);
    }

    /// Drops any pending off-thread wake registration for `surface_id`.
    pub(super) fn cancel_pace_wake(&self, surface_id: u64) {
        let waiter = self.lock().pace_waiter.clone();
        if let Some(waiter) = waiter {
            waiter.cancel(surface_id);
        }
    }

    pub(super) fn map_after_work(&self, callback: BufferMapCallback) { self.after(Callback::Map(callback)); }

    /// Stamps and commits a buffer recorded outside an encoder, as a submit would.
    pub(super) fn commit(&self, cb: Obj<dyn MTLCommandBuffer>) {
        {
            let mut st = self.lock();
            self.flush_held(&mut st);
            self.commit_clears(&mut st);
            self.commit_uploads(&mut st);
            st.last += 1;
            let value = st.last;
            self.commit_pending(&mut st, Pending { value, cb, keep: Keep::default(), drawable: None, has_external_wait: false });
        }
        self.retire();
    }

    /// Takes the front command buffer off if complete, as one thread's retire does, and nothing
    /// more (no callbacks): for tests.
    #[cfg(test)]
    pub(super) fn retire_one(&self) -> bool {
        let mut st = self.lock();
        self.pop_completed(&mut st, u64::MAX).is_some()
    }

    /// Pending command buffers waiting for completion, for tests.
    #[cfg(test)]
    pub(super) fn pending_cbs(&self) -> Vec<(u64, Obj<dyn MTLCommandBuffer>)> {
        self.lock().retire.iter().map(|p| (p.value, p.cb.clone())).collect()
    }
}

impl Drop for Shared {
    /// Runs what was recorded and waits for Metal to complete every command buffer before
    /// releasing their resources and the device's own buffers, since command buffers don't
    /// retain what they use.
    fn drop(&mut self) {
        let waiter = {
            let mut st = self.lock();
            self.flush_held(&mut st);
            self.commit_clears(&mut st);
            self.commit_uploads(&mut st);
            st.pace_waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.close();
        }
        self.wait_cbs_through(u64::MAX);
        self.retire_inner(true, true);
    }
}

#[cfg(test)]
mod pace_wake_tests {
    use super::*;

    #[test]
    fn pace_waiter_captures_ticket_at_arm_time_across_fallback_acquire() {
        let current_ticket = Arc::new(AtomicU64::new(1));
        let posted = Arc::new(Mutex::new(Vec::new()));
        let posted_cb = Arc::clone(&posted);
        let pace_wake = PaceWake::ticketed(
            Arc::clone(&current_ticket),
            Arc::new(move |ticket| posted_cb.lock().push(ticket)),
        );
        let waiter = PaceWaiter::new();

        // Arm A on ticket 1; completion A leaves the waiter before executing its callback.
        waiter.arm(7, 10, Some(pace_wake.arm()));
        let mut ready_a = Vec::new();
        assert!(waiter.take_ready(|v| v <= 10, &mut ready_a));
        assert_eq!(ready_a.len(), 1);

        // Before A's callback runs, a fallback acquire advances the ticket to 2 and arms B.
        current_ticket.store(2, Ordering::Release);
        waiter.arm(7, 11, Some(pace_wake.arm()));

        // A's delayed callback must only ever post ticket 1 (never B's ticket 2).
        for wake in ready_a.drain(..) {
            wake.run();
        }
        assert_eq!(*posted.lock(), vec![1]);

        // B's own completion posts ticket 2 cleanly.
        let mut ready_b = Vec::new();
        assert!(waiter.take_ready(|v| v <= 11, &mut ready_b));
        for wake in ready_b.drain(..) {
            wake.run();
        }
        assert_eq!(*posted.lock(), vec![1, 2]);
    }
}
