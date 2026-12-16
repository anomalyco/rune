//! Wayland window handle (`wl_surface` + `xdg_surface` + `xdg_toplevel`) and [`PlatformWindow`].


use rune_core::linux_wayland::backend::ObjectId;
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_output::WlOutput;
use rune_core::linux_wayland::protocol::wl_pointer::WlPointer;
use rune_core::linux_wayland::protocol::wl_seat::WlSeat;
use rune_core::linux_wayland::protocol::wl_shm::WlShm;
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::{Connection, Proxy, QueueHandle};
use rune_core::linux_wayland::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use rune_core::linux_wayland::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::ZwpConfinedPointerV1;
use rune_core::linux_wayland::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::ZwpLockedPointerV1;
use rune_core::linux_wayland::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
use rune_core::linux_wayland::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use rune_core::linux_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_core::linux_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use rune_core::linux_wayland::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
use rune_core::linux_wayland::xdg::shell::client::xdg_surface::XdgSurface;
use rune_core::linux_wayland::xdg::shell::client::xdg_toplevel::XdgToplevel;
use rune_core::linux_wayland::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;

use crate::cursor::Cursor;
use crate::dpi::{LogicalPosition, LogicalSize};
use crate::icon::Icon;
use crate::window::{CursorGrabMode, ImePurpose, Theme, WindowButtons};

use super::super::icon::ToplevelIcon;
use super::super::state::WaylandState;

use super::configure::{
    ActiveTouches, ConfigureOutcome, ConfirmedConfigure, PendingConfigure, XdgDecorationMode,
    evaluate_configure, opaque_region_rects,
};

/// Snapshot of an entered pointer's identity and latest serials needed by window requests.
#[derive(Debug, Clone)]
pub(crate) struct WindowPointerRef {
    pub(crate) pointer: WlPointer,
    pub(crate) seat: WlSeat,
    pub(crate) latest_enter_serial: Option<u32>,
    pub(crate) latest_button_serial: u32,
}

/// Shared mutable Wayland window state accessed by both protocol dispatch and [`WaylandWindow`].
pub(crate) struct WaylandWindowState {
    pub(crate) conn: Connection,
    pub(crate) qh: QueueHandle<WaylandState>,
    pub(crate) compositor: WlCompositor,
    pub(crate) shm: Option<WlShm>,
    pub(crate) wl_surface: WlSurface,
    pub(crate) xdg_surface: XdgSurface,
    pub(crate) xdg_toplevel: XdgToplevel,
    pub(crate) decoration: Option<ZxdgToplevelDecorationV1>,
    pub(crate) fractional_scale: Option<WpFractionalScaleV1>,
    pub(crate) viewport: Option<WpViewport>,
    pub(crate) pointer_constraints: Option<ZwpPointerConstraintsV1>,
    pub(crate) pointer_warp: Option<WpPointerWarpV1>,
    pub(crate) xdg_activation: Option<XdgActivationV1>,
    pub(crate) icon_manager: Option<XdgToplevelIconManagerV1>,
    pub(crate) toplevel_icon: Option<ToplevelIcon>,

    pub(crate) size: LogicalSize<u32>,
    pub(crate) min_inner_size: Option<LogicalSize<u32>>,
    pub(crate) max_inner_size: Option<LogicalSize<u32>>,
    pub(crate) scale_factor: f64,
    pub(crate) preferred_buffer_scale: Option<i32>,
    pub(crate) has_fractional_scale: bool,
    pub(crate) entered_outputs: Vec<WlOutput>,

    pub(crate) title: String,
    pub(crate) transparent: bool,
    pub(crate) decorate: bool,
    pub(crate) resizable: bool,
    pub(crate) enabled_buttons: WindowButtons,
    pub(crate) theme: Option<Theme>,
    pub(crate) content_corner_radius: f32,

    pub(crate) initial_configure_done: bool,
    pub(crate) pending_configure: PendingConfigure,
    pub(crate) last_configure: Option<ConfirmedConfigure>,

    pub(crate) focused_seats: Vec<ObjectId>,
    pub(crate) entered_pointers: Vec<WindowPointerRef>,
    pub(crate) active_touches: ActiveTouches<WlSeat>,

    pub(crate) cursor: Cursor,
    pub(crate) cursor_visible: bool,
    pub(crate) cursor_dirty: bool,
    pub(crate) cursor_grab_mode: CursorGrabMode,
    pub(crate) locked_pointer: Option<ZwpLockedPointerV1>,
    pub(crate) confined_pointer: Option<ZwpConfinedPointerV1>,

    pub(crate) ime_allowed: bool,
    pub(crate) ime_purpose: ImePurpose,
    pub(crate) ime_cursor_area: Option<(LogicalPosition<i32>, LogicalSize<i32>)>,
    pub(crate) ime_config_dirty: bool,
    pub(crate) ime_reset_pending: bool,
    pub(crate) ime_cursor_dirty: bool,
}

impl WaylandWindowState {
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
        was_focused && !self.has_focus()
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

    pub(crate) fn pointer_entered(&mut self, pref: WindowPointerRef) {
        self.entered_pointers.retain(|p| p.pointer != pref.pointer);
        self.entered_pointers.push(pref);
    }

    pub(crate) fn pointer_left(&mut self, pointer: &WlPointer) {
        self.entered_pointers.retain(|p| p.pointer != *pointer);
    }

    pub(crate) fn update_pointer_button_serial(&mut self, pointer: &WlPointer, serial: u32) {
        if let Some(p) = self.entered_pointers.iter_mut().find(|p| p.pointer == *pointer) {
            p.latest_button_serial = serial;
        }
    }

    pub(super) fn with_interactive_serial(&self, mut f: impl FnMut(&WlSeat, u32)) {
        if let Some((seat, serial)) = self.active_touches.latest() {
            f(seat, serial);
            return;
        }
        if let Some(p) = self.entered_pointers.last() {
            f(&p.seat, p.latest_button_serial);
        }
    }

    pub(crate) fn effective_corner_radius(&self) -> f32 {
        let floating = self.last_configure.is_none_or(ConfirmedConfigure::is_floating);
        if !floating {
            return 0.0;
        }
        if self.content_corner_radius > 0.0 {
            return self.content_corner_radius;
        }
        if self.decorate
            && self
                .last_configure
                .is_some_and(|c| c.decoration_mode == XdgDecorationMode::Client)
        {
            return 10.0;
        }
        0.0
    }

    pub(crate) fn reload_opaque_region(&self) {
        if self.transparent {
            self.wl_surface.set_opaque_region(None);
            return;
        }
        let region = self.compositor.create_region(&self.qh, ());
        let (rects, count) = opaque_region_rects(
            self.size.width as i32,
            self.size.height as i32,
            self.effective_corner_radius(),
        );
        for &(x, y, w, h) in &rects[..count] {
            region.add(x, y, w, h);
        }
        self.wl_surface.set_opaque_region(Some(&region));
        region.destroy();
    }

    pub(crate) fn apply_size_constraints(&self) {
        let (min_w, min_h) = if self.resizable {
            self.min_inner_size.map_or((1, 1), |s| (s.width.max(1) as i32, s.height.max(1) as i32))
        } else {
            (self.size.width as i32, self.size.height as i32)
        };
        let (max_w, max_h) = if self.resizable {
            self.max_inner_size.map_or((0, 0), |s| (s.width as i32, s.height as i32))
        } else {
            (self.size.width as i32, self.size.height as i32)
        };
        self.xdg_toplevel.set_min_size(min_w, min_h);
        self.xdg_toplevel.set_max_size(max_w, max_h);
    }

    pub(crate) fn apply_viewport(&self) {
        if let Some(vp) = self.viewport.as_ref() {
            vp.set_destination(self.size.width.max(1) as i32, self.size.height.max(1) as i32);
        } else if self.wl_surface.version() >= 3 {
            self.wl_surface.set_buffer_scale(self.scale_factor.round().max(1.0) as i32);
        }
    }

    pub(crate) fn apply_configure(&mut self) -> ConfigureOutcome {
        let pending = self.pending_configure;
        let next = ConfirmedConfigure {
            states: pending.states,
            decoration_mode: pending.decoration_mode,
            capabilities: pending.capabilities,
            has_capabilities: pending.has_capabilities,
        };
        let mut target_w = pending.new_size.0.unwrap_or(self.size.width).max(1);
        let mut target_h = pending.new_size.1.unwrap_or(self.size.height).max(1);
        if let Some((bw, bh)) = pending.suggested_bounds {
            if pending.new_size.0.is_none() && bw > 0 {
                target_w = target_w.min(bw);
            }
            if pending.new_size.1.is_none() && bh > 0 {
                target_h = target_h.min(bh);
            }
        }
        if let Some(min) = self.min_inner_size {
            target_w = target_w.max(min.width);
            target_h = target_h.max(min.height);
        }
        if let Some(max) = self.max_inner_size {
            if max.width > 0 {
                target_w = target_w.min(max.width);
            }
            if max.height > 0 {
                target_h = target_h.min(max.height);
            }
        }
        let target_size = LogicalSize::new(target_w.max(1), target_h.max(1));
        let outcome = evaluate_configure(
            self.xdg_toplevel.version(),
            self.last_configure,
            next,
            self.size,
            target_size,
        );
        self.last_configure = Some(next);
        self.size = target_size;
        self.xdg_surface.set_window_geometry(0, 0, target_size.width as i32, target_size.height as i32);
        self.apply_viewport();
        self.reload_opaque_region();
        outcome
    }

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
        if let Some(locked) = self.locked_pointer.take() {
            locked.destroy();
        }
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
        self.toplevel_icon = None;
        self.xdg_toplevel.destroy();
        self.xdg_surface.destroy();
        self.wl_surface.destroy();
        self.conn.flush().ok();
    }
}
