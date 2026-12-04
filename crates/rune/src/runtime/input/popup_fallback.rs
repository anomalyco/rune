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

/// The window's menu routing: whether pop-up and text-field menus are shown in-window, and the
/// token numbering each fallback menu it opened.
#[derive(Default)]
pub(in crate::runtime) struct Menus {
    /// Opt-in (`App::in_window_popup_menus`) routing pop-up and field menus to `App::on_popup_menu`
    /// / `App::on_field_menu` on macOS and Windows too.
    pub(in crate::runtime) in_window: bool,
    /// Monotonic token tagging each fallback menu opened, so a deferred pick never matches a newer
    /// menu.
    pub(in crate::runtime) seq: u64,
}

/// Which fallback menu an open [`FallbackMenu`] is showing, and what resolving or dismissing it
/// has to answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuKind {
    /// The in-window pop-up menu `App::on_popup_menu` shows for `self.host.popups`, opened on an
    /// element (`anchor_key`) or a point, with the field it belongs to when it is a field's menu
    /// presented through the pop-up hook.
    Popup {
        anchor_key: Option<String>,
        field_path: Option<String>,
    },
    /// The text field's menu `App::on_field_menu` shows; its payload waits in
    /// `HostState::field_menu_fallback`.
    Field,
}

/// Lifecycle state of the in-window fallback menu (a pop-up or a text field's), delivered to
/// `App::on_popup_menu` or `App::on_field_menu`: at most one is open at a time, and it resolves
/// exactly once. Picks from an in-window modal menu defer until right after the commit that
/// unmounts the modal (#2082 parity).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PopupFallbackState {
    /// No fallback menu is open.
    #[default]
    Idle,
    /// One fallback menu is open in the app's view, awaiting `Tx::resolve_popup_menu` or
    /// `Tx::resolve_field_menu`.
    Open {
        /// Monotonic token distinguishing this open menu from earlier/later ones.
        token: u64,
        /// What kind of menu it is, and what dismissing it needs.
        kind: MenuKind,
        /// Number of requests already queued behind this one when it opened (so a batch of
        /// menus queued together opens one after another, while a fresh request arriving
        /// later supersedes the open menu).
        queued_at_open: usize,
    },
    /// A pick (`Some(id)`) arrived while a modal (the closing in-window menu) was still mounted:
    /// executes immediately after the commit unmounts it.
    DeferredPick {
        token: u64,
        id: String,
        kind: MenuKind,
    },
}

/// The unified fallback menu state machine: pop-up menus and text fields' menus share one
/// lifecycle ([`step`]).
pub(crate) type FallbackMenu = PopupFallbackState;

impl PopupFallbackState {
    /// Whether a fallback menu is open or waiting on a post-commit pick.
    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// Whether the open fallback menu is a pop-up menu (rather than a text field's).
    #[inline]
    pub(crate) fn is_popup(&self) -> bool {
        matches!(self.kind(), Some(MenuKind::Popup { .. }))
    }

    /// The open menu's kind.
    #[inline]
    pub(crate) fn kind(&self) -> Option<&MenuKind> {
        match self {
            Self::Open { kind, .. } | Self::DeferredPick { kind, .. } => Some(kind),
            Self::Idle => None,
        }
    }
}

/// Events that drive [`step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PopupFallbackEvent {
    /// A validated menu from `Popups` is opening for `App::on_popup_menu`.
    Open {
        anchor_key: Option<String>,
        field_path: Option<String>,
        queued_behind: usize,
    },
    /// A text field's menu is opening for `App::on_field_menu`, its payload already waiting.
    OpenField { queued_behind: usize },
    /// `Tx::resolve_popup_menu(picked)` or `Tx::resolve_field_menu(picked)` arrived; `defer` is
    /// true when a pick (`Some`) arrived while an active modal is still mounted.
    Resolve { picked: Option<String>, defer: bool },
    /// The frame's commit finished, unmounting any closing modal.
    PostCommit,
    /// A fresh pop-up request arrived while a fallback menu was already open.
    Supersede,
    /// Window blur, anchor element removal, or window hide/close dismissed the open menu.
    Dismiss,
    /// A deferred text field pick found its field still covered after the commit: the menu stays
    /// open and the pick is dropped.
    Reopen,
}

/// Effects returned by [`step`] for the caller to carry out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PopupFallbackEffect {
    /// Deliver the newly opened [`PopupMenuRequest`] to `App::on_popup_menu`.
    Deliver,
    /// Resolve the open pop-up menu in `self.host.popups` with `picked` (or `None` on dismissal).
    Resolve(Option<String>),
    /// Resolve the open text field's menu with `picked` (or `None` on dismissal).
    ResolveField(Option<String>),
}

/// The effect that resolves `kind`'s menu with `picked`.
fn resolve_effect(kind: MenuKind, picked: Option<String>) -> Effects<PopupFallbackEffect> {
    match kind {
        MenuKind::Popup { .. } => Effects::one(PopupFallbackEffect::Resolve(picked)),
        MenuKind::Field => Effects::one(PopupFallbackEffect::ResolveField(picked)),
    }
}

/// Pure state transition for the in-window fallback menu lifecycle, shared by pop-up menus and
/// text fields' menus.
pub(crate) fn step(
    state: &mut PopupFallbackState,
    next_token: &mut u64,
    event: PopupFallbackEvent,
) -> Effects<PopupFallbackEffect> {
    match event {
        PopupFallbackEvent::Open {
            anchor_key,
            field_path,
            queued_behind,
        } => {
            if !matches!(*state, PopupFallbackState::Idle) {
                return Effects::none();
            }
            *next_token = next_token.wrapping_add(1);
            *state = PopupFallbackState::Open {
                token: *next_token,
                kind: MenuKind::Popup {
                    anchor_key,
                    field_path,
                },
                queued_at_open: queued_behind,
            };
            Effects::one(PopupFallbackEffect::Deliver)
        }
        PopupFallbackEvent::OpenField { queued_behind } => {
            if !matches!(*state, PopupFallbackState::Idle) {
                return Effects::none();
            }
            *next_token = next_token.wrapping_add(1);
            *state = PopupFallbackState::Open {
                token: *next_token,
                kind: MenuKind::Field,
                queued_at_open: queued_behind,
            };
            Effects::none()
        }
        PopupFallbackEvent::Resolve { picked, defer } => match std::mem::take(state) {
            PopupFallbackState::Idle => Effects::none(),
            PopupFallbackState::Open { token, kind, .. } => match (picked, defer) {
                (Some(id), true) => {
                    *state = PopupFallbackState::DeferredPick { token, id, kind };
                    Effects::none()
                }
                (picked, _) => resolve_effect(kind, picked),
            },
            PopupFallbackState::DeferredPick { token, id, kind } => match picked {
                None => resolve_effect(kind, None),
                Some(_) => {
                    *state = PopupFallbackState::DeferredPick { token, id, kind };
                    Effects::none()
                }
            },
        },
        PopupFallbackEvent::PostCommit => match std::mem::take(state) {
            PopupFallbackState::DeferredPick { id, kind, .. } => resolve_effect(kind, Some(id)),
            other => {
                *state = other;
                Effects::none()
            }
        },
        PopupFallbackEvent::Reopen => match std::mem::take(state) {
            PopupFallbackState::DeferredPick { token, kind, .. } => {
                *state = PopupFallbackState::Open { token, kind, queued_at_open: 0 };
                Effects::none()
            }
            other => {
                *state = other;
                Effects::none()
            }
        },
        PopupFallbackEvent::Supersede | PopupFallbackEvent::Dismiss => {
            match std::mem::take(state) {
                PopupFallbackState::Idle => Effects::none(),
                PopupFallbackState::Open { kind, .. }
                | PopupFallbackState::DeferredPick { kind, .. } => resolve_effect(kind, None),
            }
        }
    }
}
impl RuntimeCore {
    /// Whether this runtime routes pop-up and text-field menus to `App::on_popup_menu` and
    /// `App::on_field_menu` even on platforms with native pop-up menus (macOS and Windows).
    #[inline]
    pub(crate) fn in_window_popup_menus(&self) -> bool {
        self.host.menus.in_window
    }

    /// Configures whether pop-up and text-field menus route to `App::on_popup_menu` and
    /// `App::on_field_menu` even on platforms with native pop-up menus (macOS and Windows).
    #[inline]
    pub(crate) fn set_in_window_popup_menus(&mut self, enabled: bool) {
        self.host.menus.in_window = enabled;
    }

    /// Whether the opt-in in-window pop-up menu fallback (`App::on_popup_menu`) is active for
    /// this runtime: when `App::on_popup_menu` is registered, NOT on `wasm32` (where
    /// `bridge.js:showMenu` renders `take_popup()`), and either native pop-up menus are
    /// unavailable or the app opted in via `App::in_window_popup_menus(true)`.
    pub(crate) fn popup_menu_fallback_active(&self, app: &dyn AppDriver) -> bool {
        if !app.has_on_popup_menu() {
            return false;
        }
        #[cfg(test)]
        if self.host.force_popup_menu_fallback {
            return true;
        }
        !cfg!(target_arch = "wasm32")
            && (self.host.menus.in_window || !crate::popup_menu_supported())
    }

    /// Latches `Tx::resolve_popup_menu` during request latching.
    ///
    /// Unknown or disabled item ids are ignored and leave the menu open. Dismissals (`None`)
    /// resolve immediately; picks (`Some(id)`) defer until right after commit when an active
    /// modal (such as a closing `rune_kit::Menu`) is currently mounted.
    pub(in crate::runtime) fn latch_popup_menu_resolution(
        &mut self,
        app: &mut dyn AppDriver,
        picked: Option<String>,
        one: &mut Tx,
    ) {
        if !self.host.popup_fallback.is_popup() {
            return;
        }
        if let Some(id) = picked.as_deref() {
            let Some(request) = self.host.popups.front() else {
                return;
            };
            let Some(item) = request.menu.find(id) else {
                return;
            };
            if !item.enabled {
                return;
            }
        }
        let defer = picked.is_some() && self.active_modal().is_some();
        let effects = step(
            &mut self.host.popup_fallback,
            &mut self.host.menus.seq,
            PopupFallbackEvent::Resolve { picked, defer },
        );
        if defer
            && matches!(
                self.host.popup_fallback,
                PopupFallbackState::DeferredPick { .. }
            )
        {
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
    pub(in crate::runtime) fn latch_popups(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        let incoming: Vec<crate::popup_menu::Request> = tx
            .take_cold(|cold| &mut cold.popups)
            .into_iter()
            .filter_map(|call| call.take())
            .collect();
        if incoming.is_empty() {
            return;
        }
        if self.host.popup_fallback.is_popup() {
            let effects = step(
                &mut self.host.popup_fallback,
                &mut self.host.menus.seq,
                PopupFallbackEvent::Supersede,
            );
            for effect in effects {
                if let PopupFallbackEffect::Resolve(picked) = effect {
                    // Dismissing an open menu with None before superseding; ignore if already closed.
                    self.resolve_popup_into(app, picked.as_deref(), tx).ok();
                }
            }
        } else if self.host.popup_fallback.is_active() {
            // A text field's own menu yields to a fresh app pop-up.
            let effects = step(
                &mut self.host.popup_fallback,
                &mut self.host.menus.seq,
                PopupFallbackEvent::Dismiss,
            );
            for effect in effects {
                if let PopupFallbackEffect::ResolveField(picked) = effect {
                    self.resolve_field_menu_fallback(app, picked.as_deref(), tx);
                }
            }
        } else if self.front_is_text_menu() {
            // An app `Tx::popup_menu` supersedes any open or queued native text menu so it is
            // never blocked behind a floating selection toolbar.
            self.resolve_popup_into(app, None, tx).ok();
        }
        self.host.popups.extend(incoming);
    }

    /// Dismisses an open fallback pop-up menu (e.g. on window blur), answering `None` once.
    pub(in crate::runtime) fn dismiss_popup_menu_fallback(&mut self, app: &mut dyn AppDriver) {
        if !self.host.popup_fallback.is_active() {
            return;
        }
        let effects = step(
            &mut self.host.popup_fallback,
            &mut self.host.menus.seq,
            PopupFallbackEvent::Dismiss,
        );
        for effect in effects {
            match effect {
                PopupFallbackEffect::Resolve(picked) => {
                    // Dismissing on window blur; ignore if already closed.
                    self.resolve_popup(app, picked.as_deref()).ok();
                }
                PopupFallbackEffect::ResolveField(picked) => {
                    let mut one = self.transaction(app);
                    self.resolve_field_menu_fallback(app, picked.as_deref(), &mut one);
                    self.latch_requests(app, &mut one);
                    merge(&mut self.frame.pending, one);
                }
                PopupFallbackEffect::Deliver => {}
            }
        }
    }

    /// Runs right after a frame commit: executes any deferred modal-close pick now that the
    /// closing in-window modal has unmounted (#2082 parity).
    pub(in crate::runtime) fn finish_deferred_popup_menu(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        mut end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) {
        let PopupFallbackState::DeferredPick {
            kind: MenuKind::Popup { field_path, .. },
            ..
        } = &self.host.popup_fallback
        else {
            return;
        };
        let field_missing = field_path
            .as_deref()
            .is_some_and(|p| self.live(p).is_none());
        let effects = step(
            &mut self.host.popup_fallback,
            &mut self.host.menus.seq,
            PopupFallbackEvent::PostCommit,
        );
        for effect in effects {
            if let PopupFallbackEffect::Resolve(picked) = effect {
                let effective = if field_missing { None } else { picked };
                let mut post_tx = self.transaction(app);
                // If the item changed or closed while closing the modal, fall back to None.
                if self
                    .resolve_popup_into(app, effective.as_deref(), &mut post_tx)
                    .is_err()
                {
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
    pub(in crate::runtime) fn deliver_popup_menu_fallback_after_paint(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        mut end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) -> bool {
        let mut changed = false;
        let auto_event = match &self.host.popup_fallback {
            PopupFallbackState::Open {
                queued_at_open,
                kind: MenuKind::Popup { .. },
                ..
            } if self.host.popups.len() > *queued_at_open + 1 => {
                Some(PopupFallbackEvent::Supersede)
            }
            PopupFallbackState::Open {
                kind:
                    MenuKind::Popup {
                        anchor_key: Some(key),
                        ..
                    },
                ..
            } if self.anchor_rect(key).is_none() => Some(PopupFallbackEvent::Dismiss),
            _ => None,
        };
        if let Some(ev) = auto_event {
            let effects = step(&mut self.host.popup_fallback, &mut self.host.menus.seq, ev);
            for effect in effects {
                if let PopupFallbackEffect::Resolve(picked) = effect {
                    let mut post_tx = self.transaction(app);
                    // Auto-dismissing on anchor removal or supersede; ignore if already closed.
                    self.resolve_popup_into(app, picked.as_deref(), &mut post_tx)
                        .ok();
                    self.flush_popup_post_tx(app, post_tx, tx, end_of_frame.as_deref_mut());
                    changed = true;
                }
            }
        }
        if !self.popup_menu_fallback_active(app) {
            return changed;
        }
        for _ in 0..MAX_FALLBACK_DELIVERIES {
            if self.host.popups.is_empty()
                || self.host.popups.is_open()
                || self.popup_waits_for_layout()
            {
                break;
            }
            if self.yield_field_menu_to_popup(app, tx) {
                changed = true;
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
    pub(crate) fn deliver_popup_menu_fallback_from_host(
        &mut self,
        app: &mut dyn AppDriver,
    ) -> bool {
        let mut redraw = false;
        for _ in 0..MAX_FALLBACK_DELIVERIES {
            if self.host.popups.is_empty() || self.host.popups.is_open() {
                break;
            }
            if self.popup_waits_for_layout() {
                return true;
            }
            let mut tx = self.transaction(app);
            if self.yield_field_menu_to_popup(app, &mut tx) {
                redraw = true;
            }
            if !self.deliver_one_popup_fallback_no_commit(app, &mut tx) {
                // Keep what yielding the field menu latched even when no pop-up opened.
                merge(&mut self.frame.pending, tx);
                break;
            }
            merge(&mut self.frame.pending, tx);
            redraw = true;
        }
        redraw
    }

    /// Resolves an open text field's fallback menu with `None` so a fresh app pop-up can open:
    /// one fallback menu is open at a time, and a field's menu yields to an app pop-up. A pick
    /// already deferred waits for its commit instead. Returns `true` when it resolved a menu.
    fn yield_field_menu_to_popup(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        if !matches!(self.host.popup_fallback, PopupFallbackState::Open { kind: MenuKind::Field, .. }) {
            return false;
        }
        let mut yielded = false;
        let effects = step(&mut self.host.popup_fallback, &mut self.host.menus.seq, PopupFallbackEvent::Supersede);
        for effect in effects {
            if let PopupFallbackEffect::ResolveField(picked) = effect {
                self.resolve_field_menu_fallback(app, picked.as_deref(), tx);
                yielded = true;
            }
        }
        yielded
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

    fn deliver_one_popup_fallback_no_commit(
        &mut self,
        app: &mut dyn AppDriver,
        post_tx: &mut Tx,
    ) -> bool {
        // Another fallback menu is open (a text field's, unless its caller yielded it): leave the
        // queued pop-up for that caller to deliver rather than dropping it.
        if !matches!(self.host.popup_fallback, PopupFallbackState::Idle) {
            return false;
        }
        // No fallback menu is open, so a field menu's payload here was cancelled (its state is
        // reset by `cancel_popups`): this pop-up owns the one fallback menu now.
        self.host.field_menu_fallback = None;
        let Some(front) = self.host.popups.front() else {
            return false;
        };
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
                let effects = step(
                    &mut self.host.popup_fallback,
                    &mut self.host.menus.seq,
                    PopupFallbackEvent::Open {
                        anchor_key,
                        field_path,
                        queued_behind,
                    },
                );
                for effect in effects {
                    if matches!(effect, PopupFallbackEffect::Deliver) {
                        let mut one = self.transaction(app);
                        one.cold_mut().popup_menu_opened = true;
                        if self.panic_recovery_enabled() {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                app.on_popup_menu(request.clone(), &mut one)
                            })) {
                                Ok(()) => {
                                    if !one.stays_local() {
                                        app.notify_state_changed();
                                    }
                                    merge(post_tx, one);
                                    self.latch_requests(app, post_tx);
                                }
                                Err(payload) => {
                                    drop(one);
                                    self.handle_caught_panic(
                                        app,
                                        panic_recovery::PanicPhase::Handler,
                                        payload,
                                    );
                                    app.notify_state_changed();
                                }
                            }
                        } else {
                            app.on_popup_menu(request.clone(), &mut one);
                            if !one.stays_local() {
                                app.notify_state_changed();
                            }
                            merge(post_tx, one);
                            self.latch_requests(app, post_tx);
                        }
                    }
                }
                self.commit.dirty = true;
                true
            }
        }
    }

    /// Flushes a post-commit popup resolution or delivery transaction: drains any memory-clipboard
    /// paste queued by a field menu, carries `EndOfFrameRequests` and wakes, and commits dirty
    /// state changes in the same frame. `finish_deferred_field_menu` uses it too.
    pub(in crate::runtime) fn flush_popup_post_tx(
        &mut self,
        app: &mut dyn AppDriver,
        mut post_tx: Tx,
        tx: &mut Tx,
        end_of_frame: Option<&mut crate::runtime::frame::EndOfFrameRequests>,
    ) {
        let wanted_paste = post_tx.cold().is_some_and(|cold| cold.paste);
        let mut deferred = crate::runtime::frame::EndOfFrameRequests::take_from(&mut post_tx);
        self.latch_requests(app, &mut post_tx);
        if wanted_paste && self.edit.clipboard().is_some() {
            for queued in std::mem::take(&mut self.frame.queue) {
                if !matches!(queued.action, Action::Paste(..)) {
                    self.frame.queue.push_queued(queued);
                    continue;
                }
                let res = self.run_action(app, queued.action, &mut post_tx);
                if res.ran {
                    self.commit.dirty = true;
                }
                if res.shared {
                    app.notify_state_changed();
                }
            }
            deferred.extend_from(&mut post_tx);
            self.latch_requests(app, &mut post_tx);
        }
        if let Some(dst) = end_of_frame {
            dst.extend(deferred);
        } else {
            deferred.restore_into(&mut post_tx);
        }
        self.schedule_wakes(post_tx.wakes.drain(..));
        if self.commit.dirty || self.commit.relayout || self.kbd.focus_request.is_some() {
            self.capture_keeps(&mut post_tx);
            self.commit.set_state_unchanged(false);
            self.commit_for(app, &post_tx, CommitWhy::DIRTY);
            self.apply_keeps(app);
        }
        merge(tx, post_tx);
    }
}

#[cfg(test)]
mod fallback_menu_tests {
    use super::*;

    #[test]
    fn a_field_menu_shares_the_fallback_lifecycle_without_a_delivery() {
        let mut state = PopupFallbackState::Idle;
        let mut seq = 0;
        assert!(step(
            &mut state,
            &mut seq,
            PopupFallbackEvent::OpenField { queued_behind: 0 }
        )
        .into_iter()
        .next()
        .is_none());
        assert_eq!(state.kind(), Some(&MenuKind::Field));
        assert_eq!(seq, 1);
        // A deferred pick waits for the commit, then resolves the field's menu.
        assert!(step(
            &mut state,
            &mut seq,
            PopupFallbackEvent::Resolve {
                picked: Some("copy".into()),
                defer: true
            }
        )
        .into_iter()
        .next()
        .is_none());
        assert!(matches!(
            state,
            PopupFallbackState::DeferredPick {
                kind: MenuKind::Field,
                ..
            }
        ));
        let effects: Vec<_> = step(&mut state, &mut seq, PopupFallbackEvent::PostCommit)
            .into_iter()
            .collect();
        assert_eq!(
            effects,
            vec![PopupFallbackEffect::ResolveField(Some("copy".into()))]
        );
        assert_eq!(state, PopupFallbackState::Idle);
        // A pop-up menu's dismissal never borrows the field's resolver.
        assert_eq!(
            step(
                &mut state,
                &mut seq,
                PopupFallbackEvent::Open {
                    anchor_key: None,
                    field_path: None,
                    queued_behind: 0
                }
            )
            .into_iter()
            .next(),
            Some(PopupFallbackEffect::Deliver),
        );
        let effects: Vec<_> = step(&mut state, &mut seq, PopupFallbackEvent::Dismiss)
            .into_iter()
            .collect();
        assert_eq!(effects, vec![PopupFallbackEffect::Resolve(None)]);
        assert!(!state.is_popup() && !state.is_active());
    }

    #[test]
    fn a_pick_still_covered_after_commit_reopens_the_same_menu() {
        let mut state = PopupFallbackState::Idle;
        let mut seq = 0;
        step(&mut state, &mut seq, PopupFallbackEvent::OpenField { queued_behind: 0 }).into_iter().for_each(drop);
        step(&mut state, &mut seq, PopupFallbackEvent::Resolve { picked: Some("copy".into()), defer: true }).into_iter().for_each(drop);
        assert!(matches!(state, PopupFallbackState::DeferredPick { token: 1, .. }));
        // The field is still covered: the menu opens again under the same token, pick dropped.
        assert_eq!(step(&mut state, &mut seq, PopupFallbackEvent::Reopen).into_iter().next(), None);
        assert_eq!(state, PopupFallbackState::Open { token: 1, kind: MenuKind::Field, queued_at_open: 0 });
        // A fresh pop-up cannot open over it: the caller yields the field menu first, so the
        // pop-up is never taken from the queue and dropped.
        assert_eq!(
            step(&mut state, &mut seq, PopupFallbackEvent::Open { anchor_key: None, field_path: None, queued_behind: 0 }).into_iter().next(),
            None,
        );
        assert_eq!(state, PopupFallbackState::Open { token: 1, kind: MenuKind::Field, queued_at_open: 0 });
        // It is still one open menu, and resolves exactly once when dismissed.
        assert_eq!(
            step(&mut state, &mut seq, PopupFallbackEvent::Resolve { picked: None, defer: false }).into_iter().collect::<Vec<_>>(),
            vec![PopupFallbackEffect::ResolveField(None)],
        );
        assert_eq!(state, PopupFallbackState::Idle);
    }
}

#[cfg(test)]
#[path = "popup_fallback_tests.rs"]
mod tests;
