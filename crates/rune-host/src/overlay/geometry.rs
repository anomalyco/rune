//! Live backing queries, window placement, origin synchronization, resize handling, and
//! pointer-display following for [`OverlayCore`].

use super::*;

/// Converts a physical-pixel origin delta `(now - before)` into logical points at `scale`,
/// subtracting in `f64` to avoid `i32` overflow on extreme coordinates.
#[inline]
#[doc(hidden)] pub fn pixel_delta_points(now: (i32, i32), before: (i32, i32), scale: f64) -> (f32, f32) {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let axis = |a: i32, b: i32| {
        ((f64::from(a) - f64::from(b)) / s).clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
    };
    (axis(now.0, before.0), axis(now.1, before.1))
}

impl OverlayCore {
    /// Moving the window under a still pointer (`place`, `set_placement`, a resize that keeps
    /// the far edge) keeps the runtime's pointer and a held drag in step, so a drag that moves
    /// its own overlay reports pointer travel. Hosts that place asynchronously catch up on the
    /// next pointer event.
    #[doc(hidden)] pub fn place_window(
        &mut self,
        rt: &mut RuntimeCore,
        event_loop: &ActiveEventLoop,
        window: &Window,
    ) {
        let placed = self.position_window(event_loop, window);
        // From the window itself: `window()` places it before it's live.
        #[cfg(not(target_os = "macos"))]
        if let Some(p) = placed {
            self.sync_origin_at(rt, window, (p.x, p.y));
        } else {
            self.sync_origin(rt, window);
        }
        #[cfg(target_os = "macos")]
        {
            let _ = placed;
            self.sync_origin(rt, window);
        }
        let origin = placed.or_else(|| window.outer_position().ok());
        let Some(origin) = origin else {
            return;
        };
        if let Some(before) = self.origin.replace(origin)
            && before != origin
            && self.options.input.resolved(self.interactive) != OverlayInput::None
        {
            let (dx, dy) = pixel_delta_points((origin.x, origin.y), (before.x, before.y), window.scale_factor());
            rt.window_moved(dx, dy);
        }
    }

    /// Places `window` according to managed placement rules, or only refreshes screen origin when
    /// the user moved the overlay via a window drag.
    #[doc(hidden)] pub fn place_or_sync_window(
        &mut self,
        rt: &mut RuntimeCore,
        event_loop: &ActiveEventLoop,
        window: &Window,
    ) {
        if self.position_owner.is_managed() {
            self.place_window(rt, event_loop, window);
        } else {
            self.sync_origin(rt, window);
        }
    }

    /// Tells the runtime where the overlay's content is on screen (see `El::on_screen_layout`).
    /// On non-macOS hosts queries `window.inner_position()` at most once so X11 moves never
    /// issue triple `XTranslateCoordinates` round trips.
    #[doc(hidden)] pub fn sync_origin(&mut self, rt: &mut RuntimeCore, window: &Window) {
        #[cfg(target_os = "macos")]
        {
            rt.set_window_pixels(window.inner_position().ok().map(|p| (p.x, p.y)));
            if let Some(origin) = crate::window::screen_origin(window) {
                self.origin_moved(rt, origin);
            }
            self.publish_screen_transform(rt);
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Ok(p) = window.inner_position() {
                self.sync_origin_at(rt, window, (p.x, p.y));
            } else {
                rt.set_window_pixels(None);
                self.clear_screen_transform();
            }
        }
    }

    /// Synchronizes runtime pixel/logical origin and `screen_transform` from an already-known
    /// physical window origin `pos` (undecorated overlays have outer == inner position), avoiding
    /// synchronous X11 `XTranslateCoordinates` round trips.
    #[cfg(not(target_os = "macos"))]
    #[doc(hidden)] pub fn sync_origin_at(
        &mut self,
        rt: &mut RuntimeCore,
        window: &Window,
        pos: (i32, i32),
    ) {
        rt.set_window_pixels(Some(pos));
        let origin = crate::window::screen_origin_for(window, pos);
        self.origin_moved(rt, origin);
        let scale = self
            .live_scale()
            .unwrap_or_else(|| crate::window::backing_scale(window));
        self.publish_screen_origin(pos, scale);
    }

    /// The overlay's live winit window, on either the GPU or Windows CPU layered path.
    #[doc(hidden)] pub fn live_window(&self) -> Option<&Arc<Window>> {
        if let Some(window) = self.surface.live().and_then(|l| l.backing.window()) {
            return Some(window);
        }
        #[cfg(target_os = "windows")]
        if let Some(cpu) = &self.cpu {
            return Some(&cpu.window);
        }
        None
    }

    /// The overlay's live backing scale, on either the GPU or Windows CPU layered path.
    #[doc(hidden)] pub fn live_scale(&self) -> Option<f32> {
        if let Some(live) = self.surface.live() {
            return Some(live.scale);
        }
        #[cfg(target_os = "windows")]
        if let Some(cpu) = &self.cpu {
            return Some(cpu.scale);
        }
        None
    }

    /// Whether this overlay currently has a live configured Wayland `zwlr_layer_surface_v1`.
    #[doc(hidden)] pub fn has_live_wayland_layer_surface(&self) -> bool {
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        return matches!(
            self.surface.live().map(|l| &l.backing),
            Some(Backing::Layer(_))
        );
        #[cfg(not(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        )))]
        false
    }

    /// The overlay's Wayland `LayerSurface`, whether already configured (`Live`) or awaiting its
    /// initial `configure` (`PendingLayer`).
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub fn active_layer(
        &self,
    ) -> Option<&crate::platform::layer_shell::LayerSurface> {
        match self.surface.live() {
            Some(Live {
                backing: Backing::Layer(layer),
                ..
            }) => Some(layer),
            _ => self.pending_layer.layer(),
        }
    }

    /// Mutable reference to the overlay's live or configuring Wayland `LayerSurface`.
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub fn active_layer_mut(
        &mut self,
    ) -> Option<&mut crate::platform::layer_shell::LayerSurface> {
        match self.surface.live_mut() {
            Some(Live {
                backing: Backing::Layer(layer),
                ..
            }) => Some(layer),
            _ => self.pending_layer.layer_mut(),
        }
    }

    /// Whether the overlay currently holds a live surface (GPU or Windows CPU layered).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub fn is_live(&self) -> bool {
        if self.surface.live().is_some() {
            return true;
        }
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() {
            return true;
        }
        false
    }

    #[doc(hidden)] pub fn sync_live_origin(&mut self, rt: &mut RuntimeCore) {
        let Some(window) = self.live_window().cloned() else {
            return;
        };
        self.sync_origin(rt, &window);
    }

    #[cfg(not(target_os = "macos"))]
    #[doc(hidden)] pub fn sync_live_origin_at(
        &mut self,
        rt: &mut RuntimeCore,
        pos: (i32, i32),
    ) {
        let Some(window) = self.live_window().cloned() else {
            return;
        };
        self.sync_origin_at(rt, &window, pos);
    }

    /// Hidden too, the moved rects wait in the queue and mark the overlay dirty, so a retained
    /// reveal steps once (`refresh_for_reveal_at`) and delivers them; only a drawing overlay
    /// turns the loop for them now.
    #[doc(hidden)] pub fn origin_moved(&mut self, rt: &mut RuntimeCore, origin: (f32, f32)) {
        if !rt.set_window_origin(origin) {
            return;
        }
        self.dirty = true;
        if self.presence.drawing() {
            self.idle = false;
        }
    }

    /// Advances `position_owner` and refreshes native pointer monitors whenever ownership changes.
    #[doc(hidden)] pub fn step_position_owner(&mut self, event: input::PositionEvent) {
        let before = self.position_owner;
        self.position_owner.step(event);
        if self.position_owner != before {
            self.sync_native_follow();
        }
    }

    /// Synchronizes native global pointer monitors with the current `OverlayOptions` and
    /// `PositionOwner`. While user-dragged (`PositionOwner::User`), continuous tracking pauses
    /// until an explicit placement or `refollow_pointer` request restores `Managed` ownership.
    #[doc(hidden)] pub fn sync_native_follow(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let mode = if self.position_owner.is_managed() {
            crate::input::pointer_observer::FollowMode::from_options(&self.options)
        } else {
            crate::input::pointer_observer::FollowMode::None
        };
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            let track = crate::platform::macos::FollowTrack::from_options(
                &self.options,
                self.pointer_edge,
                self.position_owner.is_managed(),
            );
            panel.set_follow_mode(mode, track);
        }
        #[cfg(target_os = "windows")]
        if let Some(native) = &mut self.native {
            native.set_follow_mode(mode);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.set_follow_mode(mode);
        }
    }

    /// Clears the display pinned for `follow_pointer == false` pointer tracking so the next
    /// placement or show resolves a fresh display.
    #[doc(hidden)] pub fn clear_pinned_display(&mut self) {
        #[cfg(not(target_os = "macos"))]
        {
            self.pinned_monitor = None;
        }
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            panel.clear_pinned_screen();
        }
    }

    /// Cached desktop pointer sample for live `FollowPointer` resizes/repositions; always `None`
    /// for `AtPointer` so one-shot placement reads the fresh current pointer.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    #[doc(hidden)] pub fn follow_pointer_sample(&self) -> Option<(i32, i32)> {
        self.options
            .placement
            .is_some_and(OverlayPlacement::is_follow_pointer)
            .then_some(self.last_pointer)
            .flatten()
    }

    fn position_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: &Window,
    ) -> Option<winit::dpi::PhysicalPosition<i32>> {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            if self.presence.shown() {
                panel.place_sized_live(self.at, &self.options, self.sizing.mode, self.pointer_edge);
            } else {
                panel.place_sized(self.at, &self.options, self.sizing.mode, self.pointer_edge);
            }
            return None;
        }
        #[cfg(not(target_os = "macos"))]
        let (pos, mon) = {
            let sampled = self.follow_pointer_sample();
            if self.presence.shown() {
                placement::position_for_live_window(
                    event_loop,
                    window,
                    self.at,
                    &self.options,
                    sampled,
                    self.pointer_edge,
                    self.pinned_monitor.as_ref(),
                )
            } else {
                placement::position_with_pointer_resolved(
                    event_loop,
                    self.at,
                    &self.options,
                    sampled,
                    self.pointer_edge,
                )
            }
            .unzip()
        };
        #[cfg(not(target_os = "macos"))]
        if let Some(mon) = mon {
            self.pinned_monitor = Some(mon);
        }
        #[cfg(target_os = "macos")]
        let pos = placement::position_with_pointer(
            event_loop,
            self.at,
            &self.options,
            self.follow_pointer_sample(),
            self.pointer_edge,
        );
        if let Some(p) = pos {
            window.set_outer_position(p);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.update_geometry();
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        if crate::window::is_wayland(event_loop) {
            return None;
        }
        pos
    }

    /// Puts the window on screen without focusing it or activating the app.
    #[doc(hidden)] pub fn show_window(
        &mut self,
        app: &mut dyn OverlayApp,
        window: &Window,
        fade: Duration,
    ) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            let _ = app;
            panel.show(fade);
            return;
        }
        let _ = fade;
        #[cfg(target_os = "windows")]
        {
            let _ = window;
            if let Some(native) = &mut self.native {
                match native.show() {
                    Ok(()) => {
                        let recovered = crate::sync::lock_unpoisoned(&self.shared.failure)
                            .take()
                            .is_some();
                        if recovered {
                            self.set_availability_notify(app, Availability::Available);
                        }
                    }
                    Err(error) => self.fail(app, error),
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
            window.set_visible(true);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.show(self.options.level);
        }
    }

    #[doc(hidden)] pub fn resized(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
    ) {
        self.release_frame_hold();
        #[cfg(target_os = "windows")]
        if self.cpu.is_some() {
            self.resized_cpu(app, event_loop);
            return;
        }
        // A Wayland layer surface waiting for its initial configure updates placement and
        // commits without a GPU surface; its GPU surface is created once configured.
        if self.has_pending_layer() {
            self.resize_pending_layer();
            return;
        }
        // A parked window takes the size now; its surface is made at it.
        if let Some(Backing::Window(w)) = self.surface.parked() {
            let w = w.clone();
            let _size = w.request_inner_size(LogicalSize::new(
                self.at.size.0 as f64,
                self.at.size.1 as f64,
            ));
            self.place_or_sync_window(app.rt_mut(), event_loop, &w);
            return;
        }
        let Some(live) = self.surface.live_mut() else {
            return;
        };
        match &mut live.backing {
            Backing::Window(w) => {
                let _size = w.request_inner_size(LogicalSize::new(
                    self.at.size.0 as f64,
                    self.at.size.1 as f64,
                ));
            }
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            Backing::Layer(layer) => {
                self.wayland_resize.step(sizing::WaylandResizeEvent::Reset);
                layer.place(self.at);
                self.dirty = true;
            }
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            Backing::Xwayland(_) => {
                self.place_xwayland(app, Some(event_loop));
                return;
            }
        }
        if let Some(gpu) = self.gpu.clone()
            && let Some(live) = self.surface.live_mut()
        {
            let scale = live.scale;
            live.scale = 0.0;
            self.rescale(app, &gpu, scale);
        }
        if let Some(Backing::Window(w)) = self.surface.live().map(|l| &l.backing) {
            let w = w.clone();
            if self.position_owner.is_managed() {
                self.place_window(app.rt_mut(), event_loop, &w);
            } else {
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel {
                    panel.resize(self.at.size);
                }
                self.sync_origin(app.rt_mut(), &w);
            }
            if let Some(gpu) = self.gpu.clone() {
                self.rescale(app, &gpu, crate::window::backing_scale(&w));
            }
        }
    }

    #[doc(hidden)] pub fn resolve_size(&mut self, event_loop: &ActiveEventLoop) {
        let mode = self.effective_sizing_mode();
        let stretched = self.compositor_sized_axes();
        let at = Placement {
            size: self.canvas_size,
            ..self.at
        };
        #[cfg(target_os = "macos")]
        if mode.is_fixed()
            && !stretched.any()
            && let Some(rect) = self.panel.as_ref().map_or_else(
                || crate::platform::macos::overlay_rect(at, &self.options),
                |panel| panel.rect(at, &self.options),
            )
        {
            self.at.size = (rect.size.width as f32, rect.size.height as f32);
            return;
        }
        if let Some(monitor) = monitor(event_loop, &self.options.display) {
            let area = if matches!(self.options.placement, Some(OverlayPlacement::FullScreen))
                || stretched.any()
            {
                placement::monitor_logical_area(event_loop, &monitor)
            } else {
                let logical = monitor.size().to_logical::<f32>(monitor.scale_factor());
                (logical.width, logical.height)
            };
            let rect = sizing::local_rect_for(at, self.options.placement, area, mode);
            let mut next = (rect[2], rect[3]);
            if stretched.any()
                && !matches!(self.options.placement, Some(OverlayPlacement::FullScreen))
            {
                let insets = wayland_layer::span_insets_for_placement(
                    self.at,
                    self.options.placement,
                    self.wayland_layer.span_insets,
                );
                let live_size = self
                    .has_live_wayland_layer_surface()
                    .then_some(self.at.size);
                let base = wayland_layer::stretched_base_size(
                    stretched,
                    next,
                    live_size,
                    Some(area),
                    insets,
                );
                if stretched.width {
                    next.0 = base.0;
                }
                if stretched.height {
                    next.1 = base.1;
                }
            }
            self.at.size = next;
        }
    }

    #[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)] pub fn follow_pointer(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        point: (i32, i32),
    ) {
        if !self.position_owner.is_managed() {
            return;
        }
        self.last_pointer = Some(point);
        let migrated = self.options.follow_pointer
            && self.move_to_pointer_display(app, event_loop, point);
        if !migrated
            && self
                .options
                .placement
                .is_some_and(OverlayPlacement::is_follow_pointer)
        {
            self.reposition_at_pointer(app, event_loop, point);
        }
    }

    /// Repositions a `FollowPointer` overlay within its resolved display without marking the
    /// view dirty or triggering a rebuild/draw when `OverlayInput::None` and no screen-layout
    /// watchers exist.
    #[cfg(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)] pub fn reposition_at_pointer(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        point: (i32, i32),
    ) {
        if !self.position_owner.is_managed() {
            return;
        }
        self.last_pointer = Some(point);
        let Some(window) = self.live_window().cloned() else {
            return;
        };
        let Some((pos, mon)) = placement::position_for_live_window(
            event_loop,
            &window,
            self.at,
            &self.options,
            Some(point),
            self.pointer_edge,
            self.pinned_monitor.as_ref(),
        ) else {
            return;
        };
        self.pinned_monitor = Some(mon);
        if self.origin == Some(pos) {
            return;
        }
        window.set_outer_position(pos);
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(x11) = &self.x11 {
            x11.update_geometry();
        }
        self.sync_origin_at(app.rt_mut(), &window, (pos.x, pos.y));
        if let Some(before) = self.origin.replace(pos)
            && before != pos
            && self.options.input.resolved(self.interactive) != OverlayInput::None
        {
            let (dx, dy) = pixel_delta_points((pos.x, pos.y), (before.x, before.y), window.scale_factor());
            app.rt_mut().window_moved(dx, dy);
        }
    }

    /// The display containing `point` when a window-backed `UnderPointer` overlay isn't on it.
    fn pointer_display_away(
        &self,
        event_loop: &ActiveEventLoop,
        point: (i32, i32),
    ) -> Option<winit::monitor::MonitorHandle> {
        if self.options.display != DisplayTarget::UnderPointer {
            return None;
        }
        let window = self.live_window()?;
        event_loop
            .available_monitors()
            .find(|m| {
                let (p, s) = (m.position(), m.size());
                point.0 >= p.x
                    && point.1 >= p.y
                    && i64::from(point.0) < i64::from(p.x) + i64::from(s.width)
                    && i64::from(point.1) < i64::from(p.y) + i64::from(s.height)
            })
            .filter(|target| !window.current_monitor().as_ref().is_some_and(|cur| crate::overlay::options::same_monitor(cur, target)))
    }

    /// `refollow_pointer`'s check: the overlay moves once two checks in a row find the pointer
    /// on the same other display, so a pointer crossing back and forth over a display's edge
    /// doesn't flip it between them.
    #[doc(hidden)] pub fn refollow(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        point: (i32, i32),
    ) {
        let away = self.pointer_display_away(event_loop, point);
        if let Some(ref target) = away && self.refollow_away.as_ref().is_some_and(|prev| crate::overlay::options::same_monitor(prev, target)) {
            self.refollow_away = None;
            self.move_to_pointer_display(app, event_loop, point);
        } else {
            self.refollow_away = away;
        }
    }

    fn move_to_pointer_display(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        point: (i32, i32),
    ) -> bool {
        let Some(target) = self.pointer_display_away(event_loop, point) else {
            return false;
        };
        let target_scale = target.scale_factor() as f32;
        let same_scale = self
            .live_scale()
            .is_some_and(|s| (s - target_scale).abs() <= f32::EPSILON);
        self.last_pointer = Some(point);
        self.clear_pinned_display();
        let old_size = self.at.size;
        // Pin the sampled target across size and position resolution, then resume following.
        self.options.display = DisplayTarget::Id(crate::DisplayId::from_monitor(
            target,
            crate::window::is_wayland(event_loop),
        ));
        self.resolve_size(event_loop);
        if self.at.size != old_size || !same_scale {
            self.resized(app, event_loop);
        } else if let Some(window) = self.live_window().cloned() {
            self.place_window(app.rt_mut(), event_loop, &window);
            if let Some(gpu) = self.gpu.clone() {
                self.rescale(app, &gpu, crate::window::backing_scale(&window));
            }
            #[cfg(target_os = "windows")]
            if self.has_cpu() {
                self.rescale_cpu(app, crate::window::backing_scale(&window));
            }
        }
        self.options.display = DisplayTarget::UnderPointer;
        true
    }

    /// Re-applies physical size, placement, and backing scale for a visible Windows overlay after a
    /// display topology or scaling change. Windows can leave an idle overlay's `GetDpiForWindow`
    /// stale until its physical geometry changes, so size from the target monitor's current scale
    /// factor rather than the window's stale logical-to-physical conversion.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn sync_windows_display_change(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
    ) {
        if !self.presence.shown() {
            return;
        }
        let Some(window) = self.live_window().cloned() else {
            return;
        };
        let monitor = self
            .pinned_monitor
            .as_ref()
            .and_then(|p| event_loop.available_monitors().find(|m| crate::overlay::options::same_monitor(m, p)))
            .or_else(|| window.current_monitor())
            .or_else(|| placement::monitor(event_loop, &self.options.display));
        if self.pinned_monitor.is_some()
            && let Some(ref m) = monitor
        {
            self.pinned_monitor = Some(m.clone());
        }
        let target_scale = monitor
            .as_ref()
            .map(|m| m.scale_factor() as f32)
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or_else(|| crate::window::backing_scale(&window));
        let old_size = self.at.size;
        if self.sizing.mode.fits_any() {
            let (area, _) = self.target_metrics(event_loop);
            if area.is_some() {
                self.last_work_area = area;
            }
        }
        self.resolve_size(event_loop);
        let phys_w = (f64::from(self.at.size.0) * f64::from(target_scale)).round().max(1.0) as u32;
        let phys_h = (f64::from(self.at.size.1) * f64::from(target_scale)).round().max(1.0) as u32;
        let cur_inner = window.inner_size();
        let scale_changed = self
            .live_scale()
            .is_none_or(|s| (s - target_scale).abs() > f32::EPSILON);
        let size_changed =
            self.at.size != old_size || cur_inner.width != phys_w || cur_inner.height != phys_h;
        if size_changed || scale_changed {
            self.release_frame_hold();
            let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(phys_w, phys_h));
        }
        let prev_origin = self.origin;
        self.place_or_sync_window(app.rt_mut(), event_loop, &window);
        if self.has_cpu() {
            self.rescale_cpu(app, target_scale);
        } else if let Some(gpu) = self.gpu.clone() {
            self.rescale(app, &gpu, target_scale);
        }
        if size_changed || scale_changed || self.origin != prev_origin {
            self.dirty = true;
            window.request_redraw();
        }
    }
}
