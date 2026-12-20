//! Single-`Rc` type-erased handles and additive `El` setters for text-input hooks
//! (`on_input_press`, `on_input_paste`, `on_input_copy`, `on_pill_press`, `on_pill_secondary`,
//! `field_menu`), root clipboard paste (`on_paste`, `on_paste_content`), and inline link events
//! (`on_link`, `on_link_secondary`, `on_link_hover`, `on_link_focus`).

use std::rc::Rc;

use crate::el::{
    El, FieldMenuBuildFn, FieldMenuPickFn, HoverOffsetFn, HoverOffsetHandlerFn, InputCopyFn,
    InputPasteFn, InputPress, InputPressFn, LinkFn, LinkFocusFn, LinkFocusHandlerFn, LinkHandlerFn,
    LinkHoverFn, LinkHoverHandlerFn, LinkSecondaryFn, LinkSecondaryHandlerFn, PasteFn, PillPressFn,
    PointerPress, Tx,
};
use crate::states::{StateAccess, downcast};
use crate::{ClipboardContent, FieldMenuContext, PopupMenu};

use super::handles::{define_erased_cached_handler, impl_erased_handler_debug};
use super::zst_cache::{CachedHandler, HandleAny, HandleFromErased, HandleNew};
use super::setters::el_handler_setters;

define_erased_cached_handler! {
    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &InputPress, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_input_press_handler`].
    "an" InputPressHandler(InputPressFn): fn(press: &InputPress, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &str, &mut Tx)`.
    ///
    /// Fits [`El::on_link_handler`].
    "a" LinkHandler(LinkHandlerFn): fn(id: &str, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &str, PointerPress, &mut Tx)`.
    ///
    /// Fits [`El::on_link_secondary_handler`].
    "a" LinkSecondaryHandler(LinkSecondaryHandlerFn): fn(id: &str, press: PointerPress, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx)`.
    ///
    /// Fits [`El::on_link_hover_handler`].
    "a" LinkHoverHandler(LinkHoverHandlerFn): fn(id: Option<&str>, rect: Option<[f32; 4]>, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx)`.
    ///
    /// Fits [`El::on_link_focus_handler`].
    "a" LinkFocusHandler(LinkFocusHandlerFn): fn(id: Option<&str>, rect: Option<[f32; 4]>, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, Option<usize>, &mut Tx)`.
    ///
    /// Fits [`El::on_hover_offset_handler`].
    "a" HoverOffsetHandler(HoverOffsetHandlerFn): fn(offset: Option<usize>, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &ClipboardContent, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_input_paste_handler`].
    "an" InputPasteHandler(InputPasteFn): fn(content: &ClipboardContent, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, bool, &mut Tx) -> Option<ClipboardContent>`.
    ///
    /// Fits [`El::on_input_copy_handler`]. The `bool` argument is `true` for Cut and `false` for Copy.
    "an" InputCopyHandler(InputCopyFn): fn(cut: bool, tx: &mut Tx) -> Option<ClipboardContent>;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &str, PointerPress, &mut Tx) -> bool`.
    ///
    /// Fits [`El::on_pill_press_handler`] and [`El::on_pill_secondary_handler`].
    "a" PillPressHandler(PillPressFn): fn(id: &str, press: PointerPress, tx: &mut Tx) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &FieldMenuContext, PopupMenu) -> PopupMenu`.
    ///
    /// Fits [`El::field_menu_handler`].
    "a" FieldMenuBuildHandler(FieldMenuBuildFn): fn(ctx: &FieldMenuContext, menu: PopupMenu) -> PopupMenu;

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &str, &FieldMenuContext, &mut Tx)`.
    ///
    /// Fits [`El::field_menu_handler`].
    "a" FieldMenuPickHandler(FieldMenuPickFn): fn(id: &str, ctx: &FieldMenuContext, tx: &mut Tx);
}

/// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &str, &mut Tx)`.
///
/// Fits [`El::on_paste_handler`]. Stores the element's internal `PasteFn` single-`Rc` directly
/// (ignoring rich-only clipboards without plain text during dispatch, matching [`El::on_paste`])
/// so installing it performs zero extra `Rc` allocation.
#[derive(Clone)]
pub struct PasteHandler(#[doc(hidden)] pub InputPasteFn);

impl PasteHandler {
    /// Creates a `PasteHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<InputPasteFn as CachedHandler>::get_or_init::<(Self, HandleNew), S, _>(
            f,
            |f| -> InputPasteFn {
                Rc::new(move |s, content, tx| {
                    content.has_plain() && {
                        f(downcast::<S>(s), content.text(), tx);
                        true
                    }
                })
            },
        ))
    }

    /// Creates a state-independent `PasteHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&str, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<InputPasteFn as CachedHandler>::get_or_init::<(Self, HandleAny), (), _>(
            f,
            |f| -> InputPasteFn {
                Rc::new(move |_, content, tx| {
                    content.has_plain() && {
                        f(content.text(), tx);
                        true
                    }
                })
            },
        ))
    }

    /// Creates a `PasteHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &str, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<InputPasteFn as CachedHandler>::get_or_init::<(Self, HandleFromErased), (), _>(
            f,
            |f| -> InputPasteFn {
                Rc::new(move |s, content, tx| {
                    content.has_plain() && {
                        f(StateAccess::new(s), content.text(), tx);
                        true
                    }
                })
            },
        ))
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

impl_erased_handler_debug!(PasteHandler);

/// Opaque, cheaply cloneable single-`Rc` handler with signature
/// `(&mut S, &ClipboardContent, &mut Tx)`.
///
/// Fits [`El::on_paste_content_handler`]. Stores the element's internal `PasteFn` single-`Rc`
/// directly so installing it performs zero extra `Rc` allocation.
#[derive(Clone)]
pub struct PasteContentHandler(#[doc(hidden)] pub InputPasteFn);

impl PasteContentHandler {
    /// Creates a `PasteContentHandler` that downcasts the active state to `&mut S`.
    #[inline]
    pub fn new<S: 'static>(f: impl Fn(&mut S, &ClipboardContent, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<InputPasteFn as CachedHandler>::get_or_init::<(Self, HandleNew), S, _>(
            f,
            |f| -> InputPasteFn {
                Rc::new(move |s, content, tx| {
                    f(downcast::<S>(s), content, tx);
                    true
                })
            },
        ))
    }

    /// Creates a state-independent `PasteContentHandler` that works in any app.
    #[inline]
    pub fn any(f: impl Fn(&ClipboardContent, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<InputPasteFn as CachedHandler>::get_or_init::<(Self, HandleAny), (), _>(
            f,
            |f| -> InputPasteFn {
                Rc::new(move |_, content, tx| {
                    f(content, tx);
                    true
                })
            },
        ))
    }

    /// Creates a `PasteContentHandler` operating directly on [`StateAccess`].
    #[inline]
    pub fn from_erased(f: impl Fn(StateAccess<'_>, &ClipboardContent, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation();
        Self(<InputPasteFn as CachedHandler>::get_or_init::<(Self, HandleFromErased), (), _>(
            f,
            |f| -> InputPasteFn {
                Rc::new(move |s, content, tx| {
                    f(StateAccess::new(s), content, tx);
                    true
                })
            },
        ))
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

impl_erased_handler_debug!(PasteContentHandler);

impl El {
    el_handler_setters! {
        /// [`El::on_input_press`] accepting a pre-erased [`InputPressHandler`] without an extra `Rc`
        /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
        [input] on_input_press_handler(handler: InputPressHandler) => on_input_press;

        /// [`El::on_link`] accepting a pre-erased [`LinkHandler`] without an extra `Rc` allocation.
        /// No-op when this element has no text content.
        [text_cold(LinkFn)] on_link_handler(handler: LinkHandler) => on_link;

        /// [`El::on_link_secondary`] accepting a pre-erased [`LinkSecondaryHandler`] without an extra
        /// `Rc` allocation. No-op when this element has no text content.
        [text_cold(LinkSecondaryFn)] on_link_secondary_handler(handler: LinkSecondaryHandler) => on_link_secondary;

        /// [`El::on_link_hover`] accepting a pre-erased [`LinkHoverHandler`] without an extra `Rc`
        /// allocation. No-op when this element has no text content.
        [text_cold(LinkHoverFn)] on_link_hover_handler(handler: LinkHoverHandler) => on_link_hover;

        /// [`El::on_link_focus`] accepting a pre-erased [`LinkFocusHandler`] without an extra `Rc`
        /// allocation. No-op when this element has no text content.
        [text_cold(LinkFocusFn)] on_link_focus_handler(handler: LinkFocusHandler) => on_link_focus;

        /// [`El::on_hover_offset`] accepting a pre-erased [`HoverOffsetHandler`] without an extra
        /// `Rc` allocation. No-op when this element has no text content.
        [text_cold(HoverOffsetFn)] on_hover_offset_handler(handler: HoverOffsetHandler) => on_hover_offset;

        /// [`El::on_input_paste`] accepting a pre-erased [`InputPasteHandler`] without an extra `Rc`
        /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
        [@iso input] on_input_paste_handler(handler: InputPasteHandler) => paste;

        /// [`El::on_input_copy`] accepting a pre-erased [`InputCopyHandler`] without an extra `Rc`
        /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
        [@iso input] on_input_copy_handler(handler: InputCopyHandler) => copy;

        /// [`El::on_pill_press`] accepting a pre-erased [`PillPressHandler`] without an extra `Rc`
        /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
        [input] on_pill_press_handler(handler: PillPressHandler) => on_pill_press;

        /// [`El::on_pill_secondary`] accepting a pre-erased [`PillPressHandler`] without an extra `Rc`
        /// allocation. No-op when this element is not a [`text_input`](crate::text_input).
        [input] on_pill_secondary_handler(handler: PillPressHandler) => on_pill_secondary;
    }

    /// [`El::field_menu`] accepting pre-erased [`FieldMenuBuildHandler`] and
    /// [`FieldMenuPickHandler`] handles without extra `Rc` allocations. No-op when this element is
    /// not a [`text_input`](crate::text_input).
    #[inline(never)]
    pub fn field_menu_handler(
        mut self,
        build: FieldMenuBuildHandler,
        on_pick: FieldMenuPickHandler,
    ) -> Self {
        crate::el::used::mark_edit();
        if let Some(inp) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            inp.field_menu = Some((build.0, on_pick.0));
        }
        self
    }

    /// On the root (or modal root), handle paste when no text field is focused.
    /// Native clipboard reads are asynchronous. Script `paste` uses the same handler.
    /// It hears the plain text; [`El::on_paste_content`] hears every form.
    #[inline]
    pub fn on_paste<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.on_paste_handler(PasteHandler::new(f))
    }

    /// [`El::on_paste`] with everything the clipboard held: plain text and, when the source
    /// offered them, sanitised HTML and RTF. Replaces an `on_paste` on the same element.
    #[inline]
    pub fn on_paste_content<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::ClipboardContent, &mut Tx) + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.on_paste_content_handler(PasteContentHandler::new(f))
    }

    /// [`El::on_paste`] accepting a pre-erased [`PasteHandler`] without an extra `Rc` allocation.
    #[inline(never)]
    pub fn on_paste_handler(mut self, handler: PasteHandler) -> Self {
        rune_core::render_used::mark_layer_isolation(); crate::el::used::mark_clipboard();
        self.handlers.on_paste = Some(PasteFn {
            rich: false,
            call: handler.0,
        });
        self
    }

    /// [`El::on_paste_content`] accepting a pre-erased [`PasteContentHandler`] without an extra
    /// `Rc` allocation. Replaces any prior `on_paste` / `on_paste_handler` on the same element.
    #[inline(never)]
    pub fn on_paste_content_handler(mut self, handler: PasteContentHandler) -> Self {
        rune_core::render_used::mark_layer_isolation(); crate::el::used::mark_clipboard();
        self.handlers.on_paste = Some(PasteFn {
            rich: true,
            call: handler.0,
        });
        self
    }
}
