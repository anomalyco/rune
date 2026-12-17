//! X11 two-window (`clip_win` + `container_win`) container host via `rune_x11` + `shape`.
//!
//! Pure safe Rust (`#![deny(unsafe_code)]` inherited from workspace): all X11 protocol operations
//! go through `rune_x11::XcbConn` and `RawWindowHandle` / `RawDisplayHandle`
//! values are constructed safely from live XIDs and the host window's display handle.

use std::cell::RefCell;
use std::ffi::c_ulong;
use std::num::NonZeroU32;
use std::rc::{Rc, Weak};

use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{
    HandleError, RawDisplayHandle, RawWindowHandle, XcbWindowHandle, XlibWindowHandle,
};
use rune_x11::{
    self as x11, ConnectionError, Event as XEvent, VoidCookie, XcbConn,
    shape::{SK, SO},
    xproto::{
        ClipOrdering, ConfigureWindowAux, CreateWindowAux, EventMask, InputFocus, Rectangle,
        StackMode, WindowClass,
    },
};

use super::super::focus::FocusDir;
use super::events::{X11EventRouter, X11HostEventBatch, X11RoutedEvent};
use super::plan::{X11AppliedState, X11Capabilities, X11Rect, X11ShapeRect, X11SlotDiff};

/// Maximum ancestor-chain hops when checking whether X11 input focus resides inside a hosted
/// container window.
const MAX_FOCUS_TREE_DEPTH: usize = 32;

/// Process-local UI-thread shared X11 connection so multiple windows share one socket and
/// reparented child windows stay owned by a live connection even if their original host closes.
#[doc(hidden)] pub struct SharedX11Conn {
    #[doc(hidden)] pub conn: XcbConn,
    #[doc(hidden)] pub default_screen: usize,
    #[doc(hidden)] pub caps: X11Capabilities,
    router: RefCell<X11EventRouter>,
}

thread_local! {
    static X11_CONN: RefCell<Option<Weak<SharedX11Conn>>> = const { RefCell::new(None) };
}

impl SharedX11Conn {
    #[doc(hidden)] pub fn acquire() -> Option<Rc<Self>> {
        if let Some(existing) = X11_CONN.with(|slot| slot.borrow().as_ref().and_then(Weak::upgrade))
        {
            return Some(existing);
        }
        let (conn, default_screen) = x11::connect(None).ok()?;
        let caps = conn
            .shape_query_version()
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map_or(X11Capabilities::NONE, |v| {
                X11Capabilities::from_shape_version(v.major_version, v.minor_version)
            });
        let shared = Rc::new(Self { conn, default_screen, caps, router: RefCell::new(X11EventRouter::default()) });
        X11_CONN.with(|slot| {
            *slot.borrow_mut() = Some(Rc::downgrade(&shared));
        });
        Some(shared)
    }

    #[doc(hidden)] pub fn resolve_screen(&self, requested: Option<usize>) -> usize {
        requested
            .filter(|&idx| idx < self.conn.setup().roots.len())
            .unwrap_or(self.default_screen)
    }

    #[doc(hidden)] pub fn register_slot(&self, host_id: u64, clip_win: u32, container_win: u32) {
        self.router.borrow_mut().register_slot(host_id, clip_win, container_win);
    }

    #[doc(hidden)] pub fn unregister_slot(&self, clip_win: u32, container_win: u32) {
        self.router.borrow_mut().unregister_slot(clip_win, container_win);
    }

    #[doc(hidden)] pub fn unregister_host(&self, host_id: u64) {
        self.router.borrow_mut().unregister_host(host_id);
    }

    /// Drains all pending X11 events from the shared connection, routes every notification into
    /// its owning host window's queue, and returns only the events belonging to `host_id`.
    #[doc(hidden)] pub fn pump_and_take_events(&self, host_id: u64) -> X11HostEventBatch {
        let mut router = self.router.borrow_mut();
        while let Ok(Some(ev)) = self.conn.poll_for_event() {
            match ev {
                XEvent::CreateNotify(e) => router.route(X11RoutedEvent::ChildAttached {
                    container_win: e.parent,
                    child_win: e.window,
                }),
                XEvent::ReparentNotify(e) => router.route(X11RoutedEvent::ChildAttached {
                    container_win: e.parent,
                    child_win: e.window,
                }),
                XEvent::DestroyNotify(e) => {
                    router.route(X11RoutedEvent::ClipDestroyed { clip_win: e.window })
                }
                _ => {}
            }
        }
        router.take_for_host(host_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum X11InputMode {
    Full,
    Cutout,
    Empty,
}

fn to_x11_rects(rects: &[X11ShapeRect]) -> Vec<Rectangle> {
    rects
        .iter()
        .map(|r| Rectangle { x: r.x, y: r.y, width: r.w, height: r.h })
        .collect()
}

fn ignore_void(res: Result<VoidCookie<'_>, ConnectionError>) {
    if let Ok(cookie) = res {
        cookie.ignore_error();
    }
}

/// Per-slot X11 RAII container owning `(clip_win, container_win)` parented to a live host window.
#[doc(hidden)] pub struct X11Slot {
    conn: Rc<SharedX11Conn>,
    host_display: RawDisplayHandle,
    parent_win: u32,
    screen_idx: usize,
    clip_win: u32,
    container_win: u32,
    alive: bool,
    mapped: bool,
    hit_enabled: bool,
    inner_size: (u32, u32),
    last_container_shape: Option<Vec<X11ShapeRect>>,
    last_clip_shape: Option<Vec<X11ShapeRect>>,
    last_input_mode: X11InputMode,
    // Keeps winit's owned X11 display connection (`XConnection` / `Display*`) alive for the
    // lifetime of any borrowed `DisplayHandle<'_>`.
    owned_display: Option<OwnedDisplayHandle>,
}

impl X11Slot {
    #[doc(hidden)] pub fn create(
        conn: Rc<SharedX11Conn>,
        owned_display: OwnedDisplayHandle,
        host_display: RawDisplayHandle,
        parent_win: u32,
        screen_idx: usize,
        initial_clip: X11Rect,
        initial_inner: X11Rect,
    ) -> Option<Self> {
        let clip_win = conn.conn.generate_id().ok()?;
        let container_win = conn.conn.generate_id().ok()?;
        let (cx, cy, cw, ch) = initial_clip.to_create_geometry();
        let (ix, iy, iw, ih) = initial_inner.to_create_geometry();

        // Depth 0 (`COPY_DEPTH_FROM_PARENT`) and visual 0 (`COPY_FROM_PARENT`) inherit the host
        // window's depth, visual, and colormap (including 32-bit ARGB visuals) cleanly.
        let clip_aux = CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        conn.conn
            .create_window(
                0,
                clip_win,
                parent_win,
                cx,
                cy,
                cw,
                ch,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &clip_aux,
            )
            .ok()?
            .check()
            .ok()?;

        let cont_aux = CreateWindowAux::new()
            .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY);
        let cont_ok = conn
            .conn
            .create_window(
                0,
                container_win,
                clip_win,
                ix,
                iy,
                iw,
                ih,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &cont_aux,
            )
            .ok()
            .and_then(|c| c.check().ok())
            .is_some();
        if !cont_ok {
            ignore_void(conn.conn.destroy_window(clip_win));
            conn.conn.flush().ok();
            return None;
        }

        // Keep `container_win` mapped inside `clip_win` so mapping/unmapping `clip_win` toggles
        // visibility atomically without disturbing child window map state.
        ignore_void(conn.conn.map_window(container_win));
        conn.conn.flush().ok();
        conn.register_slot(u64::from(parent_win), clip_win, container_win);

        Some(Self {
            conn,
            host_display,
            parent_win,
            screen_idx,
            clip_win,
            container_win,
            alive: true,
            mapped: false,
            hit_enabled: true,
            inner_size: (u32::from(iw), u32::from(ih)),
            last_container_shape: None,
            last_clip_shape: None,
            last_input_mode: X11InputMode::Full,
            owned_display: Some(owned_display),
        })
    }

    #[inline]
    #[doc(hidden)] pub fn is_alive(&self) -> bool {
        self.alive
    }

    #[inline]
    #[doc(hidden)] pub fn clip_win(&self) -> u32 {
        self.clip_win
    }

    #[inline]
    #[doc(hidden)] pub fn container_win(&self) -> u32 {
        self.container_win
    }

    #[inline]
    #[doc(hidden)] pub fn is_in_parent(&self, parent_win: u32) -> bool {
        self.alive && self.parent_win == parent_win
    }

    #[inline]
    #[doc(hidden)] pub fn is_mapped(&self) -> bool {
        self.alive && self.mapped
    }

    #[doc(hidden)] pub fn take_owned_display(&mut self) -> Option<OwnedDisplayHandle> {
        self.owned_display.take()
    }

    #[doc(hidden)] pub fn verify_clip_alive(&self) -> bool {
        self.alive
            && self
                .conn
                .conn
                .query_tree(self.clip_win)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some()
    }

    #[doc(hidden)] pub fn mark_destroyed_externally(&mut self) {
        self.alive = false;
        self.mapped = false;
        self.conn.unregister_slot(self.clip_win, self.container_win);
    }

    #[doc(hidden)] pub fn raw_display_handle(&self) -> Result<RawDisplayHandle, HandleError> {
        if !self.alive {
            return Err(HandleError::Unavailable);
        }
        Ok(self.host_display)
    }

    #[doc(hidden)] pub fn raw_window_handle(&self) -> Result<RawWindowHandle, HandleError> {
        if !self.alive {
            return Err(HandleError::Unavailable);
        }
        match self.host_display {
            RawDisplayHandle::Xlib(_) => {
                Ok(RawWindowHandle::Xlib(XlibWindowHandle::new(c_ulong::from(self.container_win))))
            }
            RawDisplayHandle::Xcb(_) => NonZeroU32::new(self.container_win)
                .map(|w| RawWindowHandle::Xcb(XcbWindowHandle::new(w)))
                .ok_or(HandleError::Unavailable),
            _ => Err(HandleError::Unavailable),
        }
    }

    #[doc(hidden)] pub fn has_subviews(&self) -> bool {
        if !self.alive {
            return false;
        }
        self.conn
            .conn
            .query_tree(self.container_win)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|tree| !tree.children.is_empty())
    }

    /// Reparents `clip_win` onto `new_parent` when both windows share the same X11 connection and
    /// screen, preserving any app-owned child windows inside `container_win`.
    #[doc(hidden)] pub fn try_reparent(
        &mut self,
        conn: &Rc<SharedX11Conn>,
        owned_display: &OwnedDisplayHandle,
        host_display: RawDisplayHandle,
        new_parent: u32,
        screen_idx: usize,
        initial_clip: X11Rect,
    ) -> bool {
        if !self.alive
            || !Rc::ptr_eq(&self.conn, conn)
            || self.screen_idx != screen_idx
        {
            return false;
        }
        if self.parent_win == new_parent {
            self.host_display = host_display;
            self.owned_display = Some(owned_display.clone());
            return true;
        }
        if self.mapped {
            ignore_void(self.conn.conn.unmap_window(self.clip_win));
            self.mapped = false;
        }
        let (x, y, _, _) = initial_clip.to_create_geometry();
        let ok = self
            .conn
            .conn
            .reparent_window(self.clip_win, new_parent, x, y)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some();
        if ok {
            self.parent_win = new_parent;
            self.host_display = host_display;
            self.owned_display = Some(owned_display.clone());
            self.conn.register_slot(u64::from(new_parent), self.clip_win, self.container_win);
        }
        ok
    }

    #[doc(hidden)] pub fn apply_state(
        &mut self,
        diff: X11SlotDiff,
        next: &X11AppliedState,
    ) {
        if !self.alive {
            return;
        }
        let c = &self.conn.conn;
        let caps = self.conn.caps;

        if diff.inner_changed || diff.newly_shown {
            let (ix, iy, iw, ih) = next.inner_rect.to_configure_geometry();
            let aux = ConfigureWindowAux::new().x(ix).y(iy).width(iw).height(ih);
            ignore_void(c.configure_window(self.container_win, &aux));
            self.inner_size = (iw, ih);
            self.resize_direct_children();
        }

        if caps.shape_bounding
            && (diff.container_shape_changed || next.container_shape != self.last_container_shape)
        {
            match &next.container_shape {
                Some(rects) => {
                    let xrects = to_x11_rects(rects);
                    ignore_void(c.shape_rectangles(
                        SO::SET,
                        SK::BOUNDING,
                        ClipOrdering::YX_BANDED,
                        self.container_win,
                        0,
                        0,
                        &xrects,
                    ));
                }
                None => {
                    ignore_void(c.shape_mask(
                        SO::SET,
                        SK::BOUNDING,
                        self.container_win,
                        0,
                        0,
                        x11::NONE,
                    ));
                }
            }
            self.last_container_shape = next.container_shape.clone();
        }

        if diff.clip_changed || diff.newly_shown {
            let (cx, cy, cw, ch) = next.clip_rect.to_configure_geometry();
            let aux = ConfigureWindowAux::new().x(cx).y(cy).width(cw).height(ch);
            ignore_void(c.configure_window(self.clip_win, &aux));
        }

        let clip_shape_dirty =
            diff.clip_shape_changed || next.clip_shape != self.last_clip_shape;
        if caps.shape_bounding && clip_shape_dirty {
            match &next.clip_shape {
                Some(rects) => {
                    let xrects = to_x11_rects(rects);
                    ignore_void(c.shape_rectangles(
                        SO::SET,
                        SK::BOUNDING,
                        ClipOrdering::UNSORTED,
                        self.clip_win,
                        0,
                        0,
                        &xrects,
                    ));
                }
                None => {
                    ignore_void(c.shape_mask(
                        SO::SET,
                        SK::BOUNDING,
                        self.clip_win,
                        0,
                        0,
                        x11::NONE,
                    ));
                }
            }
            self.last_clip_shape = next.clip_shape.clone();
        }

        if caps.shape_input {
            let want_mode = if !next.hit_enabled {
                X11InputMode::Empty
            } else if next.clip_shape.is_some() {
                X11InputMode::Cutout
            } else {
                X11InputMode::Full
            };
            if want_mode != self.last_input_mode
                || diff.hit_changed
                || (want_mode == X11InputMode::Cutout && clip_shape_dirty)
                || diff.newly_shown
            {
                match want_mode {
                    X11InputMode::Empty => {
                        ignore_void(c.shape_rectangles(
                            SO::SET,
                            SK::INPUT,
                            ClipOrdering::UNSORTED,
                            self.clip_win,
                            0,
                            0,
                            &[],
                        ));
                    }
                    X11InputMode::Cutout => {
                        let xrects = next
                            .clip_shape
                            .as_deref()
                            .map(to_x11_rects)
                            .unwrap_or_default();
                        ignore_void(c.shape_rectangles(
                            SO::SET,
                            SK::INPUT,
                            ClipOrdering::UNSORTED,
                            self.clip_win,
                            0,
                            0,
                            &xrects,
                        ));
                    }
                    X11InputMode::Full => {
                        ignore_void(c.shape_mask(
                            SO::SET,
                            SK::INPUT,
                            self.clip_win,
                            0,
                            0,
                            x11::NONE,
                        ));
                    }
                }
                self.last_input_mode = want_mode;
            }
        }

        self.hit_enabled = next.hit_enabled;
        if !self.mapped {
            ignore_void(c.map_window(self.clip_win));
            self.mapped = true;
        }
    }

    #[doc(hidden)] pub fn resize_direct_children(&self) {
        if !self.alive {
            return;
        }
        let Ok(cookie) = self.conn.conn.query_tree(self.container_win) else {
            return;
        };
        let Ok(tree) = cookie.reply() else {
            return;
        };
        let (w, h) = self.inner_size;
        let aux = ConfigureWindowAux::new().x(0).y(0).width(w).height(h);
        for child in tree.children {
            ignore_void(self.conn.conn.configure_window(child, &aux));
        }
    }

    #[doc(hidden)] pub fn resize_child(&self, child: u32) {
        if !self.alive {
            return;
        }
        let (w, h) = self.inner_size;
        let aux = ConfigureWindowAux::new().x(0).y(0).width(w).height(h);
        ignore_void(self.conn.conn.configure_window(child, &aux));
    }

    /// Hides (unmaps) `clip_win` while keeping it parented to `parent_win` so `in_window()` stays
    /// `true` across unmounts, modals, and temporary occlusion.
    #[doc(hidden)] pub fn hide(&mut self) -> bool {
        if !self.alive {
            return false;
        }
        let had_focus = self.holds_focus();
        if self.mapped {
            ignore_void(self.conn.conn.unmap_window(self.clip_win));
            self.mapped = false;
        }
        had_focus
    }

    /// Hands X11 keyboard focus into the first (`Forward`) or last (`Backward`) direct child
    /// window of `container_win`, falling back to `container_win` itself when `declared_occupied`
    /// is set without a direct child window.
    #[doc(hidden)] pub fn enter_focus(&self, dir: FocusDir, declared_occupied: bool) -> bool {
        if !self.alive || !self.mapped || !self.hit_enabled {
            return false;
        }
        let children = self
            .conn
            .conn
            .query_tree(self.container_win)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|t| t.children)
            .unwrap_or_default();
        let target = if dir.is_backward() {
            children.last().copied()
        } else {
            children.first().copied()
        }
        .or_else(|| declared_occupied.then_some(self.container_win));
        let Some(target) = target else {
            return false;
        };
        self.conn
            .conn
            .set_input_focus(InputFocus::PARENT, target, x11::CURRENT_TIME)
            .ok()
            .and_then(|c| c.check().ok())
            .is_some()
    }

    /// Whether the X server's current keyboard focus window lies inside `clip_win` or
    /// `container_win`.
    #[doc(hidden)] pub fn holds_focus(&self) -> bool {
        if !self.alive {
            return false;
        }
        let Some(focus) = current_input_focus(&self.conn.conn) else {
            return false;
        };
        self.contains_focus_window(focus)
    }

    #[doc(hidden)] pub fn contains_focus_window(&self, focus_win: u32) -> bool {
        if !self.alive || focus_win == 0 {
            return false;
        }
        let mut cur = focus_win;
        for _ in 0..MAX_FOCUS_TREE_DEPTH {
            if cur == self.clip_win || cur == self.container_win {
                return true;
            }
            if cur == self.parent_win || cur == 0 {
                return false;
            }
            let Some(tree) = self
                .conn
                .conn
                .query_tree(cur)
                .ok()
                .and_then(|c| c.reply().ok())
            else {
                return false;
            };
            if tree.parent == 0 || tree.parent == tree.root || tree.parent == cur {
                return false;
            }
            cur = tree.parent;
        }
        false
    }

    #[doc(hidden)] pub fn destroy_now(&mut self) {
        if !self.alive {
            return;
        }
        self.alive = false;
        self.mapped = false;
        self.conn.unregister_slot(self.clip_win, self.container_win);
        let c = &self.conn.conn;
        ignore_void(c.unmap_window(self.clip_win));
        ignore_void(c.destroy_window(self.clip_win));
        c.flush().ok();
    }
}

impl Drop for X11Slot {
    fn drop(&mut self) {
        self.destroy_now();
    }
}

#[doc(hidden)] pub fn current_input_focus(conn: &XcbConn) -> Option<u32> {
    let reply = conn.get_input_focus().ok()?.reply().ok()?;
    (reply.focus > 1).then_some(reply.focus)
}

#[doc(hidden)] pub fn reclaim_focus_to_parent(conn: &XcbConn, parent_win: u32) {
    ignore_void(conn.set_input_focus(InputFocus::PARENT, parent_win, x11::CURRENT_TIME));
    conn.flush().ok();
}

#[doc(hidden)] pub fn query_parent_child_order(conn: &XcbConn, parent_win: u32) -> Vec<u32> {
    conn.query_tree(parent_win)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|t| t.children)
        .unwrap_or_default()
}

#[doc(hidden)] pub fn apply_z_order_steps(conn: &XcbConn, steps: &[(u32, u32)]) {
    for &(win, sibling) in steps {
        let aux = ConfigureWindowAux::new()
            .sibling(sibling)
            .stack_mode(StackMode::ABOVE);
        ignore_void(conn.configure_window(win, &aux));
    }
}

#[doc(hidden)] pub fn flush_connection(conn: &XcbConn) {
    conn.flush().ok();
}

#[doc(hidden)] pub fn ensure_x11_slot(
    inner: &super::super::NativeViewInner,
    conn: &Rc<SharedX11Conn>,
    owned_display: &OwnedDisplayHandle,
    host_display: RawDisplayHandle,
    parent_win: u32,
    screen_idx: usize,
    initial_clip: X11Rect,
    initial_inner: X11Rect,
) -> bool {
    let reused = inner.backend.with_state_mut(|st| match st {
        super::backend::BackendState::X11(slot) if slot.is_alive() => {
            slot.try_reparent(conn, owned_display, host_display, parent_win, screen_idx, initial_clip)
        }
        _ => false,
    });
    if reused {
        return true;
    }
    let Some(created) = X11Slot::create(
        Rc::clone(conn),
        owned_display.clone(),
        host_display,
        parent_win,
        screen_idx,
        initial_clip,
        initial_inner,
    ) else {
        return false;
    };
    inner.backend.replace_state(super::backend::BackendState::X11(created));
    true
}
