//! Single-`Rc` type-erased handles and additive `El` setters for text-input pre-press interception
//! (`on_input_press`) and inline link events (`on_link`, `on_link_secondary`, `on_link_hover`).

use std::fmt;
use std::rc::Rc;

use crate::el::{
    El, InputPress, InputPressFn, LinkFn, LinkHandlerFn, LinkHoverFn, LinkHoverHandlerFn,
    LinkSecondaryFn, LinkSecondaryHandlerFn, PointerPress, Tx,
};
use crate::states::{StateAccess, downcast};

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &InputPress, &mut Tx) -> bool`.
///
/// Fits [`El::on_input_press_handler`].
#[derive(Clone)]
pub struct InputPressHandler(pub(crate) InputPressFn);

impl InputPressHandler {
    /// Creates an `InputPressHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &InputPress, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |s, press, tx| f(downcast::<S>(s), press, tx)))
    }

    /// Creates a state-independent `InputPressHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&InputPress, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, press, tx| f(press, tx)))
    }

    /// Creates an `InputPressHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &InputPress, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, press, tx| f(StateAccess::new(s), press, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, press: &InputPress, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), press, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for InputPressHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputPressHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &str, &mut Tx)`.
///
/// Fits [`El::on_link_handler`].
#[derive(Clone)]
pub struct LinkHandler(pub(crate) LinkHandlerFn);

impl LinkHandler {
    /// Creates a `LinkHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, id, tx| f(downcast::<S>(s), id, tx)))
    }

    /// Creates a state-independent `LinkHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, id, tx| f(id, tx)))
    }

    /// Creates a `LinkHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, id, tx| f(StateAccess::new(s), id, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, id: &str, tx: &mut Tx) {
        (self.0)(state.into_inner(), id, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for LinkHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &str, PointerPress, &mut Tx)`.
///
/// Fits [`El::on_link_secondary_handler`].
#[derive(Clone)]
pub struct LinkSecondaryHandler(pub(crate) LinkSecondaryHandlerFn);

impl LinkSecondaryHandler {
    /// Creates a `LinkSecondaryHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, id, press, tx| f(downcast::<S>(s), id, press, tx)))
    }

    /// Creates a state-independent `LinkSecondaryHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, PointerPress, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, id, press, tx| f(id, press, tx)))
    }

    /// Creates a `LinkSecondaryHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &str, PointerPress, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, press, tx| f(StateAccess::new(s), id, press, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, id: &str, press: PointerPress, tx: &mut Tx) {
        (self.0)(state.into_inner(), id, press, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for LinkSecondaryHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkSecondaryHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx)`.
///
/// Fits [`El::on_link_hover_handler`].
#[derive(Clone)]
pub struct LinkHoverHandler(pub(crate) LinkHoverHandlerFn);

impl LinkHoverHandler {
    /// Creates a `LinkHoverHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, rect, tx| f(downcast::<S>(s), id, rect, tx)))
    }

    /// Creates a state-independent `LinkHoverHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, id, rect, tx| f(id, rect, tx)))
    }

    /// Creates a `LinkHoverHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, rect, tx| f(StateAccess::new(s), id, rect, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(
        &self,
        state: StateAccess<'_>,
        id: Option<&str>,
        rect: Option<[f32; 4]>,
        tx: &mut Tx,
    ) {
        (self.0)(state.into_inner(), id, rect, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for LinkHoverHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkHoverHandler").finish_non_exhaustive()
    }
}

impl El {
    /// [`El::on_input_press`] accepting a pre-erased [`InputPressHandler`] without an extra `Rc`
    /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
    #[inline]
    pub fn on_input_press_handler(mut self, handler: InputPressHandler) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.on_input_press = Some(handler.0);
        }
        self
    }

    /// [`El::on_link`] accepting a pre-erased [`LinkHandler`] without an extra `Rc` allocation.
    /// No-op when this element has no text content.
    #[inline]
    pub fn on_link_handler(mut self, handler: LinkHandler) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link = Some(LinkFn(handler.0));
        }
        self
    }

    /// [`El::on_link_secondary`] accepting a pre-erased [`LinkSecondaryHandler`] without an extra
    /// `Rc` allocation. No-op when this element has no text content.
    #[inline]
    pub fn on_link_secondary_handler(mut self, handler: LinkSecondaryHandler) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_secondary = Some(LinkSecondaryFn(handler.0));
        }
        self
    }

    /// [`El::on_link_hover`] accepting a pre-erased [`LinkHoverHandler`] without an extra `Rc`
    /// allocation. No-op when this element has no text content.
    #[inline]
    pub fn on_link_hover_handler(mut self, handler: LinkHoverHandler) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_hover = Some(LinkHoverFn(handler.0));
        }
        self
    }
}
