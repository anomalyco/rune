//! Modifier keys pressed and released on their own (`Key::Modifier`), for runtimes that opt in.
//!
//! Hosts already pass every physical key, modifiers included, to `physical_with_fallback`, so
//! the logical event is made here once for windows, overlays, layer surfaces and headless runs.
//! It is made in queue order, once the focused `on_physical_input` handler has declined the
//! physical event, so a shortcut recorder sees modifiers first, as it sees every key.
//! Presses come only from physical keys. A release also comes from a modifier that a
//! `PhysicalInput::Modifiers` turns off while its key is down (a key-up the platform never
//! sent), and every held key is released on `FocusLost`.

use super::*;
use crate::runtime::motion::live_check::fold_retained;
use crate::{Key, Modifier, Mods, PhysicalInput, PhysicalKeyCode as Code};

const ALL: [Modifier; 14] = [
    Modifier::ShiftLeft,
    Modifier::ShiftRight,
    Modifier::ControlLeft,
    Modifier::ControlRight,
    Modifier::AltLeft,
    Modifier::AltRight,
    Modifier::SuperLeft,
    Modifier::SuperRight,
    Modifier::HyperLeft,
    Modifier::HyperRight,
    Modifier::MetaLeft,
    Modifier::MetaRight,
    Modifier::Fn,
    Modifier::AltGraph,
];

#[derive(Default)]
#[doc(hidden)] pub struct ModifierKeys {
    #[doc(hidden)] pub enabled: bool,
    /// How far Ctrl+Shift's direction chord has gone (`edit::direction_keys`), whatever the
    /// app asked for and whoever took the keys.
    #[doc(hidden)] pub chord: crate::edit::DirChord,
    /// Test override for whether an RTL keyboard layout is installed (`None` queries the OS).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub rtl_layout_override: Option<bool>,
    /// Bit `i` set while `ALL[i]` is down.
    #[doc(hidden)] pub held: u16,
    /// Bits of modifiers whose matching physical key-up is already queued later in the same
    /// frame batch before focus loss, so a leading `PhysicalInput::Modifiers` (Windows
    /// `WM_KEYUP`/`WM_SYSKEYUP`, X11 XIM replay) lets the real key-up deliver the release.
    #[doc(hidden)] pub defer_releases: u16,
    /// The last `PhysicalInput::Modifiers`, to see a flag turn off. A flag that was never on
    /// says nothing: AltGr (Right Alt on many layouts) is down without `alt` on X11 and Wayland.
    #[doc(hidden)] pub last: Mods,
    /// Pending modifier seed/unseed operations waiting behind queued `Action::Physical` events so
    /// they apply in strict FIFO order without adding a new `Action` variant. Each entry is
    /// `(after_physical, add, mask)`: applied in insertion order once `after_physical` queued
    /// physical events finish dispatching (`add == true` sets `mask`, `false` clears `mask`).
    #[doc(hidden)] pub pending_seeds: Vec<(usize, bool, u16)>,
    /// Pending modifier-chord disarms (from unmapped/unidentified key presses such as Windows'
    /// unassigned `0xE8` menu-mask key) waiting behind queued `Action::Physical` events so they
    /// apply in strict FIFO order without adding a new `Action` variant.
    #[doc(hidden)] pub pending_disarms: Vec<usize>,
}

/// Modifier keys that have an upcoming physical release in `rest` (the remainder of the current
/// frame's action queue) before focus loss or a new press of the same key.
#[doc(hidden)] pub fn upcoming_physical_releases(rest: &[Queued]) -> u16 {
    let mut seen = 0u16;
    let mut releases = 0u16;
    for q in rest {
        match &q.action {
            Action::Physical(
                PhysicalInput::Key {
                    key,
                    pressed,
                    repeat: false,
                    ..
                },
                _,
                logical_mod,
            ) => {
                if let Some(m) = modifier(*key, *logical_mod) {
                    let b = bit(m);
                    if seen & b == 0 {
                        seen |= b;
                        if !pressed {
                            releases |= b;
                        }
                    }
                }
            }
            Action::Physical(PhysicalInput::FocusLost, _, _) | Action::WindowFocus(false) => break,
            _ => {}
        }
    }
    releases
}

#[doc(hidden)] pub fn modifier(code: Code, logical: Option<Modifier>) -> Option<Modifier> {
    if let Some(m) = logical {
        return Some(m);
    }
    Some(match code {
        Code::ShiftLeft => Modifier::ShiftLeft,
        Code::ShiftRight => Modifier::ShiftRight,
        Code::ControlLeft => Modifier::ControlLeft,
        Code::ControlRight => Modifier::ControlRight,
        Code::AltLeft => Modifier::AltLeft,
        Code::AltRight => Modifier::AltRight,
        Code::SuperLeft => Modifier::SuperLeft,
        Code::SuperRight => Modifier::SuperRight,
        Code::Hyper => Modifier::HyperLeft,
        Code::Fn => Modifier::Fn,
        _ => return None,
    })
}

#[inline]
const fn bit(m: Modifier) -> u16 {
    let idx = match m {
        Modifier::ShiftLeft => 0,
        Modifier::ShiftRight => 1,
        Modifier::ControlLeft => 2,
        Modifier::ControlRight => 3,
        Modifier::AltLeft => 4,
        Modifier::AltRight => 5,
        Modifier::SuperLeft => 6,
        Modifier::SuperRight => 7,
        Modifier::HyperLeft => 8,
        Modifier::HyperRight => 9,
        Modifier::MetaLeft => 10,
        Modifier::MetaRight => 11,
        Modifier::Fn => 12,
        Modifier::AltGraph => 13,
        _ => 0,
    };
    1 << idx
}

const _: () = {
    let mut i = 0;
    while i < ALL.len() {
        assert!(bit(ALL[i]) == 1 << i);
        i += 1;
    }
};

/// Both sides of `m`'s modifier.
fn pair(m: Modifier) -> u16 {
    use Modifier::*;
    match m {
        ShiftLeft | ShiftRight => bit(ShiftLeft) | bit(ShiftRight),
        ControlLeft | ControlRight => bit(ControlLeft) | bit(ControlRight),
        AltLeft | AltRight => bit(AltLeft) | bit(AltRight),
        SuperLeft | SuperRight => bit(SuperLeft) | bit(SuperRight),
        HyperLeft | HyperRight => bit(HyperLeft) | bit(HyperRight),
        MetaLeft | MetaRight => bit(MetaLeft) | bit(MetaRight),
        _ => bit(m),
    }
}

/// Whether `mods` has `m`'s modifier on. Fn has no flag.
fn active(mods: Mods, m: Modifier) -> bool {
    use Modifier::*;
    match m {
        ShiftLeft | ShiftRight => mods.shift,
        ControlLeft | ControlRight => mods.ctrl,
        AltLeft | AltRight => mods.alt,
        SuperLeft | SuperRight => mods.logo,
        _ => false,
    }
}

/// `mods` with `m`'s modifier set to `on`, including `cmd` (Command on macOS, Ctrl elsewhere).
fn with(mut mods: Mods, m: Modifier, on: bool) -> Mods {
    use Modifier::*;
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    match m {
        ShiftLeft | ShiftRight => mods.shift = on,
        ControlLeft | ControlRight => {
            mods.ctrl = on;
            if !mac {
                mods.cmd = on;
            }
        }
        AltLeft | AltRight => mods.alt = on,
        SuperLeft | SuperRight => {
            mods.logo = on;
            if mac {
                mods.cmd = on;
            }
        }
        _ => {}
    }
    mods
}

/// Windows clears Control and Alt in the flags while AltGr (Right Alt) is down, even with
/// Left Control or Left Alt held.
const ALTGR_CLEARS_FLAGS: bool = cfg!(target_os = "windows");

impl ModifierKeys {
    fn event(&self, m: Modifier, pressed: bool, mods: Mods) -> KeyEvent {
        // Platforms differ on whether a modifier's own key event carries the flags from
        // before or after it; report them after, from the keys held.
        KeyEvent {
            key: Key::Modifier {
                modifier: m,
                pressed,
            },
            mods: with(mods, m, self.held & pair(m) != 0),
        }
    }

    /// The keys `event` presses and releases, without changing anything. A press while held,
    /// a release not held and a repeat change nothing. `Modifiers` releases held keys whose
    /// flag turns off (except those in `defer`, whose matching physical key-up is already
    /// queued right behind it; Fn has no flag, so only its key-up or focus loss ends it);
    /// `FocusLost` releases them all.
    fn changes(
        &self,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
        altgr_clears: bool,
        defer: u16,
    ) -> (u16, u16) {
        if !self.enabled {
            return (0, 0);
        }
        match *event {
            PhysicalInput::Key {
                key,
                pressed,
                repeat,
                ..
            } => match modifier(key, logical_modifier) {
                Some(m) if !repeat && (self.held & bit(m) != 0) != pressed => {
                    if pressed {
                        (bit(m), 0)
                    } else {
                        (0, bit(m))
                    }
                }
                _ => (0, 0),
            },
            PhysicalInput::Modifiers(now) => {
                let altgr = altgr_clears
                    && self.held & (bit(Modifier::AltRight) | bit(Modifier::AltGraph)) != 0;
                let lifted = ALL.into_iter().filter(|&m| {
                    use Modifier::*;
                    let cleared =
                        altgr && matches!(m, ControlLeft | ControlRight | AltLeft | AltRight);
                    self.held & bit(m) != 0
                        && defer & bit(m) == 0
                        && active(self.last, m)
                        && !active(now, m)
                        && !cleared
                });
                (0, lifted.fold(0, |all, m| all | bit(m)))
            }
            PhysicalInput::FocusLost => (0, self.held),
        }
    }

    /// Whether `event` presses or releases a modifier key (or must stay queued behind pending
    /// modifier seed/unseed entries waiting on earlier physical events).
    fn pending(&self, event: &PhysicalInput, logical_modifier: Option<Modifier>) -> bool {
        self.changes(event, logical_modifier, ALTGR_CLEARS_FLAGS, 0) != (0, 0)
            || (self.enabled && !self.pending_seeds.is_empty())
            || !self.pending_disarms.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn clear_pending(&mut self) {
        self.pending_seeds.clear();
        self.pending_disarms.clear();
    }

    /// Takes `event` in, with the `Key::Modifier` events it makes. None when a physical handler
    /// `consumed` it: a press it took is never held, so its release is never sent either, and a
    /// release or focus loss it took ends held keys silently. That is the one way `on_key` sees
    /// a press without its release: a handler, such as a shortcut recorder that starts while a
    /// modifier is down, takes the key-up.
    #[doc(hidden)] pub fn apply(
        &mut self,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
        consumed: bool,
        altgr_clears: bool,
    ) -> Vec<KeyEvent> {
        let defer = std::mem::take(&mut self.defer_releases);
        let (pressed, released) = self.changes(event, logical_modifier, altgr_clears, defer);
        let mods = match *event {
            PhysicalInput::Key { mods, .. } => mods,
            PhysicalInput::Modifiers(now) => {
                self.last = now;
                now
            }
            PhysicalInput::FocusLost => {
                self.last = Mods::default();
                Mods::default()
            }
        };
        let mut out = if consumed {
            Vec::new()
        } else {
            Vec::with_capacity((pressed | released).count_ones() as usize)
        };
        for m in ALL {
            if pressed & bit(m) != 0 && !consumed {
                self.held |= bit(m);
                out.push(self.event(m, true, mods));
            } else if released & bit(m) != 0 {
                self.held &= !bit(m);
                if !consumed {
                    out.push(self.event(m, false, mods));
                }
            }
        }
        self.tick_pending_seeds();
        out
    }

    /// Advances every pending seed/unseed entry by one completed `Action::Physical` and applies
    /// entries whose counter reaches zero in insertion order.
    #[inline]
    #[doc(hidden)] pub fn tick_pending_seeds(&mut self) {
        if self.pending_seeds.is_empty() {
            return;
        }
        let enabled = self.enabled;
        let held = &mut self.held;
        self.pending_seeds.retain_mut(|(remaining, add, mask)| {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                if enabled {
                    if *add { *held |= *mask; } else { *held &= !*mask; }
                }
                false
            } else {
                true
            }
        });
    }

    #[inline]
    #[doc(hidden)] pub fn has_held(&self) -> bool {
        self.held != 0 || self.pending_seeds.iter().any(|&(_, add, _)| add)
    }
}

impl focus_machine::KeyboardState {
    /// Send `Key::Modifier` presses and releases to `on_key` and the focused input's key
    /// handler. Off by default: handlers written before it may act on any key.
    #[inline]
    #[doc(hidden)] pub fn set_modifier_keys(&mut self, enabled: bool) {
        if self.modifier_keys.enabled != enabled {
            self.modifier_keys.held = 0;
            self.modifier_keys.defer_releases = 0;
            self.modifier_keys.pending_seeds.clear();
        }
        self.modifier_keys.enabled = enabled;
    }

    #[inline]
    #[doc(hidden)] pub fn set_defer_modifier_releases(&mut self, mask: u16) {
        self.modifier_keys.defer_releases = mask;
        let alt_mask = bit(Modifier::AltLeft) | bit(Modifier::AltRight);
        self.access_keys.set_defer_alt_release(mask & alt_mask != 0);
    }

    #[inline]
    #[doc(hidden)] pub fn modifier_keys(&self) -> bool {
        self.modifier_keys.enabled
    }

    /// Whether `event` presses or releases a modifier key, which needs a frame to deliver
    /// (including a `Modifiers` update clearing `alt` while a lone-Alt menu-bar tap is armed).
    #[inline]
    #[doc(hidden)] pub fn modifier_pending(
        &self,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
    ) -> bool {
        self.modifier_keys.pending(event, logical_modifier)
            || self.access_keys.alt_release_pending(event)
    }

    #[inline]
    #[doc(hidden)] pub fn disarm_direction_chord(&mut self) {
        self.modifier_keys.chord = crate::edit::DirChord::Idle;
        self.access_keys.disarm_alt_tap();
    }

    /// Advances every pending unidentified-key disarm by one completed `Action::Physical` and
    /// disarms the direction chord and lone-Alt tap once a counter reaches zero.
    #[inline]
    #[doc(hidden)] pub fn tick_pending_disarms(&mut self) {
        if self.modifier_keys.pending_disarms.is_empty() {
            return;
        }
        let mut disarm = false;
        self.modifier_keys.pending_disarms.retain_mut(|remaining| {
            *remaining = remaining.saturating_sub(1);
            if *remaining == 0 {
                disarm = true;
                false
            } else {
                true
            }
        });
        if disarm {
            self.disarm_direction_chord();
        }
    }

    fn has_rtl_layout(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(has) = self.modifier_keys.rtl_layout_override {
            return has;
        }
        crate::runtime::host_hooks::has_rtl_keyboard_layout()
    }

    /// Steps Ctrl+Shift's direction chord; returns the flow direction when the release completes it.
    #[doc(hidden)] pub fn step_direction_chord(
        &mut self,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
    ) -> Option<crate::el::Flow> {
        match *event {
            PhysicalInput::FocusLost => {
                self.disarm_direction_chord();
                None
            }
            PhysicalInput::Modifiers(m) => {
                if m.alt || m.logo {
                    self.disarm_direction_chord();
                }
                None
            }
            PhysicalInput::Key {
                key,
                mods,
                pressed,
                repeat,
                ..
            } => {
                let Some(m) = modifier(key, logical_modifier) else {
                    if pressed {
                        self.disarm_direction_chord();
                    }
                    return None;
                };
                if repeat {
                    return None;
                }
                let after = with(mods, m, pressed);
                if after.alt
                    || after.logo
                    || (pressed
                        && matches!(
                            m,
                            Modifier::Fn
                                | Modifier::AltGraph
                                | Modifier::HyperLeft
                                | Modifier::HyperRight
                                | Modifier::MetaLeft
                                | Modifier::MetaRight
                        ))
                {
                    self.disarm_direction_chord();
                    return None;
                }
                let (next, set) = crate::edit::step_dir_chord(
                    self.modifier_keys.chord,
                    m,
                    pressed,
                    after.ctrl,
                    after.shift,
                );
                self.modifier_keys.chord = next;
                set
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn apply_modifier_keys(
        &mut self,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
        consumed: bool,
    ) -> Vec<KeyEvent> {
        self.modifier_keys
            .apply(event, logical_modifier, consumed, ALTGR_CLEARS_FLAGS)
    }
}

impl RuntimeCore {
    /// Send `Key::Modifier` presses and releases to `on_key` and the focused input's key
    /// handler. Off by default: handlers written before it may act on any key.
    #[inline]
    #[doc(hidden)] pub fn set_modifier_keys(&mut self, enabled: bool) {
        self.kbd.set_modifier_keys(enabled);
    }

    #[inline]
    #[doc(hidden)] pub fn modifier_keys(&self) -> bool {
        self.kbd.modifier_keys()
    }

    /// Records modifier keys that were already held when the host granted keyboard focus (such as
    /// Wayland `wl_keyboard.enter`), so their later key-up emits a release without fabricating a
    /// press. Ordered behind all queued `Action::Physical` events (including paste-buffered ones).
    #[doc(hidden)] pub fn seed_held_modifiers(&mut self, keys: &[(Code, Option<Modifier>)]) {
        self.queue_modifier_seed(keys, true);
    }

    /// Silently clears seeded modifier keys without emitting a release callback (used when one
    /// focused Wayland seat leaves while another seat keeps surface keyboard focus). Ordered
    /// behind all queued `Action::Physical` events using the same FIFO counter as seeding.
    #[doc(hidden)] pub fn unseed_held_modifiers(&mut self, keys: &[(Code, Option<Modifier>)]) {
        self.queue_modifier_seed(keys, false);
    }

    /// Disarms an armed lone-Alt menu tap and `Ctrl+Shift` direction chord after an unmapped or
    /// unidentified key press (such as Windows' unassigned `0xE8` menu-mask key injected before a
    /// replayed `Alt` release). Ordered behind all queued `Action::Physical` events (including
    /// paste-buffered ones).
    #[doc(hidden)] pub fn disarm_modifier_chords_in_order(&mut self) {
        let after_physical = self
            .frame
            .queue
            .iter()
            .filter(|a| matches!(a, Action::Physical(..)))
            .count()
            + self.edit.paste_queue.buffered_physical_count();
        if after_physical == 0 {
            self.kbd.disarm_direction_chord();
        } else if self.kbd.modifier_keys.pending_disarms.last() != Some(&after_physical) {
            self.kbd.modifier_keys.pending_disarms.push(after_physical);
        }
    }

    fn queue_modifier_seed(&mut self, keys: &[(Code, Option<Modifier>)], add: bool) {
        if !self.kbd.modifier_keys.enabled {
            return;
        }
        let mask = keys
            .iter()
            .filter_map(|&(code, logical)| modifier(code, logical))
            .fold(0u16, |all, m| all | bit(m));
        if mask == 0 {
            return;
        }
        let after_physical = self
            .frame
            .queue
            .iter()
            .filter(|a| matches!(a, Action::Physical(..)))
            .count()
            + self.edit.paste_queue.buffered_physical_count();
        if after_physical == 0 {
            if add {
                self.kbd.modifier_keys.held |= mask;
            } else {
                self.kbd.modifier_keys.held &= !mask;
            }
        } else if let Some((_, _, existing)) = self
            .kbd
            .modifier_keys
            .pending_seeds
            .last_mut()
            .filter(|(rem, entry_add, _)| *rem == after_physical && *entry_add == add)
        {
            *existing |= mask;
        } else {
            self.kbd.modifier_keys.pending_seeds.push((after_physical, add, mask));
        }
    }

    /// Ctrl+Left Shift and Ctrl+Right Shift (Windows with an RTL keyboard layout installed,
    /// matching Chrome): every physical key steps the chord (`edit::direction_keys`), and its
    /// release sets the focused field's direction. Any other key, modifier or focus loss disarms
    /// it. True if it set one.
    #[doc(hidden)] pub fn direction_chord(
        &mut self,
        app: &mut dyn AppDriver,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
        tx: &mut Tx,
    ) -> bool {
        let Some(flow) = self
            .kbd
            .step_direction_chord(event, logical_modifier)
            .filter(|_| self.focused_input().is_some() && self.kbd.has_rtl_layout())
        else {
            return false;
        };
        self.with_focused(
            app,
            crate::InputCause::Other,
            |e| {
                e.force_dir(flow);
                crate::edit::EditOutcome::default()
            },
            tx,
        )
    }

    /// After the focused physical handler saw `event` (and `consumed` it or not): route the
    /// modifier keys it presses and releases. True if a handler took one.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn modifier_dispatch(
        &mut self,
        app: &mut dyn AppDriver,
        event: &PhysicalInput,
        logical_modifier: Option<Modifier>,
        consumed: bool,
        tx: &mut Tx,
        live: &mut Option<bool>,
        local: &mut Option<bool>,
        retained: &mut Option<bool>,
    ) -> bool {
        let mut ran = false;
        let code = match *event {
            PhysicalInput::Key { key, .. } => Some(key),
            _ => None,
        };
        let inferred = matches!(
            event,
            PhysicalInput::Modifiers(_) | PhysicalInput::FocusLost
        );
        for ev in self
            .kbd
            .apply_modifier_keys(event, logical_modifier, consumed)
        {
            let mut one = self.transaction(app);
            one.physical_key = code;
            one.key_inferred = inferred;
            let took = self.route_modifier(app, &ev, &mut one);
            fold_live(live, took, &one);
            fold_local(local, took, &one);
            fold_retained(retained, took, &one);
            if took && one.live_only { one.strip_live_only_motion(); }
            ran |= took;
            merge(tx, one);
        }
        ran
    }

    /// A modifier key goes to the app and the focused input's key handler, in `route_key`'s
    /// order, and to nothing built in: no editing, selection, focus traversal or focus ring.
    #[doc(hidden)] pub fn route_modifier(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        one: &mut Tx,
    ) -> bool {
        let mut took = false;
        if self.kbd.modifier_keys() {
            one.key_repeat = false;
            let app_first = self.kbd.focus.path().is_none();
            if (app_first && app.has_on_key() && Tx::took(app.on_key(ev, one), one))
                || self.run_input_key(app, ev, one)
            {
                took = true;
            } else if !app_first && app.has_on_key() && Tx::took(app.on_key(ev, one), one) {
                log_event!(self, "key {:?}", ev.key);
                took = true;
            } else if matches!(ev.key, Key::Modifier { pressed: false, .. })
                && self.route_key_up(app, ev, one)
            {
                took = true;
            }
        }
        if !took && one.physical_key.is_none() {
            return self.handle_logical_modifier_access_keys(app, ev, one);
        }
        took
    }
}
