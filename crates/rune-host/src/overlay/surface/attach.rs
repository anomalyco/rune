//! Attach a native overlay backing to its GPU surface and renderer.

use std::sync::{Arc, Weak};

use super::overlay_surface_size;
use crate::overlay::{Backing, Live, OverlayApp, OverlayCore};
use crate::render::{Gpu, Renderer};
#[cfg(target_os = "windows")]
use crate::window::slot::Slot;

impl OverlayCore {
    /// Creates the wgpu surface (and the GPU device, if this is the first surface).
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn attach(&mut self, app: &mut dyn OverlayApp, #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_mut))] mut backing: Backing, scale: f32) -> Option<Live> {
        if self.poll_terminal_gpu_loss(app) { return None; }
        #[cfg(target_os = "windows")]
        if let Some(err) = crate::render::surface_setup::windows_overlay_unavailable_backend_error_for(
            true,
            cfg!(feature = "dx12-backend"),
            cfg!(feature = "cpu-boot"),
            app.has_compositor(),
        ) {
            if self.is_terminal_gpu_policy() {
                self.latch_terminal_loss_latch(app, crate::render::loss_latch::GpuFailureKind::InitFailed, err.message);
            } else {
                self.fail(app, err.message);
            }
            return None;
        }
        app.rt_mut().a11y_deactivate();
        self.reset_a11y_focus();
        // First, before the surface binds the view (macOS may observe it).
        let a11y = if crate::a11y::env_a11y_disabled() {
            None
        } else {
            let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
            wake.and_then(|wake| {
                let wake = self.wrap_a11y_wake(wake);
                match &backing {
                    Backing::Window(window) => crate::a11y_host::Adapter::new(window, wake),
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    Backing::Layer(_) => crate::a11y_host::Adapter::windowless(wake),
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    Backing::Xwayland(_) => crate::a11y_host::Adapter::windowless(wake),
                }
            })
        };
        if a11y.is_none() {
            self.a11y_woken = None;
        }
        #[cfg(target_os = "macos")]
        let moved = self.panel.as_ref().map(|p| p.raw_handles());
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let handover = match &backing {
            Backing::Window(w) if matches!(Gpu::dx12_swapchain_kind(), rune_gpu::Dx12SwapchainKind::DxgiFromVisual) => {
                crate::platform::win32::hwnd(w)
                    .and_then(|hwnd| crate::platform::win32::dcomp_handover::Handover::new(hwnd as isize).ok())
            }
            _ => None,
        };
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let dcomp_visual = handover.as_ref().map(|h| h.visual());
        let make = |instance: &rune_gpu::Instance| -> Option<rune_gpu::Surface<'static>> {
            match &backing {
                Backing::Window(w) => {
                    #[cfg(target_os = "macos")]
                    if let Some((display, window)) = moved {
                        // SAFETY: the panel keeps the view (and its layer) alive while the
                        // overlay holds this surface; AppKit's display handle carries nothing.
                        return unsafe {
                            instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
                                raw_display_handle: Some(display),
                                raw_window_handle: window,
                            })
                        }
                        .ok();
                    }
                    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                    if let Some(visual) = dcomp_visual {
                        // SAFETY: `handover` lives in `Live` and drops strictly after `surface`.
                        return unsafe {
                            instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(visual))
                        }
                        .ok();
                    }
                    instance.create_surface(w.clone()).ok()
                }
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                Backing::Layer(layer) => {
                    let (display, window) = layer.raw_handles();
                    // SAFETY: the layer surface outlives this wgpu surface (`Live` drops the
                    // surface first), and winit keeps the display alive.
                    unsafe {
                        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
                            raw_display_handle: Some(display),
                            raw_window_handle: window,
                        })
                    }
                    .ok()
                }
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                Backing::Xwayland(surface) => {
                    let (display, window) = surface.raw_handles()?;
                    // SAFETY: the X window and its connection outlive this wgpu surface (`Live`
                    // drops the surface first).
                    unsafe {
                        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
                            raw_display_handle: Some(display),
                            raw_window_handle: window,
                        })
                    }
                    .ok()
                }
            }
        };
        let features = app.compositor_features();
        // Re-poll any retained GPU and check the terminal latch right after `Compositor::features()`
        // so a device lost or destroyed inside that callback never falls through to replacement.
        if self.poll_device_for_terminal_loss(app) {
            return None;
        }
        // A device that died while the overlay was hidden (a driver reset, a resume from
        // Modern Standby) can configure nothing: the next surface gets a new one.
        if self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost()) {
            if self.is_terminal_gpu_policy() {
                self.latch_terminal_loss_latch(app, crate::render::loss_latch::GpuFailureKind::DeviceLost, "its GPU device was lost");
                return None;
            }
            self.gpu = None;
            self.renderer = None;
            app.release_compositor_gpu();
            super::clear_detached_render_tier(app.rt_mut());
        }
        // The overlay's own device was already the best for its surface, translucent or not; a
        // device shared from another overlay must composite this one's translucent pixels.
        let pooled = self.gpu.clone().map(|gpu| (gpu, false)).or_else(|| {
            self.gpu_pool.borrow().upgrade()
                .filter(|gpu| !gpu.is_lost())
                .or_else(crate::render::live_surface_gpu)
                .filter(|gpu| gpu.device.features().contains(crate::gpu::experimental::filter(features) & gpu.adapter.features()))
                .map(|gpu| (gpu, true))
        });
        let reused = pooled.and_then(|(gpu, translucent)| make(&gpu.instance).filter(|s| crate::render::translucency::serves(&gpu, s, features, translucent)).map(|s| (gpu, s)));
        let logical = self.at.size;
        let srgb_blend = app.rt().srgb_blend();
        // Layer-shell overlays gate every present on `wl_surface.frame` (`layer.request_frame()`
        // + `Turn::AwaitingFrame`). Window-backed overlays (including Wayland toplevel fallbacks)
        // and XWayland surfaces draw through `about_to_wait` and rely on `AutoVsync`.
        let frame_callback_paced = {
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            { matches!(backing, Backing::Layer(_)) }
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            { false }
        };
        let prewarm_shaders = self.prewarm_shaders.clone();
        let params = crate::window::SurfaceParams {
            srgb_blend,
            frame_callback_paced,
            wide_color: self.wide_color,
            wide_color_blend: self.wide_color_blend,
            wide_color_depth: self.wide_color_depth,
            vsync: self.vsync,
            present_mode: self.present_mode,
            retain_large_damage: self.retain_large_damage,
            layer_cache_budget: self.layer_cache_budget,
            frame_latency: backing.window().map_or_else(
                || crate::window::frame_latency(self.frame_latency),
                |w| crate::window::window_frame_latency(self.frame_latency, w),
            ),
            prewarm_effects: self.prewarm_effects,
            prewarm_shaders: &prewarm_shaders,
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let layer_scale = match &backing {
            Backing::Layer(layer) => Some(layer.current_scale()),
            _ => None,
        };
        let make_surface = |instance: &rune_gpu::Instance| make(instance).ok_or_else(|| "could not create its GPU surface".to_owned());
        let setup_surface = |gpu: &Gpu, surface: &rune_gpu::Surface<'_>, existing: Option<Renderer>| -> Result<_, crate::render::SurfaceSetupError> {
            let max_dim = crate::window::max_surface_dim(Some(gpu));
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let size = match layer_scale {
                Some(s) => s.buffer_size(logical, max_dim),
                None => overlay_surface_size(logical, scale, max_dim),
            };
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let size = overlay_surface_size(logical, scale, max_dim);
            let (config, opaque_fallback) = crate::window::configure_surface(
                gpu, surface, size, &params, "the GPU adapter can't present to this overlay",
                |config, translucent| {
                    match translucent {
                        Some(mode) => config.alpha_mode = mode,
                        // Windows composites an overlay's pixels only through DirectComposition;
                        // drawn opaque on its window they never show.
                        None if cfg!(target_os = "windows") => {
                            let info = gpu.adapter.get_info();
                            return Err(crate::render::SurfaceSetupError::unsupported(format!(
                                "{:?} on {} can't composite transparent pixels; Windows overlays need DX12 with DirectComposition",
                                info.backend, info.name
                            )));
                        }
                        None => {}
                    }
                    Ok(translucent.is_none())
                },
                // A surface the driver refuses costs this overlay alone, never the app's other
                // windows. On a live device with an automatic pick, the fallback chain
                // tries the next adapter before giving up.
                || {
                    let info = gpu.adapter.get_info();
                    format!("could not configure its GPU surface on {:?} {}", info.backend, info.name)
                },
            )?;
            let renderer = crate::window::build_renderer(gpu, &config, existing, &params, false)?;
            Ok((config, opaque_fallback, renderer))
        };
        let (surface, (config, opaque_fallback, mut renderer), reused_renderer) = match reused {
            Some((gpu, surface)) => {
                let already_own = self.gpu.as_ref().is_some_and(|own| Arc::ptr_eq(own, &gpu));
                if !already_own {
                    self.attach_terminal_gpu_latch(&gpu);
                }
                let own_renderer = already_own
                    .then(|| self.renderer.take())
                    .flatten();
                let had_own = own_renderer.is_some();
                match setup_surface(&gpu, &surface, own_renderer) {
                    Ok(configured) => {
                        if self.poll_device_for_terminal_loss(app) {
                            drop((surface, configured));
                            if !already_own {
                                self.terminal_loss.detach_gpu(&gpu);
                            }
                            return None;
                        }
                        *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                        crate::render::surface_gpu(&gpu);
                        self.gpu = Some(gpu);
                        (surface, configured, had_own)
                    }
                    Err(err) => {
                        if self.is_terminal_gpu_policy() {
                            let lost = err.kind == crate::gpu::fallback::Failure::DeviceLost || gpu.is_lost();
                            self.terminal_loss.detach_gpu(&gpu);
                            if lost && self.gpu_pool.borrow().upgrade().is_some_and(|p| Arc::ptr_eq(&p, &gpu)) {
                                *self.gpu_pool.borrow_mut() = Weak::default();
                            }
                            drop((surface, gpu));
                            let kind = if lost {
                                crate::render::loss_latch::GpuFailureKind::DeviceLost
                            } else {
                                crate::render::loss_latch::GpuFailureKind::SurfaceFailed
                            };
                            self.latch_terminal_loss_latch(app, kind, err.message);
                            return None;
                        }
                        if crate::gpu::fallback::decide(Gpu::env_fallback_policy(), err.kind)
                            != crate::gpu::fallback::Decision::MoveOn
                        {
                            if err.kind == crate::gpu::fallback::Failure::DeviceLost {
                                // Only evict the shared pool's entry when it is this failed GPU;
                                // another overlay may have published a healthy one since.
                                if self.gpu_pool.borrow().upgrade().is_some_and(|p| Arc::ptr_eq(&p, &gpu)) {
                                    *self.gpu_pool.borrow_mut() = Weak::default();
                                }
                                self.gpu = None;
                                self.renderer = None;
                                app.release_compositor_gpu();
                                super::clear_detached_render_tier(app.rt_mut());
                            }
                            self.fail(app, err.message);
                            return None;
                        }
                        let instance = Gpu::current_instance_or(gpu.instance.clone(), features);
                        let first_info = gpu.adapter.get_info();
                        let excluded = Gpu::candidate_info(0, &gpu.adapter, Some(&surface));
                        let pool_holds = self.gpu_pool.borrow().upgrade().is_some_and(|p| Arc::ptr_eq(&p, &gpu));
                        drop((surface, gpu));
                        self.gpu = None;
                        self.renderer = None;
                        app.release_compositor_gpu();
                        super::clear_detached_render_tier(app.rt_mut());
                        if pool_holds {
                            *self.gpu_pool.borrow_mut() = Weak::default();
                        }
                        let (gpu, surface, configured) = match Gpu::for_surface_setup_excluding(
                            instance, excluded, first_info, err.kind, err.message, features, true, make_surface,
                            |gpu, surface| setup_surface(gpu, surface, None),
                        ) {
                            Ok(made) => made,
                            Err(err) => {
                                self.fail(app, err.message);
                                return None;
                            }
                        };
                        let gpu = Arc::new(gpu);
                        *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                        crate::render::surface_gpu(&gpu);
                        self.gpu = Some(gpu);
                        (surface, configured, false)
                    }
                }
            }
            None => {
                if self.is_terminal_gpu_policy() && self.gpu.is_some() {
                    // Never discard an existing Terminal overlay device to make a replacement.
                    self.latch_terminal_loss_latch(
                        app,
                        crate::render::loss_latch::GpuFailureKind::SurfaceFailed,
                        "could not create a surface on the overlay's GPU device",
                    );
                    return None;
                }
                if self.gpu.is_some() {
                    self.gpu = None;
                    self.renderer = None;
                    app.release_compositor_gpu();
                    super::clear_detached_render_tier(app.rt_mut());
                }
                let made = Gpu::for_surface_setup_with_latch(
                    self.terminal_loss.latch(),
                    features,
                    true,
                    make_surface,
                    setup_surface,
                );
                let (gpu, surface, configured) = match made {
                    Ok(made) => made,
                    Err(err) => {
                        if self.is_terminal_gpu_policy() {
                            self.latch_terminal_loss_latch(app, crate::render::loss_latch::GpuFailureKind::InitFailed, err.message);
                        } else {
                            self.fail(app, err.message);
                        }
                        return None;
                    }
                };
                // The old renderer's buffers live on the old device; a new one was built above.
                if self.renderer.take().is_some() {
                    app.rt_mut().reset_shader_statuses();
                }
                let gpu = Arc::new(gpu);
                self.attach_terminal_gpu_latch(&gpu);
                *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                crate::render::surface_gpu(&gpu);
                self.gpu = Some(gpu);
                if self.poll_device_for_terminal_loss(app) {
                    drop((surface, configured));
                    return None;
                }
                (surface, configured, false)
            }
        };
        self.meter.configured();
        let gpu = self.gpu.clone()?;
        let rt = app.rt_mut();
        if opaque_fallback {
            let msg = format!("transparency unavailable for overlay {}; drawing it opaque", self.name);
            eprintln!("{msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                Some(self.name),
                &msg,
            );
        }
        let info = gpu.adapter.get_info();
        *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format!("{:?} on {} ({:?}), {:?}, {:?}", info.backend, info.name, info.device_type, config.alpha_mode, config.format));
        let effective_srgb = crate::window::effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb != rt.srgb_blend() {
            rt.set_srgb_blend(effective_srgb);
        }
        #[cfg(target_os = "macos")]
        crate::platform::macos::pin_contents_top_left(&surface, self.macos_color_space, crate::window::wide_color_space_of(&config));
        let target_format = crate::window::blend_target(config.format, rt.srgb_blend());
        crate::window::rebuild_renderer_core(&gpu.device, &mut renderer, target_format, rt);
        #[cfg(target_os = "windows")]
        renderer.core.set_retained_damage_policy(
            crate::overlay::draw::windows_overlay_retained_damage_policy(
                renderer.core.retained_damage_policy(),
                gpu.backend(),
                config.alpha_mode,
                gpu.forces_whole_frames() || crate::window::damage::whole_frames(),
            ),
        );
        self.renderer = Some(renderer);
        if !reused_renderer {
            rt.invalidate_text_atlas();
            rt.images.invalidate();
        }
        // Core Animation composites premultiplied pixels even in wgpu's PostMultiplied mode;
        // other straight-alpha surfaces get the conversion pass.
        let alpha = crate::window::alpha_pass(&gpu, true, &config, target_format);
        rt.transparent = true;
        super::apply_attached_gpu_renderer(rt, &info);
        rt.set_viewport(self.at.size, scale);
        let os_drag = match &backing {
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            Backing::Layer(_) => rune_transfer::drag_out::supported_overlay_backing(true, false, false),
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Backing::Xwayland(_) => rune_transfer::drag_out::supported_overlay_backing(false, true, false),
            Backing::Window(window) => {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                let is_wayland_toplevel = crate::overlay::toplevel::is_toplevel(window);
                #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
                let is_wayland_toplevel = { let _ = window; false };
                rune_transfer::drag_out::supported_overlay_backing(false, false, is_wayland_toplevel)
            }
        };
        rt.set_os_drag(os_drag);
        #[cfg(target_os = "macos")]
        let pacing = self.frame_wake.clone().and_then(|wake| {
            let Backing::Window(window) = &backing;
            crate::platform::display_link::DisplayLink::new(window, wake)
        });
        #[cfg(target_os = "macos")]
        let fn_key = match &backing {
            Backing::Window(window) if rt.modifier_keys() => crate::input::fn_key::FnKey::new(window),
            _ => None,
        };
        #[cfg(target_os = "macos")]
        let media_keys = match &backing {
            Backing::Window(window) if rt.media_keys() => {
                let shared = self.shared.clone();
                crate::input::media_keys::MediaKeys::new(window, Arc::new(move || shared.wake()))
            }
            _ => None,
        };
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if let Some(h) = &handover && let Err(error) = h.commit() {
            let msg = format!("overlay {} DirectComposition commit failed: {error}", self.name);
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::OverlayPresentFailed,
                Some(self.name),
                &msg,
            );
        }
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        let present_damage = crate::window::damage::overlay_present_damage(
            matches!(backing, Backing::Layer(_)),
            crate::window::damage::vulkan_present::presents_rects(&surface),
        );
        #[cfg(target_os = "macos")]
        let materials = crate::window::shell_hooks::MacosMaterials::new();
        #[cfg(target_os = "macos")]
        let native_views = crate::window::shell_hooks::MacosNativeViews::new(materials.present_flag());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let native_views = {
            let mut nv = crate::window::shell_hooks::LinuxNativeViews::default();
            if let Some(display) = self.owned_display.clone() {
                nv.set_owned_display(display);
            }
            nv
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Backing::Layer(layer) = &mut backing {
            layer.set_popup_parent_slot(Arc::clone(&self.shared.wayland_layer_popup), self.at.size);
        }
        Some(Live {
            #[cfg(target_os = "macos")]
            pacing,
            #[cfg(target_os = "macos")]
            materials,
            #[cfg(target_os = "macos")]
            native_views,
            #[cfg(target_os = "macos")]
            fn_key,
            #[cfg(target_os = "macos")]
            media_keys,
            #[cfg(target_os = "macos")]
            present: None,
            #[cfg(target_os = "macos")]
            hidden_drawable: crate::window::HiddenDrawable::Full,
            #[cfg(target_os = "macos")]
            hidden_drawable_drain: Default::default(),
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            materials: crate::window::shell_hooks::WindowsMaterials::new(),
            #[cfg(target_os = "windows")]
            native_views: crate::window::shell_hooks::WindowsNativeViews::default(),
            #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
            handover,
            #[cfg(target_os = "windows")]
            compositor_pace: {
                let hz = backing
                    .window()
                    .and_then(|w| w.current_monitor())
                    .and_then(|m| m.refresh_rate_millihertz())
                    .map(|mhz| mhz as f64 / 1000.0);
                let monitor = backing
                    .window()
                    .map_or(
                        crate::platform::win32::vblank_clock::MonitorKey::PRIMARY,
                        |w| crate::platform::win32::vblank_clock::monitor_key_for_window(w),
                    );
                crate::window::CompositorPace::for_surface(
                    self.frame_wake.clone(),
                    config.present_mode,
                    gpu.backend(),
                    hz,
                    monitor,
                )
            },
            // A new swap chain holds none of ours, and its waitable object is its own.
            #[cfg(target_os = "windows")]
            slot: self.slot_wake.clone().map_or_else(Slot::default, Slot::with_wake),
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            poll_pace: crate::window::poll_pace::PollPace::default(),
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            wayland_backdrop: None,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            wayland_present: None,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            wayland_present_probed: false,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            native_views,
            #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
            present_damage,
            a11y, alpha, surface, config, damage: Default::default(), presented_once: false, backing, scale,
        })
    }
}
