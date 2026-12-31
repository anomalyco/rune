//! Create, position and destroy popup windows, and manage their input grabs.

use rune_x11::{
    self as x11,
    shape::{SK, SO},
    xproto::{
        Allow, AtomEnum, ClipOrdering, ConfigureWindowAux, CreateWindowAux, EventMask, GrabMode,
        GrabStatus, PropMode, StackMode, WindowClass,
    },
};

use super::X11PopupConnection;
use crate::popup::x11::geometry::X11Rect;

impl X11PopupConnection {
    /// Creates an unmapped `override_redirect` X11 popup window with `_NET_WM_WINDOW_TYPE_POPUP_MENU`
    /// (or `_NET_WM_WINDOW_TYPE_TOOLTIP` when `passive`), `WM_TRANSIENT_FOR`, and skip-taskbar/pager
    /// state hints.
    #[doc(hidden)] pub fn create_popup_window(
        &self,
        parent_xid: u32,
        rect: X11Rect,
        passive: bool,
    ) -> Option<u32> {
        let xwindow = self.conn.generate_id().ok()?;
        let (x, y, w, h) = rect.to_x11_coords();
        let mask = if passive {
            EventMask::STRUCTURE_NOTIFY | EventMask::EXPOSURE
        } else {
            EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::ENTER_WINDOW
                | EventMask::LEAVE_WINDOW
                | EventMask::KEY_PRESS
                | EventMask::KEY_RELEASE
                | EventMask::FOCUS_CHANGE
                | EventMask::STRUCTURE_NOTIFY
                | EventMask::EXPOSURE
        };
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .border_pixel(0)
            .colormap(self.colormap)
            .event_mask(mask);

        self.conn
            .create_window(
                self.depth,
                xwindow,
                self.root,
                x,
                y,
                w,
                h,
                0,
                WindowClass::INPUT_OUTPUT,
                self.visual,
                &aux,
            )
            .ok()?
            .check()
            .ok()?;

        // Set EWMH window type (`_NET_WM_WINDOW_TYPE_POPUP_MENU` / `_TOOLTIP`).
        let kind_atom = if passive && self.atoms.wm_window_type_tooltip != 0 {
            self.atoms.wm_window_type_tooltip
        } else {
            self.atoms.wm_window_type_popup_menu
        };
        if self.atoms.wm_window_type != 0 && kind_atom != 0 {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    xwindow,
                    self.atoms.wm_window_type,
                    AtomEnum::ATOM,
                    &[kind_atom],
                )
                .ok();
        }
        if self.atoms.wm_state != 0 {
            let states: Vec<u32> = [
                self.atoms.wm_state_skip_taskbar,
                self.atoms.wm_state_skip_pager,
            ]
            .into_iter()
            .filter(|&a| a != 0)
            .collect();
            if !states.is_empty() {
                self.conn
                    .change_property32(
                        PropMode::REPLACE,
                        xwindow,
                        self.atoms.wm_state,
                        AtomEnum::ATOM,
                        &states,
                    )
                    .ok();
            }
        }
        if parent_xid != 0 {
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    xwindow,
                    AtomEnum::WM_TRANSIENT_FOR,
                    AtomEnum::WINDOW,
                    &[parent_xid],
                )
                .ok();
        }
        if passive && self.has_shape {
            self.conn
                .shape_rectangles(
                    SO::SET,
                    SK::INPUT,
                    ClipOrdering::UNSORTED,
                    xwindow,
                    0,
                    0,
                    &[],
                )
                .ok();
        }
        self.conn.flush().ok()?;
        Some(xwindow)
    }

    #[doc(hidden)] pub fn map_and_raise(&self, xwindow: u32) {
        self.conn.map_window(xwindow).ok();
        self.conn
            .configure_window(
                xwindow,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            )
            .ok();
        self.conn.flush().ok();
    }

    #[doc(hidden)] pub fn configure_geometry(&self, xwindow: u32, rect: X11Rect, raise: bool) {
        let (x, y, w, h) = rect.to_x11_coords();
        let mut aux = ConfigureWindowAux::new()
            .x(i32::from(x))
            .y(i32::from(y))
            .width(u32::from(w))
            .height(u32::from(h));
        if raise {
            aux = aux.stack_mode(StackMode::ABOVE);
        }
        self.conn.configure_window(xwindow, &aux).ok();
        self.conn.flush().ok();
    }

    #[doc(hidden)] pub fn unmap_window(&self, xwindow: u32) {
        self.conn.unmap_window(xwindow).ok();
        self.conn.flush().ok();
    }

    #[doc(hidden)] pub fn destroy_window(&self, xwindow: u32) {
        self.conn.destroy_window(xwindow).ok();
        self.conn.flush().ok();
    }

    /// Acquires an X11 `owner_events = true` pointer grab (so clicks on any of our popup windows
    /// route directly to that popup while clicks outside all popups deliver to `xwindow` for
    /// `OutsidePointerPress` detection) plus an asynchronous keyboard grab so Escape, arrows,
    /// Enter/Space, and typeahead route to the popup without stealing WM active titlebar chrome.
    #[doc(hidden)] pub fn grab_input(&self, xwindow: u32) -> bool {
        let ptr_mask = EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW;
        let ptr_ok = self
            .conn
            .grab_pointer(
                true,
                xwindow,
                ptr_mask,
                GrabMode::SYNC,
                GrabMode::ASYNC,
                x11::NONE,
                x11::NONE,
                x11::CURRENT_TIME,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS);
        if ptr_ok {
            // `GrabMode::SYNC` starts frozen; immediately thaw until the next button press or
            // release so motion/hover flow normally and an outside press can be replayed.
            self.conn
                .allow_events(Allow::SYNC_POINTER, x11::CURRENT_TIME)
                .ok();
        }
        let kbd_ok = self
            .conn
            .grab_keyboard(
                false,
                xwindow,
                x11::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS);
        self.conn.flush().ok();
        ptr_ok || kbd_ok
    }

    /// Releases a `GrabMode::SYNC` pointer freeze until the next `ButtonPress` or `ButtonRelease`
    /// event is reported to this client.
    #[doc(hidden)] pub fn allow_sync_pointer(&self) {
        self.conn
            .allow_events(Allow::SYNC_POINTER, x11::CURRENT_TIME)
            .ok();
        self.conn.flush().ok();
    }

    /// Replays the frozen outside `ButtonPress` to the window underneath while releasing the
    /// active pointer and keyboard grabs.
    ///
    /// Follows `AllowEvents(ReplayPointer)` with explicit `UngrabPointer` and `UngrabKeyboard` so
    /// the pointer can never remain frozen even if `ReplayPointer` is a no-op (for example, if the
    /// grab was not frozen on a button event).
    #[doc(hidden)] pub fn replay_pointer_and_ungrab(&self) {
        self.conn
            .allow_events(Allow::REPLAY_POINTER, x11::CURRENT_TIME)
            .ok();
        self.conn.ungrab_pointer(x11::CURRENT_TIME).ok();
        self.conn.ungrab_keyboard(x11::CURRENT_TIME).ok();
        self.conn.flush().ok();
    }
    #[doc(hidden)] pub fn ungrab_input(&self) {
        self.conn.ungrab_pointer(x11::CURRENT_TIME).ok();
        self.conn.ungrab_keyboard(x11::CURRENT_TIME).ok();
        self.conn.flush().ok();
    }
}
