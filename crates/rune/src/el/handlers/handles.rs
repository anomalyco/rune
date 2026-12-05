//! Public type-erased, single-`Rc` handler handles.
//!
//! Component libraries can accept concrete handle types (`TxHandler`, `BoolHandler`, `KeyHandler`,
//! `DragHandler`, `LayoutHandler`, `StepHandler`, `ValueHandler`, `EditLens`) instead of
//! monomorphizing widget builders over an application state type `S` or double-wrapping closures
//! in a second `Rc`. Each handle stores the exact `Rc<dyn Fn(...)>` representation that `El`
//! already keeps internally, so installing a handle moves or clones that single `Rc` directly into
//! the element's handler slot with zero extra allocation or dynamic dispatch.

use std::fmt;
use std::rc::Rc;

use crate::KeyEvent;
use crate::edit::TextEdit;
use crate::el::{
    Drag, DragFn, EditFn, InputKeyFn, LayoutTxFn, PressFn, SetValueFn, StepFn, Tx, WindowFocusFn,
};
use crate::states::{StateAccess, downcast, edit_fn};

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &mut Tx)`.
///
/// Fits every `El` slot backed by that signature (`on_press_handler`, `chain_on_press_handler`,
/// `on_background_press_handler`, `on_double_press_handler`, `on_middle_press_handler`,
/// `on_hover_handler`, `on_drag_start_handler`, `on_escape_handler`, `on_mount_handler`,
/// `on_growth_settled_handler`, `on_focus_lost_handler`, `on_submit_handler`,
/// `on_input_change_handler`, `on_input_selection_handler`, `modal_handler`, and
/// `a11y_action_handler`).
///
/// ```
/// use rune::{El, Tx, TxHandler, el};
///
/// fn action_button(key: &str, on_press: TxHandler) -> El {
///     el().key(key).size(80.0, 32.0).on_press_handler(on_press)
/// }
///
/// struct App { clicks: usize }
/// let _btn = action_button("go", TxHandler::new(|s: &mut App, _tx: &mut Tx| s.clicks += 1));
/// ```
#[derive(Clone)]
pub struct TxHandler(pub(crate) PressFn);

impl TxHandler {
    /// Creates a `TxHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, tx| f(downcast::<S>(s), tx)))
    }

    /// Creates a state-independent `TxHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, tx| f(tx)))
    }

    /// Creates a `TxHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, tx| f(StateAccess::new(s), tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, tx: &mut Tx) {
        (self.0)(state.into_inner(), tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for TxHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TxHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, bool, &mut Tx)`.
///
/// Fits `on_focus_change_handler`, `chain_on_focus_change_handler`,
/// `on_focus_within_change_handler`, `chain_on_focus_within_change_handler`,
/// `on_hover_change_handler`, `on_visible_handler`, `on_window_focus_handler`,
/// `on_step_limit_handler`, and `on_spellcheck_handler`.
#[derive(Clone)]
pub struct BoolHandler(pub(crate) WindowFocusFn);

impl BoolHandler {
    /// Creates a `BoolHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, value, tx| f(downcast::<S>(s), value, tx)))
    }

    /// Creates a state-independent `BoolHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, value, tx| f(value, tx)))
    }

    /// Creates a `BoolHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, bool, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, value, tx| f(StateAccess::new(s), value, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, value: bool, tx: &mut Tx) {
        (self.0)(state.into_inner(), value, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for BoolHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoolHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &KeyEvent, &mut Tx) -> bool`.
///
/// Fits `on_key_handler`, `chain_on_key_handler`, `on_key_preview_handler`,
/// `chain_on_key_preview_handler`, `on_key_up_handler`, `on_input_key_handler`,
/// `key_layer_handler`, and `key_layer_up_handler`.
#[derive(Clone)]
pub struct KeyHandler(pub(crate) InputKeyFn);

impl KeyHandler {
    /// Creates a `KeyHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, ev, tx| f(downcast::<S>(s), ev, tx)))
    }

    /// Creates a state-independent `KeyHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, ev, tx| f(ev, tx)))
    }

    /// Creates a `KeyHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, ev, tx| f(StateAccess::new(s), ev, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: &KeyEvent, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), event, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for KeyHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &mut Drag, &mut Tx)`.
///
/// Fits `on_drag_handler` and `on_edge_drag_handler`.
#[derive(Clone)]
pub struct DragHandler(pub(crate) DragFn);

impl DragHandler {
    /// Creates a `DragHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &mut Drag, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, d, tx| f(downcast::<S>(s), d, tx)))
    }

    /// Creates a state-independent `DragHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&mut Drag, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, d, tx| f(d, tx)))
    }

    /// Creates a `DragHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &mut Drag, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, d, tx| f(StateAccess::new(s), d, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, drag: &mut Drag, tx: &mut Tx) {
        (self.0)(state.into_inner(), drag, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for DragHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DragHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, [f32; 4], &mut Tx)`.
///
/// Fits `on_layout_handler`, `chain_on_layout_handler`, `on_drawn_layout_handler`, and
/// `chain_on_drawn_layout_handler`.
#[derive(Clone)]
pub struct LayoutHandler(pub(crate) LayoutTxFn);

impl LayoutHandler {
    /// Creates a `LayoutHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, rect, tx| f(downcast::<S>(s), rect, tx)))
    }

    /// Creates a state-independent `LayoutHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn([f32; 4], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, rect, tx| f(rect, tx)))
    }

    /// Creates a `LayoutHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, [f32; 4], &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, rect, tx| f(StateAccess::new(s), rect, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, rect: [f32; 4], tx: &mut Tx) {
        (self.0)(state.into_inner(), rect, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for LayoutHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LayoutHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, i32, &mut Tx)`.
///
/// Fits `on_step_handler`.
#[derive(Clone)]
pub struct StepHandler(pub(crate) StepFn);

impl StepHandler {
    /// Creates a `StepHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, i32, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, delta, tx| f(downcast::<S>(s), delta, tx)))
    }

    /// Creates a state-independent `StepHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(i32, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, delta, tx| f(delta, tx)))
    }

    /// Creates a `StepHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, i32, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, delta, tx| f(StateAccess::new(s), delta, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, delta: i32, tx: &mut Tx) {
        (self.0)(state.into_inner(), delta, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for StepHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, f64, &mut Tx)`.
///
/// Fits `on_set_value_handler`.
#[derive(Clone)]
pub struct ValueHandler(pub(crate) SetValueFn);

impl ValueHandler {
    /// Creates a `ValueHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, f64, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, value, tx| f(downcast::<S>(s), value, tx)))
    }

    /// Creates a state-independent `ValueHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(f64, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, value, tx| f(value, tx)))
    }

    /// Creates a `ValueHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, f64, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, value, tx| f(StateAccess::new(s), value, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, value: f64, tx: &mut Tx) {
        (self.0)(state.into_inner(), value, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for ValueHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValueHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` mutable projection to a [`TextEdit`] in app state.
///
/// Fits [`El::on_edit_handler`].
///
/// ```
/// use rune::{EditLens, TextEdit};
///
/// struct App { draft: TextEdit }
/// let _typed = EditLens::new(|s: &mut App| &mut s.draft);
/// let _erased = EditLens::from_erased(|s| &mut s.downcast::<App>().draft);
/// ```
#[derive(Clone)]
pub struct EditLens(pub(crate) EditFn);

impl EditLens {
    /// Creates an `EditLens` for state type `S`.
    ///
    /// Wrap a capturing closure in [`edit_access`](crate::edit_access) if Rust needs help tying
    /// the returned borrow lifetime to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> Self {
        Self(Rc::new(edit_fn(move |s| f(downcast::<S>(s)))))
    }

    /// Creates an `EditLens` directly over [`StateAccess`], tying the returned `&'a mut TextEdit`
    /// borrow to `StateAccess<'a>`.
    #[inline]
    pub fn from_erased(f: impl for<'a> Fn(StateAccess<'a>) -> &'a mut TextEdit + 'static) -> Self {
        Self(Rc::new(edit_fn(move |s| f(StateAccess::new(s)))))
    }

    /// Projects the mutable [`TextEdit`] from `state`, preserving the `'a` borrow lifetime.
    #[inline]
    pub fn call<'a>(&self, state: StateAccess<'a>) -> &'a mut TextEdit {
        (self.0)(state.into_inner())
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for EditLens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditLens").finish_non_exhaustive()
    }
}
