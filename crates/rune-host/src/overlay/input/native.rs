//! An overlay's native pointer, cursor, window-drag and surface input: what a press, move or
//! layer-shell event does to the native window and its input regions.

use std::borrow::Cow;

use super::*;
use crate::window::DriverBridge;

/// Maps `rt.hit_regions()` from logical view points into logical window points via
/// [`RuntimeCore::to_window`], borrowing directly when empty or unzoomed (`zoom == 1.0`).
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn window_hit_regions(rt: &RuntimeCore) -> Cow<'_, [[f32; 4]]> {
    let regions = rt.hit_regions();
    if regions.is_empty() || rt.zoom() == 1.0 {
        Cow::Borrowed(regions)
    } else {
        Cow::Owned(regions.iter().map(|&r| rt.to_window(r)).collect())
    }
}

/// Maps a logical window point into logical view points by dividing by `zoom` (matching
/// [`RuntimeCore::map_window_point`] when no custom pointer map is installed). Returns `None` for
/// `None`, non-positive or non-finite `zoom`, non-finite input coordinates, or non-finite output.
#[doc(hidden)] pub fn to_view(point: Option<(f32, f32)>, zoom: f32) -> Option<(f32, f32)> {
    let (x, y) = point?;
    if !zoom.is_finite() || zoom <= 0.0 || !x.is_finite() || !y.is_finite() {
        return None;
    }
    let mapped = if zoom == 1.0 { (x, y) } else { (x / zoom, y / zoom) };
    (mapped.0.is_finite() && mapped.1.is_finite()).then_some(mapped)
}

/// Maps a native overlay panel or window point into logical view points, respecting any opt-in
/// [`OverlaySpec::map_pointer`](crate::OverlaySpec::map_pointer) callback and
/// otherwise dividing by `rt.zoom()` via [`to_view`].
#[cfg(any(target_os = "macos", target_os = "windows", test, feature = "test-hooks"))]
fn panel_point_to_view(app: &mut dyn OverlayApp, point: Option<(f32, f32)>) -> Option<(f32, f32)> {
    let (x, y) = point?;
    if app.has_pointer_map() {
        app.map_window_point(x, y)
    } else {
        to_view(Some((x, y)), app.rt().zoom())
    }
}

impl OverlayCore {
    /// Logical view-space bounds (`self.at.size / rt.zoom()`), matching `RuntimeCore::pointer()`.
    fn view_size(&self, rt: &RuntimeCore) -> (f32, f32) {
        to_view(Some(self.at.size), rt.zoom()).unwrap_or(self.at.size)
    }

    /// The runtime's cursor while the pointer is over a hit area of a shown overlay that takes
    /// input; the arrow once when it leaves, so `Cursor::Hidden` never outlives the overlay or
    /// the hover, and a click-through area leaves the cursor to the window under it. A Wayland
    /// layer overlay sets it through cursor-shape-v1; without that, the pointer keeps the cursor
    /// it arrived with.
    #[doc(hidden)] pub fn apply_cursor(&mut self, rt: &RuntimeCore) {
        if self.pointer_owner.is_injected() { return; }
        let input = self.options.input.resolved(self.interactive);
        let (vw, vh) = self.view_size(rt);
        let over = rt.pointer().is_some_and(|(x, y)| {
            x >= 0.0 && y >= 0.0 && x < vw && y < vh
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
        #[cfg(target_os = "macos")]
        if crate::platform::macos::drop::is_over(&window) || rt.dragging_files() {
            if let Some(panel) = &self.panel { panel.suspend_cursor(); }
            return;
        }
        let Some(cursor) = &mut self.cursor else { return };
        cursor.apply(&window, want, active);
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_cursor(active.then_some(want)); }
    }

    #[cfg_attr(any(target_os = "ios", target_os = "android", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11"))), allow(dead_code))]
    #[doc(hidden)] pub fn observe_pointer(&mut self, app: &mut dyn OverlayApp, x: f32, y: f32) {
        if self.options.input.resolved(self.interactive) == OverlayInput::None {
            return;
        }
        if self.pointer_owner.step(pointer_inject::OwnershipEvent::Move(pointer_inject::InputSource::Native)).is_empty() {
            return;
        }
        let (vw, vh) = self.view_size(app.rt());
        if app.rt().pointer_captured() || (x >= 0.0 && y >= 0.0 && x < vw && y < vh) {
            if app.observe_pointer(x, y) {
                self.dirty = true;
                self.release_frame_hold();
            }
            self.begin_drag_out(app.rt_mut());
        } else if app.rt().pointer().is_some() {
            app.rt_mut().pointer_leave();
            self.dirty = true;
            self.release_frame_hold();
        }
    }

    /// Starts the OS drag a pointer move asked for, before the move event returns.
    #[doc(hidden)] pub fn begin_drag_out(&mut self, rt: &mut RuntimeCore) {
        let Some(start) = rt.take_drag_out() else { return };
        self.dirty = true;
        let source = match (self.surface.live(), &self.gpu, &self.renderer) {
            (Some(live), Some(gpu), Some(renderer)) => Some(crate::overlay::runtime_hooks::shell_presenters::SnapshotSource {
                gpu, renderer, size: (live.config.width, live.config.height), scale: live.scale,
            }),
            _ => None,
        };
        let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if matches!(self.surface.live().map(|l| &l.backing), Some(Backing::Layer(_))) {
            let mut image = crate::overlay::runtime_hooks::shell_presenters::drag_out_capture_and_notify(&start.item, rt.clear_color(), start.rect, source);
            if let Some(img) = image.as_mut() {
                img.align_snapshot_to_bounds(start.rect, start.bounds, start.press);
            }
            let (sink, path) = (rt.drag_end_sink(), start.path.clone());
            let done: Box<dyn FnOnce(rune_transfer::drag_out::DragOutcome)> = Box::new(move |outcome| {
                sink.borrow_mut().push((path, outcome));
                if let Some(wake) = &wake { wake(); }
            });
            if let Some(Live { backing: Backing::Layer(layer), scale, .. }) = self.surface.live_mut() {
                layer.begin_drag(start, image, *scale, done);
            } else {
                done(rune_transfer::drag_out::DragOutcome::Cancelled);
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
            rt.drag_end_sink().borrow_mut().push((start.path.clone(), rune_transfer::drag_out::DragOutcome::Cancelled));
            return;
        };
        crate::overlay::runtime_hooks::shell_presenters::drag_out_begin_from(&window, rt, start, source, move || {
            if let Some(wake) = &wake { wake(); }
        });
        // The system drag swallows the button release, so let go of capture now rather than after
        // a missed-release grace: the overlay turns click-through outside its regions (so drops
        // land on windows below), pointer ownership releases, and deferred input changes apply.
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.pointer_released(); }
        let _ = self.pointer_owner.step(pointer_inject::OwnershipEvent::Up {
            source: pointer_inject::InputSource::Native,
            button: crate::PointerButton::Primary,
        });
        self.apply_input(rt);
        self.apply_cursor(rt);
    }

    /// Dispatches native drop steps (macOS AppKit, Win32 OLE) gathered for a window-backed
    /// overlay, discarding steps and clearing active drag hover when input is `OverlayInput::None`.
    #[doc(hidden)] pub fn flush_native_files(
        &mut self,
        app: &mut dyn OverlayApp,
        native: Vec<crate::window::FileStep>,
    ) -> bool {
        if self.options.input.resolved(self.interactive) == OverlayInput::None {
            self.files = Default::default();
            if app.rt().dragging_files() {
                app.rt_mut().drag_files_leave();
                self.dirty = true;
                self.release_frame_hold();
                return true;
            }
            return false;
        }
        let steps: Vec<_> = native.into_iter().chain(std::mem::take(&mut self.files.steps)).collect();
        let queued = self.files.dispatch_steps(app.rt_mut(), steps, |_| None, |_| None);
        if queued {
            self.dirty = true;
            self.release_frame_hold();
        }
        queued
    }

    /// Dispatches file-drop steps gathered from native drop targets (macOS AppKit, Win32 OLE) and
    /// winit `HoveredFile` / `DroppedFile` events on a window-backed overlay, sampling the system
    /// pointer while a fallback drag hovers over it.
    #[doc(hidden)] pub fn flush_files(&mut self, app: &mut dyn OverlayApp) {
        let Some(window) = self.live_window().cloned() else {
            self.files = Default::default();
            return;
        };
        #[cfg(target_os = "macos")]
        {
            let native = crate::platform::macos::drop::take(&window);
            let _ = self.flush_native_files(app, native);
            return;
        }
        #[cfg(target_os = "windows")]
        {
            let native = crate::platform::win32::drop_target::take(&window);
            let _ = self.flush_native_files(app, native);
            return;
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let x11_gen = if self.x11_drag_window.is_some() {
            winit::platform::x11::WindowExtX11::x11_dnd_feedback_gen(window.as_ref())
        } else {
            0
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
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let x11_gen_changed = self.x11_drag_window.is_some()
            && std::mem::replace(&mut self.files.x11_dnd_gen, x11_gen) != x11_gen
            && rt.dragging_files();
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let x11_gen_changed = false;
        if queued || x11_gen_changed {
            self.dirty = true;
            self.release_frame_hold();
        }
        }
    }

    /// Consumes a window-drag or titlebar double-click request from the press or touch just
    /// delivered. Window-backed overlays start the native move loop on `Drag`; Wayland
    /// layer-shell and XWayland overlays cannot be interactively dragged and ignore it.
    /// `DoubleClick` is ignored because overlays do not maximize or minimize.
    #[doc(hidden)] pub fn take_titlebar_action(&mut self, app: &mut dyn OverlayApp) -> bool {
        let _ = app.rt_mut().take_resize_action();
        match app.rt_mut().take_titlebar_action() {
            Some(crate::TitlebarAction::Drag) => self.begin_window_drag(app),
            Some(crate::TitlebarAction::DoubleClick) | None => false,
        }
    }

    /// Starts the native window move loop for a window-backed overlay, clearing native and runtime
    /// pointer capture only when the OS accepts the drag (since the move loop consumes mouse-up).
    /// Returns `false` leaving pointer capture untouched when no drag starts.
    fn begin_window_drag(&mut self, app: &mut dyn OverlayApp) -> bool {
        app.rt_mut().disarm_drag_out();
        if !self.try_start_window_drag(app) {
            return false;
        }
        // The OS move loop consumes mouse-up, so release native pointer capture now rather than
        // waiting for a missed-release grace or leaving input regions stuck captured.
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.pointer_released(); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { native.pointer_released(); }
        self.release_pointer_for_window_drag(app);
        let rt = app.rt();
        self.apply_input(rt);
        self.apply_cursor(rt);
        self.dirty = true;
        true
    }

    fn try_start_window_drag(&mut self, app: &mut dyn OverlayApp) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        if self.test_window_backing && self.surface.live().is_none() {
            if self.test_window_drag_fail { return false; }
            self.test_window_drags += 1;
            self.position_owner.step(PositionEvent::DragStarted);
            return true;
        }
        let Some(window) = self.live_window().cloned() else {
            return false;
        };
        self.start_native_window_drag(app, &window)
    }

    fn release_pointer_for_window_drag(&mut self, app: &mut dyn OverlayApp) {
        if app.rt().has_active_pointer_interaction() {
            app.rt_mut().cancel_pointer();
        } else if app.rt().any_button_down() {
            let _ = app.release_off_plane(crate::PointerButton::Primary);
        }
        let _ = self.pointer_owner.step(pointer_inject::OwnershipEvent::Reset);
    }

    fn start_native_window_drag(&mut self, app: &mut dyn OverlayApp, window: &Arc<Window>) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            let Some(moved) = panel.try_drag_window() else { return false };
            if moved {
                self.step_position_owner(PositionEvent::DragMoved);
                self.sync_live_origin(app.rt_mut());
                let scale = crate::window::backing_scale(window);
                if let Some(live) = self.surface.live()
                    && (scale - live.scale).abs() > f32::EPSILON
                    && let Some(gpu) = self.gpu.clone()
                {
                    self.rescale(app, &gpu, scale);
                }
            }
            return true;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = app;
        if window.drag_window().is_ok() {
            self.step_position_owner(PositionEvent::DragStarted);
            true
        } else {
            false
        }
    }

    /// A left press or release, at the panel's click point when it has one.
    #[doc(hidden)] pub fn left_button(&mut self, app: &mut dyn OverlayApp, pressed: bool, point: Option<(f32, f32)>) {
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
    #[doc(hidden)] pub fn cursor_moved(&mut self, app: &mut dyn OverlayApp, x: f32, y: f32) {
        if self.pointer_owner.step(pointer_inject::OwnershipEvent::Move(pointer_inject::InputSource::Native)).is_empty() {
            return;
        }
        if app.observe_pointer(x, y) {
            self.dirty = true;
            self.release_frame_hold();
        }
        self.take_titlebar_action(app);
        self.begin_drag_out(app.rt_mut());
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn native_pointer(&self) -> Option<Rc<crate::platform::macos::PointerState>> {
        self.panel.as_ref().map(|panel| panel.pointer_state())
    }

    /// Maps a panel's lost-release window point into view points (falling back to an off-plane
    /// release if a custom pointer map drops it while captured) and ends the held press.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn before_window_position(&mut self, app: &mut dyn OverlayApp, lost: Option<(f32, f32)>) {
        if lost.is_none() { return; }
        match panel_point_to_view(app, lost) {
            Some(view_pt) => self.release_lost(app, Some(view_pt)),
            None if app.rt().pointer_captured() => {
                if app.release_off_plane(crate::PointerButton::Primary) {
                    self.dirty = true;
                }
            }
            None => {}
        }
    }

    /// Maps a native overlay's queued left press or release window point into logical view points
    /// and dispatches it, without firing stale-position clicks or sticking capture when a custom
    /// pointer map returns `None` (off-plane) or mapping fails.
    #[cfg(any(target_os = "macos", target_os = "windows", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn left_button_window(
        &mut self,
        app: &mut dyn OverlayApp,
        pressed: bool,
        point: Option<(f32, f32)>,
    ) {
        if self.options.input.resolved(self.interactive) == OverlayInput::None {
            return;
        }
        let had_point = point.is_some();
        let mapped = panel_point_to_view(app, point);
        if had_point && mapped.is_none() {
            if pressed {
                self.native_pointer_leave(app);
            } else {
                let ev = pointer_inject::OwnershipEvent::Up {
                    source: pointer_inject::InputSource::Native,
                    button: crate::PointerButton::Primary,
                };
                if !self.pointer_owner.step(ev).is_empty() {
                    if app.release_off_plane(crate::PointerButton::Primary) {
                        self.dirty = true;
                    }
                    self.step_position_owner(PositionEvent::LeftReleased);
                }
            }
            return;
        }
        self.left_button(app, pressed, mapped);
    }

    /// Maps a panel's `take_edge` `(lost, point)` window points into view points and dispatches
    /// the left press or release, without firing stale-position clicks or sticking capture when a
    /// custom pointer map returns `None` (off-plane).
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn native_left_window(
        &mut self,
        app: &mut dyn OverlayApp,
        lost: Option<(f32, f32)>,
        pressed: bool,
        point: Option<(f32, f32)>,
    ) {
        self.before_window_position(app, lost);
        self.left_button_window(app, pressed, point);
    }

    /// Ends any pending lost release and maps a panel's sampled window position into view points.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn turn_window_position(
        &mut self,
        app: &mut dyn OverlayApp,
        lost: Option<(f32, f32)>,
        position: Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        self.before_window_position(app, lost);
        let had_position = position.is_some();
        let mapped = panel_point_to_view(app, position);
        if had_position && mapped.is_none() && !self.pointer_owner.is_injected() && app.rt_mut().observe_pointer_leave() {
            self.dirty = true;
            self.release_frame_hold();
        }
        mapped
    }

    /// A release lost before the click a position belongs to ends first, so the press that lost
    /// it never hears that position.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn before_position(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState) {
        self.before_window_position(app, pointer.take_lost_before_position());
    }

    /// winit reported a position on the panel. With the button known up, the held press can't
    /// start an OS drag: the session needs the button held, and this is the Up's own position or
    /// one from before it.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn native_moved(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState, x: f32, y: f32) {
        self.before_position(app, pointer);
        if pointer.button_up() { app.rt_mut().disarm_drag_out(); }
        self.cursor_moved(app, x, y);
    }

    /// winit dispatched a left press or release on the panel.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn native_left(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState, pressed: bool) {
        let (lost, point) = pointer.take_edge(pressed);
        self.native_left_window(app, lost, pressed, point);
    }

    /// A turn's pointer work once the panel has sampled: the position to report, if any.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn turn_position(&mut self, app: &mut dyn OverlayApp, pointer: &crate::platform::macos::PointerState) -> Option<(f32, f32)> {
        let lost = pointer.take_lost_before_position();
        let pos = pointer.take_position();
        self.turn_window_position(app, lost, pos)
    }

    /// Ends the runtime's press if the panel lost its release: the runtime hears no drop.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn release_lost(&mut self, app: &mut dyn OverlayApp, lost: Option<(f32, f32)>) {
        if let Some((x, y)) = lost && app.rt().pointer_captured() {
            #[cfg(target_os = "macos")]
            app.pointer_release_lost(x, y);
            #[cfg(not(target_os = "macos"))]
            app.driver(|rt, app| rt.pointer_release_lost(app, x, y));
            self.dirty = true;
        }
    }

    /// A left press or release from the panel. A release it already gave up on lands first, so
    /// it can't end this press, and a late Up can't turn it into a drop.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn left_edge(&mut self, app: &mut dyn OverlayApp, lost: Option<(f32, f32)>, pressed: bool, point: Option<(f32, f32)>) {
        self.release_lost(app, lost);
        if self.options.input.resolved(self.interactive) != OverlayInput::None { self.left_button(app, pressed, point); }
    }

    /// True when a Wayland layer-shell overlay has a promised drag awaiting feedback.
    #[doc(hidden)] pub fn has_pending_promised_drop_feedback(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live() {
            return layer.has_pending_promised_drop_feedback();
        }
        false
    }

    /// Whether the overlay's live window has already presented at least one visible frame (so
    /// Windows OLE `RegisterDragDrop` and macOS AppKit drop-target installation wait until first
    /// pixels have shown).
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn has_presented_for_drop_target(&self) -> bool {
        if self.surface.live().is_some_and(|l| l.presented_once) {
            return true;
        }
        #[cfg(target_os = "macos")]
        if self.surface.live().is_some()
            && (self.drop_target.is_registered()
                || crate::overlay::frame::retained_reveal_presents(self.retained(), self.dirty, true))
        {
            return true;
        }
        #[cfg(target_os = "windows")]
        if self.cpu.as_ref().is_some_and(|c| c.engine.presenter.has_presented()) {
            return true;
        }
        false
    }

    /// Registers or unregisters the overlay's native drop target on macOS and Windows based on
    /// whether the shown, presented, interactive view currently mounts any drop target.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub fn sync_native_drop_target(&mut self, rt: &mut RuntimeCore) {
        let window = self.live_window().cloned();
        let takes_input = self.options.input.resolved(self.interactive) != OverlayInput::None;
        let presented = self.has_presented_for_drop_target();
        let leave_drag = self.drop_target.sync(window.as_deref(), rt, self.presence.shown(), presented, takes_input);
        if leave_drag && rt.dragging_files() {
            rt.drag_files_leave();
            self.dirty = true;
            self.release_frame_hold();
        }
    }

    /// Unregisters any active macOS/Windows native drop target while the overlay's window is
    /// still alive.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub fn uninstall_native_drop_target(&mut self) {
        let window = self.live_window().cloned();
        self.drop_target.uninstall(window.as_deref());
    }

    /// Syncs hovered `DropFeedback` and pending `Tx::finish_drop` resolutions to the overlay's
    /// native platform backend.
    #[doc(hidden)] pub fn sync_drop_feedback(&mut self, rt: &mut RuntimeCore) {
        #[cfg(target_os = "macos")]
        if self.drop_target.is_registered()
            && let Some(window) = self.live_window()
        {
            crate::platform::macos::drop::set_feedback(window, rt.drop_feedback());
        }
        #[cfg(target_os = "windows")]
        if self.drop_target.is_registered()
            && let Some(window) = self.live_window()
        {
            crate::platform::win32::drop_target::set_feedback(window, rt.drop_feedback());
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.sync_layer_drop_interest(rt);
            let publish =
                crate::window::chrome::platform_sync::should_publish_drop_feedback(rt.files_held());
            if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut() {
                if publish {
                    layer.set_drop_feedback(rt.drop_feedback());
                }
                for (_, op) in rt.take_drop_finishes() {
                    layer.finish_drop(op);
                }
                return;
            }
            #[cfg(feature = "x11")]
            if publish
                && self.x11_drag_window.is_some()
                && let Some(window) = self.live_window()
                && let Some(fb) = rt.drop_feedback()
            {
                use winit::platform::x11::WindowExtX11;
                window.set_x11_dnd_feedback_action_for_gen(
                    crate::window::chrome::platform_sync::x11_dnd_action_from_feedback(fb),
                    self.files.x11_dnd_gen,
                );
            }
        }
        let _ = rt.take_drop_finishes();
    }

    /// True when a layer surface's input region changed and waits for a commit.
    #[doc(hidden)] pub fn publish_regions(&mut self, rt: &RuntimeCore) -> bool {
        // An X11 window's input shape applies at once, with no commit to wait for.
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(Live { backing: Backing::Xwayland(surface), .. }) = self.surface.live_mut() {
            let regions = window_hit_regions(rt);
            surface.regions(&regions);
            return false;
        }
        let Some(scale) = self.live_scale() else { return false };
        #[cfg(not(target_os = "windows"))]
        let _ = scale;
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let regions = window_hit_regions(rt);
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_regions(&regions); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &self.native { native.set_regions(&regions, scale); }
        let Some(live) = self.surface.live() else { return false };
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if self.options.input.resolved(self.interactive) == OverlayInput::Regions && let Some(x11) = &mut self.x11 { x11.regions(&regions, live.scale); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        match &live.backing {
            Backing::Layer(layer) => return layer.input_regions(&regions, self.interactive),
            Backing::Window(window) if super::toplevel::is_toplevel(window) => {
                super::toplevel::apply_input_regions(window, self.options.input.resolved(self.interactive), &regions);
            }
            _ => {}
        }
        let _ = (live, rt);
        false
    }

    #[doc(hidden)] pub fn apply_input(&mut self, rt: &RuntimeCore) {
        if rt.pointer_captured() { return; }
        #[cfg(target_os = "macos")]
        if self.panel.as_ref().is_some_and(|panel| panel.pointer_captured()) { return; }
        let Some(input) = self.pending_input.take() else { return };
        self.options.input = input;
        let resolved = input.resolved(self.interactive);
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let _ = resolved;
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel { panel.set_input(resolved); }
        #[cfg(target_os = "windows")]
        if let Some(native) = &mut self.native { native.set_input(resolved); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            if let Some(x11) = &mut self.x11 { x11.set_input(resolved); }
            match self.surface.live_mut() {
                Some(Live { backing: Backing::Layer(layer), .. }) => layer.set_input(resolved),
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                Some(Live { backing: Backing::Xwayland(surface), .. }) => surface.set_input(resolved),
                Some(Live { backing: Backing::Window(window), .. }) if super::toplevel::is_toplevel(window) => {
                    let caps = super::toplevel::toplevel_capabilities(resolved);
                    crate::sync::lock_unpoisoned(&self.shared.native).1 = caps;
                }
                _ => {
                    if let Some(layer) = self.pending_layer.layer_mut() {
                        layer.set_input(resolved);
                        let regions = window_hit_regions(rt);
                        layer.input_regions(&regions, self.interactive);
                        layer.commit();
                    }
                }
            }
        }
        self.publish_regions(rt);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.commit_live_layer_without_staged();
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn fn_key(&mut self, app: &mut dyn OverlayApp) {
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
    #[doc(hidden)] pub fn media_keys(&mut self, app: &mut dyn OverlayApp) {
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
