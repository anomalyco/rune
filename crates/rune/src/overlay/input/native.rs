//! An overlay's native pointer, cursor, window-drag and surface input: what a press, move or
//! layer-shell event does to the native window and its input regions.

use super::*;
use crate::window::DriverBridge;

impl OverlayCore {
    /// Whether the native window follows the pointer (a macOS panel, a Windows or X11 window).
    pub(in crate::overlay) fn set_native_follow_pointer(&mut self, follow: bool) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_follow_pointer(follow); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &mut self.native { native.set_follow_pointer(follow); }
        #[cfg(x11)]
        if let Some(x11) = &self.x11 { x11.set_follow_pointer(follow); }
        #[cfg(not(any(target_os = "macos", target_os = "windows", x11)))]
        let _ = follow;
    }

    /// Asks the native window for key focus, on the platform that hands it one.
    pub(in crate::overlay) fn request_native_keys(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.request_keys(); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { native.request_keys(); }
        #[cfg(x11)]
        if let Some(x11) = &self.x11 { x11.request_keys(); }
    }

    /// Publishes the native window's global pointer for the outside-area hit test.
    pub(in crate::overlay) fn publish_native_pointer(&self) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { crate::sync::lock_unpoisoned(&self.shared.native).1.global_pointer = panel.global_pointer(); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { crate::sync::lock_unpoisoned(&self.shared.native).1.global_pointer = native.global_pointer(); }
        #[cfg(x11)]
        if let Some(x11) = &self.x11 { crate::sync::lock_unpoisoned(&self.shared.native).1.global_pointer = x11.global_pointer(); }
    }

    /// Sets the native level a macOS panel floats at.
    pub(in crate::overlay) fn set_native_level(&mut self, level: isize) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_level(level); }
        #[cfg(not(target_os = "macos"))]
        let _ = level;
    }

    /// The OS move loop or a captured press consumed the release: let go of native capture now,
    /// rather than after a missed-release grace.
    pub(in crate::overlay) fn native_pointer_released(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.pointer_released(); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { native.pointer_released(); }
    }

    /// Re-reads the native window's geometry after a move, resize or scale change.
    pub(in crate::overlay) fn update_native_geometry(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { native.update_geometry(); }
        #[cfg(x11)]
        if let Some(x11) = &self.x11 { x11.update_geometry(); }
    }

    /// Tells the native window which input regions take clicks.
    pub(in crate::overlay) fn set_native_input(&mut self, input: OverlayInput) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_input(input); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &mut self.native { native.set_input(input); }
        #[cfg(x11)]
        if let Some(x11) = &mut self.x11 { x11.set_input(input); }
        #[cfg(not(any(target_os = "macos", target_os = "windows", x11)))]
        let _ = input;
    }

    /// The runtime's cursor while the pointer is over a hit area of a shown overlay that takes
    /// input; the arrow once when it leaves, so `Cursor::Hidden` never outlives the overlay or
    /// the hover, and a click-through area leaves the cursor to the window under it. A Wayland
    /// layer overlay sets it through cursor-shape-v1; without that, the pointer keeps the cursor
    /// it arrived with.
    pub(in crate::overlay) fn apply_cursor(&mut self, rt: &RuntimeCore) {
        if self.pointer_owner.is_injected() { return; }
        let input = self.options.input.resolved(self.interactive);
        let over = rt.pointer().is_some_and(|(x, y)| {
            x >= 0.0 && y >= 0.0 && x < self.at.size.0 && y < self.at.size.1
                && (input != OverlayInput::Regions || rt.pointer_captured()
                    || rt.hit_regions().iter().any(|r| crate::overlay::options::contains(*r, x, y)))
        });
        let active = self.presence.shown() && input != OverlayInput::None && over;
        let want = rt.cursor();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut() {
            layer.set_cursor(if active { want } else { crate::el::Cursor::Default });
            return;
        }
        let Some(window) = self.live_window().cloned() else { return };
        let Some(cursor) = &mut self.cursor else { return };
        cursor.apply(&window, want, active);
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_cursor(active.then_some(want)); }
    }

    #[cfg_attr(any(target_os = "ios", target_os = "android", wayland_only), allow(dead_code))]
    pub(in crate::overlay) fn observe_pointer(&mut self, app: &mut dyn OverlayApp, x: f32, y: f32) {
        if self.pointer_owner.step(pointer_inject::OwnershipEvent::Move(pointer_inject::InputSource::Native)).is_empty() {
            return;
        }
        if app.rt().pointer_captured() || (x >= 0.0 && y >= 0.0 && x < self.at.size.0 && y < self.at.size.1) {
            if app.observe_pointer(x, y) {
                self.mark_dirty();
            }
            self.begin_drag_out(app.rt_mut());
        } else if app.rt().pointer().is_some() {
            app.rt_mut().pointer_leave();
            self.mark_dirty();
        }
    }

    /// Starts the OS drag a pointer move asked for, before the move event returns.
    pub(in crate::overlay) fn begin_drag_out(&mut self, rt: &mut RuntimeCore) {
        let Some(start) = rt.take_drag_out() else { return };
        self.dirty = true;
        let source = match (self.surface.live(), &self.gpu, &self.renderer) {
            (Some(live), Some(gpu), Some(renderer)) => Some(crate::drag_out::SnapshotSource {
                gpu, renderer, size: (live.config.width, live.config.height), scale: live.scale,
            }),
            _ => None,
        };
        let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if matches!(self.surface.live().map(|l| &l.backing), Some(Backing::Layer(_))) {
            let image = crate::drag_out::capture_and_notify(&start.item, rt.clear_color(), start.rect, source);
            let (sink, path) = (rt.drag_end_sink(), start.path.clone());
            let done: Box<dyn FnOnce(crate::DragOutcome)> = Box::new(move |outcome| {
                sink.borrow_mut().push((path, outcome));
                if let Some(wake) = &wake { wake(); }
            });
            if let Some(Live { backing: Backing::Layer(layer), scale, .. }) = self.surface.live_mut() {
                layer.begin_drag(start, image, *scale, done);
            } else {
                done(crate::DragOutcome::Cancelled);
            }
            let _ = self.pointer_owner.step(pointer_inject::OwnershipEvent::Up {
                source: pointer_inject::InputSource::Native,
                button: crate::PointerButton::Primary,
            });
            self.apply_input(rt);
            self.apply_cursor(rt);
            return;
        }
        let Some(window) = self.live_window().cloned() else {
            rt.drag_end_sink().borrow_mut().push((start.path.clone(), crate::DragOutcome::Cancelled));
            return;
        };
        crate::drag_out::begin_from(&window, rt, start, source, move || {
            if let Some(wake) = &wake { wake(); }
        });
        // The system drag swallows the button release, so let go of capture now rather than after
        // a missed-release grace: the overlay turns click-through outside its regions (so drops
        // land on windows below), pointer ownership releases, and deferred input changes apply.
        self.native_pointer_released();
        let _ = self.pointer_owner.step(pointer_inject::OwnershipEvent::Up {
            source: pointer_inject::InputSource::Native,
            button: crate::PointerButton::Primary,
        });
        self.apply_input(rt);
        self.apply_cursor(rt);
    }

    /// Dispatches file-drop steps gathered from winit `HoveredFile` / `DroppedFile` events on a
    /// window-backed overlay, sampling the system pointer while a drag hovers over it.
    pub(in crate::overlay) fn flush_files(&mut self, app: &mut dyn OverlayApp) {
        let Some(window) = self.live_window().cloned() else {
            self.files = Default::default();
            return;
        };
        let rt = app.rt_mut();
        let zoom = rt.zoom();
        let steps = std::mem::take(&mut self.files.steps);
        let mut queued = self.files.dispatch_steps(
            rt,
            steps,
            |f| {
                let pointer = crate::input::drop_pointer::DropPointer::new();
                f.at = pointer.sample(&window, zoom);
                f.pointer = Some(pointer);
                f.at
            },
            |f| {
                let pointer = f.pointer.take().unwrap_or_else(crate::input::drop_pointer::DropPointer::new);
                pointer.sample(&window, zoom).or(f.at.take())
            },
        );
        if !queued && let Some(at) = self.files.pointer.as_ref().and_then(|p| p.sample(&window, zoom)) {
            self.files.at = Some(at);
            let now = crate::time::now();
            let _input = crate::input::time::scope(Some(now));
            queued = rt.drag_files_to(Some(at));
            if queued { crate::input::time::record_last(now); }
        }
        if queued {
            self.mark_dirty();
        }
    }

    /// Consumes a window-drag or titlebar double-click request from the press or touch just
    /// delivered. Window-backed overlays start the native move loop on `Drag`; Wayland
    /// layer-shell and XWayland overlays cannot be interactively dragged and ignore it.
    /// `DoubleClick` is ignored because overlays do not maximize or minimize.
    pub(in crate::overlay) fn take_titlebar_action(&mut self, app: &mut dyn OverlayApp) -> bool {
        let _ = app.rt_mut().take_resize_action();
        match app.rt_mut().take_titlebar_action() {
            Some(crate::TitlebarAction::Drag) => self.begin_window_drag(app),
            Some(crate::TitlebarAction::DoubleClick) | None => false,
        }
    }

    /// Starts the native window move loop for a window-backed overlay, clearing drag-out and
    /// native pointer capture because the OS move loop consumes mouse-up.
    fn begin_window_drag(&mut self, app: &mut dyn OverlayApp) -> bool {
        app.rt_mut().disarm_drag_out();
        #[cfg(test)]
        if self.test_window_backing && self.surface.live().is_none() {
            self.test_window_drags += 1;
            self.position_owner.step(PositionEvent::DragStarted);
            let rt = app.rt();
            self.apply_input(rt);
            self.apply_cursor(rt);
            self.dirty = true;
            return true;
        }
        let Some(window) = self.live_window().cloned() else {
            return false;
        };
        self.start_native_window_drag(app, &window);
        // The OS move loop consumes mouse-up, so release native pointer capture now rather than
        // waiting for a missed-release grace or leaving input regions stuck captured.
        self.native_pointer_released();
        let rt = app.rt();
        self.apply_input(rt);
        self.apply_cursor(rt);
        self.dirty = true;
        true
    }

    fn start_native_window_drag(&mut self, app: &mut dyn OverlayApp, window: &Arc<Window>) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            if panel.drag_window() {
                self.position_owner.step(PositionEvent::DragMoved);
                self.sync_live_origin(app.rt_mut());
                let scale = crate::window::backing_scale(window);
                if let Some(live) = self.surface.live()
                    && (scale - live.scale).abs() > f32::EPSILON
                    && let Some(gpu) = self.gpu.clone()
                {
                    self.rescale(app, &gpu, scale);
                }
            }
            return;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = app;
        if window.drag_window().is_ok() {
            self.position_owner.step(PositionEvent::DragStarted);
        }
    }

    /// A left press or release, at the panel's click point when it has one.
    pub(in crate::overlay) fn left_button(&mut self, app: &mut dyn OverlayApp, pressed: bool, point: Option<(f32, f32)>) {
        let ev = if pressed {
            pointer_inject::OwnershipEvent::Down { source: pointer_inject::InputSource::Native, button: crate::PointerButton::Primary }
        } else {
            pointer_inject::OwnershipEvent::Up { source: pointer_inject::InputSource::Native, button: crate::PointerButton::Primary }
        };
        if self.pointer_owner.step(ev).is_empty() { return; }
        self.dispatch_button(
            app,
            pointer_inject::InputSource::Native,
            crate::PointerButton::Primary,
            pressed,
            point,
            crate::window::map_mods(self.mods),
        );
    }

    /// winit reported the pointer at (x, y).
    pub(in crate::overlay) fn cursor_moved(&mut self, app: &mut dyn OverlayApp, x: f32, y: f32) {
        if self.pointer_owner.step(pointer_inject::OwnershipEvent::Move(pointer_inject::InputSource::Native)).is_empty() {
            return;
        }
        if app.observe_pointer(x, y) {
            self.mark_dirty();
        }
        self.take_titlebar_action(app);
        self.begin_drag_out(app.rt_mut());
    }

    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn native_pointer(&self) -> Option<Rc<crate::platform::macos::PointerState>> {
        self.panel.as_ref().map(|panel| panel.pointer_state())
    }

    /// A release lost before the click a position belongs to ends first, so the press that lost
    /// it never hears that position.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn before_position(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState) {
        let lost = pointer.take_lost_before_position();
        self.release_lost(app, lost);
    }

    /// winit reported a position on the panel. With the button known up, the held press can't
    /// start an OS drag: the session needs the button held, and this is the Up's own position or
    /// one from before it.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn native_moved(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState, x: f32, y: f32) {
        self.before_position(app, pointer);
        if pointer.button_up() { app.rt_mut().disarm_drag_out(); }
        self.cursor_moved(app, x, y);
    }

    /// winit dispatched a left press or release on the panel.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn native_left(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState, pressed: bool) {
        let (lost, point) = pointer.take_edge(pressed);
        self.left_edge(app, lost, pressed, point);
    }

    /// A turn's pointer work once the panel has sampled: the position to report, if any.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn turn_position(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState) -> Option<(f32, f32)> {
        self.before_position(app, pointer);
        pointer.take_position()
    }

    /// Ends the runtime's press if the panel lost its release: the runtime hears no drop.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn release_lost(&mut self, app: &mut dyn OverlayApp, lost: Option<(f32, f32)>) {
        if let Some((x, y)) = lost && app.rt().pointer_captured() {
            app.pointer_release_lost(x, y);
            self.dirty = true;
        }
    }

    /// A left press or release from the panel. A release it already gave up on lands first, so
    /// it can't end this press, and a late Up can't turn it into a drop.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn left_edge(&mut self, app: &mut dyn OverlayApp, lost: Option<(f32, f32)>, pressed: bool, point: Option<(f32, f32)>) {
        self.release_lost(app, lost);
        if self.options.input.resolved(self.interactive) != OverlayInput::None { self.left_button(app, pressed, point); }
    }

    /// Syncs hovered `DropFeedback` and pending `Tx::finish_drop` resolutions to Wayland layer-shell.
    pub(in crate::overlay) fn sync_drop_feedback(&mut self, rt: &mut RuntimeCore) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut() {
            layer.set_drop_feedback(rt.drop_feedback());
            for (_, op) in rt.take_drop_finishes() {
                layer.finish_drop(op);
            }
            return;
        }
        let _ = rt.take_drop_finishes();
    }

    /// True when a layer surface's input region changed and waits for a commit.
    pub(in crate::overlay) fn publish_regions(&mut self, rt: &RuntimeCore) -> bool {
        // An X11 window's input shape applies at once, with no commit to wait for.
        #[cfg(x11)]
        if let Some(Live { backing: Backing::Xwayland(surface), .. }) = self.surface.live_mut() {
            surface.regions(rt.hit_regions());
            return false;
        }
        let Some(scale) = self.live_scale() else { return false };
        #[cfg(not(target_os = "windows"))]
        let _ = scale;
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_regions(rt.hit_regions()); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { native.set_regions(rt.hit_regions(), scale); }
        let Some(live) = self.surface.live() else { return false };
        #[cfg(x11)]
        if self.options.input.resolved(self.interactive) == OverlayInput::Regions && let Some(x11) = &mut self.x11 { x11.regions(rt.hit_regions(), live.scale); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Backing::Layer(layer) = &live.backing { return layer.input_regions(rt.hit_regions(), self.interactive); }
        let _ = (live, rt);
        false
    }

    pub(in crate::overlay) fn apply_input(&mut self, rt: &RuntimeCore) {
        if rt.pointer_captured() { return; }
        #[cfg(target_os = "macos")]
        if self.panel.as_ref().is_some_and(|panel| panel.pointer_captured()) { return; }
        let Some(input) = self.pending_input.take() else { return };
        self.options.input = input;
        let resolved = input.resolved(self.interactive);
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let _ = resolved;
        self.set_native_input(resolved);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            match self.surface.live_mut() {
                Some(Live { backing: Backing::Layer(layer), .. }) => layer.set_input(resolved),
                #[cfg(x11)]
                Some(Live { backing: Backing::Xwayland(surface), .. }) => surface.set_input(resolved),
                // A Wayland toplevel's input region is all or nothing.
                Some(Live { backing: Backing::Window(window), .. }) if super::toplevel::is_toplevel(window) => {
                    window.set_cursor_hittest(resolved != OverlayInput::None).ok();
                    let caps = super::toplevel::toplevel_capabilities(resolved);
                    crate::sync::lock_unpoisoned(&self.shared.native).1 = caps;
                }
                _ => {
                    if let Some(layer) = self.pending_layer.layer_mut() {
                        layer.set_input(resolved);
                        layer.input_regions(rt.hit_regions(), self.interactive);
                        layer.commit();
                    }
                }
            }
        }
        self.publish_regions(rt);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut() { layer.commit(); }
    }

    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn fn_key(&mut self, app: &mut dyn OverlayApp) {
        let Some(changes) = self.surface.live().and_then(|l| l.fn_key.as_ref()).map(|f| f.take()) else { return };
        if !self.presence.shown() || !self.options.keys.takes_keys() { return; }
        let mut queued = false;
        for pressed in changes {
            queued |= app.physical_with_fallback(crate::PhysicalInput::Key {
                key: winit::keyboard::KeyCode::Fn, mods: crate::window::map_mods(self.mods), pressed, repeat: false, text: None, consumed_mods: Default::default(),
            }, None);
        }
        if queued {
            self.dirty = true;
            if !self.dispatch_immediate_keyboard(app) { self.release_frame_hold(); }
        }
    }

    /// Hardware media keys the monitor saw since the loop last turned.
    #[cfg(target_os = "macos")]
    pub(in crate::overlay) fn media_keys(&mut self, app: &mut dyn OverlayApp) {
        let Some(events) = self.surface.live().and_then(|l| l.media_keys.as_ref()).map(|m| m.take()) else { return };
        if !self.presence.shown() || !self.options.keys.takes_keys() { return; }
        let mut queued = false;
        for (decoded, mods) in events {
            queued |= app.media_key(decoded, mods);
        }
        if queued {
            self.dirty = true;
            if !self.dispatch_immediate_keyboard(app) { self.release_frame_hold(); }
        }
    }
}
