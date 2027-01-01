//! Rune-owned DX12 / DirectComposition GPU surface (with a `WS_EX_LAYERED` `CpuPainter` fallback
//! when no live GPU is attached) for a native Win32 popup `HWND`.
//!
//! When a GPU is live, shares the parent window's [`Gpu`] device and queue (never creating a
//! second D3D12 device per popup), never exposes raw handles to callers, and enforces strict
//! teardown order: `AlphaSurface` -> `Renderer` -> `wgpu::Surface` (DXGI swap chain) -> `Handover`
//! (DirectComposition target/visual) -> `DestroyWindow(hwnd)`. When the parent window stays on
//! `CpuPainter`, presents premultiplied BGRA8 frames via `UpdateLayeredWindowIndirect` (`ULW_ALPHA`).

use std::num::NonZeroIsize;

use rune_win32::Win32::Foundation::HWND;
use winit::raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
};

use super::machine::{
    PopupWindowChrome, resolve_cpu_popup_window_chrome, resolve_popup_window_chrome,
};
use crate::platform::win32::dcomp_handover::Handover;
use crate::platform::win32::layered::{LayeredPresenter, MAX_LAYERED_DIM, RealLayeredSeam};
use crate::platform::win32::tooltip::clamp_premultiplied_bgra;
#[doc(hidden)] pub use crate::popup::cpu_surface::has_surface_renderer;
use crate::popup::cpu_surface::{PopupCpuPainter, PopupSurfaceKind, current_surface_kind};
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

/// Resolved renderer, window chrome, and dimension limit for opening a Win32 popup `HWND`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32OpenPlan {
    pub kind: PopupSurfaceKind,
    pub use_dcomp: bool,
    pub chrome: PopupWindowChrome,
    pub max_dim: u32,
}

/// Selects GPU vs CPU layered presentation and matching Win32 window chrome for a new popup.
#[doc(hidden)] pub fn resolve_open_plan(
    windows_build: Option<u32>,
    parent_topmost: bool,
    passive: bool,
) -> Result<Win32OpenPlan, PopupFallbackReason> {
    let kind = current_surface_kind()?;
    match kind {
        PopupSurfaceKind::Gpu => {
            let use_dcomp = prefers_direct_composition();
            Ok(Win32OpenPlan {
                kind,
                use_dcomp,
                chrome: resolve_popup_window_chrome(
                    windows_build,
                    use_dcomp,
                    parent_topmost,
                    passive,
                ),
                max_dim: live_max_texture_dim(),
            })
        }
        PopupSurfaceKind::Cpu => Ok(Win32OpenPlan {
            kind,
            use_dcomp: false,
            chrome: resolve_cpu_popup_window_chrome(parent_topmost, passive),
            max_dim: MAX_LAYERED_DIM,
        }),
    }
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

struct Win32CpuSurface {
    hwnd: isize,
    presenter: LayeredPresenter<RealLayeredSeam>,
    painter: PopupCpuPainter,
}

enum Win32SurfaceInner {
    /// Field declaration order guarantees that even on unwind, `inner` (owning `wgpu::Surface` /
    /// DXGI swap chain) drops strictly before `handover` (DirectComposition target/visual).
    Gpu {
        inner: PopupGpuSurface,
        handover: Option<Handover>,
        dcomp_commit: DcompCommitState,
    },
    Cpu(Option<Box<Win32CpuSurface>>),
}

/// Rune-owned Win32 popup surface (shared GPU or `WS_EX_LAYERED` `CpuPainter` fallback).
///
/// Always drops strictly before the caller invokes `DestroyWindow(hwnd)`.
#[doc(hidden)] pub struct Win32PopupSurface(Win32SurfaceInner);

impl Win32PopupSurface {
    /// Attaches the surface selected by `plan` to `hwnd`.
    ///
    /// # Safety
    /// Same preconditions as [`Self::try_create`].
    #[allow(unsafe_code)]
    #[doc(hidden)] pub unsafe fn try_create_for(
        hwnd: HWND,
        plan: Win32OpenPlan,
    ) -> Result<Self, PopupFallbackReason> {
        match plan.kind {
            // SAFETY: caller upholds live UI-thread `HWND` and teardown order.
            PopupSurfaceKind::Gpu => unsafe { Self::try_create(hwnd, plan.use_dcomp) },
            PopupSurfaceKind::Cpu => Self::try_create_cpu(hwnd),
        }
    }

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
        Ok(Self(Win32SurfaceInner::Gpu {
            inner,
            handover,
            dcomp_commit,
        }))
    }

    /// Creates a `WS_EX_LAYERED` CPU popup surface backed by `UpdateLayeredWindowIndirect`.
    #[doc(hidden)] pub fn try_create_cpu(hwnd: HWND) -> Result<Self, PopupFallbackReason> {
        let raw_hwnd = NonZeroIsize::new(hwnd as isize).ok_or(PopupFallbackReason::BackendError)?;
        Ok(Self(Win32SurfaceInner::Cpu(Some(Box::new(
            Win32CpuSurface {
                hwnd: raw_hwnd.get(),
                presenter: LayeredPresenter::new(RealLayeredSeam),
                painter: PopupCpuPainter::new(),
            },
        )))))
    }

    #[doc(hidden)] pub fn max_texture_dim(&self) -> u32 {
        match &self.0 {
            Win32SurfaceInner::Gpu { inner, .. } => inner.max_texture_dim(),
            Win32SurfaceInner::Cpu(_) => MAX_LAYERED_DIM,
        }
    }

    /// Configures (or resizes) the backing surface to `size`, renders `rt`, and presents it.
    /// `origin` is the popup's physical desktop top-left (used by `UpdateLayeredWindowIndirect` on
    /// the CPU path).
    #[doc(hidden)] pub fn configure_and_present(
        &mut self,
        origin: (i32, i32),
        size: (u32, u32),
        rt: &mut RuntimeCore,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        match &mut self.0 {
            Win32SurfaceInner::Gpu {
                inner,
                handover,
                dcomp_commit,
            } => {
                let transparent = handover.is_some();
                let opts = PopupConfigOpts::new(
                    "Win32 popup",
                    "the GPU adapter can't present to this Win32 popup",
                    transparent,
                    false,
                    true,
                );
                let reconfigured = inner.validate_and_configure(size, rt, opts)?;
                if reconfigured && transparent {
                    *dcomp_commit = DcompCommitState::Pending;
                }
                let clear = if rt.transparent {
                    [0.0; 4]
                } else {
                    rt.clear_color_for([size.0 as f32, size.1 as f32])
                };
                let outcome = inner.present_configured(size, clear, rt, &mut || {})?;
                if outcome == PresentOutcome::Presented
                    && *dcomp_commit == DcompCommitState::Pending
                    && let Some(handover) = handover.as_ref()
                {
                    handover
                        .commit()
                        .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
                    *dcomp_commit = DcompCommitState::Committed;
                }
                Ok(outcome)
            }
            Win32SurfaceInner::Cpu(slot) => {
                let cpu = slot
                    .as_deref_mut()
                    .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
                if size.0 == 0
                    || size.1 == 0
                    || size.0 > MAX_LAYERED_DIM
                    || size.1 > MAX_LAYERED_DIM
                {
                    return Err(PopupFallbackReason::InvalidPlacement);
                }
                rt.transparent = true;
                let (pixels, stride, reallocated) = cpu
                    .presenter
                    .ensure_surface(size)
                    .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
                let painted =
                    cpu.painter
                        .paint_into(rt, size, [0.0; 4], pixels, stride, !reallocated)?;
                clamp_premultiplied_bgra(pixels, size, stride);
                let dirty = cpu.painter.upload_rects(&painted, size, stride);
                cpu.presenter
                    .present_frame(cpu.hwnd, origin, size, 255, dirty)
                    .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?;
                Ok(PresentOutcome::Presented)
            }
        }
    }

    /// Explicitly retires the last GPU submission and drops `AlphaSurface` -> `Renderer` ->
    /// `wgpu::Surface` -> `Handover` (or releases the CPU DIB) before `DestroyWindow(hwnd)`.
    #[doc(hidden)] pub fn teardown(&mut self) {
        match &mut self.0 {
            Win32SurfaceInner::Gpu {
                inner,
                handover,
                dcomp_commit,
            } => {
                inner.teardown(false);
                drop(handover.take());
                *dcomp_commit = DcompCommitState::NotUsed;
            }
            Win32SurfaceInner::Cpu(slot) => {
                if let Some(mut cpu) = slot.take() {
                    cpu.presenter.release_surface();
                }
            }
        }
    }
}

impl Drop for Win32PopupSurface {
    fn drop(&mut self) {
        self.teardown();
    }
}
