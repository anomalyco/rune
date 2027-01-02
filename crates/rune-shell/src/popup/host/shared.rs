//! Shared-state popup hosting ([`PopupHost::open_shared`], [`PopupHost::poll_shared`], and
//! [`SharedPopupHost`](rune_host::app::SharedPopupHost) for `App::popup_host`).
//!
//! Allows a native (or simulated) `PopupHost` popup's view and handlers to borrow the owning
//! app's single `S` instance directly, without cloning `S`, wrapping it in `Rc<RefCell<_>>`, or
//! risking `RefCell` re-entrancy panics when `PopupHost` lives inside `S`.

use std::collections::VecDeque;

use crate::runtime::shared_state::catch_unwind_erased;
use crate::{Cx, El, Tx};

use super::super::machine::PopupState;
use super::super::types::{PopupAnchorRect, PopupId, PopupNotification, PopupOutcome, PopupSpec};
use super::backend::BackendEvent;
use super::content::PopupContent;
use super::{PendingFrameWait, PopupHost};

mod dispatch;
#[cfg(not(target_arch = "wasm32"))]
mod focus;
mod runtime;
#[cfg(not(target_arch = "wasm32"))]
mod scroll;
use dispatch::{dispatch_shared_event, prepare_and_present_shared};

/// Maximum backend events queued for shared-state popups between `&mut S` sync turns.
const MAX_DEFERRED_SHARED_EVENTS: usize = 1024;

/// Maximum chained sync passes per turn (covers a popup handler mutating `S` or opening a submenu).
const MAX_SHARED_SYNC_PASSES: usize = 4;

/// Cold per-host coordination state allocated lazily on the first [`PopupHost::open_shared`] call.
#[derive(Default)]
pub(super) struct SharedHostState {
    pub(super) revision: u64,
    pub(super) last_parent_commit_gen: Option<u64>,
    pub(super) deferred_events: VecDeque<BackendEvent>,
    pub(super) syncing: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) focus: focus::SharedFocusState,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) forward_requests: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) parent_open_urls_natively: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) pending_requests: Option<Box<crate::runtime::api::shared_popup::SharedPopupRequests>>,
}

impl SharedHostState {
    fn push_event(&mut self, ev: BackendEvent) {
        if self.deferred_events.len() >= MAX_DEFERRED_SHARED_EVENTS {
            let _ = self.deferred_events.pop_front();
        }
        self.deferred_events.push_back(ev);
    }

    pub(super) fn drop_events_for(&mut self, target: PopupId) {
        self.deferred_events
            .retain(|ev| shared_event_target(ev) != Some(target));
        #[cfg(not(target_arch = "wasm32"))]
        self.focus.on_popup_destroyed(target);
    }

    pub(super) fn bump_revision(&mut self) -> u64 {
        self.revision = self.revision.wrapping_add(1);
        self.revision
    }
}

fn shared_event_target(ev: &BackendEvent) -> Option<PopupId> {
    match ev {
        BackendEvent::Configured { id, .. }
        | BackendEvent::PreferredScale { id, .. }
        | BackendEvent::PreferredFractionalScale { id, .. }
        | BackendEvent::PointerEnter { id, .. }
        | BackendEvent::PointerMotion { id, .. }
        | BackendEvent::PointerLeave { id }
        | BackendEvent::PointerCancel { id }
        | BackendEvent::PointerButton { id, .. }
        | BackendEvent::PointerWheel { id, .. }
        | BackendEvent::Touch { id, .. }
        | BackendEvent::KeyboardFocus { id, .. }
        | BackendEvent::KeyboardModifiers { id, .. } => Some(*id),
        BackendEvent::KeyboardKey(key) => Some(key.id),
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        BackendEvent::FileDrop { id, .. } => Some(*id),
        _ => None,
    }
}

/// Temporarily detaches popup `id`'s [`PopupContent`] from `get_host(state)` so `f` receives both
/// `&mut S` (with `PopupHost` still intact inside `S`) and `&mut PopupContent`, restoring the
/// content even on unwind unless the handler dismissed `id` or replaced its content.
pub(super) fn with_taken_content<S: 'static, R>(
    state: &mut S,
    get_host: &dyn Fn(&mut S) -> &mut PopupHost,
    id: PopupId,
    f: impl FnOnce(&mut S, &mut PopupContent) -> R,
) -> Option<R> {
    let mut content = get_host(state).entries.get_mut(&id)?.content.take()?;
    let mut f = Some(f);
    let mut out = None;
    let panic = catch_unwind_erased(&mut || {
        if let Some(run) = f.take() {
            out = Some(run(state, &mut content));
        }
    });
    #[cfg(not(target_arch = "wasm32"))]
    let forwarded = if panic.is_none() {
        content.core_mut().take_shared_popup_requests()
    } else {
        None
    };
    let h = get_host(state);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(reqs) = forwarded {
        h.push_shared_popup_requests(reqs);
    }
    if let Some(entry) = h.entries.get_mut(&id)
        && entry.content.is_none()
    {
        entry.content = Some(content);
    }
    if let Some(payload) = panic {
        std::panic::resume_unwind(payload);
    }
    out
}

impl PopupHost {
    /// Defers a backend event targeting a shared-state popup until `&mut S` is available.
    pub(super) fn maybe_defer_shared_event(&mut self, ev: BackendEvent) -> Option<BackendEvent> {
        let Some(id) = shared_event_target(&ev) else {
            return Some(ev);
        };
        let is_shared = self
            .entries
            .get(&id)
            .and_then(|e| e.content.as_deref())
            .is_some_and(PopupContent::is_shared);
        if !is_shared {
            return Some(ev);
        }
        if let BackendEvent::KeyboardFocus { id, focused } = ev {
            // Keep `owns_keyboard_focus()` accurate before the next `&mut S` sync turn (for example
            // when `handle_parent_focus_changed(false)` drains queued backend events).
            let _ = self.step_state_only(
                id,
                super::super::machine::PopupEvent::KeyboardFocusChanged { focused },
            );
        }
        self.shared
            .get_or_insert_with(Default::default)
            .push_event(ev);
        None
    }

    /// True when at least one open popup was opened with [`Self::open_shared`].
    pub fn has_shared_popups(&self) -> bool {
        self.order.iter().any(|id| {
            self.entries
                .get(id)
                .filter(|e| e.state.is_open())
                .and_then(|e| e.content.as_deref())
                .is_some_and(PopupContent::is_shared)
        })
    }

    /// Opens an anchored popup whose `view` and handlers run directly against the parent app's own
    /// state instance `S` (no cloned state or `Rc<RefCell<_>>` wrapper required).
    ///
    /// Register the host with `App::popup_host(|s| &mut s.host)` so changes on either the window
    /// or the popup automatically redraw the other, or drive it manually via
    /// [`PopupHost::poll_shared`].
    pub fn open_shared<S: 'static>(
        &mut self,
        spec: &PopupSpec,
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> PopupOutcome {
        let outcome = self.open(spec);
        if let PopupOutcome::Native(handle) = outcome {
            let id = handle.id();
            let (rev, forward_native) = {
                let shared = self.shared.get_or_insert_with(Default::default);
                #[cfg(not(target_arch = "wasm32"))]
                if handle.grab_attached() {
                    shared.focus.on_grabbing_popup_opened();
                }
                #[cfg(not(target_arch = "wasm32"))]
                let fwd = shared.forward_requests.then_some(shared.parent_open_urls_natively);
                #[cfg(target_arch = "wasm32")]
                let fwd: Option<bool> = None;
                (shared.revision, fwd)
            };
            let (dark, srgb, env) = (self.system_dark, self.srgb_blend, self.child_core_env());
            let default_scale = self.scale_factor;
            let bleed = self.effective_shadow_insets(id);
            let clipboard = &self.clipboard;
            if let Some(entry) = self.entries.get_mut(&id) {
                let scale = entry.effective_scale(default_scale);
                let size = entry.surface_size(bleed);
                let mut content = PopupContent::new_shared(view, size, scale, dark, srgb, rev);
                env.apply(content.core_mut());
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(open_urls_natively) = forward_native {
                    content.core_mut().enable_shared_popup_request_forwarding(open_urls_natively);
                }
                #[cfg(target_arch = "wasm32")]
                let _ = forward_native;
                clipboard.configure(&mut content);
                entry.content = Some(Box::new(content));
                entry.frame_wait.on_new_work();
            }
            self.reset_frame_retry();
        }
        outcome
    }

    /// Drains backend events, runs shared-state popup views and handlers against `state`, presents
    /// dirty popups, and returns `(notifications, state_mutated)`.
    ///
    /// Apps using `App::popup_host(|s| &mut s.host)` are synchronized automatically and can keep
    /// calling [`Self::poll_events`] (or [`Self::take_notifications`]) to inspect notifications.
    /// Re-entrant calls from inside a shared popup handler safely return `(Vec::new(), false)`.
    pub fn poll_shared<S: 'static>(
        state: &mut S,
        host: fn(&mut S) -> &mut PopupHost,
    ) -> (Vec<PopupNotification>, bool) {
        if host(state).shared.as_deref().is_some_and(|s| s.syncing) {
            return (Vec::new(), false);
        }
        let mutated = Self::sync_shared_inner(state, &host, None);
        let notes = host(state).notifications.drain(..).collect();
        (notes, mutated)
    }

    fn sync_shared_inner<S: 'static>(
        state: &mut S,
        get_host: &dyn Fn(&mut S) -> &mut PopupHost,
        parent_commit_gen: Option<u64>,
    ) -> bool {
        {
            let h = get_host(state);
            let Some(shared) = h.shared.as_deref_mut() else {
                // No shared popup has ever opened on this host; still drain ordinary popups only
                // when called explicitly via `poll_shared`.
                if parent_commit_gen.is_none() {
                    let now = h.clock.now();
                    let deferred = h.drain_backend_events(now);
                    h.poll_clipboard(now);
                    h.poll_a11y_receive(now);
                    h.flush_dirty_popups(&deferred, now);
                    h.sync_drop_targets();
                    h.sync_a11y();
                    if !h.has_retryable_frames() {
                        h.reset_frame_retry();
                    }
                }
                return false;
            };
            if shared.syncing {
                return false;
            }
            if let Some(commit_gen) = parent_commit_gen
                && shared.last_parent_commit_gen != Some(commit_gen)
            {
                shared.last_parent_commit_gen = Some(commit_gen);
                let _ = shared.bump_revision();
            }
            shared.syncing = true;
        }

        let mut any_mutated = false;
        let panic = catch_unwind_erased(&mut || {
            for _ in 0..MAX_SHARED_SYNC_PASSES {
                let (now, mut deferred, events, rev_before, count_before) = {
                    let h = get_host(state);
                    let now = h.clock.now();
                    let deferred = h.drain_backend_events(now);
                    #[cfg(not(target_arch = "wasm32"))]
                    focus::sync_peer_focus_flags(h);
                    h.poll_clipboard(now);
                    h.poll_a11y_receive(now);
                    let (events, rev) = match h.shared.as_deref_mut() {
                        Some(s) => (s.deferred_events.drain(..).collect::<Vec<_>>(), s.revision),
                        None => (Vec::new(), 0),
                    };
                    (now, deferred, events, rev, h.order.len())
                };

                let mut pass_mutated = false;
                for ev in events {
                    pass_mutated |= dispatch_shared_event(state, get_host, ev, &mut deferred, now);
                }

                let work: Vec<(PopupId, Option<u32>, PopupAnchorRect, f32)> = {
                    let h = get_host(state);
                    #[cfg(not(target_arch = "wasm32"))]
                    focus::sync_peer_focus_flags(h);
                    let cur_rev = h.shared.as_deref().map_or(0, |s| s.revision);
                    let mut list = Vec::new();
                    for &id in &h.order {
                        if deferred.contains(&id) {
                            continue;
                        }
                        let frame_pending = h.backend.as_ref().is_frame_pending(id);
                        let Some(entry) = h.entries.get_mut(&id) else {
                            continue;
                        };
                        let Some(content) = entry.content.as_deref_mut() else {
                            continue;
                        };
                        if !content.is_shared() {
                            continue;
                        }
                        if content.shared_seen_revision() != cur_rev {
                            content.mark_dirty();
                            entry.frame_wait.on_new_work();
                        }
                        if let PopupState::PendingCommit {
                            rect,
                            scale_factor,
                            configure_serial,
                            ..
                        } = entry.state
                        {
                            let scale = entry.effective_scale(scale_factor);
                            list.push((id, Some(configure_serial), rect, scale));
                            continue;
                        }
                        if !entry.state.is_mapped() {
                            continue;
                        }
                        let is_dirty = content.is_dirty() || content.has_pending_input();
                        let motion_due = !is_dirty
                            && entry.frame_wait != PendingFrameWait::AwaitingFrameCallback
                            && !frame_pending
                            && content.motion_is_due(now);
                        if !is_dirty && !motion_due {
                            continue;
                        }
                        if let Some(rect) = entry.state.rect() {
                            list.push((id, None, rect, entry.effective_scale(h.scale_factor)));
                        }
                    }
                    list
                };

                for (id, serial, rect, scale) in work {
                    let (m, was_def) =
                        prepare_and_present_shared(state, get_host, id, serial, rect, scale, now);
                    pass_mutated |= m;
                    if was_def && !deferred.contains(&id) {
                        deferred.push(id);
                    }
                }

                let (more_events, rev_after, count_after) = {
                    let h = get_host(state);
                    h.flush_dirty_popups(&deferred, now);
                    h.sync_drop_targets();
                    h.sync_a11y();
                    if !h.has_retryable_frames() {
                        h.reset_frame_retry();
                    }
                    let (more, rev) = h
                        .shared
                        .as_deref()
                        .map_or((false, 0), |s| (!s.deferred_events.is_empty(), s.revision));
                    (more, rev, h.order.len())
                };

                any_mutated |= pass_mutated;
                if !more_events && rev_after == rev_before && count_after <= count_before {
                    break;
                }
            }
        });

        if let Some(shared) = get_host(state).shared.as_deref_mut() {
            shared.syncing = false;
        }
        if let Some(payload) = panic {
            std::panic::resume_unwind(payload);
        }
        any_mutated
    }

    /// Returns the multiplier applied to precise trackpad/touchpad scroll deltas in this host's
    /// popups (default `1.0`).
    #[inline]
    pub fn trackpad_scroll_multiplier(&self) -> f32 {
        self.trackpad_scroll_multiplier
    }

    /// Sets the multiplier applied to precise trackpad/touchpad scroll deltas for every existing
    /// and future popup owned by this host (default `1.0`).
    ///
    /// Positive finite values are kept; zero, negative, or non-finite values restore `1.0`. Hosts
    /// connected via [`App::popup_host`](rune_host::app::App::popup_host) inherit and stay synced
    /// with the parent window's [`App::trackpad_scroll_multiplier`](rune_host::app::App::trackpad_scroll_multiplier)
    /// and [`Tx::set_trackpad_scroll_multiplier`] automatically.
    pub fn set_trackpad_scroll_multiplier(&mut self, multiplier: f32) {
        let multiplier = rune_el::runtime_pods::app::normalize_trackpad_scroll_multiplier(multiplier);
        if self.trackpad_scroll_multiplier == multiplier {
            return;
        }
        self.trackpad_scroll_multiplier = multiplier;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.core_mut().set_trackpad_scroll_multiplier(multiplier);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sync_parent_system_settings(
        &mut self,
        settings: crate::runtime::api::shared_popup::SharedPopupSystemSettings,
    ) -> bool {
        if self.system_settings == Some(settings) {
            return false;
        }
        self.system_settings = Some(settings);
        let mut any_dirtied = false;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut()
                && settings.apply(content.core_mut())
            {
                content.mark_dirty();
                entry.frame_wait.on_new_work();
                any_dirtied = true;
            }
        }
        if any_dirtied {
            self.reset_frame_retry();
        }
        any_dirtied
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn sync_parent_headless_env(
        &mut self,
        parent_clock: f64,
        parent_clipboard: Option<&crate::clipboard::MemoryClipboard>,
        parent_trackpad_scroll_multiplier: f32,
        parent_system_settings: crate::runtime::api::shared_popup::SharedPopupSystemSettings,
    ) -> bool {
        self.adopt_headless_viewport_if_unbound();
        if self.is_simulated() {
            self.clock.sync_parent_clock(parent_clock);
        }
        self.sync_parent_memory_clipboard(parent_clipboard);
        self.set_trackpad_scroll_multiplier(parent_trackpad_scroll_multiplier);
        self.sync_parent_system_settings(parent_system_settings)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn enable_shared_request_forwarding(&mut self, open_urls_natively: bool) {
        let Some(shared) = self.shared.as_deref_mut() else { return };
        if shared.forward_requests && shared.parent_open_urls_natively == open_urls_natively {
            return;
        }
        shared.forward_requests = true;
        shared.parent_open_urls_natively = open_urls_natively;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut()
                && content.is_shared()
            {
                content.core_mut().enable_shared_popup_request_forwarding(open_urls_natively);
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn push_shared_popup_requests(
        &mut self,
        reqs: Box<crate::runtime::api::shared_popup::SharedPopupRequests>,
    ) {
        let Some(shared) = self.shared.as_deref_mut() else { return };
        if !shared.forward_requests {
            return;
        }
        match shared.pending_requests.as_deref_mut() {
            Some(existing) => existing.extend(*reqs),
            None => shared.pending_requests = Some(reqs),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn flush_shared_popup_requests(&mut self, tx: &mut Tx) {
        if let Some(reqs) = self.shared.as_deref_mut().and_then(|s| s.pending_requests.take()) {
            reqs.push_into_tx(tx);
        }
    }

    pub(super) fn shared_popup_a11y_focused(&self, id: PopupId, os_focused: bool) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            focus::shared_popup_a11y_focused(self, id, os_focused)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = id;
            os_focused
        }
    }
}

impl rune_host::app::SharedPopupHost for PopupHost {
    fn sync_shared_for<S: 'static>(
        state: &mut S,
        host: fn(&mut S) -> &mut Self,
        parent_commit_gen: u64,
        tx: &mut Tx,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        host(state).enable_shared_request_forwarding(tx.open_urls_natively);
        let mutated = Self::sync_shared_inner(state, &host, Some(parent_commit_gen));
        let h = host(state);
        #[cfg(not(target_arch = "wasm32"))]
        h.flush_shared_popup_requests(tx);
        let _ = h.schedule_retry_wake(tx);
        mutated
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shared_popup_op_for<S: 'static>(
        state: &mut S,
        host: fn(&mut S) -> &mut Self,
        op: crate::runtime::api::shared_popup::SharedPopupOp,
        tx: &mut Tx,
    ) -> crate::runtime::api::shared_popup::SharedPopupOutcome {
        focus::run_shared_popup_op(state, &host, op, tx)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shared_popup_op_with<S: 'static>(
        state: &mut S,
        host: &dyn Fn(&mut S) -> &mut Self,
        op: crate::runtime::api::shared_popup::SharedPopupOp,
        tx: &mut Tx,
    ) -> crate::runtime::api::shared_popup::SharedPopupOutcome {
        focus::run_shared_popup_op(state, host, op, tx)
    }
}
