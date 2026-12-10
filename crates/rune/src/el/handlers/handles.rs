//! Public type-erased, single-`Rc` handler handles.
//!
//! Component libraries can accept concrete handle types (`TxHandler`, `BoolHandler`, `KeyHandler`,
//! `DragHandler`, `LayoutHandler`, `StepHandler`, `ValueHandler`, `EditLens`, `PointerHandler`,
//! `PhysicalInputHandler`, `WheelHandler`, `MagnifyHandler`, `A11yActionHandler`) instead of
//! monomorphizing widget builders over an application state type `S` or double-wrapping closures
//! in a second `Rc`. Each handle stores the exact `Rc<dyn Fn(...)>` representation that `El`
//! already keeps internally, so installing a handle moves or clones that single `Rc` directly into
//! the element's handler slot with zero extra allocation or dynamic dispatch.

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

macro_rules! impl_erased_handler_debug {
    ($Name:ident) => {
        impl std::fmt::Debug for $Name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($Name)).finish_non_exhaustive()
            }
        }
    };
}

macro_rules! impl_erased_handler_tail {
    ($article:literal $Name:ident : fn($($arg:ident : $ArgTy:ty),*) $(-> $Ret:ty)?) => {
        #[doc = concat!("Creates a state-independent `", stringify!($Name), "` that works in any app.")]
        #[inline]
        pub fn any(f: impl Fn($($ArgTy),*) $(-> $Ret)? + 'static) -> Self {
            Self(std::rc::Rc::new(move |_ $(, $arg)*| f($($arg),*)))
        }

        #[doc = concat!("Creates ", $article, " `", stringify!($Name), "` operating directly on [`StateAccess`](crate::StateAccess).")]
        #[inline]
        pub fn from_erased(
            f: impl Fn(crate::states::StateAccess<'_> $(, $ArgTy)*) $(-> $Ret)? + 'static,
        ) -> Self {
            Self(std::rc::Rc::new(move |s $(, $arg)*| {
                f(crate::states::StateAccess::new(s) $(, $arg)*)
            }))
        }

        /// Invokes this handler using an active [`StateAccess`](crate::StateAccess) (for composing synthesized handlers).
        #[inline]
        pub fn call(
            &self,
            state: crate::states::StateAccess<'_> $(, $arg: $ArgTy)*
        ) $(-> $Ret)? {
            (self.0)(state.into_inner() $(, $arg)*)
        }

        /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
        #[inline]
        pub fn ptr_eq(&self, other: &Self) -> bool {
            std::rc::Rc::ptr_eq(&self.0, &other.0)
        }
    };
}

macro_rules! define_erased_handler {
    ($(
        $(#[$meta:meta])*
        $article:literal $Name:ident ($Inner:ty) : fn($($arg:ident : $ArgTy:ty),*) $(-> $Ret:ty)?;
    )*) => {
        $(
            $(#[$meta])*
            #[derive(Clone)]
            pub struct $Name(pub(crate) $Inner);

            impl $Name {
                #[doc = concat!("Creates ", $article, " `", stringify!($Name), "` that downcasts the active state to `&mut S`.")]
                #[inline]
                pub fn new<S: 'static>(
                    f: impl Fn(&mut S $(, $ArgTy)*) $(-> $Ret)? + 'static,
                ) -> Self {
                    Self(std::rc::Rc::new(move |s $(, $arg)*| {
                        f(crate::states::downcast::<S>(s) $(, $arg)*)
                    }))
                }

                crate::el::handlers::handles::impl_erased_handler_tail!(
                    $article $Name : fn($($arg : $ArgTy),*) $(-> $Ret)?
                );
            }

            crate::el::handlers::handles::impl_erased_handler_debug!($Name);
        )*
    };
}

macro_rules! define_erased_ref_handler {
    ($(
        $(#[$meta:meta])*
        $article:literal $Name:ident ($Inner:ty) : fn($($arg:ident : $ArgTy:ty),*) $(-> $Ret:ty)?;
    )*) => {
        $(
            $(#[$meta])*
            #[derive(Clone)]
            pub struct $Name(pub(crate) $Inner);

            impl $Name {
                #[doc = concat!("Creates ", $article, " `", stringify!($Name), "` that downcasts the active state to `&S`.")]
                #[inline]
                pub fn new<S: 'static>(
                    f: impl Fn(&S $(, $ArgTy)*) $(-> $Ret)? + 'static,
                ) -> Self {
                    Self(std::rc::Rc::new(move |s $(, $arg)*| {
                        f(crate::states::downcast_ref::<S>(s) $(, $arg)*)
                    }))
                }

                #[doc = concat!("Creates a state-independent `", stringify!($Name), "` that works in any app.")]
                #[inline]
                pub fn any(f: impl Fn($($ArgTy),*) $(-> $Ret)? + 'static) -> Self {
                    Self(std::rc::Rc::new(move |_ $(, $arg)*| f($($arg),*)))
                }

                #[doc = concat!("Creates ", $article, " `", stringify!($Name), "` operating directly on read-only [`StateRef`](crate::StateRef).")]
                #[inline]
                pub fn from_erased(
                    f: impl Fn(crate::states::StateRef<'_> $(, $ArgTy)*) $(-> $Ret)? + 'static,
                ) -> Self {
                    Self(std::rc::Rc::new(move |s $(, $arg)*| {
                        f(crate::states::StateRef::new(s) $(, $arg)*)
                    }))
                }

                /// Invokes this handler using an active [`StateRef`](crate::StateRef) (for composing synthesized handlers).
                #[inline]
                pub fn call(
                    &self,
                    state: crate::states::StateRef<'_> $(, $arg: $ArgTy)*
                ) $(-> $Ret)? {
                    (self.0)(state.into_inner() $(, $arg)*)
                }

                /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
                #[inline]
                pub fn ptr_eq(&self, other: &Self) -> bool {
                    std::rc::Rc::ptr_eq(&self.0, &other.0)
                }
            }

            crate::el::handlers::handles::impl_erased_handler_debug!($Name);
        )*
    };
}

pub(super) use {
    define_erased_handler, define_erased_ref_handler, impl_erased_handler_debug,
    impl_erased_handler_tail,
};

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

    impl_erased_handler_tail!("a" TxHandler: fn(tx: &mut Tx));
}

impl_erased_handler_debug!(TxHandler);

/// Opaque, cheaply cloneable single-`Rc` mutable projection to a [`TextEdit`] in app state.
///
/// Fits [`El::on_edit_handler`](crate::El::on_edit_handler). Lenses built with [`Self::new_opt`]
/// or [`Self::from_erased_opt`] may return `None` when the target [`TextEdit`] has gone away (for
/// example a closed dialog or removed row); the runtime then drops the event for that field
/// without mutating state.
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
    #[track_caller]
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

impl_erased_handler_debug!(EditLens);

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
        Self(Rc::new(move |s, event, tx| {
            s.cast::<S>().is_some_and(|s| f(s, event, tx))
        }))
    }

    impl_erased_handler_tail!("a" PhysicalInputHandler: fn(event: &PhysicalInput, tx: &mut Tx) -> bool);
}

impl_erased_handler_debug!(PhysicalInputHandler);

define_erased_handler! {
    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, bool, &mut Tx)`.
    ///
    /// Fits `on_focus_change_handler`, `chain_on_focus_change_handler`,
    /// `on_focus_within_change_handler`, `chain_on_focus_within_change_handler`,
    /// `on_hover_change_handler`, `chain_on_hover_change_handler`, `on_visible_handler`,
    /// `on_window_focus_handler`, `on_step_limit_handler`, `on_spellcheck_handler`,
    /// `on_drop_hover_handler`, `on_drop_rejected_hover_handler`, and `on_drop_hover_within_handler`.
    "a" BoolHandler(WindowFocusFn): fn(value: bool, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &KeyEvent, &mut Tx) -> bool`.
    ///
    /// Fits `on_key_handler`, `chain_on_key_handler`, `on_key_preview_handler`,
    /// `chain_on_key_preview_handler`, `on_key_up_handler`, `on_input_key_handler`,
    /// `on_menu_bar_key_handler`, `key_layer_handler`, and `key_layer_up_handler`.
    "a" KeyHandler(InputKeyFn): fn(event: &KeyEvent, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &mut Drag, &mut Tx)`.
    ///
    /// Fits `on_drag_handler` and `on_edge_drag_handler`.
    "a" DragHandler(DragFn): fn(drag: &mut Drag, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, [f32; 4], &mut Tx)`.
    ///
    /// Fits `on_layout_handler`, `chain_on_layout_handler`, `on_screen_layout_handler`,
    /// `on_drawn_layout_handler`, and `chain_on_drawn_layout_handler`.
    "a" LayoutHandler(LayoutTxFn): fn(rect: [f32; 4], tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, i32, &mut Tx)`.
    ///
    /// Fits `on_step_handler`.
    "a" StepHandler(StepFn): fn(delta: i32, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, f64, &mut Tx)`.
    ///
    /// Fits `on_set_value_handler`.
    "a" ValueHandler(SetValueFn): fn(value: f64, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, PointerEvent, &mut Tx)`.
    ///
    /// Fits `on_pointer_move_local_handler`, `on_secondary_press_local_handler`,
    /// `chain_on_secondary_press_local_handler`, `on_drop_move_handler`, and
    /// `on_drop_move_within_handler`.
    "a" PointerHandler(PointerFn): fn(event: PointerEvent, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, WheelEvent, &mut Tx) -> bool`.
    ///
    /// Fits `on_wheel_handler`.
    "a" WheelHandler(WheelFn): fn(event: WheelEvent, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, MagnifyEvent, &mut Tx) -> bool`.
    ///
    /// Fits `on_magnify_handler`.
    "a" MagnifyHandler(MagnifyFn): fn(event: MagnifyEvent, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &str, accesskit::Action, &mut Tx) -> bool`.
    ///
    /// Fits `on_a11y_action_handler`.
    "an" A11yActionHandler(A11yActionFn): fn(key: &str, action: accesskit::Action, tx: &mut Tx) -> bool;
}
