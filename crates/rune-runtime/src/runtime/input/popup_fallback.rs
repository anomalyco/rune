//! Opt-in in-window pop-up menu fallback (`App::on_popup_menu`, `PopupMenuRequest`,
//! `Tx::resolve_popup_menu`) for platforms without native pop-up menus (such as Linux).
//!
//! Lifecycle is one explicit state machine (`PopupFallbackState`, `step`) sitting beside
//! `self.host.popups` (`Popups`): at most one fallback menu is open at a time, picks from an
//! in-window modal menu defer until right after the commit that unmounts the modal (#2082
//! parity), and every menu resolves exactly once (on pick, Escape/outside click, window blur,
//! anchor removal, superseding request, or window close).

use super::*;
use crate::machine::Effects;
use crate::popup_menu::{PopupAnchor, PopupMenuRequest};

/// Maximum fallback deliveries in one frame turn (guards a hook that always opens another menu).
const MAX_FALLBACK_DELIVERIES: usize = 16;

/// Lifecycle state of the in-window fallback pop-up menu delivered to `App::on_popup_menu`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PopupFallbackState {
    /// No fallback pop-up menu is open.
    #[default]
    Idle,
    /// One fallback pop-up menu is open in the app's view, awaiting `Tx::resolve_popup_menu`.
    Open {
        /// Monotonic token distinguishing this open menu from earlier/later ones.
        token: u64,
        /// Key of the anchor element when `PopupAnchor::Key(key)` opened this menu.
        anchor_key: Option<String>,
        /// Target text-field path when this menu is a field menu (for modal-close deferral).
        field_path: Option<String>,
        /// Number of requests already queued behind this one when it opened (so a batch of
        /// menus queued together opens one after another, while a fresh request arriving
        /// later supersedes the open menu).
        queued_at_open: usize,
    },
    /// `Tx::resolve_popup_menu(Some(id))` arrived while a modal (the closing in-window menu)
    /// was still mounted: executes immediately after the commit unmounts it.
    DeferredPick {
        token: u64,
        id: String,
        field_path: Option<String>,
    },
}

impl PopupFallbackState {
    /// Whether a fallback menu is open or waiting on a post-commit pick.
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// Whether a fallback menu is currently open and still waiting for `Tx::resolve_popup_menu`.
    /// Returns `false` once answered (including during `DeferredPick` while a closing modal
    /// unmounts) or dismissed by Rune.
    #[inline]
    #[doc(hidden)] pub fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }
}

/// Events that drive [`step`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PopupFallbackEvent {
    /// A validated menu from `Popups` is opening for `App::on_popup_menu`.
    Open {
        anchor_key: Option<String>,
        field_path: Option<String>,
        queued_behind: usize,
    },
    /// `Tx::resolve_popup_menu(picked)` arrived; `defer` is true when a pick (`Some`) arrived
    /// while an active modal is still mounted.
    Resolve {
        picked: Option<String>,
        defer: bool,
    },
    /// The frame's commit finished, unmounting any closing modal.
    PostCommit,
    /// A fresh pop-up request arrived while a fallback menu was already open.
    Supersede,
    /// Window blur, anchor element removal, or window hide/close dismissed the open menu.
    Dismiss,
}

/// Effects returned by [`step`] for the caller to carry out.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PopupFallbackEffect {
    /// Deliver the newly opened [`PopupMenuRequest`] to `App::on_popup_menu`.
    Deliver,
    /// Resolve the open menu in `self.host.popups` with `picked` (or `None` on dismissal).
    Resolve(Option<String>),
}

/// Pure state transition for the in-window fallback pop-up menu lifecycle.
#[doc(hidden)] pub fn step(
    state: &mut PopupFallbackState,
    next_token: &mut u64,
    event: PopupFallbackEvent,
) -> Effects<PopupFallbackEffect> {
    match event {
        PopupFallbackEvent::Open { anchor_key, field_path, queued_behind } => {
            if !matches!(*state, PopupFallbackState::Idle) {
                return Effects::none();
            }
            *next_token = next_token.wrapping_add(1);
            *state = PopupFallbackState::Open {
                token: *next_token,
                anchor_key,
                field_path,
                queued_at_open: queued_behind,
            };
            Effects::one(PopupFallbackEffect::Deliver)
        }
        PopupFallbackEvent::Resolve { picked, defer } => match std::mem::take(state) {
            PopupFallbackState::Idle => Effects::none(),
            PopupFallbackState::Open { token, field_path, .. } => match (picked, defer) {
                (Some(id), true) => {
                    *state = PopupFallbackState::DeferredPick { token, id, field_path };
                    Effects::none()
                }
                (picked, _) => Effects::one(PopupFallbackEffect::Resolve(picked)),
            },
            PopupFallbackState::DeferredPick { token, id, field_path } => match picked {
                None => Effects::one(PopupFallbackEffect::Resolve(None)),
                Some(_) => {
                    *state = PopupFallbackState::DeferredPick { token, id, field_path };
                    Effects::none()
                }
            },
        },
        PopupFallbackEvent::PostCommit => match std::mem::take(state) {
            PopupFallbackState::DeferredPick { id, .. } => Effects::one(PopupFallbackEffect::Resolve(Some(id))),
            other => {
                *state = other;
                Effects::none()
            }
        },
        PopupFallbackEvent::Supersede | PopupFallbackEvent::Dismiss => match std::mem::take(state) {
            PopupFallbackState::Idle => Effects::none(),
            PopupFallbackState::Open { .. } | PopupFallbackState::DeferredPick { .. } => {
                Effects::one(PopupFallbackEffect::Resolve(None))
            }
        },
    }
}

impl RuntimeCore {
    /// Whether this runtime routes pop-up and text-field menus to `App::on_popup_menu` and
    /// `App::on_field_menu` even on platforms with native pop-up menus (macOS and Windows).
    #[inline]
    #[doc(hidden)] pub fn in_window_popup_menus(&self) -> bool {
        self.host.in_window_popup_menus
    }

    /// Configures whether pop-up and text-field menus route to `App::on_popup_menu` and
    /// `App::on_field_menu` even on platforms with native pop-up menus (macOS and Windows).
    #[inline]
    #[doc(hidden)] pub fn set_in_window_popup_menus(&mut self, enabled: bool) {
        self.host.in_window_popup_menus = enabled;
    }

    /// Whether the opt-in in-window pop-up menu fallback (`App::on_popup_menu`) is active for
    /// this runtime: when `App::on_popup_menu` is registered, NOT on `wasm32` (where
    /// `bridge.js:showMenu` renders `take_popup()`), and either native pop-up menus are
    /// unavailable or the app opted in via `App::in_window_popup_menus(true)`.
    #[doc(hidden)] pub fn popup_menu_fallback_active(&self, app: &dyn AppDriver) -> bool {
        if !app.has_on_popup_menu() {
            return false;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if self.host.force_popup_menu_fallback {
            return true;
        }
        !cfg!(target_arch = "wasm32") && (self.host.in_window_popup_menus || !crate::runtime::host_hooks::popup_menu_supported())
    }

    /// Advances `self.host.popup_fallback` via [`step`], keeping the live open flags in sync
    /// and marking the view dirty whenever the open state flips.
    fn step_popup_fallback(&mut self, event: PopupFallbackEvent) -> Effects<PopupFallbackEffect> {
        let was_open = self.host.popup_fallback.is_open();
        let effects = step(&mut self.host.popup_fallback, &mut self.host.popup_fallback_seq, event);
        let is_open = self.host.popup_fallback.is_open();
        if was_open != is_open {
            self.host.popup_fallback_open.set(is_open);
            if !is_open && let Some(flag) = self.host.popup_fallback_request_open.take() {
                flag.set(false);
            }
            self.commit.dirty = true;
        }
        effects
    }

    /// Resets `self.host.popup_fallback` to `Idle`, clearing live open flags and marking the
    /// view dirty when a fallback menu was open.
    #[doc(hidden)] pub fn clear_popup_fallback(&mut self) {
        let was_open = self.host.popup_fallback.is_open();
        self.host.popup_fallback = PopupFallbackState::Idle;
        self.host.popup_fallback_open.set(false);
        if let Some(flag) = self.host.popup_fallback_request_open.take() {
            flag.set(false);
        }
        if was_open {
            self.commit.dirty = true;
        }
    }

    /// Latches `Tx::resolve_popup_menu` during request latching.
    ///
    /// Unknown or disabled item ids are ignored and leave the menu open. Dismissals (`None`)
    /// resolve immediately; picks (`Some(id)`) defer until right after commit when an active
    /// modal (such as a closing `rune_kit::Menu`) is currently mounted.
    #[doc(hidden)] pub fn latch_popup_menu_resolution(
        &mut self,
        app: &mut dyn AppDriver,
        picked: Option<String>,
        one: &mut Tx,
    ) {
        if !self.host.popup_fallback.is_active() {
            return;
        }
        if let Some(id) = picked.as_deref() {
            let Some(request) = self.host.popups.front() else { return };
            let Some(item) = request.menu.find(id) else { return };
            if !item.enabled { return; }
        }
        let defer = picked.is_some() && self.active_modal().is_some();
        let effects = self.step_popup_fallback(PopupFallbackEvent::Resolve { picked, defer });
        if defer && matches!(self.host.popup_fallback, PopupFallbackState::DeferredPick { .. }) {
            self.commit.dirty = true;
            return;
        }
        for effect in effects {
            if let PopupFallbackEffect::Resolve(picked) = effect {
                // Validated against front() above; if an earlier callback already closed it, ignore.
                self.resolve_popup_into(app, picked.as_deref(), one).ok();
                self.latch_requests(app, one);
            }
        }
    }

    /// Moves newly queued pop-ups from `tx.popups` into `self.host.popups`. If a fallback menu
    /// is already open when a fresh request arrives, dismisses the open one with `None` first.
    #[doc(hidden)] pub fn latch_popups(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        let incoming: Vec<crate::popup_menu::Request> = tx.take_cold(|cold| &mut cold.popups).into_iter().filter_map(|call| call.take()).collect();
        if incoming.is_empty() {
            return;
        }
        if !crate::compose::offscreen_dialogs_suppressed() {
            if self.host.popup_fallback.is_active() {
                let effects = self.step_popup_fallback(PopupFallbackEvent::Supersede);
                for effect in effects {
                    if let PopupFallbackEffect::Resolve(picked) = effect {
                        // Dismissing an open menu with None before superseding; ignore if already closed.
                        self.resolve_popup_into(app, picked.as_deref(), tx).ok();
                    }
                }
            } else if self.front_is_text_menu() {
                // An app `Tx::popup_menu` supersedes any open or queued native text menu so it is
                // never blocked behind a floating selection toolbar.
                self.resolve_popup_into(app, None, tx).ok();
            }
        }
        self.host.popups.extend(incoming);
    }

    /// Dismisses an open fallback pop-up menu (e.g. on window blur), answering `None` once.
    #[doc(hidden)] pub fn dismiss_popup_menu_fallback(&mut self, app: &mut dyn AppDriver) {
        if !self.host.popup_fallback.is_active() {
            return;
        }
        let effects = self.step_popup_fallback(PopupFallbackEvent::Dismiss);
        for effect in effects {
            if let PopupFallbackEffect::Resolve(picked) = effect {
                // Dismissing on window blur; ignore if already closed.
                self.resolve_popup(app, picked.as_deref()).ok();
            }
        }
    }

    /// Runs right after a frame commit: executes any deferred modal-close pick now that the
    /// closing in-window modal has unmounted (#2082 parity).
    #[doc(hidden)] pub fn finish_deferred_popup_menu(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        mut end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) {
        let PopupFallbackState::DeferredPick { field_path, .. } = &self.host.popup_fallback else {
            return;
        };
        let field_missing = field_path.as_deref().is_some_and(|p| self.live(p).is_none());
        let can_copy_snapshot = field_missing
            && self.active_modal().is_none()
            && self.host.popups.front().is_some_and(|req| {
                req.field.as_deref().is_some_and(|f| {
                    Some(f.path()) == field_path.as_deref()
                        && f.copy_text.as_deref().is_some_and(|t| !t.is_empty())
                })
            });
        let effects = self.step_popup_fallback(PopupFallbackEvent::PostCommit);
        for effect in effects {
            if let PopupFallbackEffect::Resolve(picked) = effect {
                let keep_pick = !field_missing || (can_copy_snapshot && picked.as_deref() == Some("copy"));
                let effective = if keep_pick { picked } else { None };
                let mut post_tx = self.transaction(app);
                // If the item changed or closed while closing the modal, fall back to None.
                if self.resolve_popup_into(app, effective.as_deref(), &mut post_tx).is_err() {
                    self.resolve_popup_into(app, None, &mut post_tx).ok();
                }
                self.flush_popup_post_tx(app, post_tx, tx, end_of_frame.as_deref_mut());
            }
        }
    }

    /// Runs after `step_motion` has populated fresh `self.paint.drawn` rects: auto-dismisses
    /// an open fallback menu whose key anchor left the tree or was superseded by a fresh
    /// request, and delivers any queued pop-up to `App::on_popup_menu`. Returns `true` when
    /// state changed and was committed (so the caller repaints the newly mounted menu).
    #[inline]
    #[doc(hidden)] pub fn deliver_popup_menu_fallback_after_paint(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) -> bool {
        if !self.host.popup_fallback.is_active() && self.host.popups.is_empty() {
            return false;
        }
        self.deliver_popup_menu_fallback_after_paint_cold(app, tx, end_of_frame)
    }

    #[cold]
    #[inline(never)]
    fn deliver_popup_menu_fallback_after_paint_cold(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        mut end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) -> bool {
        if crate::compose::offscreen_dialogs_suppressed() {
            return false;
        }
        let mut changed = false;
        let auto_event = match &self.host.popup_fallback {
            PopupFallbackState::Open { queued_at_open, .. } if self.host.popups.len() > *queued_at_open + 1 => {
                Some(PopupFallbackEvent::Supersede)
            }
            PopupFallbackState::Open { anchor_key: Some(key), .. } if self.anchor_rect(key).is_none() => {
                Some(PopupFallbackEvent::Dismiss)
            }
            _ => None,
        };
        if let Some(ev) = auto_event {
            let effects = self.step_popup_fallback(ev);
            for effect in effects {
                if let PopupFallbackEffect::Resolve(picked) = effect {
                    let mut post_tx = self.transaction(app);
                    // Auto-dismissing on anchor removal or supersede; ignore if already closed.
                    self.resolve_popup_into(app, picked.as_deref(), &mut post_tx).ok();
                    self.flush_popup_post_tx(app, post_tx, tx, end_of_frame.as_deref_mut());
                    changed = true;
                }
            }
        }
        if !self.popup_menu_fallback_active(app) {
            return changed;
        }
        for _ in 0..MAX_FALLBACK_DELIVERIES {
            if self.host.popups.is_empty() || self.host.popups.is_open() || self.popup_waits_for_layout() {
                break;
            }
            if !self.deliver_one_popup_fallback(app, tx, end_of_frame.as_deref_mut()) {
                break;
            }
            changed = true;
        }
        changed
    }

    /// Called by `popup_menu::Presenter::open_core` when `on_popup_menu` handles pop-ups on this
    /// platform (e.g. a pop-up queued via `AppHandle::update` between frames). Returns `true`
    /// when the host should request a redraw.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn deliver_popup_menu_fallback_from_host(&mut self, app: &mut dyn AppDriver) -> bool {
        let mut redraw = false;
        for _ in 0..MAX_FALLBACK_DELIVERIES {
            if self.host.popups.is_empty() || self.host.popups.is_open() {
                break;
            }
            if self.popup_waits_for_layout() {
                return true;
            }
            let mut tx = self.transaction(app);
            if !self.deliver_one_popup_fallback_no_commit(app, &mut tx) {
                break;
            }
            merge(&mut self.frame.pending, tx);
            redraw = true;
        }
        redraw
    }

    fn deliver_one_popup_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) -> bool {
        let mut post_tx = self.transaction(app);
        // Land the newly opened in-window fallback menu immediately so it is opaque and hit-testable on frame 0.
        post_tx.commit = post_tx.commit.instant();
        if !self.deliver_one_popup_fallback_no_commit(app, &mut post_tx) {
            return false;
        }
        self.commit.dirty = true;
        self.flush_popup_post_tx(app, post_tx, tx, end_of_frame);
        true
    }

    fn deliver_one_popup_fallback_no_commit(&mut self, app: &mut dyn AppDriver, post_tx: &mut Tx) -> bool {
        if crate::compose::offscreen_dialogs_suppressed() || self.host.popups.front_is_offscreen() {
            return false;
        }
        let Some(front) = self.host.popups.front() else { return false };
        if self.host.text_menus && front.text_menu {
            return false;
        }
        let anchor = front.anchor.clone();
        let anchor_key = match &anchor {
            PopupAnchor::Key(k) => Some(k.clone()),
            PopupAnchor::Point(..) => None,
        };
        let field_path = front.field.as_deref().map(|f| f.path().to_owned());
        let queued_behind = self.host.popups.len().saturating_sub(1);
        match self.take_popup() {
            None => false,
            Some(None) => {
                // Invalid menu (missing key or duplicate id) answers None immediately.
                self.resolve_popup_into(app, None, post_tx).ok();
                self.latch_requests(app, post_tx);
                true
            }
            Some(Some(show)) => {
                let request = PopupMenuRequest::from_show(&show, anchor, self.zoom());
                let effects = self.step_popup_fallback(
                    PopupFallbackEvent::Open { anchor_key, field_path, queued_behind },
                );
                for effect in effects {
                    if matches!(effect, PopupFallbackEffect::Deliver) {
                        self.host.popup_fallback_request_open = Some(request.open_flag());
                        let mut one = self.transaction(app);
                        one.cold_mut().popup_menu_opened = true;
                        if self.panic_recovery_enabled() {
                            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.on_popup_menu(request.clone(), &mut one))) {
                                Ok(()) => {
                                    if !one.stays_local() { app.notify_state_changed(); }
                                    merge(post_tx, one);
                                    self.latch_requests(app, post_tx);
                                }
                                Err(payload) => {
                                    drop(one);
                                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                                    app.notify_state_changed();
                                }
                            }
                        } else {
                            app.on_popup_menu(request.clone(), &mut one);
                            if !one.stays_local() { app.notify_state_changed(); }
                            merge(post_tx, one);
                            self.latch_requests(app, post_tx);
                        }
                    }
                }
                self.commit.dirty = true;
                self.commit.note_state_mutated();
                true
            }
        }
    }

    /// Flushes a post-commit popup resolution or delivery transaction: drains any memory-clipboard
    /// paste queued by a field menu, carries `EndOfFrameRequests` and wakes, and commits dirty
    /// state changes in the same frame. `finish_deferred_field_menu` uses it too.
    #[doc(hidden)] pub fn flush_popup_post_tx(
        &mut self,
        app: &mut dyn AppDriver,
        mut post_tx: Tx,
        tx: &mut Tx,
        end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) {
        let wanted_paste = post_tx.cold().is_some_and(|cold| cold.paste > 0);
        let mut deferred = crate::runtime::frame::EndOfFrameRequests::take_from(&mut post_tx);
        self.latch_requests(app, &mut post_tx);
        if wanted_paste && self.edit.clipboard().is_some() {
            let mut taken = self.take_action_queue().into_vec();
            for queued in taken.drain(..) {
                if !matches!(queued.action, Action::Paste(..)) {
                    self.frame.queue.push_queued(queued);
                    continue;
                }
                let res = self.run_action(app, queued.action, queued.press_activation, queued.mods_snapshot, &mut post_tx);
                if res.ran {
                    self.commit.dirty = true;
                }
                if res.shared {
                    app.notify_state_changed();
                }
            }
            self.recycle_action_vec(taken);
            deferred.extend_from(&mut post_tx);
            self.latch_requests(app, &mut post_tx);
        }
        if let Some(dst) = end_of_frame {
            dst.extend(deferred);
        } else {
            deferred.restore_into(&mut post_tx);
        }
        self.schedule_tx_wakes(&mut post_tx);
        if self.commit.dirty || self.commit.relayout || self.kbd.focus_request.is_some() {
            self.capture_keeps(&mut post_tx);
            self.commit.set_state_unchanged(false);
            self.commit_for(app, &post_tx, CommitWhy::DIRTY);
            self.apply_keeps(app);
        }
        merge(tx, post_tx);
    }
}
