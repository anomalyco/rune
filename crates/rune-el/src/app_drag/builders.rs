//! [`El`] builders for in-app drag sources and payload drop targets.

use super::*;
use crate::states::{downcast, downcast_ref};

impl El {
    #[inline(never)]
    fn set_app_drag_payload_inner(mut self, payload: PayloadBuildFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.app_drag.get_or_insert_default().payload = Some(payload);
        self
    }

    #[inline(never)]
    fn set_app_drag_fixed_payload_inner(mut self, payload: DragPayload) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.app_drag.get_or_insert_default().payload =
            Some(Rc::new(move |_| Some(payload.clone())));
        self
    }

    #[inline(never)]
    fn set_drag_preview_inner(mut self, preview: PreviewBuildFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.app_drag.get_or_insert_default().preview_el = Some(preview);
        self
    }

    #[inline(never)]
    fn set_drag_preview_label_inner(mut self, label: String) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview.label = Some(label);
        self
    }

    #[inline(never)]
    fn set_payload_drag_start_inner(mut self, f: PayloadDragStartFn) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_start = Some(f);
        self
    }

    #[inline(never)]
    fn set_payload_drag_end_inner(mut self, f: PayloadDragEndFn) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_end = Some(f);
        self
    }

    #[inline(never)]
    fn set_accepts_payload_inner(mut self, f: AcceptsPayloadFn) -> Self {
        self.handlers.app_drop.get_or_insert_default().accepts = Some(f);
        self
    }

    #[inline(never)]
    fn set_payload_hover_inner(mut self, f: PayloadHoverFn) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_hover = Some(f);
        self
    }

    #[inline(never)]
    fn set_payload_drop_inner(mut self, f: PayloadDropFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.app_drop.get_or_insert_default().drops.set_untyped(f);
        self
    }

    #[inline(never)]
    fn insert_payload_drop_typed_inner(mut self, type_id: TypeId, f: PayloadDropFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.app_drop.get_or_insert_default().drops.insert_typed(type_id, f);
        self
    }

    /// Makes this element an in-app drag source carrying a typed [`DragPayload`].
    ///
    /// Once a primary press on this element travels past [`El::drag_threshold`] (default
    /// [`crate::drag_out::DRAG_THRESHOLD`]), `f` reads the app state and returns `Some(payload)`
    /// to begin an in-app drag session (or `None` to leave the press as an ordinary press).
    /// Releasing before the threshold still fires [`El::on_press`].
    ///
    /// Active sessions are shared across windows of the same Rune process, so dragging into
    /// another window delivers [`El::on_payload_hover`] and [`El::on_payload_drop`] to its
    /// accepting targets.
    pub fn on_drag_payload<S: 'static>(
        self,
        f: impl Fn(&S) -> Option<DragPayload> + 'static,
    ) -> Self {
        self.set_app_drag_payload_inner(Rc::new(move |s| f(downcast_ref::<S>(s))))
    }

    /// Alias for [`El::on_drag_payload`]: marks this element draggable with a state-derived
    /// [`DragPayload`].
    pub fn draggable<S: 'static>(
        self,
        f: impl Fn(&S) -> Option<DragPayload> + 'static,
    ) -> Self {
        self.on_drag_payload(f)
    }

    /// Marks this element draggable with a fixed typed payload `payload`.
    ///
    /// Equivalent to [`El::on_drag_payload`] returning `Some(DragPayload::new(payload))`, cloning
    /// the `Arc`-backed payload each time a drag begins.
    pub fn drag_payload<T: Any + Send + Sync + 'static>(self, payload: T) -> Self {
        self.set_app_drag_fixed_payload_inner(DragPayload::new(payload))
    }

    /// Supplies a custom preview element drawn in a raised, non-hit-tested overlay that follows
    /// the pointer during an in-app payload drag from this source.
    ///
    /// Rune preserves the source element's grab point under the pointer (shifted by
    /// [`El::drag_ghost_offset`]) and moves the preview on every presented frame without
    /// intercepting pointer hits or drop targets. Percent widths/heights on the returned element
    /// (such as [`El::w_full`]) resolve against the source element's size.
    ///
    /// When neither `drag_preview` nor [`El::drag_preview_label`] is set, Rune draws a ghost copy
    /// of the source element itself at [`DEFAULT_DRAG_PREVIEW_OPACITY`] (or
    /// [`El::drag_preview_opacity`]).
    pub fn drag_preview<S: 'static>(self, f: impl Fn(&S) -> El + 'static) -> Self {
        self.set_drag_preview_inner(Rc::new(move |s| f(downcast_ref::<S>(s))))
    }

    /// Sets an optional preview label on this in-app drag source, exposed through
    /// [`ActiveAppDragInfo::preview_label`] and rendered as a compact pill following the pointer
    /// when no custom [`El::drag_preview`] builder is set.
    pub fn drag_preview_label(self, label: impl Into<String>) -> Self {
        self.set_drag_preview_label_inner(label.into())
    }

    /// Sets an optional opacity (`0.0..=1.0`) for the rendered in-app drag preview.
    ///
    /// Overrides the default opacity of the automatic source-element ghost
    /// ([`DEFAULT_DRAG_PREVIEW_OPACITY`]), label pill, or custom [`El::drag_preview`] overlay.
    /// Setting `0.0` suppresses Rune's built-in preview overlay while keeping drag metadata active.
    pub fn drag_preview_opacity(mut self, alpha: f32) -> Self {
        if alpha.is_finite() {
            self.handlers.app_drag.get_or_insert_default().preview.opacity =
                Some(alpha.clamp(0.0, 1.0));
        }
        self
    }

    /// Sets an optional ghost offset (in logical points) added to the preview's position relative
    /// to the pointer, exposed through [`ActiveAppDragInfo::ghost_offset`].
    pub fn drag_ghost_offset(mut self, dx: f32, dy: f32) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview.ghost_offset = [dx, dy];
        self
    }

    /// Called once when an in-app drag from this source begins (after crossing
    /// [`El::drag_threshold`]). Every start is paired with exactly one [`El::on_payload_drag_end`].
    pub fn on_payload_drag_start<S: 'static>(
        self,
        f: impl Fn(&mut S, &DragPayload, &mut Tx) + 'static,
    ) -> Self {
        self.set_payload_drag_start_inner(Rc::new(move |s, payload, tx| f(downcast::<S>(s), payload, tx)))
    }

    /// Called once when an in-app drag started from this source finishes (dropped, released outside
    /// every window, cancelled, or escaped), including when the drop or Escape happened in
    /// another window or after this source element unmounted.
    pub fn on_payload_drag_end<S: 'static>(
        self,
        f: impl Fn(&mut S, PayloadDragOutcome, &mut Tx) + 'static,
    ) -> Self {
        self.set_payload_drag_end_inner(Rc::new(move |s, outcome, tx| f(downcast::<S>(s), outcome, tx)))
    }

    /// Restricts which in-app [`DragPayload`]s this drop target accepts, inspecting both app
    /// state `&S` and `&DragPayload`.
    ///
    /// When `f` returns `false`, this element does not receive [`El::on_payload_hover`] or
    /// [`El::on_payload_drop`] for that drag, and hit-testing continues to enclosing ancestor
    /// targets.
    pub fn accepts_payload<S: 'static>(
        self,
        f: impl Fn(&S, &DragPayload) -> bool + 'static,
    ) -> Self {
        self.set_accepts_payload_inner(Rc::new(move |s, payload| f(downcast_ref::<S>(s), payload)))
    }

    /// Observes an accepted in-app [`DragPayload`] entering, moving over, and leaving this
    /// target, with local pointer coordinates and the dragged payload in [`PayloadHover`].
    ///
    /// On drop, [`El::on_payload_drop`] runs before the terminal [`PayloadHoverPhase::Leave`]
    /// notification (followed by [`El::on_payload_drag_end`]), so hover-tracked target state
    /// remains readable during drop while hover highlights still clear afterward.
    pub fn on_payload_hover<S: 'static>(
        self,
        f: impl Fn(&mut S, &PayloadHover, &mut Tx) + 'static,
    ) -> Self {
        self.set_payload_hover_inner(Rc::new(move |s, hover, tx| f(downcast::<S>(s), hover, tx)))
    }

    /// Accepts an in-app [`DragPayload`] dropped on this target, delivering the payload and
    /// element-local drop [`PointerEvent`] to `&mut S` and `&mut Tx`.
    ///
    /// Drop targets take no ordinary pointer hits, so placing one around or over interactive
    /// elements leaves clicks, hover, and context menus untouched.
    ///
    /// Calling `on_payload_drop` replaces the drop handler on this element. If typed handlers were
    /// previously registered via [`El::on_payload_drop_as`], their accepted payload type filter(s)
    /// are preserved so unregistered payload types remain rejected and can bubble to ancestor
    /// targets; on a fresh element, `on_payload_drop` accepts any payload type permitted by
    /// [`El::accepts_payload`].
    ///
    /// To accept several concrete payload types on one target, either chain
    /// [`El::on_payload_drop_as`] calls or dispatch manually here using
    /// [`DragPayload::downcast_ref`] (paired with [`El::accepts_payload`] to reject unsupported
    /// types during hover):
    ///
    /// ```
    /// use rune::el;
    ///
    /// struct App;
    /// struct SnippetDrag;
    /// struct RequestDrag;
    ///
    /// let _target = el()
    ///     .accepts_payload(|_: &App, p| p.is::<SnippetDrag>() || p.is::<RequestDrag>())
    ///     .on_payload_drop(|_state: &mut App, payload, _point, _tx| {
    ///         if let Some(_snippet) = payload.downcast_ref::<SnippetDrag>() {
    ///             // Handle snippets.
    ///         } else if let Some(_request) = payload.downcast_ref::<RequestDrag>() {
    ///             // Handle requests.
    ///         }
    ///     });
    /// ```
    pub fn on_payload_drop<S: 'static>(
        self,
        f: impl Fn(&mut S, &DragPayload, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.set_payload_drop_inner(Rc::new(move |s, payload, point, tx| {
            f(downcast::<S>(s), payload, point, tx)
        }))
    }

    /// Typed convenience over [`El::on_payload_drop`] that accepts payloads of concrete type `T`
    /// (combined with any [`El::accepts_payload`] predicate) and delivers `&T` directly.
    ///
    /// Chaining multiple `on_payload_drop_as` calls on the same element composes typed handlers:
    /// the target accepts any of the registered payload types for both [`El::on_payload_hover`]
    /// and drop delivery, and dispatches each drop to the handler matching its concrete
    /// [`TypeId`](std::any::TypeId). Registering a second handler for the same `T` replaces the
    /// earlier handler for `T` while keeping handlers for other types.
    ///
    /// Calling `on_payload_drop_as` after an untyped [`El::on_payload_drop`] replaces the untyped
    /// handler with typed dispatch; calling [`El::on_payload_drop`] after `on_payload_drop_as`
    /// replaces the handler while preserving the previously registered payload type filter(s). For
    /// dynamic or tag-based matching across payload types, use [`El::on_payload_drop`] with
    /// [`DragPayload::downcast_ref`] instead.
    ///
    /// ```
    /// use rune::el;
    ///
    /// struct App;
    /// struct SnippetDrag;
    /// struct RequestDrag;
    ///
    /// let _target = el()
    ///     .on_payload_drop_as(|_state: &mut App, _snippet: &SnippetDrag, _point, _tx| {
    ///         // Handle snippets.
    ///     })
    ///     .on_payload_drop_as(|_state: &mut App, _request: &RequestDrag, _point, _tx| {
    ///         // Handle requests.
    ///     });
    /// ```
    pub fn on_payload_drop_as<S: 'static, T: Any + Send + Sync + 'static>(
        self,
        f: impl Fn(&mut S, &T, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.insert_payload_drop_typed_inner(
            TypeId::of::<T>(),
            Rc::new(move |s, payload, point, tx| {
                if let Some(typed) = payload.downcast_ref::<T>() {
                    f(downcast::<S>(s), typed, point, tx);
                }
            }),
        )
    }
}
