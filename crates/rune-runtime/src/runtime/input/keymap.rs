//! Runtime keymap & focus-scoped action dispatch (`El::key_context*`, `El::on_action*`,
//! `Keymap`, `Tx::dispatch_action`, `Cx::is_action_available`, `Cx::pending_key_sequence`).
//!
//! Pending multi-keystroke chord timeouts run strictly on the runtime logical clock
//! (`self.clock`, exposed via `poll_wake_deadline_with` -> `Runtime::wake_deadline()`) with
//! `Attempt`-fenced state transitions in [`ChordMachine`] and zero `Instant::now` calls.

use std::cell::Cell;
use std::rc::Rc;

use crate::el::{KeymapSnapshot, KeymapTxOp};
use crate::input::keymap::machine::{
    BufferedKey, ChordEffect, ChordEvent, ChordMachine, PendingScope,
};
use crate::input::keymap::{ActionScope, KeyContext, KeySequence, Keymap};

#[doc(hidden)] pub mod route;

use super::*;

/// `(node_id, action_id)` pairs whose action handler already ran and declined for a single key
/// event so neither duplicate candidates nor a follow-up `ActionScope::WindowFallback` pass can
/// invoke the same handler twice for that keystroke.
#[doc(hidden)] pub type TriedKeymapHandlers = Vec<(NodeId, String)>;

/// Queued keymap work carried in `Action::Keymap`.
#[doc(hidden)] pub enum KeymapAction {
    Replay {
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
        scope: ActionScope,
        first_tried: TriedKeymapHandlers,
    },
    Dispatch(String),
    HostedKey {
        ev: KeyEvent,
        physical_key: Option<crate::PhysicalKeyCode>,
        key_base: Option<char>,
        repeat: bool,
        editable: bool,
    },
}

#[doc(hidden)] pub use rune_el::runtime::keymap_cell::{KEYMAP_READ_CONTEXT, KEYMAP_READ_PENDING, KeymapCxCell};

/// Per-window keymap runtime state owned inside [`focus_machine::KeyboardState`].
#[doc(hidden)] pub struct KeymapRuntime {
    #[doc(hidden)] pub keymap: Option<Rc<Keymap>>,
    machine: ChordMachine,
    pending_scope: ActionScope,
    pending_first_tried: TriedKeymapHandlers,
    tree_has_keymap: bool,
    last_read_mask: u8,
    last_view_snapshot: Option<Rc<KeymapSnapshot>>,
    cx_cell: Rc<KeymapCxCell>,
    scratch_chain: Cell<Vec<usize>>,
    scratch_aux_chain: Cell<Vec<usize>>,
}

impl Default for KeymapRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl KeymapRuntime {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            keymap: None,
            machine: ChordMachine::default(),
            pending_scope: ActionScope::FocusLocal,
            pending_first_tried: TriedKeymapHandlers::new(),
            tree_has_keymap: false,
            last_read_mask: 0,
            last_view_snapshot: None,
            cx_cell: Rc::new(KeymapCxCell::default()),
            scratch_chain: Cell::new(Vec::new()),
            scratch_aux_chain: Cell::new(Vec::new()),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn cx_cell(&self) -> Rc<KeymapCxCell> {
        self.cx_cell.clone()
    }

    #[inline]
    #[doc(hidden)] pub fn has_keymap(&self) -> bool {
        self.keymap.as_deref().is_some_and(|k| !k.is_empty())
    }

    /// True when the keymap engine has any bindings, pending chord, or tree-mounted keymap data.
    /// When false, `RuntimeCore::transaction` skips boxing `TxCold`.
    #[inline]
    #[doc(hidden)] pub fn is_engaged(&self) -> bool {
        self.keymap.is_some() || self.tree_has_keymap || self.machine.is_pending()
    }

    #[inline]
    #[doc(hidden)] pub fn is_routing_active(&self) -> bool {
        self.has_keymap() || self.machine.is_pending()
    }

    #[inline]
    #[doc(hidden)] pub fn pending_deadline(&self) -> Option<f64> {
        self.machine.pending_deadline()
    }

    #[inline]
    #[doc(hidden)] pub fn pending_due(&self, clock: f64) -> bool {
        self.machine.pending_deadline().is_some_and(|d| d <= clock)
    }

    #[inline]
    #[doc(hidden)] pub fn reads_context(&self) -> bool {
        self.last_read_mask & KEYMAP_READ_CONTEXT != 0
    }

    #[inline]
    #[doc(hidden)] pub fn reads_pending(&self) -> bool {
        self.last_read_mask & KEYMAP_READ_PENDING != 0
    }

    #[inline]
    #[doc(hidden)] pub fn keymap(&self) -> Option<&Keymap> {
        self.keymap.as_deref()
    }

    #[inline]
    #[doc(hidden)] pub fn pending_sequence(&self) -> Option<KeySequence> {
        self.machine.pending_sequence()
    }
}

/// Inline capacity for non-empty `KeyContext` references along a focus chain before spilling to a
/// temporary `Vec`.
const INLINE_CONTEXT_LAYERS: usize = 16;

/// Upper bound on retained capacity for pooled focus-chain scratch buffers.
const MAX_SCRATCH_CHAIN_CAP: usize = 256;

/// Empty sentinel initializing `ContextLayers::inline` without `unsafe` or `Option` wrapping so
/// `as_slice` returns `&[&KeyContext]` directly for `Keymap::match_strokes_scoped`.
static EMPTY_KEY_CONTEXT: KeyContext = KeyContext::new();

struct ContextLayers<'a> {
    inline: [&'a KeyContext; INLINE_CONTEXT_LAYERS],
    len: usize,
    overflow: Vec<&'a KeyContext>,
}

impl<'a> ContextLayers<'a> {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [&EMPTY_KEY_CONTEXT; INLINE_CONTEXT_LAYERS],
            len: 0,
            overflow: Vec::new(),
        }
    }

    fn push(&mut self, ctx: &'a KeyContext) {
        if !self.overflow.is_empty() {
            self.overflow.push(ctx);
            return;
        }
        if self.len < INLINE_CONTEXT_LAYERS {
            self.inline[self.len] = ctx;
            self.len += 1;
            return;
        }
        self.overflow.reserve(INLINE_CONTEXT_LAYERS + 4);
        self.overflow.extend_from_slice(&self.inline);
        self.overflow.push(ctx);
    }

    #[inline]
    fn as_slice(&self) -> &[&'a KeyContext] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
        }
    }

    #[inline]
    fn reverse(&mut self) {
        if self.overflow.is_empty() {
            self.inline[..self.len].reverse();
        } else {
            self.overflow.reverse();
        }
    }
}

enum ExactResult {
    Handled,
    Unbound,
    NotHandled,
}

#[inline]
fn merge_key_outcome(a: input::KeyOutcome, b: input::KeyOutcome) -> input::KeyOutcome {
    use input::KeyOutcome::{FocusExited, Handled, Ignored, Local, Scrolled};
    match (a, b) {
        (Handled, _) | (_, Handled) => Handled,
        (Scrolled, _) | (_, Scrolled) => Scrolled,
        (Local, _) | (_, Local) => Local,
        (FocusExited, _) | (_, FocusExited) => FocusExited,
        (Ignored, Ignored) => Ignored,
    }
}

/// Folds a sub-handler's transaction (including `live_only` / `local_only` / `retained_only`) into
/// `one`.
#[inline]
fn fold_handler_tx(one: &mut Tx, sub: Tx, first: bool) {
    let sub_live = sub.live_only;
    let sub_local = sub.stays_local();
    let sub_retained = !sub_live && sub.cold().is_some_and(|c| c.retained_only);
    let retained = if first {
        one.live_only = sub_live;
        one.local_only = !sub_live && sub_local;
        sub_retained
    } else {
        let prev_live = one.live_only;
        let prev_local = one.stays_local();
        let prev_retained = one.cold().is_some_and(|c| c.retained_only);
        one.live_only = prev_live && sub_live;
        one.local_only = !one.live_only && prev_local && sub_local;
        !one.live_only && prev_retained && sub_retained
    };
    merge(one, sub);
    if retained {
        one.cold_mut().retained_only = true;
    } else if let Some(cold) = one.cold.as_deref_mut() {
        cold.retained_only = false;
    }
}

impl RuntimeCore {
    /// Installs or replaces the window's active [`Keymap`], cancelling any pending chord prefix
    /// without replay.
    #[doc(hidden)] pub fn set_keymap(&mut self, keymap: Keymap) {
        self.cancel_pending_keymap();
        let changed = self.kbd.keymap.keymap.as_deref() != Some(&keymap);
        self.kbd.keymap.keymap = Some(Rc::new(keymap));
        if changed && self.kbd.keymap.last_read_mask != 0 {
            self.commit.dirty = true;
        }
    }

    /// Removes the window's active [`Keymap`], cancelling any pending chord prefix without replay.
    #[doc(hidden)] pub fn clear_keymap(&mut self) {
        self.cancel_pending_keymap();
        if self.kbd.keymap.keymap.take().is_some() && self.kbd.keymap.last_read_mask != 0 {
            self.commit.dirty = true;
        }
    }

    /// Currently installed [`Keymap`], if any.
    #[inline]
    #[doc(hidden)] pub fn keymap(&self) -> Option<&Keymap> {
        self.kbd.keymap.keymap()
    }

    /// Currently pending multi-keystroke chord sequence, if any.
    #[inline]
    #[doc(hidden)] pub fn pending_key_sequence(&self) -> Option<KeySequence> {
        self.kbd.keymap.pending_sequence()
    }

    /// Cancels any pending multi-keystroke chord sequence without replaying buffered keys.
    /// Returns `true` if a pending sequence was active and cancelled.
    #[doc(hidden)] pub fn cancel_pending_keymap(&mut self) -> bool {
        if !self.kbd.keymap.machine.is_pending() {
            return false;
        }
        self.kbd.keymap.pending_scope = ActionScope::FocusLocal;
        self.kbd.keymap.pending_first_tried.clear();
        let effects = self.kbd.keymap.machine.step(ChordEvent::Cancel);
        self.apply_chord_side_effects(effects);
        true
    }

    /// Called on `FocusEffect::Moved`: cancels any pending sequence without replay and marks the
    /// view dirty **only** if the last commit queried keymap context or action availability and
    /// that snapshot actually changed.
    #[doc(hidden)] pub fn on_focus_moved_keymap(&mut self) {
        self.cancel_pending_keymap();
        if self.kbd.keymap.reads_context() {
            let next = self.build_keymap_snapshot(self.active_layer_scope());
            let same = match (&self.kbd.keymap.last_view_snapshot, &next) {
                (None, None) => true,
                (Some(a), Some(b)) => a.same_context(b),
                (Some(a), None) => a.same_context(&KeymapSnapshot::default()),
                (None, Some(b)) => b.same_context(&KeymapSnapshot::default()),
            };
            if !same {
                self.commit.dirty = true;
            }
        }
    }

    /// Populates the shared `KeymapCxCell` immediately before `measure_commit`.
    #[doc(hidden)] pub fn prepare_keymap_cx(&self) {
        let snap = self
            .kbd
            .keymap
            .is_engaged()
            .then(|| self.build_keymap_snapshot(self.active_layer_scope()))
            .flatten();
        self.kbd.keymap.cx_cell.begin_view(snap);
    }

    /// Recomputes whether any node in the committed tree carries keymap data and checks whether a
    /// view that queried `Cx::is_action_available` / `Cx::has_key_context` / `Cx::shortcut_label`
    /// needs a same-frame follow-up commit (e.g. after `autofocus` or mounting a new handler).
    #[doc(hidden)] pub fn sync_keymap_after_commit(&mut self) -> bool {
        self.kbd.keymap.tree_has_keymap = self.tree.walk_nodes().any(|(_, n)| {
            n.handlers
                .get()
                .is_some_and(|h| h.keymap.as_deref().is_some_and(|k| k.is_active()))
        }) || self.has_virtual_keymap();
        let mask = self.kbd.keymap.cx_cell.read_mask();
        let pre_snap = self.kbd.keymap.cx_cell.snapshot();
        self.kbd.keymap.last_read_mask = mask;
        if mask == 0 {
            self.kbd.keymap.last_view_snapshot = None;
            return false;
        }
        let post_snap = self
            .kbd
            .keymap
            .is_engaged()
            .then(|| self.build_keymap_snapshot(self.active_layer_scope()))
            .flatten();
        let context_changed = if mask & KEYMAP_READ_CONTEXT != 0 {
            match (&pre_snap, &post_snap) {
                (None, None) => false,
                (Some(a), Some(b)) => !a.same_context(b),
                (Some(a), None) => !a.same_context(&KeymapSnapshot::default()),
                (None, Some(b)) => !b.same_context(&KeymapSnapshot::default()),
            }
        } else {
            false
        };
        let pending_changed = if mask & KEYMAP_READ_PENDING != 0 {
            pre_snap.as_deref().and_then(|s| s.pending.as_ref())
                != post_snap.as_deref().and_then(|s| s.pending.as_ref())
        } else {
            false
        };
        self.kbd.keymap.last_view_snapshot = post_snap;
        context_changed || pending_changed
    }

    /// Attaches a fresh [`KeymapSnapshot`] to `tx` when the keymap subsystem is engaged.
    #[inline]
    #[doc(hidden)] pub fn attach_tx_keymap_snapshot(&self, tx: &mut Tx) {
        if !self.kbd.keymap.is_engaged() {
            return;
        }
        if let Some(snap) = self.build_keymap_snapshot(self.active_layer_scope()) {
            tx.cold_mut().keymap_snapshot = Some(snap);
        } else if let Some(cold) = tx.cold.as_deref_mut() {
            cold.keymap_snapshot = None;
        }
    }

    /// Latches `Tx::set_keymap`, `Tx::clear_keymap`, `Tx::cancel_pending_key_sequence`, and
    /// `Tx::dispatch_action` requests from `tx`.
    #[doc(hidden)] pub fn latch_keymap(&mut self, tx: &mut Tx) {
        if let Some(op) = tx.take_cold(|cold| &mut cold.keymap_op) {
            match op {
                KeymapTxOp::Set(km) => self.set_keymap(km),
                KeymapTxOp::Clear => self.clear_keymap(),
            }
        }
        if tx.take_cold(|cold| &mut cold.cancel_pending_key_sequence) {
            self.cancel_pending_keymap();
        }
        for id in tx.take_cold(|cold| &mut cold.dispatch_actions) {
            self.frame.queue.push(Action::Keymap(KeymapAction::Dispatch(id)));
        }
    }

    /// Fires a due pending-chord timeout on the runtime frame clock (`self.clock`).
    #[doc(hidden)] pub fn fire_keymap_timeout(&mut self) {
        let Some(attempt) = self.kbd.keymap.machine.pending_attempt() else { return };
        if !self.kbd.keymap.pending_due(self.clock) {
            return;
        }
        let pending_scope = self.kbd.keymap.pending_scope;
        let scope = self.current_keymap_scope_for(self.active_layer_scope(), pending_scope);
        let scope_matches = self.kbd.keymap.machine.pending_scope() == Some(&scope);
        let effects = self.kbd.keymap.machine.step(ChordEvent::Due {
            attempt,
            now: self.clock,
            scope_matches,
        });
        let mut first_tried = if !self.kbd.keymap.machine.is_pending() {
            self.kbd.keymap.pending_scope = ActionScope::FocusLocal;
            std::mem::take(&mut self.kbd.keymap.pending_first_tried)
        } else {
            TriedKeymapHandlers::new()
        };
        for effect in effects {
            match effect {
                ChordEffect::WakeAt(_) => {}
                ChordEffect::PendingChanged => self.note_pending_changed(),
                ChordEffect::Flush { keys, exact_len } => {
                    self.frame.queue.push(Action::Keymap(KeymapAction::Replay {
                        keys,
                        exact_len,
                        scope: pending_scope,
                        first_tried: std::mem::take(&mut first_tried),
                    }));
                }
            }
        }
    }

    #[inline]
    fn active_layer_scope(&self) -> Option<usize> {
        self.active_key_layer().filter(|&l| self.focus_inside_layer(l))
    }

    fn keymap_chain_start(&self) -> Option<usize> {
        if self.tree.is_empty() {
            return None;
        }
        if let Some(i) = self.focused_index().filter(|&i| self.tree.is_alive(i)) {
            (self.allowed(i) && !self.subtree_exiting(i)).then_some(i)
        } else if self.active_virtual_focus().is_some() {
            self.active_virtual_focus_host()
                .filter(|&vl| self.tree.is_alive(vl) && self.allowed(vl) && !self.subtree_exiting(vl))
        } else if self.focused_input().is_some() {
            self.kbd.focus.path().and_then(|path| {
                std::iter::successors(
                    path.rsplit_once('/').map(|(head, _)| head),
                    |p| p.rsplit_once('/').map(|(head, _)| head),
                )
                .find_map(|p| self.node_index(p))
                .filter(|&anc| self.tree.is_alive(anc) && self.allowed(anc) && !self.subtree_exiting(anc))
            })
        } else {
            self.active_modal()
                .filter(|&i| self.tree.is_alive(i))
                .or_else(|| {
                    let root = self.app_root();
                    self.tree.is_alive(root).then_some(root)
                })
                .filter(|&i| self.allowed(i) && !self.subtree_exiting(i))
        }
    }

    /// Active focus chain ordered **innermost-to-root**, bounded by modal/inert reachability and
    /// `layer_scope`.
    #[doc(hidden)] pub fn keymap_focus_chain(&self, layer_scope: Option<usize>) -> Vec<usize> {
        let mut chain = Vec::new();
        self.fill_keymap_focus_chain(layer_scope, &mut chain);
        chain
    }

    fn fill_keymap_focus_chain(&self, layer_scope: Option<usize>, chain: &mut Vec<usize>) {
        chain.clear();
        let layer_scope = layer_scope.filter(|&l| self.tree.is_alive(l));
        let Some(start) = self.keymap_chain_start() else { return };
        let modal = self.active_modal_boundary(start);
        let mut cur = Some(start);
        while let Some(j) = cur {
            if !self.tree.is_alive(j)
                || !self.allowed(j)
                || self.subtree_exiting(j)
                || !modal.is_none_or(|m| self.in_modal_boundary(m, j))
                || !layer_scope.is_none_or(|l| self.node_inside_layer(j, l))
                || chain.contains(&j)
            {
                break;
            }
            chain.push(j);
            cur = self.tree.get_node(j).and_then(|n| n.parent());
        }
    }

    /// Ancestor chain ordered **innermost-to-root** for [`ActionScope::WindowFallback`] dispatch,
    /// crossing active modal and `El::key_layer` boundaries within this window up to `app_root`
    /// while still stopping at explicit `El::inert`, exiting, out-of-bounds, or cyclic links.
    fn fill_keymap_window_fallback_chain(&self, chain: &mut Vec<usize>) {
        chain.clear();
        let Some(start) = self.keymap_chain_start() else { return };
        let app_root = self.app_root();
        let mut cur = Some(start);
        while let Some(j) = cur {
            if !self.tree.is_alive(j)
                || self.tree.node(j).inert()
                || self.subtree_exiting(j)
                || chain.contains(&j)
            {
                break;
            }
            chain.push(j);
            if j == app_root {
                break;
            }
            cur = self.tree.get_node(j).and_then(|n| n.parent());
        }
        if self.tree.is_alive(app_root)
            && !self.tree.node(app_root).inert()
            && !self.subtree_exiting(app_root)
            && !chain.contains(&app_root)
        {
            chain.push(app_root);
        }
    }

    fn fill_keymap_chain_for_scope(
        &self,
        layer_scope: Option<usize>,
        scope: ActionScope,
        chain: &mut Vec<usize>,
    ) {
        match scope {
            ActionScope::FocusLocal => self.fill_keymap_focus_chain(layer_scope, chain),
            ActionScope::WindowFallback => self.fill_keymap_window_fallback_chain(chain),
        }
    }

    fn take_keymap_chain(&self, layer_scope: Option<usize>, scope: ActionScope) -> Vec<usize> {
        let primary = self.kbd.keymap.scratch_chain.take();
        let mut chain = if primary.capacity() > 0 {
            primary
        } else {
            self.kbd.keymap.scratch_aux_chain.take()
        };
        self.fill_keymap_chain_for_scope(layer_scope, scope, &mut chain);
        chain
    }

    fn return_keymap_chain(&self, mut chain: Vec<usize>) {
        if chain.capacity() == 0 {
            return;
        }
        chain.clear();
        if chain.capacity() > MAX_SCRATCH_CHAIN_CAP {
            chain.shrink_to(MAX_SCRATCH_CHAIN_CAP);
        }
        let prev = self.kbd.keymap.scratch_chain.replace(chain);
        if prev.capacity() > 0 {
            self.kbd.keymap.scratch_aux_chain.set(prev);
        }
    }

    fn collect_chain_contexts<'a>(&'a self, chain: &[usize], out: &mut ContextLayers<'a>) {
        if let Some((_, entries)) = self.virtual_keymaps_for_chain(chain) {
            for entry in entries {
                if !entry.spec.context.is_empty() {
                    out.push(&entry.spec.context);
                }
            }
        }
        for &j in chain {
            if let Some(ctx) = self.tree
                .get_node(j)
                .and_then(|n| n.handlers.get())
                .and_then(|h| h.keymap.as_deref())
                .map(|k| &k.context)
                .filter(|c| !c.is_empty())
            {
                out.push(ctx);
            }
        }
    }

    fn resolve_chain_context(&self, chain: &[usize]) -> KeyContext {
        let mut layers = ContextLayers::new();
        self.collect_chain_contexts(chain, &mut layers);
        KeyContext::resolve(layers.as_slice().iter().copied())
    }

    /// Collects `(resolved_context, root_to_leaf_layers)` for `chain` (innermost-to-root).
    fn resolve_chain_contexts(&self, chain: &[usize]) -> (KeyContext, Vec<KeyContext>) {
        let mut layers = ContextLayers::new();
        self.collect_chain_contexts(chain, &mut layers);
        let resolved = KeyContext::resolve(layers.as_slice().iter().copied());
        let root_to_leaf = layers.as_slice().iter().rev().copied().cloned().collect();
        (resolved, root_to_leaf)
    }

    fn current_keymap_scope_for(
        &self,
        layer_scope: Option<usize>,
        scope: ActionScope,
    ) -> PendingScope {
        let chain = self.take_keymap_chain(layer_scope, scope);
        let context = self.resolve_chain_context(&chain);
        self.return_keymap_chain(chain);
        PendingScope {
            focus_gen: self.kbd.focus_gen,
            focus_path: self.kbd.focus.owned(),
            layer_path: layer_scope.and_then(|l| self.tree.get_node(l)).map(|n| n.path.to_string()),
            modal_top: self.kbd.modal_focus.top().map(str::to_owned),
            context,
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn current_keymap_scope(&self, layer_scope: Option<usize>) -> PendingScope {
        self.current_keymap_scope_for(layer_scope, ActionScope::FocusLocal)
    }

    /// Resolves the active focus [`KeyContext`] (innermost-to-root).
    #[doc(hidden)] pub fn active_key_context(&self) -> KeyContext {
        let chain = self.take_keymap_chain(self.active_layer_scope(), ActionScope::FocusLocal);
        let context = self.resolve_chain_context(&chain);
        self.return_keymap_chain(chain);
        context
    }

    /// Whether an enabled element on the active focus chain registers an action handler for `id`.
    #[doc(hidden)] pub fn is_action_available(&self, id: &str) -> bool {
        if id.is_empty() || (!self.kbd.keymap.tree_has_keymap && !self.has_virtual_keymap()) {
            return false;
        }
        let chain = self.take_keymap_chain(self.active_layer_scope(), ActionScope::FocusLocal);
        let found = self
            .virtual_keymaps_for_chain(&chain)
            .is_some_and(|(vl, entries)| {
                !self.node_disabled(vl)
                    && entries.iter().any(|e| !e.aria_disabled && e.spec.handler_for(id).is_some())
            })
            || chain.iter().copied().any(|j| {
                !self.node_disabled(j)
                    && self.tree
                        .get_node(j)
                        .and_then(|n| n.handlers.get())
                        .and_then(|h| h.keymap.as_deref())
                        .is_some_and(|k| k.handler_for(id).is_some())
            });
        self.return_keymap_chain(chain);
        found
    }

    fn build_keymap_snapshot(&self, layer_scope: Option<usize>) -> Option<Rc<KeymapSnapshot>> {
        if !self.kbd.keymap.is_engaged() {
            return None;
        }
        let chain = self.take_keymap_chain(layer_scope, ActionScope::FocusLocal);
        let (context, layers) = self.resolve_chain_contexts(&chain);
        let mut available_actions: Vec<String> = Vec::new();
        if let Some((vl, entries)) = self.virtual_keymaps_for_chain(&chain)
            && !self.node_disabled(vl)
        {
            for entry in entries.iter().filter(|e| !e.aria_disabled) {
                for action in &entry.spec.actions {
                    available_actions.push(action.id.clone());
                }
            }
        }
        for &j in &chain {
            if self.node_disabled(j) {
                continue;
            }
            if let Some(spec) = self.tree.get_node(j).and_then(|n| n.handlers.get()).and_then(|h| h.keymap.as_deref()) {
                for entry in &spec.actions {
                    available_actions.push(entry.id.clone());
                }
            }
        }
        self.return_keymap_chain(chain);
        rune_core::sort::small_sort_unstable_by(&mut available_actions, |a, b| a < b);
        available_actions.dedup();
        Some(Rc::new(KeymapSnapshot {
            context,
            chain: layers,
            available_actions,
            pending: self.kbd.keymap.machine.pending_sequence(),
            keymap: self.kbd.keymap.keymap.clone(),
            key_platform: Some(self.kbd.key_platform),
        }))
    }

    #[inline]
    fn note_pending_changed(&mut self) {
        if self.kbd.keymap.reads_pending() {
            self.commit.dirty = true;
        }
    }

    fn apply_chord_side_effects(&mut self, effects: crate::machine::Effects<ChordEffect>) -> Option<(Vec<BufferedKey>, Option<usize>)> {
        if !self.kbd.keymap.machine.is_pending() {
            self.kbd.keymap.pending_scope = ActionScope::FocusLocal;
            self.kbd.keymap.pending_first_tried.clear();
        }
        let mut flush = None;
        for effect in effects {
            match effect {
                ChordEffect::WakeAt(_) => {}
                ChordEffect::PendingChanged => self.note_pending_changed(),
                ChordEffect::Flush { keys, exact_len } => flush = Some((keys, exact_len)),
            }
        }
        flush
    }
}
