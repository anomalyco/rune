//! Where key releases go. Those an input method's composition took come back up unheard; the
//! rest go first to the element that had focus when their key went down, so a release after
//! focus moved still reaches it.
use crate::PhysicalKeyCode;

use super::*;

/// Whether a logical key press arriving mid-composition is intercepted for the input method
/// (confirm or cancel) rather than routed to app or element handlers.
#[inline]
pub(in crate::runtime) fn is_ime_key(key: &crate::Key) -> bool {
    matches!(key, crate::Key::Enter | crate::Key::Escape)
}

/// Identifies a pressed key by physical code when both sides supply one (invariant to modifier
/// or layout changes mid-hold), falling back to logical [`crate::Key`].
#[derive(Clone, Debug, PartialEq)]
struct KeyId {
    physical: Option<PhysicalKeyCode>,
    logical: Option<crate::Key>,
}

impl KeyId {
    fn new(physical: Option<PhysicalKeyCode>, logical: Option<&crate::Key>) -> Self {
        Self { physical, logical: logical.cloned() }
    }

    fn matches(&self, physical: Option<PhysicalKeyCode>, logical: Option<&crate::Key>) -> bool {
        match (self.physical, physical) {
            (Some(a), Some(b)) => a == b,
            _ => self.logical.is_some() && self.logical.as_ref() == logical,
        }
    }
}

/// A non-IME key currently held down, paired with the focus path where it went down.
#[derive(Clone, Debug, PartialEq)]
struct HeldKey {
    key: KeyId,
    focus: Option<String>,
}

#[derive(Default)]
pub(in crate::runtime) struct KeyReleases {
    /// Keys whose press went down mid-composition and was consumed by the input method.
    ime_keys: Vec<KeyId>,
    /// True when an IME event arrived without a tracked key-down (the platform swallowed key-down
    /// and emitted `Ime::Preedit` / `Ime::Commit` directly), so one unheld release belongs to it.
    ime_unkeyed: bool,
    /// Non-IME keys currently held down (pressed outside composition, or during composition
    /// without being consumed by the input method).
    held: Vec<HeldKey>,
}

impl KeyReleases {
    /// Records a non-modifier key press; `focus` is the focus it went down in.
    pub(in crate::runtime) fn down(
        &mut self,
        composing: bool,
        ime_consumed: bool,
        repeat: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
        focus: impl FnOnce() -> Option<String>,
    ) {
        if ime_consumed {
            self.held.retain(|h| !h.key.matches(physical, logical));
            self.ime_unkeyed = false;
            if let Some(existing) = self.ime_keys.iter_mut().find(|k| k.matches(physical, logical)) {
                if existing.physical.is_none() { existing.physical = physical; }
                if existing.logical.is_none() { existing.logical = logical.cloned(); }
            } else if physical.is_some() || logical.is_some() {
                self.ime_keys.push(KeyId::new(physical, logical));
            } else {
                self.ime_unkeyed = true;
            }
            return;
        }
        // Outside a composition, a physical-only press with no logical key (such as Win32
        // `VK_PROCESSKEY` starting IME, a dead key, or an unmapped key) is never tracked as a
        // held non-IME key and does not drop pending IME release suppression.
        if logical.is_none() {
            return;
        }
        if !repeat {
            if !composing {
                self.clear_ime_eat();
            } else {
                self.ime_keys.retain(|k| !k.matches(physical, logical));
            }
            let focus = focus();
            if let Some(existing) = self.held.iter_mut().find(|h| h.key.matches(physical, logical)) {
                if existing.key.physical.is_none() { existing.key.physical = physical; }
                existing.key.logical = logical.cloned();
                existing.focus = focus;
            } else {
                self.held.push(HeldKey { key: KeyId::new(physical, logical), focus });
            }
        }
    }

    /// The input method took a key without a tracked key-down: its release comes back up unheard.
    pub(in crate::runtime) fn ime_took_key(&mut self) {
        if self.ime_keys.is_empty() {
            self.ime_unkeyed = true;
        }
    }

    /// The input method turned off or finished programmatically: no key release belongs to it
    /// anymore, while unrelated held non-IME keys keep their press focus.
    pub(in crate::runtime) fn clear_ime_eat(&mut self) {
        self.ime_keys.clear();
        self.ime_unkeyed = false;
    }

    /// A key came up without going through [`RuntimeCore::route_key_up`] (no logical fallback,
    /// or consumed earlier by a physical input handler).
    pub(in crate::runtime) fn release_unrouted(
        &mut self,
        composing: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) {
        if let Some(i) = self.ime_keys.iter().rposition(|k| k.matches(physical, logical)) {
            self.ime_keys.remove(i);
            return;
        }
        if let Some(i) = self.held.iter().rposition(|h| h.key.matches(physical, logical)) {
            self.held.remove(i);
            return;
        }
        if composing || self.ime_unkeyed {
            self.ime_unkeyed = false;
        }
    }

    /// A key came up: whether the input method takes its release.
    ///
    /// Releases matching an explicit IME-consumed press are eaten; releases matching a held
    /// non-IME key always pass through (remaining in `held` until [`Self::route`] removes them).
    /// Unheld releases during an active composition or following an unkeyed IME event are eaten
    /// as platform-swallowed IME keys.
    pub(in crate::runtime) fn eat(
        &mut self,
        composing: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) -> bool {
        if let Some(i) = self.ime_keys.iter().rposition(|k| k.matches(physical, logical)) {
            self.ime_keys.remove(i);
            return true;
        }
        if self.held.iter().any(|h| h.key.matches(physical, logical)) {
            return false;
        }
        if composing || self.ime_unkeyed {
            self.ime_unkeyed = false;
            return true;
        }
        false
    }

    /// A release the input method didn't take: the focus its key went down in, if that key is
    /// held. Removes the matched key from `held`.
    pub(in crate::runtime) fn route(
        &mut self,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) -> Option<String> {
        let i = self.held.iter().rposition(|h| h.key.matches(physical, logical))?;
        self.held.remove(i).focus
    }

    /// The window gets no more keys: nothing is held, and the input method takes nothing.
    pub(in crate::runtime) fn lost(&mut self) { *self = Self::default(); }
}

impl RuntimeCore {
    /// A key came up, for the [`El::on_key_up`] handlers: true when one is there to hear it,
    /// and a frame is needed. A host with physical keys passes the release's logical key to
    /// `physical_then` instead, so the focused `on_physical_input` hears it first.
    pub(crate) fn key_up(&mut self, app: &mut dyn AppDriver, ev: KeyEvent) -> bool {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys { return false; }
        if !self.wants_key_up() { return false; }
        if self.frame.queue.is_empty() && !self.commit.dirty && self.eat_ime_key_up(app, None, &ev.key) { return false; }
        self.frame.queue.push(Action::KeyUp(ev));
        true
    }

    /// Some element hears key releases, so a host maps them to logical keys.
    pub(crate) fn wants_key_up(&self) -> bool {
        self.tree.has_key_up || !self.frame.queue.is_empty() || self.commit.dirty
    }

    /// Records a key press for [`Self::route_key_up`]: whether it belongs to an open IME
    /// composition, or which focused element should still hear its release if focus moves.
    pub(in crate::runtime) fn note_key_down(
        &mut self,
        app: &mut dyn AppDriver,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
        repeat: bool,
    ) {
        let composing = self.composing(app);
        let ime_consumed = composing && logical.is_none_or(is_ime_key);
        let kbd = &mut self.kbd;
        let focus = &kbd.focus;
        kbd.key_releases.down(composing, ime_consumed, repeat, physical, logical, || focus.owned());
    }

    /// Suppresses key releases that belong to an IME composition (keys consumed during preedit,
    /// or the unheld release of a platform-swallowed composition/commit key).
    pub(in crate::runtime) fn eat_ime_key_up(
        &mut self,
        app: &mut dyn AppDriver,
        physical: Option<PhysicalKeyCode>,
        logical: &crate::Key,
    ) -> bool {
        let composing = self.composing(app);
        self.kbd.key_releases.eat(composing, physical, Some(logical))
    }

    /// A key release goes to the focused element and up through its ancestors, else to every
    /// element with a handler (deepest first), inside the open modal if there is one. If focus moved since the key went down, the element that had
    /// focus on the press (and its ancestors) hears the release first.
    pub(in crate::runtime) fn route_key_up(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys { return false; }
        if self.eat_ime_key_up(app, tx.physical_key, &ev.key) { return false; }
        self.refresh_tx_focus(tx);
        let pressed = self.kbd.key_releases.route(tx.physical_key, Some(&ev.key)).and_then(|p| self.live_index(&p));
        let focused = self.kbd.focus.path().and_then(|p| self.live_index(p));
        let secure = [pressed, focused].into_iter().flatten()
            .any(|i| self.tree.nodes[i].input.as_ref().is_some_and(|input| input.edit.is_secure()));
        let active_layer = self.active_key_layer();
        let layer_scope = active_layer.filter(|&l| self.focus_inside_layer(l));
        if let Some(l) = active_layer && layer_scope.is_none() && self.take_key_layer_up(app, l, ev, tx, secure) { return true; }
        let mut chain = Vec::new();
        for start in [pressed, focused].into_iter().flatten() {
            let mut at = Some(start);
            while let Some(i) = at {
                if !self.allowed(i) || layer_scope.is_some_and(|l| !self.node_inside_layer(i, l)) { break; }
                if !chain.contains(&i) { chain.push(i); }
                at = self.tree.nodes[i].parent;
            }
        }
        // Nothing is focused, or focus rests on the open modal itself (where it lands on open):
        // every element that hears releases is offered this one, the deepest first, confined to
        // the modal, not only a handler on the root.
        let at_rest = chain.is_empty() || (focused.is_some_and(|f| self.is_active_modal(f)) && pressed.is_none_or(|p| Some(p) == focused));
        if at_rest {
            let rest: Vec<usize> = (0..self.tree.nodes.len()).rev().filter(|&i| !chain.contains(&i) && self.allowed(i) && layer_scope.is_none_or(|l| self.node_inside_layer(i, l)) && self.tree.nodes[i].focus.key_up.is_some()).collect();
            chain.extend(rest);
        } else if pressed.is_some() && focused.is_some() && pressed != focused {
            // Keep shared ancestors (such as the root) after both focused elements.
            let mut shared = Vec::new();
            let mut at = focused;
            while let Some(i) = at {
                shared.push(i);
                at = self.tree.nodes[i].parent;
            }
            chain.sort_by_key(|i| shared.iter().position(|s| s == i).map_or(0, |p| p + 1));
        }
        for i in chain {
            if let Some(f) = self.tree.nodes[i].focus.key_up.clone() && Tx::took(f(app.states(), ev, tx), tx) {
                if self.is_node_local_only(i) { tx.local_only = true; }
                if secure { log_event!(self, "key-up [redacted]") } else { log_event!(self, "key-up {:?}", ev.key) }
                return true;
            }
        }
        layer_scope.is_some_and(|l| self.take_key_layer_up(app, l, ev, tx, secure))
    }
}

#[cfg(test)]
#[path = "key_releases_tests.rs"]
mod tests;
