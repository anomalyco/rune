//! A window's colour scheme, menu theme and backdrop.

use super::*;

impl Host {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn sync_os_system_dark(&mut self) {
        if self.args.theme.is_some() {
            return;
        }
        let Some(dark) = crate::platform::preferences::reread_dark() else {
            return;
        };
        let rt = self.app.rt_mut();
        let changed = rt.env.system_dark != dark;
        rt.set_system_dark(dark);
        #[cfg(target_os = "macos")]
        let accent_changed = {
            let accent = crate::platform::accent::current_for_scheme(self.color_scheme, dark);
            let prev = rt.system_accent();
            rt.set_system_accent(accent);
            accent != prev
        };
        #[cfg(not(target_os = "macos"))]
        let accent_changed = false;
        if (changed || accent_changed) && let Some(w) = &self.win {
            w.request_redraw();
        }
    }

    #[cfg(target_os = "macos")]
    fn ensure_macos_scheme_accent(&mut self) -> bool {
        let scheme = self.color_scheme;
        let rt = self.app.rt_mut();
        let dark = rt.env.system_dark;
        let accent = crate::platform::accent::current_for_scheme(scheme, dark);
        let prev = rt.system_accent();
        rt.set_system_accent(accent);
        accent != prev
    }

    #[doc(hidden)] pub fn set_color_scheme(&mut self, scheme: crate::ColorScheme) {
        self.color_scheme = scheme;
        let caption_dirty = self.app.rt_mut().set_color_scheme(scheme);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        self.sync_os_system_dark();
        self.apply_window_color_scheme();
        #[cfg(target_os = "macos")]
        let accent_dirty = self.ensure_macos_scheme_accent();
        #[cfg(not(target_os = "macos"))]
        let accent_dirty = false;
        if (caption_dirty || accent_dirty) && !self.gpu_loss_failed() && let Some(w) = &self.win {
            w.request_redraw();
        }
    }

    #[doc(hidden)] pub fn window_theme(&self) -> Option<winit::window::Theme> {
        let app = crate::window::app_color_scheme();
        #[cfg(target_os = "macos")]
        let platform = crate::window::ThemePlatform::MacOs;
        #[cfg(target_os = "linux")]
        let platform = crate::window::ThemePlatform::Linux {
            system_dark: if self.color_scheme.effective_for_window(app) == crate::ColorScheme::System {
                crate::platform::preferences::resolved_linux_dark(self.args.theme.as_deref())
            } else {
                true
            },
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let platform = crate::window::ThemePlatform::Windows;
        crate::window::window_theme_for_platform(self.color_scheme, app, platform)
    }

    #[doc(hidden)] pub fn effective_menu_scheme(&self) -> crate::ColorScheme {
        match self.args.theme.as_deref() {
            Some("light") => crate::ColorScheme::Light,
            Some("dark") => crate::ColorScheme::Dark,
            _ => self.color_scheme.effective_for_window(crate::window::app_color_scheme()),
        }
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn sync_windows_menu_theme(&self) {
        let rt = self.app.rt();
        let mode = crate::platform::win32::dark_mode::menu_theme_for_window(
            self.effective_menu_scheme(),
            rt.backdrop_dark(),
            rt.env.system_dark,
        );
        crate::platform::win32::dark_mode::set_menu_theme(mode);
    }

    #[doc(hidden)] pub fn apply_window_color_scheme(&mut self) {
        let target = self.window_theme();
        let Some(w) = &self.win else { return };
        let color_scheme = self.color_scheme;
        let changed = crate::window::sync_window_theme(&mut self.applied_theme, target, |theme| {
            #[cfg(target_os = "windows")]
            if theme.is_none() {
                crate::platform::win32::dark_mode::with_system_theme_query(|| w.window.set_theme(theme));
            } else {
                w.window.set_theme(theme);
            }
            #[cfg(not(target_os = "windows"))]
            w.window.set_theme(theme);
            #[cfg(target_os = "macos")]
            if let Some(panel) = &w.native.panel {
                panel.set_color_scheme(color_scheme);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = color_scheme;
        });
        #[cfg(target_os = "windows")]
        if self.win.as_ref().is_some_and(|w| w.window.has_focus()) {
            self.sync_windows_menu_theme();
        }
        if changed {
            let caption_dirty = self.app.rt_mut().dirty_caption_for_scheme_change();
            if (caption_dirty || self.app.rt().help_tooltip().is_some())
                && !self.gpu_loss_failed()
                && let Some(w) = &self.win
            {
                w.request_redraw();
            }
            self.sync_window_backdrop(true);
        }
    }

    #[doc(hidden)] pub fn set_window_backdrop(
        &mut self,
        event_loop: &ActiveEventLoop,
        backdrop: crate::WindowBackdrop,
    ) {
        self.window_backdrop = backdrop;
        self.sync_window_backdrop(false);
        let supported = self.app.rt().window_backdrop_supported(backdrop);
        let awaiting = self.awaiting_gpu_handover_for_backdrop(backdrop);
        match transparency::decide_backdrop_transparency_action(
            backdrop,
            self.options.transparent,
            self.win.is_some(),
            supported,
            awaiting,
        ) {
            transparency::BackdropTransparencyAction::Keep => {
                self.backdrop_wants_transparent = false;
            }
            transparency::BackdropTransparencyAction::DeferUntilGpuHandover => {
                self.backdrop_wants_transparent = true;
            }
            transparency::BackdropTransparencyAction::SwitchToTransparent => {
                self.set_window_transparent(event_loop, true);
            }
        }
    }

    /// Synchronizes the window's OS system backdrop and Windows non-client rendering policy, and
    /// updates `Cx::window_backdrop()`. Decorated, opaque, own-frame (`CustomFrame`), shadowed
    /// (`undecorated_shadow(true)`), and CPU-painted windows with `WindowBackdrop::None` make zero
    /// DWM calls.
    #[doc(hidden)] pub fn sync_window_backdrop(&mut self, force_reapply: bool) {
        #[cfg(target_os = "windows")]
        {
            let requested = self.window_backdrop;
            let effective_dark = self.color_scheme.effective_dark(
                crate::window::app_color_scheme(),
                self.app.rt().env.system_dark,
            );
            let gpu_info = self.gpu.as_ref().map(|(gpu, _)| gpu.adapter.get_info());
            let device_type = gpu_info.as_ref().map(|info| info.device_type);
            let swapchain = if gpu_info.as_ref().is_some_and(|info| info.backend != rune_gpu::Backend::Dx12) {
                rune_gpu::Dx12SwapchainKind::DxgiFromHwnd
            } else {
                crate::render::Gpu::dx12_swapchain_kind()
            };
            let transparent = self.options.transparent;
            let borderless = self.options.borderless;
            let has_titlebar = self.titlebar.is_some();
            let undecorated_shadow = self.windows_window.undecorated_shadow.unwrap_or(false);
            let Some(w) = self.win.as_mut() else {
                let rt = self.app.rt_mut();
                rt.clear_window_backdrop();
                rt.set_backdrop_opaque_fallback(false);
                rt.set_native_view_under_supported(false);
                return;
            };
            let Some(hwnd) = crate::platform::win32::hwnd(&w.window) else {
                let rt = self.app.rt_mut();
                rt.clear_window_backdrop();
                rt.set_native_view_under_supported(false);
                rt.set_backdrop_opaque_fallback(
                    crate::platform::win32::backdrop::needs_opaque_fallback(
                        false,
                        transparent,
                        requested,
                        crate::WindowBackdrop::None,
                    ),
                );
                return;
            };
            let inputs = crate::platform::win32::backdrop::BackdropInputs {
                requested,
                build: crate::platform::win32::dark_mode::windows_build(),
                transparent,
                swapchain,
                alpha_mode: w.surface.is_some().then_some(w.config.alpha_mode),
                cpu_painter: matches!(
                    w.native.mode,
                    crate::window::win32::handover::SurfaceMode::Cpu { .. }
                        | crate::window::win32::handover::SurfaceMode::HandingOver { .. }
                ),
                device_type,
            };
            let frame = crate::platform::win32::backdrop::WindowFrameFlags {
                borderless,
                own_frame: has_titlebar || w.native.frame.is_some(),
                undecorated_shadow,
                is_overlay: false,
            };
            let supported = crate::platform::win32::backdrop::windows_supported_mask(inputs);
            let outcome = w.native.backdrop.sync_with_frame(
                hwnd as isize,
                inputs,
                frame,
                force_reapply,
                Some(effective_dark),
                &mut crate::platform::win32::backdrop::RealBackdropSeam,
            );
            let rt = self.app.rt_mut();
            rt.set_window_backdrop(outcome.active);
            rt.set_window_backdrop_supported_mask(supported);
            rt.set_backdrop_opaque_fallback(outcome.opaque_fallback);
            rt.set_native_view_under_supported(
                cfg!(feature = "desktop-shell")
                    && w.native.mode.handover().is_some()
                    && !w.native.under_alpha.is_refused(),
            );
            if rt.stale() {
                w.request_redraw();
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let requested = self.window_backdrop;
            let transparent = self.options.transparent;
            let wayland = self.wayland;
            // Synchronize the live floating/maximized/tiled CSD corner radius before building the
            // backdrop region so a maximize -> restore transition never reuses a stale `0.0`
            // radius prior to the next draw pass.
            let csd_radius = self.win.as_ref().map_or(0.0, |w| self.sync_corner_radius_points(w));
            let Some(w) = self.win.as_mut() else {
                let rt = self.app.rt_mut();
                rt.clear_wayland_backdrop();
                rt.set_backdrop_opaque_fallback(false);
                rt.set_native_view_under_supported(false);
                return;
            };
            // X11/XWayland sessions never bind Wayland blur globals or under-host native views.
            if !wayland {
                let fallback = crate::platform::wayland::backdrop::policy::needs_opaque_fallback(
                    false,
                    transparent,
                    requested,
                    crate::WindowBackdrop::None,
                );
                let rt = self.app.rt_mut();
                rt.clear_wayland_backdrop();
                rt.set_backdrop_opaque_fallback(fallback);
                rt.set_native_view_under_supported(false);
                if rt.stale() {
                    w.request_redraw();
                }
                return;
            }
            #[cfg(target_os = "linux")]
            let cpu_painter = matches!(
                w.native.mode,
                crate::window::linux::handover::SurfaceMode::Cpu { .. }
            );
            #[cfg(not(target_os = "linux"))]
            let cpu_painter = false;
            let alpha_mode = w.surface.is_some().then_some(w.config.alpha_mode);
            let translucent_gpu = !cpu_painter
                && matches!(alpha_mode, Some(m) if m != rune_gpu::CompositeAlphaMode::Opaque);
            let surface_can_translucent = if transparent {
                translucent_gpu
            } else if !cpu_painter
                && let (Some((gpu, _)), Some(surface)) = (self.gpu.as_ref(), w.surface.as_ref())
            {
                crate::render::translucency::mode(surface, &gpu.adapter).is_some()
            } else {
                false
            };
            #[cfg(target_os = "linux")]
            let cpu_has_alpha = match &w.native.mode {
                crate::window::linux::handover::SurfaceMode::Cpu { cpu, .. } => cpu.frames.has_alpha(),
                _ => false,
            };
            #[cfg(not(target_os = "linux"))]
            let cpu_has_alpha = false;
            let under_supported = {
                use winit::platform::wayland::WindowExtWayland;
                cfg!(feature = "desktop-shell")
                    && !w.is_panel()
                    && w.window.wayland_has_subcompositor()
                    && (surface_can_translucent || (cpu_painter && cpu_has_alpha))
                    && !w.native.wayland_under_alpha.is_unsupported()
            };
            self.app.rt_mut().set_native_view_under_supported(under_supported);
            // When WindowBackdrop::Blur is requested at creation or runtime, bind immediately so
            // capability is known (and the first presented frame of a transparent window is
            // blurred); when WindowBackdrop::None is active before frame 1, defer binding until
            // `prepare_wayland_material_blur` (if materials mount) or `run_on_ready`.
            if w.native.wayland_backdrop.is_none()
                && surface_can_translucent
                && requested == crate::WindowBackdrop::Blur
            {
                w.native.wayland_backdrop =
                    crate::platform::wayland::backdrop::SurfaceBlur::for_window(&w.window);
            }
            let Some(blur) = w.native.wayland_backdrop.as_mut() else {
                let fallback = crate::platform::wayland::backdrop::policy::needs_opaque_fallback(
                    false,
                    transparent,
                    requested,
                    crate::WindowBackdrop::None,
                );
                let rt = self.app.rt_mut();
                rt.clear_wayland_backdrop();
                rt.set_backdrop_opaque_fallback(fallback);
                if rt.stale() {
                    w.request_redraw();
                }
                return;
            };
            let scale = w.window.scale_factor() as f32;
            let region_spec = crate::platform::wayland::backdrop::region::RegionSpec::from_surface(
                (w.config.width, w.config.height),
                scale,
                csd_radius,
            );
            let outcome = blur.sync_backdrop(
                requested,
                transparent,
                alpha_mode,
                cpu_painter,
                region_spec,
                self.app.rt().paint.wayland_material_blurs(),
                self.app.rt().paint.has_materials(),
                scale,
                false,
                force_reapply,
            );
            let supported_mask = if surface_can_translucent { outcome.supported_mask } else { 0 };
            let rt = self.app.rt_mut();
            rt.set_window_backdrop(outcome.active);
            rt.set_window_backdrop_supported_mask(supported_mask);
            rt.set_wayland_blur_materials(outcome.material_blur_enabled);
            rt.set_backdrop_opaque_fallback(outcome.opaque_fallback);
            if rt.stale() || outcome.needs_commit {
                w.request_redraw();
            }
        }
        #[cfg(not(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
        )))]
        {
            let _ = force_reapply;
            #[cfg(target_os = "macos")]
            let under_supported = cfg!(feature = "desktop-shell")
                && self.win.as_ref().is_some_and(|w| {
                    self.options.transparent
                        || w.native.metal_alpha != crate::window::MetalAlpha::Unsupported
                });
            #[cfg(not(target_os = "macos"))]
            let under_supported = false;
            let rt = self.app.rt_mut();
            rt.set_window_backdrop(crate::WindowBackdrop::None);
            rt.set_native_view_under_supported(under_supported);
        }
    }

    /// Synchronises the window's detected horizontal LCD subpixel order when an LCD smoothing mode
    /// is requested and host preferences are respected. Does nothing for grayscale modes or when an
    /// explicit `SubpixelOrder` override is active.
    #[cfg_attr(target_os = "windows", allow(unsafe_code))]
    #[doc(hidden)] pub fn sync_subpixel_order(&mut self) {
        if !self.app.rt().text.respect_user_font_smoothing() || !self.app.rt().text.atlas.lcd_wanted {
            return;
        }
        #[cfg(target_os = "windows")]
        let detected = {
            let hmonitor = self.win.as_ref().and_then(|w| crate::platform::win32::hwnd(&w.window)).map(|hwnd| {
                // SAFETY: `hwnd` came from a live winit window; `MonitorFromWindow` is a read-only
                // Win32 query returning the nearest monitor handle (or null).
                unsafe {
                    rune_win32::Win32::Graphics::Gdi::MonitorFromWindow(
                        hwnd,
                        rune_win32::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                    ) as isize
                }
            });
            hmonitor
                .and_then(crate::text::subpixel::detect_windows_monitor)
                .unwrap_or_else(crate::text::subpixel::refresh_system_order)
        };
        #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
        let detected = {
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            let x11_order = (!self.wayland)
                .then(|| self.win.as_ref().and_then(|w| crate::platform::x11::window_ids(&w.window)))
                .flatten()
                .and_then(|(_, screen)| crate::platform::x11::query::subpixel_order(screen));
            #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
            let x11_order: Option<crate::text::SubpixelOrder> = None;
            x11_order.unwrap_or_else(crate::text::subpixel::system_order)
        };
        #[cfg(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
        if self.app.rt_mut().set_detected_subpixel_order(detected)
            && let Some(w) = &self.win
        {
            w.request_redraw();
        }
    }

    /// Synchronizes an opaque macOS `NSWindow.backgroundColor` with the runtime's root
    /// `clear_color()` in the window's active color space (managed sRGB / extended sRGB, or device
    /// RGB for `MacColorSpace::Unmanaged` SDR). Steady-state frames with an unchanged clear color
    /// and color space perform zero Objective-C calls; transparent, panel, and native-material
    /// windows reset the cache and preserve `NSColor::clearColor()`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn sync_macos_window_background(&mut self) {
        let Some(w) = self.win.as_mut() else {
            return;
        };
        let rt = self.app.rt();
        let input = crate::platform::macos::background::WindowBackgroundInput {
            options_transparent: self.options.transparent,
            runtime_transparent: rt.transparent(),
            is_panel: w.is_panel(),
            has_native_materials: w.native.materials.native() || rt.paint.native_materials(),
            has_root: rt.tree.get_node(rt.tree.app_root()).is_some(),
            clear_color: rt.clear_color(),
            srgb_blend: rt.srgb_blend(),
            color_space: self.macos_window.color_space,
            wide_color: crate::window::is_wide_color_config(&w.config),
        };
        if let Some(bg) = w.native.background_color.next_opaque(input)
            && !crate::platform::macos::background::apply_window_background(&w.window, bg)
        {
            w.native.background_color.reset();
        }
    }

    #[doc(hidden)] pub fn sync_app_color_scheme(&mut self) {
        #[cfg(target_os = "windows")]
        self.sync_os_system_dark();
        self.apply_window_color_scheme();
    }

    #[doc(hidden)] pub fn set_app_color_scheme(&mut self, scheme: crate::ColorScheme) {
        crate::window::set_app_color_scheme_state(scheme);
        #[cfg(target_os = "macos")]
        {
            crate::platform::macos::appearance::set_app_appearance(scheme);
            self.sync_os_system_dark();
            if self.ensure_macos_scheme_accent() && !self.gpu_loss_failed() && let Some(w) = &self.win {
                w.request_redraw();
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            #[cfg(target_os = "windows")]
            self.sync_os_system_dark();
            self.apply_window_color_scheme();
            self.native_handle.send(|_| crate::window::WakeEvent::AppColorScheme);
        }
    }

    #[doc(hidden)] pub fn report_click_through_unavailable(&self, error: &dyn std::fmt::Display) {
        let key = self.native_handle.key();
        eprintln!("click-through unavailable for {key}: {error}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
            Some(key),
            format!("click-through unavailable: {error}"),
        );
    }

    /// Keeps an adopted macOS non-activating panel's `PointerState` input mode aligned with the
    /// window's current hit-test state so `Panel::show` does not undo `click_through(true)`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn sync_macos_panel_input(&self) {
        let Some(panel) = self.win.as_ref().and_then(|w| w.native.panel.as_ref()) else { return };
        let click_through = self.native_handle.resolve_click_through(self.options.click_through);
        let hittest = self.native_handle.accepts_pointer_hittest_now(click_through);
        panel.set_input(crate::window::spec::options::adopted_panel_input(hittest));
    }

    #[doc(hidden)] pub fn set_click_through(&mut self, click_through: bool) {
        let Some(w) = &self.win else {
            self.options.click_through = self.native_handle.resolve_click_through(click_through);
            return;
        };
        match self.native_handle.sync_click_through_to_window(&w.window, click_through) {
            Ok(applied) => self.options.click_through = applied,
            Err(error) => {
                self.options.click_through = self.native_handle.resolve_click_through(click_through);
                self.report_click_through_unavailable(&error);
            }
        }
        #[cfg(target_os = "macos")]
        self.sync_macos_panel_input();
    }

    #[doc(hidden)] pub fn set_collection_behavior(&mut self, behavior: Option<usize>) {
        #[cfg(target_os = "macos")]
        {
            let target = self.native_handle.collection_behavior_override().unwrap_or(behavior);
            self.macos_window.collection_behavior = target;
            let Some(w) = &self.win else { return };
            if let Some(panel) = &w.native.panel {
                crate::platform::macos::collection_behavior::apply_panel(
                    panel,
                    self.macos_window.panel_collection_behavior(),
                );
            } else {
                crate::platform::macos::collection_behavior::apply_window(&w.window, target);
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = behavior;
    }
}
