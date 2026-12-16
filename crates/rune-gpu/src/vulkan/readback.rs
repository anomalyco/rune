//! CPU mapping state machine (`BufferMapState`), mapped-buffer submit rejection (P0-2),
//! asynchronous/synchronous mapping methods, and sound readback lease guards for `VulkanBuffer`.
//!
//! Core `VulkanBuffer` creation, retirement, and upload-ring types live in `buffer` and are
//! re-exported here for callers that still import them from `readback`.

use core::ops::{Deref, DerefMut, Range};
use core::ptr::NonNull;
use core::time::Duration;
use std::sync::Arc;

use super::allocator::VulkanAllocation;
use super::buffer::VulkanBufferInner;
#[cfg(test)]
use super::buffer::upload_ring;
pub use super::buffer::{UploadRef, UploadRing, UploadSlab, UploadSliceGuard, VulkanBuffer};
use super::sync::RetainedObject;
use super::vk_ffi as vk;
use super::{VulkanError, lock_unpoison};
use crate::types::{BufferAsyncError, BufferUsages, MapMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MapGeneration(pub u64);

/// Explicit state machine governing CPU mapping and mapped-range leases on a `VulkanBuffer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapState {
    Unmapped { generation: u64 },
    Pending { generation: u64, mode: MapMode, range: Range<u64>, wait_serial: u64 },
    Mapped {
        generation: u64,
        mode: MapMode,
        range: Range<u64>,
        active_read_leases: usize,
        active_write_lease: bool,
    },
}

impl Default for BufferMapState {
    fn default() -> Self { Self::Unmapped { generation: 0 } }
}

impl BufferMapState {
    #[must_use]
    pub const fn generation(&self) -> MapGeneration {
        match *self {
            Self::Unmapped { generation } | Self::Pending { generation, .. } | Self::Mapped { generation, .. } => {
                MapGeneration(generation)
            }
        }
    }

    #[must_use]
    pub const fn is_mapped_or_pending(&self) -> bool {
        !matches!(*self, Self::Unmapped { .. })
    }

    pub fn begin_map(&mut self, mode: MapMode, range: Range<u64>, buf_size: u64, wait_serial: u64) -> Result<MapGeneration, VulkanError> {
        if range.start > range.end || range.end > buf_size {
            return Err(VulkanError::InvalidArgument("map range out of bounds"));
        }
        match *self {
            Self::Unmapped { generation } => {
                let next = generation.wrapping_add(1);
                *self = Self::Pending { generation: next, mode, range, wait_serial };
                Ok(MapGeneration(next))
            }
            Self::Pending { .. } | Self::Mapped { .. } => {
                Err(VulkanError::InvalidArgument("buffer is already mapped or pending map"))
            }
        }
    }

    pub fn try_complete(&mut self, expected_gen: MapGeneration, completed_serial: u64) -> Result<Option<(MapMode, Range<u64>)>, VulkanError> {
        match self {
            Self::Pending { generation, mode, range, wait_serial } => {
                if *generation != expected_gen.0 || completed_serial < *wait_serial { return Ok(None); }
                let (m, r, g) = (*mode, range.clone(), *generation);
                *self = Self::Mapped { generation: g, mode: m, range: r.clone(), active_read_leases: 0, active_write_lease: false };
                Ok(Some((m, r)))
            }
            Self::Mapped { generation, mode, range, .. } if *generation == expected_gen.0 => Ok(Some((*mode, range.clone()))),
            _ => Ok(None),
        }
    }

    pub fn unmap(&mut self) -> Result<MapGeneration, VulkanError> {
        match *self {
            Self::Unmapped { generation } => Ok(MapGeneration(generation)),
            Self::Pending { generation, .. } => {
                let next = generation.wrapping_add(1);
                *self = Self::Unmapped { generation: next };
                Ok(MapGeneration(next))
            }
            Self::Mapped { generation, active_read_leases, active_write_lease, .. } => {
                if active_read_leases > 0 || active_write_lease {
                    return Err(VulkanError::InvalidArgument("cannot unmap buffer while mapped range leases are active"));
                }
                let next = generation.wrapping_add(1);
                *self = Self::Unmapped { generation: next };
                Ok(MapGeneration(next))
            }
        }
    }

    pub fn acquire_read_lease(&mut self, subrange: Range<u64>) -> Result<MapGeneration, VulkanError> {
        match self {
            Self::Mapped { generation, range, active_read_leases, active_write_lease, .. } => {
                if *active_write_lease {
                    return Err(VulkanError::InvalidArgument("cannot acquire read lease while mutable lease is active"));
                }
                if subrange.start < range.start || subrange.end > range.end || subrange.start > subrange.end {
                    return Err(VulkanError::InvalidArgument("read lease subrange out of mapped bounds"));
                }
                *active_read_leases += 1;
                Ok(MapGeneration(*generation))
            }
            _ => Err(VulkanError::InvalidArgument("buffer is not mapped")),
        }
    }

    pub fn acquire_write_lease(&mut self, subrange: Range<u64>) -> Result<MapGeneration, VulkanError> {
        match self {
            Self::Mapped { generation, mode, range, active_read_leases, active_write_lease } => {
                if *mode != MapMode::Write {
                    return Err(VulkanError::InvalidArgument("buffer is not mapped for writing"));
                }
                if *active_read_leases > 0 || *active_write_lease {
                    return Err(VulkanError::InvalidArgument("cannot acquire mutable lease while another lease is active"));
                }
                if subrange.start < range.start || subrange.end > range.end || subrange.start > subrange.end {
                    return Err(VulkanError::InvalidArgument("write lease subrange out of mapped bounds"));
                }
                *active_write_lease = true;
                Ok(MapGeneration(*generation))
            }
            _ => Err(VulkanError::InvalidArgument("buffer is not mapped")),
        }
    }

    pub fn release_read_lease(&mut self) {
        if let Self::Mapped { active_read_leases, .. } = self {
            *active_read_leases = active_read_leases.saturating_sub(1);
        }
    }

    pub fn release_write_lease(&mut self) {
        if let Self::Mapped { active_write_lease, .. } = self {
            *active_write_lease = false;
        }
    }

    #[must_use]
    pub const fn has_active_leases(&self) -> bool {
        matches!(*self, Self::Mapped { active_read_leases, active_write_lease, .. } if active_read_leases > 0 || active_write_lease)
    }
}

impl VulkanBuffer {
    fn begin_map_at_locked(&self, mode: MapMode, range: Range<u64>, wait_serial: u64) -> Result<MapGeneration, VulkanError> {
        let required = match mode { MapMode::Read => BufferUsages::MAP_READ, MapMode::Write => BufferUsages::MAP_WRITE };
        if !self.inner.usage.contains(required) {
            return Err(VulkanError::InvalidArgument("buffer lacks required MAP_READ/MAP_WRITE usage"));
        }
        let Some(ref alloc) = self.inner.allocation else {
            return Err(VulkanError::InvalidArgument("buffer has no allocation"));
        };
        if alloc.mapped_ptr().is_none() {
            return Err(VulkanError::InvalidArgument("buffer is not host-visible"));
        }
        lock_unpoison(&self.inner.map_state).begin_map(mode, range, self.inner.size, wait_serial)
    }

    pub fn begin_map(&self, mode: MapMode, range: Range<u64>) -> Result<MapGeneration, VulkanError> {
        // Synchronize with `submit_lock` (P0-2) so `wait_serial` cannot miss an in-progress submit.
        let _submit = lock_unpoison(&self.inner.shared.submit_lock);
        let wait_serial = self.inner.shared.sync.last_submitted_serial();
        self.begin_map_at_locked(mode, range, wait_serial)
    }

    fn rollback_pending_map(&self, map_gen: MapGeneration) {
        let mut state = lock_unpoison(&self.inner.map_state);
        if matches!(*state, BufferMapState::Pending { generation, .. } if generation == map_gen.0) {
            state.unmap().ok();
        }
    }

    pub fn map_sync(&self, mode: MapMode, range: Range<u64>, timeout: Option<Duration>) -> Result<MapGeneration, VulkanError> {
        let map_gen = self.begin_map(mode, range)?;
        let target = {
            let state = lock_unpoison(&self.inner.map_state);
            match *state {
                BufferMapState::Pending { generation, wait_serial, .. } if generation == map_gen.0 => wait_serial,
                _ => 0,
            }
        };
        if target > 0 {
            match self.inner.shared.sync.wait_for_serial_fence_only(&self.inner.shared, target, timeout) {
                Ok(true) => {}
                Ok(false) => {
                    self.rollback_pending_map(map_gen);
                    return Err(VulkanError::Vulkan { op: "buffer.map_sync", code: vk::Result::TIMEOUT });
                }
                Err(err) => {
                    self.rollback_pending_map(map_gen);
                    return Err(err);
                }
            }
        }
        let completed = self.inner.shared.sync.last_completed_serial();
        match lock_unpoison(&self.inner.map_state).try_complete(map_gen, completed)? {
            Some((MapMode::Read, mapped_range)) => {
                if let Some(ref alloc) = self.inner.allocation {
                    // SAFETY: `self.inner.shared.raw` owns the mapped allocation `alloc`.
                    unsafe {
                        self.inner.shared.allocator.invalidate_range(
                            &self.inner.shared.raw, alloc, mapped_range.start, mapped_range.end - mapped_range.start,
                        )
                    }?;
                }
                Ok(map_gen)
            }
            Some((MapMode::Write, _)) => Ok(map_gen),
            None => Err(VulkanError::InvalidArgument("map was cancelled before completion")),
        }
    }

    pub fn get_mapped_range(&self, range: Range<u64>) -> Result<MappedLease, VulkanError> {
        let base = self.inner.allocation.as_ref().and_then(VulkanAllocation::mapped_ptr)
            .ok_or(VulkanError::InvalidArgument("buffer is not host-visible"))?;
        let map_gen = lock_unpoison(&self.inner.map_state).acquire_read_lease(range.clone())?;
        // SAFETY: `range` was validated against `self.inner.size <= allocation.size()`.
        let ptr = unsafe { NonNull::new_unchecked(base.as_ptr().add(range.start as usize)) };
        Ok(MappedLease { inner: Arc::clone(&self.inner), ptr, len: (range.end - range.start) as usize, generation: map_gen })
    }

    pub fn get_mapped_range_mut(&self, range: Range<u64>) -> Result<MappedLeaseMut, VulkanError> {
        let base = self.inner.allocation.as_ref().and_then(VulkanAllocation::mapped_ptr)
            .ok_or(VulkanError::InvalidArgument("buffer is not host-visible"))?;
        let map_gen = lock_unpoison(&self.inner.map_state).acquire_write_lease(range.clone())?;
        // SAFETY: `range` was validated and exclusive write lease is held.
        let ptr = unsafe { NonNull::new_unchecked(base.as_ptr().add(range.start as usize)) };
        Ok(MappedLeaseMut {
            inner: Arc::clone(&self.inner),
            ptr,
            rel_offset: range.start,
            len: (range.end - range.start) as usize,
            generation: map_gen,
        })
    }

    pub fn unmap(&self) -> Result<MapGeneration, VulkanError> { lock_unpoison(&self.inner.map_state).unmap() }

    /// Schedules a map targeting exact `serial` while the caller already holds `submit_lock`.
    pub(crate) fn schedule_map_at_locked(
        &self,
        serial: u64,
        mode: MapMode,
        range: Range<u64>,
        callback: Box<dyn FnOnce(Result<(), BufferAsyncError>) + Send + Sync + 'static>,
    ) -> Result<RetainedObject, Box<dyn FnOnce()>> {
        let map_gen = match self.begin_map_at_locked(mode, range, serial) {
            Ok(g) => g,
            Err(_) => return Err(Box::new(move || callback(Err(BufferAsyncError)))),
        };
        let inner = Arc::clone(&self.inner);
        Ok(RetainedObject::Callback(Box::new(move || {
            let completed = inner.shared.sync.last_completed_serial();
            let res = {
                let mut state = lock_unpoison(&inner.map_state);
                if completed >= serial {
                    let invalid_ok = match (&*state, inner.allocation.as_ref()) {
                        (BufferMapState::Pending { generation, mode: MapMode::Read, range, wait_serial }, Some(alloc))
                            if *generation == map_gen.0 && completed >= *wait_serial =>
                        {
                            // SAFETY: `inner.shared.raw` owns the mapped allocation `alloc`.
                            unsafe {
                                inner.shared.allocator.invalidate_range(
                                    &inner.shared.raw, alloc, range.start, range.end - range.start,
                                )
                            }.is_ok()
                        }
                        _ => true,
                    };
                    if !invalid_ok { state.unmap().ok(); }
                    if invalid_ok && state.try_complete(map_gen, completed).ok().flatten().is_some() {
                        Ok(())
                    } else {
                        Err(BufferAsyncError)
                    }
                } else {
                    if matches!(*state, BufferMapState::Pending { generation, .. } if generation == map_gen.0) {
                        state.unmap().ok();
                    }
                    Err(BufferAsyncError)
                }
            };
            callback(res);
        })))
    }

    /// Starts an asynchronous map on `range`, invoking `callback` when `VulkanSync::poll_completed`
    /// retires the submission serial that last touched the queue.
    pub fn map_async_range(
        &self,
        mode: MapMode,
        range: Range<u64>,
        callback: Box<dyn FnOnce(Result<(), BufferAsyncError>) + Send + Sync + 'static>,
    ) {
        let (wait_serial, scheduled) = {
            let _submit = lock_unpoison(&self.inner.shared.submit_lock);
            let serial = self.inner.shared.sync.last_submitted_serial();
            (serial, self.schedule_map_at_locked(serial, mode, range, callback))
        };
        match scheduled {
            Ok(obj) => self.inner.shared.sync.retire_at(&self.inner.shared, wait_serial, obj),
            Err(fail) => fail(),
        }
    }
}

pub struct MappedLease {
    pub(crate) inner: Arc<VulkanBufferInner>,
    pub(crate) ptr: NonNull<u8>,
    pub(crate) len: usize,
    pub(crate) generation: MapGeneration,
}

// SAFETY: `MappedLease` keeps the buffer mapping alive and pins `active_read_leases > 0`.
unsafe impl Send for MappedLease {}
// SAFETY: Shared immutable read access to mapped memory is thread-safe.
unsafe impl Sync for MappedLease {}

impl MappedLease {
    #[must_use] pub const fn generation(&self) -> MapGeneration { self.generation }
}

impl Deref for MappedLease {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr..ptr+len` is pinned by `self.inner` and `active_read_leases > 0`.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for MappedLease {
    fn drop(&mut self) { lock_unpoison(&self.inner.map_state).release_read_lease(); }
}

pub struct MappedLeaseMut {
    pub(crate) inner: Arc<VulkanBufferInner>,
    pub(crate) ptr: NonNull<u8>,
    pub(crate) rel_offset: u64,
    pub(crate) len: usize,
    pub(crate) generation: MapGeneration,
}

// SAFETY: `MappedLeaseMut` keeps the mapping alive and enforces exclusive write access.
unsafe impl Send for MappedLeaseMut {}

impl MappedLeaseMut {
    #[must_use] pub const fn generation(&self) -> MapGeneration { self.generation }
}

impl Deref for MappedLeaseMut {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr..ptr+len` is exclusively leased inside `self.inner`.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for MappedLeaseMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `active_write_lease` guarantees unique mutable access.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for MappedLeaseMut {
    fn drop(&mut self) {
        if let Some(ref alloc) = self.inner.allocation {
            // SAFETY: `self.inner.shared.raw` owns the mapped allocation `alloc`.
            unsafe { self.inner.shared.allocator.flush_range(&self.inner.shared.raw, alloc, self.rel_offset, self.len as u64) }.ok();
        }
        lock_unpoison(&self.inner.map_state).release_write_lease();
    }
}

#[cfg(test)]
#[path = "readback_tests.rs"]
mod tests;
