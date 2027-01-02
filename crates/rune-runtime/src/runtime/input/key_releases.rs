//! Where key releases go. Those an input method's composition took come back up unheard; the
//! rest go first to the element that had focus when their key went down, so a release after
//! focus moved still reaches it.
use crate::PhysicalKeyCode;

use super::*;

/// Whether a logical key press arriving mid-composition is intercepted for the input method
/// (confirm or cancel) rather than routed to app or element handlers.
#[inline]
#[doc(hidden)] pub fn is_ime_key(key: &crate::Key) -> bool {
    matches!(key, crate::Key::Enter | crate::Key::Escape)
}

/// Identifies a pressed key by physical code when both sides supply one (invariant to modifier
/// or layout changes mid-hold), falling back to logical [`crate::Key`].
#[derive(Clone, Debug, PartialEq)]
struct KeyId {
    physical: Option<PhysicalKeyCode>,
    #[doc(hidden)] pub logical: Option<crate::Key>,
}

impl KeyId {
    #[doc(hidden)] pub fn new(physical: Option<PhysicalKeyCode>, logical: Option<&crate::Key>) -> Self {
        Self {
            physical,
            logical: logical.cloned(),
        }
    }

    #[doc(hidden)] pub fn matches(&self, physical: Option<PhysicalKeyCode>, logical: Option<&crate::Key>) -> bool {
        match (self.physical, physical) {
            (Some(a), Some(b)) => a == b,
            _ => self.logical.is_some() && self.logical.as_ref() == logical,
        }
    }
}

/// One active modal layer present when a held key went down.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PressModal {
    #[doc(hidden)] pub path: String,
    /// Host container path for a scoped modal that did not contain focus at press time.
    blocked_host: Option<String>,
    /// Whole-window modal, or scoped modal that already contained focus at press time.
    confined: bool,
}

/// A non-IME key currently held down, paired with the focus path and modal scope at key-down.
#[derive(Clone, Debug, PartialEq)]
struct HeldKey {
    #[doc(hidden)] pub key: KeyId,
    #[doc(hidden)] pub focus: Option<String>,
    modals: Vec<PressModal>,
}

#[derive(Default)]
#[doc(hidden)] pub struct KeyReleases {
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
    /// Records a non-modifier key press with no enclosing modal layers.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn down(
        &mut self,
        composing: bool,
        ime_consumed: bool,
        repeat: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
        focus: impl FnOnce() -> Option<String>,
    ) {
        self.down_with_modals(
            composing,
            ime_consumed,
            repeat,
            physical,
            logical,
            focus,
            Vec::new,
        );
    }

    /// Records a non-modifier key press; `focus` and `modals` capture its press-time origin.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn down_with_modals(
        &mut self,
        composing: bool,
        ime_consumed: bool,
        repeat: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
        focus: impl FnOnce() -> Option<String>,
        modals: impl FnOnce() -> Vec<PressModal>,
    ) {
        if ime_consumed {
            self.held.retain(|h| !h.key.matches(physical, logical));
            self.ime_unkeyed = false;
            if let Some(existing) = self
                .ime_keys
                .iter_mut()
                .find(|k| k.matches(physical, logical))
            {
                if existing.physical.is_none() {
                    existing.physical = physical;
                }
                if existing.logical.is_none() {
                    existing.logical = logical.cloned();
                }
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
            let modals = modals();
            if let Some(existing) = self
                .held
                .iter_mut()
                .find(|h| h.key.matches(physical, logical))
            {
                if existing.key.physical.is_none() {
                    existing.key.physical = physical;
                }
                existing.key.logical = logical.cloned();
                existing.focus = focus;
                existing.modals = modals;
            } else {
                self.held.push(HeldKey {
                    key: KeyId::new(physical, logical),
                    focus,
                    modals,
                });
            }
        }
    }

    /// The input method took a key without a tracked key-down: its release comes back up unheard.
    #[doc(hidden)] pub fn ime_took_key(&mut self) {
        if self.ime_keys.is_empty() {
            self.ime_unkeyed = true;
        }
    }

    /// The input method turned off or finished programmatically: no key release belongs to it
    /// anymore, while unrelated held non-IME keys keep their press focus.
    #[doc(hidden)] pub fn clear_ime_eat(&mut self) {
        self.ime_keys.clear();
        self.ime_unkeyed = false;
    }

    /// A key came up without going through [`RuntimeCore::route_key_up`] (no logical fallback,
    /// or consumed earlier by a physical input handler).
    #[doc(hidden)] pub fn release_unrouted(
        &mut self,
        composing: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) {
        if let Some(i) = self
            .ime_keys
            .iter()
            .rposition(|k| k.matches(physical, logical))
        {
            self.ime_keys.remove(i);
            return;
        }
        if let Some(i) = self
            .held
            .iter()
            .rposition(|h| h.key.matches(physical, logical))
        {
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
    #[doc(hidden)] pub fn eat(
        &mut self,
        composing: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) -> bool {
        if let Some(i) = self
            .ime_keys
            .iter()
            .rposition(|k| k.matches(physical, logical))
        {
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn route(
        &mut self,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) -> Option<String> {
        self.route_origin(physical, logical)
            .and_then(|(focus, _)| focus)
    }

    /// Removes the matching held key and returns its press-time focus path and active modal layers.
    #[doc(hidden)] pub fn route_origin(
        &mut self,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
    ) -> Option<(Option<String>, Vec<PressModal>)> {
        let i = self
            .held
            .iter()
            .rposition(|h| h.key.matches(physical, logical))?;
        let entry = self.held.remove(i);
        Some((entry.focus, entry.modals))
    }

    /// The window gets no more keys: nothing is held, and the input method takes nothing.
    #[doc(hidden)] pub fn lost(&mut self) {
        *self = Self::default();
    }

    #[inline]
    #[doc(hidden)] pub fn has_held(&self) -> bool {
        !self.held.is_empty() || !self.ime_keys.is_empty() || self.ime_unkeyed
    }
}

impl RuntimeCore {
    /// Records whether the paired `RuntimeHooks` owns an `on_key_up_capture` callback.
    #[inline]
    #[doc(hidden)] pub fn set_has_on_key_up_capture(&mut self, on: bool) {
        self.kbd.has_on_key_up_capture = on;
    }

    /// A key came up, for `App::on_key_up_capture` and [`El::on_key_up`] handlers: true when one
    /// is there to hear it, and a frame is needed. A host with physical keys passes the release's
    /// logical key to `physical_then` instead, so the focused `on_physical_input` hears it first.
    #[doc(hidden)] pub fn key_up(&mut self, app: &mut dyn AppDriver, ev: KeyEvent) -> bool {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys {
            return false;
        }
        if !self.wants_key_up() && !app.has_on_key_up_capture() {
            return false;
        }
        if self.frame.queue.is_empty()
            && !self.commit.dirty
            && self.eat_ime_key_up(app, None, &ev.key)
        {
            return false;
        }
        self.frame.queue.push(Action::KeyUp(ev));
        true
    }

    /// Some element, app capture hook, or focused shared popup may hear key releases, so a host
    /// maps them to logical keys.
    #[doc(hidden)] pub fn wants_key_up(&self) -> bool {
        self.tree.has_key_up
            || self.kbd.has_on_key_up_capture
            || self.kbd.armed_space.is_held()
            || !self.frame.queue.is_empty()
            || self.commit.dirty
            || self.shared_popup_owns_focus()
    }

    /// Records a key press for [`Self::route_key_up`]: whether it belongs to an open IME
    /// composition, or which focused element and modal scope should still hear its release.
    #[doc(hidden)] pub fn note_key_down(
        &mut self,
        app: &mut dyn AppDriver,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
        repeat: bool,
    ) {
        let composing = self.composing(app);
        self.note_key_down_with_composing(composing, physical, logical, repeat);
    }

    /// Like [`Self::note_key_down`], reusing a caller-supplied composition state so an exclusive
    /// text-edit burst does not re-invoke the focused field's `on_edit` accessor.
    #[doc(hidden)]
    pub fn note_key_down_with_composing(
        &mut self,
        composing: bool,
        physical: Option<PhysicalKeyCode>,
        logical: Option<&crate::Key>,
        repeat: bool,
    ) {
        let ime_consumed = composing && logical.is_none_or(is_ime_key);
        let focused = (!ime_consumed && !repeat && logical.is_some())
            .then(|| self.kbd.focus.path().and_then(|p| self.live_index(p)))
            .flatten();
        let tree = &self.tree;
        let kbd = &mut self.kbd;
        let focus = &kbd.focus;
        let modal_scope = &kbd.modal_scope;
        kbd.key_releases.down_with_modals(
            composing,
            ime_consumed,
            repeat,
            physical,
            logical,
            || focus.owned(),
            || {
                modal_scope.as_ref().map_or_else(Vec::new, |scope| {
                    scope
                        .layers
                        .iter()
                        .filter_map(|l| {
                            let path = tree.get_node(l.index)?.path.clone();
                            let confined = l.host.is_none()
                                || focused.is_some_and(|f| l.own.get(f).copied().unwrap_or(false));
                            let blocked_host = (!confined)
                                .then(|| {
                                    l.host
                                        .and_then(|h| tree.get_node(h).map(|n| n.path.to_string()))
                                })
                                .flatten();
                            Some(PressModal {
                                path: path.to_string(),
                                blocked_host,
                                confined,
                            })
                        })
                        .collect()
                })
            },
        );
    }

    /// Whether node `i` is outside `El::inert` and was not blocked by any modal layer already
    /// active when the held key went down.
    fn allowed_at_press(&self, i: usize, press_modals: &[PressModal]) -> bool {
        if self.tree.get_node(i).is_none_or(|n| n.inert()) {
            return false;
        }
        if self.modal_member(i) {
            return true;
        }
        let Some(scope) = self.kbd.modal_scope.as_ref() else {
            return true;
        };
        press_modals.iter().all(|pm| {
            let layer = scope.layers.iter().find(|l| {
                self.tree
                    .get_node(l.index)
                    .is_some_and(|n| n.path == pm.path)
            });
            let in_subtree = |root: usize| self.node_holds(root, i);
            if pm.confined {
                if let Some(l) = layer {
                    l.own.get(i).copied().unwrap_or(false)
                } else if let Some(m) = self.live_index(&pm.path) {
                    // Underlying modal shadowed by a newer stacked modal: remain inside `m`.
                    self.tree.node(m)
                        .handlers
                        .get()
                        .is_some_and(|h| h.modal.is_some())
                        && in_subtree(m)
                } else {
                    false
                }
            } else if let Some(l) = layer {
                !l.host_nodes
                    .as_ref()
                    .is_some_and(|hn| hn.get(i).copied().unwrap_or(false))
            } else if let Some(m) = self.live_index(&pm.path)
                && self.tree.node(m)
                    .handlers
                    .get()
                    .is_some_and(|h| h.modal.is_some())
                && let Some(h) = pm.blocked_host.as_deref().and_then(|p| self.live_index(p))
            {
                !in_subtree(h) || in_subtree(m)
            } else {
                true
            }
        })
    }

    /// Suppresses key releases that belong to an IME composition (keys consumed during preedit,
    /// or the unheld release of a platform-swallowed composition/commit key).
    #[doc(hidden)] pub fn eat_ime_key_up(
        &mut self,
        app: &mut dyn AppDriver,
        physical: Option<PhysicalKeyCode>,
        logical: &crate::Key,
    ) -> bool {
        let composing = self.composing(app);
        self.kbd
            .key_releases
            .eat(composing, physical, Some(logical))
    }

    /// A key release goes to `App::on_key_up_capture` (regardless of modal scope), then to the
    /// focused element and up through its ancestors, else to every element with a handler
    /// (deepest first), inside the open modal if there is one. If focus moved or a modal opened
    /// since the key went down, the element that had focus on the press (and its ancestors inside
    /// its press-time modal scope) hears the release first; an unfocused key pressed before a
    /// modal opened falls back to outer pre-modal handlers after the modal declines.
    #[doc(hidden)] pub fn route_key_up(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys {
            return false;
        }
        if self.eat_ime_key_up(app, tx.physical_key, &ev.key) {
            return false;
        }
        self.refresh_tx_focus(tx);
        let (pressed_path, press_modals) = match self
            .kbd
            .key_releases
            .route_origin(tx.physical_key, Some(&ev.key))
        {
            Some((focus, modals)) => (focus, Some(modals)),
            None => (None, None),
        };
        let mounted_focused = self.kbd.focus.path().and_then(|p| self.live_index(p));
        let virtual_focus_host = mounted_focused
            .is_none()
            .then(|| self.active_virtual_focus_host())
            .flatten();
        let has_virtual_focus = mounted_focused.is_none() && self.active_virtual_focus().is_some();
        let pressed = pressed_path.as_deref().and_then(|p| {
            self.live_index(p)
                .or_else(|| {
                    virtual_focus_host
                        .filter(|_| self.active_virtual_focus().is_some_and(|vf| vf.path == p))
                })
                .or_else(|| {
                    let modals = press_modals
                        .as_deref()
                        .filter(|_| self.kbd.modal_scope.is_some())?;
                    std::iter::successors(p.rsplit_once('/').map(|(h, _)| h), |s| {
                        s.rsplit_once('/').map(|(h, _)| h)
                    })
                    .find_map(|anc| {
                        self.live_index(anc)
                            .filter(|&i| self.allowed_at_press(i, modals))
                    })
                })
        });
        let focused = mounted_focused.or(virtual_focus_host);
        let secure = [pressed, focused].into_iter().flatten().any(|i| {
            self.tree.node(i)
                .input
                .as_ref()
                .is_some_and(|input| input.edit.is_secure())
        }) || self.virtual_focus_is_secure();
        let is_space_release = self.kbd.armed_space.matches_release(&ev.key, tx.physical_key);
        if app.has_on_key_up_capture()
            && !app.playground_typing()
            && Tx::took(app.on_key_up_capture(ev, tx), tx)
        {
            if is_space_release {
                self.disarm_space_after_key_up(app, tx);
            }
            if secure {
                log_event!(self, "key-up [redacted]")
            } else {
                log_event!(self, "key-up {:?}", ev.key)
            }
            return true;
        }
        let active_layer = self.active_key_layer();
        let layer_scope = active_layer.filter(|&l| self.focus_inside_layer(l));
        if let Some(l) = active_layer
            && layer_scope.is_none()
            && self.take_key_layer_up(app, l, ev, tx, secure)
        {
            if is_space_release {
                self.disarm_space_after_key_up(app, tx);
            }
            return true;
        }
        let mut chain = Vec::new();
        for i in focus::ancestor_indices(&self.tree, pressed) {
            let allowed = match press_modals.as_deref() {
                Some(modals) => self.allowed_at_press(i, modals),
                None => self.allowed(i),
            };
            if !allowed || layer_scope.is_some_and(|l| !self.node_inside_layer(i, l)) {
                break;
            }
            if !chain.contains(&i) {
                chain.push(i);
            }
        }
        for i in focus::ancestor_indices(&self.tree, focused) {
            if !self.allowed(i) || layer_scope.is_some_and(|l| !self.node_inside_layer(i, l)) {
                break;
            }
            if !chain.contains(&i) {
                chain.push(i);
            }
        }
        // Nothing is focused, or focus rests on the open modal itself (where it lands on open):
        // every element that hears releases is offered this one, the deepest first, confined to
        // the modal, not only a handler on the root.
        let at_rest = !has_virtual_focus
            && (chain.is_empty()
                || (mounted_focused.is_some_and(|f| self.is_active_modal(f))
                    && pressed.is_none_or(|p| Some(p) == mounted_focused)));
        if at_rest {
            let prefix_len = chain.len();
            let push_if = |chain: &mut Vec<usize>, i: usize| {
                if !chain[..prefix_len].contains(&i)
                    && self.allowed(i)
                    && layer_scope.is_none_or(|l| self.node_inside_layer(i, l))
                    && self.tree.node(i).focus.key_up.is_some()
                {
                    chain.push(i);
                }
            };
            match self.tree.fresh_input_indices() {
                Some(indices) => {
                    for &i in indices.key_up_nodes.iter().rev() {
                        push_if(&mut chain, i);
                    }
                }
                None => {
                    for (i, _) in self.tree.walk_nodes_rev() {
                        push_if(&mut chain, i);
                    }
                }
            }
        } else if pressed.is_some() && focused.is_some() && pressed != focused {
            // Keep shared ancestors (such as the root) after both focused elements.
            let shared: Vec<usize> = focus::ancestor_indices(&self.tree, focused).collect();
            rune_core::sort::sort_by_u64_key_stable(&mut chain, |i| {
                shared.iter().position(|s| s == i).map_or(0, |p| p + 1) as u64
            });
        }
        // An unfocused key pressed before a modal opened falls back to outer pre-modal handlers
        // after the active modal scope declines.
        if pressed_path.is_none()
            && let Some(modals) = press_modals.as_deref()
            && self.kbd.modal_scope.is_some()
        {
            let prefix_len = chain.len();
            let push_if = |chain: &mut Vec<usize>, i: usize| {
                if !chain[..prefix_len].contains(&i)
                    && !self.allowed(i)
                    && self.allowed_at_press(i, modals)
                    && layer_scope.is_none_or(|l| self.node_inside_layer(i, l))
                    && self.tree.node(i).focus.key_up.is_some()
                {
                    chain.push(i);
                }
            };
            match self.tree.fresh_input_indices() {
                Some(indices) => {
                    for &i in indices.key_up_nodes.iter().rev() {
                        push_if(&mut chain, i);
                    }
                }
                None => {
                    for (i, _) in self.tree.walk_nodes_rev() {
                        push_if(&mut chain, i);
                    }
                }
            }
        }
        for i in chain {
            if let Some(f) = self.tree.node(i).focus.key_up.clone()
                && Tx::took(f(app.states(), ev, tx), tx)
            {
                if self.is_node_local_only(i) {
                    tx.local_only = true;
                }
                if is_space_release {
                    self.disarm_space_after_key_up(app, tx);
                }
                if secure {
                    log_event!(self, "key-up [redacted]")
                } else {
                    log_event!(self, "key-up {:?}", ev.key)
                }
                return true;
            }
        }
        if is_space_release && self.kbd.armed_space.is_held() {
            return self.release_armed_space(app, tx, secure, ev);
        }
        layer_scope.is_some_and(|l| self.take_key_layer_up(app, l, ev, tx, secure))
    }

    fn disarm_space_after_key_up(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) {
        if !self.kbd.armed_space.is_held() {
            return;
        }
        let prev = crate::el::take_chain_flags(tx);
        let (ran, node_local) = self.disarm_space_in_tx(app, tx);
        if ran {
            if node_local {
                tx.local_only = true;
            }
            crate::el::merge_chain_flags(tx, prev);
        } else {
            crate::el::handlers::restore_chain_flags(tx, prev);
        }
    }

    fn release_armed_space(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        secure: bool,
        ev: &KeyEvent,
    ) -> bool {
        let focus_machine::ArmedSpace::Held {
            key,
            node,
            path,
            link_index,
            on_pressing_change,
            delivered,
            long_press_due,
            space_release,
        } = std::mem::take(&mut self.kbd.armed_space)
        else {
            return false;
        };
        self.pointer.hover_dirty = true;
        tx.by_keys = true;
        let is_space_release = key == focus_machine::ArmedKey::Space && space_release;
        let target = self.focused_index().filter(|&i| {
            self.armed_space_matches_mounted(node, path.as_deref(), i)
                && self.focused_link_index_on(i) == link_index
                && self.tree.node(i).input.is_none()
                && self.allowed(i)
                && self.can_focus(i)
                && !self.node_disabled(i)
                && !self.subtree_exiting(i)
                && ((is_space_release && self.space_activates_on_release(i))
                    || long_press_due.is_some())
        });
        let virtual_target = (target.is_none() && link_index.is_none() && is_space_release && long_press_due.is_none())
            .then(|| {
                let vl = self.reachable_virtual_focus_host()?;
                let vf = self.active_virtual_focus()?;
                if !self.armed_space_matches_virtual(node, path.as_deref(), vf)
                    || vf.aria_disabled
                    || self.node_disabled(vl)
                    || !self.virtual_space_activates_on_release(vf)
                {
                    return None;
                }
                Some((vl, vf.clone()))
            })
            .flatten();
        let pressing_cb = delivered
            .then(|| {
                target
                    .and_then(|i| {
                        self.tree.node(i)
                            .handlers
                            .get()
                            .and_then(|h| h.on_pressing_change.clone())
                            .map(|f| (f, self.is_node_local_only(i)))
                    })
                    .or_else(|| {
                        let (vl, vf) = virtual_target.as_ref()?;
                        let host_local = self.is_node_local_only(*vl);
                        vf.on_pressing_change
                            .as_ref()
                            .map(|(f, l)| (f.clone(), l.unwrap_or(host_local)))
                    })
                    .or(on_pressing_change)
            })
            .flatten();
        let saved = pressing_cb.map(|(f, node_local)| {
            tx.with_physical_key(None, |tx| f(app.states(), false, tx));
            if node_local {
                tx.local_only = true;
            }
            if tx.live_only {
                tx.strip_live_only_motion();
            }
            crate::el::take_chain_flags(tx)
        });
        let mut press_ran = false;
        if let Some(i) = target {
            if self.link_key(app, i, tx) {
                if self.is_node_local_only(i) {
                    tx.local_only = true;
                }
                press_ran = true;
            } else if !(long_press_due.is_some() && self.node_press_disabled(i))
                && let Some(f) = self.tree.node(i).handlers.on_press.clone()
            {
                f(app.states(), tx);
                if self.is_node_local_only(i) {
                    tx.local_only = true;
                }
                press_ran = true;
            }
        } else if let Some((vl, vf)) = virtual_target
            && !(vf.press_disabled || self.node_press_disabled(vl))
            && let Some(f) = vf.on_press
        {
            f(app.states(), tx);
            if vf.local_only.unwrap_or_else(|| self.is_node_local_only(vl)) {
                tx.local_only = true;
            }
            press_ran = true;
        }
        if let Some(prev) = saved {
            if press_ran {
                crate::el::merge_chain_flags(tx, prev);
            } else {
                crate::el::handlers::restore_chain_flags(tx, prev);
            }
        }
        let ran = saved.is_some() || press_ran;
        if ran {
            if secure {
                log_event!(self, "key-up [redacted]");
            } else {
                log_event!(self, "key-up {:?}", ev.key);
            }
        }
        ran
    }
}
