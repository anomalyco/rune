//! Per-parent-window [`PopupHost`] coordinating anchored popup chains on a single UI thread.

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::WindowHandle;

mod backend;
#[cfg(test)]
pub(crate) use backend::{BackendEvent, BackendOpenRequest, PopupBackend};
#[cfg(not(test))]
use backend::{BackendEvent, BackendOpenRequest};
use backend::HostBackend;
#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
use backend::UnsupportedBackend;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use backend::WaylandBackend;

use super::machine::{
    PopupEffect, PopupEvent, PopupState, SerialTracker, SerialValidation, step,
};
use super::placement::{PopupPlacement, sanitize_scale_factor};
use super::types::{
    MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST, PopupAnchorRect, PopupDismissReason,
    PopupFallbackReason, PopupGrabPolicy, PopupHandle, PopupId, PopupInputKind,
    PopupNotification, PopupOutcome, PopupParent, PopupSerial, PopupSpec,
};

/// Monotonic id generator so multiple `PopupHost` instances on one `wl_display` never share event
/// mailboxes.
static NEXT_HOST_ID: AtomicU64 = AtomicU64::new(1);

struct PopupEntry {
    state: PopupState,
    parent: PopupParent,
    depth: usize,
    dismiss_on_outside_click: bool,
    dismiss_on_escape: bool,
    dismiss_on_parent_deactivate: bool,
    return_focus_on_dismiss: bool,
    held_focus_in_subtree: bool,
}

/// UI-thread owner of out-of-window anchored popups for a single parent window.
///
/// Enforces the single-dispatcher invariant (`!Send`, `!Sync`): every open, reposition, event drain,
/// and dismissal runs synchronously on the main event-loop thread, keeping one source of focus,
/// scale, and IME per parent window.
pub struct PopupHost {
    parent: Option<WindowHandle>,
    scale_factor: f32,
    next_popup_id: u64,
    next_reposition_token: u32,
    serials: SerialTracker,
    last_observed_wire_serial: Option<(u32, u32, PopupInputKind)>,
    entries: HashMap<PopupId, PopupEntry>,
    order: Vec<PopupId>,
    notifications: Vec<PopupNotification>,
    pending_parent_focus_restore: bool,
    backend: HostBackend,
    _not_send_sync: PhantomData<*const ()>,
}

impl fmt::Debug for PopupHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PopupHost")
            .field("scale_factor", &self.scale_factor)
            .field("live_count", &self.order.len())
            .field("serial_generation", &self.serials.generation())
            .finish_non_exhaustive()
    }
}

impl Default for PopupHost {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupHost {
    /// Creates an unbound [`PopupHost`] (call [`Self::bind_window`] before opening native popups).
    pub fn new() -> Self {
        let _host_id = NEXT_HOST_ID.fetch_add(1, Ordering::Relaxed);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let backend = HostBackend::Wayland(WaylandBackend::new(_host_id));
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let backend = HostBackend::Unsupported(UnsupportedBackend);
        Self::from_backend(backend)
    }

    /// Creates a [`PopupHost`] bound to `parent` and attaches input-serial tracking where available.
    pub fn for_window(parent: WindowHandle) -> Self {
        let mut host = Self::new();
        host.bind_window(parent);
        host
    }

    #[cfg(test)]
    pub(crate) fn with_mock_backend(backend: Box<dyn PopupBackend>) -> Self {
        Self::from_backend(HostBackend::Mock(backend))
    }

    fn from_backend(backend: HostBackend) -> Self {
        Self {
            parent: None,
            scale_factor: 1.0,
            next_popup_id: 1,
            next_reposition_token: 1,
            serials: SerialTracker::new(),
            last_observed_wire_serial: None,
            entries: HashMap::new(),
            order: Vec::new(),
            notifications: Vec::new(),
            pending_parent_focus_restore: false,
            backend,
            _not_send_sync: PhantomData,
        }
    }

    /// Binds (or rebinds) this host to a parent [`WindowHandle`], dismissing any popups belonging
    /// to an earlier parent surface and invalidating stale input serials.
    pub fn bind_window(&mut self, parent: WindowHandle) {
        if self.has_live_popups() {
            self.dismiss_all(PopupDismissReason::ParentClosed);
        }
        self.serials.invalidate_all();
        self.last_observed_wire_serial = None;
        self.backend.as_mut().attach_parent(&parent);
        self.parent = Some(parent);
    }

    /// Returns the bound parent [`WindowHandle`], if any.
    pub fn parent_window(&self) -> Option<&WindowHandle> { self.parent.as_ref() }

    /// True when the bound parent window currently supports native anchored popups (Wayland
    /// `xdg_popup` on Linux/BSD in Phase 1; `false` on macOS, Windows, X11, iOS, Android, and web).
    pub fn is_native_supported(&self) -> bool {
        self.backend.as_ref().is_supported(self.parent.as_ref())
    }

    /// Current parent logical-to-physical HiDPI scale factor.
    pub const fn scale_factor(&self) -> f32 { self.scale_factor }

    /// Updates the parent window's HiDPI scale factor and propagates `UpdateBufferScale` effects
    /// to all open popups.
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        let sanitized = sanitize_scale_factor(scale_factor);
        self.scale_factor = sanitized;
        let ids = self.order.clone();
        for id in ids {
            self.step_popup(id, PopupEvent::ScaleChanged { scale_factor: sanitized });
        }
    }

    /// Records a trigger input serial in the current parent focus generation and returns it.
    pub fn record_input_serial(
        &mut self,
        seat: u32,
        serial: u32,
        kind: PopupInputKind,
    ) -> PopupSerial {
        self.serials.record(seat, serial, kind)
    }

    /// Returns the host's latest valid (non-stale, non-rejected) input serial.
    pub fn latest_serial(&mut self) -> Option<PopupSerial> {
        self.refresh_wire_serial();
        self.serials.latest()
    }

    /// Current monotonic serial generation (incremented on invalidation).
    pub const fn serial_generation(&self) -> u64 { self.serials.generation() }

    /// Invalidates all previously captured trigger serials (for example after focus loss, leave,
    /// or parent surface recreation).
    pub fn invalidate_serials(&mut self) { self.serials.invalidate_all(); }

    fn refresh_wire_serial(&mut self) {
        if let Some(raw @ (seat, serial, kind)) = self
            .backend
            .as_mut()
            .latest_input_serial(self.parent.as_ref())
            && self.last_observed_wire_serial != Some(raw)
        {
            self.last_observed_wire_serial = Some(raw);
            let _ = self.serials.record(seat, serial, kind);
        }
    }

    /// Opens an anchored popup described by `spec`, returning either [`PopupOutcome::Native`] or
    /// an explicit typed [`PopupOutcome::FallbackInWindow`].
    pub fn open(&mut self, spec: &PopupSpec) -> PopupOutcome {
        if !spec.placement().is_valid() {
            return PopupOutcome::FallbackInWindow(PopupFallbackReason::InvalidPlacement);
        }
        if self.order.len() >= MAX_POPUPS_PER_HOST {
            return PopupOutcome::FallbackInWindow(PopupFallbackReason::PopupLimitExceeded);
        }

        let (parent_popup, depth, parent_grabbed) = match spec.get_parent() {
            PopupParent::RootWindow => (None, 0, true),
            PopupParent::Popup(parent_id) => {
                let Some(entry) = self.entries.get(&parent_id).filter(|e| e.state.is_open()) else {
                    return PopupOutcome::FallbackInWindow(PopupFallbackReason::ParentPopupNotMapped);
                };
                let next_depth = entry.depth + 1;
                if next_depth >= MAX_POPUP_DEPTH {
                    return PopupOutcome::FallbackInWindow(PopupFallbackReason::NestingLimitExceeded);
                }
                (Some(parent_id), next_depth, entry.state.grab_attached())
            }
        };

        // Resolve grab policy & serial freshness before touching the platform backend.
        let (grab_serial, grab_pair) = match self.resolve_grab(spec, parent_grabbed) {
            Ok(resolved) => resolved,
            Err(reason) => return PopupOutcome::FallbackInWindow(reason),
        };

        let id = PopupId::from_raw(self.next_popup_id);
        self.next_popup_id = self.next_popup_id.wrapping_add(1).max(1);

        let grab_attached = match self.backend.as_mut().open(
            self.parent.as_ref(),
            BackendOpenRequest {
                id,
                parent_popup,
                placement: spec.placement(),
                scale_factor: self.scale_factor,
                grab: grab_pair,
                grab_required: spec.grab_policy() == PopupGrabPolicy::RequireGrab,
            },
        ) {
            Ok(attached) => attached,
            Err(reason) => return PopupOutcome::FallbackInWindow(reason),
        };

        if spec.grab_policy() == PopupGrabPolicy::RequireGrab && !grab_attached {
            // Backend did not have the requested seat bound anymore; clean up and fall back.
            self.backend.as_mut().destroy(id);
            return PopupOutcome::FallbackInWindow(PopupFallbackReason::StaleSerial);
        }

        let mut state = PopupState::Closed;
        let _ = step(
            &mut state,
            PopupEvent::Open {
                parent: spec.get_parent(),
                requested: *spec.placement(),
                scale_factor: self.scale_factor,
                grab_attached,
                trigger_serial: if grab_attached { grab_serial } else { None },
                return_focus_on_dismiss: spec.restores_parent_focus(),
            },
        );

        self.entries.insert(
            id,
            PopupEntry {
                state,
                parent: spec.get_parent(),
                depth,
                dismiss_on_outside_click: spec.dismisses_on_outside_click(),
                dismiss_on_escape: spec.dismisses_on_escape(),
                dismiss_on_parent_deactivate: spec.dismisses_on_parent_deactivate(),
                return_focus_on_dismiss: spec.restores_parent_focus(),
                held_focus_in_subtree: false,
            },
        );
        self.order.push(id);

        PopupOutcome::Native(PopupHandle::new(
            id,
            spec.get_parent(),
            grab_attached,
            self.scale_factor,
        ))
    }

    fn resolve_grab(
        &mut self,
        spec: &PopupSpec,
        parent_grabbed: bool,
    ) -> Result<(Option<PopupSerial>, Option<(u32, u32)>), PopupFallbackReason> {
        match spec.grab_policy() {
            PopupGrabPolicy::None => Ok((None, None)),
            PopupGrabPolicy::PreferGrab => {
                if !parent_grabbed {
                    return Ok((None, None));
                }
                let candidate = match spec.get_trigger_serial() {
                    Some(explicit) => (self.serials.validate(explicit) == SerialValidation::Valid)
                        .then_some(explicit),
                    None => self.latest_serial(),
                };
                Ok((candidate, candidate.map(|s| (s.seat(), s.serial()))))
            }
            PopupGrabPolicy::RequireGrab => {
                if !parent_grabbed {
                    return Err(PopupFallbackReason::ParentNotGrabbed);
                }
                match spec.get_trigger_serial() {
                    Some(explicit) => match self.serials.validate(explicit) {
                        SerialValidation::Valid => {
                            Ok((Some(explicit), Some((explicit.seat(), explicit.serial()))))
                        }
                        SerialValidation::Stale => Err(PopupFallbackReason::StaleSerial),
                    },
                    None => match self.latest_serial() {
                        Some(fresh) => Ok((Some(fresh), Some((fresh.seat(), fresh.serial())))),
                        None => Err(PopupFallbackReason::MissingSerial),
                    },
                }
            }
        }
    }

    /// Requests a live compositor reposition (`xdg_popup.reposition`, `xdg_shell` v3+) and returns
    /// the opaque token that will match [`PopupNotification::Repositioned`].
    pub fn reposition(
        &mut self,
        id: PopupId,
        placement: PopupPlacement,
    ) -> Result<u32, PopupFallbackReason> {
        if !placement.is_valid() {
            return Err(PopupFallbackReason::InvalidPlacement);
        }
        let Some(entry) = self.entries.get(&id) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        if !entry.state.is_mapped() {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        let token = self.next_reposition_token;
        self.next_reposition_token = self.next_reposition_token.wrapping_add(1).max(1);
        let scale = entry.state.scale_factor().unwrap_or(self.scale_factor);
        let effects = self.step_state_only(id, PopupEvent::RepositionRequested { placement, token });
        for effect in effects {
            if let PopupEffect::SendReposition { placement, token } = effect
                && let Err(reason) = self.backend.as_mut().reposition(id, &placement, scale, token)
            {
                let _ = self.step_state_only(id, PopupEvent::RepositionRejected);
                if reason == PopupFallbackReason::RepositionUnsupported {
                    self.notifications
                        .push(PopupNotification::RepositionUnsupported { id });
                }
                return Err(reason);
            }
        }
        Ok(token)
    }

    /// Dismisses `id` and every nested descendant popup in strict topmost-first destruction order.
    pub fn dismiss(&mut self, id: PopupId, reason: PopupDismissReason) {
        let Some(entry) = self.entries.get(&id) else {
            return;
        };
        if !entry.state.is_open() {
            return;
        }
        let live_children = self.direct_live_children(id).len();
        self.step_popup(id, PopupEvent::DismissRequested { reason, live_children });
    }

    /// Dismisses all nested descendants of `ancestor` topmost-first while keeping `ancestor` open.
    pub fn dismiss_descendants(&mut self, ancestor: PopupId, reason: PopupDismissReason) {
        let children = self.direct_live_children_reverse(ancestor);
        for child in children {
            self.dismiss(child, reason);
        }
    }

    /// Dismisses every open popup managed by this host in strict topmost-first order.
    pub fn dismiss_all(&mut self, reason: PopupDismissReason) {
        let roots: Vec<PopupId> = self
            .order
            .iter()
            .copied()
            .rev()
            .filter(|id| {
                self.entries
                    .get(id)
                    .is_some_and(|e| e.parent == PopupParent::RootWindow && e.state.is_open())
            })
            .collect();
        for root in roots {
            self.dismiss(root, reason);
        }
    }

    /// Handles a pointer button press observed outside all popup surfaces.
    pub fn handle_outside_click(&mut self) {
        let ids: Vec<PopupId> = self.order.iter().copied().rev().collect();
        for id in ids {
            if self
                .entries
                .get(&id)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_outside_click)
            {
                self.dismiss(id, PopupDismissReason::OutsideClick);
            }
        }
    }

    /// Handles a pointer button press at parent-surface logical coordinates `(x, y)`.
    ///
    /// If the click lands inside an open ancestor popup, only its nested descendants are dismissed
    /// so clicking back into a parent menu keeps that parent menu open.
    pub fn handle_parent_pointer_press(&mut self, x: f32, y: f32) {
        let hit = self.order.iter().copied().rev().find(|id| {
            self.entries
                .get(id)
                .and_then(|e| e.state.rect())
                .is_some_and(|rect| rect.contains(x, y))
        });
        match hit {
            Some(ancestor) => {
                self.dismiss_descendants(ancestor, PopupDismissReason::OutsideClick);
            }
            None => self.handle_outside_click(),
        }
    }

    /// Handles an Escape key press, dismissing the topmost open popup that opts into Escape
    /// dismissal. Returns `true` when a popup consumed Escape.
    pub fn handle_escape(&mut self) -> bool {
        let target = self.order.iter().copied().rev().find(|id| {
            self.entries
                .get(id)
                .is_some_and(|e| e.state.is_open() && e.dismiss_on_escape)
        });
        if let Some(id) = target {
            self.dismiss(id, PopupDismissReason::Escape);
            true
        } else {
            false
        }
    }

    /// Notifies the host that its parent window gained or lost OS focus.
    ///
    /// Guards against false deactivation on Wayland when the compositor moves `wl_keyboard` focus
    /// from the parent toplevel onto one of this host's own live `xdg_popup` surfaces.
    pub fn handle_parent_focus_changed(&mut self, focused: bool) {
        if focused {
            self.pending_parent_focus_restore = false;
            return;
        }
        // Drain already-read backend events first (non-blocking) so a queued `wl_keyboard.enter`
        // on our own popup surface prevents a false `ParentDeactivated` dismissal.
        self.drain_backend_events();
        if self.owns_keyboard_focus() {
            return;
        }
        self.serials.invalidate_all();
        let roots: Vec<PopupId> = self
            .order
            .iter()
            .copied()
            .rev()
            .filter(|id| {
                self.entries.get(id).is_some_and(|e| {
                    e.parent == PopupParent::RootWindow
                        && e.state.is_open()
                        && e.dismiss_on_parent_deactivate
                })
            })
            .collect();
        for root in roots {
            self.dismiss(root, PopupDismissReason::ParentDeactivated);
        }
    }

    /// Notifies the host that its parent window closed or was hidden; invalidates all serials and
    /// dismisses every popup without requesting focus return to the closed parent.
    pub fn handle_parent_closed(&mut self) {
        self.serials.invalidate_all();
        self.last_observed_wire_serial = None;
        self.pending_parent_focus_restore = false;
        self.dismiss_all(PopupDismissReason::ParentClosed);
    }

    /// Drains non-blocking backend events on the UI thread, advances each popup's state machine,
    /// runs resulting protocol effects, and returns all accumulated [`PopupNotification`]s.
    pub fn poll_events(&mut self) -> Vec<PopupNotification> {
        self.drain_backend_events();
        std::mem::take(&mut self.notifications)
    }

    fn drain_backend_events(&mut self) {
        let events = self.backend.as_mut().drain_events();
        for ev in events {
            match ev {
                BackendEvent::Configured { id, serial, rect } => {
                    self.step_popup(
                        id,
                        PopupEvent::Configured { rect, serial, scale_factor: None },
                    );
                }
                BackendEvent::Repositioned { id, token } => {
                    self.step_popup(id, PopupEvent::Repositioned { token });
                }
                BackendEvent::PopupDone { id } => {
                    let live_children = self.direct_live_children(id).len();
                    self.step_popup(id, PopupEvent::CompositorPopupDone { live_children });
                }
                BackendEvent::PreferredScale { id, scale_factor } => {
                    self.step_popup(id, PopupEvent::ScaleChanged { scale_factor });
                }
                BackendEvent::KeyboardFocus { id, focused } => {
                    if self.entries.contains_key(&id) {
                        self.step_popup(id, PopupEvent::KeyboardFocusChanged { focused });
                        self.notifications
                            .push(PopupNotification::KeyboardFocusChanged { id, focused });
                    }
                }
                BackendEvent::EscapePressed { id } => {
                    if self
                        .entries
                        .get(&id)
                        .is_some_and(|e| e.state.is_open() && e.dismiss_on_escape)
                    {
                        self.dismiss(id, PopupDismissReason::Escape);
                    }
                }
                BackendEvent::PointerButton { id, seat, serial, pressed, x, y } => {
                    // Clicking on a parent popup refreshes the host's input serial (enabling
                    // nested grabbing submenus) and dismisses deeper submenus if requested.
                    let _ = self.serials.record(seat, serial, PopupInputKind::Pointer);
                    self.notifications.push(PopupNotification::PointerButtonOnPopup {
                        id,
                        seat,
                        serial,
                        pressed,
                        x,
                        y,
                    });
                }
                BackendEvent::SeatRemoved { seat } => {
                    self.serials.invalidate_seat(seat);
                }
                BackendEvent::DisplayLost => {
                    self.serials.invalidate_all();
                    self.dismiss_all(PopupDismissReason::HostShutdown);
                }
            }
        }
    }

    /// Returns and clears any buffered notifications without draining the platform socket queue.
    pub fn take_notifications(&mut self) -> Vec<PopupNotification> { std::mem::take(&mut self.notifications) }

    /// Inspects the current [`PopupState`] of `id` (returns `None` after cleanup of dismissed ids).
    pub fn state(&self, id: PopupId) -> Option<&PopupState> { self.entries.get(&id).map(|e| &e.state) }

    /// Latest configured rectangle in parent-surface logical points for `id`.
    pub fn configured_rect(&self, id: PopupId) -> Option<PopupAnchorRect> {
        self.entries.get(&id).and_then(|e| e.state.rect())
    }

    /// Open popup ids in creation order (roots first, topmost child last).
    pub fn live_ids(&self) -> Vec<PopupId> { self.order.clone() }

    /// Direct live children of `parent` in creation order.
    pub fn children_of(&self, parent: PopupParent) -> Vec<PopupId> {
        self.order
            .iter()
            .copied()
            .filter(|id| {
                self.entries
                    .get(id)
                    .is_some_and(|e| e.parent == parent && e.state.is_open())
            })
            .collect()
    }

    /// True when at least one popup surface managed by this host currently holds keyboard focus.
    pub fn owns_keyboard_focus(&self) -> bool {
        self.order.iter().any(|id| {
            self.entries
                .get(id)
                .is_some_and(|e| e.state.holds_keyboard_focus())
        })
    }

    /// True when at least one popup is still open or dismissing.
    pub fn has_live_popups(&self) -> bool { !self.order.is_empty() }

    /// Returns and clears whether a completed dismissal asked to restore keyboard focus to the
    /// parent window.
    pub fn take_parent_focus_restore(&mut self) -> bool {
        std::mem::replace(&mut self.pending_parent_focus_restore, false)
    }

    /// Scoped borrow of the native Wayland `RawWindowHandle` for an open popup's `wl_surface`.
    ///
    /// The handle's lifetime never escapes `f`, preventing callers from holding dangling pointers
    /// across popup dismissal or host teardown.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub fn with_raw_surface_handle<R>(
        &self,
        id: PopupId,
        f: impl FnOnce(crate::raw_window_handle::RawWindowHandle) -> R,
    ) -> Option<R> {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return None;
        }
        match &self.backend {
            HostBackend::Wayland(wl) => wl.with_raw_surface(id, f),
            #[cfg(test)]
            HostBackend::Mock(_) => None,
        }
    }

    fn direct_live_children(&self, parent_id: PopupId) -> Vec<PopupId> {
        self.order
            .iter()
            .copied()
            .filter(|id| {
                self.entries.get(id).is_some_and(|e| {
                    e.parent == PopupParent::Popup(parent_id) && !e.state.is_dismissed()
                })
            })
            .collect()
    }

    fn direct_live_children_reverse(&self, parent_id: PopupId) -> Vec<PopupId> {
        let mut children = self.direct_live_children(parent_id);
        children.reverse();
        children
    }

    fn step_state_only(&mut self, id: PopupId, event: PopupEvent) -> super::machine::PopupEffects {
        let Some(entry) = self.entries.get_mut(&id) else {
            return super::machine::PopupEffects::none();
        };
        step(&mut entry.state, event)
    }

    fn step_popup(&mut self, id: PopupId, event: PopupEvent) {
        let effects = self.step_state_only(id, event);
        self.apply_effects(id, effects);
    }

    fn apply_effects(&mut self, id: PopupId, effects: super::machine::PopupEffects) {
        let mut pending_ack: Option<u32> = None;
        let mut pending_geom: Option<(f32, f32)> = None;

        for effect in effects {
            match effect {
                PopupEffect::AckConfigure { serial } => {
                    pending_ack = Some(serial);
                }
                PopupEffect::CommitWindowGeometry { width, height } => {
                    pending_geom = Some((width, height));
                }
                PopupEffect::SendReposition { placement, token } => {
                    let scale = self
                        .entries
                        .get(&id)
                        .and_then(|e| e.state.scale_factor())
                        .unwrap_or(self.scale_factor);
                    if let Err(reason) = self.backend.as_mut().reposition(id, &placement, scale, token) {
                        let _ = self.step_state_only(id, PopupEvent::RepositionRejected);
                        if reason == PopupFallbackReason::RepositionUnsupported {
                            self.notifications
                                .push(PopupNotification::RepositionUnsupported { id });
                        }
                    }
                }
                PopupEffect::UpdateBufferScale { scale_factor } => {
                    self.backend.as_mut().set_buffer_scale(id, scale_factor);
                }
                PopupEffect::CascadeDismissChildren { reason } => {
                    // Destroy deepest / most-recently-created children first (topmost-first rule).
                    let children = self.direct_live_children_reverse(id);
                    for child in children {
                        if self.entries.get(&child).is_some_and(|e| e.state.is_open()) {
                            let child_kids = self.direct_live_children(child).len();
                            self.step_popup(
                                child,
                                PopupEvent::DismissRequested { reason, live_children: child_kids },
                            );
                        }
                    }
                }
                PopupEffect::DestroyNativePopup => {
                    self.backend.as_mut().destroy(id);
                    let parent_and_focus = self.entries.get(&id).map(|e| {
                        let child_wanted_focus = match e.state {
                            PopupState::Dismissing { restore_parent_focus, .. } => {
                                restore_parent_focus || e.held_focus_in_subtree
                            }
                            _ => e.held_focus_in_subtree,
                        };
                        (e.parent, child_wanted_focus)
                    });
                    let finish_effects = self.step_state_only(id, PopupEvent::NativeDestroyed);
                    self.order.retain(|live| *live != id);
                    let entry_info = self.entries.remove(&id);
                    let mut restored = false;
                    for done_effect in finish_effects {
                        match done_effect {
                            PopupEffect::NotifyDismissed { reason } => {
                                self.notifications
                                    .push(PopupNotification::Dismissed { id, reason });
                            }
                            PopupEffect::RestoreParentKeyboardFocus => {
                                restored = true;
                            }
                            _ => {}
                        }
                    }
                    // If a nested child held keyboard focus under an ungrabbed root popup, bubble
                    // that focus restoration intent up to the dismissing root popup.
                    if let Some((PopupParent::Popup(parent_id), true)) = parent_and_focus
                        && let Some(parent_entry) = self.entries.get_mut(&parent_id)
                        && parent_entry.return_focus_on_dismiss
                    {
                        parent_entry.held_focus_in_subtree = true;
                    }
                    if !restored
                        && let Some(entry) = entry_info
                        && entry.parent == PopupParent::RootWindow
                        && entry.held_focus_in_subtree
                        && entry.return_focus_on_dismiss
                        && matches!(
                            entry.state,
                            PopupState::Dismissed { reason } if reason.should_restore_parent_focus()
                        )
                    {
                        restored = true;
                    }
                    if restored && !self.owns_keyboard_focus() {
                        self.pending_parent_focus_restore = true;
                        self.notifications.push(PopupNotification::RestoreParentFocus);
                    }
                    if let Some((PopupParent::Popup(parent_id), _)) = parent_and_focus {
                        self.step_popup(parent_id, PopupEvent::ChildDismissed);
                    }
                }
                PopupEffect::NotifyPlaced { rect, scale_factor, configure_serial } => {
                    self.notifications.push(PopupNotification::Placed { id, rect, scale_factor, configure_serial });
                }
                PopupEffect::NotifyRepositioned { token, rect, scale_factor, configure_serial } => {
                    self.notifications.push(PopupNotification::Repositioned { id, token, rect, scale_factor, configure_serial });
                }
                PopupEffect::NotifyDismissed { reason } => {
                    self.notifications.push(PopupNotification::Dismissed { id, reason });
                }
                PopupEffect::InvalidateSerial { serial } => {
                    self.serials.reject(serial);
                    self.notifications.push(PopupNotification::SerialInvalidated { serial });
                }
                PopupEffect::RestoreParentKeyboardFocus => {
                    if !self.owns_keyboard_focus() {
                        self.pending_parent_focus_restore = true;
                        self.notifications.push(PopupNotification::RestoreParentFocus);
                    }
                }
            }
        }

        if let Some(serial) = pending_ack {
            let (w, h) = pending_geom.unwrap_or((1.0, 1.0));
            self.backend.as_mut().ack_configure(id, serial, w, h);
        }
    }
}

impl Drop for PopupHost {
    fn drop(&mut self) {
        self.dismiss_all(PopupDismissReason::HostShutdown);
        // Safety net in case any entry remained in `Dismissing` during drop.
        for id in self.order.drain(..).rev() {
            self.backend.as_mut().destroy(id);
        }
        self.entries.clear();
        self.backend.as_mut().shutdown();
    }
}