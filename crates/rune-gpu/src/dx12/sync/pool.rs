//! Bounded, fence-gated pool of direct-queue `ID3D12CommandAllocator` and closed
//! `ID3D12GraphicsCommandList` handles shared across user encoders, staged uploads, lazy-init
//! preambles, and submit-time state-transition preambles.
//!
//! Safety invariant: callers may return an allocator or command list only after either (a) the GPU
//! fence for the submission referencing it has completed (`serial <= completed`), or (b) the
//! submission never executed and any open command list referencing the allocator was closed (or
//! dropped) before the allocator is reset.

#![allow(unsafe_code)]

use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::win_com::SendCom;
use crate::win_com::d3d12::*;

use crate::dx12::Dx12Error;
use crate::dx12::command::{
    AllocatorTrimEffect, AllocatorTrimEvent, AllocatorTrimState, SubmissionStats,
};

/// Maximum idle `ID3D12CommandAllocator` instances retained per device (covers user encoders plus
/// upload, lazy-init, and state preambles across up to ~3–4 frames in flight).
pub(crate) const ALLOCATOR_POOL_CAP: usize = 16;
/// Maximum idle closed `ID3D12GraphicsCommandList` instances retained per device.
pub(crate) const LIST_POOL_CAP: usize = 16;

/// Simple LIFO bounded pool returning overflow items so callers drop COM refs outside the mutex.
pub(crate) struct BoundedPool<T> {
    cap: usize,
    items: Vec<T>,
}

impl<T> BoundedPool<T> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap,
            items: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    #[inline]
    pub(crate) fn push(&mut self, item: T) -> Option<T> {
        if self.items.len() < self.cap {
            self.items.push(item);
            None
        } else {
            Some(item)
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

/// Shared pool of idle direct-queue command allocators and closed command lists.
pub(crate) struct CommandPool {
    vendor_id: u32,
    allocators: Mutex<BoundedPool<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState)>>,
    lists: Mutex<BoundedPool<SendCom<ID3D12GraphicsCommandList>>>,
    #[cfg(test)]
    allocators_created: AtomicU64,
    #[cfg(test)]
    lists_created: AtomicU64,
    #[cfg(test)]
    lists_reset: AtomicU64,
}

impl CommandPool {
    pub(crate) fn new(vendor_id: u32) -> Self {
        Self {
            vendor_id,
            allocators: Mutex::new(BoundedPool::new(ALLOCATOR_POOL_CAP)),
            lists: Mutex::new(BoundedPool::new(LIST_POOL_CAP)),
            #[cfg(test)]
            allocators_created: AtomicU64::new(0),
            #[cfg(test)]
            lists_created: AtomicU64::new(0),
            #[cfg(test)]
            lists_reset: AtomicU64::new(0),
        }
    }

    /// Returns `true` when either idle pool is empty, so callers can opportunistically reap
    /// completed submissions without querying the fence on already-warm hits.
    #[inline]
    pub(crate) fn needs_reap(&self) -> bool {
        self.allocators
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            || self
                .lists
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    pub(crate) fn acquire_allocator(
        &self,
        device: &ID3D12Device,
        vendor_id: u32,
        label: &str,
    ) -> Result<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState), Dx12Error> {
        if let Some(entry) = self
            .allocators
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
        {
            return Ok(entry);
        }
        // SAFETY: create a fresh direct command allocator on the live `ID3D12Device`.
        let alloc: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| Dx12Error::from_win(&op_name("CreateCommandAllocator", label), &e))?;
        #[cfg(test)]
        self.allocators_created.fetch_add(1, Ordering::Relaxed);
        // SAFETY: freshly created allocator is exclusively owned by the returned encoder/pool slot.
        Ok((
            unsafe { SendCom::from_wrapper(alloc) },
            AllocatorTrimState::for_vendor(vendor_id),
        ))
    }

    pub(crate) fn acquire_command_list(
        &self,
        device: &ID3D12Device,
        allocator: &ID3D12CommandAllocator,
        label: &str,
    ) -> Result<SendCom<ID3D12GraphicsCommandList>, Dx12Error> {
        loop {
            let candidate = self.lists.lock().unwrap_or_else(|e| e.into_inner()).pop();
            let Some(list) = candidate else {
                break;
            };
            // SAFETY: `list` is a closed direct command list whose prior submission completed on
            // the GPU, and `allocator` is an exclusively owned reset direct command allocator.
            if unsafe { list.Reset(allocator, None) }.is_ok() {
                #[cfg(test)]
                self.lists_reset.fetch_add(1, Ordering::Relaxed);
                return Ok(list);
            }
            drop(list);
        }
        // SAFETY: create an open direct command list using the exclusively owned `allocator`.
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator, None) }
                .map_err(|e| Dx12Error::from_win(&op_name("CreateCommandList", label), &e))?;
        #[cfg(test)]
        self.lists_created.fetch_add(1, Ordering::Relaxed);
        // SAFETY: freshly created command list is exclusively owned and never aliased.
        Ok(unsafe { SendCom::from_wrapper(list) })
    }

    pub(crate) fn acquire_pair(
        &self,
        device: &ID3D12Device,
        label: &str,
    ) -> Result<
        (
            SendCom<ID3D12CommandAllocator>,
            AllocatorTrimState,
            SendCom<ID3D12GraphicsCommandList>,
        ),
        Dx12Error,
    > {
        let (allocator, trim_state) = self.acquire_allocator(device, self.vendor_id, label)?;
        match self.acquire_command_list(device, &allocator, label) {
            Ok(list) => Ok((allocator, trim_state, list)),
            Err(err) => {
                self.release_allocator(
                    device,
                    false,
                    allocator,
                    trim_state,
                    SubmissionStats::default(),
                );
                Err(err)
            }
        }
    }

    /// Returns a closed, GPU-completed (or never-submitted) direct command list to the pool.
    pub(crate) fn release_command_list(
        &self,
        removed: bool,
        list: SendCom<ID3D12GraphicsCommandList>,
    ) {
        if removed {
            drop(list);
            return;
        }
        let overflow = self
            .lists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(list);
        drop(overflow);
    }

    /// Drives `AllocatorTrimState`, resetting or recreating a retired allocator before pooling it.
    pub(crate) fn release_allocator(
        &self,
        device: &ID3D12Device,
        removed: bool,
        allocator: SendCom<ID3D12CommandAllocator>,
        mut trim_state: AllocatorTrimState,
        stats: SubmissionStats,
    ) {
        if removed {
            drop(allocator);
            return;
        }
        let effect = trim_state.step(AllocatorTrimEvent::Reset(stats));
        let ready = match effect {
            AllocatorTrimEffect::RecreateAllocator => {
                drop(allocator);
                // SAFETY: recreate cooled-down allocator on AMD/WARP so driver releases peak slabs.
                match unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) } {
                    Ok(fresh) => {
                        let _ = trim_state.step(AllocatorTrimEvent::Recreated);
                        #[cfg(test)]
                        self.allocators_created.fetch_add(1, Ordering::Relaxed);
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
        let overflow = if let Some(alloc) = ready {
            self.allocators
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((alloc, trim_state))
        } else {
            None
        };
        drop(overflow);
    }

    /// Closes an abandoned open never-submitted command list (dropping it if `Close` fails) before
    /// resetting and returning its backing allocator to the pool.
    pub(crate) fn release_abandoned_open(
        &self,
        device: &ID3D12Device,
        removed: bool,
        list: SendCom<ID3D12GraphicsCommandList>,
        allocator: SendCom<ID3D12CommandAllocator>,
        trim_state: AllocatorTrimState,
    ) {
        // SAFETY: close an abandoned open command list before pooling or resetting `allocator`.
        if unsafe { list.Close() }.is_ok() {
            self.release_command_list(removed, list);
        } else {
            drop(list);
        }
        self.release_allocator(
            device,
            removed,
            allocator,
            trim_state,
            SubmissionStats::default(),
        );
    }

    #[cfg(test)]
    pub(crate) fn test_counters(&self) -> (u64, u64, u64) {
        (
            self.allocators_created.load(Ordering::Relaxed),
            self.lists_created.load(Ordering::Relaxed),
            self.lists_reset.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn pool_lens(&self) -> (usize, usize) {
        (
            self.allocators
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len(),
            self.lists.lock().unwrap_or_else(|e| e.into_inner()).len(),
        )
    }
}

fn op_name(base: &str, label: &str) -> String {
    if label.is_empty() {
        base.to_owned()
    } else {
        format!("{base}({label})")
    }
}
