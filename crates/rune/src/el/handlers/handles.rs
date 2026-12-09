//! Public type-erased, single-`Rc` handler handles.
//!
//! Component libraries can accept concrete handle types (`TxHandler`, `BoolHandler`, `KeyHandler`,
//! `DragHandler`, `LayoutHandler`, `StepHandler`, `ValueHandler`, `EditLens`, `PointerHandler`,
//! `PhysicalInputHandler`, `WheelHandler`, `MagnifyHandler`, `A11yActionHandler`) instead of
//! monomorphizing widget builders over an application state type `S` or double-wrapping closures
//! in a second `Rc`. Each handle stores the exact `Rc<dyn Fn(...)>` representation that `El`
//! already keeps internally, so installing a handle moves or clones that single `Rc` directly into
//! the element's handler slot with zero extra allocation or dynamic dispatch.

use std::fmt;
use std::rc::Rc;

use crate::edit::TextEdit;
use crate::el::{
    A11yActionFn, Drag, DragFn, EditFn, InputKeyFn, LayoutTxFn, PointerEvent, PointerFn, PressFn,
    SetValueFn, StepFn, Tx, WindowFocusFn,
};
use crate::input::canvas_input::{MagnifyFn, WheelFn};
use crate::input::physical_input::Handler as PhysicalInputFn;
use crate::states::{StateAccess, downcast, edit_fn};
use crate::{KeyEvent, MagnifyEvent, PhysicalInput, WheelEvent};

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &mut Tx)`.
///
/// Fits every `El` slot backed by that signature (`on_press`, `set_on_press`, `chain_on_press`,
/// `on_background_press`, `on_double_press`, `on_middle_press`, `on_hover_handler`,
/// `on_drag_start_handler`, `on_escape_handler`, `on_mount_handler`,
/// `on_growth_settled_handler`, `on_focus_lost_handler`, `on_submit_handler`,
/// `chain_on_submit_handler`, `on_input_change_handler`, `chain_on_input_change_handler`,
/// `on_input_selection_handler`, `chain_on_input_selection_handler`, `chain_on_escape_handler`,
/// `modal_handler`, and `a11y_action_handler`).
///
/// ```
/// use rune::{El, Tx, TxHandler, el};
///
/// fn action_button(key: &str, on_press: TxHandler) -> El {
///     el().key(key).size(80.0, 32.0).on_press(on_press)
/// }
///
/// struct App { clicks: usize }
/// let _btn = action_button("go", TxHandler::new(|s: &mut App, _tx: &mut Tx| s.clicks += 1));
/// ```
#[derive(Clone)]
pub struct TxHandler(pub(crate) PressFn);

impl TxHandler {
    /// Creates a `TxHandler` that downcasts the active state to `&mut S`, panicking on a state
    /// type mismatch. Use [`Self::try_new`] to silently skip instead.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, tx| f(downcast::<S>(s), tx)))
    }

    /// Creates a `TxHandler` using a checked cast to `&mut S` ([`StateAccess::cast`]), silently
    /// skipping when no reachable state slot holds an `S` (matching
    /// [`El::on_focus_lost`](crate::El::on_focus_lost)).
    #[inline]
    pub fn try_new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, tx| {
            if let Some(s) = s.cast::<S>() {
                f(s, tx);
            }
        }))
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

mod sealed {
    use std::marker::PhantomData;

    pub struct Erased;
    pub struct StateOnly<S>(PhantomData<fn(&mut S)>);
    pub struct StateTx<S>(PhantomData<fn(&mut S)>);

    pub trait Sealed<M> {}
}

/// Sealed conversion into an [`El`](crate::El) press-handler slot.
///
/// Passing an existing [`TxHandler`] moves its inner `Rc` straight into the element slot with zero
/// extra heap allocation or wrapper closure (preserving [`TxHandler::ptr_eq`] / `Rc::ptr_eq`
/// identity). Passing a typed closure or function (`Fn(&mut S)` or `Fn(&mut S, &mut Tx)`) boxes it
/// once with a required downcast to `&mut S`.
///
/// For two-argument closure literals, annotate both parameters
/// (`|s: &mut App, tx: &mut Tx| ...`) so Rust infers higher-ranked lifetimes; use
/// [`El::on_press_tx`](crate::El::on_press_tx) when leaving `tx` unannotated. For state-independent
/// callbacks pass [`TxHandler::any`]; for a checked cast that skips on a missing state slot pass
/// [`TxHandler::try_new`]; for direct [`StateAccess`] access pass [`TxHandler::from_erased`].
#[allow(private_bounds)]
pub trait IntoPressHandler<M>: sealed::Sealed<M> {
    /// Converts this handler into a [`TxHandler`] without re-boxing an existing one.
    fn into_tx_handler(self) -> TxHandler;
}

impl sealed::Sealed<sealed::Erased> for TxHandler {}
impl IntoPressHandler<sealed::Erased> for TxHandler {
    #[inline]
    fn into_tx_handler(self) -> TxHandler {
        self
    }
}

impl<S: 'static, F: Fn(&mut S) + 'static> sealed::Sealed<sealed::StateOnly<S>> for F {}
impl<S: 'static, F: Fn(&mut S) + 'static> IntoPressHandler<sealed::StateOnly<S>> for F {
    #[inline]
    fn into_tx_handler(self) -> TxHandler {
        TxHandler(Rc::new(move |s, _tx| self(downcast::<S>(s))))
    }
}

impl<S: 'static, F: Fn(&mut S, &mut Tx) + 'static> sealed::Sealed<sealed::StateTx<S>> for F {}
impl<S: 'static, F: Fn(&mut S, &mut Tx) + 'static> IntoPressHandler<sealed::StateTx<S>> for F {
    #[inline]
    fn into_tx_handler(self) -> TxHandler {
        TxHandler::new(self)
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, bool, &mut Tx)`.
///
/// Fits `on_focus_change_handler`, `chain_on_focus_change_handler`,
/// `on_focus_within_change_handler`, `chain_on_focus_within_change_handler`,
/// `on_hover_change_handler`, `chain_on_hover_change_handler`, `on_visible_handler`,
/// `on_window_focus_handler`, `on_step_limit_handler`, `on_spellcheck_handler`,
/// `on_drop_hover_handler`, `on_drop_rejected_hover_handler`, and `on_drop_hover_within_handler`.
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
/// `on_menu_bar_key_handler`, `key_layer_handler`, and `key_layer_up_handler`.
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
/// Fits `on_layout_handler`, `chain_on_layout_handler`, `on_screen_layout_handler`,
/// `on_drawn_layout_handler`, and `chain_on_drawn_layout_handler`.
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
/// Fits [`El::on_edit_handler`]. Lenses built with [`Self::new_opt`] or [`Self::from_erased_opt`]
/// may return `None` when the target [`TextEdit`] has gone away (for example a closed dialog or
/// removed row); the runtime then drops the event for that field without mutating state.
///
/// ```
/// use rune::{EditLens, TextEdit};
///
/// struct App { draft: TextEdit, note: Option<TextEdit> }
/// let _typed = EditLens::new(|s: &mut App| &mut s.draft);
/// let _fallible = EditLens::new_opt(|s: &mut App| s.note.as_mut());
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
        Self(Rc::new(edit_fn(move |s| Some(f(downcast::<S>(s))))))
    }

    /// Creates a fallible `EditLens` for state type `S`. Returning `None` declines the event or
    /// focus sync when the [`TextEdit`] no longer exists in `S`, as if the field were disabled.
    ///
    /// Wrap a capturing closure in [`edit_access_opt`](crate::edit_access_opt) if Rust needs help
    /// tying the returned borrow lifetime to `&mut S`.
    #[inline]
    pub fn new_opt<S: 'static>(
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    ) -> Self {
        Self(Rc::new(edit_fn(move |s| f(downcast::<S>(s)))))
    }

    /// Creates an `EditLens` directly over [`StateAccess`], tying the returned `&'a mut TextEdit`
    /// borrow to `StateAccess<'a>`.
    #[inline]
    pub fn from_erased(f: impl for<'a> Fn(StateAccess<'a>) -> &'a mut TextEdit + 'static) -> Self {
        Self(Rc::new(edit_fn(move |s| Some(f(StateAccess::new(s))))))
    }

    /// Creates a fallible `EditLens` directly over [`StateAccess`], tying the returned
    /// `Option<&'a mut TextEdit>` borrow to `StateAccess<'a>`.
    #[inline]
    pub fn from_erased_opt(
        f: impl for<'a> Fn(StateAccess<'a>) -> Option<&'a mut TextEdit> + 'static,
    ) -> Self {
        Self(Rc::new(edit_fn(move |s| f(StateAccess::new(s)))))
    }

    /// Projects the mutable [`TextEdit`] from `state`, preserving the `'a` borrow lifetime.
    ///
    /// # Panics
    ///
    /// Panics if a fallible lens (created with [`Self::new_opt`] or [`Self::from_erased_opt`])
    /// returns `None`. Use [`Self::try_call`] when the lens may decline.
    #[inline]
    pub fn call<'a>(&self, state: StateAccess<'a>) -> &'a mut TextEdit {
        match self.try_call(state) {
            Some(edit) => edit,
            None => panic!("EditLens returned None; use EditLens::try_call for fallible lenses"),
        }
    }

    /// Projects the mutable [`TextEdit`] from `state` if present, returning `None` when a
    /// fallible lens declines.
    #[inline]
    pub fn try_call<'a>(&self, state: StateAccess<'a>) -> Option<&'a mut TextEdit> {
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

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, PointerEvent, &mut Tx)`.
///
/// Fits `on_pointer_move_local_handler`, `on_secondary_press_local_handler`,
/// `chain_on_secondary_press_local_handler`, `on_drop_move_handler`, and
/// `on_drop_move_within_handler`.
#[derive(Clone)]
pub struct PointerHandler(pub(crate) PointerFn);

impl PointerHandler {
    /// Creates a `PointerHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, PointerEvent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(downcast::<S>(s), event, tx)))
    }

    /// Creates a state-independent `PointerHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(PointerEvent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, event, tx| f(event, tx)))
    }

    /// Creates a `PointerHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, PointerEvent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(StateAccess::new(s), event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: PointerEvent, tx: &mut Tx) {
        (self.0)(state.into_inner(), event, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PointerHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PointerHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &PhysicalInput, &mut Tx) -> bool`.
///
/// Fits `on_physical_input_handler`. Matching [`El::on_physical_input`](crate::El::on_physical_input),
/// [`Self::new`] uses a checked state cast and declines (`false`) when no reachable state slot
/// holds an `S`.
#[derive(Clone)]
pub struct PhysicalInputHandler(pub(crate) PhysicalInputFn);

impl PhysicalInputHandler {
    /// Creates a `PhysicalInputHandler` using a checked cast to `&mut S`, declining (`false`) on a
    /// state type mismatch (matching [`El::on_physical_input`](crate::El::on_physical_input)).
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &PhysicalInput, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| s.cast::<S>().is_some_and(|s| f(s, event, tx))))
    }

    /// Creates a state-independent `PhysicalInputHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&PhysicalInput, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, event, tx| f(event, tx)))
    }

    /// Creates a `PhysicalInputHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &PhysicalInput, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, event, tx| f(StateAccess::new(s), event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: &PhysicalInput, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), event, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PhysicalInputHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhysicalInputHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, WheelEvent, &mut Tx) -> bool`.
///
/// Fits `on_wheel_handler`.
#[derive(Clone)]
pub struct WheelHandler(pub(crate) WheelFn);

impl WheelHandler {
    /// Creates a `WheelHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, WheelEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(downcast::<S>(s), event, tx)))
    }

    /// Creates a state-independent `WheelHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(WheelEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, event, tx| f(event, tx)))
    }

    /// Creates a `WheelHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, WheelEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(StateAccess::new(s), event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: WheelEvent, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), event, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for WheelHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WheelHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, MagnifyEvent, &mut Tx) -> bool`.
///
/// Fits `on_magnify_handler`.
#[derive(Clone)]
pub struct MagnifyHandler(pub(crate) MagnifyFn);

impl MagnifyHandler {
    /// Creates a `MagnifyHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, MagnifyEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, event, tx| f(downcast::<S>(s), event, tx)))
    }

    /// Creates a state-independent `MagnifyHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(MagnifyEvent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, event, tx| f(event, tx)))
    }

    /// Creates a `MagnifyHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, MagnifyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, event, tx| f(StateAccess::new(s), event, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, event: MagnifyEvent, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), event, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for MagnifyHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MagnifyHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &str, accesskit::Action, &mut Tx) -> bool`.
///
/// Fits `on_a11y_action_handler`.
#[derive(Clone)]
pub struct A11yActionHandler(pub(crate) A11yActionFn);

impl A11yActionHandler {
    /// Creates an `A11yActionHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, &str, accesskit::Action, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, key, action, tx| f(downcast::<S>(s), key, action, tx)))
    }

    /// Creates a state-independent `A11yActionHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, accesskit::Action, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, key, action, tx| f(key, action, tx)))
    }

    /// Creates an `A11yActionHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &str, accesskit::Action, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, key, action, tx| f(StateAccess::new(s), key, action, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(
        &self,
        state: StateAccess<'_>,
        key: &str,
        action: accesskit::Action,
        tx: &mut Tx,
    ) -> bool {
        (self.0)(state.into_inner(), key, action, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for A11yActionHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("A11yActionHandler").finish_non_exhaustive()
    }
}
