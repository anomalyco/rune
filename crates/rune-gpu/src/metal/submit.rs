//! Submission: values on the shared event, the held frame buffer, staged writes, retirement of
//! what command buffers used, and the callbacks that wait on it.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(debug_assertions)]
use objc2_foundation::NSString;
use objc2_metal::{
    MTLAccelerationStructureCommandEncoder, MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLDrawable, MTLEvent, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLSharedEvent,
};
use objc2_quartz_core::CAMetalDrawable;
use objc2::rc::autoreleasepool;
use objc2::runtime::ProtocolObject;
use parking_lot::MutexGuard;
use wgpu::custom::*;

use rune_core::machine::Effects;

use crate::lazy_init::{Effect, Event, Subresource, SubresourceRange};
use super::encode::{MetalCommandBuffer, TextureCopy, buffer_to_texture, clear_subresource, is_full_mip, place, replace_texture};
use super::resource::{BufferRaw, MetalBuffer, MetalTexture, TextureRaw};
use super::surface::MetalOutput;
use super::write_check::{BufferSide, Span, check_write, check_write_buffer};
use super::{Obj, Shared};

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

/// Frames the CPU may run ahead of the GPU.
const IN_FLIGHT: usize = 2;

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
struct Pending {
    value: u64,
    cb: Obj<dyn MTLCommandBuffer>,
    keep: Keep,
    drawable: Option<Obj<dyn CAMetalDrawable>>,
}

/// A frame's command buffer waiting for `present` so `presentDrawable` lands on the same buffer.
struct Held {
    cb: Obj<dyn MTLCommandBuffer>,
    value: u64,
    keep: Keep,
}

#[derive(Default)]
pub(crate) struct State {
    /// The value the last submitted command buffer signals when it completes.
    pub(super) last: u64,
    /// The highest value whose command buffer has reached `Completed` or `Error` and been retired.
    retired: u64,
    /// A frame's command buffer waiting for its drawable's present. While one is held it is the
    /// last assigned value, and every other commit commits it first.
    held: Option<Held>,
    clears: Option<Clears>,
    uploads: Option<Uploads>,
    retire: VecDeque<Pending>,
    pub(super) callbacks: VecDeque<(u64, Callback)>,
    /// Callbacks popped from `callbacks` and currently executing outside the state lock.
    running: usize,
    frames: VecDeque<u64>,
    pub(super) spare: Vec<Keep>,
}

impl State {
    /// Whether no submitted or held GPU work remains and no callbacks are queued or running.
    fn queue_empty(&self) -> bool {
        self.retire.is_empty() && self.held.is_none() && self.callbacks.is_empty() && self.running == 0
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
    fn lock(&self) -> MutexGuard<'_, State> { self.state.lock() }

    /// A command buffer that doesn't retain what it uses, or `None` when Metal refuses to create
    /// one. Made in a pool of its own, so the buffer is freed when its last owner here drops it
    /// rather than when the thread's pool drains.
    pub(super) fn command_buffer(&self) -> Option<Obj<dyn MTLCommandBuffer>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::COMMAND_BUFFER) { return None }
        autoreleasepool(|_| self.queue.commandBufferWithUnretainedReferences())
    }

    pub(super) fn blit_encoder(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::BLIT_ENCODER) { return None }
        autoreleasepool(|_| cb.blitCommandEncoder())
    }

    pub(super) fn blit_encoder_with_descriptor(
        &self,
        cb: &ProtocolObject<dyn MTLCommandBuffer>,
        d: &MTLBlitPassDescriptor,
    ) -> Option<Obj<dyn MTLBlitCommandEncoder>> {
        #[cfg(test)]
        if self.take_fault(super::device::fault::BLIT_ENCODER) { return None }
        autoreleasepool(|_| cb.blitCommandEncoderWithDescriptor(d))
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
    fn commit_pending(
        &self,
        st: &mut State,
        value: u64,
        cb: Obj<dyn MTLCommandBuffer>,
        keep: Keep,
        drawable: Option<Obj<dyn CAMetalDrawable>>,
    ) {
        cb.encodeSignalEvent_value(ProtocolObject::<dyn MTLEvent>::from_ref(&*self.event), value);
        cb.commit();
        st.retire.push_back(Pending { value, cb, keep, drawable });
    }

    fn flush_held(&self, st: &mut State) {
        if let Some(Held { cb, value, keep }) = st.held.take() {
            self.commit_pending(st, value, cb, keep, None);
        }
    }

    /// Commits a held buffer whose drawable was dropped or never presented.
    pub(super) fn flush(&self) {
        let mut st = self.lock();
        self.flush_held(&mut st);
    }

    fn commit_clears(&self, st: &mut State) {
        let Some(Clears { cb, keep }) = st.clears.take() else { return };
        st.last += 1;
        let value = st.last;
        self.commit_pending(st, value, cb, keep, None);
    }

    fn commit_uploads(&self, st: &mut State) {
        let Some(Uploads { blit, cb, keep }) = st.uploads.take() else { return };
        blit.endEncoding();
        st.last += 1;
        let value = st.last;
        self.commit_pending(st, value, cb, keep, None);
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
                let Some(blit) = self.blit_encoder(&cb) else {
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
        self.commit_pending(&mut st, value, cb, k, None);
        true
    }

    /// `callback` once the work submitted so far finished; at once (in order) on a lost device.
    fn after(&self, callback: Callback) {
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
                if done < target { return Err(wgpu::PollError::Timeout); }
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
        loop {
            let cb = {
                let st = self.lock();
                st.retire.iter().find(|p| p.value <= target && !completed(&p.cb)).map(|p| p.cb.clone())
            };
            let Some(cb) = cb else { break };
            cb.waitUntilCompleted();
        }
        self.retire_inner(true, true);
        let st = self.lock();
        Ok(if st.queue_empty() { wgpu::PollStatus::QueueEmpty } else { wgpu::PollStatus::WaitSucceeded })
    }

    /// Waits until at most `IN_FLIGHT - 1` presented frames are still on the GPU, then reaps any
    /// completed command buffers so their `CAMetalDrawable`s return to the layer pool before
    /// `nextDrawable`.
    pub(super) fn pace(&self) {
        let oldest = {
            let mut st = self.lock();
            if st.frames.len() < IN_FLIGHT { return }
            st.frames.pop_front()
        };
        if let Some(at) = oldest.filter(|at| self.event.signaledValue() < *at)
            && self.event.waitUntilSignaledValue_timeoutMS(at, 1000)
        {
            self.reap();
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
            self.commit_pending(&mut st, value, cb, Keep::default(), None);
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
        {
            let mut st = self.lock();
            self.flush_held(&mut st);
            self.commit_clears(&mut st);
            self.commit_uploads(&mut st);
        }
        loop {
            let cb = {
                let st = self.lock();
                st.retire.iter().find(|p| !completed(&p.cb)).map(|p| p.cb.clone())
            };
            let Some(cb) = cb else { break };
            cb.waitUntilCompleted();
        }
        self.retire_inner(true, true);
    }
}

#[derive(Debug)]
pub(crate) struct MetalQueue(pub(super) Arc<Shared>);

impl QueueInterface for MetalQueue {
    #[allow(unsafe_code)]
    fn write_buffer(&self, buffer: &DispatchBuffer, offset: wgpu::BufferAddress, data: &[u8]) {
        let metal = buffer.as_custom::<MetalBuffer>().expect("a Metal buffer");
        let store = &metal.store;
        if !store.is_valid() { return }
        if let Err(err) = check_write_buffer(BufferSide { size: store.size(), usage: metal.usage }, offset, data.len() as u64) {
            self.0.report(
                wgpu::ErrorFilter::Validation,
                format!("Queue::write_buffer: invalid write ({err:?}), which wgpu reports as a validation error"),
            );
            return;
        }
        if data.is_empty() { return }
        // Written now if nothing recorded uses the storage, or into a spare if only submitted
        // work does: an encoder recorded earlier and submitted later must read these bytes too.
        // Staged, it pins the storage, since a later swap would copy the rest without this write.
        // An encoder counts in `recording` before it reads any storage, which it does under the
        // store's lock, the one `may_swap` is asked under.
        let idle = || self.0.recording.load(Ordering::Acquire) == 0;
        if store.write_ahead(&self.0, offset, data, idle) { return }
        let Some(staging) = BufferRaw::with_bytes(&self.0, data, Some("rune metal write_buffer")) else {
            self.0.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("Queue::write_buffer: Metal could not allocate {}-byte staging buffer", data.len()),
            );
            return;
        };
        let Some(target) = store.gpu_write() else { return };
        let staging = Arc::new(staging);
        self.0.upload(|blit| {
            // SAFETY: both ranges are in bounds, checked by `check_write_buffer` above.
            unsafe { blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(&staging.raw, 0, &target.raw, offset as usize, data.len()) }
        }, [staging.clone() as _, target.clone() as _], None);
    }
    fn create_staging_buffer(&self, _: wgpu::BufferSize) -> Option<DispatchQueueWriteBuffer> { None }
    fn validate_write_buffer(&self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: wgpu::BufferSize) -> Option<()> { Some(()) }
    fn write_staging_buffer(&self, _: &DispatchBuffer, _: wgpu::BufferAddress, _: &DispatchQueueWriteBuffer) {
        super::unsupported!("Queue::write_buffer_with")
    }
    fn write_texture(&self, dst: wgpu::TexelCopyTextureInfo<'_>, data: &[u8], layout: wgpu::TexelCopyBufferLayout, size: wgpu::Extent3d) {
        let texture = dst.texture.as_custom::<MetalTexture>().expect("a Metal texture").raw.clone();
        if !texture.is_valid() { return }
        let span = match check_write(place(&dst, &texture), size, layout, data.len()) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(err) => {
                self.0.report(
                    wgpu::ErrorFilter::Validation,
                    format!("Queue::write_texture: invalid write ({err:?}), which wgpu reports as a validation error"),
                );
                return;
            }
        };
        if dst.aspect == wgpu::TextureAspect::All
            && self.0.recording.load(Ordering::Acquire) == 0
            && texture.is_idle(&self.0)
        {
            replace_texture(&texture, dst.mip_level, dst.origin, data, span, size);
            return;
        }
        let data = &data[span.bytes()];
        let mut span = span.rebased();
        let packed_buf;
        let data = if texture.format.is_compressed() {
            let block = texture.format.block_copy_size(None).unwrap_or(1) as usize;
            let (bw, bh) = texture.format.block_dimensions();
            if size.height.div_ceil(bh) == 1 && size.depth_or_array_layers == 1 {
                let row_bytes = size.width.div_ceil(bw) as usize * block;
                span = Span::packed(data.len(), row_bytes, row_bytes);
                data
            } else if let Some((packed, row_bytes, image_bytes)) =
                crate::features::pack_block_rows(data, texture.format, size, span.row(), span.image())
            {
                span = Span::packed(packed.len(), row_bytes, image_bytes);
                packed_buf = packed;
                packed_buf.as_slice()
            } else {
                data
            }
        } else {
            data
        };
        if let Some(lazy) = &texture.lazy_init && lazy.has_uninit() {
            let range = SubresourceRange {
                base_mip: dst.mip_level,
                mips: 1,
                base_layer: dst.origin.z,
                layers: size.depth_or_array_layers,
            };
            let event = if is_full_mip(&texture, dst.mip_level, dst.origin, size) {
                Event::WriteFull(range)
            } else {
                Event::WritePartial(range)
            };
            self.0.clear_effects(&texture, lazy.step(event));
        }
        let Some(staging) = BufferRaw::with_bytes(&self.0, data, Some("rune metal write_texture")) else {
            self.0.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("Queue::write_texture: Metal could not allocate {}-byte staging buffer", data.len()),
            );
            return;
        };
        let staging = Arc::new(staging);
        let uses = texture.uses.clone();
        self.0.upload(
            |blit| buffer_to_texture(blit, &staging.raw, span, TextureCopy { texture: &texture, aspect: dst.aspect, mip: dst.mip_level, origin: dst.origin }, size),
            [staging.clone() as _, texture.clone() as _],
            uses.as_ref(),
        );
    }
    fn submit(&self, command_buffers: &mut dyn Iterator<Item = DispatchCommandBuffer>) -> u64 {
        let last = {
            let mut st = self.0.lock();
            self.0.flush_held(&mut st);
            self.0.commit_clears(&mut st);
            self.0.commit_uploads(&mut st);
            for buffer in command_buffers {
                let Some(recorded) = buffer.as_custom::<MetalCommandBuffer>().and_then(MetalCommandBuffer::take) else { continue };
                self.0.flush_held(&mut st);
                let drawable = recorded.drawable;
                let (cb, keep) = recorded.close();
                st.last += 1;
                let value = st.last;
                if drawable {
                    st.held = Some(Held { cb, value, keep });
                } else {
                    self.0.commit_pending(&mut st, value, cb, keep, None);
                }
            }
            st.last
        };
        self.0.retire();
        last
    }
    fn get_timestamp_period(&self) -> f32 { self.0.timestamp_period }
    fn on_submitted_work_done(&self, callback: BoxSubmittedWorkDoneCallback) { self.0.after(Callback::Done(callback)) }
    fn compact_blas(&self, blas: &DispatchBlas) -> (Option<u64>, DispatchBlas) { super::ray_query::compact_blas(&self.0, blas) }
    fn present(&self, detail: &DispatchSurfaceOutputDetail) {
        let Some(output) = detail.as_custom::<MetalOutput>() else { return };
        let Some(drawable) = &output.drawable else { return };
        let mtl_drawable = ProtocolObject::<dyn MTLDrawable>::from_ref(&**drawable);
        let wait_cb = {
            let mut st = self.0.lock();
            let Held { cb, value, keep } = match st.held.take() {
                Some(held) => held,
                None => {
                    let Some(cb) = self.0.command_buffer() else {
                        let lost = self.0.record_lost(&mut st, wgpu::DeviceLostReason::Unknown, "Metal could not create a command buffer".to_owned());
                        drop(st);
                        if lost { self.0.dispatch(); }
                        return;
                    };
                    #[cfg(debug_assertions)]
                    cb.setLabel(Some(&NSString::from_str("rune metal present")));
                    st.last += 1;
                    Held { cb, value: st.last, keep: Keep::default() }
                }
            };
            if !output.transaction {
                cb.presentDrawable(mtl_drawable);
            }
            let wait_cb = output.transaction.then(|| cb.clone());
            self.0.commit_pending(&mut st, value, cb, keep, Some(drawable.clone()));
            st.frames.push_back(value);
            wait_cb
        };
        if let Some(cb) = wait_cb {
            cb.waitUntilScheduled();
            mtl_drawable.present();
        }
    }
}
