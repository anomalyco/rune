//! Tracked keymap queries on [`Cx`]: action availability, active [`KeyContext`], shortcut labels,
//! and pending multi-keystroke chord feedback.
//!
//! Reads record fine-grained invalidation bits (`KEYMAP_READ_CONTEXT` vs `KEYMAP_READ_PENDING`)
//! so views that never query keymap state do not rebuild on focus changes or chord prefixes.

use super::*;
use crate::input::keymap::{Action, KeyContext, KeySequence};
use crate::runtime::input::keymap::{KEYMAP_READ_CONTEXT, KEYMAP_READ_PENDING};

impl<S> Cx<S> {
    /// Whether an enabled element on the active focus chain registers a handler for command `id`.
    ///
    /// Reading this subscribes the view to focus/action-availability changes so menus, toolbars,
    /// and command palettes stay synchronized automatically without causing unrelated views to
    /// rebuild on focus moves.
    #[inline]
    pub fn is_action_available(&self, id: &str) -> bool {
        self.core.keymap.note_read(KEYMAP_READ_CONTEXT);
        self.core
            .keymap
            .with_snapshot(|s| s.is_some_and(|snap| snap.is_action_available(id)))
    }

    /// Whether an enabled element on the active focus chain registers a handler for typed action
    /// `A` (`A::ID`). Tracks invalidation identically to [`Self::is_action_available`].
    #[inline]
    pub fn can_dispatch_action<A: Action>(&self) -> bool {
        self.is_action_available(A::ID)
    }

    /// The in-progress multi-keystroke chord sequence waiting for completion (e.g. for rendering a
    /// status-bar indicator like `"Ctrl+K ..."`), or `None` when idle.
    ///
    /// Reading this subscribes the view to pending-chord transitions only.
    #[inline]
    pub fn pending_key_sequence(&self) -> Option<KeySequence> {
        self.core.keymap.note_read(KEYMAP_READ_PENDING);
        self.core
            .keymap
            .with_snapshot(|s| s.and_then(|snap| snap.pending.clone()))
    }

    /// Whether boolean tag `tag` is active on the resolved focus [`KeyContext`].
    #[inline]
    pub fn has_key_context(&self, tag: &str) -> bool {
        self.core.keymap.note_read(KEYMAP_READ_CONTEXT);
        self.core
            .keymap
            .with_snapshot(|s| s.is_some_and(|snap| snap.context.has_tag(tag)))
    }

    /// The string value of `key` on the resolved focus [`KeyContext`], if set.
    #[inline]
    pub fn key_context_value(&self, key: &str) -> Option<String> {
        self.core.keymap.note_read(KEYMAP_READ_CONTEXT);
        self.core
            .keymap
            .with_snapshot(|s| s.and_then(|snap| snap.context.get(key).map(str::to_owned)))
    }

    /// Clones the resolved focus [`KeyContext`] for the current commit (empty when none is set).
    #[inline]
    pub fn active_key_context(&self) -> KeyContext {
        self.core.keymap.note_read(KEYMAP_READ_CONTEXT);
        self.core
            .keymap
            .with_snapshot(|s| s.map(|snap| snap.context.clone()).unwrap_or_default())
    }

    /// Human-readable shortcut label of the highest-precedence active binding for `action_id`
    /// under the current focus context (e.g. `"⌘K ⌘S"` on macOS, `"Ctrl+K Ctrl+S"` elsewhere).
    #[inline]
    pub fn shortcut_label(&self, action_id: &str) -> Option<String> {
        self.core.keymap.note_read(KEYMAP_READ_CONTEXT);
        self.core
            .keymap
            .with_snapshot(|s| s.and_then(|snap| snap.shortcut_label(action_id)))
    }
}
