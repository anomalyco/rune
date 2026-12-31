//! Per-parent-window [`PopupHost`] coordinating anchored popup chains and retained `El` popup
//! surfaces on a single UI thread.

use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::fx::FxHashMap;

use crate::WindowHandle;

#[doc(hidden)] pub mod a11y;
#[doc(hidden)] pub mod backend;
mod clipboard;
#[doc(hidden)] pub mod content;
#[doc(hidden)] pub mod effects;
#[doc(hidden)] pub mod input;
#[doc(hidden)] pub mod motion;
#[doc(hidden)] pub mod runtime;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod unix;
#[cfg(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))))]
#[allow(unused_imports)] use backend::BackendOpenRequest;
use backend::HostBackend;
#[cfg(target_os = "macos")]
use backend::MacBackend;
#[doc(hidden)] pub use backend::PresentOutcome;
#[cfg(not(any(
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android"))
)))]
use backend::UnsupportedBackend;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
use backend::WaylandBackend;
#[cfg(target_os = "windows")]
use backend::Win32Backend;
#[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub use backend::{BackendEvent, BackendKeyEvent, BackendOpenRequest, PopupBackend};
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
use unix::UnixDesktopBackend;
use content::PopupContent;
use input::HostPointerFocus;
use motion::PopupClock;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use motion::PopupMotionState;

use super::actions::PopupActionQueue;
use super::machine::{
    PopupEffect, PopupEffects, PopupEvent, PopupState, SerialTracker, SerialValidation, step,
};
use super::placement::{PopupPlacement, sanitize_scale_factor};
use super::retry::FrameRetryState;
use super::types::{
    MAX_NOTIFICATIONS_PER_HOST, MAX_POPUP_DEPTH, MAX_POPUPS_PER_HOST, PopupAnchorRect,
    PopupDismissReason, PopupFallbackReason, PopupGrabPolicy, PopupHandle, PopupId, PopupInputKind,
    PopupNotification, PopupOutcome, PopupParent, PopupSerial, PopupSpec,
};

/// Monotonic id generator so multiple `PopupHost` instances on one `wl_display` never share event
/// mailboxes.
static NEXT_HOST_ID: AtomicU64 = AtomicU64::new(1);

/// Explicit focus-restoration state bubbled up from dismissed child popups (no raw boolean flag).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SubtreeFocus {
    #[default]
    None,
    RestoreParentOnDismiss,
}

/// Authoritative HiDPI scale source for a single popup so retained layout/paint scale always
/// matches the Wayland buffer scale.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ScaleAuthority {
    /// Follows parent window `PopupHost::set_scale_factor` and legacy integer
    /// `wl_surface.preferred_buffer_scale`.
    #[default]
    Parent,
    /// `wp_fractional_scale_v1.preferred_scale` reported an authoritative scale for this popup;
    /// parent `set_scale_factor` and legacy integer hints do not override it.
    ProtocolFractional(f32),
}

/// Explicit wait state explaining why a popup's latest frame attempt returned deferred.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PendingFrameWait {
    #[default]
    None,
    /// Deferred by a transient swapchain acquire miss with no `wl_surface.frame` callback armed;
    /// needs a timer retry via `PopupHost::next_retry_deadline`.
    AcquireRetry,
    /// Deferred because a `wl_surface.frame` callback is in flight; wakes automatically on
    /// `wl_callback.done` (`BackendEvent::FrameReady`).
    AwaitingFrameCallback,
}

impl PendingFrameWait {
    #[doc(hidden)] pub fn on_new_work(&mut self) {
        if *self == Self::AcquireRetry {
            *self = Self::None;
        }
    }
}

struct PopupEntry {
    state: PopupState,
    parent: PopupParent,
    depth: usize,
    initial_size: (f32, f32),
    dismiss_on_outside_click: bool,
    dismiss_on_escape: bool,
    dismiss_on_parent_deactivate: bool,
    return_focus_on_dismiss: bool,
    subtree_focus: SubtreeFocus,
    scale_authority: ScaleAuthority,
    frame_wait: PendingFrameWait,
    content: Option<Box<PopupContent>>,
}

impl PopupEntry {
    fn effective_scale(&self, fallback: f32) -> f32 {
        match self.scale_authority {
            ScaleAuthority::ProtocolFractional(scale) => scale,
            ScaleAuthority::Parent => self.state.scale_factor().unwrap_or(fallback),
        }
    }

    #[doc(hidden)] pub fn surface_size(&self, effective_bleed: f32) -> (f32, f32) {
        let (w, h) = self
            .state
            .rect()
            .map_or(self.initial_size, |r| (r.width(), r.height()));
        let pad = effective_bleed * 2.0;
        (w + pad, h + pad)
    }
}

#[doc(hidden)] pub fn expand_surface_rect(
    logical_rect: PopupAnchorRect,
    effective_bleed: f32,
) -> PopupAnchorRect {
    if effective_bleed <= 0.0 {
        return logical_rect;
    }
    PopupAnchorRect::new(
        logical_rect.x() - effective_bleed,
        logical_rect.y() - effective_bleed,
        logical_rect.width() + effective_bleed * 2.0,
        logical_rect.height() + effective_bleed * 2.0,
    )
}

fn is_notification_evictable_first(n: &PopupNotification) -> bool {
    matches!(
        n,
        PopupNotification::PointerButtonOnPopup { .. }
            | PopupNotification::KeyboardFocusChanged { .. }
            | PopupNotification::Placed { .. }
    )
}

/// UI-thread owner of out-of-window anchored popups for a single parent window.
///
/// Enforces the single-dispatcher invariant (`!Send`, `!Sync`): every open, content render,
/// reposition, event drain, and dismissal runs synchronously on the main event-loop thread,
/// keeping one source of focus, scale, and IME per parent window. Raw OS surface handles never
/// escape `PopupHost`.
pub struct PopupHost {
    parent: Option<WindowHandle>,
    scale_factor: f32,
    system_dark: bool,
    srgb_blend: bool,
    next_popup_id: u64,
    next_reposition_token: u32,
    serials: SerialTracker,
    last_observed_wire_serial: Option<(u32, u32, PopupInputKind)>,
    entries: FxHashMap<PopupId, PopupEntry>,
    order: Vec<PopupId>,
    notifications: VecDeque<PopupNotification>,
    actions: Option<PopupActionQueue>,
    clipboard: clipboard::HostClipboard,
    #[cfg(any(test, feature = "test-hooks"))] a11y: a11y::HostA11y,
    pointer_focus: HostPointerFocus,
    retry: FrameRetryState,
    clock: PopupClock,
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
        #[cfg(target_os = "macos")]
        let backend = HostBackend::Mac(MacBackend::new(_host_id));
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let backend = HostBackend::Unix(UnixDesktopBackend::new(_host_id));
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), not(feature = "x11")))]
        let backend = HostBackend::Wayland(WaylandBackend::new(_host_id));
        #[cfg(target_os = "windows")]
        let backend = HostBackend::Win32(Win32Backend::new());
        #[cfg(not(any(
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )))]
        let backend = HostBackend::Unsupported(UnsupportedBackend);
        Self::from_backend(backend)
    }

    /// Creates a [`PopupHost`] bound to `parent`. Serial capture stays lazy until a grabbing popup
    /// queries a serial, so binding never performs a blocking compositor roundtrip.
    pub fn for_window(parent: WindowHandle) -> Self {
        let mut host = Self::new();
        host.bind_window(parent);
        host
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn with_mock_backend(backend: Box<dyn PopupBackend>) -> Self {
        Self::from_backend(HostBackend::Mock(backend))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn with_mock_backend_and_clock(
        backend: Box<dyn PopupBackend>,
        clock: Rc<std::cell::Cell<crate::time::Instant>>,
    ) -> Self {
        let mut host = Self::from_backend(HostBackend::Mock(backend));
        host.clock = PopupClock::Pinned(clock);
        host
    }

    fn from_backend(backend: HostBackend) -> Self {
        Self {
            parent: None,
            scale_factor: 1.0,
            system_dark: true,
            srgb_blend: true,
            next_popup_id: 1,
            next_reposition_token: 1,
            serials: SerialTracker::new(),
            last_observed_wire_serial: None,
            entries: FxHashMap::default(),
            order: Vec::new(),
            notifications: VecDeque::new(),
            actions: None,
            clipboard: clipboard::HostClipboard::default(),
            #[cfg(any(test, feature = "test-hooks"))] a11y: a11y::HostA11y::default(),
            pointer_focus: HostPointerFocus::Outside,
            retry: FrameRetryState::Idle,
            clock: PopupClock::System,
            pending_parent_focus_restore: false,
            backend,
            _not_send_sync: PhantomData,
        }
    }

    /// Binds (or rebinds) this host to a parent [`WindowHandle`], dismissing any popups belonging
    /// to an earlier parent surface, syncing cached scale factor when available, and invalidating
    /// stale input serials without clearing `last_observed_wire_serial`.
    pub fn bind_window(&mut self, parent: WindowHandle) {
        if self.has_live_popups() {
            self.dismiss_all(PopupDismissReason::ParentClosed);
        }
        self.serials.invalidate_all();
        if let Some(scale) = parent.scale() {
            self.scale_factor = sanitize_scale_factor(scale as f32);
        }
        self.backend.as_mut().attach_parent(&parent);
        if let Some(baseline) = self.backend.as_ref().peek_input_serial(Some(&parent)) {
            self.last_observed_wire_serial = Some(baseline);
        }
        self.clipboard.set_window(&parent);
        self.parent = Some(parent);
    }

    /// Binds (or rebinds) this host to a parent [`OverlayHandle`](rune_host::overlay::OverlayHandle)
    /// (such as a Wayland `zwlr_layer_surface_v1` panel or bar), dismissing any popups belonging to
    /// an earlier parent surface and invalidating stale input serials.
    pub fn bind_overlay<T: 'static>(&mut self, parent: &rune_host::overlay::OverlayHandle<T>) {
        if self.has_live_popups() {
            self.dismiss_all(PopupDismissReason::ParentClosed);
        }
        self.serials.invalidate_all();
        self.parent = None;
        self.clipboard.set_overlay(parent);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(snap) = *crate::sync::lock_unpoisoned(&parent.shared.core.wayland_layer_popup) {
            self.scale_factor = sanitize_scale_factor(snap.scale);
        }
        self.backend.as_mut().attach_overlay(std::sync::Arc::clone(&parent.shared.core));
        if let Some(baseline) = self.backend.as_ref().peek_input_serial(None) {
            self.last_observed_wire_serial = Some(baseline);
        }
    }

    /// Installs a custom UI-thread wake callback invoked whenever new backend popup events arrive
    /// during `ControlFlow::Wait`. When unset, the bound [`WindowHandle`] wakes its app directly.
    pub fn set_waker(&mut self, waker: impl Fn() + 'static) {
        let waker: Rc<dyn Fn()> = Rc::new(waker);
        self.backend
            .as_mut()
            .set_waker(self.parent.as_ref(), Some(waker));
    }

    /// Clears a custom wake callback, restoring the default bound-window wake hook.
    pub fn clear_waker(&mut self) {
        self.backend.as_mut().set_waker(self.parent.as_ref(), None);
    }

    /// Returns the bound parent [`WindowHandle`], if any.
    pub fn parent_window(&self) -> Option<&WindowHandle> {
        self.parent.as_ref()
    }

    /// True when the bound parent window can open a rendered native popup surface right now
    /// (non-blocking: returns `false` on non-Wayland targets, when no live shared GPU exists, or
    /// when a fractional scale is requested on a cached display lacking `wp_viewporter`).
    pub fn is_native_supported(&self) -> bool {
        self.backend
            .as_ref()
            .is_supported(self.parent.as_ref(), self.scale_factor)
    }

    /// Current parent logical-to-physical HiDPI scale factor.
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Updates the parent window's HiDPI scale factor and propagates `UpdateBufferScale` effects
    /// (plus rescale buffer presentation when already mapped) to all open popups.
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        let sanitized = sanitize_scale_factor(scale_factor);
        self.scale_factor = sanitized;
        let ids = self.order.clone();
        for id in ids {
            if self
                .entries
                .get(&id)
                .is_some_and(|e| matches!(e.scale_authority, ScaleAuthority::ProtocolFractional(_)))
            {
                continue;
            }
            self.step_popup(
                id,
                PopupEvent::ScaleChanged {
                    scale_factor: sanitized,
                },
            );
        }
    }

    /// Records a trigger **press/down** input serial in the current parent focus generation.
    pub fn record_input_serial(
        &mut self,
        seat: u32,
        serial: u32,
        kind: PopupInputKind,
    ) -> PopupSerial {
        self.serials.record(seat, serial, kind)
    }

    /// Returns the host's latest valid (non-stale, non-rejected) press input serial.
    pub fn latest_serial(&mut self) -> Option<PopupSerial> {
        self.refresh_wire_serial();
        self.serials.latest()
    }

    /// Current monotonic serial generation (incremented on invalidation).
    pub const fn serial_generation(&self) -> u64 {
        self.serials.generation()
    }

    /// Invalidates all previously captured trigger serials (for example after focus loss, leave,
    /// or parent surface recreation).
    pub fn invalidate_serials(&mut self) {
        self.serials.invalidate_all();
    }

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

    fn topmost_grabbed(&self) -> Option<PopupId> {
        self.order.iter().copied().rev().find(|id| {
            self.entries
                .get(id)
                .is_some_and(|e| e.state.is_open() && e.state.grab_attached())
        })
    }

    fn push_notification(&mut self, note: PopupNotification) {
        if self.notifications.len() >= MAX_NOTIFICATIONS_PER_HOST {
            if let Some(idx) = self
                .notifications
                .iter()
                .position(is_notification_evictable_first)
            {
                let _ = self.notifications.remove(idx);
            } else if is_notification_evictable_first(&note) {
                return;
            } else {
                let _ = self.notifications.pop_front();
            }
        }
        self.notifications.push_back(note);
    }

    /// Opens an anchored popup described by `spec`, returning either [`PopupOutcome::Native`] or
    /// an explicit typed [`PopupOutcome::FallbackInWindow`].
    ///
    /// On Wayland, attaches the Rune-owned GPU surface *before* `xdg_popup.grab` and initial
    /// empty commit so missing GPUs, unsupported fractional scales, or surface-creation errors
    /// fall back immediately without holding an invisible grab. Follow with [`Self::set_content`]
    /// or [`Self::set_content_builder`] (or use [`Self::open_with`]) before `poll_events()`.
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
                // Nested popups require a buffer-committed mapped parent (never PendingConfigure
                // or PendingCommit(InitialMap)).
                let Some(entry) = self.entries.get(&parent_id).filter(|e| e.state.is_mapped())
                else {
                    return PopupOutcome::FallbackInWindow(
                        PopupFallbackReason::ParentPopupNotMapped,
                    );
                };
                let next_depth = entry.depth + 1;
                if next_depth >= MAX_POPUP_DEPTH {
                    return PopupOutcome::FallbackInWindow(
                        PopupFallbackReason::NestingLimitExceeded,
                    );
                }
                (Some(parent_id), next_depth, entry.state.grab_attached())
            }
        };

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
                passive: spec.is_passive(),
                dismiss_on_escape: spec.dismisses_on_escape(),
                dismiss_on_outside_click: spec.dismisses_on_outside_click(),
                native_shadow: spec.has_native_shadow(),
                shadow_insets: spec.get_shadow_insets(),
            },
        ) {
            Ok(attached) => attached,
            Err(reason) => return PopupOutcome::FallbackInWindow(reason),
        };

        if spec.grab_policy() == PopupGrabPolicy::RequireGrab && !grab_attached {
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
                initial_size: spec.placement().size(),
                dismiss_on_outside_click: spec.dismisses_on_outside_click(),
                dismiss_on_escape: spec.dismisses_on_escape(),
                dismiss_on_parent_deactivate: spec.dismisses_on_parent_deactivate(),
                return_focus_on_dismiss: spec.restores_parent_focus(),
                subtree_focus: SubtreeFocus::None,
                scale_authority: ScaleAuthority::Parent,
                frame_wait: PendingFrameWait::None,
                content: None,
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
        let topmost = self.topmost_grabbed();
        let stack_allows_grab = match topmost {
            None => true,
            Some(top) => spec.get_parent() == PopupParent::Popup(top),
        };
        match spec.grab_policy() {
            PopupGrabPolicy::None => Ok((None, None)),
            PopupGrabPolicy::PreferGrab => {
                if !parent_grabbed || !stack_allows_grab {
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
                if !stack_allows_grab {
                    return Err(PopupFallbackReason::GrabNotTopmost);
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
        let Some(entry) = self.entries.get(&id).filter(|e| e.state.is_mapped()) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        let token = self.next_reposition_token;
        self.next_reposition_token = self.next_reposition_token.wrapping_add(1).max(1);
        let scale = entry.effective_scale(self.scale_factor);
        let effects =
            self.step_state_only(id, PopupEvent::RepositionRequested { placement, token });
        for effect in effects {
            if let PopupEffect::SendReposition { placement, token } = effect {
                let res = self.backend.as_mut().reposition(
                    self.parent.as_ref(),
                    id,
                    &placement,
                    scale,
                    token,
                );
                if let Err(reason) = res {
                    let _ = self.step_state_only(id, PopupEvent::RepositionRejected);
                    if reason == PopupFallbackReason::RepositionUnsupported {
                        self.push_notification(PopupNotification::RepositionUnsupported { id });
                    }
                    return Err(reason);
                }
            }
        }
        Ok(token)
    }

    /// Dismisses `id` and every nested descendant popup in strict topmost-first destruction order.
    pub fn dismiss(&mut self, id: PopupId, reason: PopupDismissReason) {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return;
        }
        let live_children = self.direct_live_children(id).len();
        self.step_popup(
            id,
            PopupEvent::DismissRequested {
                reason,
                live_children,
            },
        );
    }

    /// Dismisses all nested descendants of `ancestor` topmost-first while keeping `ancestor` open.
    pub fn dismiss_descendants(&mut self, ancestor: PopupId, reason: PopupDismissReason) {
        for child in self.direct_live_children_reverse(ancestor) {
            self.dismiss(child, reason);
        }
    }

    /// Dismisses every open popup managed by this host in strict topmost-first order.
    pub fn dismiss_all(&mut self, reason: PopupDismissReason) {
        let ids: Vec<PopupId> = self
            .order
            .iter()
            .copied()
            .rev()
            .filter(|id| self.entries.get(id).is_some_and(|e| e.state.is_open()))
            .collect();
        for id in ids {
            self.dismiss(id, reason);
        }
    }

    /// Drains non-blocking backend events on the UI thread, advances each popup's state machine,
    /// runs resulting protocol and surface-commit effects, presents any deferred configure or
    /// dirty mapped popup, and returns all accumulated [`PopupNotification`]s.
    ///
    /// Commits deferred by `wl_surface.frame` wake automatically on `wl_callback.done`; if a
    /// swapchain acquire miss defers before a frame callback is armed,
    /// [`Self::has_pending_frames`] remains `true` so the host loop can schedule a retry turn.
    pub fn poll_events(&mut self) -> Vec<PopupNotification> {
        let now = self.clock.now();
        let deferred = self.drain_backend_events(now);
        self.poll_clipboard(now);
        self.poll_a11y_receive(now);
        self.flush_dirty_popups(&deferred, now);
        self.sync_a11y();
        if !self.has_retryable_frames() {
            self.reset_frame_retry();
        }
        self.notifications.drain(..).collect()
    }

    /// Returns and clears buffered notifications without draining the platform queue.
    pub fn take_notifications(&mut self) -> Vec<PopupNotification> {
        self.notifications.drain(..).collect()
    }

    /// Inspects the current [`PopupState`] of `id` (returns `None` once dismissed and cleaned up).
    pub fn state(&self, id: PopupId) -> Option<&PopupState> {
        self.entries.get(&id).map(|e| &e.state)
    }

    /// Latest committed rectangle for `id` in immediate-parent logical points (for root popups,
    /// window points including any Rune-drawn title bar, matching `Tx::read_layout` and
    /// `Tx::read_presented`; see [`PopupPlacement`](super::PopupPlacement)).
    pub fn configured_rect(&self, id: PopupId) -> Option<PopupAnchorRect> {
        self.entries.get(&id).and_then(|e| e.state.rect())
    }

    /// Open popup ids in creation order (roots first, topmost child last).
    pub fn live_ids(&self) -> Vec<PopupId> {
        self.order.clone()
    }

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
    pub fn has_live_popups(&self) -> bool {
        !self.order.is_empty()
    }

    /// Returns and clears whether a completed dismissal asked to restore keyboard focus to the
    /// parent window.
    pub fn take_parent_focus_restore(&mut self) -> bool {
        std::mem::replace(&mut self.pending_parent_focus_restore, false)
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

    fn step_state_only(&mut self, id: PopupId, event: PopupEvent) -> PopupEffects {
        let Some(entry) = self.entries.get_mut(&id) else {
            return PopupEffects::none();
        };
        step(&mut entry.state, event)
    }

    fn step_popup(&mut self, id: PopupId, event: PopupEvent) {
        let now = self.clock.now();
        self.step_popup_at(id, event, now);
    }

    fn step_popup_at(&mut self, id: PopupId, event: PopupEvent, now: crate::time::Instant) {
        let effects = self.step_state_only(id, event);
        self.apply_effects(id, effects, None, now);
    }

    fn step_popup_tracking(
        &mut self,
        id: PopupId,
        event: PopupEvent,
        deferred: &mut Vec<PopupId>,
        now: crate::time::Instant,
    ) {
        let effects = self.step_state_only(id, event);
        self.apply_effects(id, effects, Some(deferred), now);
    }

}

impl Drop for PopupHost {
    fn drop(&mut self) {
        self.dismiss_all(PopupDismissReason::HostShutdown);
        for id in self.order.drain(..).rev() {
            if let Some(c) = self.entries.get_mut(&id).and_then(|e| e.content.as_deref_mut()) {
                c.detach_a11y();
            }
            self.backend.as_mut().destroy(id);
        }
        self.entries.clear();
        self.backend.as_mut().shutdown();
    }
}
