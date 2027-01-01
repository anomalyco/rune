use super::*;
use crate::runtime::motion::live_check::fold_retained;
use crate::{PhysicalInput, PhysicalKeyCode};

pub(crate) fn is_modifier_key(code: PhysicalKeyCode) -> bool {
    matches!(
        code,
        PhysicalKeyCode::ShiftLeft
            | PhysicalKeyCode::ShiftRight
            | PhysicalKeyCode::ControlLeft
            | PhysicalKeyCode::ControlRight
            | PhysicalKeyCode::AltLeft
            | PhysicalKeyCode::AltRight
            | PhysicalKeyCode::SuperLeft
            | PhysicalKeyCode::SuperRight
            | PhysicalKeyCode::Hyper
            | PhysicalKeyCode::CapsLock
            | PhysicalKeyCode::Fn
    )
}

/// Gives a key press the host queued without `text` its logical `Key::Text` (a script's or a
/// headless host's key), leaving `consumed_mods` as the host set it.
#[doc(hidden)] pub fn pair_text(event: &mut PhysicalInput, key: Option<&KeyEvent>) {
    if let PhysicalInput::Key { pressed: true, text: text @ None, .. } = event
        && let Some(KeyEvent { key: crate::Key::Text(paired), .. }) = key
    {
        *text = Some(paired.clone());
    }
}

#[doc(hidden)] pub struct Fallback {
    #[doc(hidden)] pub key: Option<KeyEvent>,
    #[doc(hidden)] pub base: Option<char>,
    #[doc(hidden)] pub unhandled: Option<Unhandled>,
    pub(crate) commands: crate::edit::KeyCommands,
    pub(crate) dead_preedit: Option<Box<crate::Ime>>,
}

impl Fallback {
    #[inline]
    #[doc(hidden)] pub fn key(&self) -> Option<&KeyEvent> {
        self.key.as_ref()
    }

    #[inline]
    #[doc(hidden)] pub fn has_commands(&self) -> bool {
        !self.commands.is_empty()
    }
}

/// What a window does with a logical key no handler took: close or minimize as its title-bar
/// button would, or run a menu item. A standard ⌘W or ⌘M item, Windows' Alt+F4 close chord, or an
/// app's item marked `MenuItem::keys_first`, asks for it, so an app's own binding wins. On
/// Windows and Linux, Alt+Space opens the window menu.
#[derive(Clone)]
#[doc(hidden)] pub enum Unhandled { Close, Minimize, Menu(std::sync::Arc<dyn Fn() + Send + Sync>), WindowMenu }

impl Unhandled {
    /// The public category reported through [`Tx::key_fallback`].
    #[doc(hidden)] pub fn kind(&self) -> crate::KeyFallback {
        match self {
            Self::Close => crate::KeyFallback::Close,
            Self::Minimize => crate::KeyFallback::Minimize,
            Self::Menu(_) => crate::KeyFallback::Menu,
            Self::WindowMenu => crate::KeyFallback::WindowMenu,
        }
    }

    /// Whether this fallback action fires when no handler consumes a key press with `repeat`.
    /// A held key repeats a menu item, as AppKit's own equivalents do, but window actions
    /// (`Close`, `Minimize`, `WindowMenu`) act only on the initial press.
    #[doc(hidden)] pub fn fires_on(&self, repeat: bool) -> bool {
        !repeat || matches!(self, Self::Menu(_))
    }
}

impl std::fmt::Debug for Unhandled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::Close => "Close", Self::Minimize => "Minimize", Self::Menu(_) => "Menu", Self::WindowMenu => "WindowMenu" })
    }
}

#[doc(hidden)] pub struct HeldActivation {
    #[doc(hidden)] pub physical: Option<PhysicalKeyCode>,
    #[doc(hidden)] pub key: Option<crate::Key>,
    #[doc(hidden)] pub focus: Option<Box<str>>,
}

/// Whether an activation key (Enter, Escape, Space) is held down: its physical code (native and
/// physical input) or logical key (`Runtime::key`), and the focus its first press landed on.
#[derive(Default)]
#[doc(hidden)] pub enum Activation {
    #[default]
    Up,
    Held(Box<HeldActivation>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Activation>() == 8);

impl focus_machine::KeyboardState {
    /// Remember an activation key's first press and the focus it landed on; true drops a
    /// repeat of that same key once focus has moved. Any other first press replaces it.
    #[doc(hidden)] pub fn held_gate(&mut self, physical: Option<PhysicalKeyCode>, key: Option<&crate::Key>, repeat: bool) -> bool {
        use crate::{Key, PhysicalKeyCode as Code};
        if !repeat {
            // The OS keeps repeating a held key through modifier presses.
            if physical.is_some_and(|c| matches!(c, Code::ShiftLeft | Code::ShiftRight | Code::ControlLeft
                | Code::ControlRight | Code::AltLeft | Code::AltRight | Code::SuperLeft | Code::SuperRight
                | Code::CapsLock | Code::Fn)) || key.is_some_and(|k| matches!(k, Key::Modifier { .. })) { return false; }
            let activation = physical.is_some_and(|c| matches!(c, Code::Enter | Code::NumpadEnter | Code::Escape | Code::Space))
                || key.is_some_and(|k| matches!(k, Key::Enter | Key::Escape) || matches!(k, Key::Text(t) if t == " "));
            self.held = if activation {
                Activation::Held(Box::new(HeldActivation {
                    physical,
                    key: key.cloned(),
                    focus: self.focus.owned().map(String::into_boxed_str),
                }))
            } else {
                Activation::Up
            };
            return false;
        }
        let Activation::Held(held) = &self.held else { return false };
        let same = match physical { Some(code) => held.physical == Some(code), None => held.key.as_ref() == key };
        same && held.focus.as_deref() != self.focus.path()
    }

    #[inline]
    #[doc(hidden)] pub fn clear_held(&mut self) {
        self.held = Activation::Up;
    }

    #[inline]
    #[doc(hidden)] pub fn release_held(&mut self, key: PhysicalKeyCode) {
        if matches!(&self.held, Activation::Held(held) if held.physical == Some(key)) {
            self.held = Activation::Up;
        }
    }
}

impl RuntimeCore {
    /// Queue physical input without a logical fallback (also useful for headless drivers).
    /// A modifier key still gets its `Key::Modifier` when modifier keys are on.
    #[doc(hidden)] pub fn physical_input(&mut self, event: PhysicalInput) {
        self.observe_mods(&event);
        if self.cancel_drag_key(&event) { self.kbd.note_key_consumed(true); return; }
        if matches!(event, PhysicalInput::Key { pressed: true, .. }) && self.pointer.autoscroll_key() { self.kbd.note_key_consumed(true); return; }
        if matches!(event, PhysicalInput::Key { key, pressed: true, .. } if !is_modifier_key(key)) {
            self.pointer.hover_hold.hover_focus.note_key();
        }
        self.frame.queue.push(Action::Physical(event, None, None));
        if self.has_active_pointer_or_touch_contact()
            && let Some(q) = self.frame.queue.last_queued_mut()
        {
            q.space_suppressed = true;
        }
    }

    #[inline]
    fn snapshot_queued_modifiers(&mut self) {
        if !self.frame.queue.is_empty() {
            self.frame.queue.snapshot_modifiers(self.kbd.held_mods, self.kbd.key_modifier_state);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_key_modifier_state(&mut self, state: crate::KeyModifierState) {
        if self.kbd.key_modifier_state != state {
            self.snapshot_queued_modifiers();
            self.kbd.key_modifier_state = state;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn key_modifier_state(&self) -> crate::KeyModifierState {
        self.kbd.key_modifier_state
    }

    #[inline]
    #[doc(hidden)] pub fn held_mods(&self) -> crate::Mods {
        self.kbd.held_mods
    }

    fn cancel_drag_key(&mut self, event: &PhysicalInput) -> bool {
        matches!(event, PhysicalInput::Key { key: PhysicalKeyCode::Escape, pressed: true, .. })
            && (self.escape_drag() || self.release_pointer_lock())
    }
    /// Shift held now decides whether the next press extends a text selection, ahead of the
    /// queue the press itself skips. A key press hides a tooltip. Earlier queued actions keep
    /// their arrival-time `(held_mods, key_modifier_state)` snapshot before live state mutates.
    pub(crate) fn observe_mods(&mut self, event: &PhysicalInput) {
        match event {
            PhysicalInput::Modifiers(m) => {
                self.edit.set_shift(m.shift);
                if self.kbd.held_mods != *m {
                    self.snapshot_queued_modifiers();
                    self.kbd.held_mods = *m;
                }
            }
            PhysicalInput::FocusLost => {
                self.edit.set_shift(false);
                let next_mods = crate::Mods::default();
                let next_state = self.kbd.key_modifier_state
                    .with_alt_graph(false)
                    .with_hyper(false)
                    .with_xkb_meta(false);
                if self.kbd.held_mods != next_mods || self.kbd.key_modifier_state != next_state {
                    self.snapshot_queued_modifiers();
                    self.kbd.held_mods = next_mods;
                    self.kbd.key_modifier_state = next_state;
                }
                self.dismiss_help();
            }
            PhysicalInput::Key { pressed: true, mods, .. } => {
                if self.kbd.held_mods != *mods {
                    self.snapshot_queued_modifiers();
                    self.kbd.held_mods = *mods;
                }
                self.dismiss_help();
            }
            PhysicalInput::Key { mods, .. } => {
                if self.kbd.held_mods != *mods {
                    self.snapshot_queued_modifiers();
                    self.kbd.held_mods = *mods;
                }
            }
        }
    }
    /// Queue a key press with its physical code and logical key, as a native host sends them
    /// (a script's `{"type": "key", "code": …}`), and its `Tx::key_base`.
    #[doc(hidden)] pub fn physical_key_input(&mut self, app: &mut dyn AppDriver, event: PhysicalInput, key: KeyEvent, base: Option<char>) {
        self.observe_mods(&event);
        self.physical_then(app, event, Some(key), base, None);
    }
    /// `physical_key_input` with a pending platform fallback action (`Tx::key_fallback`).
    #[doc(hidden)] pub fn physical_key_input_with_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        event: PhysicalInput,
        key: KeyEvent,
        base: Option<char>,
        fallback: crate::KeyFallback,
    ) {
        self.observe_mods(&event);
        let unhandled = match fallback {
            crate::KeyFallback::Close => Unhandled::Close,
            crate::KeyFallback::Minimize => Unhandled::Minimize,
            crate::KeyFallback::Menu => Unhandled::Menu(std::sync::Arc::new(|| {})),
            crate::KeyFallback::WindowMenu => Unhandled::WindowMenu,
            _ => Unhandled::Close,
        };
        self.physical_then(app, event, Some(key), base, Some(unhandled));
    }
    /// Queue a physical keyboard event with an optional logical [`KeyEvent`], unmodified layout
    /// character (`Tx::key_base`), and layout-level logical modifier override (such as
    /// [`Modifier::AltGraph`](crate::Modifier::AltGraph) when physical `AltRight` is mapped to
    /// `ISO_Level3_Shift`). Returns whether the host needs to request a frame for this event.
    #[doc(hidden)] pub fn physical_key_input_with_modifier(
        &mut self,
        app: &mut dyn AppDriver,
        event: PhysicalInput,
        key: Option<KeyEvent>,
        base: Option<char>,
        logical_modifier: Option<crate::Modifier>,
    ) -> bool {
        self.observe_mods(&event);
        self.physical_then_with_modifier(app, event, key, base, None, logical_modifier)
    }
    /// Return whether the native host needs to request a frame for this event.
    #[cfg_attr(any(target_os = "windows", target_os = "ios", target_os = "android", target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn physical_with_fallback(&mut self, app: &mut dyn AppDriver, event: PhysicalInput, key: Option<KeyEvent>) -> bool {
        self.physical_then(app, event, key, None, None)
    }
    /// `physical_with_fallback`, with the key's unmodified character (`Tx::key_base`), and
    /// `unhandled` happens when no handler takes the logical key.
    #[doc(hidden)] pub fn physical_then(&mut self, app: &mut dyn AppDriver, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>, unhandled: Option<Unhandled>) -> bool {
        self.physical_then_with_modifier(app, event, key, base, unhandled, None)
    }
    /// `physical_then`, carrying a layout-level logical modifier override (such as
    /// [`Modifier::AltGraph`](crate::Modifier::AltGraph) when physical `AltRight` is mapped to
    /// `ISO_Level3_Shift`).
    #[doc(hidden)] pub fn physical_then_with_modifier(&mut self, app: &mut dyn AppDriver, event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>, unhandled: Option<Unhandled>, logical_modifier: Option<crate::Modifier>) -> bool {
        self.physical_then_with_commands(app, event, key, base, unhandled, logical_modifier, crate::edit::KeyCommands::default())
    }
    /// [`Self::physical_then_with_modifier`], also carrying platform text-editing selector
    /// commands (macOS AppKit `doCommandBySelector:`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn physical_then_with_commands(&mut self, app: &mut dyn AppDriver, mut event: PhysicalInput, key: Option<KeyEvent>, base: Option<char>, unhandled: Option<Unhandled>, logical_modifier: Option<crate::Modifier>, commands: crate::edit::KeyCommands) -> bool {
        pair_text(&mut event, key.as_ref());
        if self.cancel_drag_key(&event) { self.kbd.note_key_consumed(true); return true; }
        // A key ends a middle-click autoscroll, and does nothing else.
        if matches!(event, PhysicalInput::Key { pressed: true, .. }) && self.pointer.autoscroll_key() { self.kbd.note_key_consumed(true); return true; }
        if key.is_none() && commands.is_empty() && matches!(event, PhysicalInput::Modifiers(_) | PhysicalInput::Key { pressed: false, .. }) {
            return self.physical_observation_with_modifier(app, event, logical_modifier);
        }
        self.observe_mods(&event);
        if logical_modifier.is_none()
            && matches!(event, PhysicalInput::Key { key: code, pressed: true, .. } if !is_modifier_key(code))
            && !key.as_ref().is_some_and(|k| matches!(k.key, crate::Key::Modifier { .. }))
        {
            self.pointer.hover_hold.hover_focus.note_key();
        }
        let fallback = (key.is_some() || !commands.is_empty()).then(|| Fallback { key, base, unhandled, commands, dead_preedit: None });
        self.frame.queue.push(Action::Physical(event, fallback, logical_modifier));
        if self.has_active_pointer_or_touch_contact()
            && let Some(q) = self.frame.queue.last_queued_mut()
        {
            q.space_suppressed = true;
        }
        true
    }
    /// Queues a dead-key press paired with the IME preedit it starts (see [`Runtime::dead_key`]).
    #[doc(hidden)] pub fn dead_key(
        &mut self,
        key: KeyEvent,
        physical: Option<PhysicalKeyCode>,
        base: Option<char>,
        preedit: crate::Ime,
    ) {
        let Some(code) = physical else {
            self.ime(preedit);
            return;
        };
        let event = PhysicalInput::Key {
            key: code,
            mods: key.mods,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        };
        if self.cancel_drag_key(&event) || self.pointer.autoscroll_key() {
            self.edit.ime_reset = true;
            self.kbd.note_key_consumed(true);
            return;
        }
        self.observe_mods(&event);
        let fallback = Some(Fallback {
            key: Some(key),
            base,
            unhandled: None,
            commands: crate::edit::KeyCommands::default(),
            dead_preedit: Some(Box::new(preedit)),
        });
        self.frame.queue.push(Action::Physical(event, fallback, None));
    }
    /// Modifier/release events have no logical action. When input is already queued,
    /// its requested frame will process this observation in order after clicks/keys.
    /// At rest, only a consuming handler invalidates the view and requests a frame.
    #[doc(hidden)] pub fn physical_observation(&mut self, app: &mut dyn AppDriver, event: PhysicalInput) -> bool {
        self.physical_observation_with_modifier(app, event, None)
    }
    fn physical_observation_with_modifier(&mut self, app: &mut dyn AppDriver, event: PhysicalInput, logical_modifier: Option<crate::Modifier>) -> bool {
        let busy = !self.frame.queue.is_empty();
        self.observe_mods(&event);
        // The release of a modifier key the app hears needs a frame, in order like a press.
        // So does one while state changed since the last frame (a covered window keeps it
        // changed until it uncovers): the focused handler is the new view's.
        // While a shared popup owns logical focus, queue non-FocusLost observations so the
        // drain forwards them to the popup in order before running `App::on_modifiers`.
        if self.kbd.modifier_pending(&event, logical_modifier)
            || busy
            || self.commit.dirty
            || self.commit.retained.has_pending_live()
            || (self.shared_popup_owns_focus() && !matches!(event, PhysicalInput::FocusLost))
        {
            self.frame.queue.push(Action::Physical(event, None, logical_modifier));
            return !busy;
        }
        let mut tx = Tx::default();
        let consumed = if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.dispatch_physical(app, event, None, logical_modifier, &mut tx)
            })) {
                Ok(consumed) => consumed,
                Err(payload) => {
                    drop(tx);
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    return true;
                }
            }
        } else {
            self.dispatch_physical(app, event, None, logical_modifier, &mut tx)
        };
        let live_only = std::mem::take(&mut tx.live_only);
        let local_only = std::mem::take(&mut tx.local_only);
        let retained_only = !live_only
            && tx.take_cold(|cold| &mut cold.retained_only)
            && tx.cold().is_some_and(|c| {
                !c.retained_invalidations.is_empty()
                    && c.retained_invalidations.iter().all(|t| self.commit.retained.owns_token(t))
            });
        if consumed && live_only {
            tx.strip_live_only_motion();
        }
        self.latch_requests(app, &mut tx);
        merge(&mut self.frame.pending, tx);
        if consumed && live_only {
            self.frame.live_only_skips += 1;
            if self.frame.has_live_subscriptions() { self.frame.live.set(); }
        } else if consumed {
            if !retained_only {
                self.commit.dirty = true;
                self.commit.note_state_mutated();
            } else {
                self.commit.note_retained_state_mutated();
            }
            if !local_only {
                app.notify_state_changed();
            }
        }
        consumed
    }
    #[doc(hidden)] pub fn dispatch_physical(&mut self, app: &mut dyn AppDriver, event: PhysicalInput, fallback: Option<Fallback>, logical_modifier: Option<crate::Modifier>, tx: &mut Tx) -> bool {
        tx.by_keys = true;
        if fallback.as_ref().is_some_and(|f| f.dead_preedit.is_some()) && self.composing(app) {
            let mut one = self.transaction(app);
            let ran = fallback
                .and_then(|f| f.dead_preedit)
                .is_some_and(|preedit| self.run_ime(app, *preedit, &mut one));
            if ran && one.live_only { one.strip_live_only_motion(); }
            let live_only = one.live_only;
            let local_only = one.local_only;
            merge(tx, one);
            tx.live_only = ran && live_only;
            tx.local_only = ran && !tx.live_only && local_only;
            return ran;
        }
        use crate::PhysicalKeyCode as Code;
        let is_mod = |c: Code| logical_modifier.is_some() || is_modifier_key(c);
        match event {
            PhysicalInput::Key { key, pressed: true, repeat, .. } => {
                let logical_key = fallback.as_ref().and_then(|f| f.key.as_ref()).map(|k| &k.key);
                if self.kbd.held_gate(Some(key), logical_key, repeat) {
                    if fallback.as_ref().is_some_and(|f| f.dead_preedit.is_some()) {
                        self.edit.ime_reset = true;
                    }
                    self.kbd.note_key_consumed(false);
                    self.kbd.modifier_keys.tick_pending_seeds();
                    return false;
                }
                if !is_mod(key) { self.note_key_down(app, Some(key), logical_key, repeat); }
            }
            PhysicalInput::Key { key, pressed: false, .. } => {
                self.kbd.release_held(key);
                if fallback.as_ref().and_then(|f| f.key.as_ref()).is_none() && !is_mod(key) {
                    let composing = self.composing(app);
                    self.kbd.release_unrouted_key(composing, Some(key), None);
                }
            }
            PhysicalInput::FocusLost => {
                self.kbd.key_modifier_state = self.kbd.key_modifier_state.with_alt_graph(false).with_hyper(false).with_xkb_meta(false);
                self.kbd.key_releases_lost();
                if self.kbd.keys_lost { self.kbd.focus_lost_sent = true; }
            }
            PhysicalInput::Modifiers(_) => {}
        }
        let repeat = matches!(event, PhysicalInput::Key { repeat: true, .. });
        let code = match event { PhysicalInput::Key { key, .. } => Some(key), _ => None };
        let pending_fallback = match (&event, &fallback) {
            (PhysicalInput::Key { pressed: true, repeat, .. }, Some(Fallback { unhandled: Some(u), .. }))
                if u.fires_on(*repeat) => Some(u.kind()),
            _ => None,
        };
        // Live-only when every handler that took the event said so (`Tx::live_only`);
        // local-only when every handler that took the event stayed local (`Tx::local_only` / `live_only`);
        // retained-only when every handler that took the event asked for `Tx::retained_only` (and not `live_only`).
        let mut live = None;
        let mut local = None;
        let mut retained = None;
        // Ctrl+Shift's direction chord sees every key, whoever takes it.
        let mut chord_tx = Tx { by_keys: true, ..self.transaction(app) };
        let chord = self.direction_chord(app, &event, logical_modifier, &mut chord_tx);
        // It changes the field, so the view builds again whatever else is live-only.
        if chord {
            live = Some(false);
            retained = Some(false);
            fold_local(&mut local, true, &chord_tx);
        }
        merge(tx, chord_tx);
        let (consumed, defer_to_menu) = self.offer_physical(app, &event, pending_fallback, tx, &mut live, &mut local, &mut retained);
        let observed = matches!(event, PhysicalInput::FocusLost) && self.observe_focus_lost(app, tx, &mut live, &mut local, &mut retained);
        let modifier = self.modifier_dispatch(app, &event, logical_modifier, consumed, tx, &mut live, &mut local, &mut retained);
        let (access_consumed, access_cues) = self.handle_physical_access_keys(app, &event, logical_modifier, consumed || modifier, tx, &mut live, &mut local, &mut retained);
        let earlier = consumed || observed || chord;
        let space_disarm = (matches!(event, PhysicalInput::FocusLost)
            || (matches!(event, PhysicalInput::Key { key, pressed: false, .. } if self.kbd.armed_space.matches_physical(key))
                && (earlier || fallback.as_ref().and_then(|f| f.key.as_ref()).is_none())))
            && self.kbd.armed_space.is_held();
        let space_disarmed = if space_disarm {
            let mut one = Tx { by_keys: true, ..self.transaction(app) };
            let (ran, node_local) = self.disarm_space_in_tx(app, &mut one);
            if !ran || node_local { one.local_only = true; }
            fold_live(&mut live, true, &one);
            fold_local(&mut local, true, &one);
            fold_retained(&mut retained, true, &one);
            if ran && one.live_only { one.strip_live_only_motion(); }
            merge(tx, one);
            true
        } else {
            false
        };
        let (fallback_consumed, fallback_commits) = if earlier {
            if fallback.as_ref().is_some_and(|f| f.dead_preedit.is_some()) {
                self.edit.ime_reset = true;
            }
            if let PhysicalInput::Key { key, pressed: false, .. } = event
                && let Some(logical_key) = fallback.as_ref().and_then(|fb| fb.key.as_ref()).map(|k| &k.key)
                && !is_mod(key)
            {
                let composing = self.composing(app);
                self.kbd.release_unrouted_key(composing, Some(key), Some(logical_key));
            }
            (false, false)
        } else {
            match fallback {
                // A release's logical key, for `on_key_up`.
                Some(Fallback { key: Some(key), base, .. }) if matches!(event, PhysicalInput::Key { pressed: false, .. }) => {
                    let mut one = Tx { physical_key: code, key_base: base, ..self.transaction(app) };
                    let ran = self.route_key_up(app, &key, &mut one);
                    fold_live(&mut live, ran, &one);
                    fold_local(&mut local, ran, &one);
                    fold_retained(&mut retained, ran, &one);
                    if ran && one.live_only { one.strip_live_only_motion(); }
                    merge(tx, one);
                    (ran, ran)
                }
                Some(Fallback { key: Some(key), base, unhandled, commands, dead_preedit }) => {
                    let mut one = Tx {
                        physical_key: code,
                        key_base: base,
                        key_fallback: pending_fallback,
                        ..self.transaction(app)
                    };
                    let outcome = if defer_to_menu {
                        self.finish_deferred_menu_key(app, &key, repeat, &mut one)
                    } else {
                        self.route_key_with_commands(app, &key, repeat, &commands, &mut one)
                    };
                    let took = outcome.consumed();
                    let unhandled = unhandled.filter(|u| !took && u.fires_on(repeat));
                    let fell = unhandled.is_some();
                    match unhandled {
                        Some(Unhandled::Close) => one.request_user_close(),
                        Some(Unhandled::Minimize) => one.minimize(),
                        Some(Unhandled::Menu(run)) => run(),
                        Some(Unhandled::WindowMenu) => self.request_window_menu(),
                        None => {}
                    }
                    let mut ime_ran = false;
                    if let Some(preedit) = dead_preedit {
                        if took || fell {
                            self.edit.ime_reset = true;
                        } else {
                            let mut ime_tx = self.transaction(app);
                            ime_ran = self.run_ime(app, *preedit, &mut ime_tx);
                            fold_live(&mut live, ime_ran, &ime_tx);
                            fold_local(&mut local, ime_ran, &ime_tx);
                            fold_retained(&mut retained, ime_ran, &ime_tx);
                            if ime_ran && ime_tx.live_only { ime_tx.strip_live_only_motion(); }
                            merge(tx, ime_tx);
                        }
                    }
                    let commits = outcome.commits() || fell;
                    fold_live(&mut live, commits, &one);
                    fold_local(&mut local, commits, &one);
                    if fell {
                        retained = Some(false);
                    } else {
                        fold_retained(&mut retained, commits, &one);
                    }
                    if commits && one.live_only { one.strip_live_only_motion(); }
                    merge(tx, one);
                    (took || fell || ime_ran, commits || ime_ran)
                }
                Some(Fallback { key: None, base, commands, .. })
                    if matches!(event, PhysicalInput::Key { pressed: true, .. }) && !commands.is_empty() =>
                {
                    let mut one = Tx {
                        physical_key: code,
                        key_base: base,
                        key_repeat: repeat,
                        ..self.transaction(app)
                    };
                    let outcome = self.route_commands_only(app, &commands, &mut one);
                    let commits = outcome.commits();
                    fold_live(&mut live, commits, &one);
                    fold_local(&mut local, commits, &one);
                    fold_retained(&mut retained, commits, &one);
                    if commits && one.live_only { one.strip_live_only_motion(); }
                    merge(tx, one);
                    (outcome.consumed(), commits)
                }
                Some(Fallback { key: None, .. }) | None => (false, false),
            }
        };
        let key_consumed = earlier || modifier || access_consumed || fallback_consumed;
        let key_commits = earlier || modifier || access_consumed || access_cues || space_disarmed || fallback_commits;
        if matches!(event, PhysicalInput::Key { pressed: true, .. }) {
            self.kbd.note_key_consumed(key_consumed);
        }
        let ran = self.dispatch_mods(app, tx, &mut live, &mut local, &mut retained) || key_commits;
        tx.live_only = ran && live == Some(true);
        tx.local_only = ran && !tx.live_only && local == Some(true);
        if ran && !tx.live_only && retained == Some(true) {
            tx.cold_mut().retained_only = true;
        }
        ran
    }
    /// `App::on_modifiers`, when the held modifiers changed since it last heard them.
    pub(crate) fn dispatch_mods(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, live: &mut Option<bool>, local: &mut Option<bool>, retained: &mut Option<bool>) -> bool {
        if !app.has_on_mods() { return false; }
        let Some(mods) = self.kbd.take_mods_changed() else { return false };
        let mut one = self.transaction(app);
        if !app.on_mods(mods, &mut one) { return false; }
        fold_live(live, true, &one);
        fold_local(local, true, &one);
        fold_retained(retained, true, &one);
        if one.live_only { one.strip_live_only_motion(); }
        merge(tx, one);
        true
    }
    /// The focused element's `on_physical_input` handler; true if it consumed `event`.
    #[allow(clippy::too_many_arguments)]
    fn offer_physical(&mut self, app: &mut dyn AppDriver, event: &PhysicalInput, key_fallback: Option<crate::KeyFallback>, tx: &mut Tx, live: &mut Option<bool>, local: &mut Option<bool>, retained: &mut Option<bool>) -> (bool, bool) {
        let Some(i) = self.kbd.focus.path().and_then(|p| self.node_index(p)) else { return (false, false) };
        let Some(handler) = self.tree.node(i).focus.physical.clone() else { return (false, false) };
        let node_local = self.is_node_local_only(i);
        let mut one = Tx {
            key_repeat: matches!(event, PhysicalInput::Key { repeat: true, .. }),
            key_fallback,
            ..self.transaction(app)
        };
        let consumed = Tx::took(handler(app.states(), event, &mut one), &mut one);
        let deferred = one.take_cold(|c| &mut c.defer_to_menu) && !consumed;
        if consumed && node_local { one.local_only = true; }
        fold_live(live, consumed, &one);
        fold_local(local, consumed, &one);
        fold_retained(retained, consumed, &one);
        if consumed && one.live_only { one.strip_live_only_motion(); }
        merge(tx, one);
        (consumed, deferred)
    }
    /// The focused element's `on_focus_lost`; true if it ran. It never takes the event.
    fn observe_focus_lost(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, live: &mut Option<bool>, local: &mut Option<bool>, retained: &mut Option<bool>) -> bool {
        let Some(i) = self.kbd.focus.path().and_then(|p| self.node_index(p)) else { return false };
        let Some(f) = self.tree.node(i).focus.focus_lost.clone() else { return false };
        let node_local = self.is_node_local_only(i);
        let mut one = self.transaction(app);
        f(app.states(), &mut one);
        if node_local { one.local_only = true; }
        fold_live(live, true, &one);
        fold_local(local, true, &one);
        fold_retained(retained, true, &one);
        if one.live_only { one.strip_live_only_motion(); }
        merge(tx, one);
        true
    }
    /// Focus moving off an element inside the window: its handler hears `FocusLost`, and
    /// modifier keys stay held. Skipped once when window deactivation already delivered
    /// `FocusLost` to the leaving element, then cleared so a newly focused element still hears
    /// its own blur while the window stays inactive. Returns `(local_changed, shared_changed)`.
    #[doc(hidden)] pub fn physical_focus_lost_shared(&mut self, app: &mut dyn AppDriver) -> (bool, bool) {
        self.kbd.disarm_direction_chord();
        if std::mem::take(&mut self.kbd.focus_lost_sent) { return (false, false); }
        let mut tx = Tx::default();
        let mut live = None;
        let mut local = None;
        let mut retained = None;
        let (consumed, observed) = if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (consumed, _) = self.offer_physical(app, &PhysicalInput::FocusLost, None, &mut tx, &mut live, &mut local, &mut retained);
                let observed = self.observe_focus_lost(app, &mut tx, &mut live, &mut local, &mut retained);
                (consumed, observed)
            })) {
                Ok(pair) => pair,
                Err(payload) => {
                    drop(tx);
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    return (true, true);
                }
            }
        } else {
            (
                self.offer_physical(app, &PhysicalInput::FocusLost, None, &mut tx, &mut live, &mut local, &mut retained).0,
                self.observe_focus_lost(app, &mut tx, &mut live, &mut local, &mut retained),
            )
        };
        let changed = observed || consumed;
        if changed && live != Some(true) {
            self.kbd.focus_lost_dirty = true;
        }
        self.latch_requests(app, &mut tx);
        merge(&mut self.frame.pending, tx);
        (changed, changed && local != Some(true))
    }
}
