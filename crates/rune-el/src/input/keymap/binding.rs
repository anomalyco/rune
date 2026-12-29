//! Keybinding entries ([`KeyBinding`]) and opt-in dispatch scope ([`ActionScope`]).

use crate::KeyPlatform;

use super::{CaptureSpec, KeyPredicate, KeySequence, KeymapError};

/// Dispatch scope of a [`KeyBinding`] inside a [`Keymap`](super::Keymap).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ActionScope {
    /// Focus-local dispatch (default): matched and dispatched strictly along the active focus
    /// chain, stopping at active modal and [`El::key_layer`](crate::El::key_layer) boundaries.
    #[default]
    FocusLocal,
    /// Opt-in window-level fallback: focus-local bindings, focused element handlers, focus
    /// navigation, and text entry get first refusal; if the focused modal and its local focus
    /// chain do not consume the key (nor hold an active chord sequence), the binding may match
    /// and dispatch along this window's outer ancestor chain up to the window root.
    WindowFallback,
}

/// One entry in a [`Keymap`](super::Keymap): maps a [`KeySequence`] to a string command ID (or
/// explicit unbind), optionally guarded by a [`KeyPredicate`], target [`KeyPlatform`], explicit
/// `priority`, and [`ActionScope`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyBinding {
    #[doc(hidden)] pub sequence: KeySequence,
    pub action: Option<String>,
    #[doc(hidden)] pub when: Option<KeyPredicate>,
    pub platform: Option<KeyPlatform>,
    #[doc(hidden)] pub priority: i32,
    pub scope: ActionScope,
    /// Zero-based position inside a contiguous alternative group pushed via
    /// [`KeyBindings`](super::KeyBindings), used by [`Keymap::shortcut_label`](super::Keymap::shortcut_label)
    /// so the first unshadowed alternative is preferred over later alternatives in the same group.
    #[doc(hidden)] pub alt_rank: u32,
    capture: Option<Box<CaptureSpec>>,
}

impl KeyBinding {
    /// Creates a focus-local binding from `sequence` to command ID `action`.
    pub fn new(sequence: KeySequence, action: impl Into<String>) -> Self {
        Self {
            sequence,
            action: Some(action.into()),
            when: None,
            platform: None,
            priority: 0,
            scope: ActionScope::FocusLocal,
            alt_rank: 0,
            capture: None,
        }
    }

    /// Creates an explicit unbind entry that suppresses lower-precedence bindings for `sequence`
    /// in matching contexts.
    pub fn unbind(sequence: KeySequence) -> Self {
        Self {
            sequence,
            action: None,
            when: None,
            platform: None,
            priority: 0,
            scope: ActionScope::FocusLocal,
            alt_rank: 0,
            capture: None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn with_alt_rank(mut self, rank: usize) -> Self {
        self.alt_rank = u32::try_from(rank).unwrap_or(u32::MAX);
        self
    }

    /// Guards this binding with `predicate`.
    pub fn when(mut self, predicate: KeyPredicate) -> Self {
        self.when = Some(predicate);
        self
    }

    /// Parses and attaches a [`KeyPredicate`] expression.
    pub fn when_str(mut self, expr: &str) -> Result<Self, KeymapError> {
        self.when = Some(KeyPredicate::parse(expr)?);
        Ok(self)
    }

    /// Restricts this binding to contexts whose `"mode"` entry equals `mode`.
    pub fn in_mode(self, mode: impl Into<String>) -> Self {
        self.in_mode_owned(mode.into())
    }

    /// Non-generic body of [`in_mode`](Self::in_mode).
    fn in_mode_owned(mut self, mode: String) -> Self {
        let predicate = KeyPredicate::mode(mode);
        self.when = Some(match self.when {
            Some(existing) => existing.and(predicate),
            None => predicate,
        });
        self
    }

    /// Attaches a capture spec to this binding's action. No-op for explicit unbind entries,
    /// which ignore capture specs.
    pub fn capture(self, spec: impl Into<CaptureSpec>) -> Self {
        self.capture_owned(spec.into())
    }

    /// Non-generic body of [`capture`](Self::capture).
    fn capture_owned(mut self, spec: CaptureSpec) -> Self {
        if self.action.is_some() {
            self.capture = Some(Box::new(spec));
        }
        self
    }

    /// Capture spec attached to this binding, if any.
    #[inline]
    pub fn capture_spec(&self) -> Option<&CaptureSpec> {
        self.capture.as_deref()
    }

    /// Restricts this binding to `platform`.
    pub fn platform(mut self, platform: KeyPlatform) -> Self {
        self.platform = Some(platform);
        self
    }

    /// Sets an explicit precedence priority (default `0`). Higher values win over lower values
    /// regardless of context depth or registration order.
    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Sets the dispatch [`ActionScope`] for this binding (default [`ActionScope::FocusLocal`]).
    pub fn scope(mut self, scope: ActionScope) -> Self {
        self.scope = scope;
        self
    }

    /// The chord sequence bound by this entry.
    #[inline]
    pub fn sequence(&self) -> &KeySequence {
        &self.sequence
    }

    /// Command ID bound by this entry, or `None` for an explicit unbind.
    #[inline]
    pub fn action(&self) -> Option<&str> {
        self.action.as_deref()
    }

    /// Optional context predicate guarding this binding.
    #[inline]
    pub fn predicate(&self) -> Option<&KeyPredicate> {
        self.when.as_ref()
    }

    /// Optional target platform filter.
    #[inline]
    pub fn target_platform(&self) -> Option<KeyPlatform> {
        self.platform
    }

    /// Explicit precedence priority (default `0`).
    #[inline]
    pub fn priority_value(&self) -> i32 {
        self.priority
    }

    /// Dispatch [`ActionScope`] for this binding (default [`ActionScope::FocusLocal`]).
    #[inline]
    pub fn action_scope(&self) -> ActionScope {
        self.scope
    }

    #[inline]
    #[doc(hidden)] pub fn active_on(&self, platform: KeyPlatform) -> bool {
        self.platform.is_none_or(|p| p == platform)
    }

    #[inline]
    #[doc(hidden)] pub fn matches_scope(&self, scope: ActionScope) -> bool {
        match scope {
            ActionScope::FocusLocal => self.scope == ActionScope::FocusLocal,
            ActionScope::WindowFallback => {
                self.scope == ActionScope::WindowFallback || self.action.is_none()
            }
        }
    }
}