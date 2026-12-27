//! Slot naming and keyboard-forwarding options on [`NativeView`].

use super::NativeView;

impl NativeView {
    /// Creates a new empty native view container slot identified by `name`.
    ///
    /// On web (`wasm32`), a non-empty `name` is written to the host container `<div>` as
    /// `data-rune-slot="<name>"`, exposed to JavaScript through `globalThis.rune.slot(name)` while
    /// mounted, and announced with bubbling, composed `runeslotmount` and `runeslotunmount`
    /// `CustomEvent`s (`detail: { name }`) on the app's `<canvas>` (bubbling to an island's host
    /// element, including on island unmount). An empty `name` behaves like [`Self::new`].
    ///
    /// On other platforms, the name is stored and returned by [`Self::name`] so cross-platform
    /// callers need no `#[cfg]` gates.
    pub fn named(name: impl Into<Box<str>>) -> Self {
        Self::named_inner(name.into())
    }

    fn named_inner(name: Box<str>) -> Self {
        let name = (!name.is_empty()).then_some(name);
        Self::new_with_name(name)
    }

    /// Returns the slot name passed to [`Self::named`], or `None` for unnamed slots.
    #[inline]
    pub fn name(&self) -> Option<&str> {
        self.inner.name.as_deref()
    }

    /// Controls whether unhandled `keydown` events inside this slot forward to Rune's
    /// `Keymap` and open-surface `Escape` dismissal (default `false`).
    ///
    /// - **Web (`wasm32`):** listens in the bubble phase above the slot's host container. When a
    ///   `keydown` is not `defaultPrevented`, is not part of an IME composition (`isComposing` or
    ///   `keyCode === 229`), and is not a bare `Tab`/`Shift+Tab` focus-boundary press, Rune runs
    ///   it through the app's `Keymap` (and, for unmodified `Escape`, open
    ///   `El::on_escape` surfaces, active `El::key_layer`s, and `El::modal` dismissal). Rune calls
    ///   `preventDefault()` only when a binding or open surface consumes the key, so keys the
    ///   hosted editor handles never reach Rune and ordinary typing is left untouched. Bare
    ///   character-typing keys from editable targets (`input`, `textarea`, `select`, or
    ///   `contenteditable`) do not trigger `ActionScope::WindowFallback` bindings. Cross-origin
    ///   `<iframe>` events cannot be observed.
    /// - **Other platforms:** records the flag (shared across clones) without changing native
    ///   key-equivalent routing (for example macOS menu-bar key equivalents already run while a
    ///   hosted `NSView` has focus).
    #[inline]
    pub fn set_forwards_keys(&self, forwards_keys: bool) {
        self.inner.forwards_keys.set(forwards_keys);
        #[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
        self.inner.backend.set_forwards_keys(forwards_keys);
    }

    /// Whether unhandled `keydown` events inside this slot forward to Rune (see
    /// [`Self::set_forwards_keys`]).
    #[inline]
    pub fn forwards_keys(&self) -> bool {
        self.inner.forwards_keys.get()
    }
}
