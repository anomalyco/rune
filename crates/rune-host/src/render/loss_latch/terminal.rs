//! [`TerminalLoss`]: one window's or overlay's view of a [`GpuLossPolicy::Terminal`] latch, the
//! wake hook it registered on it, and whether a frame's `wgpu::SurfaceTexture` is alive.

use std::sync::Arc;

use super::{
    FrameTeardownEffect, FrameTeardownEvent, FrameTeardownState, GpuFailureKind, GpuLossLatch,
    GpuLossPolicy, WakeGuard,
};
use crate::render::Gpu;

/// The reason a host records when it notices on its own that its device is gone.
const LOST: &str = "the GPU device was lost";

/// Terminal GPU-loss state owned by a window host or an owned overlay.
///
/// Under [`GpuLossPolicy::Recover`] (the default), `latch` is `None` and every fast-path guard
/// returns `false` with zero atomic loads or locks.
#[doc(hidden)] pub struct TerminalLoss {
    #[doc(hidden)] pub policy: GpuLossPolicy,
    #[doc(hidden)] pub latch: Option<Arc<GpuLossLatch>>,
    /// Drop guard unregistering this host's wake hook from `latch` on close or drop.
    #[doc(hidden)] pub wake_guard: Option<WakeGuard>,
    /// Whether the host has already torn down its GPU and surface for a latched failure.
    #[doc(hidden)] pub entered: bool,
    /// Tracks whether a `wgpu::SurfaceTexture` acquired from this host's surface is currently
    /// alive on the stack (active under both `Terminal` and `Recover`).
    #[doc(hidden)] pub frame_teardown: FrameTeardownState,
    /// What a device this host notices lost on its own records as the failure.
    #[doc(hidden)] pub lost_reason: &'static str,
}

impl TerminalLoss {
    /// A window's state: `Terminal` latches on `latch` (a new one when `None`).
    #[doc(hidden)] pub fn new(policy: GpuLossPolicy, latch: Option<Arc<GpuLossLatch>>) -> Self {
        let latch = match policy {
            GpuLossPolicy::Terminal => Some(latch.unwrap_or_else(GpuLossLatch::new)),
            GpuLossPolicy::Recover => None,
        };
        Self {
            policy,
            latch,
            wake_guard: None,
            entered: false,
            frame_teardown: FrameTeardownState::Idle,
            lost_reason: LOST,
        }
    }

    /// The reason recorded when this host notices its own device lost (`sample`, `poll_device`).
    #[doc(hidden)] pub fn lost_reason(mut self, reason: &'static str) -> Self {
        self.lost_reason = reason;
        self
    }

    /// Follows `latch` (the app's shared one) from now on: `Terminal` with one, `Recover`
    /// without. Drops the wake hook registered on the old latch; keeps the frame and teardown state.
    #[doc(hidden)] pub fn set_latch(&mut self, latch: Option<Arc<GpuLossLatch>>) {
        self.wake_guard = None;
        self.policy = if latch.is_some() { GpuLossPolicy::Terminal } else { GpuLossPolicy::Recover };
        self.latch = latch;
    }

    #[inline]
    #[doc(hidden)] pub fn has_live_texture(&self) -> bool {
        self.frame_teardown.has_live_texture()
    }

    #[inline]
    #[doc(hidden)] pub fn note_frame_texture_acquired_direct(&mut self) {
        let _ = self.frame_teardown.step(FrameTeardownEvent::TextureAcquired);
    }

    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn note_frame_texture_released_direct(&mut self) {
        let _ = self.frame_teardown.step(FrameTeardownEvent::TextureReleased);
    }

    /// The frame's `SurfaceTexture` was presented or dropped. True when a teardown deferred for
    /// it must run now.
    #[inline]
    #[doc(hidden)] pub fn texture_released(&mut self) -> bool {
        teardown_now(self.frame_teardown.step(FrameTeardownEvent::TextureReleased))
    }

    /// A latched failure was noticed. True when teardown runs now; false when it waits for the
    /// frame's live `SurfaceTexture` (`texture_released`).
    #[inline]
    #[doc(hidden)] pub fn loss_noticed(&mut self) -> bool {
        teardown_now(self.frame_teardown.step(FrameTeardownEvent::LossNoticed))
    }

    #[inline]
    #[doc(hidden)] pub fn is_terminal(&self) -> bool {
        self.policy == GpuLossPolicy::Terminal
    }

    #[inline]
    #[doc(hidden)] pub fn is_failed(&self) -> bool {
        self.latch.as_ref().is_some_and(|l| l.is_failed())
    }

    #[doc(hidden)] pub fn latch(&self) -> Option<&Arc<GpuLossLatch>> {
        self.latch.as_ref()
    }

    #[doc(hidden)] pub fn reason(&self) -> Option<String> {
        self.latch.as_ref().and_then(|l| l.reason())
    }

    /// Whether the host's terminal teardown has run.
    #[inline]
    #[doc(hidden)] pub fn entered(&self) -> bool {
        self.entered
    }

    /// Records that the host's terminal teardown ran, returning whether it had already.
    #[doc(hidden)] pub fn enter(&mut self) -> bool {
        std::mem::replace(&mut self.entered, true)
    }

    /// Registers `wake`, called once with the first failure reason, in place of any hook this
    /// host registered before. Nothing registers under `Recover`.
    #[doc(hidden)] pub fn connect_wake(&mut self, wake: impl Fn(&str) + Send + Sync + 'static) {
        self.wake_guard = None;
        let Some(latch) = &self.latch else { return };
        self.wake_guard = Some(latch.add_wake_guard(Arc::new(wake)));
    }

    /// Unregisters this host's wake hook from its latch (also happens automatically on drop).
    #[doc(hidden)] pub fn disconnect_wake(&mut self) {
        self.wake_guard = None;
    }

    /// Attaches this terminal latch to `gpu` and re-arms after any intentional clean release.
    #[doc(hidden)] pub fn attach_gpu(&self, gpu: &Gpu) {
        if let Some(latch) = &self.latch {
            latch.rearm();
            gpu.attach_terminal_latch(Arc::clone(latch));
        }
    }

    /// Removes this host's registration of its latch from `gpu`.
    #[doc(hidden)] pub fn detach_gpu(&self, gpu: &Gpu) {
        if let Some(latch) = &self.latch {
            gpu.detach_terminal_latch(latch);
        }
    }

    /// Detaches before an intentional clean GPU drop (`release_gpu_when_closed`, normal quit, or
    /// an overlay dropping its own device) so wgpu's drop-triggered `DeviceLostReason::Destroyed`
    /// never falsely latches, while preserving `Destroyed` detection on sibling `Terminal` owners
    /// still sharing the `Gpu`. Without a device, a healthy latch detaches only when no GPU
    /// callbacks hold a registration of it, so closing a GPU-less or parked-only window never
    /// disarms a sibling window's shared latch.
    #[doc(hidden)] pub fn prepare_clean_gpu_drop(&self, gpu: Option<&Arc<Gpu>>) {
        let Some(latch) = &self.latch else { return };
        if let Some(gpu) = gpu {
            let is_last = Arc::strong_count(gpu) == 1;
            gpu.prepare_clean_drop_for(latch, is_last);
        } else if !latch.is_failed() && latch.attached_gpus() == 0 {
            latch.detach();
        }
    }

    /// Samples `gpu` (including Windows D3D12 removal), recording a device found lost. Returns
    /// whether the latch has failed. Under `Recover`: `false`, touching nothing.
    #[doc(hidden)] pub fn sample(&self, gpu: Option<&Gpu>) -> bool {
        let Some(latch) = &self.latch else { return false };
        if let Some(gpu) = gpu {
            if gpu.sample_removal() {
                // Already recorded DeviceRemoved on attached terminal latches.
            } else if gpu.is_lost() && !latch.is_failed() {
                let _ = latch.record_device_lost(false, self.lost_reason);
            }
        }
        latch.is_failed()
    }

    /// Polls `gpu` once so any synchronous validation or device-lost callback runs now, and
    /// treats `PollFailed::Lost` (including wgpu's caught `Error in Device::poll` panic) as a
    /// real device loss. Under `Recover`: nothing.
    #[doc(hidden)] pub fn poll_device(&self, gpu: Option<&Gpu>) {
        let (Some(latch), Some(gpu)) = (&self.latch, gpu) else { return };
        if matches!(rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll), Err(rune_gpu::health::PollFailed::Lost)) {
            gpu.mark_lost();
            if !latch.is_failed() {
                let _ = latch.record_device_lost(false, self.lost_reason);
            }
        }
    }

    /// Records a failure on the latch, preserving any earlier first reason. Only real
    /// `DeviceLost`/`DeviceRemoved` marks `gpu` lost; a host-local `SurfaceFailed`,
    /// `InitFailed` or `UncapturedError` leaves a healthy shared `Gpu` usable by sibling
    /// `Recover` windows.
    #[doc(hidden)] pub fn record(&self, gpu: Option<&Gpu>, kind: GpuFailureKind, reason: impl Into<String>) {
        if matches!(kind, GpuFailureKind::DeviceLost | GpuFailureKind::DeviceRemoved)
            && let Some(gpu) = gpu
        {
            gpu.mark_lost();
        }
        if let Some(latch) = &self.latch {
            let _ = latch.record_failure(kind, reason);
        }
    }
}

fn teardown_now(effects: crate::machine::Effects<FrameTeardownEffect>) -> bool {
    effects.into_iter().any(|e| e == FrameTeardownEffect::TeardownNow)
}
