//! The window's surface and GPU: replacing the surface, rebinding its alpha, and giving it up.

use super::*;
#[cfg(target_os = "windows")]
use super::recovery::{
    ReattachTargetInput, ReattachTargetPlan, plan_reattach_target,
    should_fallback_reattach_to_warp_hwnd,
};

impl Host {
    #[allow(unsafe_code)]
    pub(in crate::window) fn reattach(&mut self, mode: crate::gpu::fallback::GpuMode) -> Result<(), ReattachError> {
        self.assert_no_live_frame_texture();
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
        let Some(w) = self.win.as_mut() else { return Err(ReattachError::cancelled()) };
        let window = w.window.clone();
        let prev = Some((w.config.width, w.config.height));
        // The old surface goes before the device that made it and before the new surface is
        // made: a DX12 surface takes the window's one DirectComposition target
        // (`Dx12SwapchainKind::DxgiFromVisual`), so the replacement can only be configured once
        // the old swapchain has let go of it.
        w.alpha = None;
        // A pass made on the device that went with it draws nothing: it goes too.
        w.corners = None;
        w.presented = None;
        w.damage.reset();
        // Release dependent materials, video layers, and swap-chain waits before dropping the
        // surface and any old-generation DirectComposition target.
        #[cfg(target_os = "windows")]
        {
            #[cfg(feature = "windows-system-material")]
            {
                let native = &mut w.native;
                native.materials.on_device_loss(native.mode.handover_mut());
            }
            #[cfg(feature = "media")]
            {
                let native = &mut w.native;
                native.video_layers.release(native.mode.handover());
            }
            w.native.slot.reset();
            self.on_resize_sync_event(crate::window::win32::resize_sync::Event::DeviceLost);
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);
        let Some(w) = self.win.as_mut() else { return Err(ReattachError::cancelled()) };
        #[cfg(target_os = "windows")]
        w.native.dxgi_present.reset();
        #[cfg(target_os = "macos")]
        {
            #[cfg(feature = "media")]
            w.native.video_layers.clear();
            let flag_cell = w.native.materials.present_flag();
            let mut flag = flag_cell.get();
            flag.reset_written();
            flag_cell.set(flag);
            w.native.slot_wake.detach_surface(w.surface.as_ref());
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wp) = w.native.wayland_present.as_mut() {
            wp.reset();
        }
        drop(w.surface.take());
        self.frame_presented.reset();
        if let Some(p) = self.app.rt_mut().paint.present.as_deref_mut() { p.notify_device_lost(); }
        self.recover_wake.disconnect();
        let mut lost_epoch = None;
        let old_gpu = self.gpu.take().map(|(gpu, renderer)| {
            if gpu.is_lost() {
                lost_epoch = Some(renderer.device_key().as_u64());
            }
            drop(renderer);
            gpu
        });
        super::super::gpu_loss::clear_gpu_residency_fields(self.app.rt(), &self.native_handle, lost_epoch);
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            self.parked_gpu = None;
        }
        evict_stale_gpu_pool(&self.gpu_pool, old_gpu.as_ref());
        self.app.release_compositor_gpu();
        drop(old_gpu);
        {
            let rt = self.app.rt_mut();
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }
        let features = self.app.compositor_features();
        let transparent = self.options.transparent;
        // Decide whether to reuse a still-valid DirectComposition visual, drop an old-generation
        // device/target and construct a fresh one, or fall back to a plain HWND swap chain for
        // opaque automatic WARP (always releasing the old target first so an HWND never has two).
        #[cfg(target_os = "windows")]
        let (target_plan, mut fresh_handover, visual) = {
            let policy = Gpu::env_fallback_policy();
            let env_swapchain = wgpu::Dx12SwapchainKind::from_env();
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
        let prewarm_effects = self.prewarm_effects;
        let prewarm_shaders = self.prewarm_shaders.clone();
        let frame_latency = crate::window::window_frame_latency(self.frame_latency, &window);
        let frame_callback_paced = self.wayland;
        let client_frame = self.client_frame(&window);
        let make_surface = |instance: &wgpu::Instance| {
            #[cfg(target_os = "windows")]
            if let Some(visual) = visual {
                // SAFETY: the window or `fresh_handover` keeps the visual's `Handover` alive as
                // long as this surface.
                return unsafe { instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual)) }.map_err(|e| e.to_string());
            }
            instance.create_surface(window.clone()).map_err(|e| e.to_string())
        };
        let params = SurfaceParams { srgb_blend, frame_callback_paced, wide_color, wide_color_blend, wide_color_depth, vsync, frame_latency, prewarm_effects, prewarm_shaders: &prewarm_shaders };
        let setup_surface = |gpu: &Gpu, surface: &wgpu::Surface<'_>, prewarmed: Option<Renderer>| {
            let size = drawable_size(prev, raw_size, max_surface_dim(Some(gpu)));
            let (config, ()) = configure_surface(
                gpu, surface, size, &params, "the GPU adapter can't present to this window",
                |config, translucent| {
                    set_window_alpha(config, gpu, transparent, client_frame, translucent);
                    Ok(())
                },
                || "the new GPU surface refused its configuration".to_owned(),
            )?;
            let renderer = build_renderer(gpu, &config, prewarmed, &params, false)?;
            Ok((config, renderer))
        };
        let replaced: Result<_, ReattachError> = match mode {
            crate::gpu::fallback::GpuMode::Hardware => match Gpu::for_surface_setup(
                features,
                transparent,
                make_surface,
                &setup_surface,
            ) {
                Ok((gpu, surface, (config, renderer))) => {
                    #[cfg(target_os = "windows")]
                    if should_fallback_reattach_to_warp_hwnd(
                        transparent,
                        Gpu::env_fallback_policy(),
                        wgpu::Dx12SwapchainKind::from_env(),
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
                        Ok((gpu, surface, (config, renderer)))
                    }
                    #[cfg(not(target_os = "windows"))]
                    Ok((gpu, surface, (config, renderer)))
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
        let (gpu, surface, (config, mut renderer)) = match replaced {
            Ok(parts) => parts,
            Err(err) => {
                apply_reattach_failure_render_tier(self.app.rt_mut(), false);
                return Err(err);
            }
        };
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
        self.app.rt_mut().transparent = transparent && config.alpha_mode != wgpu::CompositeAlphaMode::Opaque;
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
        #[cfg(x11)]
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
            w.native.slot.reset();
            w.native.dxgi_present.reset();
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
            w.native.launch_drawables = crate::window::surface::LaunchDrawables::Steady;
            w.reset_launch_display();
            w.reset_present_drain();
            w.native.copy_src.reset();
            w.note_surface_configured();
        }
        *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
        crate::render::surface_gpu(&gpu);
        // A Terminal window watches the new device as it did the old one (the CPU-first handover
        // switches a window to the GPU through here too).
        install_gpu(&mut self.gpu, &self.terminal_loss, &mut self.recover_wake, self.life.shown(), gpu, renderer);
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
    #[cfg(all(target_os = "windows", feature = "media"))]
    #[allow(unsafe_code)]
    pub(in crate::window) fn rebind_alpha(&mut self, premultiplied: bool) -> Result<bool, String> {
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
        let alpha = if premultiplied { wgpu::CompositeAlphaMode::PreMultiplied } else { wgpu::CompositeAlphaMode::Opaque };
        if w.config.alpha_mode == alpha {
            return Ok(false);
        }
        if premultiplied && w.surface.as_ref().is_none_or(|s| crate::render::translucency::mode(s, &gpu.adapter) != Some(alpha)) {
            return Err("this adapter can't composite a premultiplied swap chain".into());
        }
        // The old surface goes first: a DX12 surface takes the visual's content, and the
        // committed tree keeps showing its last frame until the new one commits.
        w.native.slot.reset();
        w.native.dxgi_present.reset();
        w.damage.reset();
        drop(w.surface.take());
        self.frame_presented.reset();
        // SAFETY: the window keeps the visual's `Handover` as long as it keeps this surface.
        let surface = unsafe { gpu.instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual)) }.map_err(|e| e.to_string())?;
        let mut config = w.config.clone();
        config.alpha_mode = alpha;
        configure(&surface, gpu, &config)?;
        self.meter.configured();
        w.surface = Some(surface);
        w.config = config;
        w.surface_ok = true;
        w.bump_swap_generation();
        w.presented = None;
        w.damage.reset();
        w.native.slot.reset();
        w.native.mode.rebind();
        Ok(true)
    }

    /// What this window's next frame is like for the pictures in it (`platform::macos::video_layer`).
    #[cfg(all(target_os = "macos", feature = "media"))]
    pub(in crate::window::host) fn layered_frame(&self, live_resize: bool, punch: rune_media::native_surface::PunchState) -> crate::platform::macos::video_layer::Frame {
        let rt = self.app.rt();
        let config = self.win.as_ref().map(|w| &w.config);
        let captured = rt.has_pending_frame_captures() || rt.has_pending_subtree_captures();
        crate::platform::macos::video_layer::Frame {
            scale: rt.window_scale(),
            blended: config.is_some_and(|c| c.alpha_mode == wgpu::CompositeAlphaMode::PostMultiplied),
            punch,
            plain: !self.options.transparent
                && self.macos_window.color_space == crate::MacColorSpace::Srgb
                && !config.is_some_and(crate::window::is_wide_color_config)
                && !live_resize
                && !captured,
        }
    }

    /// Composites the Metal layer over what is under it, for the holes pictures on layers show
    /// through (`platform::macos::video_layer`), or makes it opaque again.
    #[cfg(all(target_os = "macos", feature = "media"))]
    pub(in crate::window) fn rebind_alpha_macos(&mut self, blended: bool) -> Result<(), String> {
        let (Some((gpu, _)), Some(w)) = (self.gpu.as_ref(), self.win.as_mut()) else { return Ok(()) };
        let Some(surface) = w.surface.as_ref() else { return Ok(()) };
        let alpha = if blended { wgpu::CompositeAlphaMode::PostMultiplied } else { wgpu::CompositeAlphaMode::Opaque };
        if w.config.alpha_mode == alpha {
            return Ok(());
        }
        if !surface.get_capabilities(&gpu.adapter).alpha_modes.contains(&alpha) {
            return Err("this adapter can't composite a Metal layer that isn't opaque".into());
        }
        let config = wgpu::SurfaceConfiguration { alpha_mode: alpha, ..w.config.clone() };
        crate::window::surface::configure_checked(surface, gpu, &config).map_err(|e| e.message)?;
        self.meter.configured();
        w.config = config;
        w.surface_ok = true;
        w.bump_swap_generation();
        w.presented = None;
        w.damage.reset();
        Ok(())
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
    pub(in crate::window) fn replace_lost_surface(&mut self) -> bool {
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
            | crate::window::host::gpu_loss::LostSurfaceAction::Recover => {}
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
        match self.reattach(mode) {
            Ok(()) => {
                let gpu_tier = self.gpu.as_ref().map(|(gpu, _)| crate::render::render_tier_for_adapter(&gpu.adapter.get_info()));
                let on_software = self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.adapter.get_info().device_type == wgpu::DeviceType::Cpu);
                if let Some(w) = self.win.as_mut() {
                    w.backoff_step(BackoffEvent::Lapsed);
                    if on_software { w.surface_retries.note_software(); }
                }
                self.app.rt_mut().set_render_tier(gpu_tier);
                true
            }
            Err(err) => match err.kind {
                ReattachErrorKind::Cancelled => {
                    apply_reattach_failure_render_tier(self.app.rt_mut(), false);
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
                    if let Some(w) = self.win.as_mut() { w.surface_retries.note_no_software(); }
                    self.give_up_surface(format!(
                        "the window's GPU surface was lost {SURFACE_TRIES} times and no software adapter is available: {}",
                        err.message
                    ))
                }
                ReattachErrorKind::Failed => {
                    apply_reattach_failure_render_tier(self.app.rt_mut(), false);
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

    /// Gives up the window and the device and surface it drew with, as `hide` does for an app
    /// that releases its GPU when closed: it leaves the screen as `hide` leaves it, stops input
    /// and hides the native window (`stop_showing`, `wind_down`), then the window, device and
    /// surface go. An app sees `window_error` and can `open` the window again.
    pub(in crate::window) fn give_up_surface(&mut self, reason: String) -> bool {
        self.assert_no_live_frame_texture();
        report_surface_give_up(self.app.rt().window_key(), &reason);
        self.record_live_window_state();
        self.stop_showing();
        self.wind_down();
        self.release_dropping_gpu();
        self.app.rt_mut().set_render_tier(None);
        self.idle = true;
        self.shared.set_window_error(Some(reason));
        false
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
pub(crate) fn alpha_mode(
    transparent: bool,
    client_frame: bool,
    supports: Option<wgpu::CompositeAlphaMode>,
) -> wgpu::CompositeAlphaMode {
    if transparent {
        return supports.unwrap_or(wgpu::CompositeAlphaMode::Opaque);
    }
    if !client_frame {
        return wgpu::CompositeAlphaMode::Opaque;
    }
    match supports {
        Some(wgpu::CompositeAlphaMode::PreMultiplied) => wgpu::CompositeAlphaMode::PreMultiplied,
        _ => wgpu::CompositeAlphaMode::Opaque,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReattachErrorKind {
    Failed,
    NoSoftware,
    Suspended,
    Cancelled,
}

pub(in crate::window) struct ReattachError {
    pub(in crate::window) message: String,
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
}

/// Updates the window's settled [`RenderTier`](crate::RenderTier) when GPU surface reattach
/// fails after the prior surface and device are gone: settles on
/// [`RenderTier::SoftwareCpu`](crate::RenderTier::SoftwareCpu) when falling back permanently to
/// `CpuPainter`, otherwise clears any stale prior GPU tier back to `None`.
pub(in crate::window) fn apply_reattach_failure_render_tier(
    rt: &mut crate::runtime::RuntimeCore,
    settled_cpu_fallback: bool,
) {
    let next = if settled_cpu_fallback {
        Some(crate::RenderTier::SoftwareCpu)
    } else {
        None
    };
    rt.set_render_tier(next);
}

/// Sets the alpha mode a window's surface takes, given the translucent mode the surface offers:
/// `alpha_mode` for a transparent window or one with a client-side frame; on Windows, an opaque
/// window's mode is the VRR guard's (`handover::vrr_alpha_mode`).
pub(in crate::window::host) fn set_window_alpha(
    config: &mut wgpu::SurfaceConfiguration,
    gpu: &Gpu,
    transparent: bool,
    client_frame: bool,
    translucent: Option<wgpu::CompositeAlphaMode>,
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

/// Clears `gpu_pool` if it still upgrades to the evicted `old_gpu` or to any GPU already marked
/// lost, without dropping a healthy replacement GPU another window already installed.
pub(in crate::window) fn evict_stale_gpu_pool(
    gpu_pool: &std::cell::RefCell<Weak<Gpu>>,
    old_gpu: Option<&Arc<Gpu>>,
) -> bool {
    let should_clear = {
        let pool = gpu_pool.borrow();
        match (old_gpu, pool.upgrade()) {
            (Some(old), Some(pooled)) => Arc::ptr_eq(&pooled, old) || pooled.is_lost(),
            (None, Some(pooled)) => pooled.is_lost(),
            (_, None) => false,
        }
    };
    if should_clear {
        *gpu_pool.borrow_mut() = Weak::default();
    }
    should_clear
}

/// Installs a freshly made device as the window's GPU, attaching the window's terminal latch to it
/// first so a loss on the new device latches (`GpuLossPolicy::Terminal`) and a latch detached by a
/// clean release re-arms, and registering the one-shot `GpuLossPolicy::Recover` wake when the
/// window is `active` (shown).
pub(in crate::window) fn install_gpu(
    slot: &mut Option<(Arc<Gpu>, Renderer)>,
    terminal_loss: &TerminalLoss,
    recover_wake: &mut crate::window::host::gpu_loss::RecoverLossWake,
    active: bool,
    gpu: Arc<Gpu>,
    renderer: Renderer,
) {
    terminal_loss.attach_gpu(&gpu);
    recover_wake.bind(active, terminal_loss, &gpu);
    if !gpu.is_lost() {
        rune_core::diagnostic::reset_code(rune_core::diagnostic::DiagnosticCode::GpuDeviceLost);
    }
    *slot = Some((gpu, renderer));
}

fn report_software_fallback(window: Option<&str>) {
    let msg = format!(
        "the GPU device was lost {SURFACE_TRIES} times within {} minutes; falling back to the software adapter",
        crate::gpu::fallback::FORGIVE_LOSS.as_secs() / 60,
    );
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::GpuSoftwareFallback,
        window,
        &msg,
    );
}

fn report_surface_replace_retry(window: Option<&str>, error: &str) {
    let msg = format!("could not replace the window's GPU surface, trying again: {error}");
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuSurfaceReplaceRetry,
        window,
        &msg,
    );
}

fn report_surface_give_up(window: Option<&str>, reason: &str) {
    eprintln!("rune: {reason}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Fatal,
        rune_core::diagnostic::DiagnosticCode::GpuSurfaceGiveUp,
        window,
        reason,
    );
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod diagnostic_tests;
