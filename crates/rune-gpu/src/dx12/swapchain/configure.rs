//! DX12 swapchain configuration, exact-unchanged short-circuit, queue-idle draining,
//! in-place `ResizeBuffers`, and fresh HWND / DirectComposition creation.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::dx12::Dx12Error;
use crate::dx12::dcomp::DCompEvent;
use crate::dx12::device::Dx12Device;
use crate::dx12::sync::{Dx12Queue, Dx12SyncState};
use crate::types;
use crate::win_com::dxgi::*;
use crate::win_com::{D3D12_RESOURCE_STATE_PRESENT, DxWrapper, ID3D12Resource, hr_message};

use super::policy::{
    ActiveSwapchainKey, FramePermitState, SwapchainResizeKey, WaitableHandle,
    build_swapchain_desc1, ensure_factory_has_adapter_luid, mode_uses_waitable, select_swap_effect,
    swapchain_flags_with_waitable, validate_surface_format_and_color_space,
};
use super::{
    ConfiguredSwapchain, Dx12Surface, SurfaceError, SurfaceInner, SurfaceTargetKind,
    SwapchainEffect, SwapchainEvent, SwapchainState,
};

impl Dx12Surface {
    fn try_skip_unchanged_configure(
        &self,
        device: &Dx12Device,
        device_key: types::DeviceKey,
        config: &types::SurfaceConfiguration,
        allow_tearing: bool,
        is_composition: bool,
        has_waitable: bool,
    ) -> bool {
        if device.error_hub.is_destroyed_or_lost() {
            return false;
        }
        let present_guard = self.present_sync.lock();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let resize_key = SwapchainResizeKey {
            allow_tearing,
            is_composition,
            has_waitable,
            use_flip_discard: guard.prefer_flip_discard,
        };
        let dcomp_ready = !is_composition
            || matches!(self.target, SurfaceTargetKind::ExternalVisual(_))
            || guard.dcomp.is_bound();
        let unchanged = dcomp_ready
            && !present_guard.needs_reconfigure()
            && !device.error_hub.is_destroyed_or_lost()
            && matches!(
                &guard.state,
                SwapchainState::Configured(sc)
                    if Arc::ptr_eq(&sc.sync, &device.sync)
                        && !sc.sync.removed.load(Ordering::Acquire)
                        && !sc.permit.is_acquired()
                        && sc.config_key.matches(device_key, config, resize_key)
            );
        if unchanged {
            guard.dirty_rects.clear();
        }
        unchanged
    }

    pub(super) fn configure_inner(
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
        let device_key = device.key();
        if self.try_skip_unchanged_configure(
            device,
            device_key,
            config,
            allow_tearing,
            is_composition,
            has_waitable,
        ) {
            return Ok(());
        }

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
        let force_recreate = present_guard.force_recreate();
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
        // Never `ResizeExisting` across different devices or after a waitable-handle failure;
        // drop the old swapchain before `CreateFresh`.
        let replace_existing = matches!(
            &guard.state,
            SwapchainState::Configured(sc)
                if force_recreate || !same_device || !sc.resize_key().can_resize_to(resize_key)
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
                    if crate::dx12::is_dxgi_device_lost_hresult(code) {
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
            config_key: ActiveSwapchainKey::new(device_key, config, resize_key),
            sync: Arc::clone(&device.sync),
        }));
        drop(guard);
        drop(present_guard);
        drop(retired_sync);
        Ok(())
    }
}
