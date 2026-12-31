//! Wayland window handle (`wl_surface` + `xdg_surface` + `xdg_toplevel`) and [`PlatformWindow`].


use rune_wayland::backend::ObjectId;
use rune_wayland::protocol::wl_callback::WlCallback;
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_output::WlOutput;
use rune_wayland::protocol::wl_pointer::WlPointer;
use rune_wayland::protocol::wl_seat::WlSeat;
#[cfg(feature = "wayland-full")]
use rune_wayland::protocol::wl_shm::WlShm;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Proxy, QueueHandle};
use rune_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::ZwpConfinedPointerV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::ZwpLockedPointerV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
#[cfg(feature = "wayland-full")]
use rune_wayland::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use rune_wayland::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
use rune_wayland::xdg::shell::client::xdg_surface::XdgSurface;
use rune_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel;
#[cfg(feature = "wayland-full")]
use rune_wayland::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;

use crate::cursor::Cursor;
use crate::dpi::{LogicalPosition, LogicalSize};
#[cfg(feature = "wayland-full")]
use crate::icon::Icon;
#[cfg(feature = "wayland-full")]
use crate::window::{CursorGrabMode, ImePurpose};
use crate::window::{Theme, WindowButtons, WindowId};

#[cfg(feature = "wayland-full")]
use super::super::icon::ToplevelIcon;
use super::super::state::WaylandState;

use super::configure::{
    ActiveTouches, ConfigureOutcome, ConfirmedConfigure, PendingConfigure, XdgSizeConstraintOp,
    XdgSizeConstraints, clamp_u32_to_xdg_i32, clamp_xdg_extent, commit_pending_configure,
    opaque_region_rects, plan_xdg_size_constraint_ops, resolve_effective_corner_radius,
    resolve_resize_bounds, resolve_xdg_size_constraints, xdg_window_geometry,
};

/// Snapshot of an entered pointer's identity, logical position, and latest serials.
#[derive(Debug, Clone)]
pub(crate) struct WindowPointerRef {
    pub(crate) pointer: WlPointer,
    pub(crate) seat: WlSeat,
    pub(crate) position: LogicalPosition<f64>,
    /// Set when keyboard focus leaves so the next stationary press emits `CursorMoved` before
    /// `MouseInput` in FIFO order (preserving coordinates across same-batch `motion`/`leave`).
    pub(crate) needs_cursor_resync: bool,
    #[cfg(feature = "wayland-full")]
    pub(crate) latest_enter_serial: Option<u32>,
    pub(crate) latest_button_serial: u32,
}

/// Per-window `wl_surface.frame` pacing state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameCallbackState {
    /// No frame callback is in flight and the window may redraw immediately when dirty.
    #[default]
    None,
    /// A `wl_surface.frame` callback with monotonic per-window `id` is awaiting `wl_callback.done`.
    Requested { id: u64 },
    /// The latest in-flight `wl_surface.frame` callback completed; the next redraw consumes it.
    Received,
}

impl FrameCallbackState {
    /// Returns whether a configured window may emit `RedrawRequested` in this state.
    #[inline]
    pub(crate) const fn can_redraw(self, initial_configure_done: bool) -> bool {
        initial_configure_done && !matches!(self, Self::Requested { .. })
    }

    /// Transitions to [`Self::Requested`] with the next monotonic non-zero callback ID when
    /// `initial_configure_done` is set and no callback is currently in flight.
    #[inline]
    pub(crate) fn begin_request(
        &mut self,
        initial_configure_done: bool,
        next_id: &mut u64,
    ) -> Option<u64> {
        if !initial_configure_done || matches!(self, Self::Requested { .. }) {
            return None;
        }
        let mut id = next_id.wrapping_add(1);
        if id == 0 {
            id = 1;
        }
        *next_id = id;
        *self = Self::Requested { id };
        Some(id)
    }

    /// Marks the active callback complete when `callback_id` matches the in-flight request.
    #[inline]
    pub(crate) fn on_done(&mut self, callback_id: u64) -> bool {
        if matches!(*self, Self::Requested { id } if id == callback_id) {
            *self = Self::Received;
            true
        } else {
            false
        }
    }

    /// Consumes a [`Self::Received`] latch and returns `true` when the window may redraw.
    #[inline]
    pub(crate) fn take_redraw_ready(&mut self, initial_configure_done: bool) -> bool {
        if !self.can_redraw(initial_configure_done) {
            return false;
        }
        if matches!(self, Self::Received) {
            *self = Self::None;
        }
        true
    }

    /// Clears any in-flight or received frame-callback latch.
    #[inline]
    pub(crate) fn cancel(&mut self) {
        *self = Self::None;
    }
}

/// User data attached to each per-window `wl_surface.frame` [`WlCallback`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameCallbackData {
    pub(crate) window_id: WindowId,
    pub(crate) callback_id: u64,
}

/// Shared mutable Wayland window state accessed by both protocol dispatch and [`WaylandWindow`].
pub(crate) struct WaylandWindowState {
    pub(crate) conn: Connection,
    pub(crate) qh: QueueHandle<WaylandState>,
    pub(crate) compositor: WlCompositor,
    #[cfg(feature = "wayland-full")]
    pub(crate) shm: Option<WlShm>,
    pub(crate) wl_surface: WlSurface,
    pub(crate) xdg_surface: XdgSurface,
    pub(crate) xdg_toplevel: XdgToplevel,
    pub(crate) decoration: Option<ZxdgToplevelDecorationV1>,
    pub(crate) fractional_scale: Option<WpFractionalScaleV1>,
    pub(crate) viewport: Option<WpViewport>,
    #[cfg(feature = "wayland-full")]
    pub(crate) pointer_constraints: Option<ZwpPointerConstraintsV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) pointer_warp: Option<WpPointerWarpV1>,
    pub(crate) xdg_activation: Option<XdgActivationV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) icon_manager: Option<XdgToplevelIconManagerV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) toplevel_icon: Option<ToplevelIcon>,
    #[cfg(feature = "wayland-full")]
    pub(crate) color: super::super::color::WindowColorState,

    pub(crate) size: LogicalSize<u32>,
    pub(crate) floating_size: LogicalSize<u32>,
    pub(crate) min_inner_size: Option<LogicalSize<u32>>,
    pub(crate) max_inner_size: Option<LogicalSize<u32>>,
    /// Last normalized `(min, max)` pair marshalled to `xdg_toplevel`.
    pub(crate) sent_size_constraints: Option<XdgSizeConstraints>,
    pub(crate) scale_factor: f64,
    pub(crate) preferred_buffer_scale: Option<i32>,
    pub(crate) has_fractional_scale: bool,
    pub(crate) has_subcompositor: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) entered_outputs: Vec<WlOutput>,

    pub(crate) title: String,
    pub(crate) transparent: bool,
    pub(crate) decorate: bool,
    pub(crate) resizable: bool,
    pub(crate) enabled_buttons: WindowButtons,
    pub(crate) theme: Option<Theme>,
    pub(crate) content_corner_radius: Option<f32>,
    pub(crate) input_region: Option<Vec<[i32; 4]>>,

    pub(crate) initial_configure_done: bool,
    pub(crate) frame_callback_state: FrameCallbackState,
    pub(crate) next_frame_callback_id: u64,
    pub(crate) pending_frame_callback: Option<(u64, WlCallback)>,
    pub(crate) pending_configure: PendingConfigure,
    pub(crate) last_configure: Option<ConfirmedConfigure>,
    pub(crate) configured_resize_size: (Option<u32>, Option<u32>),

    pub(crate) focused_seats: Vec<ObjectId>,
    pub(crate) entered_pointers: Vec<WindowPointerRef>,
    pub(crate) active_touches: ActiveTouches<WlSeat>,
    #[cfg(feature = "wayland-full")]
    pub(crate) active_tablet_press: Option<(ObjectId, WlSeat, u32)>,

    pub(crate) cursor: Cursor,
    pub(crate) cursor_visible: bool,
    pub(crate) cursor_dirty: bool,
    #[cfg(feature = "wayland-full")]
    pub(crate) cursor_grab_mode: CursorGrabMode,
    #[cfg(feature = "wayland-full")]
    pub(crate) locked_pointer: Option<ZwpLockedPointerV1>,
    #[cfg(feature = "wayland-full")]
    pub(crate) confined_pointer: Option<ZwpConfinedPointerV1>,

    #[cfg(feature = "wayland-full")]
    pub(crate) ime_allowed: bool,
    #[cfg(feature = "wayland-full")]
    pub(crate) ime_purpose: ImePurpose,
    #[cfg(feature = "wayland-full")]
    pub(crate) ime_private: bool,
    #[cfg(feature = "wayland-full")]
    pub(crate) ime_cursor_area: Option<(LogicalPosition<i32>, LogicalSize<i32>)>,
    #[cfg(feature = "wayland-full")]
    pub(crate) ime_config_dirty: bool,
    #[cfg(feature = "wayland-full")]
    pub(crate) ime_reset_pending: bool,
    #[cfg(feature = "wayland-full")]
    pub(crate) ime_cursor_dirty: bool,
}

impl WaylandWindowState {
    pub(crate) fn can_redraw(&self) -> bool {
        self.frame_callback_state.can_redraw(self.initial_configure_done)
    }

    pub(crate) fn request_frame_callback(&mut self, window_id: WindowId) {
        let Some(id) = self
            .frame_callback_state
            .begin_request(self.initial_configure_done, &mut self.next_frame_callback_id)
        else {
            return;
        };
        let cb =
            self.wl_surface.frame(&self.qh, FrameCallbackData { window_id, callback_id: id });
        self.pending_frame_callback = Some((id, cb));
        self.conn.flush().ok();
    }

    pub(crate) fn frame_callback_received(&mut self, callback_id: u64) -> bool {
        if self.frame_callback_state.on_done(callback_id) {
            self.pending_frame_callback = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn take_redraw_ready(&mut self) -> bool {
        self.frame_callback_state.take_redraw_ready(self.initial_configure_done)
    }

    pub(crate) fn cancel_frame_callback(&mut self) {
        if let Some((_, cb)) = self.pending_frame_callback.take() {
            self.conn.backend().destroy_object(&cb.id()).ok();
        }
        self.frame_callback_state.cancel();
    }

    pub(crate) fn has_focus(&self) -> bool {
        !self.focused_seats.is_empty()
    }

    pub(crate) fn add_seat_focus(&mut self, seat: ObjectId) -> bool {
        let was_focused = self.has_focus();
        if !self.focused_seats.contains(&seat) {
            self.focused_seats.push(seat);
        }
        !was_focused
    }

    pub(crate) fn remove_seat_focus(&mut self, seat: &ObjectId) -> bool {
        let was_focused = self.has_focus();
        self.focused_seats.retain(|s| s != seat);
        let lost_focus = was_focused && !self.has_focus();
        if lost_focus {
            for p in &mut self.entered_pointers {
                p.needs_cursor_resync = true;
            }
        }
        lost_focus
    }

    pub(crate) fn touch_down(&mut self, id: i32, seat: WlSeat, serial: u32) {
        self.active_touches.down(id, seat, serial);
    }

    pub(crate) fn touch_up(&mut self, id: i32, seat: &WlSeat) {
        self.active_touches.up(id, seat);
    }

    pub(crate) fn clear_touches_for_seat(&mut self, seat: &WlSeat) {
        self.active_touches.clear_seat(seat);
    }

    #[cfg(feature = "wayland-full")]
    pub(crate) fn set_tablet_press(&mut self, tool_id: ObjectId, seat: WlSeat, serial: u32) {
        self.active_tablet_press = Some((tool_id, seat, serial));
    }

    #[cfg(feature = "wayland-full")]
    pub(crate) fn clear_tablet_press_for_tool(&mut self, tool_id: &ObjectId) {
        if self.active_tablet_press.as_ref().is_some_and(|(id, _, _)| id == tool_id) {
            self.active_tablet_press = None;
        }
    }

    #[cfg(feature = "wayland-full")]
    pub(crate) fn clear_tablet_press_for_seat(&mut self, seat: &WlSeat) {
        if self.active_tablet_press.as_ref().is_some_and(|(_, s, _)| s == seat) {
            self.active_tablet_press = None;
        }
    }

    pub(crate) fn pointer_entered(&mut self, pref: WindowPointerRef) {
        self.entered_pointers.retain(|p| p.pointer != pref.pointer);
        self.entered_pointers.push(pref);
    }

    pub(crate) fn pointer_left(&mut self, pointer: &WlPointer) {
        self.entered_pointers.retain(|p| p.pointer != *pointer);
    }

    pub(crate) fn update_pointer_position(
        &mut self,
        pointer: &WlPointer,
        position: LogicalPosition<f64>,
    ) {
        if let Some(idx) = self.entered_pointers.iter().position(|p| p.pointer == *pointer) {
            let mut pref = self.entered_pointers.remove(idx);
            pref.position = position;
            pref.needs_cursor_resync = false;
            self.entered_pointers.push(pref);
        }
    }

    pub(crate) fn update_pointer_button_serial(
        &mut self,
        pointer: &WlPointer,
        serial: u32,
        pressed: bool,
    ) -> Option<(LogicalPosition<f64>, f64)> {
        #[cfg(feature = "wayland-full")]
        if pressed {
            self.active_tablet_press = None;
        }
        let idx = self.entered_pointers.iter().position(|p| p.pointer == *pointer)?;
        let mut pref = self.entered_pointers.remove(idx);
        pref.latest_button_serial = serial;
        let mut resync = None;
        if pressed && pref.needs_cursor_resync {
            pref.needs_cursor_resync = false;
            if pref.position.x.is_finite() && pref.position.y.is_finite() {
                resync = Some((pref.position, self.scale_factor));
            }
        }
        self.entered_pointers.push(pref);
        resync
    }

    pub(super) fn with_interactive_serial(&self, mut f: impl FnMut(&WlSeat, u32)) {
        if let Some((seat, serial)) = self.active_touches.latest() {
            f(seat, serial);
            return;
        }
        #[cfg(feature = "wayland-full")]
        if let Some((_, seat, serial)) = &self.active_tablet_press {
            f(seat, *serial);
            return;
        }
        if let Some(p) = self.entered_pointers.last() {
            f(&p.seat, p.latest_button_serial);
        }
    }

    pub(crate) fn effective_corner_radius(&self) -> f32 {
        resolve_effective_corner_radius(
            self.content_corner_radius,
            self.decorate,
            self.last_configure,
        )
    }

    pub(crate) fn reload_opaque_region(&self) {
        if self.transparent {
            self.wl_surface.set_opaque_region(None);
            return;
        }
        let region = self.compositor.create_region(&self.qh, ());
        let (rects, count) = opaque_region_rects(
            clamp_u32_to_xdg_i32(self.size.width),
            clamp_u32_to_xdg_i32(self.size.height),
            self.effective_corner_radius(),
        );
        for &(x, y, w, h) in &rects[..count] {
            region.add(x, y, w, h);
        }
        self.wl_surface.set_opaque_region(Some(&region));
        region.destroy();
    }

    pub(crate) fn resolved_size_constraints(&self) -> XdgSizeConstraints {
        resolve_xdg_size_constraints(
            self.resizable,
            self.size,
            self.min_inner_size,
            self.max_inner_size,
        )
    }

    pub(crate) fn apply_size_constraints(&mut self) {
        self.sent_size_constraints = None;
        self.sync_size_constraints();
    }

    pub(crate) fn sync_size_constraints(&mut self) -> bool {
        let (next, changed) = self.apply_size_constraints_from(self.sent_size_constraints);
        self.sent_size_constraints = Some(next);
        changed
    }

    pub(crate) fn apply_size_constraints_from(
        &self,
        prev: Option<XdgSizeConstraints>,
    ) -> (XdgSizeConstraints, bool) {
        let next = self.resolved_size_constraints();
        let (ops, count) = plan_xdg_size_constraint_ops(prev, next);
        for &op in &ops[..count] {
            match op {
                XdgSizeConstraintOp::Min(w, h) => self.xdg_toplevel.set_min_size(w, h),
                XdgSizeConstraintOp::Max(w, h) => self.xdg_toplevel.set_max_size(w, h),
            }
        }
        (next, count > 0)
    }

    pub(crate) fn apply_window_geometry(&self) {
        let w = clamp_u32_to_xdg_i32(self.size.width);
        let h = clamp_u32_to_xdg_i32(self.size.height);
        if let Some((x, y, w, h)) = xdg_window_geometry(self.initial_configure_done, 0, 0, w, h) {
            self.xdg_surface.set_window_geometry(x, y, w, h);
        }
    }

    pub(crate) fn apply_viewport(&self) {
        if let Some(vp) = self.viewport.as_ref() {
            vp.set_destination(
                clamp_xdg_extent(self.size.width) as i32,
                clamp_xdg_extent(self.size.height) as i32,
            );
        } else if self.wl_surface.version() >= 3 {
            self.wl_surface.set_buffer_scale(self.scale_factor.round().max(1.0) as i32);
        }
    }

    pub(crate) fn apply_configure(&mut self) -> ConfigureOutcome {
        let incoming_size = self.pending_configure.new_size;
        let (next, target_size, outcome) = commit_pending_configure(
            self.xdg_toplevel.version(),
            &mut self.pending_configure,
            self.last_configure,
            self.resizable,
            self.size,
            self.floating_size,
            self.min_inner_size,
            self.max_inner_size,
        );
        self.configured_resize_size =
            resolve_resize_bounds(next.states, incoming_size, self.configured_resize_size);
        self.last_configure = Some(next);
        self.size = target_size;
        if next.is_floating() {
            self.floating_size = target_size;
        }
        if outcome.resync_size_constraints {
            self.sync_size_constraints();
        }
        self.apply_window_geometry();
        self.apply_viewport();
        self.reload_opaque_region();
        outcome
    }

    #[cfg(feature = "wayland-full")]
    pub(crate) fn set_window_icon(&mut self, icon: Option<Icon>) {
        let (Some(manager), Some(shm)) = (self.icon_manager.as_ref(), self.shm.as_ref()) else {
            return;
        };
        let (toplevel_icon, xdg_icon) = match icon {
            Some(icon) => match ToplevelIcon::new(&icon, shm, &self.qh) {
                Ok(ti) => {
                    let xdg = manager.create_icon(&self.qh, ());
                    ti.add_buffer(&xdg);
                    (Some(ti), Some(xdg))
                }
                Err(err) => {
                    crate::diag_log!(warn, "Wayland set_window_icon failed: {err}");
                    return;
                }
            },
            None => (None, None),
        };
        manager.set_icon(&self.xdg_toplevel, xdg_icon.as_ref());
        self.toplevel_icon = toplevel_icon;
        if let Some(xdg) = xdg_icon {
            xdg.destroy();
        }
    }

    pub(crate) fn destroy_wayland_objects(&mut self) {
        self.cancel_frame_callback();
        #[cfg(feature = "wayland-full")]
        if let Some(locked) = self.locked_pointer.take() {
            locked.destroy();
        }
        #[cfg(feature = "wayland-full")]
        if let Some(confined) = self.confined_pointer.take() {
            confined.destroy();
        }
        if let Some(deco) = self.decoration.take() {
            deco.destroy();
        }
        if let Some(fs) = self.fractional_scale.take() {
            fs.destroy();
        }
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        #[cfg(feature = "wayland-full")]
        {
            self.color.destroy();
            self.toplevel_icon = None;
        }
        self.xdg_toplevel.destroy();
        self.xdg_surface.destroy();
        self.wl_surface.destroy();
        self.conn.flush().ok();
    }
}
