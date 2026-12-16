//! DXGI flip-model swapchain (`DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`), `FRAME_LATENCY_WAITABLE_OBJECT`,
//! `ALLOW_TEARING` (strictly for `PresentMode::Immediate`), `Present1` clamped dirty rects,
//! exact `SetColorSpace1` mapping, LUID + queue-ownership validation, external backbuffer ref
//! safety, and lazy System32 `dcomp.dll` DirectComposition hosting.

#![allow(unsafe_code)]

mod policy;

use std::fmt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LUID, RECT};

use crate::win_com::dxgi::*;
use crate::win_com::{
    D3D12_RESOURCE_STATE_PRESENT, DxWrapper, ID3D12Resource, IDCompositionVisual, hr_message,
    is_invalid_handle,
};

use super::dcomp::{DCompEvent, DCompState};
use super::device::Dx12Device;
use super::map_texture_format_nosrgb;
use super::sync::{Dx12Queue, Dx12SyncState};
use super::upload::Dx12Texture;
use crate::types;

use policy::map_alpha_mode;
pub(crate) use policy::{
    can_resize_swapchain, clamp_dirty_rects, mode_uses_waitable, wait_for_frame_latency,
};
pub use policy::{map_surface_color_space, swapchain_flags, swapchain_flags_with_waitable};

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
/// `CreateSwapChainForHwnd` / `CreateSwapChainForComposition`.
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
            hr_message(err)
        ))),
    }
}

struct WaitableHandle(HANDLE);
// SAFETY: Win32 waitable object handle is a kernel object safe to move across threads.
unsafe impl Send for WaitableHandle {}
// SAFETY: `WaitForSingleObject` on a kernel handle is thread-safe.
unsafe impl Sync for WaitableHandle {}

impl Drop for WaitableHandle {
    fn drop(&mut self) {
        if !is_invalid_handle(self.0) {
            // SAFETY: owned waitable handle returned by `GetFrameLatencyWaitableObject`.
            unsafe { CloseHandle(self.0); }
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
    pub(crate) has_waitable: bool,
    pub(crate) max_latency: u32,
    waitable: Option<WaitableHandle>,
    pub(crate) sync: Arc<Dx12SyncState>,
}

/// Explicit swapchain lifecycle state machine.
pub enum SwapchainState {
    Unconfigured,
    Configured(Box<ConfiguredSwapchain>),
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapchainEvent {
    Configure { allow_tearing: bool, is_composition: bool },
    Acquire,
    SurfaceLost,
    Unconfigure,
}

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
    pub fn step(&mut self, event: SwapchainEvent) -> SwapchainEffect {
        match (&*self, event) {
            (
                Self::Configured(sc),
                SwapchainEvent::Configure { allow_tearing, is_composition },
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

    pub(crate) fn step_configure(&mut self, allow_tearing: bool, is_composition: bool, has_waitable: bool) -> SwapchainEffect {
        if let Self::Configured(sc) = &*self {
            if can_resize_swapchain(sc.allow_tearing, sc.is_composition, sc.has_waitable, allow_tearing, is_composition, has_waitable) {
                return SwapchainEffect::ResizeExisting;
            }
        }
        *self = Self::Unconfigured;
        SwapchainEffect::CreateFresh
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
    waitable_mode: types::Dx12UseFrameLatencyWaitableObject,
    target: SurfaceTargetKind,
    inner: Arc<Mutex<SurfaceInner>>,
}

impl Dx12Surface {
    fn new_surface(
        factory: IDXGIFactory4,
        supports_allow_tearing: bool,
        target: SurfaceTargetKind,
    ) -> Self {
        Self {
            factory,
            supports_allow_tearing,
            waitable_mode: types::Dx12UseFrameLatencyWaitableObject::Wait,
            target,
            inner: Arc::new(Mutex::new(SurfaceInner {
                state: SwapchainState::Unconfigured,
                dcomp: DCompState::Cold,
                dirty_rects: Vec::new(),
            })),
        }
    }

    pub(crate) fn for_hwnd(factory: IDXGIFactory4, supports_allow_tearing: bool, hwnd: HWND) -> Self {
        Self::new_surface(factory, supports_allow_tearing, SurfaceTargetKind::Hwnd(hwnd))
    }

    pub fn for_composition_visual(
        factory: IDXGIFactory4,
        supports_allow_tearing: bool,
        visual: IDCompositionVisual,
    ) -> Self {
        Self::new_surface(factory, supports_allow_tearing, SurfaceTargetKind::ExternalVisual(visual))
    }

    /// Construction-only helper setting the waitable policy before [`Self::configure`].
    #[must_use]
    pub(crate) fn with_waitable_mode(mut self, mode: types::Dx12UseFrameLatencyWaitableObject) -> Self {
        debug_assert!(
            !self.inner.lock().unwrap_or_else(|e| e.into_inner()).state.is_configured(),
            "Dx12Surface::with_waitable_mode must only be called before configure"
        );
        self.waitable_mode = mode;
        self
    }

    /// Sets dirty rectangles (in swapchain pixels) for the next `Present1` call; cleared on present
    /// or resize.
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
        if !queue.belongs_to(device) {
            return Err(SurfaceError::Other(
                "queue passed to Dx12Surface::configure does not belong to device".into(),
            ));
        }
        if config.width == 0 || config.height == 0 {
            return Err(SurfaceError::Other("swapchain extent must be non-zero".into()));
        }
        let color_space = map_surface_color_space(config.color_space)?;
        if device.is_lost() {
            return Err(SurfaceError::Lost);
        }
        let foreign_of = |g: &SurfaceInner| match &g.state {
            SwapchainState::Configured(sc) if !Arc::ptr_eq(&sc.sync, &device.sync) => {
                Some(Arc::clone(&sc.sync))
            }
            _ => None,
        };
        let drain_foreign = |sync: &Dx12SyncState| {
            // Leave the existing swapchain preserved in `self.inner` if drain fails unproven.
            sync.drain_idle_and_reap(|| {}).map_err(|e| {
                SurfaceError::Other(format!("previous device queue idle wait before configure: {e}"))
            })
        };
        // Drain any different device owning this surface before draining `device` or inspecting
        // backbuffer strong counts, so its in-flight `"dx12_present"` references drop first.
        let mut drained_foreign = foreign_of(&self.inner.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(ref old_sync) = drained_foreign {
            drain_foreign(old_sync)?;
        }
        device.wait_for_queue_idle().map_err(|e| {
            if e.is_device_lost() {
                SurfaceError::Lost
            } else {
                SurfaceError::Other(format!("queue idle wait before configure: {e}"))
            }
        })?;
        if device.is_lost() {
            return Err(SurfaceError::Lost);
        }

        let allow_tearing =
            self.supports_allow_tearing && config.present_mode == types::PresentMode::Immediate;
        let is_composition = matches!(self.target, SurfaceTargetKind::ExternalVisual(_))
            || config.alpha_mode == types::CompositeAlphaMode::PreMultiplied;
        let has_waitable = mode_uses_waitable(&self.waitable_mode);
        let flags = swapchain_flags_with_waitable(
            self.supports_allow_tearing,
            config.present_mode,
            &self.waitable_mode,
        );
        let max_latency = config.desired_maximum_frame_latency.clamp(1, 15);
        let buffer_count = (max_latency + 1).clamp(2, 16);
        let non_srgb = map_texture_format_nosrgb(config.format);

        // Declared before `guard` so any replaced device's `Arc<Dx12SyncState>` drops outside the lock.
        let mut retired_sync: Option<Arc<Dx12SyncState>> = None;
        let mut guard = loop {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match foreign_of(&g) {
                Some(old_sync)
                    if !drained_foreign.as_ref().is_some_and(|d| Arc::ptr_eq(d, &old_sync)) =>
                {
                    drop(g);
                    drain_foreign(&old_sync)?;
                    drained_foreign = Some(old_sync);
                }
                _ => break g,
            }
        };
        let same_device = matches!(
            &guard.state,
            SwapchainState::Configured(sc) if Arc::ptr_eq(&sc.sync, &device.sync)
        );
        // Refuse resize/reconfigure if any externally acquired backbuffer texture is still held
        // (unless replacing a swapchain owned by a different, already-removed device).
        if let SwapchainState::Configured(ref sc) = guard.state {
            if (same_device || !sc.sync.removed.load(Ordering::Acquire))
                && sc.buffers.iter().any(|b| Arc::strong_count(&b.inner) > 1)
            {
                return Err(SurfaceError::Other(
                    "cannot configure swapchain while an acquired backbuffer texture is still held"
                        .into(),
                ));
            }
        }
        guard.dirty_rects.clear();
        // Detach DirectComposition when switching back to opaque HWND or switching devices.
        if (!is_composition || !same_device) && guard.dcomp.is_bound() {
            let _ = guard.dcomp.step(DCompEvent::Reset);
        }
        // Never `ResizeExisting` across different devices; drop the old swapchain before `CreateFresh`.
        let replace_existing = matches!(
            &guard.state,
            SwapchainState::Configured(sc)
                if !same_device
                    || !can_resize_swapchain(
                        sc.allow_tearing, sc.is_composition, sc.has_waitable,
                        allow_tearing, is_composition, has_waitable,
                    )
        );
        if replace_existing {
            if let SwapchainState::Configured(old) =
                std::mem::replace(&mut guard.state, SwapchainState::Unconfigured)
            {
                let ConfiguredSwapchain { mut buffers, raw, waitable, sync, .. } = *old;
                buffers.clear();
                drop((buffers, raw, waitable));
                retired_sync = Some(sync);
            }
        }

        let effect = guard.state.step_configure(allow_tearing, is_composition, has_waitable);

        let (swapchain3, waitable) = match effect {
            SwapchainEffect::ResizeExisting => {
                let SwapchainState::Configured(mut existing) =
                    std::mem::replace(&mut guard.state, SwapchainState::Unconfigured)
                else {
                    unreachable!();
                };
                existing.buffers.clear();
                // SAFETY: all back buffer references were released and GPU queue is idle.
                if let Err(err) = unsafe {
                    existing.raw.ResizeBuffers(
                        buffer_count,
                        config.width,
                        config.height,
                        non_srgb,
                        flags,
                    )
                } {
                    if guard.dcomp.is_bound() {
                        let _ = guard.dcomp.step(DCompEvent::Reset);
                    }
                    drop(existing);
                    let code = err.0 as u32;
                    if code == 0x887A_0005 || code == 0x887A_0007 {
                        return Err(SurfaceError::Lost);
                    }
                    return Err(SurfaceError::Other(format!("ResizeBuffers: {}", hr_message(err))));
                }
                if has_waitable && existing.max_latency != max_latency {
                    // SAFETY: `max_latency` is clamped to `1..=15` and `FRAME_LATENCY_WAITABLE_OBJECT` is set.
                    unsafe { existing.raw.SetMaximumFrameLatency(max_latency) }.ok();
                }
                // Preserve the existing waitable handle across `ResizeBuffers` without closing or
                // re-calling `GetFrameLatencyWaitableObject`.
                (existing.raw, existing.waitable)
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
                        // SAFETY: `factory`, `queue`, and `hwnd` are live; LUID & queue validated.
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
                            SurfaceError::Other(format!("CreateSwapChainForHwnd: {}", hr_message(e)))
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
                        // SAFETY: `factory` and `queue` are live; LUID & queue validated.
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
                                hr_message(e)
                            ))
                        })?;
                        let sc3: IDXGISwapChain3 = sc
                            .cast()
                            .map_err(|e| SurfaceError::Other(format!("cast IDXGISwapChain3: {e}")))?;
                        let bound = guard.dcomp.get_or_bind(*hwnd).map_err(SurfaceError::Other)?;
                        bound.bind_swapchain(&sc3).map_err(SurfaceError::Other)?;
                        sc
                    }
                    (SurfaceTargetKind::ExternalVisual(visual), _) => {
                        // SAFETY: `factory` and `queue` are live; LUID & queue validated.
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
                                hr_message(e)
                            ))
                        })?;
                        // SAFETY: attaching swapchain to caller-provided `IDCompositionVisual`.
                        unsafe { visual.SetContent(&sc) }
                            .map_err(|e| SurfaceError::Other(format!("SetContent: {}", hr_message(e))))?;
                        sc
                    }
                };
                let sc3 = sc1
                    .cast::<IDXGISwapChain3>()
                    .map_err(|e| SurfaceError::Other(format!("cast IDXGISwapChain3: {e}")))?;
                let waitable = if has_waitable {
                    // SAFETY: `max_latency` is clamped to `1..=15` and `FRAME_LATENCY_WAITABLE_OBJECT` is set.
                    unsafe { sc3.SetMaximumFrameLatency(max_latency) }.ok();
                    // SAFETY: returns owned waitable handle for this newly created swapchain.
                    let raw = unsafe { sc3.GetFrameLatencyWaitableObject() };
                    if is_invalid_handle(raw) { None } else { Some(WaitableHandle(raw)) }
                } else {
                    None
                };
                (sc3, waitable)
            }
            _ => return Err(SurfaceError::Lost),
        };

        // SAFETY: `swapchain3` is a live `IDXGISwapChain3` and `color_space` is validated.
        unsafe { swapchain3.SetColorSpace1(color_space) }
            .map_err(|e| SurfaceError::Other(format!("SetColorSpace1: {}", hr_message(e))))?;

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
                .map_err(|e| SurfaceError::Other(format!("GetBuffer({idx}): {}", hr_message(e))))?;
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
            has_waitable,
            max_latency,
            waitable,
            sync: Arc::clone(&device.sync),
        }));
        drop(guard);
        drop(retired_sync);
        Ok(())
    }

    /// Detaches any active swapchain, drains and reaps the owning queue (dispatching completed
    /// callbacks) outside the surface mutex, and releases backbuffers and `IDXGISwapChain3`.
    pub(crate) fn unconfigure(&self) {
        let taken = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.dirty_rects.clear();
            let _ = guard.dcomp.step(DCompEvent::Reset);
            match std::mem::replace(&mut guard.state, SwapchainState::Unconfigured) {
                SwapchainState::Configured(sc) => Some(sc),
                SwapchainState::Unconfigured | SwapchainState::Lost => None,
            }
        };
        if let Some(sc) = taken {
            let sync = Arc::clone(&sc.sync);
            let mut slot = Some(sc);
            let drained = sync.drain_idle_and_reap(|| {
                if let Some(live) = slot.take() {
                    std::mem::forget(live);
                }
            });
            if drained.is_ok() {
                if let Some(mut old) = slot {
                    old.buffers.clear();
                    drop(old);
                }
            }
        }
    }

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
        wait_for_frame_latency(
            &self.waitable_mode,
            sc.waitable.as_ref().map(|w| w.0),
            1_000,
        )?;
        // SAFETY: `sc.raw` is a live `IDXGISwapChain3`.
        let idx = unsafe { sc.raw.GetCurrentBackBufferIndex() } as usize;
        let texture = sc.buffers.get(idx).cloned().ok_or(SurfaceError::Outdated)?;
        Ok(Dx12SurfaceTexture {
            texture,
            inner: Arc::clone(&self.inner),
            presented: false,
        })
    }

    pub fn is_dcomp_bound(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).dcomp.is_bound()
    }

    #[must_use]
    pub fn get_capabilities(&self, _adapter: &crate::dx12::device::Dx12Adapter) -> types::SurfaceCapabilities {
        let mut present_modes = vec![types::PresentMode::Fifo, types::PresentMode::Mailbox];
        if self.supports_allow_tearing {
            present_modes.push(types::PresentMode::Immediate);
        }
        let alpha_modes = match self.target {
            SurfaceTargetKind::ExternalVisual(_) => {
                vec![types::CompositeAlphaMode::PreMultiplied, types::CompositeAlphaMode::Opaque]
            }
            SurfaceTargetKind::Hwnd(_) => {
                vec![types::CompositeAlphaMode::Opaque, types::CompositeAlphaMode::PreMultiplied]
            }
        };
        let formats = vec![
            types::TextureFormat::Bgra8UnormSrgb,
            types::TextureFormat::Bgra8Unorm,
            types::TextureFormat::Rgba8UnormSrgb,
            types::TextureFormat::Rgba8Unorm,
            types::TextureFormat::Rgb10a2Unorm,
            types::TextureFormat::Rgba16Float,
        ];
        let format_capabilities = formats
            .iter()
            .map(|&format| types::SurfaceFormatCapabilities {
                format,
                color_spaces: match format {
                    types::TextureFormat::Rgba16Float => {
                        types::SurfaceColorSpaces::SRGB | types::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR
                    }
                    types::TextureFormat::Rgb10a2Unorm => {
                        types::SurfaceColorSpaces::SRGB | types::SurfaceColorSpaces::BT2100_PQ
                    }
                    _ => types::SurfaceColorSpaces::SRGB,
                },
            })
            .collect();
        types::SurfaceCapabilities {
            formats,
            format_capabilities,
            present_modes,
            alpha_modes,
            usages: types::TextureUsages::RENDER_ATTACHMENT
                | types::TextureUsages::COPY_SRC
                | types::TextureUsages::COPY_DST,
        }
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &crate::dx12::device::Dx12Adapter,
        width: u32,
        height: u32,
    ) -> Option<types::SurfaceConfiguration> {
        let caps = self.get_capabilities(adapter);
        Some(types::SurfaceConfiguration {
            usage: types::TextureUsages::RENDER_ATTACHMENT,
            format: *caps.formats.first()?,
            color_space: Default::default(),
            width,
            height,
            present_mode: *caps.present_modes.first()?,
            desired_maximum_frame_latency: 2,
            alpha_mode: *caps.alpha_modes.first()?,
            view_formats: Vec::new(),
        })
    }

    #[must_use]
    pub fn display_hdr_info(&self) -> types::DisplayHdrInfo {
        types::DisplayHdrInfo::default()
    }

    #[must_use]
    pub fn buffer_count(&self) -> Option<u32> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.state {
            SwapchainState::Configured(sc) => Some(sc.buffers.len() as u32),
            _ => None,
        }
    }

    #[must_use]
    pub fn waitable_handle(&self) -> Option<HANDLE> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.state {
            SwapchainState::Configured(sc) => sc.waitable.as_ref().map(|w| w.0),
            _ => None,
        }
    }

    #[must_use]
    pub fn swap_chain(&self) -> Option<IDXGISwapChain3> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.state {
            SwapchainState::Configured(sc) => Some(sc.raw.clone()),
            _ => None,
        }
    }

    #[must_use]
    pub fn last_present_count(&self) -> Option<u32> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.state {
            // SAFETY: `GetLastPresentCount` is a read-only query on a live `IDXGISwapChain3`.
            SwapchainState::Configured(sc) => unsafe { sc.raw.GetLastPresentCount() }.ok(),
            _ => None,
        }
    }

    #[must_use]
    pub fn frame_statistics(&self) -> Option<DXGI_FRAME_STATISTICS> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.state {
            SwapchainState::Configured(sc) => {
                let mut stats = DXGI_FRAME_STATISTICS::default();
                // SAFETY: `GetFrameStatistics` writes into `stats` on a live `IDXGISwapChain3`.
                unsafe { sc.raw.GetFrameStatistics(&mut stats) }.ok().map(|()| stats)
            }
            _ => None,
        }
    }
}

impl Drop for Dx12Surface {
    fn drop(&mut self) {
        self.unconfigure();
    }
}

/// Acquired back buffer returned by [`Dx12Surface::get_current_texture`].
pub struct Dx12SurfaceTexture {
    pub texture: Dx12Texture,
    inner: Arc<Mutex<SurfaceInner>>,
    presented: bool,
}

impl Dx12SurfaceTexture {
    /// Presents this frame via `IDXGISwapChain1::Present1`, clamping staged dirty rects to the
    /// current swapchain extent and passing `DXGI_PRESENT_ALLOW_TEARING` when `Immediate` + tearing.
    pub fn present(mut self) -> Result<(), SurfaceError> {
        self.presented = true;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let raw_dirty = std::mem::take(&mut guard.dirty_rects);
        let SwapchainState::Configured(sc) = &guard.state else {
            return Err(SurfaceError::Lost);
        };
        let mut dirty = clamp_dirty_rects(&raw_dirty, sc.width, sc.height);
        let (sync_interval, flags) = match sc.present_mode {
            types::PresentMode::Immediate if sc.allow_tearing => (0, DXGI_PRESENT_ALLOW_TEARING),
            types::PresentMode::Immediate | types::PresentMode::Mailbox => (0, DXGI_PRESENT(0)),
            types::PresentMode::Fifo
            | types::PresentMode::FifoRelaxed
            | types::PresentMode::AutoVsync
            | types::PresentMode::AutoNoVsync => (1, DXGI_PRESENT(0)),
        };
        let params = DXGI_PRESENT_PARAMETERS {
            DirtyRectsCount: dirty.len() as u32,
            pDirtyRects: if dirty.is_empty() { std::ptr::null_mut() } else { dirty.as_mut_ptr() },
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