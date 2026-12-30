use crate::OverlayPlacement;

use super::{DEFAULT_MAX_PHYS_DIM, layout_limits, resolve_content_size, size_changed};
#[cfg(target_os = "windows")]
use super::target_area_px_with_policy;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use super::{WaylandContentResize, plan_wayland_content_resize};

impl crate::overlay::OverlayCore {
    /// Resolves `(display_bounds_points, backing_scale)` for the overlay's target display.
    ///
    /// On Windows, edge placements (`None` and `OverlayPlacement::Edge`) use `rcWork`
    /// (`Display::work_area`), whereas `OverlayPlacement::Rect` and `OverlayPlacement::FullScreen`
    /// use full display bounds to match `overlay::placement::position_in`. Other platforms use
    /// full display bounds for all placements.
    #[doc(hidden)] pub fn target_metrics(
        &self,
        event_loop: &winit::event_loop::ActiveEventLoop,
    ) -> (Option<(f32, f32)>, f32) {
        #[cfg(target_os = "macos")]
        {
            let target_scale = (!self.presence.shown() && self.position_owner.is_managed())
                .then(|| {
                    let prev = self.panel.as_ref().and_then(|p| p.pinned_or_panel_screen());
                    crate::platform::macos::geometry::overlay_screen_scale_on(&self.options, prev)
                })
                .flatten();
            let scale = target_scale
                .or(self.pending_scale)
                .or_else(|| self.live_window().map(|w| crate::window::backing_scale(w)))
                .or_else(|| {
                    crate::overlay::placement::monitor(event_loop, &self.options.display)
                        .map(|m| m.scale_factor() as f32)
                })
                .unwrap_or(1.0);
            let area = self
                .panel
                .as_ref()
                .and_then(|p| p.screen_area(self.at, &self.options))
                .or_else(|| crate::platform::macos::overlay_screen_area(&self.options))
                .or_else(|| {
                    crate::overlay::placement::monitor(event_loop, &self.options.display).map(|m| {
                        let l = m.size().to_logical::<f32>(m.scale_factor());
                        (l.width, l.height)
                    })
                });
            (area, scale.max(0.5))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let prefer_target = !self.presence.shown() && self.position_owner.is_managed();
            let monitor = self
                .pinned_monitor
                .as_ref()
                .and_then(|p| event_loop.available_monitors().find(|m| crate::overlay::options::same_monitor(m, p)))
                .or_else(|| {
                    if prefer_target {
                        crate::overlay::placement::monitor(event_loop, &self.options.display)
                    } else {
                        self.live_window().and_then(|w| w.current_monitor())
                    }
                })
                .or_else(|| crate::overlay::placement::monitor(event_loop, &self.options.display));
            let scale = prefer_target
                .then(|| monitor.as_ref().map(|m| m.scale_factor() as f32))
                .flatten()
                .or(self.pending_scale)
                .or_else(|| self.live_window().map(|w| crate::window::backing_scale(w)))
                .or_else(|| self.live_scale())
                .or_else(|| monitor.as_ref().map(|m| m.scale_factor() as f32))
                .unwrap_or(1.0);
            let area = monitor.map(|m| {
                #[cfg(target_os = "windows")]
                {
                    let s = m.scale_factor() as f32;
                    let px = target_area_px_with_policy(
                        self.options.placement,
                        self.pointer_edge,
                        (m.size().width, m.size().height),
                        crate::platform::win32::work_area(&m).map(|(_, size)| size),
                    );
                    (px.0 as f32 / s, px.1 as f32 / s)
                }
                #[cfg(not(target_os = "windows"))]
                crate::overlay::placement::monitor_logical_area(event_loop, &m)
            });
            (area, scale.max(0.5))
        }
    }

    #[doc(hidden)] pub fn max_phys_dim(&self) -> u32 {
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() || (self.requested_renderer.is_cpu() && !self.cpu_layered_failed) {
            return crate::platform::win32::layered::MAX_LAYERED_DIM;
        }
        self.gpu
            .as_ref()
            .map_or(DEFAULT_MAX_PHYS_DIM, |g| g.device.limits().max_texture_dimension_2d)
    }

    /// Non-committing pre-show / prewarm measurement at the target monitor's scale, work area,
    /// bounds, and planned `RendererKind`. Updates `self.canvas_size` and `self.at.size`.
    #[doc(hidden)] pub fn fit_for_show_in(
        &mut self,
        app: &mut dyn crate::overlay::OverlayApp,
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
    ) {
        self.fit_for_show_with_live(app, event_loop, self.has_live_wayland_layer_surface());
    }

    #[doc(hidden)] pub fn fit_for_show_with_live(
        &mut self,
        app: &mut dyn crate::overlay::OverlayApp,
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
        use_live_stretched_axis: bool,
    ) {
        let effective = self.effective_sizing_config();
        if effective.mode.is_fixed() {
            self.sync_runtime_sizing(app.rt_mut());
            return;
        }
        let (work_area, scale) = match event_loop {
            Some(el) => {
                let (area, scale) = self.target_metrics(el);
                if area.is_some() { self.last_work_area = area; }
                (self.last_work_area, scale)
            }
            None => (self.last_work_area, self.effective_scale(app.rt())),
        };
        #[cfg(target_os = "windows")]
        let cpu_failed = self.cpu_layered_failed;
        #[cfg(not(target_os = "windows"))]
        let cpu_failed = false;
        let requested = if cfg!(feature = "cpu-boot") {
            self.requested_renderer
        } else {
            crate::RendererKind::Gpu
        };
        let planned_kind = crate::overlay::cpu::select_overlay_backend(
            crate::overlay::cpu::OverlayTarget::current(),
            requested,
            app.has_compositor(),
            cpu_failed,
        )
        .renderer_kind();
        let max_phys = self.max_phys_dim();
        let limits = layout_limits(effective, work_area, scale, max_phys);
        let stretched = self.compositor_sized_axes();
        let base = match self.options.placement {
            Some(OverlayPlacement::Rect { width, height, .. }) => (width.max(1.0), height.max(1.0)),
            _ => {
                let insets = crate::overlay::wayland_layer::span_insets_for_placement(
                    self.at,
                    self.options.placement,
                    self.wayland_layer.span_insets,
                );
                crate::overlay::wayland_layer::stretched_base_size(
                    stretched,
                    self.canvas_size,
                    use_live_stretched_axis.then_some(self.at.size),
                    work_area,
                    insets,
                )
            }
        };
        let mode_changed = {
            let rt = app.rt_mut();
            let changed = rt.host.content_sizing != effective.mode;
            rt.set_renderer_kind(planned_kind);
            rt.host.content_sizing = effective.mode;
            rt.host.content_limits = limits;
            if rt.window_viewport() != base || (rt.window_scale() - scale).abs() > f32::EPSILON {
                rt.set_viewport(base, scale);
            }
            changed
        };
        let fitted = if mode_changed || app.rt().stats.commits == 0 || app.rt().stale() {
            let raw = app.measure_content();
            resolve_content_size(effective, self.options.placement, base, raw, work_area, scale, max_phys)
        } else {
            let current = (if stretched.width { base.0 } else { self.canvas_size.0 }, if stretched.height { base.1 } else { self.canvas_size.1 });
            resolve_content_size(effective, self.options.placement, base, current, work_area, scale, max_phys)
        };
        self.record_client_size(fitted);
        self.at.size = fitted;
        app.rt_mut().set_viewport(fitted, scale);
    }

    /// Checks right after a runtime step whether a live content-sized overlay needs a
    /// same-frame resize before painting and presenting.
    #[doc(hidden)] pub fn take_live_fit_resize(&mut self, rt: &mut crate::runtime::RuntimeCore) -> Option<(f32, f32)> {
        let effective = self.effective_sizing_config();
        if effective.mode.is_fixed() {
            rt.host.overlay_fit.take();
            return None;
        }
        let raw = rt.host.overlay_fit.take()?;
        let scale = self.live_scale().unwrap_or_else(|| rt.window_scale());
        let next = resolve_content_size(
            effective,
            self.options.placement,
            self.at.size,
            raw,
            self.last_work_area,
            scale,
            self.max_phys_dim(),
        );
        self.record_client_size(next);
        size_changed(self.at.size, next, scale).then_some(next)
    }

    /// Same-frame content resize on a live GPU overlay (after the old drawable is dropped and
    /// before acquiring the replacement drawable).
    #[doc(hidden)] pub fn apply_content_resize_gpu(
        &mut self,
        app: &mut dyn crate::overlay::OverlayApp,
        #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_variables))]
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
        next: (f32, f32),
    ) -> bool {
        self.at.size = next;
        self.record_client_size(next);
        let Some(live) = self.surface.live_mut() else { return false };
        let scale = live.scale;
        match &mut live.backing {
            crate::overlay::Backing::Window(window) => {
                #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_variables))]
                let window = window.clone();
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel {
                    if self.position_owner.is_managed() {
                        panel.place_sized_live(self.at, &self.options, self.sizing.mode, self.pointer_edge);
                    } else {
                        panel.resize(self.at.size);
                    }
                    self.sync_origin(app.rt_mut(), &window);
                } else {
                    let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                    if let Some(el) = event_loop && self.position_owner.is_managed() {
                        self.place_window(app.rt_mut(), el, &window);
                    } else {
                        self.sync_origin(app.rt_mut(), &window);
                    }
                }
                #[cfg(target_os = "windows")]
                {
                    let phys = crate::overlay::surface::overlay_rescale_size(next, scale, self.max_phys_dim());
                    if let Some(el) = event_loop && self.position_owner.is_managed() {
                        if let Some((pos, mon)) = crate::overlay::placement::position_for_live_window(
                            el,
                            &window,
                            self.at,
                            &self.options,
                            self.follow_pointer_sample(),
                            self.pointer_edge,
                            self.pinned_monitor.as_ref(),
                        ) {
                            self.pinned_monitor = Some(mon);
                            crate::platform::win32::set_window_rect(&window, (pos.x, pos.y), phys);
                            self.origin = Some(pos);
                            self.sync_origin(app.rt_mut(), &window);
                        } else {
                            let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                            self.sync_origin(app.rt_mut(), &window);
                        }
                    } else {
                        let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                        self.sync_origin(app.rt_mut(), &window);
                    }
                    if let Some(native) = &self.native { native.update_geometry(); }
                }
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                {
                    let _size = window.request_inner_size(winit::dpi::LogicalSize::new(next.0 as f64, next.1 as f64));
                    if let Some(el) = event_loop && self.position_owner.is_managed() {
                        self.place_window(app.rt_mut(), el, &window);
                    } else {
                        self.sync_origin(app.rt_mut(), &window);
                        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                        if let Some(x11) = &self.x11 { x11.update_geometry(); }
                    }
                }
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            crate::overlay::Backing::Layer(_) => return false,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            crate::overlay::Backing::Xwayland(_) => {
                self.place_xwayland(app, event_loop);
                return self.surface.live().is_some();
            }
        }
        if let Some(live) = self.surface.live_mut() {
            live.scale = 0.0;
        }
        if let Some(gpu) = self.gpu.clone() {
            self.rescale(app, &gpu, scale);
        }
        self.surface.live().is_some()
    }

    /// Wayland layer-shell: sends only the size-configure request (keeping margins and scale
    /// staged for the post-configure buffer) without mutating `self.at.size`, and enters
    /// `PendingConfigure` so the previous frame stays on screen until `configure` arrives.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn wayland_request_content_resize(&mut self, next: (f32, f32)) -> WaylandContentResize {
        let Some(crate::overlay::Backing::Layer(layer)) = self.surface.live().map(|l| &l.backing) else {
            return WaylandContentResize::NotLayer;
        };
        if layer.is_session_lock() {
            return WaylandContentResize::Unchanged;
        }
        self.record_client_size(next);
        let (action, commit_target) = plan_wayland_content_resize(&mut self.wayland_resize, self.at.size, next);
        if let Some(target) = commit_target {
            if let Some(crate::overlay::Live { backing: crate::overlay::Backing::Layer(layer), .. }) = self.surface.live_mut() {
                layer.request_size_configure(crate::overlay::Placement { size: (target.0 as f32, target.1 as f32), ..self.at });
            }
            self.commit_live_layer_without_staged();
        }
        action
    }

    /// Same-frame content resize on a live Windows CPU layered overlay right after `frame::step`
    /// and before `paint_and_present`, so `UpdateLayeredWindowIndirect` atomically updates
    /// origin, size, and pixels in one Win32 call.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn apply_content_resize_cpu(
        &mut self,
        app: &mut dyn crate::overlay::OverlayApp,
        event_loop: Option<&winit::event_loop::ActiveEventLoop>,
        next: (f32, f32),
    ) {
        self.at.size = next;
        self.record_client_size(next);
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return };
        if let Some(el) = event_loop
            && self.position_owner.is_managed()
            && let Some((pos, mon)) = crate::overlay::placement::position_for_live_window(
                el,
                &window,
                self.at,
                &self.options,
                self.follow_pointer_sample(),
                self.pointer_edge,
                self.pinned_monitor.as_ref(),
            )
        {
            self.pinned_monitor = Some(mon);
            self.origin = Some(pos);
            let scale = self.cpu.as_ref().map_or(1.0, |c| c.scale);
            app.rt_mut().set_window_pixels(Some((pos.x, pos.y)));
            self.origin_moved(app.rt_mut(), (pos.x as f32 / scale, pos.y as f32 / scale));
            self.publish_screen_origin((pos.x, pos.y), scale);
        }
        let scale = self.cpu.as_ref().map_or_else(|| crate::window::backing_scale(&window), |c| c.scale);
        if let Some(cpu) = self.cpu.as_mut() {
            cpu.size = crate::platform::win32::layered::bounded_layered_size(next, scale);
            cpu.engine.invalidate_full();
        }
        app.rt_mut().set_viewport(next, scale);
        if let Some(native) = &self.native { native.update_geometry(); }
    }
}
