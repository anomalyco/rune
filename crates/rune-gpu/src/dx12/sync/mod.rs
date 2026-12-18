//! DX12 queue submission, atomic `submit_lock`, allocator pooling driven by
//! `AllocatorTrimState`, submit-time per-subresource barrier reconciliation, and safe teardown.

#![allow(unsafe_code)]

mod drain;

pub use drain::{DRAIN_MARKER_SLOTS, DrainTracker, Dx12Fence, RemovalFence};
use crate::retire::{CallbackRetireGuard, CallbackRetireTracker};

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::win_com::d3d12::*;
use crate::win_com::{DxWrapper, SendCom};

use crate::dx12::command::{
    AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, Dx12CommandBuffer,
    LazyInitShadow, RetainedResources, SubmissionStats, build_lazy_init_preamble,
};
use crate::dx12::device::Dx12Device;
use crate::dx12::readback::BufferMapState;
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, UploadRing, UploadSlice};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::error_hub::ErrorHub;
use crate::types;

const TEMP_LISTS_RETAIN_CAPACITY: usize = 64;
const ALLOCATOR_POOL_CAP: usize = 8;

pub(crate) fn ensure_buffer_submittable(
    buf: &Dx12Buffer,
    upcoming_serial: u64,
) -> Result<(), Dx12Error> {
    match *buf.map_state.lock().unwrap_or_else(|e| e.into_inner()) {
        BufferMapState::Mapped { .. } => Err(Dx12Error::InvalidArgument(
            "cannot submit command buffer referencing a mapped buffer".into(),
        )),
        BufferMapState::PendingMap { submission, .. } if submission < upcoming_serial => {
            Err(Dx12Error::InvalidArgument(
                "cannot submit command buffer referencing a buffer with an in-flight map_async"
                    .into(),
            ))
        }
        BufferMapState::PendingMap { .. }
        | BufferMapState::Unmapped
        | BufferMapState::Destroyed => Ok(()),
    }
}

pub(crate) struct PendingWorkCallback {
    pub submission: u64,
    pub callback: Box<dyn FnOnce() + Send>,
}

pub(crate) struct PendingMapCallback {
    pub submission: u64,
    pub callback: Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>,
}

pub(crate) struct ReapedCallbacks<'a> {
    work: Vec<PendingWorkCallback>,
    maps: Vec<PendingMapCallback>,
    guard: Option<CallbackRetireGuard<'a>>,
}

impl ReapedCallbacks<'_> {
    /// Drops the retirement guard while preserving the sorted callbacks; only valid under
    /// exclusive `&mut Dx12SyncState` ownership in `Drop`.
    fn into_untracked(self) -> ReapedCallbacks<'static> {
        ReapedCallbacks { work: self.work, maps: self.maps, guard: None }
    }

    /// Runs callbacks in ascending submission order (map callbacks before work-done callbacks per
    /// submission), advancing the retirement tracker as each earlier submission drains.
    pub(crate) fn run(self) {
        let mut maps = self.maps.into_iter().peekable();
        let mut work = self.work.into_iter().peekable();
        loop {
            let next = match (maps.peek().map(|c| c.submission), work.peek().map(|c| c.submission)) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => break,
            };
            if let Some(guard) = self.guard.as_ref() { guard.advance_min_serial(next); }
            while let Some(cb) = maps.next_if(|c| c.submission == next) { (cb.callback)(Ok(())); }
            while let Some(cb) = work.next_if(|c| c.submission == next) { (cb.callback)(); }
        }
        drop(self.guard);
    }
}

struct InFlightSubmission {
    serial: u64,
    buffers: Vec<Dx12CommandBuffer>,
}

/// Shared synchronization state owned jointly by [`Dx12Device`] and [`Dx12Queue`].
pub struct Dx12SyncState {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub fence: Dx12Fence,
    idle_fence: Dx12Fence,
    pub removal_fence: RemovalFence,
    pub drain: DrainTracker,
    pub upload_ring: Arc<UploadRing>,
    pub removed: Arc<AtomicBool>,
    pub(crate) error_hub: Arc<ErrorHub>,
    pub(crate) submit_lock: Mutex<()>,
    reap_lock: Mutex<()>,
    allocator_pool: Mutex<Vec<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState)>>,
    temp_lists: Mutex<Vec<Option<SendCom<ID3D12CommandList>>>>,
    in_flight: Mutex<VecDeque<InFlightSubmission>>,
    pub(crate) work_callbacks: Mutex<Vec<PendingWorkCallback>>,
    pub(crate) map_callbacks: Mutex<Vec<PendingMapCallback>>,
    callback_retires: CallbackRetireTracker,
}

impl Dx12SyncState {
    pub fn new(
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        is_software: bool,
        upload_ring: Arc<UploadRing>,
        removed: Arc<AtomicBool>,
    ) -> Result<Self, Dx12Error> {
        let fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let idle_fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let removal_fence = RemovalFence::new(&device, Arc::clone(&removed))?;
        let drain = DrainTracker::new(&device, is_software, Arc::clone(&removed));
        Ok(Self {
            device,
            queue,
            fence,
            idle_fence,
            removal_fence,
            drain,
            upload_ring,
            removed,
            error_hub: ErrorHub::new(),
            submit_lock: Mutex::new(()),
            reap_lock: Mutex::new(()),
            allocator_pool: Mutex::new(Vec::new()),
            temp_lists: Mutex::new(Vec::new()),
            in_flight: Mutex::new(VecDeque::new()),
            work_callbacks: Mutex::new(Vec::new()),
            map_callbacks: Mutex::new(Vec::new()),
            callback_retires: CallbackRetireTracker::default(),
        })
    }

    pub(crate) fn acquire_allocator(
        &self,
        vendor_id: u32,
    ) -> Result<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState), Dx12Error> {
        if let Some(entry) = self
            .allocator_pool
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
        {
            return Ok(entry);
        }
        // SAFETY: create a fresh direct command allocator on the live `ID3D12Device`.
        let alloc: ID3D12CommandAllocator =
            unsafe { self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| Dx12Error::from_win("CreateCommandAllocator", &e))?;
        // SAFETY: freshly created allocator is exclusively owned by the returned encoder/pool slot.
        Ok((unsafe { SendCom::from_wrapper(alloc) }, AllocatorTrimState::for_vendor(vendor_id)))
    }

    /// Drives `AllocatorTrimState`, resetting or recreating a retired allocator before pooling it.
    pub(crate) fn release_allocator(
        &self,
        allocator: SendCom<ID3D12CommandAllocator>,
        mut trim_state: AllocatorTrimState,
        stats: SubmissionStats,
    ) {
        if self.removed.load(Ordering::Acquire) {
            drop(allocator);
            return;
        }
        let effect = trim_state.step(AllocatorTrimEvent::Reset(stats));
        let ready = match effect {
            AllocatorTrimEffect::RecreateAllocator => {
                drop(allocator);
                // SAFETY: recreate cooled-down allocator on AMD/WARP so driver releases peak slabs.
                match unsafe { self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) } {
                    Ok(fresh) => {
                        let _ = trim_state.step(AllocatorTrimEvent::Recreated);
                        // SAFETY: freshly created allocator is exclusively owned and pooled under a Mutex.
                        Some(unsafe { SendCom::from_wrapper(fresh) })
                    }
                    Err(_) => {
                        let _ = trim_state.step(AllocatorTrimEvent::RecreateFailed);
                        None
                    }
                }
            }
            AllocatorTrimEffect::ResetInPlace | AllocatorTrimEffect::None => {
                // SAFETY: allocator belongs to a completed submission (or unused encoder).
                if unsafe { allocator.Reset() }.is_ok() {
                    Some(allocator)
                } else {
                    drop(allocator);
                    None
                }
            }
        };
        let mut dropped_overflow = None;
        if let Some(alloc) = ready {
            let mut pool = self.allocator_pool.lock().unwrap_or_else(|e| e.into_inner());
            if pool.len() < ALLOCATOR_POOL_CAP {
                pool.push((alloc, trim_state));
            } else {
                dropped_overflow = Some(alloc);
            }
        }
        drop(dropped_overflow);
    }

    /// Reaps completed submissions, recycles allocators via `AllocatorTrimState`, retires upload
    /// slabs, and returns callbacks ready to run strictly OUTSIDE all internal locks.
    pub(crate) fn reap_completed(&self, completed: u64) -> ReapedCallbacks<'_> {
        // Lock order: never acquire `submit_lock` or run user callbacks while holding `reap_lock`.
        let _reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut retired_buffers = Vec::new();
        {
            let mut q = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            while q.front().is_some_and(|s| s.serial <= completed) {
                if let Some(sub) = q.pop_front() {
                    retired_buffers.push(sub.buffers);
                }
            }
        }
        for batch in retired_buffers {
            for mut cb in batch {
                // Drop command list & retained GPU dependencies before resetting/pooling allocator
                // and before releasing `reap_lock` so concurrent `configure` sees dropped refs.
                drop(cb.list.take());
                drop(cb.retained);
                drop(cb.initial_tex_states);
                if let (Some(alloc), Some(trim)) = (cb.allocator.take(), cb.trim_state.take()) {
                    self.release_allocator(alloc, trim, cb.stats);
                }
            }
        }
        self.upload_ring.retire_up_to(completed);

        let mut work = Vec::new();
        {
            let mut cbs = self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < cbs.len() {
                if cbs[i].submission <= completed { work.push(cbs.swap_remove(i)); } else { i += 1; }
            }
        }
        let mut maps = Vec::new();
        {
            let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < cbs.len() {
                if cbs[i].submission <= completed { maps.push(cbs.swap_remove(i)); } else { i += 1; }
            }
        }
        rune_core::sort::sort_by_u64_key_stable(&mut maps, |c| c.submission);
        rune_core::sort::sort_by_u64_key_stable(&mut work, |c| c.submission);
        let min_serial = maps.first().map(|c| c.submission).into_iter().chain(work.first().map(|c| c.submission)).min();
        let guard = min_serial.map(|s| self.callback_retires.begin(s));
        ReapedCallbacks { work, maps, guard }
    }

    pub(crate) fn fail_pending_maps_on_loss(
        &self,
    ) -> Vec<Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>> {
        let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        cbs.drain(..).map(|p| p.callback).collect()
    }

    /// Reaps completed submissions through `completed` and runs their callbacks outside `reap_lock`.
    pub(crate) fn reap_and_run_callbacks(&self, completed: u64) {
        self.reap_completed(completed).run();
    }

    pub(crate) fn wait_active_callbacks(
        &self,
        target_serial: u64,
        deadline: Option<rune_core::time::Instant>,
    ) -> bool {
        self.callback_retires.wait(target_serial, deadline)
    }

    /// Drains and fails all pending buffer-map callbacks on device loss outside internal locks.
    pub(crate) fn fail_and_run_pending_maps_on_loss(&self) {
        for cb in self.fail_pending_maps_on_loss() {
            cb(Err(types::BufferAsyncError));
        }
    }

    /// Signals a fresh value on the dedicated `idle_fence` and blocks until the GPU reaches it,
    /// fencing queue-ordered work outside `Dx12Queue::submit` (such as `Present1`) without
    /// advancing `self.fence` serials reserved for `map_buffer_on_submit`.
    ///
    /// Returns the highest `self.fence` submission serial queued before the idle signal.
    pub(crate) fn wait_for_queue_idle(&self) -> Result<u64, Dx12Error> {
        let (submitted, idle_serial) = {
            let submit_guard = self.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.removal_fence.is_removed(&self.device) {
                return Err(Dx12Error::DeviceLost("wait_for_queue_idle on removed device".into()));
            }
            let submitted = self.fence.last_submitted();
            let idle_serial = self.idle_fence.next_serial();
            // SAFETY: `self.queue` and `self.idle_fence.raw` are live COM objects; `submit_lock`
            // orders `Signal` after prior submits and keeps `idle_fence` strictly monotonic.
            if let Err(err) = unsafe { self.queue.Signal(&self.idle_fence.raw, idle_serial) } {
                let e = Dx12Error::from_win("ID3D12CommandQueue::Signal(idle)", &err);
                let lost = e.is_device_lost();
                if lost {
                    self.removed.store(true, Ordering::Release);
                }
                drop(submit_guard);
                if lost {
                    self.drain.drain_on_removed();
                }
                return Err(e);
            }
            (submitted, idle_serial)
        };
        let _ = self.idle_fence.wait(&self.device, idle_serial, None)?;
        Ok(submitted)
    }

    fn drain_removed_and_reap(&self) {
        self.removed.store(true, Ordering::Release);
        self.drain.drain_on_removed();
        self.reap_and_run_callbacks(self.fence.completed());
        self.fail_and_run_pending_maps_on_loss();
    }

    /// Waits for queue idle, reaps completed submissions, and dispatches ready callbacks strictly
    /// outside internal locks. Returns `Ok(())` when completion is proven or the device is lost;
    /// on a non-device-loss failure where GPU completion is unproven, reaps strictly through the
    /// hardware-proven completed serial and invokes `on_unproven` BEFORE running any user callback
    /// so callers can leak potentially live resources before a panic can unwind and drop them.
    pub(crate) fn drain_idle_and_reap(&self, on_unproven: impl FnOnce()) -> Result<(), Dx12Error> {
        match self.wait_for_queue_idle() {
            Ok(_) => match self.fence.reached(&self.device) {
                Some(done) => {
                    self.reap_and_run_callbacks(done);
                    Ok(())
                }
                None => {
                    self.drain_removed_and_reap();
                    Ok(())
                }
            },
            Err(err) if err.is_device_lost() => {
                self.drain_removed_and_reap();
                Ok(())
            }
            Err(err) => {
                let done = self.fence.reached(&self.device).unwrap_or_else(|| self.fence.completed());
                let reaped = self.reap_completed(done);
                if self.removed.load(Ordering::Acquire) {
                    self.drain.drain_on_removed();
                    reaped.run();
                    self.fail_and_run_pending_maps_on_loss();
                    return Ok(());
                }
                on_unproven();
                reaped.run();
                Err(err)
            }
        }
    }

    /// Reconciles a command buffer's recorded local subresource states against committed shared
    /// resource states, producing an optional preamble transition command buffer and advancing
    /// shared resource states to the command buffer's final states.
    fn build_state_preamble(
        &self,
        cb: &Dx12CommandBuffer,
    ) -> Result<Option<Dx12CommandBuffer>, Dx12Error> {
        let mut transitions: Vec<(ID3D12Resource, u32, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)> =
            Vec::new();
        let mut retained = RetainedResources::default();

        for rec in &cb.initial_tex_states {
            let mut shared = rec
                .texture
                .subresource_states
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            debug_assert_eq!(shared.len(), rec.subs.len());
            let mut any_needed = false;
            for (sub_idx, opt_pair) in rec.subs.iter().enumerate() {
                let Some((first_needed, final_state)) = *opt_pair else { continue };
                let Some(cur) = shared.get_mut(sub_idx) else { continue };
                if *cur != first_needed {
                    transitions.push((
                        rec.texture.resource.clone(),
                        sub_idx as u32,
                        *cur,
                        first_needed,
                    ));
                    any_needed = true;
                }
                *cur = final_state;
            }
            if any_needed {
                retained.textures.push(rec.texture.clone());
            }
        }

        for rec in &cb.initial_buf_states {
            let mut shared = rec.buffer.state.lock().unwrap_or_else(|e| e.into_inner());
            if *shared != rec.first_needed {
                transitions.push((
                    rec.buffer.resource.clone(),
                    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    *shared,
                    rec.first_needed,
                ));
                retained.buffers.push(rec.buffer.clone());
            }
            *shared = rec.final_state;
        }

        if transitions.is_empty() {
            return Ok(None);
        }
        // SAFETY: create direct allocator + list for submit-time preamble barriers.
        let allocator: ID3D12CommandAllocator =
            unsafe { self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| Dx12Error::from_win("CreateCommandAllocator(preamble)", &e))?;
        // SAFETY: create open direct list on `allocator`.
        let list: ID3D12GraphicsCommandList =
            unsafe { self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None) }
                .map_err(|e| Dx12Error::from_win("CreateCommandList(preamble)", &e))?;
        let raw_barriers: Vec<D3D12_RESOURCE_BARRIER> = transitions
            .iter()
            .map(|(res, sub, before, after)| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: `res` lives in `transitions` and `retained` through `ResourceBarrier`.
                        pResource: unsafe { borrow_interface_temporarily(res) },
                        Subresource: *sub,
                        StateBefore: *before,
                        StateAfter: *after,
                    }),
                },
            })
            .collect();
        // SAFETY: valid preamble transition barrier batch on open list.
        unsafe { list.ResourceBarrier(&raw_barriers) };
        let drain_marker = self.drain.record(&list);
        // SAFETY: close preamble command list prior to execution.
        unsafe { list.Close() }.map_err(|e| Dx12Error::from_win("Close(preamble)", &e))?;
        Ok(Some(Dx12CommandBuffer {
            // SAFETY: preamble allocator is exclusively owned by this command buffer.
            allocator: Some(unsafe { SendCom::from_wrapper(allocator) }),
            trim_state: None,
            stats: SubmissionStats::default(),
            // SAFETY: closed preamble command list is exclusively owned by this command buffer.
            list: Some(unsafe { SendCom::from_wrapper(list) }),
            drain_marker,
            initial_tex_states: Vec::new(),
            initial_buf_states: Vec::new(),
            lazy_init_ops: Vec::new(),
            retained,
            pending_maps: Vec::new(),
            pending_work_done: Vec::new(),
        }))
    }
}

impl Drop for Dx12SyncState {
    fn drop(&mut self) {
        if self.removed.load(Ordering::Acquire) {
            self.drain_removed_and_reap();
            return;
        }
        match self.wait_for_queue_idle() {
            Ok(_) => {
                self.reap_and_run_callbacks(self.fence.last_submitted());
                // Fail any `map_buffer_on_submit` callbacks queued for `> last_submitted` that
                // never received a subsequent submission before teardown.
                self.fail_and_run_pending_maps_on_loss();
            }
            Err(err) => {
                // Reap strictly through the hardware-proven completed serial, never `last_submitted`.
                let done = self.fence.reached(&self.device).unwrap_or_else(|| self.fence.completed());
                let reaped = self.reap_completed(done).into_untracked();
                if err.is_device_lost() || self.removed.load(Ordering::Acquire) {
                    self.removed.store(true, Ordering::Release);
                    self.drain.drain_on_removed();
                    reaped.run();
                    self.fail_and_run_pending_maps_on_loss();
                } else {
                    // GPU completion is unproven: leak the WARP drain-marker buffer and detach and
                    // forget remaining submissions BEFORE dropping or invoking any user callback so
                    // unwinding cannot unmap or release potentially live GPU resources.
                    self.drain.leak_marker();
                    let mut remaining = std::mem::take(
                        &mut *self.in_flight.lock().unwrap_or_else(|e| e.into_inner()),
                    );
                    let (mut staged_work, mut staged_maps) = (Vec::new(), Vec::new());
                    for sub in &mut remaining {
                        for cb in &mut sub.buffers {
                            staged_work.append(&mut cb.pending_work_done);
                            staged_maps.append(&mut cb.pending_maps);
                        }
                    }
                    std::mem::forget(remaining);
                    drop((staged_work, staged_maps));
                    let work: Vec<_> = self
                        .work_callbacks
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .drain(..)
                        .collect();
                    drop(work);
                    reaped.run();
                    self.fail_and_run_pending_maps_on_loss();
                }
            }
        }
    }
}

/// Concrete zero-vtable DX12 command queue.
#[derive(Clone)]
pub struct Dx12Queue {
    pub(crate) sync: Arc<Dx12SyncState>,
}

impl Dx12Queue {
    /// Returns `true` when this queue belongs to `device`.
    #[inline]
    pub fn belongs_to(&self, device: &Dx12Device) -> bool {
        Arc::ptr_eq(&self.sync, &device.sync)
    }

    #[inline]
    pub fn raw_queue(&self) -> &ID3D12CommandQueue {
        &self.sync.queue
    }

    #[inline]
    pub(crate) fn error_hub(&self) -> &ErrorHub { &self.sync.error_hub }

    pub fn queue_wait_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("queue_wait_fence on removed device".into()));
        }
        // SAFETY: `self.sync.queue` and `fence` are live COM objects on compatible devices.
        unsafe { self.sync.queue.Wait(fence, value) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::Wait", &e))
    }

    pub fn wait_d3d12_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        self.queue_wait_fence(fence, value)
    }

    pub fn signal_d3d12_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        self.queue_signal_fence(fence, value)
    }

    /// Returns nanoseconds per GPU timestamp tick via `ID3D12CommandQueue::GetTimestampFrequency`.
    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        // SAFETY: `GetTimestampFrequency` is a read-only query on a live direct command queue.
        match unsafe { self.sync.queue.GetTimestampFrequency() } {
            Ok(freq) if freq > 0 => (1_000_000_000.0_f64 / freq as f64) as f32,
            _ => 1.0,
        }
    }

    pub fn queue_signal_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("queue_signal_fence on removed device".into()));
        }
        // SAFETY: `self.sync.queue` and `fence` are live COM objects on compatible devices.
        unsafe { self.sync.queue.Signal(fence, value) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::Signal", &e))
    }

    pub fn alloc_upload_slice(&self, size: u64, align: u64) -> Result<UploadSlice, Dx12Error> {
        self.sync.upload_ring.alloc_upload_slice(&self.sync.device, size, align)
    }

    pub fn write_buffer(&self, buffer: &Dx12Buffer, offset: u64, data: &[u8]) -> Result<(), Dx12Error> {
        if data.is_empty() {
            return Ok(());
        }
        self.sync
            .upload_ring
            .stage_buffer_write(&self.sync.device, buffer, offset, data)
    }

    pub fn write_texture(
        &self, dst: &Dx12Texture, mip_level: u32, origin: types::Origin3d,
        data: &[u8], layout: types::TexelCopyBufferLayout, size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.write_texture_aspect(dst, mip_level, origin, types::TextureAspect::All, data, layout, size)
    }

    pub fn write_texture_aspect(
        &self, dst: &Dx12Texture, mip_level: u32, origin: types::Origin3d,
        aspect: types::TextureAspect, data: &[u8], layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.sync.upload_ring.stage_texture_write(
            &self.sync.device, dst, mip_level, origin, aspect, data, layout, size,
        )
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        let target = self.sync.fence.last_submitted();
        if let Some(done) = self.sync.fence.reached(&self.sync.device) {
            if done >= target {
                callback();
                return;
            }
        }
        self.sync
            .work_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(PendingWorkCallback { submission: target, callback: Box::new(callback) });
    }

    /// Atomically flushes staged uploads, reconciles per-subresource barrier preambles, executes
    /// each command list strictly once, signals the fence, and registers retained resources.
    pub fn submit(
        &self,
        command_buffers: impl IntoIterator<Item = Dx12CommandBuffer>,
    ) -> Result<types::SubmissionIndex, Dx12Error> {
        // Declared before `_submit_guard` so command buffers and captured user callbacks drop
        // strictly outside `submit_lock` on early `Err` (lock order: `submit_lock` -> `surface.inner`).
        let mut user_buffers: VecDeque<Dx12CommandBuffer> = command_buffers.into_iter().collect();
        let mut submitted_buffers = Vec::with_capacity(user_buffers.len() * 2 + 2);
        let mut dropped_list_refs: Vec<Option<SendCom<ID3D12CommandList>>> = Vec::new();
        let mut immediate_callbacks: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        let result = {
            let _submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.sync.removal_fence.is_removed(&self.sync.device) {
                return Err(Dx12Error::DeviceLost("submit on removed device".into()));
            }
            let upcoming_serial = self.sync.fence.last_submitted().saturating_add(1);
            for cb in &user_buffers {
                for buf in &cb.retained.buffers {
                    ensure_buffer_submittable(buf, upcoming_serial)?;
                }
                for bg in &cb.retained.bind_groups {
                    for (buf, _) in bg.buffers_to_bind.iter() {
                        ensure_buffer_submittable(buf, upcoming_serial)?;
                    }
                }
            }
            for buf in self.sync.upload_ring.staged_buffer_destinations() {
                ensure_buffer_submittable(&buf, upcoming_serial)?;
            }
            let mut lazy_shadow = LazyInitShadow::default();
            let mut staged_uploads = None;
            if let Some((up, guard)) = self.sync.upload_ring.flush_staged_copies(
                &self.sync.device,
                &self.sync.drain,
                &mut lazy_shadow,
            )? {
                submitted_buffers.push(up);
                staged_uploads = Some(guard);
            }
            while let Some(cb) = user_buffers.front() {
                if cb.list.is_some()
                    && let Some(init_cb) = build_lazy_init_preamble(
                        &self.sync.device, &self.sync.drain, &self.sync.upload_ring, cb, &mut lazy_shadow,
                    )?
                {
                    submitted_buffers.push(init_cb);
                }
                lazy_shadow.save_cb_states(cb);
                if let Some(preamble) = self.sync.build_state_preamble(cb)? {
                    submitted_buffers.push(preamble);
                }
                if let Some(cb) = user_buffers.pop_front() { submitted_buffers.push(cb); }
            }

            let mut all_markers = Vec::new();
            {
                let mut lists_guard = self.sync.temp_lists.lock().unwrap_or_else(|e| e.into_inner());
                lists_guard.clear();
                for cb in &submitted_buffers {
                    if let Some(m) = cb.drain_marker {
                        all_markers.push(m);
                    }
                    if let Some(ref list) = cb.list {
                        let cast = list.cast::<ID3D12CommandList>().map_err(|e| {
                            Dx12Error::from_win("cast ID3D12CommandList", &e)
                        })?;
                        // SAFETY: temporary ref stays strictly inside `temp_lists` and is released
                        // synchronously after `ExecuteCommandLists` returns.
                        lists_guard.push(Some(unsafe { SendCom::from_wrapper(cast) }));
                    }
                }
                let used_lists = lists_guard.len();
                if used_lists > 0 {
                    if !self.sync.drain.track_submitted(&all_markers) {
                        dropped_list_refs.extend(lists_guard.drain(..));
                        return Err(Dx12Error::DeviceLost(
                            "device removed before ExecuteCommandLists".into(),
                        ));
                    }
                    // SAFETY: `ExecuteCommandLists` reads the COM slice synchronously; every list
                    // remains owned by `submitted_buffers` through GPU completion.
                    unsafe { self.sync.queue.ExecuteCommandLists(SendCom::as_option_slice(&lists_guard)) };
                }
                // Move COM refs out so `Release()` runs strictly OUTSIDE `temp_lists` and `submit_lock`!
                dropped_list_refs.extend(lists_guard.drain(..));
                let cap = lists_guard.capacity();
                let high = used_lists.saturating_mul(4).max(TEMP_LISTS_RETAIN_CAPACITY);
                if cap > high {
                    lists_guard.shrink_to(used_lists.saturating_mul(2).max(TEMP_LISTS_RETAIN_CAPACITY));
                }
            }

            lazy_shadow.commit();
            if let (Some(guard), Some(up)) = (staged_uploads.take(), submitted_buffers.first_mut()) {
                guard.commit(&mut up.retained);
            }

            let serial = self.sync.fence.next_serial();
            for cb in &submitted_buffers {
                cb.retained.commit_query_writes();
                for buf in &cb.retained.buffers {
                    buf.last_used_serial.fetch_max(serial, Ordering::AcqRel);
                }
                for bg in &cb.retained.bind_groups {
                    for (buf, _) in bg.buffers_to_bind.iter() {
                        buf.last_used_serial.fetch_max(serial, Ordering::AcqRel);
                    }
                }
            }
            self.sync
                .upload_ring
                .seal_submitted_and_active(&mut submitted_buffers, serial);
            // SAFETY: signals `self.sync.fence` after all executed command lists complete on the GPU.
            if let Err(err) = unsafe { self.sync.queue.Signal(&self.sync.fence.raw, serial) } {
                let e = Dx12Error::from_win("ID3D12CommandQueue::Signal", &err);
                if e.is_device_lost() {
                    self.sync.removed.store(true, Ordering::Release);
                }
                // Pin executed command buffers until device-loss drain / Drop teardown!
                if !submitted_buffers.is_empty() {
                    self.sync
                        .in_flight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(InFlightSubmission { serial: u64::MAX, buffers: std::mem::take(&mut submitted_buffers) });
                }
                Err(e)
            } else {
                // P1-8: bind encoder-staged map & work-done callbacks to this exact submission serial.
                let mut staged_maps = Vec::new();
                let mut staged_work = Vec::new();
                for cb in &mut submitted_buffers {
                    staged_maps.append(&mut cb.pending_maps);
                    staged_work.append(&mut cb.pending_work_done);
                }
                if !staged_work.is_empty() {
                    let mut wq = self.sync.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
                    for cb in staged_work {
                        wq.push(PendingWorkCallback { submission: serial, callback: cb });
                    }
                }
                if !submitted_buffers.is_empty() {
                    self.sync
                        .in_flight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(InFlightSubmission { serial, buffers: std::mem::take(&mut submitted_buffers) });
                }
                for m in staged_maps {
                    if let Some(cb) = m.buffer.schedule_map_deferred(m.mode, m.range, serial, m.callback) {
                        immediate_callbacks.push(cb);
                    }
                }
                Ok(types::SubmissionIndex::new(serial))
            }
        };
        drop(dropped_list_refs);
        // P1-3: invoke any immediately-ready map callbacks strictly OUTSIDE submit_lock!
        for cb in immediate_callbacks {
            cb();
        }
        result
    }
}