//! Per-viewport drag-to-scroll pointer-kind filters: [`El::scroll_drag_pointer_kinds`] /
//! [`El::set_scroll_drag_pointer_kinds`] and [`El::scroll_mouse_drag`] /
//! [`El::set_scroll_mouse_drag`].

use super::ScrollEdges;
use super::super::El;
use super::super::layout::el_setter_pairs;
use crate::PointerKind;

impl El {
    el_setter_pairs! {
        /// Restricts which [`PointerKind`] inputs may pan this scroll viewport ([`El::scroll`],
        /// [`El::scroll_x`], or [`El::scroll_xy`]) by dragging directly over it or its children.
        ///
        /// Defaults to `[PointerKind::Touch]`, matching [`El::long_press_pointer_kinds`]'s
        /// pointer-kind filter convention. Pass an empty iterator to disable drag-to-scroll for
        /// every pointer kind (including direct touch), or include [`PointerKind::Mouse`] /
        /// [`PointerKind::Pen`] to opt into pointer drag-to-scroll (similar to Flutter's
        /// `ScrollBehavior.dragDevices`).
        ///
        /// Non-touch drag-to-scroll shares the touch-scroll physics pipeline (predominant-axis
        /// locking on [`El::scroll_xy`], elastic rubber-band and rebound, [`El::overscroll_behavior`],
        /// [`El::always_bounce`], scroll snap, click-to-catch while coasting or overscrolled, and
        /// wheel takeover). Plain clicks on child buttons or cards still fire; movement past click
        /// slop along a scrollable axis cancels the pending press and begins panning, while
        /// selectable text, textboxes, `drag_out`, `drag_payload`, and unconstrained or same-axis
        /// `on_drag` handlers keep winning by default.
        ///
        /// Stored in cold scroll metadata with zero growth to [`El`], `Node`, or `ScrollEdges`.
        /// Passing the default `[PointerKind::Touch]` does not allocate cold storage.
        ///
        /// ```
        /// # use rune::{PointerKind, ScrollSpec, col};
        /// let list = col()
        ///     .scroll(ScrollSpec::default())
        ///     .scroll_drag_pointer_kinds([PointerKind::Touch, PointerKind::Mouse]);
        /// # drop(list);
        /// ```
        [fn(e)] scroll_drag_pointer_kinds / set_scroll_drag_pointer_kinds(kinds: impl IntoIterator<Item = PointerKind>) => {
            let mask = ScrollEdges::drag_pointer_kinds_mask_from(kinds);
            let cur = e.cold.scroll_edges.always_bounce;
            let next = ScrollEdges::with_drag_pointer_kinds_mask(cur, mask);
            if cur != next {
                e.cold_mut().scroll_edges.always_bounce = next;
            }
        };
        /// Shorthand that toggles [`PointerKind::Mouse`] in this viewport's
        /// [`El::scroll_drag_pointer_kinds`] set without altering [`PointerKind::Touch`] or
        /// [`PointerKind::Pen`]. Defaults to `false` (touch-only).
        ///
        /// ```
        /// # use rune::row;
        /// let strip = row().scroll_x().scroll_mouse_drag(true);
        /// # drop(strip);
        /// ```
        [fn(e)] scroll_mouse_drag / set_scroll_mouse_drag(enabled: bool) => {
            let cur_mask = e.cold.scroll_edges.drag_pointer_kinds_mask();
            let next_mask = if enabled {
                cur_mask | ScrollEdges::DRAG_KIND_MOUSE
            } else {
                cur_mask & !ScrollEdges::DRAG_KIND_MOUSE
            };
            let cur = e.cold.scroll_edges.always_bounce;
            let next = ScrollEdges::with_drag_pointer_kinds_mask(cur, next_mask);
            if cur != next {
                e.cold_mut().scroll_edges.always_bounce = next;
            }
        };
    }
}
