//! Focus ring builders on [`El`].

use std::rc::Rc;

use crate::color::Color;
use crate::el::{El, Outline};

impl El {
    /// Keyboard-only ring, on this element or a visual child of the focused control. A
    /// control with no ring of its own draws the default one (see [`El::no_focus_ring`]).
    ///
    /// Chain [`El::focus_ring_always`] to show the ring for pointer and programmatic focus too.
    pub fn focus_ring(mut self, width: f32, offset: f32, color: Color) -> Self {
        self.cold_mut().focus.ring = Some(Outline { width, offset, color });
        self.cold_mut().focus.within = false;
        self.cold_mut().focus.within_keyboard = false;
        self.cold_mut().focus.ring_off = false;
        self.cold_mut().focus.ring_for = None;
        self
    }
    /// Explicit outer corner radius in points for this element's focus ring, independent of its
    /// own [`El::radius`] or [`El::corners`].
    ///
    /// When unset, a focus ring derives concentric radii from the element's own corner radii plus
    /// its offset and width. Setting `focus_ring_radius` overrides that for any focus ring painted
    /// on this element (the default ring, [`El::focus_ring`], [`El::focus_within_ring`],
    /// [`El::focus_visible_within_ring`] and [`El::focus_ring_for`]), while leaving
    /// [`El::outline`] unaffected. Negative and non-finite values clamp to `0.0`, and
    /// [`El::continuous_corners`] applies to positive radii.
    ///
    /// ```
    /// use rune::{Color, El, el};
    ///
    /// let _row: El = el()
    ///     .size(160.0, 32.0)
    ///     .radius(4.0)
    ///     .focusable(true)
    ///     .focus_ring(2.0, 2.0, Color { r: 0.0, g: 0.62, b: 1.0, a: 1.0 })
    ///     .focus_ring_radius(8.0);
    /// ```
    pub fn focus_ring_radius(mut self, radius: f32) -> Self {
        self.cold_mut().focus.ring_radius = Some(if radius.is_finite() { radius.max(0.0) } else { 0.0 });
        self
    }
    /// A ring drawn while focus is on this element or anywhere inside it, whether the pointer or
    /// the keyboard put it there, as CSS `:focus-within` draws a text field's box: e.g.
    /// `focus_within_ring(1.0, -1.0, c)` for `outline: 1px solid; outline-offset: -1px`, a ring
    /// just inside the border box. It isn't a Tab stop by itself.
    ///
    /// Chain [`El::focus_within_ring_except`] to exclude specific child controls (such as an
    /// inline clear or submit button inside an input group) from lighting the container's ring.
    pub fn focus_within_ring(mut self, width: f32, offset: f32, color: Color) -> Self {
        self.cold_mut().focus.ring = Some(Outline { width, offset, color });
        self.cold_mut().focus.within = true;
        self.cold_mut().focus.within_keyboard = false;
        self.cold_mut().focus.ring_off = false;
        self.cold_mut().focus.ring_for = None;
        self
    }
    /// [`El::focus_within_ring`] that shows only while the keyboard put focus on this element or
    /// inside it (a Tab, an arrow, `Tx::focus` with a ring), as a web field's own keyboard-focus
    /// ring does: not for a click, a focus handed over without a ring, or the window coming back
    /// to the front with focus where it was. A text field's frame (a prompt's) takes it.
    pub fn focus_visible_within_ring(mut self, width: f32, offset: f32, color: Color) -> Self {
        self = self.focus_within_ring(width, offset, color);
        self.cold_mut().focus.within_keyboard = true;
        self
    }
    /// Exclude focus on or inside any descendant keyed `key` from showing this element's
    /// [`El::focus_within_ring`] or [`El::focus_visible_within_ring`].
    ///
    /// Call multiple times to exclude several sibling keys, or pass the key of a wrapper element
    /// around a group of inline actions. Matching is scoped strictly to descendants inside this
    /// element: sibling groups may reuse the same child key (for example `"clear"`) without
    /// colliding, focus on this element itself is never excluded, and enclosing outer ancestors'
    /// within-rings stay unaffected. Empty keys are ignored without allocating cold focus state,
    /// and duplicate keys are ignored.
    ///
    /// Paint-only and builder-order independent: does not change [`Tx::focus_within`](crate::Tx::focus_within),
    /// [`El::on_focus_within_change`], [`El::group_focus_within`], or [`El::focus_within_flat`].
    ///
    /// ```
    /// use rune::{Color, El, el, row};
    ///
    /// let accent = Color { r: 0.0, g: 0.62, b: 1.0, a: 1.0 };
    /// let _group: El = row()
    ///     .focus_within_ring(2.0, 1.0, accent)
    ///     .focus_within_ring_except("clear")
    ///     .child(el().key("input").focusable(true).no_focus_ring())
    ///     .child(el().key("clear").focusable(true));
    /// ```
    pub fn focus_within_ring_except(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() {
            let except = &mut self.cold_mut().focus.ring_except;
            if !except.iter().any(|k| k.as_ref() == key.as_str()) {
                except.push(Rc::from(key));
            }
        }
        self
    }
    /// A keyboard-only ring drawn on this element while the element keyed `key` (the last part of
    /// its path) has focus, as a CSS sibling's `:has(:focus-visible) ~ ::after` ring: a scroll
    /// region's ring drawn by an overlay painted after the header and the dock that cover the
    /// region's own edges. Give the focused element [`El::no_focus_ring`]. This element isn't a
    /// Tab stop by itself.
    ///
    /// Chain [`El::focus_ring_always`] to paint the ring on pointer and programmatic focus too.
    pub fn focus_ring_for(mut self, key: impl Into<String>, width: f32, offset: f32, color: Color) -> Self {
        self = self.focus_ring(width, offset, color);
        self.cold_mut().focus.ring_for = Some(Rc::from(key.into()));
        self
    }
    /// Show this element's explicit focus ring ([`El::focus_ring`], [`El::focus_ring_for`], or
    /// [`El::focus_visible_within_ring`]) whenever its target holds focus in any input modality —
    /// pointer click, keyboard navigation, or [`Tx::focus`](crate::Tx::focus) with `ring = false`
    /// — rather than only on keyboard focus.
    ///
    /// Builder-order independent; [`El::no_focus_ring`] still suppresses the ring. Leaves
    /// [`El::focus_fill`], [`El::focus_border`], and the default keyboard focus ring unchanged.
    ///
    /// ```
    /// use rune::{Color, El, el, row};
    ///
    /// let accent = Color { r: 0.0, g: 0.62, b: 1.0, a: 1.0 };
    /// let _group: El = row()
    ///     .focus_ring_for("field-input", 2.0, 1.0, accent)
    ///     .focus_ring_always()
    ///     .child(el().key("field-input").focusable(true).no_focus_ring())
    ///     .child(el().key("field-action").focusable(true));
    /// ```
    pub fn focus_ring_always(mut self) -> Self {
        self.cold_mut().focus.ring_always = true;
        self
    }
    /// While focus is on this element or anywhere inside it, from the pointer or the keyboard,
    /// it draws none of its [`El::box_shadow`]s and no [`El::hover`] fill, as a CSS field whose
    /// `:focus-within` rule sets `box-shadow: none` and whose hover rule is
    /// `:not(:focus-within)`: the [`El::focus_within_ring`] stands in for its raised edge.
    pub fn focus_within_flat(mut self) -> Self {
        self.cold_mut().focus.flat_within = true;
        self
    }
    /// No focus ring: not the default one, and not one set with [`El::focus_ring`]. A control
    /// that shows focus its own way (a fill, an outline it animates) sets it on itself or on
    /// the child that would draw the ring.
    ///
    /// Without it, a `focusable` element focused from the keyboard draws the default ring when
    /// neither it nor a child (short of another focusable) sets `focus_ring`: the view's
    /// [`Cx::focus_ring`](crate::Cx::focus_ring), else AppKit's, 3 points wide in
    /// [`Cx::focus_color`](crate::Cx::focus_color), just outside its border box, following
    /// its corner radii. Text fields, focused links, `focus_highlight` rows and the items of a `menu`,
    /// `listbox`, `list`, `tree` or `grid` group draw none, as in AppKit: their caret,
    /// highlight or selection shows focus.
    pub fn no_focus_ring(mut self) -> Self {
        self.cold_mut().focus.ring = None;
        self.cold_mut().focus.within = false;
        self.cold_mut().focus.ring_off = true;
        self
    }
}
