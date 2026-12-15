//! DXGI flip-model swapchain (`DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`), `FRAME_LATENCY_WAITABLE_OBJECT`,
//! `ALLOW_TEARING` (strictly for `PresentMode::Immediate`), `Present1` dirty rects, `SetColorSpace1`,
//! LUID validation guard, and lazy System32 `dcomp.dll` DirectComposition hosting.

#![allow(unsafe_code)]

use std::fmt;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LUID, RECT};
use windows::Win32::Graphics::DirectComposition::IDCompositionVisual;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_STATE_PRESENT, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE, DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED,
    DXGI_ALPHA_MODE_UNSPECIFIED, DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::Interface;

use super::dcomp::DCompState;
use super::device::Dx12Device;
use super::sync::Dx12Queue;
use super::upload::Dx12Texture;
use super::map_texture_format_nosrgb;
use crate::types;

/// Surface configuration / acquisition / presentation error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceError {
    Timeout,
    Outdated,
    Lost,
    OutOfMemory,
    Other(String),
}

impl fmt::Display for SurfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("surface acquire timed out"),
            Self::Outdated => f.write_str("surface swapchain is outdated"),
            Self::Lost => f.write_str("surface or GPU device lost"),
            Self::OutOfMemory => f.write_str("surface out of memory"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for SurfaceError {}

/// Validates that `factory` contains `adapter_luid` via `EnumAdapterByLuid` BEFORE calling
/// `CreateSwapChainForHwnd` / `CreateSwapChainForComposition`, preventing Windows 11 `dxgi.dll`
/// null-pointer dereferences (`CDXGIBaseAdapter::InternalGetAdapterDesc+0x0`).
pub fn ensure_factory_has_adapter_luid(
    factory: &IDXGIFactory4,
    adapter_luid: LUID,
) -> Result<(), SurfaceError> {
    // SAFETY: `factory` is a live `IDXGIFactory4`.
    match unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(adapter_luid) } {
        Ok(_) => Ok(()),
        Err(err) => Err(SurfaceError::Other(format!(
            "DXGI factory lacks adapter LUID ({:#x}, {:#x}): {}",
            adapter_luid.HighPart,
            adapter_luid.LowPart,
            err.message()
        ))),
    }
}

/// Computes DXGI swapchain flags for `present_mode`: enables `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING`
/// strictly for `PresentMode::Immediate` (matching Dawn/Chromium).
pub fn swapchain_flags(
    supports_allow_tearing: bool,
    present_mode: types::PresentMode,
) -> DXGI_SWAP_CHAIN_FLAG {
    let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    if supports_allow_tearing && present_mode == types::PresentMode::Immediate {
        flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
    }
    flags
}

/// Maps `SurfaceColorSpace` to `DXGI_COLOR_SPACE_TYPE` for `IDXGISwapChain3::SetColorSpace1`.
pub fn map_surface_color_space(space: types::SurfaceColorSpace) -> DXGI_COLOR_SPACE_TYPE {
    match space {
        types::SurfaceColorSpace::Auto
        | types::SurfaceColorSpace::Srgb
        | types::SurfaceColorSpace::ExtendedSrgb => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        types::SurfaceColorSpace::ExtendedSrgbLinear => DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
        types::SurfaceColorSpace::DisplayP3 | types::SurfaceColorSpace::ExtendedDisplayP3 => {
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020
        }
        types::SurfaceColorSpace::Bt2100Pq | types::SurfaceColorSpace::Bt2100Hlg => {
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        }
    }
}

fn map_alpha_mode(mode: types::CompositeAlphaMode, is_composition: bool) -> DXGI_ALPHA_MODE {
    if !is_composition {
        return DXGI_ALPHA_MODE_UNSPECIFIED;
    }
    match mode {
        types::CompositeAlphaMode::PreMultiplied => DXGI_ALPHA_MODE_PREMULTIPLIED,
        types::CompositeAlphaMode::Opaque | types::CompositeAlphaMode::Auto => DXGI_ALPHA_MODE_IGNORE,
        _ => DXGI_ALPHA_MODE_PREMULTIPLIED,
    }
}

struct WaitableHandle(HANDLE);

// SAFETY: Win32 waitable object handle is a kernel object safe to move across threads.
unsafe impl Send for WaitableHandle {}
// SAFETY: `WaitForSingleObject` on a kernel handle is thread-safe.
unsafe impl Sync for WaitableHandle {}

impl Drop for WaitableHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: owned waitable handle returned by `GetFrameLatencyWaitableObject`.
            unsafe {
                CloseHandle(self.0).ok();
            }
        }
    }
}

/// Live configured swapchain resources owned inside [`SwapchainState::Configured`].
pub struct ConfiguredSwapchain {
    pub raw: IDXGISwapChain3,
    pub buffers: Vec<Dx12Texture>,
    pub format: types::TextureFormat,
    pub width: u32,
    pub height: u32,
    pub present_mode: types::PresentMode,
    pub allow_tearing: bool,
    pub is_composition: bool,
    waitable: Option<WaitableHandle>,
}

/// Explicit swapchain lifecycle state machine.
pub enum SwapchainState {
    Unconfigured,
    Configured(Box<ConfiguredSwapchain>),
    Lost,
}

/// Events driving [`SwapchainState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapchainEvent {
    Configure {
        allow_tearing: bool,
        is_composition: bool,
    },
    Acquire,
    SurfaceLost,
    Unconfigure,
}

/// Side effect produced by [`SwapchainState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapchainEffect {
    CreateFresh,
    ResizeExisting,
    AcquireFromConfigured,
    RejectNotConfigured,
    RejectLost,
    Cleared,
}

impl SwapchainState {
    /// Pure transition policy deciding between `ResizeBuffers`, fresh recreation (required when
    /// toggling `ALLOW_TEARING` or composition mode), acquisition, and surface loss.
    pub fn step(&mut self, event: SwapchainEvent) -> SwapchainEffect {
        match (&*self, event) {
            (
                Self::Configured(sc),
                SwapchainEvent::Configure {
                    allow_tearing,
                    is_composition,
                },
            ) => {
                if sc.allow_tearing == allow_tearing && sc.is_composition == is_composition {
                    SwapchainEffect::ResizeExisting
                } else {
                    *self = Self::Unconfigured;
                    SwapchainEffect::CreateFresh
                }
            }
            (Self::Unconfigured | Self::Lost, SwapchainEvent::Configure { .. }) => {
                *self = Self::Unconfigured;
                SwapchainEffect::CreateFresh
            }
            (Self::Configured(_), SwapchainEvent::Acquire) => {
                SwapchainEffect::AcquireFromConfigured
            }
            (Self::Unconfigured, SwapchainEvent::Acquire) => SwapchainEffect::RejectNotConfigured,
            (Self::Lost, SwapchainEvent::Acquire) => SwapchainEffect::RejectLost,
            (_, SwapchainEvent::SurfaceLost) => {
                *self = Self::Lost;
                SwapchainEffect::RejectLost
            }
            (_, SwapchainEvent::Unconfigure) => {
                *self = Self::Unconfigured;
                SwapchainEffect::Cleared
            }
        }
    }

    pub fn is_configured(&self) -> bool {
        matches!(self, Self::Configured(_))
    }

    pub fn is_lost(&self) -> bool {
        matches!(self, Self::Lost)
    }
}

enum SurfaceTargetKind {
    Hwnd(HWND),
    ExternalVisual(IDCompositionVisual),
}

// SAFETY: `HWND` and `IDCompositionVisual` handles are protected by `Dx12Surface`'s mutex.
unsafe impl Send for SurfaceTargetKind {}
// SAFETY: all access is synchronized by `Dx12Surface`'s mutex.
unsafe impl Sync for SurfaceTargetKind {}

struct SurfaceInner {
    state: SwapchainState,
    dcomp: DCompState,
    dirty_rects: Vec<RECT>,
}

/// Concrete zero-vtable DX12 presentation surface.
pub struct Dx12Surface {
    factory: IDXGIFactory4,
    supports_allow_tearing: bool,
    target: SurfaceTargetKind,
    inner: Arc<Mutex<SurfaceInner>>,
}

impl Dx12Surface {
    pub(crate) fn for_hwnd(
        factory: IDXGIFactory4,
        supports_allow_tearing: bool,
        hwnd: HWND,
    ) -> Self {
        Self {
            factory,
            supports_allow_tearing,
            target: SurfaceTargetKind::Hwnd(hwnd),
            inner: Arc::new(Mutex::new(SurfaceInner {
                state: SwapchainState::Unconfigured,
                dcomp: DCompState::Cold,
                dirty_rects: Vec::new(),
            })),
        }
    }

    pub fn for_composition_visual(
        factory: IDXGIFactory4,
        supports_allow_tearing: bool,
        visual: IDCompositionVisual,
    ) -> Self {
        Self {
            factory,
            supports_allow_tearing,
            target: SurfaceTargetKind::ExternalVisual(visual),
            inner: Arc::new(Mutex::new(SurfaceInner {
                state: SwapchainState::Unconfigured,
                dcomp: DCompState::Cold,
                dirty_rects: Vec::new(),
            })),
        }
    }

    /// Sets dirty rectangles (in swapchain pixels) for the next `Present1` call; cleared on present.
    pub fn set_present_rects(&self, rects: &[RECT]) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.dirty_rects.clear();
        guard.dirty_rects.extend_from_slice(rects);
    }

    /// Configures or resizes the flip-model swapchain for `device` and `queue`.
    pub fn configure(
        &self,
        device: &Dx12Device,
        queue: &Dx12Queue,
        config: &types::SurfaceConfiguration,
    ) -> Result<(), SurfaceError> {
        if config.width == 0 || config.height == 0 {
            return Err(SurfaceError::Other("swapchain extent must be non-zero".into()));
        }
        let allow_tearing =
            self.supports_allow_tearing && config.present_mode == types::PresentMode::Immediate;
        let is_composition = matches!(self.target, SurfaceTargetKind::ExternalVisual(_))
            || config.alpha_mode == types::CompositeAlphaMode::PreMultiplied;
        let flags = swapchain_flags(self.supports_allow_tearing, config.present_mode);
        let max_latency = config.desired_maximum_frame_latency.clamp(1, 15);
        let buffer_count = (max_latency + 1).clamp(2, 16);
        let non_srgb = map_texture_format_nosrgb(config.format);

        // Drain the GPU queue before resizing or replacing back buffers.
        drop(device.poll(types::PollType::wait_indefinitely()));

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let effect = guard.state.step(SwapchainEvent::Configure {
            allow_tearing,
            is_composition,
        });

        let swapchain3: IDXGISwapChain3 = match effect {
            SwapchainEffect::ResizeExisting => {
                let SwapchainState::Configured(mut existing) =
                    std::mem::replace(&mut guard.state, SwapchainState::Unconfigured)
                else {
                    unreachable!();
                };
                // Drop all COM references to old back buffers before `ResizeBuffers`.
                existing.buffers.clear();
                // SAFETY: all back buffer references were released and GPU queue is idle.
                unsafe {
                    existing.raw.ResizeBuffers(
                        buffer_count,
                        config.width,
                        config.height,
                        non_srgb,
                        flags,
                    )
                }
                .map_err(|e| SurfaceError::Other(format!("ResizeBuffers: {}", e.message())))?;
                existing.raw
            }
            SwapchainEffect::CreateFresh => {
                ensure_factory_has_adapter_luid(&self.factory, device.adapter_luid())?;
                let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: config.width,
                    Height: config.height,
                    Format: non_srgb,
                    Stereo: false.into(),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: buffer_count,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: map_alpha_mode(config.alpha_mode, is_composition),
                    Flags: flags.0 as u32,
                };
                let sc1: IDXGISwapChain1 = match (&self.target, is_composition) {
                    (SurfaceTargetKind::Hwnd(hwnd), false) => {
                        // SAFETY: `factory`, `queue`, and `hwnd` are live; LUID was validated above.
                        let sc = unsafe {
                            self.factory.CreateSwapChainForHwnd(
                                queue.raw_queue(),
                                *hwnd,
                                &sc_desc,
                                None,
                                None,
                            )
                        }
                        .map_err(|e| {
                            SurfaceError::Other(format!("CreateSwapChainForHwnd: {}", e.message()))
                        })?;
                        // SAFETY: disable DXGI Alt+Enter interception on our HWND.
                        unsafe {
                            self.factory.MakeWindowAssociation(
                                *hwnd,
                                DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER,
                            )
                        }
                        .ok();
                        sc
                    }
                    (SurfaceTargetKind::Hwnd(hwnd), true) => {
                        // SAFETY: `factory` and `queue` are live; LUID was validated above.
                        let sc = unsafe {
                            self.factory.CreateSwapChainForComposition(
                                queue.raw_queue(),
                                &sc_desc,
                                None,
                            )
                        }
                        .map_err(|e| {
                            SurfaceError::Other(format!(
                                "CreateSwapChainForComposition: {}",
                                e.message()
                            ))
                        })?;
                        let sc3: IDXGISwapChain3 = sc
                            .cast()
                            .map_err(|e| SurfaceError::Other(format!("cast IDXGISwapChain3: {e}")))?;
                        let bound = guard
                            .dcomp
                            .get_or_bind(*hwnd)
                            .map_err(SurfaceError::Other)?;
                        bound.bind_swapchain(&sc3).map_err(SurfaceError::Other)?;
                        sc
                    }
                    (SurfaceTargetKind::ExternalVisual(visual), _) => {
                        // SAFETY: `factory` and `queue` are live; LUID was validated above.
                        let sc = unsafe {
                            self.factory.CreateSwapChainForComposition(
                                queue.raw_queue(),
                                &sc_desc,
                                None,
                            )
                        }
                        .map_err(|e| {
                            SurfaceError::Other(format!(
                                "CreateSwapChainForComposition: {}",
                                e.message()
                            ))
                        })?;
                        // SAFETY: attaching swapchain to caller-provided `IDCompositionVisual`.
                        unsafe { visual.SetContent(&sc) }
                            .map_err(|e| SurfaceError::Other(format!("SetContent: {}", e.message())))?;
                        sc
                    }
                };
                sc1.cast::<IDXGISwapChain3>()
                    .map_err(|e| SurfaceError::Other(format!("cast IDXGISwapChain3: {e}")))?
            }
            _ => return Err(SurfaceError::Lost),
        };

        // Apply color space unconditionally so reconfiguring away from HDR10 resets state cleanly.
        let color_space = map_surface_color_space(config.color_space);
        // SAFETY: `swapchain3` is a live `IDXGISwapChain3`.
        unsafe { swapchain3.SetColorSpace1(color_space) }
            .map_err(|e| SurfaceError::Other(format!("SetColorSpace1: {}", e.message())))?;

        // Configure waitable frame latency object.
        // SAFETY: `max_latency` is clamped to `1..=15` and `FRAME_LATENCY_WAITABLE_OBJECT` is set.
        unsafe { swapchain3.SetMaximumFrameLatency(max_latency) }.ok();
        // SAFETY: returns owned waitable handle for this swapchain.
        let waitable_raw = unsafe { swapchain3.GetFrameLatencyWaitableObject() };
        let waitable = if waitable_raw.is_invalid() {
            None
        } else {
            Some(WaitableHandle(waitable_raw))
        };

        let mut buffers = Vec::with_capacity(buffer_count as usize);
        let tex_desc = types::TextureDescriptor {
            label: Some("dx12 swapchain backbuffer"),
            size: types::Extent3d {
                width: config.width,
                height: config.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: types::TextureDimension::D2,
            format: config.format,
            usage: config.usage | types::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[] as &[types::TextureFormat],
        };
        for idx in 0..buffer_count {
            // SAFETY: `idx < buffer_count` on live `swapchain3`.
            let res: ID3D12Resource = unsafe { swapchain3.GetBuffer(idx) }
                .map_err(|e| SurfaceError::Other(format!("GetBuffer({idx}): {}", e.message())))?;
            buffers.push(device.texture_from_raw(res, &tex_desc, D3D12_RESOURCE_STATE_PRESENT));
        }

        guard.state = SwapchainState::Configured(Box::new(ConfiguredSwapchain {
            raw: swapchain3,
            buffers,
            format: config.format,
            width: config.width,
            height: config.height,
            present_mode: config.present_mode,
            allow_tearing,
            is_composition,
            waitable,
        }));
        Ok(())
    }

    /// Acquires the next back buffer texture after waiting on the waitable frame latency object.
    pub fn get_current_texture(&self) -> Result<Dx12SurfaceTexture, SurfaceError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.state.step(SwapchainEvent::Acquire) {
            SwapchainEffect::AcquireFromConfigured => {}
            SwapchainEffect::RejectNotConfigured => return Err(SurfaceError::Outdated),
            _ => return Err(SurfaceError::Lost),
        }
        let SwapchainState::Configured(sc) = &guard.state else {
            return Err(SurfaceError::Lost);
        };
        if let Some(ref waitable) = sc.waitable {
            // SAFETY: waiting on swapchain's waitable frame-latency handle (bounded 1000 ms).
            unsafe {
                let _ = WaitForSingleObject(waitable.0, 1_000);
            }
        }
        // SAFETY: `sc.raw` is a live `IDXGISwapChain3`.
        let idx = unsafe { sc.raw.GetCurrentBackBufferIndex() } as usize;
        let texture = sc
            .buffers
            .get(idx)
            .cloned()
            .ok_or(SurfaceError::Outdated)?;
        Ok(Dx12SurfaceTexture {
            texture,
            inner: Arc::clone(&self.inner),
            presented: false,
        })
    }

    pub fn is_dcomp_bound(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dcomp
            .is_bound()
    }
}

/// Acquired back buffer returned by [`Dx12Surface::get_current_texture`].
pub struct Dx12SurfaceTexture {
    pub texture: Dx12Texture,
    inner: Arc<Mutex<SurfaceInner>>,
    presented: bool,
}

impl Dx12SurfaceTexture {
    /// Presents this frame via `IDXGISwapChain1::Present1`, applying any staged dirty rectangles
    /// and `DXGI_PRESENT_ALLOW_TEARING` when `Immediate` + tearing is enabled.
    pub fn present(mut self) -> Result<(), SurfaceError> {
        self.presented = true;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut dirty = std::mem::take(&mut guard.dirty_rects);
        let SwapchainState::Configured(sc) = &guard.state else {
            return Err(SurfaceError::Lost);
        };
        let (sync_interval, flags) = match sc.present_mode {
            types::PresentMode::Immediate if sc.allow_tearing => (0, DXGI_PRESENT_ALLOW_TEARING),
            types::PresentMode::Immediate | types::PresentMode::Mailbox => (0, DXGI_PRESENT(0)),
            types::PresentMode::Fifo | types::PresentMode::FifoRelaxed | types::PresentMode::AutoVsync | types::PresentMode::AutoNoVsync => (1, DXGI_PRESENT(0)),
        };
        let params = DXGI_PRESENT_PARAMETERS {
            DirtyRectsCount: dirty.len() as u32,
            pDirtyRects: if dirty.is_empty() {
                std::ptr::null_mut()
            } else {
                dirty.as_mut_ptr()
            },
            pScrollRect: std::ptr::null_mut(),
            pScrollOffset: std::ptr::null_mut(),
        };
        // SAFETY: `sc.raw` is a live `IDXGISwapChain3`; `params` and `dirty` outlive `Present1`.
        let hr = unsafe { sc.raw.Present1(sync_interval, flags, &params) };
        if hr.is_err() {
            let code = hr.0 as u32;
            if code == 0x887A_0005 || code == 0x887A_0007 {
                let _ = guard.state.step(SwapchainEvent::SurfaceLost);
                return Err(SurfaceError::Lost);
            }
            return Err(SurfaceError::Other(format!("Present1 failed: {hr:?}")));
        }
        Ok(())
    }
}