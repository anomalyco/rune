//! Per-frame release-fence tracking and import result for opt-in D3D12 direct-sampled
//! [`super::SharedTexture`] frames.

#![allow(unsafe_code)]

use super::cache::RetainedFence;
use crate::native_surface::SurfaceImportPath;
use rune_gpu::win_com::ID3D12Fence;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

/// Result of importing a [`super::SharedTexture`] through either the direct-sample or pooled-copy
/// path.
pub(crate) struct ImportedShared {
    pub(crate) textures: [rune_gpu::Texture; 2],
    pub(crate) lease: Option<Arc<()>>,
    pub(crate) reusable: bool,
    pub(crate) path: SurfaceImportPath,
}

/// Serializes monotonic signal values across copy-path queue signals and direct-sample
/// post-completion signals targeting the same cached `ID3D12Fence`.
#[derive(Default)]
pub(super) struct FenceSignalGate {
    last: Mutex<Option<u64>>,
}

impl FenceSignalGate {
    /// Signals `fence` to `value` on `queue` (copy path) and advances the high-water mark.
    pub(super) fn signal_on_queue(
        &self,
        queue: &rune_gpu::Queue,
        fence: &ID3D12Fence,
        value: u64,
    ) -> Result<(), String> {
        let mut last = crate::native_surface::lock::lock(&self.last);
        queue
            .signal_d3d12_fence(fence, value)
            .map_err(|e| format!("signal release fence: {e}"))?;
        *last = Some(last.map_or(value, |prev| prev.max(value)));
        Ok(())
    }

    /// Signals `fence` to `value` once a direct-sampled frame is retired and every GPU submission
    /// sampling it has completed.
    ///
    /// When every earlier signal on `fence` has already completed on the GPU, signals synchronously
    /// via `ID3D12Fence::Signal` so a downstream queue wait on a reused producer ring slot cannot
    /// deadlock behind this signal and no extra empty submission is needed to retire `fence`. When
    /// an earlier copy-path queue `Signal` is still in flight, enqueues behind it on `sink` so the
    /// fence never moves backwards.
    fn signal_after_gpu_done(
        &self,
        fence: &ID3D12Fence,
        value: u64,
        sink: Option<&DirectFenceSink>,
    ) {
        let mut last = crate::native_surface::lock::lock(&self.last);
        if last.is_some_and(|prev| value <= prev) {
            return;
        }
        // SAFETY: `fence` is a live `ID3D12Fence` COM object owned by `DirectReleaseFence`.
        let completed = unsafe { fence.GetCompletedValue() };
        if completed == u64::MAX {
            return;
        }
        let prev_done = last.is_none_or(|prev| completed >= prev);
        if prev_done {
            // SAFETY: `fence` is a live `ID3D12Fence`, and every GPU submission sampling this
            // frame has already finished before `DirectReleaseFence::drop` runs.
            if unsafe { fence.Signal(value) }.is_ok() {
                *last = Some(value);
            }
        } else if let Some(sink) = sink
            && sink.signal_and_retain(fence, value)
        {
            *last = Some(value);
        } else {
            // SAFETY: fallback when the importer is already gone; `fence` is live.
            if unsafe { fence.Signal(value) }.is_ok() {
                *last = Some(value);
            }
        }
    }
}

/// Weakly referenced queue handle and deferred-retirement list owned by [`super::Importer`] so
/// [`DirectReleaseFence`] never forms a `Queue -> callback -> Frame -> Queue` reference cycle.
pub(super) struct DirectFenceSink {
    queue: Mutex<Option<rune_gpu::Queue>>,
    retired: Mutex<Vec<RetainedFence>>,
    #[cfg(test)]
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
}

impl DirectFenceSink {
    pub(super) fn new(
        #[cfg(test)] in_flight: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self {
            queue: Mutex::new(None),
            retired: Mutex::new(Vec::new()),
            #[cfg(test)]
            in_flight,
        }
    }

    pub(super) fn set_queue(&self, queue: &rune_gpu::Queue) {
        let prev = crate::native_surface::lock::lock(&self.queue).replace(queue.clone());
        drop(prev);
    }

    pub(super) fn clear_queue(&self) {
        let prev = crate::native_surface::lock::lock(&self.queue).take();
        drop(prev);
    }

    pub(super) fn take_retired(&self) -> Vec<RetainedFence> {
        std::mem::take(&mut *crate::native_surface::lock::lock(&self.retired))
    }

    fn signal_and_retain(&self, fence: &ID3D12Fence, value: u64) -> bool {
        let queue = crate::native_surface::lock::lock(&self.queue).clone();
        let Some(queue) = queue else {
            return false;
        };
        if queue.signal_d3d12_fence(fence, value).is_err() {
            return false;
        }
        #[cfg(test)]
        let retained = {
            self.in_flight.fetch_add(1, Ordering::SeqCst);
            RetainedFence::new(fence.clone(), self.in_flight.clone())
        };
        #[cfg(not(test))]
        let retained = RetainedFence::new(fence.clone());
        crate::native_surface::lock::lock(&self.retired).push(retained);
        true
    }
}

/// Armed release fence for one direct-sampled [`super::SharedTexture`] frame instance.
///
/// Signals at most once when dropped — after the frame leaves the surface mailbox, importer cache,
/// prepared draws, every `ImportedSurface`, and every in-flight GPU sampling submission.
pub(super) struct DirectReleaseFence {
    fence: ID3D12Fence,
    value: u64,
    gate: Arc<FenceSignalGate>,
    sink: Weak<DirectFenceSink>,
    armed: bool,
}

impl DirectReleaseFence {
    pub(super) fn new(
        fence: ID3D12Fence,
        value: u64,
        gate: Arc<FenceSignalGate>,
        sink: Weak<DirectFenceSink>,
    ) -> Self {
        Self {
            fence,
            value,
            gate,
            sink,
            armed: true,
        }
    }
}

impl Drop for DirectReleaseFence {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let sink = self.sink.upgrade();
        self.gate
            .signal_after_gpu_done(&self.fence, self.value, sink.as_deref());
    }
}

/// Per-instance direct-sampling state stored on [`super::SharedTexture`].
///
/// Intentionally resets to unarmed on `Clone` so producers reusing a template `SharedTexture`
/// across a 2–3 slot ring get independent release accounting per pushed frame.
#[derive(Default)]
pub(super) struct PerFrameDirectState(Mutex<Option<Option<DirectReleaseFence>>>);

impl Clone for PerFrameDirectState {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PerFrameDirectState {
    pub(super) fn is_active(&self) -> bool {
        crate::native_surface::lock::lock(&self.0).is_some()
    }

    pub(super) fn arm(&self, fence: Option<DirectReleaseFence>) {
        let mut slot = crate::native_surface::lock::lock(&self.0);
        match slot.as_mut() {
            None => *slot = Some(fence),
            Some(existing) if existing.is_none() => *existing = fence,
            Some(_) => {
                // Already armed for this pushed frame (e.g. re-imported after being hidden);
                // drop the duplicate handle without signaling prematurely.
                if let Some(mut dup) = fence {
                    dup.armed = false;
                    drop(slot);
                    drop(dup);
                }
            }
        }
    }
}
