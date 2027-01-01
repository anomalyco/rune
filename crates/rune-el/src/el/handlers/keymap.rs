//! Keymap context annotations and focus-scoped action handlers on [`El`], stored cold behind
//! `Option<Box<KeymapElSpec>>` inside `Cold<Handlers>` so `size_of::<El>()` stays 192 bytes.

use std::fmt;
use std::rc::Rc;

use crate::el::{El, Tx, TxHandler};
use crate::input::keymap::index::NameIndex;
use crate::input::keymap::{Action, KeyContext};
use super::zst_cache::{
    CachedHandler, HandleAny, HandleFromErased, HandleNew, HandleTryNew, OnActionAny, OnActionId,
};
use crate::states::{StateAccess, States, downcast};

#[doc(hidden)] pub type ActionFn = Rc<dyn Fn(States<'_>, &mut Tx) -> bool>;

/// Opaque, cheaply cloneable single-`Rc` focus-scoped action handler with signature
/// `(&mut S, &mut Tx) -> bool`.
///
/// Returning `true` consumes the action (and the triggering key sequence); returning `false`
/// declines it (retracting `live_only` / `local_only`) and lets the action bubble to enclosing
/// ancestors. Any [`TxHandler`] can convert into an always-consuming `ActionHandler` via `From`.
#[derive(Clone)]
pub struct ActionHandler(#[doc(hidden)] pub ActionFn);

impl ActionHandler {
    /// Creates an `ActionHandler` that downcasts the active state to `&mut S`, panicking on a
    /// state type mismatch. Use [`Self::try_new`] to silently decline on mismatch instead.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &mut Tx) -> bool + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<ActionFn as CachedHandler>::get_or_init::<(Self, HandleNew), S, _>(
            f,
            |f| -> ActionFn { Rc::new(move |s, tx| f(downcast::<S>(s), tx)) },
        ))
    }

    /// Creates an `ActionHandler` using a checked cast to `&mut S`, returning `false` when no
    /// reachable state slot holds an `S`.
    #[inline]
    pub fn try_new<S: 'static>(f: impl Fn(&mut S, &mut Tx) -> bool + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<ActionFn as CachedHandler>::get_or_init::<(Self, HandleTryNew), S, _>(
            f,
            |f| -> ActionFn { Rc::new(move |s, tx| s.cast::<S>().is_some_and(|s| f(s, tx))) },
        ))
    }

    /// Creates a state-independent `ActionHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&mut Tx) -> bool + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<ActionFn as CachedHandler>::get_or_init::<(Self, HandleAny), (), _>(
            f,
            |f| -> ActionFn { Rc::new(move |_, tx| f(tx)) },
        ))
    }

    /// Creates an `ActionHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &mut Tx) -> bool + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<ActionFn as CachedHandler>::get_or_init::<(Self, HandleFromErased), (), _>(
            f,
            |f| -> ActionFn { Rc::new(move |s, tx| f(StateAccess::new(s), tx)) },
        ))
    }

    /// Invokes this handler using an active [`StateAccess`].
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl From<TxHandler> for ActionHandler {
    #[inline]
    fn from(handler: TxHandler) -> Self {
        rune_core::render_used::mark_layer_isolation();
        let f = handler.0;
        Self(Rc::new(move |s, tx| {
            f(s, tx);
            true
        }))
    }
}

impl fmt::Debug for ActionHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionHandler").finish_non_exhaustive()
    }
}

/// One registered action handler on an element.
#[derive(Clone)]
#[doc(hidden)] pub struct ActionEntry {
    pub id: String,
    pub handler: ActionFn,
}

/// Cold per-element keymap data (`El::key_context*` and `El::on_action*`), boxed inside
/// `Cold<Handlers>` so elements without either pay one pointer inside `Handlers` and zero bytes
/// on `El` itself.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct KeymapElSpec {
    pub context: KeyContext,
    pub actions: Vec<ActionEntry>,
    action_index: NameIndex,
}

impl KeymapElSpec {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        !self.context.is_empty() || !self.actions.is_empty()
    }

    #[doc(hidden)] pub fn set_action(&mut self, id: String, handler: ActionFn) {
        if id.is_empty() {
            return;
        }
        if let Some(i) = self.action_pos(&id) {
            self.actions[i].handler = handler;
        } else {
            self.actions.push(ActionEntry { id, handler });
            self.action_index.pushed(self.actions.len(), |i| &self.actions[i].id);
        }
    }

    #[inline]
    fn action_pos(&self, id: &str) -> Option<usize> {
        self.action_index.find(id, self.actions.len(), |i| &self.actions[i].id)
    }

    #[doc(hidden)] pub fn handler_for(&self, id: &str) -> Option<&ActionFn> {
        self.action_pos(id).map(|i| &self.actions[i].handler)
    }

    #[doc(hidden)] pub fn same(&self, other: &Self) -> bool {
        self.context == other.context
            && self.actions.len() == other.actions.len()
            && self
                .actions
                .iter()
                .zip(&other.actions)
                .all(|(a, b)| a.id == b.id && Rc::ptr_eq(&a.handler, &b.handler))
    }

    #[doc(hidden)] pub fn same_shape(&self, other: &Self) -> bool {
        self.context == other.context
            && self.actions.len() == other.actions.len()
            && self.actions.iter().zip(&other.actions).all(|(a, b)| a.id == b.id)
    }
}

impl El {
    /// Adds a boolean keymap context tag (e.g. `"Editor"`, `"readonly"`) to this element.
    ///
    /// Context tags accumulate along the active focus path from the focused element to the root
    /// (stopping at active modal / `El::key_layer` boundaries). Empty or whitespace-only tags are
    /// ignored.
    #[inline] pub fn key_context(self, tag: impl Into<String>) -> Self {
        self.key_context_inner(tag.into())
    }
    #[inline(never)] fn key_context_inner(mut self, tag: String) -> Self {
        if tag.trim().is_empty() { return self; }
        self.handlers.keymap.get_or_insert_with(Default::default).context.insert_tag(tag);
        self
    }

    /// Sets a key-value keymap context entry (e.g. `("mode", "normal")`) on this element,
    /// shadowing any ancestor value for the same key. Empty or whitespace-only keys are ignored.
    #[inline] pub fn key_context_kv(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        if key.trim().is_empty() { return self; }
        self.key_context_kv_inner(key, value.into())
    }
    #[inline(never)] fn key_context_kv_inner(mut self, key: String, value: String) -> Self {
        self.handlers.keymap
            .get_or_insert_with(Default::default)
            .context
            .insert_kv(key, value);
        self
    }

    /// Explicitly shadows an inherited keymap context tag to absent inside this subtree.
    ///
    /// For example, an inline search field inside an `"Editor"` pane can call
    /// `.unset_key_context("Editor")` so editor-only shortcuts do not match while it holds focus.
    #[inline] pub fn unset_key_context(self, tag: impl Into<String>) -> Self {
        self.unset_key_context_inner(tag.into())
    }
    #[inline(never)] fn unset_key_context_inner(mut self, tag: String) -> Self {
        if tag.trim().is_empty() { return self; }
        self.handlers.keymap.get_or_insert_with(Default::default).context.unset_tag(tag);
        self
    }

    /// Merges all tags, unsets, and key-value entries from `context` onto this element.
    pub fn with_key_context(mut self, context: KeyContext) -> Self {
        if context.is_empty() {
            return self;
        }
        let dst = &mut self.handlers.keymap.get_or_insert_with(Default::default).context;
        if dst.is_empty() {
            *dst = context;
        } else {
            dst.merge_from(&context);
        }
        self
    }

    /// Registers a focus-scoped handler for typed action `A` (`A::ID`).
    ///
    /// Handlers bubble from the focused element upward to the root (stopping at active modal /
    /// `El::key_layer` boundaries and skipping disabled nodes). Return `true` to consume the
    /// action, or `false` to decline and continue bubbling to ancestors. Replaces any prior
    /// handler for `A::ID` on the same element.
    #[inline] pub fn on_action<S: 'static, A: Action>(
        self,
        f: impl Fn(&mut S, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_action_id(A::ID, f)
    }

    /// Registers a focus-scoped handler for string command ID `id` (aligning with `MenuItem::id`
    /// and [`Keymap`](crate::Keymap) bindings).
    ///
    /// Return `true` to consume the action, or `false` to bubble to ancestors. Empty IDs are
    /// ignored; registering the same `id` twice on one element replaces the previous handler.
    #[inline] pub fn on_action_id<S: 'static>(
        self,
        id: impl Into<String>,
        f: impl Fn(&mut S, &mut Tx) -> bool + 'static,
    ) -> Self {
        let id = id.into();
        if id.is_empty() { return self; }
        let handler: ActionFn =
            <ActionFn as CachedHandler>::get_or_init::<OnActionId, S, _>(
                f,
                |f| -> ActionFn { Rc::new(move |s, tx| f(downcast::<S>(s), tx)) },
            );
        self.set_action_inner(id, handler)
    }

    /// State-independent counterpart to [`El::on_action_id`] for reusable components.
    #[inline] pub fn on_action_any(
        self,
        id: impl Into<String>,
        f: impl Fn(&mut Tx) -> bool + 'static,
    ) -> Self {
        let id = id.into();
        if id.is_empty() { return self; }
        let handler: ActionFn =
            <ActionFn as CachedHandler>::get_or_init::<OnActionAny, (), _>(
                f,
                |f| -> ActionFn { Rc::new(move |_, tx| f(tx)) },
            );
        self.set_action_inner(id, handler)
    }

    /// [`El::on_action_id`] accepting a pre-erased [`ActionHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_action_handler(
        self,
        id: impl Into<String>,
        handler: ActionHandler,
    ) -> Self {
        let id = id.into();
        if id.is_empty() { return self; }
        self.set_action_inner(id, handler.0)
    }

    /// [`El::on_action`] accepting a pre-erased [`ActionHandler`] without an extra `Rc`.
    #[inline]
    pub fn on_typed_action_handler<A: Action>(self, handler: ActionHandler) -> Self {
        self.on_action_handler(A::ID, handler)
    }

    #[inline(never)]
    fn set_action_inner(mut self, id: String, handler: ActionFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.keymap.get_or_insert_with(Default::default).set_action(id, handler);
        self
    }
}
