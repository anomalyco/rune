//! DXGI flip-model swapchain (`FLIP_SEQUENTIAL` / `FLIP_DISCARD`), `FRAME_LATENCY_WAITABLE_OBJECT`,
//! `ALLOW_TEARING` (strictly for `PresentMode::Immediate`), `Present1` clamped dirty rects,
//! exact `SetColorSpace1` mapping, LUID + queue-ownership validation, external backbuffer ref
//! safety, and lazy System32 `dcomp.dll` DirectComposition hosting.

#![allow(unsafe_code)]

mod policy;

use std::fmt;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use rune_win32::Win32::Foundation::{HANDLE, HWND, RECT};

use crate::win_com::dxgi::*;
use crate::win_com::{
    D3D12_RESOURCE_STATE_PRESENT, DxWrapper, ID3D12Resource, IDCompositionVisual, hr_message,
};

use super::Dx12Error;
use super::dcomp::{DCompEvent, DCompState};
use super::device::Dx12Device;
use super::sync::{Dx12Queue, Dx12SyncState};
use super::upload::{Dx12Texture, Dx12TextureView};
use crate::types;

use policy::{
    FramePermitState, PresentSync, SwapchainResizeKey, WaitableHandle, build_default_config,
    build_surface_capabilities, build_swapchain_desc1, classify_present_error,
    effective_dirty_rects, present_increments_count, present_sync_and_flags, select_swap_effect,
    validate_surface_format_and_color_space,
};
pub(crate) use policy::{
    can_resize_swapchain, clamp_dirty_rects, mode_uses_waitable, wait_for_frame_latency,
};
pub use policy::{
    ensure_factory_has_adapter_luid, map_surface_color_space, swapchain_flags,
    swapchain_flags_with_waitable,
};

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

/// Live configured swapchain resources owned inside [`SwapchainState::Configured`].
pub struct ConfiguredSwapchain {
    pub raw: IDXGISwapChain3,
    pub buffers: Vec<Dx12Texture>,
    /// Cached default view paired 1:1 with `buffers`; cleared before `ResizeBuffers`,
    /// replacement, `unconfigure`, or drop so RTV/SRV descriptors and backbuffer refs release.
    default_views: Vec<Dx12TextureView>,
    pub format: types::TextureFormat,
    pub width: u32,
    pub height: u32,
    pub present_mode: types::PresentMode,
    pub allow_tearing: bool,
    pub is_composition: bool,
    pub(crate) has_waitable: bool,
    pub(crate) use_flip_discard: bool,
    pub(crate) max_latency: u32,
    waitable: Option<Arc<WaitableHandle>>,
    permit: FramePermitState,
    generation: u64,
    waitable_gen: u64,
    pub(crate) sync: Arc<Dx12SyncState>,
}

impl ConfiguredSwapchain {
    #[inline]
    const fn resize_key(&self) -> SwapchainResizeKey {
        SwapchainResizeKey {
            allow_tearing: self.allow_tearing,
            is_composition: self.is_composition,
            has_waitable: self.has_waitable,
            use_flip_discard: self.use_flip_discard,
        }
    }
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

    pub(crate) fn step_configure(&mut self, next: SwapchainResizeKey) -> SwapchainEffect {
        if let Self::Configured(sc) = &*self {
            if sc.resize_key().can_resize_to(next) {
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
    prefer_flip_discard: bool,
    next_generation: u64,
    next_waitable_gen: u64,
}

/// Concrete zero-vtable DX12 presentation surface.
pub struct Dx12Surface {
    factory: IDXGIFactory4,
    supports_allow_tearing: bool,
    waitable_mode: types::Dx12UseFrameLatencyWaitableObject,
    target: SurfaceTargetKind,
    inner: Arc<Mutex<SurfaceInner>>,
    present_sync: Arc<PresentSync>,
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
                prefer_flip_discard: false,
                next_generation: 0,
                next_waitable_gen: 0,
            })),
            present_sync: Arc::new(PresentSync::default()),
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

    /// Returns `true` (and clears the flag) if a prior `present()` attempt did not return `S_OK`
    /// (for example `DXGI_STATUS_OCCLUDED`, a present error, or a failed fallback transition),
    /// signaling optimistic `PresentCount` tracking to re-seed synchronously.
    #[must_use]
    pub fn take_present_count_untracked(&self) -> bool {
        self.present_sync.take_count_untracked()
    }

    /// Returns `true` when targeting an external `IDCompositionVisual` or backed by an active
    /// `CreateSwapChainForComposition` swapchain (such as a premultiplied `HWND` surface).
    #[must_use]
    pub fn uses_composition_swapchain(&self) -> bool {
        if matches!(self.target, SurfaceTargetKind::ExternalVisual(_)) {
            return true;
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        matches!(&guard.state, SwapchainState::Configured(sc) if sc.is_composition) || guard.dcomp.is_bound()
    }

    /// Selects `DXGI_SWAP_EFFECT_FLIP_DISCARD` on subsequent [`Self::configure`] calls when
    /// `prefer` is `true` (for example when retained partial damage is disabled). Toggling this
    /// forces swapchain recreation because DXGI forbids changing `SwapEffect` via `ResizeBuffers`.
    pub fn set_prefer_flip_discard(&self, prefer: bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.prefer_flip_discard = prefer;
    }

    /// Sets dirty rectangles (in swapchain pixels) for the next `Present1` call; cleared on present
    /// or resize. Ignored while configured with `DXGI_SWAP_EFFECT_FLIP_DISCARD`.
    pub fn set_present_rects(&self, rects: &[RECT]) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.dirty_rects.clear();
        if !matches!(&guard.state, SwapchainState::Configured(sc) if sc.use_flip_discard) {
            guard.dirty_rects.extend_from_slice(rects);
        }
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
        let (non_srgb, color_space) =
            validate_surface_format_and_color_space(config.format, config.color_space)?;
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

        // Declared before lock guards so replaced devices' `Arc<Dx12SyncState>` drop outside locks.
        let mut retired_sync: Option<Arc<Dx12SyncState>> = None;
        let mut drained_foreign: Option<Arc<Dx12SyncState>> = None;
        let mut drained_seq: Option<u64> = None;
        let (mut present_guard, mut guard) = loop {
            // Drain any in-flight `Present1` before waiting on GPU queues, then release
            // `present_sync` so foreign drain callbacks and idle waits never run under it.
            let seq = self.present_sync.snapshot_seq();
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let (foreign, unconfigured) = (foreign_of(&g), matches!(&g.state, SwapchainState::Unconfigured));
            drop(g);
            // Skip the GPU queue-idle wake on a fresh, never-submitted unconfigured surface.
            let skip_idle = foreign.is_none() && unconfigured && seq == 0 && device.sync.fence.last_submitted() == 0;
            if let Some(old_sync) = foreign
                && !drained_foreign.as_ref().is_some_and(|d| Arc::ptr_eq(d, &old_sync))
            {
                drain_foreign(&old_sync)?;
                drained_foreign = Some(old_sync);
            }
            if drained_seq != Some(seq) && !skip_idle {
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
                drained_seq = Some(seq);
            }
            let pg = self.present_sync.lock();
            if pg.completed_seq() != seq {
                drop(pg);
                drained_foreign = None;
                drained_seq = None;
                continue;
            }
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if foreign_of(&g).is_some_and(|old_sync| {
                !drained_foreign.as_ref().is_some_and(|d| Arc::ptr_eq(d, &old_sync))
            }) || (drained_seq != Some(seq) && !matches!(&g.state, SwapchainState::Unconfigured))
            {
                drop(g);
                drop(pg);
                continue;
            }
            break (pg, g);
        };
        let same_device = matches!(
            &guard.state,
            SwapchainState::Configured(sc) if Arc::ptr_eq(&sc.sync, &device.sync)
        );
        // Refuse resize/reconfigure if any externally acquired backbuffer texture is still held
        // (unless replacing a swapchain owned by a different, already-removed device).
        if let SwapchainState::Configured(ref sc) = guard.state {
            if (same_device || !sc.sync.removed.load(Ordering::Acquire))
                && sc.buffers.iter().enumerate().any(|(idx, buf)| match sc.default_views.get(idx) {
                    Some(view) => buf.has_external_ref_with_cached_view(view),
                    None => Arc::strong_count(&buf.inner) > 1,
                })
            {
                return Err(SurfaceError::Other(
                    "cannot configure swapchain while an acquired backbuffer texture is still held"
                        .into(),
                ));
            }
        }
        present_guard.clear_error();
        self.present_sync.clear_count_untracked();
        guard.dirty_rects.clear();
        let use_flip_discard = guard.prefer_flip_discard;
        let resize_key = SwapchainResizeKey {
            allow_tearing,
            is_composition,
            has_waitable,
            use_flip_discard,
        };
        // Detach DirectComposition when switching back to opaque HWND or switching devices.
        if (!is_composition || !same_device) && guard.dcomp.is_bound() {
            let _ = guard.dcomp.step(DCompEvent::Reset);
        }
        // Never `ResizeExisting` across different devices; drop the old swapchain before `CreateFresh`.
        let replace_existing = matches!(
            &guard.state,
            SwapchainState::Configured(sc) if !same_device || !sc.resize_key().can_resize_to(resize_key)
        );
        if replace_existing {
            if let SwapchainState::Configured(old) =
                std::mem::replace(&mut guard.state, SwapchainState::Unconfigured)
            {
                let ConfiguredSwapchain {
                    mut buffers, mut default_views, raw, waitable, sync, ..
                } = *old;
                default_views.clear();
                buffers.clear();
                drop((default_views, buffers, raw, waitable));
                retired_sync = Some(sync);
            }
        }

        let effect = guard.state.step_configure(resize_key);

        let (swapchain3, waitable, permit, waitable_gen) = match effect {
            SwapchainEffect::ResizeExisting => {
                let SwapchainState::Configured(mut existing) =
                    std::mem::replace(&mut guard.state, SwapchainState::Unconfigured)
                else {
                    unreachable!();
                };
                existing.default_views.clear();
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
                    let code = err.0 as u32;
                    if super::is_dxgi_device_lost_hresult(code) {
                        existing.sync.removed.store(true, Ordering::Release);
                        let _ = guard.state.step(SwapchainEvent::SurfaceLost);
                        drop(existing);
                        return Err(SurfaceError::Lost);
                    }
                    drop(existing);
                    return Err(SurfaceError::Other(format!("ResizeBuffers: {}", hr_message(err))));
                }
                if has_waitable && existing.max_latency != max_latency {
                    // SAFETY: `max_latency` is clamped to `1..=15` and `FRAME_LATENCY_WAITABLE_OBJECT` is set.
                    unsafe { existing.raw.SetMaximumFrameLatency(max_latency) }.ok();
                }
                // Preserve the waitable handle, its waitable generation, any in-flight wait, and
                // any cached permit across `ResizeBuffers` while clearing `acquired`.
                existing.permit.on_resize_existing();
                (existing.raw, existing.waitable, existing.permit, existing.waitable_gen)
            }
            SwapchainEffect::CreateFresh => {
                ensure_factory_has_adapter_luid(&self.factory, device.adapter_luid())?;
                let sc_desc = build_swapchain_desc1(
                    config,
                    non_srgb,
                    buffer_count,
                    is_composition,
                    flags,
                    select_swap_effect(use_flip_discard),
                );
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
                    (SurfaceTargetKind::Hwnd(_), true) | (SurfaceTargetKind::ExternalVisual(_), _) => {
                        // SAFETY: `factory` and `queue` are live; LUID & queue validated.
                        unsafe {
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
                        })?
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
                    WaitableHandle::from_raw(raw).map(Arc::new)
                } else {
                    None
                };
                guard.next_waitable_gen = guard.next_waitable_gen.wrapping_add(1);
                (sc3, waitable, FramePermitState::default(), guard.next_waitable_gen)
            }
            _ => return Err(SurfaceError::Lost),
        };

        // SAFETY: `swapchain3` is a live `IDXGISwapChain3` and `color_space` is validated.
        unsafe { swapchain3.SetColorSpace1(color_space) }
            .map_err(|e| SurfaceError::Other(format!("SetColorSpace1: {}", hr_message(e))))?;

        let mut buffers = Vec::with_capacity(buffer_count as usize);
        let mut default_views = Vec::with_capacity(buffer_count as usize);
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
            let mut tex = device.texture_from_raw(res, &tex_desc, D3D12_RESOURCE_STATE_PRESENT);
            let view = tex.init_default_view_cache().map_err(|e| {
                if e.is_device_lost() {
                    SurfaceError::Lost
                } else if matches!(e, Dx12Error::OutOfMemory(_)) {
                    SurfaceError::OutOfMemory
                } else {
                    SurfaceError::Other(format!("create backbuffer view({idx}): {e}"))
                }
            })?;
            buffers.push(tex);
            default_views.push(view);
        }
        if effect == SwapchainEffect::CreateFresh {
            match (&self.target, is_composition) {
                (SurfaceTargetKind::Hwnd(hwnd), true) => {
                    let bound = guard.dcomp.get_or_bind(*hwnd).map_err(SurfaceError::Other)?;
                    bound.bind_swapchain(&swapchain3).map_err(SurfaceError::Other)?;
                }
                (SurfaceTargetKind::ExternalVisual(visual), _) => {
                    // SAFETY: attaching swapchain to caller-provided `IDCompositionVisual`.
                    unsafe { visual.SetContent(&swapchain3) }
                        .map_err(|e| SurfaceError::Other(format!("SetContent: {}", hr_message(e))))?;
                }
                _ => {}
            }
        }

        guard.next_generation = guard.next_generation.wrapping_add(1);
        guard.state = SwapchainState::Configured(Box::new(ConfiguredSwapchain {
            raw: swapchain3,
            buffers,
            default_views,
            format: config.format,
            width: config.width,
            height: config.height,
            present_mode: config.present_mode,
            allow_tearing,
            is_composition,
            has_waitable,
            use_flip_discard,
            max_latency,
            waitable,
            permit,
            generation: guard.next_generation,
            waitable_gen,
            sync: Arc::clone(&device.sync),
        }));
        drop(guard);
        drop(present_guard);
        drop(retired_sync);
        Ok(())
    }

    /// Detaches any active swapchain, drains and reaps the owning queue (dispatching completed
    /// callbacks) outside the surface mutex, and releases backbuffers and `IDXGISwapChain3`.
    pub(crate) fn unconfigure(&self) {
        let taken = {
            let mut present_guard = self.present_sync.lock();
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            present_guard.clear_error();
            self.present_sync.clear_count_untracked();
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
                    old.default_views.clear();
                    old.buffers.clear();
                    drop(old);
                }
            }
        }
    }

    pub fn get_current_texture(&self) -> Result<Dx12SurfaceTexture, SurfaceError> {
        let mut present_guard = self.present_sync.lock();
        if let Some(err) = present_guard.take_error() {
            return Err(err);
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.state.step(SwapchainEvent::Acquire) {
            SwapchainEffect::AcquireFromConfigured => {}
            SwapchainEffect::RejectNotConfigured => return Err(SurfaceError::Outdated),
            _ => return Err(SurfaceError::Lost),
        }
        let (generation, waitable_gen, pending_wait) = {
            let SwapchainState::Configured(sc) = &mut guard.state else {
                return Err(SurfaceError::Lost);
            };
            let waitable = matches!(self.waitable_mode, types::Dx12UseFrameLatencyWaitableObject::Wait)
                .then(|| sc.waitable.clone())
                .flatten();
            let need_wait = sc.permit.begin_acquire(waitable.is_some())?;
            (sc.generation, sc.waitable_gen, need_wait.then_some(waitable).flatten())
        };
        if let Some(waitable) = pending_wait {
            drop(guard);
            drop(present_guard);
            let wait_res = wait_for_frame_latency(&self.waitable_mode, Some(waitable.raw()), 1_000);
            drop(waitable);
            present_guard = self.present_sync.lock();
            guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let SwapchainState::Configured(sc) = &mut guard.state else {
                return Err(if guard.state.is_lost() {
                    SurfaceError::Lost
                } else {
                    SurfaceError::Outdated
                });
            };
            if sc.waitable_gen != waitable_gen {
                return Err(SurfaceError::Outdated);
            }
            match wait_res {
                Ok(()) => sc.permit.on_wait_succeeded(sc.generation == generation)?,
                Err(err) => {
                    sc.permit.on_wait_failed();
                    return Err(err);
                }
            }
        }
        let SwapchainState::Configured(sc) = &mut guard.state else {
            return Err(SurfaceError::Lost);
        };
        // SAFETY: `sc.raw` is a live `IDXGISwapChain3`, serialized against `Present1` and
        // `ResizeBuffers` by `present_guard`.
        let idx = unsafe { sc.raw.GetCurrentBackBufferIndex() } as usize;
        let Some(texture) = sc.buffers.get(idx).cloned() else {
            sc.permit.on_drop_unpresented();
            return Err(SurfaceError::Outdated);
        };
        let generation = sc.generation;
        let sync = Arc::clone(&sc.sync);
        drop(guard);
        drop(present_guard);
        Ok(Dx12SurfaceTexture {
            texture,
            inner: Arc::clone(&self.inner),
            present_sync: Arc::clone(&self.present_sync),
            sync,
            generation,
            presented: false,
        })
    }

    pub fn is_dcomp_bound(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).dcomp.is_bound()
    }

    #[must_use]
    pub fn get_capabilities(&self, _adapter: &crate::dx12::device::Dx12Adapter) -> types::SurfaceCapabilities {
        build_surface_capabilities(
            self.supports_allow_tearing,
            matches!(self.target, SurfaceTargetKind::ExternalVisual(_)),
        )
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        adapter: &crate::dx12::device::Dx12Adapter,
        width: u32,
        height: u32,
    ) -> Option<types::SurfaceConfiguration> {
        build_default_config(self.get_capabilities(adapter), width, height)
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
            SwapchainState::Configured(sc) => sc.waitable.as_ref().map(|w| w.raw()),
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
    present_sync: Arc<PresentSync>,
    sync: Arc<Dx12SyncState>,
    generation: u64,
    presented: bool,
}

impl Drop for Dx12SurfaceTexture {
    fn drop(&mut self) {
        if self.presented {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let SwapchainState::Configured(sc) = &mut guard.state {
            if sc.generation == self.generation {
                sc.permit.on_drop_unpresented();
            }
        }
    }
}

/// Failure returned by [`Dx12SurfaceTexture::try_present_if_ready`].
pub(crate) enum TryPresentError {
    /// Device is flagged removed, staged `UploadRing` copies remain pending, or the backbuffer
    /// is not yet in `D3D12_RESOURCE_STATE_PRESENT`; the frame-latency permit and dirty rects
    /// remain untouched so the caller can submit the fallback transition and call `present`.
    NeedsTransition(Dx12SurfaceTexture),
    Surface(SurfaceError),
}

impl Dx12SurfaceTexture {
    /// Marks DXGI's `PresentCount` as untracked when a fallback transition aborts before `Present1`.
    #[inline]
    pub(crate) fn mark_present_count_untracked(&self) {
        self.present_sync.mark_count_untracked();
    }

    /// Presents this frame via `IDXGISwapChain1::Present1`, clamping staged dirty rects to the
    /// current swapchain extent and passing `DXGI_PRESENT_ALLOW_TEARING` when `Immediate` + tearing.
    pub fn present(self) -> Result<(), SurfaceError> {
        match self.present_inner(false) {
            Ok(()) => Ok(()),
            Err(TryPresentError::Surface(err)) => Err(err),
            Err(TryPresentError::NeedsTransition(_)) => {
                unreachable!("present_inner(false) never requests fallback")
            }
        }
    }

    /// Atomically verifies under `submit_lock` that the device is live, no staged uploads are
    /// pending, and the backbuffer is already in `D3D12_RESOURCE_STATE_PRESENT`, then calls
    /// `Present1` without a second queue submission.
    pub(crate) fn try_present_if_ready(self) -> Result<(), TryPresentError> {
        self.present_inner(true)
    }

    fn present_inner(mut self, allow_fallback: bool) -> Result<(), TryPresentError> {
        // Lock order: `present_sync` -> `submit_lock` -> `surface.inner` -> `subresource_states`.
        // Release `surface.inner` and `submit_lock` before `Present1` so presenting one swapchain
        // never blocks another window's queue submission, readback, or idle wait.
        let present_sync = Arc::clone(&self.present_sync);
        let mut present_guard = present_sync.lock();
        let (raw, sync_interval, flags, mut dirty) = {
            let submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            if allow_fallback
                && (self.sync.removed.load(Ordering::Acquire) || self.sync.upload_ring.has_staged())
            {
                drop(submit_guard);
                drop(present_guard);
                return Err(TryPresentError::NeedsTransition(self));
            }
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let inner = &mut *guard;
            let sc = match &mut inner.state {
                SwapchainState::Configured(sc) if sc.generation == self.generation => sc,
                SwapchainState::Configured(_) | SwapchainState::Unconfigured => {
                    present_sync.mark_count_untracked();
                    return Err(TryPresentError::Surface(SurfaceError::Outdated));
                }
                SwapchainState::Lost => {
                    present_sync.mark_count_untracked();
                    return Err(TryPresentError::Surface(SurfaceError::Lost));
                }
            };
            let state = self.texture.committed_subresource_state(0);
            if state != D3D12_RESOURCE_STATE_PRESENT {
                if allow_fallback {
                    drop(guard);
                    drop(submit_guard);
                    drop(present_guard);
                    return Err(TryPresentError::NeedsTransition(self));
                }
                present_sync.mark_count_untracked();
                return Err(TryPresentError::Surface(SurfaceError::Other(format!(
                    "cannot present DX12 backbuffer in state {state:?}; expected D3D12_RESOURCE_STATE_PRESENT"
                ))));
            }
            let dirty = effective_dirty_rects(
                &inner.dirty_rects,
                sc.width,
                sc.height,
                sc.use_flip_discard,
            );
            inner.dirty_rects.clear();
            let (sync_interval, flags) = present_sync_and_flags(sc.present_mode, sc.allow_tearing);
            let raw = sc.raw.clone();
            self.presented = true;
            sc.permit.on_present_called();
            (raw, sync_interval, flags, dirty)
        };
        let params = DXGI_PRESENT_PARAMETERS {
            DirtyRectsCount: dirty.len() as u32,
            pDirtyRects: if dirty.is_empty() { std::ptr::null_mut() } else { dirty.as_mut_ptr() },
            pScrollRect: std::ptr::null_mut(),
            pScrollOffset: std::ptr::null_mut(),
        };
        // SAFETY: `raw` is a live `IDXGISwapChain3` serialized against `ResizeBuffers`,
        // `GetCurrentBackBufferIndex`, and teardown by `present_guard`; `params` and `dirty`
        // outlive `Present1`. `ID3D12CommandQueue` is free-threaded, and `ExecuteCommandLists`
        // for this frame already returned before `present()`.
        let hr = unsafe { raw.Present1(sync_interval, flags, &params) };
        drop(raw);
        present_guard.record_completed();
        if !present_increments_count(hr) {
            present_sync.mark_count_untracked();
        }
        if let Some(err) = classify_present_error(hr) {
            if matches!(err, SurfaceError::Lost) {
                self.sync.removed.store(true, Ordering::Release);
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(&guard.state, SwapchainState::Configured(sc) if sc.generation == self.generation)
                {
                    let _ = guard.state.step(SwapchainEvent::SurfaceLost);
                }
            }
            present_guard.record_error(&err);
            drop(self);
            drop(present_guard);
            return Err(TryPresentError::Surface(err));
        }
        drop(self);
        drop(present_guard);
        Ok(())
    }
}