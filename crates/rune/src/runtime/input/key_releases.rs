//! Where key releases go. Those an input method's composition took come back up unheard; the
//! rest go first to the element that had focus when their key went down, so a release after
//! focus moved still reaches it.
use std::num::NonZeroU32;

use super::*;

/// Which key releases belong to an input method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Eat {
    #[default]
    None,
    /// The release of the key that confirmed or cancelled a composition.
    One,
    /// This many keys went down while a composition was open: their releases are its.
    Keys(NonZeroU32),
}

/// Keys down outside a composition, and the focus where the last of them went down.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Held {
    keys: NonZeroU32,
    focus: Option<String>,
}

#[derive(Default)]
pub(in crate::runtime) struct KeyReleases {
    eat: Eat,
    held: Option<Held>,
}

impl KeyReleases {
    /// A key other than a modifier went down, while a composition is open or not; `focus` is
    /// the focus it went down in.
    pub(in crate::runtime) fn down(&mut self, composing: bool, repeat: bool, focus: impl FnOnce() -> Option<String>) {
        if composing {
            self.eat = match (self.eat, repeat) {
                (Eat::Keys(n), false) => Eat::Keys(n.saturating_add(1)),
                (_, false) => Eat::Keys(NonZeroU32::MIN),
                (Eat::None, true) => Eat::One,
                (eat, true) => eat,
            };
        } else if !repeat {
            self.eat = Eat::None;
            let keys = self.held.as_ref().map_or(NonZeroU32::MIN, |h| h.keys.saturating_add(1));
            self.held = Some(Held { keys, focus: focus() });
        }
    }

    /// The input method took a key: its release comes back up unheard.
    pub(in crate::runtime) fn ime_took_key(&mut self) {
        if self.eat == Eat::None { self.eat = Eat::One; }
    }

    /// The input method turned off mid-composition: no key release belongs to it anymore.
    pub(in crate::runtime) fn clear_ime_eat(&mut self) {
        self.eat = Eat::None;
    }

    /// A key came up while a composition is open, with no release to route after it. The
    /// release of the key that ends the composition is still the input method's.
    pub(in crate::runtime) fn composing_release(&mut self) {
        if let Eat::Keys(n) = self.eat { self.eat = NonZeroU32::new(n.get() - 1).map_or(Eat::One, Eat::Keys); }
    }

    /// A key came up: whether the input method takes its release.
    pub(in crate::runtime) fn eat(&mut self, composing: bool) -> bool {
        if composing {
            self.composing_release();
            return true;
        }
        match self.eat {
            Eat::Keys(n) => self.eat = NonZeroU32::new(n.get() - 1).map_or(Eat::None, Eat::Keys),
            Eat::One => self.eat = Eat::None,
            Eat::None => return false,
        }
        true
    }

    /// A release the input method didn't take: the focus its key went down in, if a key is
    /// held. The last release ends the hold.
    pub(in crate::runtime) fn route(&mut self) -> Option<String> {
        let held = self.held.as_mut()?;
        let focus = held.focus.clone();
        match NonZeroU32::new(held.keys.get() - 1) {
            Some(keys) => held.keys = keys,
            None => self.held = None,
        }
        focus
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
        if self.frame.queue.is_empty() && !self.commit.dirty && self.eat_ime_key_up(app) { return false; }
        self.frame.queue.push(Action::KeyUp(ev));
        true
    }

    /// Some element hears key releases, so a host maps them to logical keys.
    pub(crate) fn wants_key_up(&self) -> bool {
        self.tree.has_key_up || !self.frame.queue.is_empty() || self.commit.dirty
    }

    /// Records a key press for [`Self::route_key_up`]: whether it belongs to an open IME
    /// composition, or which focused element should still hear its release if focus moves.
    pub(in crate::runtime) fn note_key_down(&mut self, app: &mut dyn AppDriver, repeat: bool) {
        let composing = self.composing(app);
        let kbd = &mut self.kbd;
        let focus = &kbd.focus;
        kbd.key_releases.down(composing, repeat, || focus.owned());
    }

    /// Suppresses key releases that belong to an IME composition (while preedit is open, or
    /// the release of the key that confirmed or cancelled it).
    pub(in crate::runtime) fn eat_ime_key_up(&mut self, app: &mut dyn AppDriver) -> bool {
        let composing = self.composing(app);
        self.kbd.key_releases.eat(composing)
    }

    /// A key release goes to the focused element and up through its ancestors, else to every
    /// element with a handler (deepest first), inside the open modal if there is one. If focus moved since the key went down, the element that had
    /// focus on the press (and its ancestors) hears the release first.
    pub(in crate::runtime) fn route_key_up(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys { return false; }
        if self.eat_ime_key_up(app) { return false; }
        tx.focused = self.focused_key().map(String::into_boxed_str);
        tx.text_focused = self.text_focused();
        let pressed = self.kbd.key_releases.route().and_then(|p| self.live_index(&p));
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
