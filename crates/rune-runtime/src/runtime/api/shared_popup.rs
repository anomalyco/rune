//! Unified focus, keyboard, text, and IME bridge between a parent window's [`RuntimeCore`] and
//! shared-state popups registered via `App::popup_host`.
//!
//! All state and routing are compiled out on `wasm32`, where native `PopupHost` surfaces are
//! unavailable.

#[cfg(not(target_arch = "wasm32"))] mod requests;
#[cfg(not(target_arch = "wasm32"))] mod scroll;
#[cfg(not(target_arch = "wasm32"))] mod settings;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    pub use super::requests::SharedPopupRequests;
    pub use super::scroll::{MAX_PENDING_SHARED_SCROLLS, UnresolvedScroll, push_bounded_scroll};
    pub use super::settings::SharedPopupSystemSettings;
    use crate::runtime::driver::AppDriver;
    use crate::runtime::input::action::{Action, PasteTarget};
    use crate::runtime::input::focus_machine::FocusRequest;
    use crate::runtime::RuntimeCore;
    use crate::{
        ClipboardContent, Ime, ImePurpose, KeyEvent, KeyModifierState, Modifier, OptionAsAlt,
        PhysicalInput, Tx,
    };

    /// An explicit `Tx::focus*` request that did not match any focusable element in the surface
    /// where it was issued, forwarded to peer surfaces in the same shared-popup focus group.
    #[derive(Clone, Debug, PartialEq, Eq)]
    #[doc(hidden)]
    pub struct UnresolvedFocus {
        pub scope: Option<String>,
        pub key: String,
        pub ring: bool,
        pub ask: crate::el::FocusAsk,
    }

    impl UnresolvedFocus {
        pub(crate) fn into_request(self) -> FocusRequest {
            match self.ask {
                crate::el::FocusAsk::NextIn | crate::el::FocusAsk::PreviousIn => {
                    FocusRequest::StepIn {
                        scope: self.scope.unwrap_or_default(),
                        backward: self.ask == crate::el::FocusAsk::PreviousIn,
                        ring: self.ring,
                    }
                }
                _ => FocusRequest::Focus(self.scope, self.key, self.ring, self.ask),
            }
        }
    }

    /// Snapshot of the focused shared popup's IME state, translated into parent-window points.
    #[derive(Clone, Debug, Default, PartialEq)]
    #[doc(hidden)]
    pub struct SharedPopupIme {
        pub area: Option<[f32; 4]>,
        pub composing: bool,
        pub secure: bool,
        pub purpose: ImePurpose,
        pub option_as_alt: OptionAsAlt,
        pub text: Option<crate::edit::ImeText>,
        pub reset: bool,
    }

    /// A key event received on a grabbing shared popup while logical focus lives in the parent
    /// window, forwarded back to the parent window's [`RuntimeCore`].
    #[derive(Clone, Debug)]
    #[doc(hidden)]
    pub struct ForwardedParentKey {
        pub physical: Option<PhysicalInput>,
        pub logical: Option<KeyEvent>,
        pub logical_modifier: Option<Modifier>,
        pub modifier_state: KeyModifierState,
        pub pressed: bool,
        pub repeat: bool,
    }

    /// Input forwarded from a parent window (holding OS keyboard focus) to its logically focused
    /// shared popup (for example a non-grabbing popup whose text field was clicked).
    #[derive(Clone, Debug)]
    #[doc(hidden)]
    pub enum SharedPopupInput {
        Key {
            ev: KeyEvent,
            repeat: bool,
            ime_commit: bool,
            modifier_state: KeyModifierState,
        },
        KeyUp {
            ev: KeyEvent,
            modifier_state: KeyModifierState,
        },
        Physical {
            event: PhysicalInput,
            key: Option<KeyEvent>,
            base: Option<char>,
            logical_modifier: Option<Modifier>,
            commands: crate::edit::KeyCommands,
            dead_preedit: Option<Box<Ime>>,
            modifier_state: KeyModifierState,
        },
        Ime(Ime),
        FinishIme {
            reset_ime: bool,
        },
        EditCommands(crate::edit::KeyCommands),
        Paste(ClipboardContent),
    }

    /// Parameters for a periodic or post-commit shared-popup synchronization pass.
    #[derive(Clone, Debug, Default)]
    #[doc(hidden)]
    pub struct SharedPopupSyncReq {
        pub parent_commit_gen: u64,
        pub parent_clock: f64,
        pub parent_memory_clipboard: Option<crate::clipboard::MemoryClipboard>,
        pub parent_trackpad_scroll_multiplier: f32,
        pub parent_system_settings: SharedPopupSystemSettings,
        pub parent_open_urls_natively: bool,
        pub parent_claimed_focus: bool,
        pub parent_blurred: bool,
        pub parent_has_focus: bool,
        pub parent_window_focused: bool,
        pub parent_unresolved_focus: Option<UnresolvedFocus>,
        pub parent_unresolved_scrolls: Vec<UnresolvedScroll>,
    }

    /// Operation invoked on an app-owned `PopupHost` through `SharedPopupSync<S>`.
    #[derive(Clone, Debug)]
    #[doc(hidden)]
    pub enum SharedPopupOp {
        Sync(SharedPopupSyncReq),
        ForwardInput(SharedPopupInput),
        BlurAll,
        ParentClosed,
    }

    /// Result of executing a [`SharedPopupOp`].
    #[derive(Clone, Debug, Default)]
    #[doc(hidden)]
    pub struct SharedPopupOutcome {
        /// True when a popup handler mutated `S` or needs the parent window to commit/redraw.
        pub mutated: bool,
        /// For [`SharedPopupOp::ForwardInput`], true when a focused shared popup accepted the event.
        pub handled: bool,
        /// True when a shared popup currently owns the unified logical focus.
        pub popup_focused: bool,
        /// True when a shared popup newly claimed focus or called `Tx::blur` and the parent window
        /// should blur itself.
        pub blur_parent: bool,
        /// True when `parent_unresolved_focus` matched and focused an element in a shared popup.
        pub resolved_parent_focus: bool,
        /// An unresolved `Tx::focus*` issued inside a shared popup that should be tried on the
        /// parent window.
        pub focus_to_parent: Option<UnresolvedFocus>,
        /// Unresolved `Tx::scroll_*` requests issued inside a shared popup that should be tried on
        /// the parent window.
        pub scrolls_to_parent: Vec<UnresolvedScroll>,
        /// Keys received on a grabbing shared popup while the parent window owns logical focus.
        pub keys_to_parent: Vec<ForwardedParentKey>,
        /// Modifier updates received directly on an open shared popup surface (for example while
        /// holding an OS keyboard grab), forwarded so the parent's `App::on_modifiers` stays in sync.
        pub mods_to_parent: Vec<(crate::Mods, KeyModifierState)>,
        /// IME snapshot of the currently focused shared popup, when `popup_focused` is true.
        pub ime: Option<SharedPopupIme>,
    }

    /// Cold per-`RuntimeCore` focus-group coordination state, allocated only for parent windows
    /// with `App::popup_host` and for shared popups' own `RuntimeCore`s.
    #[derive(Debug, Default)]
    #[doc(hidden)]
    pub struct SharedPopupFocus {
        pub popup_focused: bool,
        /// True on a shared popup while a peer surface (another shared popup or the parent window)
        /// owns the group's single logical focus.
        pub peer_focused: bool,
        pub pending_blur: bool,
        pub suppress_unresolved: bool,
        pub suppress_unresolved_scrolls: bool,
        pub last_seen_focus_gen: u64,
        pub unresolved_focus: Option<UnresolvedFocus>,
        pub unresolved_scrolls: Vec<UnresolvedScroll>,
        pub(crate) forward_requests: bool,
        pub(crate) forwarded: Option<Box<SharedPopupRequests>>,
        pub ime: SharedPopupIme,
    }

    impl RuntimeCore {
        /// Enables shared-popup focus tracking on this `RuntimeCore`.
        #[doc(hidden)]
        pub fn enable_shared_popup_focus(&mut self) {
            if self.kbd.shared_popup.is_none() {
                self.kbd.shared_popup = Some(Box::new(SharedPopupFocus {
                    last_seen_focus_gen: self.kbd.focus_gen,
                    ..Default::default()
                }));
            }
        }

        /// Returns `true` when shared-popup focus tracking is attached to this `RuntimeCore`.
        #[inline]
        #[doc(hidden)]
        pub fn has_shared_popup_focus(&self) -> bool { self.kbd.shared_popup.is_some() }

        /// Dismisses any open popups on the attached `PopupHost` when its parent window closes and
        /// clears cached popup focus/IME state (so a `keep_running` window reopens cleanly).
        #[doc(hidden)]
        pub fn close_shared_popups(&mut self, app: &mut dyn AppDriver) {
            if !app.has_shared_popup_sync() { return; }
            let mut tx = self.transaction(app);
            let _ = app.shared_popup_op(SharedPopupOp::ParentClosed, &mut tx);
            if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
                sp.popup_focused = false;
                sp.pending_blur = false;
                sp.unresolved_focus = None;
                sp.unresolved_scrolls.clear();
                sp.ime = SharedPopupIme::default();
            }
        }

        /// Returns `true` when a shared popup owns logical focus and the parent window has not
        /// locally moved focus onto one of its own elements since the last sync.
        #[inline]
        #[doc(hidden)]
        pub fn shared_popup_owns_focus(&self) -> bool {
            let Some(sp) = self.kbd.shared_popup.as_deref() else {
                return false;
            };
            sp.popup_focused
                && !sp.pending_blur
                && !(self.kbd.has_focus() && self.kbd.focus_gen != sp.last_seen_focus_gen)
        }

        /// Returns `true` when this surface has no local focus and a peer surface in the same
        /// shared-popup focus group owns logical focus, so already-open or closing modals do not
        /// treat missing local focus as lost focus.
        #[inline]
        pub(crate) fn shared_focus_held_by_peer(&self) -> bool {
            !self.kbd.has_focus()
                && self
                    .kbd
                    .shared_popup
                    .as_deref()
                    .is_some_and(|sp| sp.peer_focused || sp.popup_focused)
        }

        /// Records whether a peer surface in the shared-popup focus group owns logical focus.
        /// Returns `true` when the flag transitioned from `true` to `false`.
        #[inline]
        #[doc(hidden)]
        pub fn set_shared_focus_held_by_peer(&mut self, held: bool) -> bool {
            let Some(sp) = self.kbd.shared_popup.as_deref_mut() else {
                return false;
            };
            let released = sp.peer_focused && !held;
            sp.peer_focused = held;
            released
        }

        #[inline]
        pub(crate) fn shared_popup_needs_post_frame_sync(&self) -> bool {
            let Some(sp) = self.kbd.shared_popup.as_deref() else {
                return false;
            };
            sp.pending_blur
                || sp.unresolved_focus.is_some()
                || !sp.unresolved_scrolls.is_empty()
                || (self.kbd.has_focus() && self.kbd.focus_gen != sp.last_seen_focus_gen)
        }

        #[inline]
        pub(crate) fn capture_shared_focus_ask(
            &self,
            asked: Option<&(Option<String>, String, bool, crate::el::FocusAsk)>,
        ) -> Option<UnresolvedFocus> {
            self.kbd.shared_popup.as_ref()?;
            let (scope, key, ring, ask) = asked?;
            Some(UnresolvedFocus {
                scope: scope.clone(),
                key: key.clone(),
                ring: *ring,
                ask: *ask,
            })
        }

        #[inline]
        pub(crate) fn finish_shared_focus_ask(
            &mut self,
            asked: Option<UnresolvedFocus>,
            resolved_or_suppressed: bool,
        ) {
            let Some(req) = asked else {
                return;
            };
            let Some(sp) = self.kbd.shared_popup.as_deref_mut() else {
                return;
            };
            let suppressed = std::mem::take(&mut sp.suppress_unresolved);
            if resolved_or_suppressed || suppressed {
                sp.unresolved_focus = None;
            } else {
                sp.unresolved_focus = Some(req);
            }
        }

        #[inline]
        pub(crate) fn finish_shared_focus_step(
            &mut self,
            scope: &str,
            backward: bool,
            ring: bool,
            resolved: bool,
        ) {
            let Some(sp) = self.kbd.shared_popup.as_deref_mut() else {
                return;
            };
            let suppressed = std::mem::take(&mut sp.suppress_unresolved);
            if resolved || suppressed || scope.is_empty() {
                sp.unresolved_focus = None;
            } else {
                sp.unresolved_focus = Some(UnresolvedFocus {
                    scope: Some(scope.to_owned()),
                    key: String::new(),
                    ring,
                    ask: if backward {
                        crate::el::FocusAsk::PreviousIn
                    } else {
                        crate::el::FocusAsk::NextIn
                    },
                });
            }
        }

        #[inline]
        pub(crate) fn note_shared_focus_blur(&mut self) {
            let Some(sp) = self.kbd.shared_popup.as_deref_mut() else {
                return;
            };
            sp.pending_blur = true;
            sp.unresolved_focus = None;
            sp.suppress_unresolved = false;
        }

        #[inline]
        pub(crate) fn clear_shared_focus_blur(&mut self) {
            if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
                sp.pending_blur = false;
            }
        }

        /// Takes any explicit `Tx::blur` latched since the last shared-popup focus observation.
        #[doc(hidden)]
        pub fn take_shared_focus_blur(&mut self) -> bool {
            self.kbd
                .shared_popup
                .as_deref_mut()
                .is_some_and(|sp| std::mem::take(&mut sp.pending_blur))
        }

        /// Takes any unresolved `Tx::focus*` recorded during the last focus sync.
        #[doc(hidden)]
        pub fn take_unresolved_shared_focus(&mut self) -> Option<UnresolvedFocus> {
            self.kbd.shared_popup.as_deref_mut()?.unresolved_focus.take()
        }

        /// Returns `true` if `req` matches a currently shown, focusable element (or, for
        /// `Tx::focus_next_in` / `Tx::focus_previous_in`, a live scope with a reachable Tab stop)
        /// in this tree.
        #[doc(hidden)]
        pub fn can_resolve_shared_focus(&self, req: &UnresolvedFocus) -> bool {
            if matches!(req.ask, crate::el::FocusAsk::NextIn | crate::el::FocusAsk::PreviousIn) {
                let Some(scope) = req.scope.as_deref() else {
                    return false;
                };
                return self.can_resolve_focus_step(scope, req.ring);
            }
            let geom = self.tree.geom(&self.commit.layout);
            let mut suppressed = false;
            self.resolve_asked_focus(
                geom,
                (req.scope.clone(), req.key.clone(), req.ring, req.ask),
                &mut suppressed,
            )
            .is_some()
        }

        /// Queues a forwarded focus request on this `RuntimeCore` without bouncing it back to peer
        /// surfaces if it fails to resolve.
        #[doc(hidden)]
        pub fn queue_shared_focus_request(&mut self, req: UnresolvedFocus) {
            if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
                sp.pending_blur = false;
                sp.suppress_unresolved = true;
                sp.unresolved_focus = None;
            }
            self.kbd.focus_request = Some(req.into_request());
            self.commit.dirty = true;
        }

        /// Queues a forwarded logical key event preserving `repeat` and `ime_commit`.
        #[doc(hidden)]
        pub fn queue_shared_key(&mut self, ev: KeyEvent, repeat: bool, ime_commit: bool) {
            if ime_commit {
                self.frame.queue.push(Action::Key {
                    ev,
                    repeat,
                    stage: false,
                    ime_commit: true,
                });
            } else if repeat {
                self.repeat_key(ev);
            } else {
                self.key(ev);
            }
        }

        /// Queues `FinishIme { reset_ime: false }` on a shared popup's `RuntimeCore`.
        #[doc(hidden)]
        pub fn queue_shared_finish_ime(&mut self, reset_ime: bool) {
            if reset_ime {
                self.finish_composition();
            } else {
                self.frame.queue.push(Action::FinishIme { reset_ime: false });
            }
        }

        #[inline]
        pub(crate) fn shared_popup_ime_area(&self) -> Option<Option<[f32; 4]>> {
            self.shared_popup_owns_focus().then(|| {
                let sp = self.kbd.shared_popup.as_deref()?;
                (!sp.ime.secure).then_some(sp.ime.area).flatten()
            })
        }

        #[inline]
        pub(crate) fn shared_popup_ime_composing(&self) -> bool {
            self.shared_popup_owns_focus()
                && self.kbd.shared_popup.as_deref().is_some_and(|sp| sp.ime.composing)
        }

        #[inline]
        pub(crate) fn shared_popup_ime_secure(&self) -> bool {
            self.shared_popup_owns_focus()
                && self.kbd.shared_popup.as_deref().is_some_and(|sp| sp.ime.secure)
        }

        #[inline]
        pub(crate) fn shared_popup_ime_purpose(&self) -> Option<ImePurpose> {
            if !self.shared_popup_owns_focus() {
                return None;
            }
            let sp = self.kbd.shared_popup.as_deref()?;
            Some(if sp.ime.secure { ImePurpose::Normal } else { sp.ime.purpose })
        }

        #[inline]
        pub(crate) fn shared_popup_ime_option_as_alt(&self) -> Option<OptionAsAlt> {
            if !self.shared_popup_owns_focus() {
                return None;
            }
            let sp = self.kbd.shared_popup.as_deref()?;
            Some(if sp.ime.secure { OptionAsAlt::None } else { sp.ime.option_as_alt })
        }

        #[inline]
        pub(crate) fn shared_popup_ime_text(&self) -> Option<Option<crate::edit::ImeText>> {
            if !self.shared_popup_owns_focus() {
                return None;
            }
            let sp = self.kbd.shared_popup.as_deref()?;
            Some(if sp.ime.secure { None } else { sp.ime.text.clone() })
        }

        /// Runs one synchronization pass with the attached shared-state `PopupHost`.
        pub(crate) fn run_shared_popup_sync(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
            if !app.has_shared_popup_sync() {
                return false;
            }
            self.enable_shared_popup_focus();
            let parent_has_focus = self.kbd.has_focus();
            let (
                parent_claimed_focus,
                parent_blurred,
                parent_unresolved_focus,
                parent_unresolved_scrolls,
            ) = {
                let focus_gen = self.kbd.focus_gen;
                let sp = self.kbd.shared_popup.get_or_insert_with(Default::default);
                let claimed = parent_has_focus && focus_gen != sp.last_seen_focus_gen;
                sp.last_seen_focus_gen = focus_gen;
                let blurred = std::mem::take(&mut sp.pending_blur);
                (
                    claimed,
                    blurred,
                    sp.unresolved_focus.take(),
                    std::mem::take(&mut sp.unresolved_scrolls),
                )
            };
            let req = SharedPopupSyncReq {
                parent_commit_gen: self.commit.commit_gen(),
                parent_clock: self.clock,
                parent_memory_clipboard: self.memory_clipboard().cloned(),
                parent_trackpad_scroll_multiplier: self.trackpad_scroll_multiplier(),
                parent_system_settings: SharedPopupSystemSettings::capture(self),
                parent_open_urls_natively: self.host.open_urls_natively,
                parent_claimed_focus,
                parent_blurred,
                parent_has_focus,
                parent_window_focused: self.host.window_focused != Some(false),
                parent_unresolved_focus,
                parent_unresolved_scrolls,
            };
            let outcome = app.shared_popup_op(SharedPopupOp::Sync(req), tx);
            self.apply_shared_popup_outcome(app, outcome, tx)
        }

        fn apply_shared_popup_outcome(
            &mut self,
            app: &mut dyn AppDriver,
            outcome: SharedPopupOutcome,
            tx: &mut Tx,
        ) -> bool {
            let mut changed = outcome.mutated;
            if outcome.resolved_parent_focus {
                self.kbd.focus_owed = None;
            }
            let mut popup_focused = outcome.popup_focused;
            let mut blur_parent = outcome.blur_parent;
            let mut ime = outcome.ime;

            if let Some(req) = outcome.focus_to_parent {
                if self.can_resolve_shared_focus(&req) {
                    self.queue_shared_focus_request(req);
                    popup_focused = false;
                    blur_parent = false;
                    ime = None;
                    let blur_out = app.shared_popup_op(SharedPopupOp::BlurAll, tx);
                    if blur_out.popup_focused {
                        popup_focused = true;
                        blur_parent = blur_out.blur_parent;
                        ime = blur_out.ime;
                        self.kbd.focus_request = None;
                    }
                    changed = true;
                } else if outcome.mutated {
                    // The popup handler mutated `S`, so the target element may appear on the
                    // parent's upcoming commit. Queue without bouncing back if it stays absent.
                    self.queue_shared_focus_request(req);
                    changed = true;
                }
            }

            if !outcome.scrolls_to_parent.is_empty() {
                let accepted: Vec<UnresolvedScroll> = outcome
                    .scrolls_to_parent
                    .into_iter()
                    .filter(|r| outcome.mutated || self.can_resolve_shared_scroll(r))
                    .collect();
                if !accepted.is_empty() {
                    self.push_shared_scroll_requests_into(tx, accepted);
                    changed = true;
                }
            }

            if blur_parent && self.kbd.has_focus() {
                changed |= self.set_focus(app, None, false);
            }

            let mut popup_released = false;
            if let Some(sp) = self.kbd.shared_popup.as_deref_mut() {
                let prev_focused = sp.popup_focused;
                sp.popup_focused = popup_focused;
                sp.last_seen_focus_gen = self.kbd.focus_gen;
                if popup_focused {
                    let mut next_ime = ime.unwrap_or_default();
                    if std::mem::take(&mut next_ime.reset) {
                        self.edit.ime_reset = true;
                    }
                    sp.ime = next_ime;
                } else {
                    if prev_focused && sp.ime.composing {
                        self.edit.ime_reset = true;
                    }
                    popup_released = prev_focused;
                    sp.ime = SharedPopupIme::default();
                }
            }
            if popup_released && self.kbd.modal_scope.is_some() && !self.kbd.has_focus() {
                self.commit.dirty = true;
                changed = true;
            }

            if !outcome.mods_to_parent.is_empty() {
                for (mods, modifier_state) in outcome.mods_to_parent {
                    self.set_key_modifier_state(modifier_state);
                    self.observe_mods(&PhysicalInput::Modifiers(mods));
                    let (mut live, mut local, mut retained) = (None, None, None);
                    changed |= self.dispatch_mods(app, tx, &mut live, &mut local, &mut retained);
                }
            }

            if !outcome.keys_to_parent.is_empty() {
                for key in outcome.keys_to_parent {
                    self.set_key_modifier_state(key.modifier_state);
                    if let Some(phys) = key.physical {
                        let _ = self.physical_then_with_modifier(
                            app,
                            phys,
                            key.logical,
                            None,
                            None,
                            key.logical_modifier,
                        );
                    } else if let Some(ev) = key.logical {
                        match (key.pressed, key.repeat) {
                            (true, true) => self.repeat_key(ev),
                            (true, false) => self.key(ev),
                            (false, _) => {
                                let _ = self.key_up(app, ev);
                            }
                        }
                    }
                }
                changed = true;
            }

            changed
        }

        /// Attempts to forward a keyboard, text, IME, or paste [`Action`] to the currently focused
        /// shared popup. Returns `Ok(ran)` when forwarded, or `Err(action)` to run normally on the
        /// parent window.
        #[cold]
        #[inline(never)]
        pub(crate) fn try_forward_action_to_shared_popup(
            &mut self,
            app: &mut dyn AppDriver,
            action: Action,
            one: &mut Tx,
        ) -> Result<bool, Action> {
            let modifier_state = self.kbd.key_modifier_state;
            let (input, is_physical, is_key_press) = match &action {
                Action::Key { ev, repeat, stage: false, ime_commit } => (
                    SharedPopupInput::Key {
                        ev: ev.clone(),
                        repeat: *repeat,
                        ime_commit: *ime_commit,
                        modifier_state,
                    },
                    false,
                    true,
                ),
                Action::KeyUp(ev) => (
                    SharedPopupInput::KeyUp {
                        ev: ev.clone(),
                        modifier_state,
                    },
                    false,
                    false,
                ),
                Action::Physical(event, fallback, logical_modifier)
                    if !matches!(event, PhysicalInput::FocusLost) =>
                {
                    let (key, base, commands, dead_preedit) = match fallback {
                        Some(fb) => (
                            fb.key.clone(),
                            fb.base,
                            fb.commands.clone(),
                            fb.dead_preedit.clone(),
                        ),
                        None => (None, None, Default::default(), None),
                    };
                    let is_press = matches!(event, PhysicalInput::Key { pressed: true, .. });
                    (
                        SharedPopupInput::Physical {
                            event: event.clone(),
                            key,
                            base,
                            logical_modifier: *logical_modifier,
                            commands,
                            dead_preedit,
                            modifier_state,
                        },
                        true,
                        is_press,
                    )
                }
                Action::Ime(ev) => (SharedPopupInput::Ime(ev.clone()), false, false),
                Action::FinishIme { reset_ime } => {
                    (SharedPopupInput::FinishIme { reset_ime: *reset_ime }, false, false)
                }
                Action::EditCommands(cmds) => {
                    (SharedPopupInput::EditCommands(cmds.clone()), false, true)
                }
                Action::Paste(content, PasteTarget::Any) => {
                    (SharedPopupInput::Paste(content.clone()), false, false)
                }
                _ => return Err(action),
            };

            let outcome = app.shared_popup_op(SharedPopupOp::ForwardInput(input), one);
            let handled = outcome.handled;
            let mut changed = self.apply_shared_popup_outcome(app, outcome, one);
            if !handled {
                return Err(action);
            }
            if is_key_press {
                self.kbd.note_key_consumed(true);
            }
            if is_physical {
                let mut live = changed.then_some(false);
                let mut local = changed.then_some(false);
                let mut retained = changed.then_some(false);
                if self.dispatch_mods(app, one, &mut live, &mut local, &mut retained) {
                    changed = true;
                    one.live_only = live == Some(true);
                    one.local_only = !one.live_only && local == Some(true);
                    if !one.live_only && retained == Some(true) {
                        one.cold_mut().retained_only = true;
                    }
                }
                self.kbd.tick_pending_disarms();
            }
            Ok(changed)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use imp::*;

#[cfg(target_arch = "wasm32")]
impl crate::runtime::RuntimeCore {
    #[inline(always)]
    pub(crate) fn capture_shared_focus_ask(
        &self,
        _asked: Option<&(Option<String>, String, bool, crate::el::FocusAsk)>,
    ) -> Option<()> {
        None
    }
    #[inline(always)]
    pub(crate) fn note_shared_focus_blur(&mut self) {}
    #[inline(always)]
    pub(crate) fn clear_shared_focus_blur(&mut self) {}
    #[inline(always)]
    pub(crate) fn finish_shared_focus_ask(&mut self, _asked: Option<()>, _resolved: bool) {}
    #[inline(always)]
    pub(crate) fn finish_shared_focus_step(
        &mut self,
        _scope: &str,
        _backward: bool,
        _ring: bool,
        _resolved: bool,
    ) {}
    #[inline(always)]
    pub(crate) fn capture_unresolved_shared_scrolls(
        &mut self,
        _app: &mut dyn crate::runtime::driver::AppDriver,
        _tx: &mut crate::Tx,
        _snaps: bool,
    ) {}
    #[inline(always)]
    #[doc(hidden)]
    pub fn has_shared_popup_focus(&self) -> bool { false }
    #[inline(always)]
    #[doc(hidden)]
    pub fn close_shared_popups(&mut self, _app: &mut dyn crate::runtime::driver::AppDriver) {}
    #[inline(always)]
    #[doc(hidden)]
    pub fn shared_popup_owns_focus(&self) -> bool { false }
    #[inline(always)]
    pub(crate) fn shared_focus_held_by_peer(&self) -> bool { false }
    #[inline(always)]
    pub(crate) fn shared_popup_ime_area(&self) -> Option<Option<[f32; 4]>> { None }
    #[inline(always)]
    pub(crate) fn shared_popup_ime_composing(&self) -> bool { false }
    #[inline(always)]
    pub(crate) fn shared_popup_ime_secure(&self) -> bool { false }
    #[inline(always)]
    pub(crate) fn shared_popup_ime_purpose(&self) -> Option<crate::ImePurpose> { None }
    #[inline(always)]
    pub(crate) fn shared_popup_ime_option_as_alt(&self) -> Option<crate::OptionAsAlt> { None }
    #[inline(always)]
    pub(crate) fn shared_popup_ime_text(&self) -> Option<Option<crate::edit::ImeText>> { None }
}
