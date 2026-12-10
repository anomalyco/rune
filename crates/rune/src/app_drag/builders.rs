//! [`El`] builders for in-app drag sources and payload drop targets.

use super::*;
use crate::states::{downcast, downcast_ref};

impl El {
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
        mut self,
        f: impl Fn(&S) -> Option<DragPayload> + 'static,
    ) -> Self {
        self.handlers.app_drag.get_or_insert_default().payload =
            Some(Rc::new(move |s| f(downcast_ref::<S>(s))));
        self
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
    pub fn drag_payload<T: Any + Send + Sync + 'static>(mut self, payload: T) -> Self {
        let payload = DragPayload::new(payload);
        self.handlers.app_drag.get_or_insert_default().payload =
            Some(Rc::new(move |_| Some(payload.clone())));
        self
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
    pub fn drag_preview<S: 'static>(mut self, f: impl Fn(&S) -> El + 'static) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview_el =
            Some(Rc::new(move |s| f(downcast_ref::<S>(s))));
        self
    }

    /// Sets an optional preview label on this in-app drag source, exposed through
    /// [`ActiveAppDragInfo::preview_label`] and rendered as a compact pill following the pointer
    /// when no custom [`El::drag_preview`] builder is set.
    pub fn drag_preview_label(mut self, label: impl Into<String>) -> Self {
        self.handlers.app_drag.get_or_insert_default().preview.label = Some(label.into());
        self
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
        mut self,
        f: impl Fn(&mut S, &DragPayload, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_start =
            Some(Rc::new(move |s, payload, tx| f(downcast::<S>(s), payload, tx)));
        self
    }

    /// Called once when an in-app drag started from this source finishes (dropped, released outside
    /// every window, cancelled, or escaped), including when the drop or Escape happened in
    /// another window or after this source element unmounted.
    pub fn on_payload_drag_end<S: 'static>(
        mut self,
        f: impl Fn(&mut S, PayloadDragOutcome, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drag.get_or_insert_default().on_end =
            Some(Rc::new(move |s, outcome, tx| f(downcast::<S>(s), outcome, tx)));
        self
    }

    /// Restricts which in-app [`DragPayload`]s this drop target accepts, inspecting both app
    /// state `&S` and `&DragPayload`.
    ///
    /// When `f` returns `false`, this element does not receive [`El::on_payload_hover`] or
    /// [`El::on_payload_drop`] for that drag, and hit-testing continues to enclosing ancestor
    /// targets.
    pub fn accepts_payload<S: 'static>(
        mut self,
        f: impl Fn(&S, &DragPayload) -> bool + 'static,
    ) -> Self {
        self.handlers.app_drop.get_or_insert_default().accepts =
            Some(Rc::new(move |s, payload| f(downcast_ref::<S>(s), payload)));
        self
    }

    /// Observes an accepted in-app [`DragPayload`] entering, moving over, and leaving this
    /// target, with local pointer coordinates and the dragged payload in [`PayloadHover`].
    ///
    /// On drop, [`El::on_payload_drop`] runs before the terminal [`PayloadHoverPhase::Leave`]
    /// notification (followed by [`El::on_payload_drag_end`]), so hover-tracked target state
    /// remains readable during drop while hover highlights still clear afterward.
    pub fn on_payload_hover<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &PayloadHover, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_hover =
            Some(Rc::new(move |s, hover, tx| f(downcast::<S>(s), hover, tx)));
        self
    }

    /// Accepts an in-app [`DragPayload`] dropped on this target, delivering the payload and
    /// element-local drop [`PointerEvent`] to `&mut S` and `&mut Tx`.
    ///
    /// Drop targets take no ordinary pointer hits, so placing one around or over interactive
    /// elements leaves clicks, hover, and context menus untouched.
    pub fn on_payload_drop<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &DragPayload, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.app_drop.get_or_insert_default().on_drop =
            Some(Rc::new(move |s, payload, point, tx| f(downcast::<S>(s), payload, point, tx)));
        self
    }

    /// Typed convenience over [`El::on_payload_drop`] that only accepts payloads of concrete type
    /// `T` (combined with any [`El::accepts_payload`] predicate) and delivers `&T` directly.
    pub fn on_payload_drop_as<S: 'static, T: Any + Send + Sync + 'static>(
        mut self,
        f: impl Fn(&mut S, &T, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        let spec = self.handlers.app_drop.get_or_insert_default();
        spec.required_type = Some(TypeId::of::<T>());
        spec.on_drop = Some(Rc::new(move |s, payload, point, tx| {
            if let Some(typed) = payload.downcast_ref::<T>() {
                f(downcast::<S>(s), typed, point, tx);
            }
        }));
        self
    }
}
