//! Keymap stroke matching, multi-keystroke buffering/replay, and focus-bubbling action dispatch.

use crate::input::keymap::{ActionScope, StrokeRef, types_character};

use super::*;

impl RuntimeCore {
    /// Dispatches action `id` bubbling innermost-to-root along the active focus chain.
    /// Returns `true` if a handler consumed the action.
    pub(in crate::runtime) fn dispatch_keymap_action(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
        layer_scope: Option<usize>,
    ) -> bool {
        self.dispatch_keymap_action_for_scope(app, id, one, layer_scope, ActionScope::FocusLocal)
    }

    fn dispatch_keymap_action_for_scope(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
        layer_scope: Option<usize>,
        scope: ActionScope,
    ) -> bool {
        if id.is_empty() || !self.kbd.keymap.tree_has_keymap {
            return false;
        }
        let chain = self.keymap_chain_for_scope(layer_scope, scope);
        self.dispatch_keymap_action_in_chain(app, id, one, &chain)
    }

    fn dispatch_keymap_action_in_chain(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
        chain: &[usize],
    ) -> bool {
        let handlers: Vec<(usize, crate::el::ActionFn)> = chain
            .iter()
            .copied()
            .filter(|&j| !self.node_disabled(j))
            .filter_map(|j| {
                let f = self.tree.nodes
                    .get(j)?
                    .handlers
                    .get()?
                    .keymap
                    .as_deref()?
                    .handler_for(id)?
                    .clone();
                Some((j, f))
            })
            .collect();
        for (j, f) in handlers {
            let mut sub = Tx {
                key_repeat: one.key_repeat,
                key_inferred: one.key_inferred,
                key_fallback: one.key_fallback,
                key_rtl: self.tree.nodes.get(j).is_some_and(|n| n.flow() == crate::el::Flow::Rtl),
                by_keys: one.by_keys,
                mods: one.mods,
                key_modifier_state: one.key_modifier_state,
                physical_key: one.physical_key,
                key_base: one.key_base,
                input_time: one.input_time,
                clock: one.clock,
                ..self.transaction(app)
            };
            if Tx::took(f(app.states(), &mut sub), &mut sub) {
                if self.is_node_local_only(j) {
                    sub.local_only = true;
                }
                fold_handler_tx(one, sub, true);
                return true;
            }
        }
        false
    }

    /// Synchronous entry point for `Runtime::dispatch_action`.
    pub(crate) fn dispatch_action_now(&mut self, app: &mut dyn AppDriver, id: &str) -> bool {
        if id.is_empty() || !self.kbd.keymap.tree_has_keymap {
            return false;
        }
        let (mut one, stall) = self.begin_update(app);
        let layer_scope = self.active_layer_scope();
        let handled = if self.panic_recovery_enabled() {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.dispatch_keymap_action(app, id, &mut one, layer_scope)
            })) {
                Ok(took) => took,
                Err(payload) => {
                    drop(one);
                    stall.end_named("dispatch_action");
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    return false;
                }
            }
        } else {
            self.dispatch_keymap_action(app, id, &mut one, layer_scope)
        };
        self.finish_update(app, stall, one, handled, false);
        handled
    }

    /// Runs a queued `Action::DispatchAction(id)`.
    pub(in crate::runtime) fn run_dispatch_action(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
    ) -> bool {
        let layer_scope = self.active_layer_scope();
        self.dispatch_keymap_action(app, id, one, layer_scope)
    }

    fn try_dispatch_exact_candidates_in_scope(
        &mut self,
        app: &mut dyn AppDriver,
        candidates: &[Option<String>],
        one: &mut Tx,
        layer_scope: Option<usize>,
        scope: ActionScope,
    ) -> ExactResult {
        for candidate in candidates {
            let Some(id) = candidate.as_deref() else {
                return ExactResult::Unbound;
            };
            if self.dispatch_keymap_action_for_scope(app, id, one, layer_scope, scope) {
                return ExactResult::Handled;
            }
        }
        ExactResult::NotHandled
    }

    /// Replays a single buffered key through `route_key_after_keymap` with its original metadata.
    fn replay_one_buffered(
        &mut self,
        app: &mut dyn AppDriver,
        bk: &BufferedKey,
        one: &mut Tx,
        first: &mut bool,
    ) -> input::KeyOutcome {
        let mut sub = Tx {
            physical_key: bk.physical_key,
            key_base: bk.key_base,
            key_modifier_state: bk.key_modifier_state,
            key_fallback: bk.key_fallback,
            key_repeat: false,
            by_keys: true,
            clock: one.clock,
            ..self.transaction(app)
        };
        let active_layer = self.active_key_layer();
        let layer_scope = active_layer.filter(|&l| self.focus_inside_layer(l));
        let shown = self.kbd.focus.keyboard() || self.kbd.focus.hovered();
        let app_first = self.kbd.focus.path().is_none();
        let prev_visual = sub.replace_input_visual(self.focused_input_visual_for(None));
        let outcome = self.route_key_after_keymap(app, &bk.ev, false, &mut sub, layer_scope, shown, app_first);
        sub.replace_input_visual(prev_visual);
        if outcome.consumed() {
            fold_handler_tx(one, sub, *first);
            *first = false;
        }
        outcome
    }

    /// Flushes buffered prefix keys after timeout or mismatch: tries exact match for
    /// `&keys[..exact_len]` first when present, then replays remaining buffered keys skipping
    /// the keymap engine.
    fn flush_buffered_keys(
        &mut self,
        app: &mut dyn AppDriver,
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
        scope: ActionScope,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        let mut outcome = input::KeyOutcome::Ignored;
        let mut first = true;
        let mut replay_from = 0usize;
        if let Some(n) = exact_len.filter(|&n| n >= 1 && n <= keys.len())
            && let Some(keymap) = self.kbd.keymap.keymap.clone()
        {
            let layer_scope = self.active_layer_scope();
            let chain = self.keymap_chain_for_scope(layer_scope, scope);
            let (resolved, layers) = self.resolve_chain_contexts(&chain);
            let layer_refs: Vec<&KeyContext> = layers.iter().collect();
            let key_platform = Some(self.kbd.key_platform);
            let strokes: Vec<StrokeRef<'_>> = keys[..n]
                .iter()
                .map(|k| StrokeRef {
                    ev: &k.ev,
                    key_base: k.key_base,
                    physical_key: k.physical_key,
                    key_modifier_state: k.key_modifier_state,
                    key_platform,
                })
                .collect();
            let m = keymap.match_strokes_scoped(&strokes, &resolved, &layer_refs, scope, |_| false);
            if matches!(
                self.try_dispatch_exact_candidates_in_scope(app, &m.exact, one, layer_scope, scope),
                ExactResult::Handled
            ) {
                outcome = input::KeyOutcome::Handled;
                first = false;
                replay_from = n;
            }
        }
        for bk in &keys[replay_from..] {
            let sub = self.replay_one_buffered(app, bk, one, &mut first);
            outcome = merge_key_outcome(outcome, sub);
        }
        outcome
    }

    /// Routes the triggering key `ev` on an isolated sub-`Tx` after prefix keys were flushed so
    /// a declined/ignored trailing key cannot erase `live_only` / `local_only` flags from the
    /// already-handled prefix replay.
    fn route_current_after_replay(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        first: &mut bool,
        try_keymap: bool,
    ) -> input::KeyOutcome {
        let mut sub = Tx {
            physical_key: one.physical_key,
            key_base: one.key_base,
            key_modifier_state: one.key_modifier_state,
            key_fallback: one.key_fallback,
            key_repeat: repeat,
            by_keys: true,
            mods: one.mods,
            input_time: one.input_time,
            clock: one.clock,
            ..self.transaction(app)
        };
        let fresh_layer = self.active_layer_scope();
        let prev_visual = sub.replace_input_visual(self.focused_input_visual_for(None));
        let outcome = if try_keymap
            && let Some(o) = self.route_keymap_idle(app, ev, repeat, &mut sub, fresh_layer)
        {
            o
        } else {
            let fresh_shown = self.kbd.focus.keyboard() || self.kbd.focus.hovered();
            let fresh_app_first = self.kbd.focus.path().is_none();
            let allow_fallback = try_keymap && !self.composing(app) && !app.playground_typing();
            self.route_key_after_keymap_with_fallback(
                app, ev, repeat, &mut sub, fresh_layer, fresh_shown, fresh_app_first, allow_fallback,
            )
        };
        sub.replace_input_visual(prev_visual);
        if outcome.consumed() {
            fold_handler_tx(one, sub, *first);
            *first = false;
        }
        outcome
    }

    /// Runs a queued `Action::Keymap` (timeout replay or `Tx::dispatch_action`).
    pub(in crate::runtime) fn run_keymap_action(
        &mut self,
        app: &mut dyn AppDriver,
        act: KeymapAction,
        one: &mut Tx,
    ) -> bool {
        match act {
            KeymapAction::Replay { keys, exact_len, scope } => {
                self.run_keymap_replay(app, keys, exact_len, scope, one)
            }
            KeymapAction::Dispatch(id) => self.run_dispatch_action(app, &id, one),
        }
    }

    /// Runs a queued `Action::Keymap(KeymapAction::Replay)` emitted when a pending chord timed out.
    pub(in crate::runtime) fn run_keymap_replay(
        &mut self,
        app: &mut dyn AppDriver,
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
        scope: ActionScope,
        one: &mut Tx,
    ) -> bool {
        let outcome = self.flush_buffered_keys(app, keys, exact_len, scope, one);
        outcome.commits()
    }

    /// Attempts to match `ev` against the active [`Keymap`] while idle in `scope`.
    fn route_keymap_idle_in_scope(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        scope: ActionScope,
    ) -> Option<input::KeyOutcome> {
        let keymap = self.kbd.keymap.keymap.clone()?;
        if keymap.is_empty()
            || (scope == ActionScope::WindowFallback && !keymap.has_window_fallback())
        {
            return None;
        }
        let chain = self.keymap_chain_for_scope(layer_scope, scope);
        let (resolved, layers) = self.resolve_chain_contexts(&chain);
        let layer_refs: Vec<&KeyContext> = layers.iter().collect();
        let cur = StrokeRef::from_tx(ev, one);
        let suppress_typing = scope == ActionScope::WindowFallback && self.text_focused();
        let m = keymap.match_strokes_scoped(&[cur], &resolved, &layer_refs, scope, |chord| {
            suppress_typing && types_character(chord)
        });
        if m.has_longer_prefix {
            if repeat {
                if matches!(
                    self.try_dispatch_exact_candidates_in_scope(app, &m.exact, one, layer_scope, scope),
                    ExactResult::Handled
                ) {
                    return Some(input::KeyOutcome::Handled);
                }
                return None;
            }
            if let Some(chord) = m.last_chord {
                let pending_scope = PendingScope {
                    focus_gen: self.kbd.focus_gen,
                    focus_path: self.kbd.focus.owned(),
                    layer_path: layer_scope.and_then(|l| self.tree.nodes.get(l)).map(|n| n.path.to_string()),
                    modal_top: self.kbd.modal_focus.top().map(str::to_owned),
                    context: resolved,
                };
                let buffered = BufferedKey {
                    ev: ev.clone(),
                    physical_key: one.physical_key,
                    key_base: one.key_base,
                    key_modifier_state: one.key_modifier_state,
                    key_fallback: one.key_fallback,
                    chord,
                };
                let has_exact_match = m.exact.first().is_some_and(Option::is_some);
                self.kbd.keymap.pending_scope = scope;
                let effects = self.kbd.keymap.machine.step(ChordEvent::Buffer {
                    key: buffered,
                    has_exact_match,
                    scope: pending_scope,
                    now: self.clock,
                    timeout_secs: keymap.timeout_secs(),
                });
                self.apply_chord_side_effects(effects);
                one.local_only = true;
                return Some(input::KeyOutcome::Local);
            }
        }
        if !m.exact.is_empty()
            && matches!(
                self.try_dispatch_exact_candidates_in_scope(app, &m.exact, one, layer_scope, scope),
                ExactResult::Handled
            )
        {
            return Some(input::KeyOutcome::Handled);
        }
        None
    }

    /// Attempts to match `ev` against focus-local bindings while idle.
    fn route_keymap_idle(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
    ) -> Option<input::KeyOutcome> {
        self.route_keymap_idle_in_scope(app, ev, repeat, one, layer_scope, ActionScope::FocusLocal)
    }

    /// Attempts to match `ev` against opt-in [`ActionScope::WindowFallback`] bindings after the
    /// focused element, active modal, text entry, and key-layer handlers declined the key.
    pub(in crate::runtime) fn route_keymap_window_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
    ) -> Option<input::KeyOutcome> {
        if !self.kbd.keymap.is_routing_active() || self.kbd.keymap.machine.is_pending() {
            return None;
        }
        self.route_keymap_idle_in_scope(
            app,
            ev,
            repeat,
            one,
            layer_scope,
            ActionScope::WindowFallback,
        )
    }

    /// Runs the keymap engine inside `route_key_inner` (after IME composition,
    /// `App::on_key_capture`, outside `El::key_layer`, and `El::on_key_preview`; before
    /// `El::on_key`, `El::on_input_key`, and `TextEdit`).
    ///
    /// Returns `Some(outcome)` when the keymap handled, buffered, cancelled, or replayed the key;
    /// `None` to continue to `route_key_after_keymap` unchanged.
    pub(in crate::runtime) fn route_keymap_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
    ) -> Option<input::KeyOutcome> {
        if !self.kbd.keymap.is_routing_active() {
            return None;
        }
        if self.kbd.keymap.machine.is_pending() {
            // Unmodified Escape cancels a pending chord sequence immediately without replay.
            if ev.key == crate::Key::Escape && ev.mods == crate::Mods::default() {
                self.cancel_pending_keymap();
                one.local_only = true;
                return Some(input::KeyOutcome::Local);
            }
            let pending_scope = self.kbd.keymap.pending_scope;
            let scope = self.current_keymap_scope_for(layer_scope, pending_scope);
            let scope_matches = self.kbd.keymap.machine.pending_scope() == Some(&scope);
            if !scope_matches {
                self.cancel_pending_keymap();
                return self.route_keymap_idle(app, ev, repeat, one, layer_scope);
            }
            // Swallow OS auto-repeat of the chord stroke just buffered so holding a prefix key
            // does not accidentally abort or advance the sequence.
            if repeat && self.kbd.keymap.machine.pending_keys().last().is_some_and(|k| k.ev == *ev) {
                one.local_only = true;
                return Some(input::KeyOutcome::Local);
            }
            let Some(keymap) = self.kbd.keymap.keymap.clone() else {
                self.cancel_pending_keymap();
                return None;
            };
            let chain = self.keymap_chain_for_scope(layer_scope, pending_scope);
            let (resolved, layers) = self.resolve_chain_contexts(&chain);
            let layer_refs: Vec<&KeyContext> = layers.iter().collect();
            let pending_snapshot: Vec<BufferedKey> = self.kbd.keymap.machine.pending_keys().to_vec();
            let key_platform = Some(self.kbd.key_platform);
            let mut strokes: Vec<StrokeRef<'_>> = Vec::with_capacity(pending_snapshot.len() + 1);
            for k in &pending_snapshot {
                strokes.push(StrokeRef {
                    ev: &k.ev,
                    key_base: k.key_base,
                    physical_key: k.physical_key,
                    key_modifier_state: k.key_modifier_state,
                    key_platform,
                });
            }
            strokes.push(StrokeRef::from_tx(ev, one));
            let m = keymap.match_strokes_scoped(
                &strokes,
                &resolved,
                &layer_refs,
                pending_scope,
                |_| false,
            );
            if m.has_longer_prefix {
                if !repeat && let Some(chord) = m.last_chord {
                    let buffered = BufferedKey {
                        ev: ev.clone(),
                        physical_key: one.physical_key,
                        key_base: one.key_base,
                        key_modifier_state: one.key_modifier_state,
                        key_fallback: one.key_fallback,
                        chord,
                    };
                    let has_exact_match = m.exact.first().is_some_and(Option::is_some);
                    self.kbd.keymap.pending_scope = pending_scope;
                    let effects = self.kbd.keymap.machine.step(ChordEvent::Buffer {
                        key: buffered,
                        has_exact_match,
                        scope,
                        now: self.clock,
                        timeout_secs: keymap.timeout_secs(),
                    });
                    self.apply_chord_side_effects(effects);
                }
                one.local_only = true;
                return Some(input::KeyOutcome::Local);
            }
            if !m.exact.is_empty() {
                let effects = self.kbd.keymap.machine.step(ChordEvent::Completed);
                self.apply_chord_side_effects(effects);
                if matches!(
                    self.try_dispatch_exact_candidates_in_scope(
                        app,
                        &m.exact,
                        one,
                        layer_scope,
                        pending_scope,
                    ),
                    ExactResult::Handled
                ) {
                    return Some(input::KeyOutcome::Handled);
                }
                // Sequence matched a binding with no consuming handler (or an explicit unbind):
                // replay buffered prefix keys and route the current key past the keymap so no
                // keystroke is dropped.
                let mut outcome = input::KeyOutcome::Ignored;
                let mut first = true;
                for bk in &pending_snapshot {
                    outcome = merge_key_outcome(outcome, self.replay_one_buffered(app, bk, one, &mut first));
                }
                let cur_outcome = self.route_current_after_replay(app, ev, repeat, one, &mut first, false);
                return Some(merge_key_outcome(outcome, cur_outcome));
            }
            // Mismatch: flush buffered prefix (exact match if one existed, else replay skipping
            // keymap), then evaluate the mismatched key fresh against the current scope.
            let effects = self.kbd.keymap.machine.step(ChordEvent::Mismatch { scope_matches: true });
            let mut outcome = input::KeyOutcome::Ignored;
            if let Some((keys, exact_len)) = self.apply_chord_side_effects(effects) {
                outcome = self.flush_buffered_keys(app, keys, exact_len, pending_scope, one);
            }
            let mut first = !outcome.consumed();
            let cur_outcome = self.route_current_after_replay(app, ev, repeat, one, &mut first, true);
            return Some(merge_key_outcome(outcome, cur_outcome));
        }
        self.route_keymap_idle(app, ev, repeat, one, layer_scope)
    }
}
