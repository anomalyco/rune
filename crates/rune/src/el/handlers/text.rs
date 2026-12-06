//! Single-`Rc` type-erased handles and additive `El` setters for text-input hooks
//! (`on_input_press`, `on_input_paste`, `on_input_copy`, `on_pill_press`, `on_pill_secondary`,
//! `field_menu`), root clipboard paste (`on_paste`, `on_paste_content`), and inline link events
//! (`on_link`, `on_link_secondary`, `on_link_hover`).

use std::fmt;
use std::rc::Rc;

use crate::el::{
    El, FieldMenuBuildFn, FieldMenuPickFn, InputCopyFn, InputPasteFn, InputPress, InputPressFn,
    LinkFn, LinkHandlerFn, LinkHoverFn, LinkHoverHandlerFn, LinkSecondaryFn,
    LinkSecondaryHandlerFn, PasteFn, PillPressFn, PointerPress, Tx,
};
use crate::states::{StateAccess, downcast};
use crate::{ClipboardContent, FieldMenuContext, PopupMenu};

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

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &ClipboardContent, &mut Tx) -> bool`.
///
/// Fits [`El::on_input_paste_handler`].
#[derive(Clone)]
pub struct InputPasteHandler(pub(crate) InputPasteFn);

impl InputPasteHandler {
    /// Creates an `InputPasteHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, &ClipboardContent, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, content, tx| f(downcast::<S>(s), content, tx)))
    }

    /// Creates a state-independent `InputPasteHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&ClipboardContent, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, content, tx| f(content, tx)))
    }

    /// Creates an `InputPasteHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &ClipboardContent, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, content, tx| f(StateAccess::new(s), content, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, content: &ClipboardContent, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), content, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for InputPasteHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputPasteHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, bool, &mut Tx) -> Option<ClipboardContent>`.
///
/// Fits [`El::on_input_copy_handler`]. The `bool` argument is `true` for Cut and `false` for Copy.
#[derive(Clone)]
pub struct InputCopyHandler(pub(crate) InputCopyFn);

impl InputCopyHandler {
    /// Creates an `InputCopyHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, bool, &mut Tx) -> Option<ClipboardContent> + 'static,
    ) -> Self {
        Self(Rc::new(move |s, cut, tx| f(downcast::<S>(s), cut, tx)))
    }

    /// Creates a state-independent `InputCopyHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(bool, &mut Tx) -> Option<ClipboardContent> + 'static) -> Self {
        Self(Rc::new(move |_, cut, tx| f(cut, tx)))
    }

    /// Creates an `InputCopyHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, bool, &mut Tx) -> Option<ClipboardContent> + 'static,
    ) -> Self {
        Self(Rc::new(move |s, cut, tx| f(StateAccess::new(s), cut, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, cut: bool, tx: &mut Tx) -> Option<ClipboardContent> {
        (self.0)(state.into_inner(), cut, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for InputCopyHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputCopyHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &str, PointerPress, &mut Tx) -> bool`.
///
/// Fits [`El::on_pill_press_handler`] and [`El::on_pill_secondary_handler`].
#[derive(Clone)]
pub struct PillPressHandler(pub(crate) PillPressFn);

impl PillPressHandler {
    /// Creates a `PillPressHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, &str, PointerPress, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, press, tx| f(downcast::<S>(s), id, press, tx)))
    }

    /// Creates a state-independent `PillPressHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, PointerPress, &mut Tx) -> bool + 'static) -> Self {
        Self(Rc::new(move |_, id, press, tx| f(id, press, tx)))
    }

    /// Creates a `PillPressHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &str, PointerPress, &mut Tx) -> bool + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, press, tx| f(StateAccess::new(s), id, press, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, id: &str, press: PointerPress, tx: &mut Tx) -> bool {
        (self.0)(state.into_inner(), id, press, tx)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PillPressHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PillPressHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &FieldMenuContext, PopupMenu) -> PopupMenu`.
///
/// Fits [`El::field_menu_handler`].
#[derive(Clone)]
pub struct FieldMenuBuildHandler(pub(crate) FieldMenuBuildFn);

impl FieldMenuBuildHandler {
    /// Creates a `FieldMenuBuildHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, &FieldMenuContext, PopupMenu) -> PopupMenu + 'static,
    ) -> Self {
        Self(Rc::new(move |s, ctx, menu| f(downcast::<S>(s), ctx, menu)))
    }

    /// Creates a state-independent `FieldMenuBuildHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&FieldMenuContext, PopupMenu) -> PopupMenu + 'static) -> Self {
        Self(Rc::new(move |_, ctx, menu| f(ctx, menu)))
    }

    /// Creates a `FieldMenuBuildHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &FieldMenuContext, PopupMenu) -> PopupMenu + 'static,
    ) -> Self {
        Self(Rc::new(move |s, ctx, menu| f(StateAccess::new(s), ctx, menu)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(
        &self,
        state: StateAccess<'_>,
        ctx: &FieldMenuContext,
        menu: PopupMenu,
    ) -> PopupMenu {
        (self.0)(state.into_inner(), ctx, menu)
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for FieldMenuBuildHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldMenuBuildHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &str, &FieldMenuContext, &mut Tx)`.
///
/// Fits [`El::field_menu_handler`].
#[derive(Clone)]
pub struct FieldMenuPickHandler(pub(crate) FieldMenuPickFn);

impl FieldMenuPickHandler {
    /// Creates a `FieldMenuPickHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(
        f: impl Fn(&mut S, &str, &FieldMenuContext, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, ctx, tx| f(downcast::<S>(s), id, ctx, tx)))
    }

    /// Creates a state-independent `FieldMenuPickHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, &FieldMenuContext, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, id, ctx, tx| f(id, ctx, tx)))
    }

    /// Creates a `FieldMenuPickHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &str, &FieldMenuContext, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, id, ctx, tx| f(StateAccess::new(s), id, ctx, tx)))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(
        &self,
        state: StateAccess<'_>,
        id: &str,
        ctx: &FieldMenuContext,
        tx: &mut Tx,
    ) {
        (self.0)(state.into_inner(), id, ctx, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for FieldMenuPickHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldMenuPickHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &str, &mut Tx)`.
///
/// Fits [`El::on_paste_handler`]. Stores the element's internal `PasteFn` single-`Rc` directly
/// (ignoring rich-only clipboards without plain text during dispatch, matching [`El::on_paste`])
/// so installing it performs zero extra `Rc` allocation.
#[derive(Clone)]
pub struct PasteHandler(pub(crate) InputPasteFn);

impl PasteHandler {
    /// Creates a `PasteHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, content, tx| {
            content.has_plain() && {
                f(downcast::<S>(s), content.text(), tx);
                true
            }
        }))
    }

    /// Creates a state-independent `PasteHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, content, tx| {
            content.has_plain() && {
                f(content.text(), tx);
                true
            }
        }))
    }

    /// Creates a `PasteHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &str, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, content, tx| {
            content.has_plain() && {
                f(StateAccess::new(s), content.text(), tx);
                true
            }
        }))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, text: &str, tx: &mut Tx) {
        let content = ClipboardContent::new(text);
        (self.0)(state.into_inner(), &content, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PasteHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasteHandler").finish_non_exhaustive()
    }
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &ClipboardContent, &mut Tx)`.
///
/// Fits [`El::on_paste_content_handler`]. Stores the element's internal `PasteFn` single-`Rc`
/// directly so installing it performs zero extra `Rc` allocation.
#[derive(Clone)]
pub struct PasteContentHandler(pub(crate) InputPasteFn);

impl PasteContentHandler {
    /// Creates a `PasteContentHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &ClipboardContent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |s, content, tx| {
            f(downcast::<S>(s), content, tx);
            true
        }))
    }

    /// Creates a state-independent `PasteContentHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&ClipboardContent, &mut Tx) + 'static) -> Self {
        Self(Rc::new(move |_, content, tx| {
            f(content, tx);
            true
        }))
    }

    /// Creates a `PasteContentHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(
        f: impl Fn(StateAccess<'_>, &ClipboardContent, &mut Tx) + 'static,
    ) -> Self {
        Self(Rc::new(move |s, content, tx| {
            f(StateAccess::new(s), content, tx);
            true
        }))
    }

    /// Invokes this handler using an active [`StateAccess`] (for composing synthesized handlers).
    #[inline]
    pub fn call(&self, state: StateAccess<'_>, content: &ClipboardContent, tx: &mut Tx) {
        (self.0)(state.into_inner(), content, tx);
    }

    /// Returns `true` when `self` and `other` share the same underlying `Rc` allocation.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for PasteContentHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasteContentHandler").finish_non_exhaustive()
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

    /// [`El::on_input_paste`] accepting a pre-erased [`InputPasteHandler`] without an extra `Rc`
    /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
    #[inline]
    pub fn on_input_paste_handler(mut self, handler: InputPasteHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.paste = Some(handler.0);
        }
        self
    }

    /// [`El::on_input_copy`] accepting a pre-erased [`InputCopyHandler`] without an extra `Rc`
    /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
    #[inline]
    pub fn on_input_copy_handler(mut self, handler: InputCopyHandler) -> Self {
        if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            input.copy = Some(handler.0);
        }
        self
    }

    /// [`El::on_pill_press`] accepting a pre-erased [`PillPressHandler`] without an extra `Rc`
    /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
    #[inline]
    pub fn on_pill_press_handler(mut self, handler: PillPressHandler) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.on_pill_press = Some(handler.0);
        }
        self
    }

    /// [`El::on_pill_secondary`] accepting a pre-erased [`PillPressHandler`] without an extra `Rc`
    /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
    #[inline]
    pub fn on_pill_secondary_handler(mut self, handler: PillPressHandler) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.on_pill_secondary = Some(handler.0);
        }
        self
    }

    /// [`El::field_menu`] accepting pre-erased [`FieldMenuBuildHandler`] and
    /// [`FieldMenuPickHandler`] handles without extra `Rc` allocations. No-op when this element is
    /// not a [`text_input`](crate::text_input).
    #[inline]
    pub fn field_menu_handler(
        mut self,
        build: FieldMenuBuildHandler,
        on_pick: FieldMenuPickHandler,
    ) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.field_menu = Some((build.0, on_pick.0));
        }
        self
    }

    /// [`El::on_paste`] accepting a pre-erased [`PasteHandler`] without an extra `Rc` allocation.
    #[inline]
    pub fn on_paste_handler(mut self, handler: PasteHandler) -> Self {
        self.handlers.on_paste = Some(PasteFn { rich: false, call: handler.0 });
        self
    }

    /// [`El::on_paste_content`] accepting a pre-erased [`PasteContentHandler`] without an extra
    /// `Rc` allocation. Replaces any prior `on_paste` / `on_paste_handler` on the same element.
    #[inline]
    pub fn on_paste_content_handler(mut self, handler: PasteContentHandler) -> Self {
        self.handlers.on_paste = Some(PasteFn { rich: true, call: handler.0 });
        self
    }
}

#[cfg(test)]
#[path = "erased_field_tests.rs"]
mod erased_field_tests;
