//! Per-window Linux coordinator (`NativeViews`) driving lazy X11 (`x11rb` + `shape`) and Wayland
//! (`wl_subsurface` on `SharedGlobals`) native view hosting and deferred focus handoff.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use rune_wayland::protocol::wl_surface::WlSurface;
use winit::event_loop::OwnedDisplayHandle;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::raw_window_handle::{WaylandDisplayHandle, WaylandWindowHandle};

use crate::platform::layer_shell::SharedGlobals;

use super::super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::super::{NativeViewDraw, NativeViewId, NativeViewInner, dedup_last_indices, upgrade_inner};
use super::backend::BackendState;
use super::plan::{
    WaylandAppliedState, WaylandSlotPlan, plan_wayland_slot, shown_matches_wayland_draws,
};
use super::wayland::{borrow_parent_surface, desync_wayland_slots, ensure_wayland_slot};
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use super::plan::{
    X11AppliedState, X11SlotDiff, X11SlotPlan, clip_and_inner_physical, plan_x11_slot,
    shown_matches_x11_draws, x11_z_order_matches, x11_z_order_steps,
};
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use super::events::X11RoutedEvent;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use super::x11::{
    SharedX11Conn, apply_z_order_steps, current_input_focus, ensure_x11_slot, flush_connection,
    query_parent_child_order, reclaim_focus_to_parent,
};

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
struct X11Tracked {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    applied: Option<X11AppliedState>,
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
struct X11Host {
    conn: Rc<SharedX11Conn>,
    owned_display: OwnedDisplayHandle,
    host_display: RawDisplayHandle,
    parent_win: u32,
    screen_idx: usize,
    tracked: Vec<X11Tracked>,
    shown: Vec<X11AppliedState>,
    last_hosted_focus: Option<NativeViewId>,
}

struct WaylandTracked {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    applied: Option<WaylandAppliedState>,
}

struct WaylandHost {
    globals: Arc<SharedGlobals>,
    owned_display: OwnedDisplayHandle,
    display: WaylandDisplayHandle,
    parent_ptr: usize,
    parent_surface: WlSurface,
    tracked: Vec<WaylandTracked>,
    shown: Vec<WaylandAppliedState>,
    pending_desync: bool,
}

#[derive(Default)]
enum ActiveHost {
    #[default]
    None,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    X11(X11Host),
    Wayland(WaylandHost),
}

/// Concrete per-window Linux coordinator stored behind [`super::NativeViews`]'s lazy hook shell.
#[doc(hidden)] pub struct NativeViewsInner {
    host: ActiveHost,
    owned_display: Option<OwnedDisplayHandle>,
    inbox: Rc<FocusInbox>,
    pending_focus: RefCell<Option<ResponderCommand>>,
    wake: RefCell<Option<Rc<dyn Fn()>>>,
}

impl Default for NativeViewsInner {
    fn default() -> Self {
        Self {
            host: ActiveHost::None,
            owned_display: None,
            inbox: Rc::new(FocusInbox::default()),
            pending_focus: RefCell::new(None),
            wake: RefCell::new(None),
        }
    }
}

impl NativeViewsInner {
    /// Stores winit's owned display handle (from `ActiveEventLoop::owned_display_handle`) so
    /// backed slots keep the underlying `wl_display` / X11 `Display` alive for the entire
    /// lifetime of any borrowed `DisplayHandle<'_>`.
    #[doc(hidden)] pub fn set_owned_display(&mut self, display: OwnedDisplayHandle) {
        self.owned_display = Some(display);
    }

    /// Installs the event-loop wake callback triggered when a hosted native view emits a focus
    /// event or schedules a deferred responder command.
    #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inbox.set_wake(Some(Rc::clone(&wake)));
        *self.wake.borrow_mut() = Some(wake);
    }

    fn trigger_wake(&self) {
        let wake = self.wake.borrow().clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Queues a deferred focus handoff command (`Enter` or `Reclaim`) executed on the next
    /// event-loop turn via [`Self::poll`], never synchronously during frame build or present.
    #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
        *self.pending_focus.borrow_mut() = Some(cmd);
        self.trigger_wake();
    }

    /// Drains all inbound focus events emitted by hosted native views in this window.
    #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        self.inbox.take_all()
    }

    /// Whether X11 keyboard focus currently sits inside a hosted native view in this window.
    /// Always `false` on Wayland (where core `wl_subsurface` does not take separate keyboard
    /// focus from the host window).
    #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let ActiveHost::X11(x11) = &self.host {
            if x11.shown.is_empty() {
                return false;
            }
            return x11.find_focused_slot().is_some();
        }
        false
    }

    /// Schedules reclaiming X11 keyboard focus back to Rune's host window after a pointer press
    /// lands outside hosted child windows, unless a newer `Enter` command is already queued.
    #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
        if matches!(
            *self.pending_focus.borrow(),
            Some(ResponderCommand::Enter { .. })
        ) {
            return;
        }
        self.schedule_focus(ResponderCommand::Reclaim { view: None });
    }

    /// Called when the host top-level window gains or loses focus; detects direct X11 click-ins
    /// into hosted child windows when the host receives `FocusOut`.
    #[doc(hidden)] pub fn on_host_focus_change(&mut self, focused: bool) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let ActiveHost::X11(x11) = &mut self.host {
            if x11.shown.is_empty() {
                x11.last_hosted_focus = None;
                return;
            }
            if focused {
                x11.last_hosted_focus = None;
            } else if let Some(view) = x11.find_focused_slot()
                && x11.last_hosted_focus != Some(view)
            {
                x11.last_hosted_focus = Some(view);
                self.inbox.push(PlatformFocusEvent::ClickedIn { view });
            }
        }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let _ = focused;
    }

    /// Executes any queued deferred focus command and polls X11 child-window notifications
    /// (`CreateNotify` / `ReparentNotify` auto-resize and `DestroyNotify`). Zero-syscall fast
    /// path when idle with no active X11 slots and no pending focus command.
    #[doc(hidden)] pub fn poll(&mut self) {
        let cmd = self.pending_focus.borrow_mut().take();
        if let Some(cmd) = cmd {
            self.execute_focus_command(cmd);
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let ActiveHost::X11(x11) = &mut self.host {
            if !x11.tracked.is_empty() {
                x11.poll_events();
            }
        }
    }

    fn execute_focus_command(&mut self, cmd: ResponderCommand) {
        match &mut self.host {
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            ActiveHost::X11(x11) => match cmd {
                ResponderCommand::Enter { view, dir, seq } => {
                    let entered = x11.enter_slot(view, dir);
                    if entered {
                        x11.last_hosted_focus = Some(view);
                        self.inbox.push(PlatformFocusEvent::Entered { view, seq });
                    } else {
                        reclaim_focus_to_parent(&x11.conn.conn, x11.parent_win);
                        x11.last_hosted_focus = None;
                        self.inbox.push(PlatformFocusEvent::Refused { view, seq });
                    }
                }
                ResponderCommand::Reclaim { view } => {
                    if x11.should_reclaim(view) {
                        reclaim_focus_to_parent(&x11.conn.conn, x11.parent_win);
                        x11.last_hosted_focus = None;
                    }
                }
            },
            ActiveHost::Wayland(_) | ActiveHost::None => match cmd {
                ResponderCommand::Enter { view, seq, .. } => {
                    // Core Wayland `wl_subsurface` does not support programmatic `wl_keyboard`
                    // focus transfer; explicitly refuse so Rune keeps keyboard focus and its
                    // default focus ring.
                    self.inbox.push(PlatformFocusEvent::Refused { view, seq });
                }
                ResponderCommand::Reclaim { .. } => {}
            },
        }
    }

    /// Synchronizes hosted X11 child windows or Wayland subsurfaces inside `window` to match
    /// `draws` at window backing `scale`.
    #[doc(hidden)] pub fn sync(
        &mut self,
        window: &winit::window::Window,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        if draws.is_empty() && matches!(self.host, ActiveHost::None) {
            return;
        }
        use winit::platform::wayland::WindowExtWayland;
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        use winit::platform::x11::WindowExtX11;

        if let (Some(wl_disp), Some(wl_surf)) =
            (window.wayland_display_ptr(), window.wayland_surface_ptr())
        {
            self.sync_wayland(
                WaylandDisplayHandle::new(wl_disp),
                WaylandWindowHandle::new(wl_surf),
                draws,
                scale,
            );
            return;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(xwin) = window.x11_window_id() {
            if let Ok(display) = window.display_handle().map(|h| h.as_raw()) {
                self.sync_x11(display, xwin, window.x11_screen_id(), draws);
                return;
            }
        }
        self.detach_all();
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    fn sync_x11(
        &mut self,
        host_display: RawDisplayHandle,
        parent_win: u32,
        screen: Option<usize>,
        draws: &[NativeViewDraw],
    ) {
        let needs_reset = !matches!(
            &self.host,
            ActiveHost::X11(x) if x.parent_win == parent_win
        );
        if needs_reset {
            self.detach_all();
            if draws.is_empty() {
                return;
            }
            let (Some(owned_display), Some(conn)) = (self.owned_display.clone(), SharedX11Conn::acquire()) else {
                return;
            };
            let screen_idx = conn.resolve_screen(screen);
            self.host = ActiveHost::X11(X11Host {
                conn,
                owned_display,
                host_display,
                parent_win,
                screen_idx,
                tracked: Vec::new(),
                shown: Vec::new(),
                last_hosted_focus: None,
            });
        }
        let ActiveHost::X11(x11) = &mut self.host else {
            return;
        };
        x11.host_display = host_display;
        x11.tracked.retain(|t| t.weak.strong_count() > 0);
        if draws.is_empty() && x11.shown.is_empty() {
            return;
        }
        if !x11.tracked.is_empty() {
            x11.poll_events();
        }
        let caps = x11.conn.caps;
        let needs_attach = draws.iter().any(|d| {
            upgrade_inner(d).is_some_and(|inner| {
                inner.backend.with_state(|st| {
                    !matches!(st, BackendState::X11(slot) if slot.is_in_parent(parent_win))
                })
            })
        });
        if shown_matches_x11_draws(&x11.shown, draws, caps) && !needs_attach {
            return;
        }

        let mut needs_reclaim = false;
        if draws.is_empty() {
            for entry in &mut x11.tracked {
                if entry.applied.take().is_some()
                    && let Some(inner) = entry.weak.upgrade()
                {
                    let had = inner.backend.with_state_mut(|st| match st {
                        BackendState::X11(slot) if slot.is_in_parent(parent_win) => slot.hide(),
                        _ => false,
                    });
                    needs_reclaim |= had;
                }
            }
            x11.shown.clear();
            flush_connection(&x11.conn.conn);
            if needs_reclaim {
                self.schedule_reclaim_on_rune_press();
            }
            return;
        }

        let winners = dedup_last_indices(draws);
        let mut next_shown = Vec::with_capacity(winners.len());
        let mut visible_clips = Vec::with_capacity(winners.len());
        let mut seen_visible = Vec::with_capacity(winners.len());

        for idx in winners {
            let draw = &draws[idx];
            let Some(inner) = upgrade_inner(draw) else {
                continue;
            };
            let (init_clip, init_inner) = clip_and_inner_physical(draw.rect, draw.clip);
            if !ensure_x11_slot(
                &inner, &x11.conn, &x11.owned_display, host_display, parent_win,
                x11.screen_idx, init_clip, init_inner,
            ) {
                continue;
            }
            let weak_inbox = Rc::downgrade(&self.inbox);
            *inner.inbox.borrow_mut() = Some(weak_inbox);

            match plan_x11_slot(draw, caps) {
                X11SlotPlan::Hidden(_) => {
                    if let Some(entry) = x11.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                        if entry.applied.take().is_some() {
                            let had = inner.backend.with_state_mut(|st| match st {
                                BackendState::X11(slot) => slot.hide(),
                                _ => false,
                            });
                            needs_reclaim |= had;
                        }
                    } else {
                        x11.tracked.push(X11Tracked {
                            id: draw.view_id,
                            weak: Rc::downgrade(&inner),
                            applied: None,
                        });
                    }
                }
                X11SlotPlan::Visible(state) => {
                    let prev =
                        if let Some(entry) = x11.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                            entry.applied.replace(state.clone())
                        } else {
                            x11.tracked.push(X11Tracked {
                                id: draw.view_id,
                                weak: Rc::downgrade(&inner),
                                applied: Some(state.clone()),
                            });
                            None
                        };
                    let diff = X11SlotDiff::compute(prev.as_ref(), &state);
                    let (clip_win, lost_focus) = inner.backend.with_state_mut(|st| match st {
                        BackendState::X11(slot) => {
                            let had_focus = diff.went_inert && slot.holds_focus();
                            slot.apply_state(diff, &state);
                            (Some(slot.clip_win()), had_focus)
                        }
                        _ => (None, false),
                    });
                    needs_reclaim |= lost_focus;
                    if let Some(cw) = clip_win {
                        visible_clips.push(cw);
                        seen_visible.push(draw.view_id);
                        next_shown.push(state);
                    }
                }
            }
        }

        // Hide previously shown slots absent from this frame (leaving them parented so
        // `in_window()` remains `true` across conditional unmounts and modal overlays).
        for entry in &mut x11.tracked {
            if !seen_visible.contains(&entry.id)
                && entry.applied.take().is_some()
                && let Some(inner) = entry.weak.upgrade()
            {
                let had = inner.backend.with_state_mut(|st| match st {
                    BackendState::X11(slot) if slot.is_in_parent(parent_win) => slot.hide(),
                    _ => false,
                });
                needs_reclaim |= had;
            }
        }

        if visible_clips.len() > 1 {
            let current = query_parent_child_order(&x11.conn.conn, parent_win);
            if !x11_z_order_matches(&current, &visible_clips) {
                let steps = x11_z_order_steps(&visible_clips);
                apply_z_order_steps(&x11.conn.conn, &steps);
            }
        }

        x11.shown = next_shown;
        flush_connection(&x11.conn.conn);
        if needs_reclaim {
            self.schedule_reclaim_on_rune_press();
        }
    }

    #[doc(hidden)] pub fn sync_wayland(
        &mut self,
        display: WaylandDisplayHandle,
        handle: WaylandWindowHandle,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        let parent_ptr = handle.surface.as_ptr() as usize;
        let needs_reset = !matches!(
            &self.host,
            ActiveHost::Wayland(wl) if wl.parent_ptr == parent_ptr && !wl.globals.is_dead()
        );
        if needs_reset {
            self.detach_all();
            if draws.is_empty() {
                return;
            }
            let (Some(owned_display), Some(globals)) = (self.owned_display.clone(), SharedGlobals::acquire_display(display)) else {
                return;
            };
            if globals.subcompositor().is_none() {
                return;
            }
            let Some(parent_surface) = borrow_parent_surface(&globals, handle) else {
                return;
            };
            self.host = ActiveHost::Wayland(WaylandHost {
                globals,
                owned_display,
                display,
                parent_ptr,
                parent_surface,
                tracked: Vec::new(),
                shown: Vec::new(),
                pending_desync: false,
            });
        }
        let ActiveHost::Wayland(wl) = &mut self.host else {
            return;
        };
        if wl.globals.is_dead() {
            self.detach_all();
            return;
        }
        wl.tracked.retain(|t| t.weak.strong_count() > 0);
        if draws.is_empty() && wl.shown.is_empty() {
            return;
        }
        let needs_attach = draws.iter().any(|d| {
            upgrade_inner(d).is_some_and(|inner| {
                inner.backend.with_state(|st| {
                    !matches!(st, BackendState::Wayland(slot) if slot.is_in_parent(parent_ptr))
                })
            })
        });
        if shown_matches_wayland_draws(&wl.shown, draws, scale) && !needs_attach {
            return;
        }

        if draws.is_empty() {
            for entry in &mut wl.tracked {
                if entry.applied.take().is_some()
                    && let Some(inner) = entry.weak.upgrade()
                {
                    inner.backend.with_state_mut(|st| {
                        if let BackendState::Wayland(slot) = st
                            && slot.is_in_parent(parent_ptr)
                        {
                            slot.hide();
                        }
                    });
                }
            }
            wl.shown.clear();
            wl.pending_desync = false;
            wl.globals.conn().flush().ok();
            return;
        }

        let winners = dedup_last_indices(draws);
        let mut next_shown = Vec::with_capacity(winners.len());
        let mut visible_surfaces: Vec<(Rc<NativeViewInner>, WlSurface)> =
            Vec::with_capacity(winners.len());
        let mut seen_visible = Vec::with_capacity(winners.len());

        for idx in winners {
            let draw = &draws[idx];
            let Some(inner) = upgrade_inner(draw) else {
                continue;
            };
            if !ensure_wayland_slot(&inner, &wl.globals, &wl.owned_display, wl.display, wl.parent_ptr) {
                continue;
            }
            let weak_inbox = Rc::downgrade(&self.inbox);
            *inner.inbox.borrow_mut() = Some(weak_inbox);

            match plan_wayland_slot(draw, scale) {
                WaylandSlotPlan::Hidden(_) => {
                    if let Some(entry) = wl.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                        if entry.applied.take().is_some() {
                            inner.backend.with_state_mut(|st| {
                                if let BackendState::Wayland(slot) = st {
                                    slot.hide();
                                }
                            });
                        }
                    } else {
                        wl.tracked.push(WaylandTracked {
                            id: draw.view_id,
                            weak: Rc::downgrade(&inner),
                            applied: None,
                        });
                    }
                }
                WaylandSlotPlan::Visible(state) => {
                    let applied_ok = inner.backend.with_state_mut(|st| match st {
                        BackendState::Wayland(slot) => {
                            if slot.apply_visible(&wl.parent_surface, &state) {
                                slot.surface().cloned()
                            } else {
                                None
                            }
                        }
                        _ => None,
                    });
                    if let Some(surf) = applied_ok {
                        if let Some(entry) = wl.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                            entry.applied = Some(state);
                        } else {
                            wl.tracked.push(WaylandTracked {
                                id: draw.view_id,
                                weak: Rc::downgrade(&inner),
                                applied: Some(state),
                            });
                        }
                        visible_surfaces.push((Rc::clone(&inner), surf));
                        seen_visible.push(draw.view_id);
                        next_shown.push(state);
                    }
                }
            }
        }

        // Hide previously shown slots absent from this frame (leaving their `wl_surface` live so
        // `in_window()` remains `true` across conditional unmounts and modals).
        for entry in &mut wl.tracked {
            if !seen_visible.contains(&entry.id)
                && entry.applied.take().is_some()
                && let Some(inner) = entry.weak.upgrade()
            {
                inner.backend.with_state_mut(|st| {
                    if let BackendState::Wayland(slot) = st
                        && slot.is_in_parent(parent_ptr)
                    {
                        slot.hide();
                    }
                });
            }
        }

        // Stack visible subsurfaces in back-to-front paint order above the host window surface.
        let mut prev_surface: &WlSurface = &wl.parent_surface;
        for (inner, surf) in &visible_surfaces {
            inner.backend.with_state_mut(|st| {
                if let BackendState::Wayland(slot) = st {
                    slot.ensure_sync();
                    if let Some(sub) = slot.subsurface() { sub.place_above(prev_surface); }
                }
            });
            prev_surface = surf;
        }

        wl.shown = next_shown;
        wl.pending_desync = !wl.shown.is_empty();
        wl.globals.conn().flush().ok();
    }

    /// Detaches and destroys every hosted container attached to this window without destroying
    /// live [`NativeView`](super::super::NativeView) handles (returning them to the unbacked
    /// state so they can lazily back again if mounted in a new window).
    /// Switches staged Wayland subsurfaces to desynchronized mode after a parent commit.
    #[doc(hidden)] pub fn after_present(&mut self) {
        if let ActiveHost::Wayland(wl) = &mut self.host && std::mem::take(&mut wl.pending_desync) {
            desync_wayland_slots(&wl.globals, wl.parent_ptr, wl.tracked.iter().filter(|t| t.applied.is_some()).map(|t| &t.weak));
        }
    }

    #[doc(hidden)] pub fn detach_all(&mut self) { self.detach_inner(false); }

    /// Detaches every hosted container whose host window was already destroyed externally,
    /// skipping dead-XID X11 requests while cleaning up bookkeeping and Wayland subsurfaces.
    #[doc(hidden)] pub fn detach_destroyed(&mut self) { self.detach_inner(true); }

    fn detach_inner(&mut self, host_destroyed: bool) {
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let _ = host_destroyed;
        *self.pending_focus.borrow_mut() = None;
        match std::mem::take(&mut self.host) {
            ActiveHost::None => {}
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            ActiveHost::X11(mut x11) => {
                for entry in x11.tracked.drain(..) {
                    if let Some(inner) = entry.weak.upgrade() {
                        if host_destroyed {
                            inner.backend.detach_destroyed_x11_parent(x11.parent_win);
                        } else {
                            let _had = inner.backend.detach_if_in_x11_parent(x11.parent_win);
                        }
                    }
                }
                x11.conn.unregister_host(u64::from(x11.parent_win));
                if !host_destroyed { flush_connection(&x11.conn.conn); }
            }
            ActiveHost::Wayland(mut wl) => {
                for entry in wl.tracked.drain(..) {
                    if let Some(inner) = entry.weak.upgrade() {
                        inner.backend.detach_if_in_wayland_parent(wl.parent_ptr);
                    }
                }
                if !wl.globals.is_dead() { wl.globals.conn().flush().ok(); }
            }
        }
    }
}

impl Drop for NativeViewsInner {
    fn drop(&mut self) {
        self.detach_all();
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
impl X11Host {
    fn poll_events(&mut self) {
        let batch = self.conn.pump_and_take_events(u64::from(self.parent_win));
        if batch.events.is_empty() && !batch.needs_reconcile {
            return;
        }
        let mut dirty = false;
        for ev in batch.events {
            match ev {
                X11RoutedEvent::ChildAttached { container_win, child_win } => {
                    dirty |= self.resize_child_in_container(container_win, child_win);
                }
                X11RoutedEvent::ClipDestroyed { clip_win } => {
                    for entry in &mut self.tracked {
                        if let Some(inner) = entry.weak.upgrade() {
                            inner.backend.with_state_mut(|st| {
                                if let BackendState::X11(slot) = st
                                    && slot.clip_win() == clip_win
                                {
                                    slot.mark_destroyed_externally();
                                    entry.applied = None;
                                }
                            });
                        }
                    }
                }
            }
        }
        if batch.needs_reconcile {
            self.reconcile_all_tracked();
            dirty = true;
        }
        if dirty {
            flush_connection(&self.conn.conn);
        }
    }

    fn reconcile_all_tracked(&mut self) {
        for entry in &mut self.tracked {
            let Some(inner) = entry.weak.upgrade() else {
                continue;
            };
            inner.backend.with_state_mut(|st| {
                if let BackendState::X11(slot) = st && slot.is_alive() {
                    if !slot.verify_clip_alive() {
                        slot.mark_destroyed_externally();
                        entry.applied = None;
                    } else {
                        slot.resize_direct_children();
                    }
                }
            });
        }
    }

    fn resize_child_in_container(&self, parent: u32, child: u32) -> bool {
        let mut resized = false;
        for entry in &self.tracked {
            if let Some(inner) = entry.weak.upgrade() {
                inner.backend.with_state(|st| {
                    if let BackendState::X11(slot) = st && slot.container_win() == parent {
                        slot.resize_child(child);
                        resized = true;
                    }
                });
            }
        }
        resized
    }

    fn find_focused_slot(&self) -> Option<NativeViewId> {
        let focus_win = current_input_focus(&self.conn.conn)?;
        for entry in &self.tracked {
            if entry.applied.is_none() {
                continue;
            }
            let Some(inner) = entry.weak.upgrade() else {
                continue;
            };
            let inside = inner.backend.with_state(|st| match st {
                BackendState::X11(slot) => slot.is_mapped() && slot.contains_focus_window(focus_win),
                _ => false,
            });
            if inside {
                return Some(entry.id);
            }
        }
        None
    }

    fn enter_slot(&self, view: NativeViewId, dir: super::super::focus::FocusDir) -> bool {
        let Some(entry) = self.tracked.iter().find(|t| t.id == view && t.applied.is_some()) else {
            return false;
        };
        let Some(inner) = entry.weak.upgrade() else {
            return false;
        };
        let declared_occupied = inner.occupied.get();
        inner.backend.with_state(|st| match st {
            BackendState::X11(slot) => slot.enter_focus(dir, declared_occupied),
            _ => false,
        })
    }

    fn should_reclaim(&self, view: Option<NativeViewId>) -> bool {
        let Some(focus_win) = current_input_focus(&self.conn.conn) else {
            return false;
        };
        if focus_win == self.parent_win {
            return false;
        }
        self.tracked.iter().any(|entry| {
            view.is_none_or(|target| entry.id == target)
                && entry.weak.upgrade().is_some_and(|inner| {
                    inner.backend.with_state(|st| match st {
                        BackendState::X11(slot) => slot.contains_focus_window(focus_win),
                        _ => false,
                    })
                })
        })
    }
}
