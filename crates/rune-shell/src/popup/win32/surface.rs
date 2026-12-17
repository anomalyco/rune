//! Rune-owned DX12 / DirectComposition GPU surface attached to a native Win32 popup `HWND`.
//!
//! Shares the parent window's live [`Gpu`] device and queue (never creating a second D3D12
//! device per popup), never exposes raw handles to callers, and enforces strict teardown order:
//! `AlphaSurface` -> `Renderer` -> `wgpu::Surface` (DXGI swap chain) -> `Handover`
//! (DirectComposition target/visual) -> `DestroyWindow(hwnd)`.

use std::num::NonZeroIsize;

use rune_win32::Win32::Foundation::HWND;
use winit::raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
};

use crate::platform::win32::dcomp_handover::Handover;
use crate::popup::gpu_surface::{PopupConfigOpts, PopupGpuSurface, live_gpu};
#[doc(hidden)] pub use crate::popup::gpu_surface::{has_live_gpu, live_max_texture_dim};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::render::Gpu;
use crate::runtime::RuntimeCore;

/// Explicit DirectComposition commit phase for a popup backed by [`Handover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DcompCommitState {
    /// Opaque `DxgiFromHwnd` surface; no DirectComposition visual tree is attached.
    NotUsed,
    /// Visual tree exists and needs `IDCompositionDevice::Commit()` right after the next present.
    Pending,
    /// Visual tree has already been committed with the active swap chain.
    Committed,
}

/// True when the live shared GPU is on DX12 and uses DirectComposition (`DxgiFromVisual`) for
/// per-pixel alpha.
#[doc(hidden)] pub fn prefers_direct_composition() -> bool {
    matches!(
        Gpu::dx12_swapchain_kind(),
        rune_gpu::Dx12SwapchainKind::DxgiFromVisual
    ) && crate::render::live_surface_gpu()
        .is_some_and(|gpu| gpu.adapter.get_info().backend == rune_gpu::Backend::Dx12)
}

/// Rune-owned Win32 popup GPU surface sharing the parent window's live [`Gpu`].
///
/// Field declaration order guarantees that even on unwind, `inner` (owning `wgpu::Surface` / DXGI
/// swap chain) drops strictly before `handover` (DirectComposition target/visual), and both drop
/// strictly before the caller invokes `DestroyWindow(hwnd)`.
#[doc(hidden)] pub struct Win32PopupSurface {
    inner: PopupGpuSurface,
    handover: Option<Handover>,
    dcomp_commit: DcompCommitState,
}

impl Win32PopupSurface {
    /// Attaches a new `wgpu::Surface<'static>` to `hwnd` reusing Rune's active shared [`Gpu`].
    ///
    /// # Safety
    /// - `hwnd` must be a live Win32 `HWND` owned by the current UI thread.
    /// - The caller MUST drop this [`Win32PopupSurface`] (or call [`Self::teardown`]) strictly
    ///   before calling `DestroyWindow(hwnd)`.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn try_create(
        hwnd: HWND,
        use_dcomp: bool,
    ) -> Result<Self, PopupFallbackReason> {
        let raw_hwnd = NonZeroIsize::new(hwnd as isize).ok_or(PopupFallbackReason::BackendError)?;
        let gpu = live_gpu()?;

        let (surface, handover, dcomp_commit) = if use_dcomp {
            let handover = Handover::new(raw_hwnd.get())
                .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            let visual = handover.visual();
            // SAFETY: `handover` is stored in `Self` after `inner` so `wgpu::Surface` (DXGI swap
            // chain) always drops strictly before `handover` (DirectComposition visual/target),
            // and the caller guarantees both drop strictly before `DestroyWindow(hwnd)`.
            let surface = unsafe {
                gpu.instance
                    .create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(visual))
            }
            .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            (surface, Some(handover), DcompCommitState::Pending)
        } else {
            let raw_window_handle = RawWindowHandle::Win32(Win32WindowHandle::new(raw_hwnd));
            let raw_display_handle = RawDisplayHandle::Windows(WindowsDisplayHandle::new());
            // SAFETY: `hwnd` is a live UI-thread window and the caller drops `Self` strictly
            // before calling `DestroyWindow(hwnd)`.
            let surface = unsafe {
                gpu.instance
                    .create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
                        raw_display_handle: Some(raw_display_handle),
                        raw_window_handle,
                    })
            }
            .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            (surface, None, DcompCommitState::NotUsed)
        };

        let inner = PopupGpuSurface::new(gpu, surface, use_dcomp)?;
        Ok(Self {
            inner,
            handover,
            dcomp_commit,
        })
    }

    #[doc(hidden)] pub fn max_texture_dim(&self) -> u32 {
        self.inner.max_texture_dim()
    }

    /// Configures (or resizes) the DXGI swap chain to `size`, renders `rt`, submits, presents, and
    /// commits DirectComposition when pending.
    #[doc(hidden)] pub fn configure_and_present(
        &mut self,
        size: (u32, u32),
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let transparent = self.handover.is_some();
        let opts = PopupConfigOpts::new(
            "Win32 popup",
            "the GPU adapter can't present to this Win32 popup",
            transparent,
            false,
            true,
        );
        let reconfigured = self.inner.validate_and_configure(size, rt, opts)?;
        if reconfigured && transparent {
            self.dcomp_commit = DcompCommitState::Pending;
        }
        let clear = if rt.transparent {
            [0.0; 4]
        } else {
            rt.clear_color_for([size.0 as f32, size.1 as f32])
        };
        let outcome = self.inner.present_configured(size, clear, rt, &mut || {})?;
        if outcome == PresentOutcome::Presented
            && self.dcomp_commit == DcompCommitState::Pending
            && let Some(handover) = &self.handover
        {
            handover
                .commit()
                .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
            self.dcomp_commit = DcompCommitState::Committed;
        }
        Ok(outcome)
    }

    /// Explicitly retires the last submission and drops `AlphaSurface` -> `Renderer` ->
    /// `wgpu::Surface` -> `Handover` before the caller invokes `DestroyWindow(hwnd)`.
    #[doc(hidden)] pub fn teardown(&mut self) {
        self.inner.teardown(false);
        drop(self.handover.take());
        self.dcomp_commit = DcompCommitState::NotUsed;
    }
}

impl Drop for Win32PopupSurface {
    fn drop(&mut self) {
        self.teardown();
    }
}
