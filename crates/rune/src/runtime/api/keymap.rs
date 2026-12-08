//! Public [`Runtime<S>`] forwarders for keymap configuration, action dispatch, and queries.

use super::*;
use crate::input::keymap::{Action, KeyContext, KeySequence, Keymap};

impl<S: 'static> Runtime<S> {
    /// Builder variant of [`Self::set_keymap`], convenient for headless setup and tests.
    pub fn with_keymap(mut self, keymap: Keymap) -> Self {
        self.set_keymap(keymap);
        self
    }

    /// Installs or replaces this runtime's active [`Keymap`], cancelling any pending chord prefix.
    #[inline(always)]
    pub fn set_keymap(&mut self, keymap: Keymap) {
        self.core_mut().set_keymap(keymap);
    }

    /// Removes this runtime's active [`Keymap`], cancelling any pending chord prefix.
    #[inline(always)]
    pub fn clear_keymap(&mut self) {
        self.core_mut().clear_keymap();
    }

    /// The currently installed [`Keymap`], if any.
    #[inline(always)]
    pub fn keymap(&self) -> Option<&Keymap> {
        self.core().keymap()
    }

    /// Synchronously dispatches command `id`, bubbling from the focused element to the root.
    /// Returns `true` if a handler consumed the action.
    #[inline(always)]
    pub fn dispatch_action(&mut self, id: &str) -> bool {
        let (core, mut app) = self.split_mut();
        core.dispatch_action_now(&mut app, id)
    }

    /// Synchronously dispatches typed action `A` (`A::ID`). Returns `true` if consumed.
    #[inline(always)]
    pub fn dispatch_typed_action<A: Action>(&mut self) -> bool {
        self.dispatch_action(A::ID)
    }

    /// Whether an enabled element on the active focus chain registers a handler for command `id`.
    #[inline(always)]
    pub fn is_action_available(&self, id: &str) -> bool {
        self.core().is_action_available(id)
    }

    /// Whether an enabled element on the active focus chain registers a handler for typed action `A`.
    #[inline(always)]
    pub fn can_dispatch_action<A: Action>(&self) -> bool {
        self.is_action_available(A::ID)
    }

    /// Resolved [`KeyContext`] accumulated innermost-to-root along the active focus chain.
    #[inline(always)]
    pub fn active_key_context(&self) -> KeyContext {
        self.core().active_key_context()
    }

    /// In-progress multi-keystroke chord sequence waiting for completion, if any.
    #[inline(always)]
    pub fn pending_key_sequence(&self) -> Option<KeySequence> {
        self.core().pending_key_sequence()
    }

    /// Cancels any pending multi-keystroke chord sequence without replaying buffered keys.
    /// Returns `true` if a pending sequence was cancelled.
    #[inline(always)]
    pub fn cancel_pending_key_sequence(&mut self) -> bool {
        self.core_mut().cancel_pending_keymap()
    }
}
