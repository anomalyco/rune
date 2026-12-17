//! Keymap configuration, action dispatch, and availability queries on [`Tx`], stored strictly in
//! [`TxCold`](super::TxCold) so `size_of::<Tx>()` stays unchanged.

use std::rc::Rc;

use crate::Tx;
use crate::input::keymap::{Action, KeyContext, KeySequence, Keymap};

/// Cold request to install or clear a window's active [`Keymap`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeymapTxOp {
    Set(Keymap),
    Clear,
}

/// Snapshot of the active focus chain's resolved keymap context, available action IDs, pending
/// chord prefix, and installed [`Keymap`]. Shared via `Rc` across `Tx` and `Cx`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct KeymapSnapshot {
    pub context: KeyContext,
    /// Per-layer contexts ordered root-to-leaf for depth-weighted shortcut lookup.
    pub chain: Vec<KeyContext>,
    /// Sorted, deduplicated action IDs registered on enabled nodes along the active focus chain.
    pub available_actions: Vec<String>,
    /// Pending multi-keystroke chord sequence, if any.
    pub pending: Option<KeySequence>,
    /// Active keymap, when registered.
    pub keymap: Option<Rc<Keymap>>,
    /// Active runtime key platform override, used when the keymap has no explicit `.platform(...)`.
    pub key_platform: Option<crate::KeyPlatform>,
}

impl KeymapSnapshot {
    #[inline]
    #[doc(hidden)] pub fn is_action_available(&self, id: &str) -> bool {
        !id.is_empty() && self.available_actions.binary_search_by(|s| s.as_str().cmp(id)).is_ok()
    }

    #[doc(hidden)] pub fn shortcut_label(&self, action_id: &str) -> Option<String> {
        let keymap = self.keymap.as_deref()?;
        let fallback = self.key_platform.unwrap_or_else(crate::KeyPlatform::current);
        if self.chain.is_empty() {
            keymap.shortcut_label_in_on(action_id, &self.context, &[], fallback)
        } else {
            let refs: Vec<&KeyContext> = self.chain.iter().collect();
            keymap.shortcut_label_in_on(action_id, &self.context, &refs, fallback)
        }
    }

    /// Whether the context/availability/keymap fields (everything except `pending`) match.
    #[inline]
    #[doc(hidden)] pub fn same_context(&self, other: &Self) -> bool {
        self.context == other.context
            && self.chain == other.chain
            && self.available_actions == other.available_actions
            && self.keymap == other.keymap
            && self.key_platform == other.key_platform
    }
}

impl Tx {
    /// Installs or replaces the window's active [`Keymap`] (cancelling any pending chord prefix).
    pub fn set_keymap(&mut self, keymap: Keymap) {
        self.cold_mut().keymap_op = Some(KeymapTxOp::Set(keymap));
    }

    /// Removes the window's active [`Keymap`] (cancelling any pending chord prefix), restoring raw
    /// `on_key` / `shortcuts` dispatch.
    pub fn clear_keymap(&mut self) {
        self.cold_mut().keymap_op = Some(KeymapTxOp::Clear);
    }

    /// Queues a focus-scoped command `id` to bubble from the focused element to the root in the
    /// current turn (e.g. from a menu item, toolbar button, or command palette).
    pub fn dispatch_action(&mut self, id: impl Into<String>) {
        let id = id.into();
        if !id.is_empty() {
            self.cold_mut().dispatch_actions.push(id);
        }
    }

    /// Queues typed action `A` (`A::ID`) to bubble from the focused element to the root.
    #[inline]
    pub fn dispatch_typed_action<A: Action>(&mut self) {
        self.dispatch_action(A::ID);
    }

    /// Cancels any pending multi-keystroke chord sequence without replaying buffered keys.
    pub fn cancel_pending_key_sequence(&mut self) {
        self.cold_mut().cancel_pending_key_sequence = true;
    }

    /// Whether an enabled element on the active focus chain registers a handler for command `id`.
    #[inline]
    pub fn is_action_available(&self, id: &str) -> bool {
        self.cold()
            .and_then(|c| c.keymap_snapshot.as_deref())
            .is_some_and(|s| s.is_action_available(id))
    }

    /// Whether an enabled element on the active focus chain registers a handler for typed action
    /// `A`.
    #[inline]
    pub fn can_dispatch_action<A: Action>(&self) -> bool {
        self.is_action_available(A::ID)
    }

    /// The in-progress multi-keystroke chord prefix awaiting completion, if any.
    #[inline]
    pub fn pending_key_sequence(&self) -> Option<&KeySequence> {
        self.cold()
            .and_then(|c| c.keymap_snapshot.as_deref())
            .and_then(|s| s.pending.as_ref())
    }

    /// Whether boolean tag `tag` is active on the resolved focus [`KeyContext`].
    #[inline]
    pub fn has_key_context(&self, tag: &str) -> bool {
        self.cold()
            .and_then(|c| c.keymap_snapshot.as_deref())
            .is_some_and(|s| s.context.has_tag(tag))
    }

    /// The string value of `key` on the resolved focus [`KeyContext`], if set.
    #[inline]
    pub fn key_context_value(&self, key: &str) -> Option<&str> {
        self.cold()
            .and_then(|c| c.keymap_snapshot.as_deref())
            .and_then(|s| s.context.get(key))
    }

    /// Clones the resolved focus [`KeyContext`] for this transaction (empty when none is set).
    #[inline]
    pub fn active_key_context(&self) -> KeyContext {
        self.cold()
            .and_then(|c| c.keymap_snapshot.as_deref())
            .map(|s| s.context.clone())
            .unwrap_or_default()
    }

    /// The highest-precedence active shortcut label for `action_id` under the current focus
    /// context, if a [`Keymap`] is installed and binds `action_id`.
    #[inline]
    pub fn shortcut_label(&self, action_id: &str) -> Option<String> {
        self.cold()
            .and_then(|c| c.keymap_snapshot.as_deref())
            .and_then(|s| s.shortcut_label(action_id))
    }
}
