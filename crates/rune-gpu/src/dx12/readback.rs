//! Explicit `BufferMapState` state machine and zero-remap persistent readback/upload buffer
//! mapping (`map_async`, `map_buffer_on_submit`, `get_mapped_range`, `unmap`).
//!
//! Because committed `UPLOAD` and `READBACK` buffers are mapped ONCE at creation and unmapped
//! only on `Drop`, `map_async` and `unmap` perform ZERO `ID3D12Resource::Map`/`Unmap` FFI calls
//! and merely coordinate GPU fence visibility through [`BufferMapState`].

#![allow(unsafe_code)]

use std::ops::{Deref, DerefMut, Range};
use std::sync::Arc;

use super::sync::{Dx12SyncState, PendingMapCallback};
use super::upload::Dx12Buffer;
use crate::types;

/// Explicit state machine governing CPU access to a host-visible `Dx12Buffer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapState {
    /// Buffer is owned by the GPU (or idle) and not currently mapped to the CPU.
    Unmapped,
    /// `map_async` / `map_buffer_on_submit` was requested; awaiting GPU serial completion.
    PendingMap {
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
    },
    /// Buffer is readable/writable on the CPU via `get_mapped_range` / `get_mapped_range_mut`.
    Mapped {
        mode: types::MapMode,
        range: Range<u64>,
    },
    /// Buffer was explicitly destroyed; future map requests fail cleanly.
    Destroyed,
}

/// Events driving [`BufferMapState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapEvent {
    RequestMap {
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
    },
    GpuComplete,
    Unmap,
    Destroy,
    DeviceLost,
}

/// Side effect produced by [`BufferMapState::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapEffect {
    /// Wait for GPU `submission` before resolving the map callback.
    AwaitSubmission(u64),
    /// Resolve the map callback immediately with `Ok(())`.
    CompleteOk,
    /// Resolve the map callback immediately with `Err(BufferAsyncError)`.
    CompleteErr,
    /// No callback needed (state updated in place).
    None,
}

impl BufferMapState {
    /// Pure transition function enforcing all legal buffer-mapping states.
    pub fn step(&mut self, event: BufferMapEvent) -> BufferMapEffect {
        match (self.clone(), event) {
            (
                Self::Unmapped,
                BufferMapEvent::RequestMap {
                    mode,
                    range,
                    submission,
                },
            ) => {
                if submission == 0 {
                    *self = Self::Mapped { mode, range };
                    BufferMapEffect::CompleteOk
                } else {
                    *self = Self::PendingMap {
                        mode,
                        range,
                        submission,
                    };
                    BufferMapEffect::AwaitSubmission(submission)
                }
            }
            (_, BufferMapEvent::RequestMap { .. }) => BufferMapEffect::CompleteErr,
            (
                Self::PendingMap { mode, range, .. },
                BufferMapEvent::GpuComplete,
            ) => {
                *self = Self::Mapped { mode, range };
                BufferMapEffect::CompleteOk
            }
            (_, BufferMapEvent::GpuComplete) => BufferMapEffect::None,
            (Self::PendingMap { .. }, BufferMapEvent::Unmap) => {
                *self = Self::Unmapped;
                BufferMapEffect::CompleteErr
            }
            (Self::Mapped { .. }, BufferMapEvent::Unmap) => {
                *self = Self::Unmapped;
                BufferMapEffect::None
            }
            (Self::Unmapped | Self::Destroyed, BufferMapEvent::Unmap) => BufferMapEffect::None,
            (Self::PendingMap { .. }, BufferMapEvent::DeviceLost) => {
                *self = Self::Unmapped;
                BufferMapEffect::CompleteErr
            }
            (_, BufferMapEvent::DeviceLost) => BufferMapEffect::None,
            (Self::PendingMap { .. }, BufferMapEvent::Destroy) => {
                *self = Self::Destroyed;
                BufferMapEffect::CompleteErr
            }
            (_, BufferMapEvent::Destroy) => {
                *self = Self::Destroyed;
                BufferMapEffect::None
            }
        }
    }
}

/// Borrowed read-only view into a persistently mapped `Dx12Buffer`.
pub struct Dx12MappedRange<'a> {
    slice: &'a [u8],
}

impl Deref for Dx12MappedRange<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.slice
    }
}

/// Borrowed mutable view into a persistently mapped `Dx12Buffer`.
pub struct Dx12MappedRangeMut<'a> {
    slice: &'a mut [u8],
}

impl Deref for Dx12MappedRangeMut<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.slice
    }
}

impl DerefMut for Dx12MappedRangeMut<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        self.slice
    }
}

impl Dx12Buffer {
    /// Requests asynchronous CPU mapping of `range` on this host-visible buffer.
    ///
    /// Never calls `ID3D12Resource::Map`: the underlying committed `UPLOAD` / `READBACK`
    /// resource was mapped once at creation, so `map_async` simply tracks GPU completion through
    /// [`BufferMapState`].
    pub fn map_async(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) {
        let submission = self.sync.fence.last_submitted();
        self.schedule_map(mode, range, submission, callback);
    }

    /// Schedules CPU mapping tied to the NEXT queue submission serial (`last_submitted + 1`).
    pub fn map_buffer_on_submit(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) {
        let next_submission = self.sync.fence.last_submitted().saturating_add(1);
        self.schedule_map(mode, range, next_submission, callback);
    }

    fn schedule_map(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) {
        if self.mapped_ptr.is_none() || range.start > range.end || range.end > self.size {
            callback(Err(types::BufferAsyncError));
            return;
        }
        let valid_usage = match mode {
            types::MapMode::Read => self.usage.contains(types::BufferUsages::MAP_READ),
            types::MapMode::Write => self.usage.contains(types::BufferUsages::MAP_WRITE),
        };
        if !valid_usage {
            callback(Err(types::BufferAsyncError));
            return;
        }
        let already_done = match self.sync.fence.reached(&self.sync.device) {
            None => {
                callback(Err(types::BufferAsyncError));
                return;
            }
            Some(done) => done >= submission,
        };
        let effective_sub = if already_done { 0 } else { submission };
        let effect = {
            let mut st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
            st.step(BufferMapEvent::RequestMap {
                mode,
                range,
                submission: effective_sub,
            })
        };
        match effect {
            BufferMapEffect::CompleteOk => callback(Ok(())),
            BufferMapEffect::CompleteErr => callback(Err(types::BufferAsyncError)),
            BufferMapEffect::AwaitSubmission(sub) => {
                let map_state = Arc::clone(&self.map_state);
                let sync: Arc<Dx12SyncState> = Arc::clone(&self.sync);
                sync.map_callbacks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(PendingMapCallback {
                        submission: sub,
                        callback: Box::new(move |res| {
                            let ev = if res.is_ok() {
                                BufferMapEvent::GpuComplete
                            } else {
                                BufferMapEvent::DeviceLost
                            };
                            let eff = map_state.lock().unwrap_or_else(|e| e.into_inner()).step(ev);
                            match eff {
                                BufferMapEffect::CompleteOk => callback(Ok(())),
                                _ => callback(Err(types::BufferAsyncError)),
                            }
                        }),
                    });
            }
            BufferMapEffect::None => {}
        }
    }

    /// Returns an immutable slice over `range` while the buffer is in [`BufferMapState::Mapped`].
    pub fn get_mapped_range(&self, range: Range<u64>) -> Result<Dx12MappedRange<'_>, types::MapRangeError> {
        let ptr = self
            .mapped_ptr
            .ok_or_else(|| types::MapRangeError("buffer is not host-visible".into()))?;
        let st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
        let BufferMapState::Mapped { range: mapped, .. } = &*st else {
            return Err(types::MapRangeError("buffer is not currently mapped".into()));
        };
        if range.start < mapped.start || range.end > mapped.end || range.start > range.end {
            return Err(types::MapRangeError("requested range outside mapped region".into()));
        }
        let len = (range.end - range.start) as usize;
        // SAFETY: `ptr` is a persistently mapped committed host-visible buffer valid for `self.size`
        // bytes, `range` is verified within `mapped <= self.size`, and GPU writes finished prior
        // to entering `BufferMapState::Mapped`.
        let slice = unsafe { std::slice::from_raw_parts(ptr.as_ptr().add(range.start as usize), len) };
        Ok(Dx12MappedRange { slice })
    }

    /// Returns a mutable slice over `range` while the buffer is mapped for writing.
    pub fn get_mapped_range_mut(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12MappedRangeMut<'_>, types::MapRangeError> {
        let ptr = self
            .mapped_ptr
            .ok_or_else(|| types::MapRangeError("buffer is not host-visible".into()))?;
        let st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
        let BufferMapState::Mapped { mode, range: mapped } = &*st else {
            return Err(types::MapRangeError("buffer is not currently mapped".into()));
        };
        if *mode != types::MapMode::Write {
            return Err(types::MapRangeError("buffer is mapped read-only".into()));
        }
        if range.start < mapped.start || range.end > mapped.end || range.start > range.end {
            return Err(types::MapRangeError("requested range outside mapped region".into()));
        }
        let len = (range.end - range.start) as usize;
        // SAFETY: `ptr` is a persistently mapped committed `UPLOAD` buffer valid for `self.size`
        // bytes, `range` is within `mapped <= self.size`, and state is `Mapped { Write }`.
        let slice =
            unsafe { std::slice::from_raw_parts_mut(ptr.as_ptr().add(range.start as usize), len) };
        Ok(Dx12MappedRangeMut { slice })
    }

    /// Transitions the buffer back to [`BufferMapState::Unmapped`] (zero `ID3D12Resource::Unmap`
    /// FFI — persistent mapping stays alive until `Drop`).
    pub fn unmap(&self) {
        let _ = self
            .map_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .step(BufferMapEvent::Unmap);
    }

    /// Returns the current [`BufferMapState`].
    pub fn map_state(&self) -> BufferMapState {
        self.map_state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_map_state_machine_transitions() {
        let mut st = BufferMapState::Unmapped;
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Read,
                range: 0..64,
                submission: 3,
            }),
            BufferMapEffect::AwaitSubmission(3)
        );
        assert!(matches!(st, BufferMapState::PendingMap { submission: 3, .. }));
        // Double map while pending is rejected.
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Read,
                range: 0..64,
                submission: 4,
            }),
            BufferMapEffect::CompleteErr
        );
        assert_eq!(st.step(BufferMapEvent::GpuComplete), BufferMapEffect::CompleteOk);
        assert!(matches!(st, BufferMapState::Mapped { .. }));
        assert_eq!(st.step(BufferMapEvent::Unmap), BufferMapEffect::None);
        assert_eq!(st, BufferMapState::Unmapped);
        assert_eq!(st.step(BufferMapEvent::Destroy), BufferMapEffect::None);
        assert_eq!(st, BufferMapState::Destroyed);
    }
}