//! The window's surface and GPU: replacing the surface, rebinding its alpha, and giving it up.

use super::*;
#[cfg(target_os = "windows")]
use super::recovery::{
    ReattachTargetInput, ReattachTargetPlan, plan_reattach_target,
    should_fallback_reattach_to_warp_hwnd,
};

impl Host {
    /// Releases this window's live swap-chain surface, `Renderer`, and `Gpu` while keeping the
    /// native window, node tree, focus, scroll state, and timers intact.
    ///
    /// Detaches `LossLatch` cleanly before dropping the device so intentional releases (such as
    /// `release_gpu_when_minimized`) are never counted as device losses or software-fallback
    /// strikes, evicts `gpu_pool` when unshared or lost, invalidates text and image GPU residency
    /// for lazy re-upload on restore, and triggers `maybe_trim_heap()`.
    #[doc(hidden)] pub fn release_live_gpu(&mut self) {
        self.revoke_stall_present();
        self.assert_no_live_frame_texture();
        self.reset_hidden_surface();
        if let Some(w) = self.win.as_mut() {
            w.stop_pacing();
            // The old surface goes before the device that made it and before any replacement: a
            // DX12 surface takes the window's one DirectComposition target
            // (`Dx12SwapchainKind::DxgiFromVisual`), so a replacement can only configure once the
            // old swapchain has let go of it.
            w.reset_wayland_hdr10(self.app.rt_mut());
            w.alpha = None;
            w.corners = None;
            w.presented = None;
            w.damage.reset();
            w.surface_ok = false;
            #[cfg(target_os = "windows")]
            {
                #[cfg(feature = "windows-system-material")]
                {
                    let native = &mut w.native;
                    native.materials.on_device_loss(native.mode.handover_mut());
                }
                {
                    let native = &mut w.native;
                    native.native_views.clear_under_visuals(native.mode.handover());
                    native.under_alpha.reset();
                }
                #[cfg(feature = "media")]
                {
                    let native = &mut w.native;
                    native.video_layers.release(native.mode.handover());
                }
                w.native.slot.reset();
            }
        }
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::DeviceLost);
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);
        if let Some(w) = self.win.as_mut() {
            #[cfg(target_os = "windows")]
            {
                w.wait_present_worker();
                w.native.dxgi_present.reset();
            }
            #[cfg(target_os = "macos")]
            { w.native.slot_wake.detach_surface(w.surface.as_ref()); w.native.present = None; }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if let Some(wp) = w.native.wayland_present.as_mut() {
                wp.reset();
            }
            drop(w.surface.take());
        }
        self.frame_presented.reset();
        let mut discarded_after_presented = Vec::new();
        self.after_presented.on_surface_replaced(&mut discarded_after_presented);
        #[cfg(target_os = "macos")]
        if let Some(log) = self.win.as_ref().and_then(|w| w.native.present_log.as_ref()) {
            log.clear_callbacks();
        }
        if !discarded_after_presented.is_empty() {
            self.deliver_window_after_presented(discarded_after_presented);
        }
        if let Some(t) = self.gpu_telemetry.as_deref_mut() { t.invalidate_gpu_meta(); }
        self.recover_wake.disconnect();
        // Release compositor and staging holds before inspecting `Arc::strong_count(&gpu)`.
        self.app.release_compositor_gpu();
        let capture_reason = if self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost()) {
            "GPU device lost"
        } else {
            "GPU device released"
        };
        crate::render::runtime_hooks::fail_gpu_subtree_captures(
            self.app.rt_mut(),
            &mut self.subtree_readbacks,
            capture_reason,
        );
        self.initial_gpu = None;
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            self.parked_gpu = None;
            self.parked_gpu_policy_epoch = 0;
        }
        let mut lost_epoch = None;
        let old_gpu = self.gpu.take().map(|(gpu, renderer)| {
            if gpu.is_lost() {
                lost_epoch = Some(renderer.device_key().as_u64());
            }
            drop(renderer);
            gpu
        });
        self.terminal_loss.prepare_clean_gpu_drop(old_gpu.as_ref());
        super::super::gpu_loss::clear_gpu_residency_fields(self.app.rt(), &self.native_handle, lost_epoch);
        if let Some(gpu) = old_gpu {
            let unshared = Arc::strong_count(&gpu) == 1;
            if super::super::minimized_gpu::should_evict_gpu_pool(Arc::strong_count(&gpu), gpu.is_lost()) {
                evict_stale_gpu_pool(&self.gpu_pool, Some(&gpu));
            }
            if unshared {
                self.retire.clear();
            } else {
                self.retire.retire_now(&gpu, crate::time::now());
            }
            drop(gpu);
        } else {
            evict_stale_gpu_pool(&self.gpu_pool, None);
            self.retire.clear();
        }
        {
            let rt = self.app.rt_mut();
            rt.set_render_tier(None);
            rt.invalidate_text_atlas();
            rt.images.set_gpu_device_key(None);
            rt.images.invalidate();
        }
        self.sync_gpu_adapter_info(None);
        crate::window::rest::maybe_trim_heap();
    }

    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn reattach(&mut self, mode: crate::gpu::fallback::GpuMode) -> Result<(), ReattachError> {
        self.revoke_stall_present();
        self.assert_no_live_frame_texture();
        #[cfg(target_os = "windows")]
        if let Some(err) = crate::render::surface_setup::windows_unavailable_backend_error() {
            return Err(ReattachError::other(err.message));
        }
        if self.is_terminal_gpu_policy() {
            return Err(ReattachError::other("terminal GPU loss policy refuses device replacement"));
        }
        let (minimized, raw_size) = match self.win.as_ref() {
            Some(w) => {
                let s = w.window.inner_size();
                (w.minimized(), (s.width, s.height))
            }
            None => (false, (0, 0)),
        };
        match recovery_gate(self.life.finished(), self.win.is_some(), minimized, raw_size) {
            RecoveryGate::Cancelled => return Err(ReattachError::cancelled()),
            RecoveryGate::Suspended => {
                if let Some(w) = self.win.as_mut() {
                    w.surface_ok = false;
                }
                return Err(ReattachError::suspended());
            }
            RecoveryGate::Proceed => {}
        }
        let Some(w) = self.win.as_ref() else { return Err(ReattachError::cancelled()) };
        let window = w.window.clone();
        let prev = Some((w.config.width, w.config.height));
        let has_live_gpu = self.gpu.is_some() || w.surface.is_some();
        if has_live_gpu {
            self.release_live_gpu();
        } else if !self.minimized_gpu.is_released() {
            if let Some(w) = self.win.as_mut() {
                w.presented = None;
                w.damage.reset();
            }
            let rt = self.app.rt_mut();
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }
        if self.win.is_none() {
            return Err(ReattachError::cancelled());
        }
        let features = self.app.compositor_features();
        let transparent = self.options.transparent;
        // Decide whether to reuse a still-valid DirectComposition visual, drop an old-generation
        // device/target and construct a fresh one, or fall back to a plain HWND swap chain for
        // opaque automatic WARP (always releasing the old target first so an HWND never has two).
        #[cfg(target_os = "windows")]
        let (target_plan, mut fresh_handover, visual) = {
            let policy = Gpu::env_fallback_policy();
            let env_swapchain = rune_gpu::Dx12SwapchainKind::from_env();
            let swapchain_kind = Gpu::dx12_swapchain_kind();
            let desired_handover = super::gpu::dcomp_handover_plan(
                transparent,
                self.launcher(),
                self.resize_sync_enabled(),
                self.windows_window.composition_topmost,
                cfg!(feature = "windows-system-material"),
                swapchain_kind,
            );
            let Some(w) = self.win.as_mut() else {
                apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                return Err(ReattachError::cancelled());
            };
            let existing_handover = w.native.mode.handover_status();
            let plan = plan_reattach_target(ReattachTargetInput {
                mode,
                transparent,
                policy,
                env_swapchain,
                swapchain_kind,
                existing_handover,
                lost_handover_topmost: w.native.lost_handover_topmost,
                desired_handover,
            });
            match plan {
                ReattachTargetPlan::ReuseHandover => {
                    let visual = w.native.mode.visual();
                    (plan, None, visual)
                }
                ReattachTargetPlan::ReconstructHandover { drop_existing, topmost } => {
                    if drop_existing {
                        drop(w.native.mode.take_handover());
                    }
                    w.native.lost_handover_topmost = Some(topmost);
                    let Some(hwnd) = crate::platform::win32::hwnd(&window) else {
                        apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                        return Err(ReattachError::other("window has no Win32 HWND for DirectComposition recovery"));
                    };
                    let handover = match crate::platform::win32::dcomp_handover::Handover::new_with_topmost(
                        hwnd as isize,
                        topmost,
                    ) {
                        Ok(handover) => handover,
                        Err(err) => {
                            apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                            return Err(ReattachError::other(err));
                        }
                    };
                    let visual = Some(handover.visual());
                    (plan, Some(handover), visual)
                }
                ReattachTargetPlan::WarpHwndFallback { drop_existing }
                | ReattachTargetPlan::PlainHwnd { drop_existing } => {
                    if drop_existing {
                        drop(w.native.mode.take_handover());
                    }
                    w.native.lost_handover_topmost = None;
                    (plan, None, None)
                }
            }
        };
        let srgb_blend = self.app.rt().srgb_blend();
        let wide_color = self.wide_color;
        let wide_color_blend = self.wide_color_blend;
        let wide_color_depth = self.wide_color_depth;
        let vsync = self.vsync;
        let present_mode = self.present_mode;
        let (retain_large_damage, layer_cache_budget) = (self.retain_large_damage, self.layer_cache_budget);
        let prewarm_effects = self.prewarm_effects;
        let prewarm_shaders = self.prewarm_shaders.clone();
        let frame_latency = crate::window::window_frame_latency(self.frame_latency, &window);
        let frame_callback_paced = self.wayland;
        let client_frame = self.client_frame(&window);
        let make_surface = |instance: &rune_gpu::Instance| {
            #[cfg(target_os = "windows")]
            if let Some(visual) = visual {
                // SAFETY: the window or `fresh_handover` keeps the visual's `Handover` alive as
                // long as this surface.
                return unsafe { instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(visual)) }.map_err(|e| e.to_string());
            }
            instance.create_surface(window.clone()).map_err(|e| e.to_string())
        };
        let params = SurfaceParams { srgb_blend, frame_callback_paced, wide_color, wide_color_blend, wide_color_depth, vsync, present_mode, retain_large_damage, layer_cache_budget, frame_latency, prewarm_effects, prewarm_shaders: &prewarm_shaders };
        let setup_surface = |gpu: &Gpu, surface: &rune_gpu::Surface<'_>, prewarmed: Option<Renderer>| -> Result<_, SurfaceSetupError> {
            let size = drawable_size(prev, raw_size, max_surface_dim(Some(gpu)));
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            let mut wl_color = None;
            let (config, launch_drawables) = configure_surface(
                gpu, surface, size, &params, "the GPU adapter can't present to this window",
                |config, translucent| {
                    #[cfg(target_os = "macos")]
                    let launch_drawables = LaunchDrawables::cap(config);
                    set_window_alpha(config, gpu, transparent, client_frame, translucent);
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
                    { wl_color = crate::window::surface::wayland_color::prepare_surface_color(&window, surface, &gpu.adapter, config); }
                    #[cfg(target_os = "macos")]
                    return Ok(launch_drawables);
                    #[cfg(not(target_os = "macos"))]
                    Ok(())
                },
                || "the new GPU surface refused its configuration".to_owned(),
            )?;
            let renderer = build_renderer(gpu, &config, prewarmed, &params, false)?;
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            crate::window::surface::wayland_color::finish_surface_color(&window, wl_color);
            Ok((config, launch_drawables, renderer))
        };
        #[cfg(target_os = "macos")]
        let cpu_first = self.effective_cpu_first();
        let replaced: Result<_, ReattachError> = match mode {
            crate::gpu::fallback::GpuMode::Hardware => match {
                #[cfg(target_os = "macos")]
                {
                    crate::window::macos::with_intel_deferral(cpu_first, || {
                        Gpu::for_surface_setup(features, transparent, make_surface, &setup_surface)
                    })
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Gpu::for_surface_setup(features, transparent, make_surface, &setup_surface)
                }
            } {
                Ok((gpu, surface, (config, launch_drawables, renderer))) => {
                    #[cfg(target_os = "windows")]
                    if should_fallback_reattach_to_warp_hwnd(
                        transparent,
                        Gpu::env_fallback_policy(),
                        rune_gpu::Dx12SwapchainKind::from_env(),
                        visual.is_some(),
                        &gpu.adapter.get_info(),
                    ) {
                        drop((renderer, surface, gpu));
                        drop(fresh_handover.take());
                        if let Some(w) = self.win.as_mut() {
                            drop(w.native.mode.take_handover());
                            w.native.lost_handover_topmost = None;
                        }
                        Gpu::for_surface_setup_software_on(
                            Gpu::wgpu_dx12_hwnd_instance(),
                            features,
                            |instance| instance.create_surface(window.clone()).map_err(|e| e.to_string()),
                            &setup_surface,
                        )
                        .map_err(ReattachError::software_failure)
                    } else {
                        Ok((gpu, surface, (config, launch_drawables, renderer)))
                    }
                    #[cfg(not(target_os = "windows"))]
                    Ok((gpu, surface, (config, launch_drawables, renderer)))
                }
                Err(err) => {
                    #[cfg(target_os = "windows")]
                    if matches!(target_plan, ReattachTargetPlan::ReuseHandover)
                        && let Some(w) = self.win.as_ref()
                    {
                        w.native.mode.invalidate_handover();
                    }
                    Err(ReattachError::other(format_window_setup_error(err)))
                }
            },
            crate::gpu::fallback::GpuMode::Software => {
                #[cfg(target_os = "windows")]
                let software = if matches!(target_plan, ReattachTargetPlan::WarpHwndFallback { .. }) {
                    Gpu::for_surface_setup_software_on(
                        Gpu::wgpu_dx12_hwnd_instance(),
                        features,
                        |instance| instance.create_surface(window.clone()).map_err(|e| e.to_string()),
                        &setup_surface,
                    )
                } else {
                    Gpu::for_surface_setup_software(features, make_surface, &setup_surface)
                };
                #[cfg(not(target_os = "windows"))]
                let software = Gpu::for_surface_setup_software(features, make_surface, &setup_surface);
                match software {
                    Ok(ok) => Ok(ok),
                    Err(err) => {
                        #[cfg(target_os = "windows")]
                        if matches!(target_plan, ReattachTargetPlan::ReuseHandover)
                            && let Some(w) = self.win.as_ref()
                        {
                            w.native.mode.invalidate_handover();
                        }
                        Err(ReattachError::software_failure(err))
                    }
                }
            }
        };
        let (gpu, surface, configured) = match replaced {
            Ok(parts) => parts,
            Err(err) => {
                apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                return Err(err);
            }
        };
        #[cfg(target_os = "macos")]
        let (config, launch_drawables, mut renderer) = configured;
        #[cfg(not(target_os = "macos"))]
        let (config, (), mut renderer) = configured;
        if self.life.finished() || self.win.is_none() {
            drop((renderer, surface, gpu));
            #[cfg(target_os = "windows")]
            drop(fresh_handover);
            apply_reattach_failure_render_tier(self.app.rt_mut(), false);
            return Err(ReattachError::cancelled());
        }
        self.meter.configured();
        let gpu = Arc::new(gpu);
        // A surface that fell back to opaque draws an opaque window, as the first one did.
        self.app.rt_mut().transparent = transparent && config.alpha_mode != rune_gpu::CompositeAlphaMode::Opaque;
        let effective_srgb_blend = effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb_blend != srgb_blend {
            self.app.rt_mut().set_srgb_blend(effective_srgb_blend);
        }
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        rebuild_renderer_core(&gpu.device, &mut renderer, target_format, self.app.rt_mut());
        let alpha = alpha_pass(&gpu, transparent, &config, target_format);
        #[cfg(target_os = "macos")]
        crate::platform::macos::pin_contents(&surface, self.macos_window.color_space, crate::window::wide_color_space_of(&config), self.resize_anchor);
        // The new surface reports presents where the old one did, to the log the window kept
        // (`try_create`): the shadow built on that log keeps re-sampling.
        #[cfg(target_os = "macos")]
        let present = self.win.as_ref()
            .and_then(|w| w.native.present_log.clone())
            .and_then(|log| crate::frame::present_time::metal::LayerHook::attach(&surface, log));
        let Some(w) = self.win.as_mut() else {
            drop((alpha, surface, renderer, gpu));
            #[cfg(target_os = "windows")]
            drop(fresh_handover);
            apply_reattach_failure_render_tier(self.app.rt_mut(), false);
            return Err(ReattachError::cancelled());
        };
        w.surface = Some(surface);
        w.config = config;
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        w.clear_pending_surface_resize();
        w.surface_ok = true;
        w.bump_swap_generation();
        w.alpha = alpha;
        w.damage.reset();
        #[cfg(target_os = "windows")]
        {
            #[cfg(feature = "media")]
            w.native.video_layers.hold_premultiplied(handover::hold_premultiplied(
                transparent,
                gpu.adapter.get_info().vendor,
                w.config.alpha_mode,
            ));
            w.native.under_alpha.reset();
            w.native.slot.reset();
            w.native.dxgi_present.reset();
            w.configure_compositor_pace(gpu.backend());
            w.native.lost_handover_topmost = None;
            if let Some(handover) = fresh_handover {
                w.native.mode.install_rebinding(handover);
            } else {
                w.native.mode.rebind();
            }
        }
        #[cfg(target_os = "macos")]
        {
            w.native.present = present;
            w.native.prime.stop();
            w.native.launch_drawables = launch_drawables;
            w.native.demote_expose.clear();
            w.reset_launch_display();
            w.reset_present_drain();
            w.native.copy_src.reset();
            w.native.metal_alpha.reset();
            w.note_surface_configured();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        Self::reset_wayland_under_alpha_on(w, transparent);
        *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
        crate::render::surface_gpu(&gpu);
        let device_key = gpu.device_key().as_u64();
        // A Terminal window watches the new device as it did the old one (the CPU-first handover
        // switches a window to the GPU through here too).
        install_gpu(&mut self.gpu, &self.terminal_loss, &mut self.recover_wake, self.life.shown(), gpu, renderer);
        self.app.rt_mut().images.set_gpu_device_key(Some(device_key));
        self.sync_window_backdrop(true);
        #[cfg(target_os = "macos")]
        self.sync_macos_window_background();
        Ok(())
    }

    /// Makes a handed-over window's swap chain again with premultiplied alpha (a playing clip's
    /// own layer shows under the UI, `video_layer`) or opaque (none does): a new surface on the
    /// same visual, committed once its first frame has presented (`SurfaceMode::rebind`), as for
    /// a lost device. Premultiplied costs DWM a blend of every region the UI presents, so it lasts
    /// only while a layer shows. Ok(false) when there's nothing to do.
    #[cfg(target_os = "windows")]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn rebind_alpha(&mut self, premultiplied: bool) -> Result<bool, String> {
        let Some((gpu, _)) = self.gpu.as_ref() else { return Ok(false) };
        let Some(w) = self.win.as_mut() else { return Ok(false) };
        let Some(visual) = w.native.mode.visual() else { return Ok(false) };
        if self.options.transparent || matches!(w.native.mode, handover::SurfaceMode::Rebinding { .. }) {
            return Ok(false);
        }
        if !w.native.mode.is_handover_valid() {
            w.surface_ok = false;
            return Err("the window's DirectComposition device was lost".into());
        }
        let alpha = if premultiplied { rune_gpu::CompositeAlphaMode::PreMultiplied } else { rune_gpu::CompositeAlphaMode::Opaque };
        if w.config.alpha_mode == alpha {
            return Ok(false);
        }
        if premultiplied && w.surface.as_ref().is_none_or(|s| crate::render::translucency::mode(s, &gpu.adapter) != Some(alpha)) {
            return Err("this adapter can't composite a premultiplied swap chain".into());
        }
        // The old surface goes first: a DX12 surface takes the visual's content, and the
        // committed tree keeps showing its last frame until the new one commits.
        w.wait_present_worker();
        w.native.slot.reset();
        w.native.dxgi_present.reset();
        w.damage.reset();
        drop(w.surface.take());
        self.frame_presented.reset();
        let mut discarded_after_presented = Vec::new();
        self.after_presented.on_surface_replaced(&mut discarded_after_presented);
        let meter = &mut self.meter;
        let res = (|| -> Result<bool, String> {
            // SAFETY: the window keeps the visual's `Handover` as long as it keeps this surface.
            let surface = unsafe { gpu.instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(visual)) }.map_err(|e| e.to_string())?;
            let mut config = w.config.clone();
            config.alpha_mode = alpha;
            configure(&surface, gpu, &config)?;
            meter.configured();
            w.surface = Some(surface);
            w.config = config;
            w.surface_ok = true;
            w.bump_swap_generation();
            w.presented = None;
            w.damage.reset();
            w.native.slot.reset();
            let hz = w.cached_display_hz();
            let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(&w.window);
            w.native.compositor_pace.on_surface_reconfigured(hz, monitor);
            w.native.mode.rebind();
            Ok(true)
        })();
        if !discarded_after_presented.is_empty() {
            self.deliver_window_after_presented(discarded_after_presented);
        }
        res
    }

    /// Replaces the window's surface and device when either can't draw a frame: a device that is
    /// gone, or a surface whose last configuration failed (`Win::surface_ok`). Follows Chromium's
    /// repeated-loss policy via `SurfaceRetries` (`rune_gpu::fallback::LossState`): up to
    /// `SURFACE_TRIES` (3) losses per mode with one forgiven per 5 minutes (a single healthy frame
    /// does not reset the count), switching an automatic pick from hardware to software (WARP /
    /// `DeviceType::Cpu`) before giving up after 3 software losses. A pinned adapter
    /// (`WGPU_ADAPTER_NAME`) or a platform without a software adapter gives up immediately.
    ///
    /// Giving the window up leaves it hidden (`Life::Hidden`, as `hide` does), gives back its
    /// device and surface, and records why (`AppHandle::window_error`); opening it again makes a
    /// window, a device and a surface. False when there is nothing to draw with this frame.
    #[doc(hidden)] pub fn replace_lost_surface(&mut self) -> bool {
        if let Some(mode) = self.minimized_gpu.released_mode() {
            self.revoke_stall_present(); return self.restore_minimized_gpu(mode);
        }
        #[cfg(target_os = "macos")]
        if self.hidden_surface.is_detached() {
            self.revoke_stall_present(); match self.restore_hidden_surface_for_frame() {
                super::super::hidden_surface::RestoreOutcome::Restored => return true,
                super::super::hidden_surface::RestoreOutcome::Deferred => return false,
                super::super::hidden_surface::RestoreOutcome::FallbackToRecovery => {}
            }
        }
        let lost = self.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost());
        #[cfg(target_os = "windows")]
        let dcomp_invalidated = self.win.as_ref().is_some_and(|w| w.native.mode.handover_invalidated());
        #[cfg(not(target_os = "windows"))]
        let dcomp_invalidated = false;
        let surface_missing = self.win.as_ref().is_some_and(|w| !w.surface_ok || w.surface.is_none()) || dcomp_invalidated;
        let action = crate::window::host::gpu_loss::decide_lost_surface(
            if self.is_terminal_gpu_policy() { crate::GpuLossPolicy::Terminal } else { crate::GpuLossPolicy::Recover },
            self.gpu_loss_failed(),
            lost,
            surface_missing,
        );
        match action {
            crate::window::host::gpu_loss::LostSurfaceAction::Healthy => return true,
            crate::window::host::gpu_loss::LostSurfaceAction::LatchTerminal => {
                if !self.poll_gpu_loss() {
                    self.latch_loss_latch(crate::render::loss_latch::GpuFailureKind::DeviceLost, "the GPU device was lost");
                }
                return false;
            }
            crate::window::host::gpu_loss::LostSurfaceAction::RecreateSurfaceSameDevice
            | crate::window::host::gpu_loss::LostSurfaceAction::Recover => self.revoke_stall_present(),
        }
        let (minimized, inner_size) = match self.win.as_ref() {
            Some(w) => {
                let s = w.window.inner_size();
                (w.minimized(), (s.width, s.height))
            }
            None => (false, (0, 0)),
        };
        match recovery_gate(self.life.finished(), self.win.is_some(), minimized, inner_size) {
            RecoveryGate::Cancelled => return false,
            RecoveryGate::Suspended => {
                if let Some(w) = self.win.as_mut() {
                    w.surface_ok = false;
                    w.backoff_step(BackoffEvent::Lapsed);
                }
                return false;
            }
            RecoveryGate::Proceed => {}
        }
        let now = crate::time::now();
        if action == crate::window::host::gpu_loss::LostSurfaceAction::RecreateSurfaceSameDevice {
            let Some(retry) = self.win.as_mut().map(|w| charge_terminal_surface_retry(&mut w.surface_retries, now)) else {
                return false;
            };
            if retry == TerminalSurfaceRetry::Exhausted {
                self.latch_loss_latch(
                    crate::render::loss_latch::GpuFailureKind::SurfaceFailed,
                    format!("the window's GPU surface failed {SURFACE_TRIES} times"),
                );
                return false;
            }
            return self.recreate_surface_same_device();
        }
        let policy = Gpu::env_fallback_policy();
        let software_available = crate::gpu::fallback::software_fallback_available();
        let Some(step) = self.win.as_mut().map(|w| w.surface_retries.attempt(now, policy, software_available)) else { return false };
        let mode = match step {
            SurfaceStep::Replace { mode, switched_to_software } => {
                if switched_to_software {
                    report_software_fallback(self.app.rt().window_key());
                }
                mode
            }
            SurfaceStep::GiveUp => {
                return self.give_up_surface(format!("the window's GPU surface was lost {SURFACE_TRIES} times; giving up"));
            }
        };
        let result = self.reattach(mode);
        self.finish_reattach(result, now, policy, software_available)
    }

    #[doc(hidden)] pub fn finish_reattach(
        &mut self,
        result: Result<(), ReattachError>,
        now: crate::time::Instant,
        policy: crate::gpu::fallback::Policy,
        software_available: bool,
    ) -> bool {
        match result {
            Ok(()) => {
                let gpu_info = self.gpu.as_ref().map(|(gpu, _)| Arc::new(gpu.adapter.get_info()));
                let gpu_tier = gpu_info.as_deref().map(crate::render::render_tier_for_adapter);
                let on_software = gpu_info.as_deref().is_some_and(|info| info.device_type == rune_gpu::DeviceType::Cpu);
                if let Some(w) = self.win.as_mut() {
                    w.backoff_step(BackoffEvent::Lapsed);
                    if on_software { w.surface_retries.note_software(); }
                }
                self.app.rt_mut().set_render_tier(gpu_tier);
                self.sync_gpu_adapter_info(gpu_info);
                true
            }
            Err(err) => match err.kind {
                ReattachErrorKind::Cancelled => {
                    apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                    self.sync_gpu_adapter_info(None);
                    false
                }
                ReattachErrorKind::Suspended => {
                    if let Some(w) = self.win.as_mut() {
                        w.surface_ok = false;
                        w.backoff_step(BackoffEvent::Lapsed);
                    }
                    false
                }
                ReattachErrorKind::NoSoftware => {
                    apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                    self.sync_gpu_adapter_info(None);
                    if let Some(w) = self.win.as_mut() { w.surface_retries.note_no_software(); }
                    self.give_up_surface(format!(
                        "the window's GPU surface was lost {SURFACE_TRIES} times and no software adapter is available: {}",
                        err.message
                    ))
                }
                ReattachErrorKind::Failed => {
                    apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                    self.sync_gpu_adapter_info(None);
                    if let Some(w) = self.win.as_mut() { w.surface_retries.note_replace_failed(now); }
                    match self.win.as_ref().and_then(|w| w.surface_retries.retry(now, policy, software_available)) {
                        Some(at) => {
                            report_surface_replace_retry(self.app.rt().window_key(), &err.message);
                            if let Some(w) = self.win.as_mut() {
                                w.surface_ok = false;
                                w.backoff_step(BackoffEvent::At(at));
                            }
                            false
                        }
                        None => self.give_up_surface(format!("the window's GPU surface could not be replaced: {}", err.message)),
                    }
                }
            },
        }
    }

    /// Gives up a GPU surface that could not be recovered: on Windows, demotes eligible opaque
    /// windows in place to `CpuPainter` (`GpuJob::Failed`) and schedules a redraw; otherwise
    /// tears down the window, device, and surface, records `window_error`, and finishes
    /// non-`keep_running` (and dynamic) hosts so they exit cleanly instead of lingering headless.
    #[doc(hidden)] pub fn give_up_surface(&mut self, reason: String) -> bool {
        self.give_up_surface_impl(reason)
    }
}

/// The surface alpha mode for a window that asked for `transparent`, and/or has a client-side frame
/// whose corner arcs the content fades out of, given the modes the surface `supports` (the first
/// that composites translucent pixels, or none).
///
/// An app that asked for a translucent window takes whatever the surface offers, straight alpha
/// included: that is the mode it had before the frame existed, and Metal offers only
/// `PostMultiplied`, which `alpha_pass` converts. A window that only needs its corner pixels
/// transparent takes `PreMultiplied` alone, the one mode the in-place fade can scale, and is
/// `Opaque` — square corners — when the surface has nothing else.
#[doc(hidden)] pub fn alpha_mode(
    transparent: bool,
    client_frame: bool,
    supports: Option<rune_gpu::CompositeAlphaMode>,
) -> rune_gpu::CompositeAlphaMode {
    if transparent {
        return supports.unwrap_or(rune_gpu::CompositeAlphaMode::Opaque);
    }
    if !client_frame {
        return rune_gpu::CompositeAlphaMode::Opaque;
    }
    match supports {
        Some(rune_gpu::CompositeAlphaMode::PreMultiplied) => rune_gpu::CompositeAlphaMode::PreMultiplied,
        _ => rune_gpu::CompositeAlphaMode::Opaque,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ReattachErrorKind {
    Failed,
    NoSoftware,
    Suspended,
    Cancelled,
}

#[doc(hidden)] pub struct ReattachError {
    #[doc(hidden)] pub message: String,
    kind: ReattachErrorKind,
}

impl ReattachError {
    fn other(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: ReattachErrorKind::Failed }
    }

    fn software_failure(err: SurfaceSetupError) -> Self {
        let kind = if err.kind == crate::gpu::fallback::Failure::SurfaceUnsupported {
            ReattachErrorKind::NoSoftware
        } else {
            ReattachErrorKind::Failed
        };
        Self { message: format_window_setup_error(err), kind }
    }

    fn suspended() -> Self {
        Self { message: "the window is suspended at 0x0".into(), kind: ReattachErrorKind::Suspended }
    }

    fn cancelled() -> Self {
        Self { message: "the window closed during surface recovery".into(), kind: ReattachErrorKind::Cancelled }
    }

    #[doc(hidden)] pub fn is_suspended(&self) -> bool { self.kind == ReattachErrorKind::Suspended }
}

#[doc(hidden)] pub use super::recovery::{
    apply_reattach_failure_render_tier, evict_stale_gpu_pool, install_gpu,
};
use super::recovery::{report_software_fallback, report_surface_replace_retry};

/// Sets the alpha mode a window's surface takes, given the translucent mode the surface offers:
/// `alpha_mode` for a transparent window or one with a client-side frame; on Windows, an opaque
/// window's mode is the VRR guard's (`handover::vrr_alpha_mode`).
#[doc(hidden)] pub fn set_window_alpha(
    config: &mut rune_gpu::SurfaceConfiguration,
    gpu: &Gpu,
    transparent: bool,
    client_frame: bool,
    translucent: Option<rune_gpu::CompositeAlphaMode>,
) {
    if transparent || client_frame {
        config.alpha_mode = alpha_mode(transparent, client_frame, translucent);
    }
    #[cfg(target_os = "windows")]
    if !transparent && !client_frame
        && let Some(mode) = handover::vrr_alpha_mode(gpu.adapter.get_info().vendor, translucent)
    {
        config.alpha_mode = mode;
    }
    #[cfg(not(target_os = "windows"))]
    let _ = gpu;
}
