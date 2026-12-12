//! Runtime keymap & focus-scoped action dispatch (`El::key_context*`, `El::on_action*`,
//! `Keymap`, `Tx::dispatch_action`, `Cx::is_action_available`, `Cx::pending_key_sequence`).
//!
//! Pending multi-keystroke chord timeouts run strictly on the runtime logical clock
//! (`self.clock`, exposed via `poll_wake_deadline_with` -> `Runtime::wake_deadline()`) with
//! `Attempt`-fenced state transitions in [`ChordMachine`] and zero `Instant::now` calls.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::el::{KeymapSnapshot, KeymapTxOp};
use crate::input::keymap::machine::{
    BufferedKey, ChordEffect, ChordEvent, ChordMachine, PendingScope,
};
use crate::input::keymap::{ActionScope, KeyContext, KeySequence, Keymap};

mod route;

use super::*;

/// `(node_id, action_id)` pairs whose action handler already ran and declined for a single key
/// event so neither duplicate candidates nor a follow-up `ActionScope::WindowFallback` pass can
/// invoke the same handler twice for that keystroke.
pub(in crate::runtime) type TriedKeymapHandlers = Vec<(NodeId, String)>;

/// Queued keymap work carried in `Action::Keymap`.
pub(in crate::runtime) enum KeymapAction {
    Replay {
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
        scope: ActionScope,
        first_tried: TriedKeymapHandlers,
    },
    Dispatch(String),
}

/// `CxCore` tracked-read bit: view queried action availability, active key context, or shortcut label.
pub(in crate::runtime) const KEYMAP_READ_CONTEXT: u8 = 1 << 0;
/// `CxCore` tracked-read bit: view queried pending multi-keystroke chord sequence.
pub(in crate::runtime) const KEYMAP_READ_PENDING: u8 = 1 << 1;

/// Shared per-window channel handed to [`cx::CxCore`] so view queries read the latest snapshot
/// and record tracked invalidation bits without expanding `Measured` across every commit pass.
#[derive(Default)]
pub(crate) struct KeymapCxCell {
    snapshot: RefCell<Option<Rc<KeymapSnapshot>>>,
    read_mask: Cell<u8>,
}

impl KeymapCxCell {
    #[inline]
    pub(in crate::runtime) fn begin_view(&self, snapshot: Option<Rc<KeymapSnapshot>>) {
        *self.snapshot.borrow_mut() = snapshot;
        self.read_mask.set(0);
    }

    #[inline]
    pub(in crate::runtime) fn note_read(&self, bits: u8) {
        self.read_mask.set(self.read_mask.get() | bits);
    }

    #[inline]
    pub(in crate::runtime) fn read_mask(&self) -> u8 {
        self.read_mask.get()
    }

    #[inline]
    pub(in crate::runtime) fn snapshot(&self) -> Option<Rc<KeymapSnapshot>> {
        self.snapshot.borrow().clone()
    }

    #[inline]
    pub(in crate::runtime) fn with_snapshot<R>(&self, f: impl FnOnce(Option<&KeymapSnapshot>) -> R) -> R {
        let borrow = self.snapshot.borrow();
        f(borrow.as_deref())
    }
}

/// Per-window keymap runtime state owned inside [`focus_machine::KeyboardState`].
pub(in crate::runtime) struct KeymapRuntime {
    keymap: Option<Rc<Keymap>>,
    machine: ChordMachine,
    pending_scope: ActionScope,
    pending_first_tried: TriedKeymapHandlers,
    tree_has_keymap: bool,
    last_read_mask: u8,
    last_view_snapshot: Option<Rc<KeymapSnapshot>>,
    cx_cell: Rc<KeymapCxCell>,
}

impl Default for KeymapRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl KeymapRuntime {
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        Self {
            keymap: None,
            machine: ChordMachine::default(),
            pending_scope: ActionScope::FocusLocal,
            pending_first_tried: TriedKeymapHandlers::new(),
            tree_has_keymap: false,
            last_read_mask: 0,
            last_view_snapshot: None,
            cx_cell: Rc::new(KeymapCxCell::default()),
        }
    }

    #[inline]
    pub(in crate::runtime) fn cx_cell(&self) -> Rc<KeymapCxCell> {
        self.cx_cell.clone()
    }

    #[inline]
    pub(in crate::runtime) fn has_keymap(&self) -> bool {
        self.keymap.as_deref().is_some_and(|k| !k.is_empty())
    }

    /// True when the keymap engine has any bindings, pending chord, or tree-mounted keymap data.
    /// When false, `RuntimeCore::transaction` skips boxing `TxCold`.
    #[inline]
    pub(in crate::runtime) fn is_engaged(&self) -> bool {
        self.keymap.is_some() || self.tree_has_keymap || self.machine.is_pending()
    }

    #[inline]
    pub(in crate::runtime) fn is_routing_active(&self) -> bool {
        self.has_keymap() || self.machine.is_pending()
    }

    #[inline]
    pub(in crate::runtime) fn pending_deadline(&self) -> Option<f64> {
        self.machine.pending_deadline()
    }

    #[inline]
    pub(in crate::runtime) fn pending_due(&self, clock: f64) -> bool {
        self.machine.pending_deadline().is_some_and(|d| d <= clock)
    }

    #[inline]
    pub(in crate::runtime) fn reads_context(&self) -> bool {
        self.last_read_mask & KEYMAP_READ_CONTEXT != 0
    }

    #[inline]
    pub(in crate::runtime) fn reads_pending(&self) -> bool {
        self.last_read_mask & KEYMAP_READ_PENDING != 0
    }

    #[inline]
    pub(in crate::runtime) fn keymap(&self) -> Option<&Keymap> {
        self.keymap.as_deref()
    }

    #[inline]
    pub(in crate::runtime) fn pending_sequence(&self) -> Option<KeySequence> {
        self.machine.pending_sequence()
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

/// Folds a sub-handler's transaction (including `live_only` / `local_only`) into `one`.
#[inline]
fn fold_handler_tx(one: &mut Tx, sub: Tx, first: bool) {
    let sub_live = sub.live_only;
    let sub_local = sub.stays_local();
    if first {
        one.live_only = sub_live;
        one.local_only = !sub_live && sub_local;
    } else {
        let prev_live = one.live_only;
        let prev_local = one.stays_local();
        one.live_only = prev_live && sub_live;
        one.local_only = !one.live_only && prev_local && sub_local;
    }
    merge(one, sub);
}

impl RuntimeCore {
    /// Installs or replaces the window's active [`Keymap`], cancelling any pending chord prefix
    /// without replay.
    pub(crate) fn set_keymap(&mut self, keymap: Keymap) {
        self.cancel_pending_keymap();
        let changed = self.kbd.keymap.keymap.as_deref() != Some(&keymap);
        self.kbd.keymap.keymap = Some(Rc::new(keymap));
        if changed && self.kbd.keymap.last_read_mask != 0 {
            self.commit.dirty = true;
        }
    }

    /// Removes the window's active [`Keymap`], cancelling any pending chord prefix without replay.
    pub(crate) fn clear_keymap(&mut self) {
        self.cancel_pending_keymap();
        if self.kbd.keymap.keymap.take().is_some() && self.kbd.keymap.last_read_mask != 0 {
            self.commit.dirty = true;
        }
    }

    /// Currently installed [`Keymap`], if any.
    #[inline]
    pub(crate) fn keymap(&self) -> Option<&Keymap> {
        self.kbd.keymap.keymap()
    }

    /// Currently pending multi-keystroke chord sequence, if any.
    #[inline]
    pub(crate) fn pending_key_sequence(&self) -> Option<KeySequence> {
        self.kbd.keymap.pending_sequence()
    }

    /// Cancels any pending multi-keystroke chord sequence without replaying buffered keys.
    /// Returns `true` if a pending sequence was active and cancelled.
    pub(crate) fn cancel_pending_keymap(&mut self) -> bool {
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
    pub(in crate::runtime) fn on_focus_moved_keymap(&mut self) {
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
    pub(in crate::runtime) fn prepare_keymap_cx(&self) {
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
    pub(in crate::runtime) fn sync_keymap_after_commit(&mut self) -> bool {
        self.kbd.keymap.tree_has_keymap = self.tree.nodes.iter().any(|n| {
            n.handlers
                .get()
                .is_some_and(|h| h.keymap.as_deref().is_some_and(|k| k.is_active()))
        });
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
    pub(in crate::runtime) fn attach_tx_keymap_snapshot(&self, tx: &mut Tx) {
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
    pub(in crate::runtime) fn latch_keymap(&mut self, tx: &mut Tx) {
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
    pub(in crate::runtime) fn fire_keymap_timeout(&mut self) {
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
        let len = self.tree.nodes.len();
        if len == 0 {
            return None;
        }
        if let Some(i) = self.focused_index().filter(|&i| i < len) {
            (self.allowed(i) && !self.subtree_exiting(i)).then_some(i)
        } else if self.focused_input().is_some() {
            self.kbd.focus.path().and_then(|path| {
                std::iter::successors(
                    path.rsplit_once('/').map(|(head, _)| head),
                    |p| p.rsplit_once('/').map(|(head, _)| head),
                )
                .find_map(|p| self.node_index(p))
                .filter(|&anc| anc < len && self.allowed(anc) && !self.subtree_exiting(anc))
            })
        } else {
            self.active_modal()
                .filter(|&i| i < len)
                .or_else(|| {
                    let root = self.app_root();
                    (root < len).then_some(root)
                })
                .filter(|&i| self.allowed(i) && !self.subtree_exiting(i))
        }
    }

    /// Active focus chain ordered **innermost-to-root**, bounded by modal/inert reachability and
    /// `layer_scope`.
    fn keymap_focus_chain(&self, layer_scope: Option<usize>) -> Vec<usize> {
        let len = self.tree.nodes.len();
        let layer_scope = layer_scope.filter(|&l| l < len);
        let Some(start) = self.keymap_chain_start() else { return Vec::new() };
        let mut chain = Vec::new();
        let mut cur = Some(start);
        while let Some(j) = cur {
            if j >= len
                || !self.allowed(j)
                || self.subtree_exiting(j)
                || !layer_scope.is_none_or(|l| self.node_inside_layer(j, l))
                || chain.contains(&j)
            {
                break;
            }
            chain.push(j);
            cur = self.tree.nodes.get(j).and_then(|n| n.parent());
        }
        chain
    }

    /// Ancestor chain ordered **innermost-to-root** for [`ActionScope::WindowFallback`] dispatch,
    /// crossing active modal and `El::key_layer` boundaries within this window up to `app_root`
    /// while still stopping at explicit `El::inert`, exiting, out-of-bounds, or cyclic links.
    fn keymap_window_fallback_chain(&self) -> Vec<usize> {
        let len = self.tree.nodes.len();
        let Some(start) = self.keymap_chain_start() else { return Vec::new() };
        let app_root = self.app_root();
        let mut chain = Vec::new();
        let mut cur = Some(start);
        while let Some(j) = cur {
            if j >= len
                || self.tree.nodes[j].inert()
                || self.subtree_exiting(j)
                || chain.contains(&j)
            {
                break;
            }
            chain.push(j);
            if j == app_root {
                break;
            }
            cur = self.tree.nodes.get(j).and_then(|n| n.parent());
        }
        if app_root < len
            && !self.tree.nodes[app_root].inert()
            && !self.subtree_exiting(app_root)
            && !chain.contains(&app_root)
        {
            chain.push(app_root);
        }
        chain
    }

    fn keymap_chain_for_scope(&self, layer_scope: Option<usize>, scope: ActionScope) -> Vec<usize> {
        match scope {
            ActionScope::FocusLocal => self.keymap_focus_chain(layer_scope),
            ActionScope::WindowFallback => self.keymap_window_fallback_chain(),
        }
    }

    /// Collects `(resolved_context, root_to_leaf_layers)` for `chain` (innermost-to-root).
    fn resolve_chain_contexts(&self, chain: &[usize]) -> (KeyContext, Vec<KeyContext>) {
        let mut inner_to_root: Vec<&KeyContext> = Vec::with_capacity(chain.len());
        for &j in chain {
            if let Some(ctx) = self.tree.nodes
                .get(j)
                .and_then(|n| n.handlers.get())
                .and_then(|h| h.keymap.as_deref())
                .map(|k| &k.context)
                .filter(|c| !c.is_empty())
            {
                inner_to_root.push(ctx);
            }
        }
        let resolved = KeyContext::resolve(inner_to_root.iter().copied());
        let root_to_leaf: Vec<KeyContext> = inner_to_root.into_iter().rev().cloned().collect();
        (resolved, root_to_leaf)
    }

    fn current_keymap_scope_for(
        &self,
        layer_scope: Option<usize>,
        scope: ActionScope,
    ) -> PendingScope {
        let chain = self.keymap_chain_for_scope(layer_scope, scope);
        let (context, _) = self.resolve_chain_contexts(&chain);
        PendingScope {
            focus_gen: self.kbd.focus_gen,
            focus_path: self.kbd.focus.owned(),
            layer_path: layer_scope.and_then(|l| self.tree.nodes.get(l)).map(|n| n.path.to_string()),
            modal_top: self.kbd.modal_focus.top().map(str::to_owned),
            context,
        }
    }

    #[cfg(test)]
    fn current_keymap_scope(&self, layer_scope: Option<usize>) -> PendingScope {
        self.current_keymap_scope_for(layer_scope, ActionScope::FocusLocal)
    }

    /// Resolves the active focus [`KeyContext`] (innermost-to-root).
    pub(crate) fn active_key_context(&self) -> KeyContext {
        let chain = self.keymap_focus_chain(self.active_layer_scope());
        self.resolve_chain_contexts(&chain).0
    }

    /// Whether an enabled element on the active focus chain registers an action handler for `id`.
    pub(crate) fn is_action_available(&self, id: &str) -> bool {
        if id.is_empty() || !self.kbd.keymap.tree_has_keymap {
            return false;
        }
        let chain = self.keymap_focus_chain(self.active_layer_scope());
        chain.into_iter().any(|j| {
            !self.node_disabled(j)
                && self.tree.nodes
                    .get(j)
                    .and_then(|n| n.handlers.get())
                    .and_then(|h| h.keymap.as_deref())
                    .is_some_and(|k| k.handler_for(id).is_some())
        })
    }

    fn build_keymap_snapshot(&self, layer_scope: Option<usize>) -> Option<Rc<KeymapSnapshot>> {
        if !self.kbd.keymap.is_engaged() {
            return None;
        }
        let chain = self.keymap_focus_chain(layer_scope);
        let (context, layers) = self.resolve_chain_contexts(&chain);
        let mut available_actions: Vec<String> = Vec::new();
        for &j in &chain {
            if self.node_disabled(j) {
                continue;
            }
            if let Some(spec) = self.tree.nodes.get(j).and_then(|n| n.handlers.get()).and_then(|h| h.keymap.as_deref()) {
                for entry in &spec.actions {
                    available_actions.push(entry.id.clone());
                }
            }
        }
        available_actions.sort_unstable();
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

#[cfg(test)]
#[path = "keymap_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "keymap/focus_chain_tests.rs"]
mod focus_chain_tests;

#[cfg(test)]
#[path = "keymap/window_fallback_tests.rs"]
mod window_fallback_tests;
