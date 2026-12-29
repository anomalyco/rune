//! Keymap stroke matching, multi-keystroke buffering/replay, and focus-bubbling action dispatch.

use crate::input::keymap::{ActionScope, StrokeMatch, StrokeRef, types_character};

use super::*;

fn already_tried(tried: Option<&TriedKeymapHandlers>, node_id: NodeId, id: &str) -> bool {
    tried.is_some_and(|t| t.iter().any(|(tid, aid)| *tid == node_id && aid.as_str() == id))
}

impl RuntimeCore {
    /// Dispatches action `id` bubbling innermost-to-root along the active focus chain.
    /// Returns `true` if a handler consumed the action.
    #[doc(hidden)] pub fn dispatch_keymap_action(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
        layer_scope: Option<usize>,
    ) -> bool {
        self.dispatch_keymap_action_for_scope(
            app,
            id,
            one,
            layer_scope,
            ActionScope::FocusLocal,
            None,
        )
    }

    fn dispatch_keymap_action_for_scope(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
        layer_scope: Option<usize>,
        scope: ActionScope,
        tried: Option<&mut TriedKeymapHandlers>,
    ) -> bool {
        if id.is_empty() || (!self.kbd.keymap.tree_has_keymap && !self.has_virtual_keymap()) {
            return false;
        }
        let chain = self.take_keymap_chain(layer_scope, scope);
        let handled = self.dispatch_keymap_action_in_chain(app, id, one, &chain, tried);
        self.return_keymap_chain(chain);
        handled
    }

    #[inline(never)]
    fn invoke_keymap_handler(
        &self,
        app: &mut dyn AppDriver,
        one: &mut Tx,
        f: &crate::el::ActionFn,
        key_rtl: bool,
        local_only: bool,
    ) -> bool {
        let mut sub = self.transaction(app);
        sub.key_repeat = one.key_repeat;
        sub.key_inferred = one.key_inferred;
        sub.key_fallback = one.key_fallback;
        sub.key_rtl = key_rtl;
        sub.by_keys = one.by_keys;
        sub.mods = one.mods;
        sub.key_modifier_state = one.key_modifier_state;
        sub.physical_key = one.physical_key;
        sub.key_base = one.key_base;
        sub.input_time = one.input_time;
        sub.clock = one.clock;
        if !Tx::took(f(app.states(), &mut sub), &mut sub) {
            return false;
        }
        if local_only {
            sub.local_only = true;
        }
        fold_handler_tx(one, sub, true);
        true
    }

    #[inline(never)]
    fn dispatch_keymap_action_in_chain(
        &self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
        chain: &[usize],
        mut tried: Option<&mut TriedKeymapHandlers>,
    ) -> bool {
        if let Some((vl, entries)) = self.virtual_keymaps_for_chain(chain)
            && !self.node_disabled(vl)
        {
            let host_local = self.is_node_local_only(vl);
            for (idx, e) in entries.iter().enumerate() {
                if e.aria_disabled {
                    continue;
                }
                let Some(f) = e.spec.handler_for(id) else {
                    continue;
                };
                let node_id = self.virtual_keymap_node_id(&e.path, idx);
                if already_tried(tried.as_deref(), node_id, id) {
                    continue;
                }
                if self.invoke_keymap_handler(
                    app,
                    one,
                    f,
                    e.flow == crate::el::Flow::Rtl,
                    e.local_only.unwrap_or(host_local),
                ) {
                    return true;
                }
                if let Some(t) = tried.as_deref_mut() {
                    t.push((node_id, id.to_owned()));
                }
            }
        }
        for &j in chain {
            if self.node_disabled(j) {
                continue;
            }
            let Some(node) = self.tree.get_node(j) else {
                continue;
            };
            let Some(f) = node
                .handlers
                .get()
                .and_then(|h| h.keymap.as_deref())
                .and_then(|k| k.handler_for(id))
            else {
                continue;
            };
            let node_id = node.id;
            if already_tried(tried.as_deref(), node_id, id) {
                continue;
            }
            if self.invoke_keymap_handler(
                app,
                one,
                f,
                node.flow() == crate::el::Flow::Rtl,
                self.is_node_local_only(j),
            ) {
                return true;
            }
            if let Some(t) = tried.as_deref_mut() {
                t.push((node_id, id.to_owned()));
            }
        }
        false
    }

    /// Synchronous entry point for `Runtime::dispatch_action`.
    #[doc(hidden)] pub fn dispatch_action_now(&mut self, app: &mut dyn AppDriver, id: &str) -> bool {
        if id.is_empty() || (!self.kbd.keymap.tree_has_keymap && !self.has_virtual_keymap()) {
            return false;
        }
        let (mut one, stall) = self.begin_update(app);
        let layer_scope = self.active_layer_scope();
        let handled = if self.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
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
    #[doc(hidden)] pub fn run_dispatch_action(
        &mut self,
        app: &mut dyn AppDriver,
        id: &str,
        one: &mut Tx,
    ) -> bool {
        let layer_scope = self.active_layer_scope();
        self.dispatch_keymap_action(app, id, one, layer_scope)
    }

    #[inline(never)]
    fn match_chain_strokes(
        &self,
        keymap: &Keymap,
        chain: &[usize],
        strokes: &[StrokeRef<'_>],
        scope: ActionScope,
        suppress_typing: bool,
    ) -> (KeyContext, StrokeMatch) {
        let mut layers = ContextLayers::new();
        self.collect_chain_contexts(chain, &mut layers);
        let resolved = KeyContext::resolve(layers.as_slice().iter().copied());
        layers.reverse();
        let m = keymap.match_strokes_scoped(strokes, &resolved, layers.as_slice(), scope, |chord| {
            suppress_typing && types_character(chord)
        });
        (resolved, m)
    }

    fn try_dispatch_exact_candidates_in_chain(
        &self,
        app: &mut dyn AppDriver,
        candidates: &[Option<String>],
        one: &mut Tx,
        chain: &[usize],
        tried: &mut TriedKeymapHandlers,
    ) -> ExactResult {
        let has_handlers = self.kbd.keymap.tree_has_keymap || self.has_virtual_keymap();
        for candidate in candidates {
            let Some(id) = candidate.as_deref() else {
                return ExactResult::Unbound;
            };
            if has_handlers
                && !id.is_empty()
                && self.dispatch_keymap_action_in_chain(app, id, one, chain, Some(&mut *tried))
            {
                return ExactResult::Handled;
            }
        }
        ExactResult::NotHandled
    }

    /// Replays a single buffered key through the remaining post-keymap pipeline with its original
    /// metadata. When `from_window_fallback` is `true`, the stroke already passed through
    /// focus-local handlers before buffering, so replay resumes after
    /// `route_keymap_window_fallback` without re-invoking local handlers.
    #[inline(never)]
    fn replay_one_buffered(
        &mut self,
        app: &mut dyn AppDriver,
        bk: &BufferedKey,
        from_window_fallback: bool,
        one: &mut Tx,
        first: &mut bool,
    ) -> input::KeyOutcome {
        let mut sub = self.transaction(app);
        sub.physical_key = bk.physical_key;
        sub.key_base = bk.key_base;
        sub.key_modifier_state = bk.key_modifier_state;
        sub.key_fallback = bk.key_fallback;
        sub.key_repeat = false;
        sub.by_keys = true;
        sub.clock = one.clock;
        let app_first = self.kbd.focus.path().is_none();
        let visual_guard = crate::Tx::scope_input_visual(self.focused_input_visual_for(None));
        let outcome = if from_window_fallback {
            self.route_key_after_window_fallback(app, &bk.ev, false, &mut sub, app_first)
        } else {
            let active_layer = self.active_key_layer();
            let layer_scope = active_layer.filter(|&l| self.focus_inside_layer(l));
            let shown = self.kbd.focus.keyboard() || self.kbd.focus.hovered();
            self.route_key_after_keymap(app, &bk.ev, false, &mut sub, layer_scope, shown, app_first)
        };
        drop(visual_guard);
        if outcome.consumed() {
            fold_handler_tx(one, sub, *first);
            *first = false;
        }
        outcome
    }

    /// Flushes buffered prefix keys after timeout or mismatch: tries exact match for
    /// `&keys[..exact_len]` first when present, then replays remaining buffered keys skipping
    /// the keymap engine (and skipping already-run local handlers for a `WindowFallback` first
    /// stroke).
    #[inline(never)]
    fn flush_buffered_keys(
        &mut self,
        app: &mut dyn AppDriver,
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
        scope: ActionScope,
        first_tried: TriedKeymapHandlers,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        let mut outcome = input::KeyOutcome::Ignored;
        let mut first = true;
        let mut replay_from = 0usize;
        if let Some(n) = exact_len.filter(|&n| n >= 1 && n <= keys.len())
            && let Some(keymap) = self.kbd.keymap.keymap.clone()
        {
            let layer_scope = self.active_layer_scope();
            let chain = self.take_keymap_chain(layer_scope, scope);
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
            let (_, m) = self.match_chain_strokes(&keymap, &chain, &strokes, scope, false);
            let mut tried = if n == 1 { first_tried } else { TriedKeymapHandlers::new() };
            if matches!(
                self.try_dispatch_exact_candidates_in_chain(app, &m.exact, one, &chain, &mut tried),
                ExactResult::Handled
            ) {
                outcome = input::KeyOutcome::Handled;
                first = false;
                replay_from = n;
            }
            self.return_keymap_chain(chain);
        }
        for (idx, bk) in keys.iter().enumerate().skip(replay_from) {
            let from_fallback = scope == ActionScope::WindowFallback && idx == 0;
            let sub = self.replay_one_buffered(app, bk, from_fallback, one, &mut first);
            outcome = merge_key_outcome(outcome, sub);
        }
        outcome
    }

    /// Routes the triggering key `ev` on an isolated sub-`Tx` after prefix keys were flushed so
    /// a declined/ignored trailing key cannot erase `live_only` / `local_only` flags from the
    /// already-handled prefix replay.
    #[inline(never)]
    fn route_current_after_replay(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        first: &mut bool,
        try_keymap: bool,
    ) -> input::KeyOutcome {
        let mut sub = self.transaction(app);
        sub.physical_key = one.physical_key;
        sub.key_base = one.key_base;
        sub.key_modifier_state = one.key_modifier_state;
        sub.key_fallback = one.key_fallback;
        sub.key_repeat = repeat;
        sub.by_keys = true;
        sub.mods = one.mods;
        sub.input_time = one.input_time;
        sub.clock = one.clock;
        let fresh_layer = self.active_layer_scope();
        let visual_guard = crate::Tx::scope_input_visual(self.focused_input_visual_for(None));
        let mut tried_actions = TriedKeymapHandlers::new();
        let outcome = if try_keymap
            && let Some(o) = self.route_keymap_idle(
                app,
                ev,
                repeat,
                &mut sub,
                fresh_layer,
                &mut tried_actions,
            )
        {
            o
        } else {
            let fresh_shown = self.kbd.focus.keyboard() || self.kbd.focus.hovered();
            let fresh_app_first = self.kbd.focus.path().is_none();
            let allow_fallback = try_keymap && !self.composing(app) && !app.playground_typing();
            self.route_key_after_keymap_with_fallback(
                app,
                ev,
                repeat,
                &mut sub,
                fresh_layer,
                fresh_shown,
                fresh_app_first,
                allow_fallback,
                &mut tried_actions,
            )
        };
        drop(visual_guard);
        if outcome.consumed() {
            fold_handler_tx(one, sub, *first);
            *first = false;
        }
        outcome
    }

    /// Runs a queued `Action::Keymap` (timeout replay, `Tx::dispatch_action`, or hosted
    /// `NativeView` key forwarding).
    #[doc(hidden)] pub fn run_keymap_action(
        &mut self,
        app: &mut dyn AppDriver,
        act: KeymapAction,
        one: &mut Tx,
    ) -> bool {
        match act {
            KeymapAction::Replay { keys, exact_len, scope, first_tried } => {
                self.run_keymap_replay(app, keys, exact_len, scope, first_tried, one)
            }
            KeymapAction::Dispatch(id) => self.run_dispatch_action(app, &id, one),
            KeymapAction::HostedKey { ev, physical_key, key_base, repeat, editable } => {
                self.run_hosted_native_view_key(app, &ev, physical_key, key_base, repeat, editable, one)
            }
        }
    }

    /// Queues an unhandled `keydown` forwarded from a hosted `NativeView` so it runs strictly
    /// through the app's [`Keymap`] and, for unmodified `Escape`, open popover/layer/modal
    /// dismissal. Returns `false` without queueing when no keymap is active and `ev` is not
    /// unmodified `Escape`.
    #[doc(hidden)] pub fn queue_hosted_native_view_key(
        &mut self,
        ev: KeyEvent,
        physical_key: Option<crate::PhysicalKeyCode>,
        key_base: Option<char>,
        repeat: bool,
        editable: bool,
    ) -> bool {
        let is_plain_escape = ev.key == crate::Key::Escape && ev.mods == crate::Mods::default();
        if !is_plain_escape && !self.kbd.keymap.is_routing_active() {
            return false;
        }
        self.frame.queue.push(Action::Keymap(KeymapAction::HostedKey {
            ev,
            physical_key,
            key_base,
            repeat,
            editable,
        }));
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn run_hosted_native_view_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        physical_key: Option<crate::PhysicalKeyCode>,
        key_base: Option<char>,
        repeat: bool,
        editable: bool,
        one: &mut Tx,
    ) -> bool {
        use input::KeyOutcome::{Handled, Ignored, Local};
        one.by_keys = true;
        one.key_repeat = repeat;
        one.physical_key = physical_key;
        one.key_base = key_base;
        self.refresh_tx_focus(one);
        if matches!(ev.key, crate::Key::Modifier { .. })
            || (matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys)
            || self.composing(app)
            || app.playground_typing()
        {
            self.kbd.note_key_consumed(false);
            return false;
        }
        let active_layer = self.active_key_layer();
        let layer_scope = active_layer.filter(|&l| self.focus_inside_layer(l));
        let plain_escape = ev.key == crate::Key::Escape && ev.mods == crate::Mods::default();
        let mut tried = TriedKeymapHandlers::new();
        let outcome = if let Some(outcome) =
            self.route_keymap_key(app, ev, repeat, one, layer_scope, &mut tried)
        {
            outcome
        } else if plain_escape && self.escape_surface(app, one, layer_scope) {
            Handled
        } else if plain_escape
            && let Some(layer) = active_layer
            && self.run_key_layer(app, layer, ev, one)
        {
            Handled
        } else if plain_escape && let Some(i) = self.escape_modal() {
            if repeat {
                one.local_only = true;
                Local
            } else if let Some(f) =
                self.tree.node(i).handlers.modal.as_ref().and_then(|m| m.dismiss.clone())
            {
                self.set_focus(app, None, self.kbd.focus.keyboard());
                f(app.states(), one);
                if self.is_node_local_only(i) {
                    one.local_only = true;
                }
                Handled
            } else {
                one.local_only = true;
                Local
            }
        } else if self.kbd.keymap.is_routing_active()
            && !self.kbd.keymap.machine.is_pending()
            && let Some(outcome) = self.route_keymap_idle_in_scope(
                app,
                ev,
                repeat,
                one,
                layer_scope,
                ActionScope::WindowFallback,
                &mut tried,
                editable,
            )
        {
            outcome
        } else {
            Ignored
        };
        self.kbd.note_key_consumed(outcome.consumed());
        outcome.commits()
    }

    /// Runs a queued `Action::Keymap(KeymapAction::Replay)` emitted when a pending chord timed out.
    #[doc(hidden)] pub fn run_keymap_replay(
        &mut self,
        app: &mut dyn AppDriver,
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
        scope: ActionScope,
        first_tried: TriedKeymapHandlers,
        one: &mut Tx,
    ) -> bool {
        let outcome = self.flush_buffered_keys(app, keys, exact_len, scope, first_tried, one);
        outcome.commits()
    }

    /// Attempts to match `ev` against the active [`Keymap`] while idle in `scope`.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn route_keymap_idle_in_scope(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        scope: ActionScope,
        tried: &mut TriedKeymapHandlers,
        hosted_editable: bool,
    ) -> Option<input::KeyOutcome> {
        let keymap = self.kbd.keymap.keymap.clone()?;
        if keymap.is_empty()
            || (scope == ActionScope::WindowFallback && !keymap.has_window_fallback())
        {
            return None;
        }
        let chain = self.take_keymap_chain(layer_scope, scope);
        let cur = StrokeRef::from_tx(ev, one);
        let suppress_typing = scope == ActionScope::WindowFallback && (self.text_focused() || hosted_editable);
        let (resolved, m) =
            self.match_chain_strokes(&keymap, &chain, &[cur], scope, suppress_typing);
        let outcome = if m.has_longer_prefix && !repeat && let Some(chord) = m.last_chord {
            let pending_scope = PendingScope {
                focus_gen: self.kbd.focus_gen,
                focus_path: self.kbd.focus.owned(),
                layer_path: layer_scope.and_then(|l| self.tree.get_node(l)).map(|n| n.path.to_string()),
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
            self.kbd.keymap.pending_first_tried = if scope == ActionScope::WindowFallback {
                std::mem::take(tried)
            } else {
                TriedKeymapHandlers::new()
            };
            let effects = self.kbd.keymap.machine.step(ChordEvent::Buffer {
                key: buffered,
                has_exact_match,
                scope: pending_scope,
                now: self.clock,
                timeout_secs: keymap.timeout_secs_for(has_exact_match),
            });
            self.apply_chord_side_effects(effects);
            one.local_only = true;
            Some(input::KeyOutcome::Local)
        } else if !m.exact.is_empty()
            && matches!(
                self.try_dispatch_exact_candidates_in_chain(app, &m.exact, one, &chain, tried),
                ExactResult::Handled
            )
        {
            Some(input::KeyOutcome::Handled)
        } else {
            None
        };
        self.return_keymap_chain(chain);
        outcome
    }

    /// Attempts to match `ev` against focus-local bindings while idle.
    fn route_keymap_idle(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        tried: &mut TriedKeymapHandlers,
    ) -> Option<input::KeyOutcome> {
        self.route_keymap_idle_in_scope(
            app,
            ev,
            repeat,
            one,
            layer_scope,
            ActionScope::FocusLocal,
            tried,
            false,
        )
    }

    /// Attempts to match `ev` against opt-in [`ActionScope::WindowFallback`] bindings after the
    /// focused element, active modal, text entry, and key-layer handlers declined the key.
    #[doc(hidden)] pub fn route_keymap_window_fallback(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        tried: &mut TriedKeymapHandlers,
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
            tried,
            false,
        )
    }

    /// Runs the keymap engine inside `route_key_inner` (after IME composition,
    /// `App::on_key_capture`, outside `El::key_layer`, and `El::on_key_preview`; before
    /// `El::on_key`, `El::on_input_key`, and `TextEdit`).
    ///
    /// Returns `Some(outcome)` when the keymap handled, buffered, cancelled, or replayed the key;
    /// `None` to continue to `route_key_after_keymap` unchanged.
    #[doc(hidden)] pub fn route_keymap_key(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        one: &mut Tx,
        layer_scope: Option<usize>,
        tried: &mut TriedKeymapHandlers,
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
                return self.route_keymap_idle(app, ev, repeat, one, layer_scope, tried);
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
            let chain = self.take_keymap_chain(layer_scope, pending_scope);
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
            let (_, m) = self.match_chain_strokes(&keymap, &chain, &strokes, pending_scope, false);
            if m.has_longer_prefix {
                self.return_keymap_chain(chain);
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
                        timeout_secs: keymap.timeout_secs_for(has_exact_match),
                    });
                    self.apply_chord_side_effects(effects);
                }
                one.local_only = true;
                return Some(input::KeyOutcome::Local);
            }
            if !m.exact.is_empty() {
                let effects = self.kbd.keymap.machine.step(ChordEvent::Completed);
                self.apply_chord_side_effects(effects);
                let handled = matches!(
                    self.try_dispatch_exact_candidates_in_chain(app, &m.exact, one, &chain, tried),
                    ExactResult::Handled
                );
                self.return_keymap_chain(chain);
                if handled {
                    return Some(input::KeyOutcome::Handled);
                }
                // Sequence matched a binding with no consuming handler (or an explicit unbind):
                // replay buffered prefix keys and route the current key past the keymap so no
                // keystroke is dropped.
                let mut outcome = input::KeyOutcome::Ignored;
                let mut first = true;
                for (idx, bk) in pending_snapshot.iter().enumerate() {
                    let from_fallback = pending_scope == ActionScope::WindowFallback && idx == 0;
                    outcome = merge_key_outcome(
                        outcome,
                        self.replay_one_buffered(app, bk, from_fallback, one, &mut first),
                    );
                }
                let cur_outcome = self.route_current_after_replay(app, ev, repeat, one, &mut first, false);
                return Some(merge_key_outcome(outcome, cur_outcome));
            }
            self.return_keymap_chain(chain);
            // Mismatch: flush buffered prefix (exact match if one existed, else replay skipping
            // keymap), then evaluate the mismatched key fresh against the current scope.
            let first_tried = std::mem::take(&mut self.kbd.keymap.pending_first_tried);
            let effects = self.kbd.keymap.machine.step(ChordEvent::Mismatch { scope_matches: true });
            let mut outcome = input::KeyOutcome::Ignored;
            if let Some((keys, exact_len)) = self.apply_chord_side_effects(effects) {
                outcome =
                    self.flush_buffered_keys(app, keys, exact_len, pending_scope, first_tried, one);
            }
            let mut first = !outcome.consumed();
            let cur_outcome = self.route_current_after_replay(app, ev, repeat, one, &mut first, true);
            return Some(merge_key_outcome(outcome, cur_outcome));
        }
        self.route_keymap_idle(app, ev, repeat, one, layer_scope, tried)
    }
}
