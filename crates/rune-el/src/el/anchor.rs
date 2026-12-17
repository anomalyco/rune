//! Anchored overlays: `El::anchored`, `El::anchored_fit`, `El::anchored_rect`,
//! `El::anchored_rect_fit`, and `El::above`. Where they go is worked out in `runtime/anchor.rs`.
use crate::el::{Align, El};

/// Which side of its anchor an [`El::anchored`] overlay sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Anchor {
    pub key: String,
    /// [`El::anchored_rect`]: explicit window-point target rectangle `[x, y, w, h]`, or `None`
    /// for keyed anchors.
    pub rect: Option<[f32; 4]>,
    pub side: Side,
    pub align: Align,
    pub gap: f32,
    /// [`El::anchored_margin`]: distance kept between the overlay and its window or
    /// [`El::anchored_in`] boundary edges, in window points. Default `8.0`.
    pub margin: f32,
    /// [`El::anchored_fit`]: at most as long as the room on the side it goes to.
    pub fit: bool,
    /// [`El::anchored_unscaled`]: at window scale, not its anchor's zoom.
    pub unscaled: bool,
    /// [`El::anchored_round`]: at whole points.
    pub round: bool,
    /// [`El::anchored_backdrop`]: stays at the bounds origin `(0, 0)` at window scale while
    /// adopting its anchor's modal scope and stacking above it when mounted earlier in tree order.
    pub backdrop: bool,
}

impl Anchor {
    /// Default distance an anchored overlay stays inside its bounds (window or
    /// [`El::anchored_in`] boundary), in window points.
    #[doc(hidden)] pub const DEFAULT_MARGIN: f32 = 8.0;

    /// Effective edge margin: finite values clamp below at `0.0`, non-finite values fall back to
    /// [`Self::DEFAULT_MARGIN`].
    #[inline]
    #[doc(hidden)] pub fn effective_margin(&self) -> f32 {
        sanitize_margin(self.margin)
    }

    /// Resolved target rect `[x0, y0, x1, y1]` in window points for an explicit-rect anchor
    /// ([`El::anchored_rect`] / [`El::anchored_rect_fit`]), clamping negative sizes to `0.0`.
    /// Returns `None` for keyed anchors or when any input or computed edge is non-finite.
    #[inline]
    #[doc(hidden)] pub fn explicit_target(&self) -> Option<[f32; 4]> {
        let [x, y, w, h] = self.rect?;
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            return None;
        }
        let x1 = x + w.max(0.0);
        let y1 = y + h.max(0.0);
        if !x1.is_finite() || !y1.is_finite() {
            return None;
        }
        Some([x, y, x1, y1])
    }

    /// Element key whose modal scope and stacking layer this overlay joins: the target key for
    /// keyed anchors, or the optional [`El::anchored_scope`] key for explicit-rect anchors.
    #[inline]
    #[doc(hidden)] pub fn scope_key(&self) -> Option<&str> {
        (!self.key.is_empty()).then_some(self.key.as_str())
    }
}

#[inline]
fn sanitize_margin(margin: f32) -> f32 {
    if !margin.is_finite() {
        Anchor::DEFAULT_MARGIN
    } else if margin > 0.0 {
        margin
    } else {
        0.0
    }
}

impl El {
    /// Position an out-of-flow overlay above a keyed element, clamped to the window.
    /// Attach the overlay at the root to escape the anchor's clipping ancestors.
    pub fn above(self, key: impl Into<String>, gutter: f32) -> Self {
        self.anchored(key, Side::Top, Align::Start, gutter)
    }
    /// Position an out-of-flow overlay on `side` of a keyed element, aligned along that
    /// side, `gap` points away. It flips to the opposite side when it doesn't fit, and stays
    /// 8 points inside the window. Attach it at the root to escape clipping ancestors; an overlay
    /// mounted before its anchor lifts to draw above it.
    ///
    /// It draws at its anchor's zoom: inside a page drawn at [`El::scale`]`(1.6)`, the overlay
    /// and its text draw 1.6 times their size too, growing away from the anchor. Its gap zooms
    /// with it, and flipping, fitting and the 8-point window margin use its drawn size. Its own
    /// [`El::scale`] replaces the inherited zoom; [`El::anchored_unscaled`] keeps it at window
    /// scale.
    pub fn anchored(mut self, key: impl Into<String>, side: Side, align: Align, gap: f32) -> Self {
        self.style.set_position_absolute();
        let cold = self.cold_mut();
        cold.above = Some(Anchor {
            key: key.into(),
            rect: None,
            side,
            align,
            gap,
            margin: Anchor::DEFAULT_MARGIN,
            fit: false,
            unscaled: false,
            round: false,
            backdrop: false,
        });
        cold.above_boundary = None;
        self
    }
    /// [`El::anchored`], sized to the window as Floating UI's `size` middleware sizes a
    /// dropdown: when the overlay fits on neither side, it goes to the side with more room and
    /// is at most that room long (tall beside a Top or Bottom anchor, wide beside Left or
    /// Right), 8 points inside the window. Along the cross axis, an overlay longer than the
    /// window (minus the 8-point margin on both ends) is clamped to that span too, so a tall
    /// submenu beside its trigger or a wide popover below it stays inside the window. Let a
    /// scroll viewport inside it shrink (`.shrink()` and `.min_h(0.0)` on it and on the
    /// columns around it), so a long list scrolls instead of running off the window.
    pub fn anchored_fit(self, key: impl Into<String>, side: Side, align: Align, gap: f32) -> Self {
        let mut e = self.anchored(key, side, align, gap);
        if let Some(a) = e.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.fit = true;
        }
        e
    }
    /// Position an out-of-flow overlay on `side` of an explicit window-point rectangle
    /// `rect = [x, y, w, h]` (such as a text caret from [`crate::Cx::caret`] or a canvas point),
    /// aligned along that side, `gap` points away. It flips to the opposite side and alignment
    /// when it does not fit, stays inside the window (or [`El::anchored_in`] boundary), draws at
    /// window scale, and composes with [`El::anchored_margin`], [`El::anchored_round`],
    /// [`El::anchored_in`], and [`El::anchored_scope`].
    ///
    /// Negative widths or heights clamp to `0.0`. Non-finite coordinates (`NaN` or infinity)
    /// suppress the overlay instead of drawing it at `(0, 0)`.
    pub fn anchored_rect(mut self, rect: [f32; 4], side: Side, align: Align, gap: f32) -> Self {
        self.style.set_position_absolute();
        let cold = self.cold_mut();
        cold.above = Some(Anchor {
            key: String::new(),
            rect: Some(rect),
            side,
            align,
            gap,
            margin: Anchor::DEFAULT_MARGIN,
            fit: false,
            unscaled: true,
            round: false,
            backdrop: false,
        });
        cold.above_boundary = None;
        self
    }
    /// [`El::anchored_rect`] with viewport/boundary sizing matching [`El::anchored_fit`]: clamps
    /// main-axis and cross-axis length to the available room inside the window or
    /// [`El::anchored_in`] boundary so overflowing menus and completion lists shrink and scroll.
    pub fn anchored_rect_fit(self, rect: [f32; 4], side: Side, align: Align, gap: f32) -> Self {
        let mut e = self.anchored_rect(rect, side, align, gap);
        if let Some(a) = e.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.fit = true;
        }
        e
    }
    /// Associates an [`El::anchored_rect`] or [`El::anchored_rect_fit`] overlay with the element
    /// keyed `key` for modal focus/hit scoping and stacking order without anchoring its position
    /// to that element's bounds (for example, keeping a caret-anchored completion popup live and
    /// above a modal dialog containing its text field).
    ///
    /// Has no effect on unanchored or keyed-anchor elements. Call it after `anchored_rect` or
    /// `anchored_rect_fit`.
    pub fn anchored_scope(mut self, key: impl Into<String>) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut())
            && a.rect.is_some()
        {
            a.key = key.into();
        }
        self
    }
    /// Associates a full-window out-of-flow layer (such as a non-modal popover's outside-press
    /// dismiss scrim) with the element keyed `key` without repositioning or scaling it beside
    /// that element.
    ///
    /// The layer stays pinned at the origin of its bounds (`(0, 0)` for the window) at window
    /// scale, joins the enclosing [`El::modal`] layer's live surface (and any host-scoped modal's
    /// isolated mask) whenever `key` does, lifts in paint and hit order above `key` when mounted
    /// earlier in tree order, and is suppressed while `key` is not mounted.
    pub fn anchored_backdrop(mut self, key: impl Into<String>) -> Self {
        self.style.set_position_absolute();
        let cold = self.cold_mut();
        cold.above = Some(Anchor {
            key: key.into(),
            rect: None,
            side: Side::Bottom,
            align: Align::Start,
            gap: 0.0,
            margin: Anchor::DEFAULT_MARGIN,
            fit: false,
            unscaled: true,
            round: false,
            backdrop: true,
        });
        cold.above_boundary = None;
        self
    }
    /// Keep this [`El::anchored`] overlay at window scale instead of its anchor's zoom, for an
    /// overlay that zooms its own content (or must not zoom). Call it after `anchored`.
    pub fn anchored_unscaled(mut self) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.unscaled = true;
        }
        self
    }
    /// Put this [`El::anchored`] overlay at whole points, rounding where it goes as Kobalte's
    /// popper rounds Floating UI's position (`Math.round` on x and y), so a menu under a trigger
    /// at half a point lands where a web menu does. Call it after `anchored`.
    pub fn anchored_round(mut self) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.round = true;
        }
        self
    }
    /// Distance the fit and edge clamp keep between this [`El::anchored`] or [`El::anchored_fit`]
    /// overlay and its window or [`El::anchored_in`] boundary edges, in window points. Default `8.0`.
    ///
    /// Negative values clamp to `0.0`; non-finite values (`NaN`, infinity) fall back to `8.0`.
    /// Call it after `anchored`, `anchored_fit`, `anchored_rect`, `anchored_rect_fit`, or `above`.
    pub fn anchored_margin(mut self, margin: f32) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.margin = sanitize_margin(margin);
        }
        self
    }
    /// Confine this [`El::anchored`] or [`El::anchored_fit`] overlay to flip, align-flip, clamp
    /// and fit inside the element keyed `boundary_key` (intersected with the window) instead of
    /// the full window viewport, following Floating UI's `boundary` option. Falls back to the
    /// window when no element with `boundary_key` is mounted. Call it after `anchored`,
    /// `anchored_fit`, `anchored_rect`, or `anchored_rect_fit`.
    ///
    /// ```no_run
    /// use rune::{Align, Side, col};
    /// let card = col().key("card").w(240.0).h(120.0)
    ///     .anchored("row-1", Side::Right, Align::Start, 6.0)
    ///     .anchored_in("list-pane");
    /// ```
    pub fn anchored_in(mut self, boundary_key: impl Into<String>) -> Self {
        if self.cold.get().is_some_and(|c| c.above.is_some()) {
            self.cold_mut().above_boundary = Some(boundary_key.into());
        }
        self
    }

    /// Matches an out-of-flow (`pin` / `absolute`) child's vertical `[y, h]` to the laid-out
    /// descendant keyed `key` inside its parent's subtree, resolved in the same layout pass.
    #[doc(hidden)]
    pub fn span_y_of(mut self, key: impl Into<std::rc::Rc<str>>) -> Self {
        self.cold_mut().span_y_of = Some(key.into());
        self
    }
}

/// Where an overlay of `size` (width, height) goes next to `trigger` (x0, y0, x1, y1) in a
/// `window` of that size, as the rect (x0, y0, x1, y1) [`El::anchored`] would place it at: on
/// `side` of the trigger, aligned along it, `gap` points away, flipped to the opposite side
/// (and alignment) when it doesn't fit, then kept 8 points inside the window.
///
/// ```
/// use rune::{Align, Side, anchor_rect};
/// // A 100 x 80 menu under a trigger near the bottom of a 400 x 300 window flips above it.
/// let r = anchor_rect([20.0, 250.0, 60.0, 270.0], (100.0, 80.0), Side::Bottom, Align::Start, 4.0, (400.0, 300.0));
/// assert_eq!(r, [20.0, 166.0, 120.0, 246.0]);
/// ```
pub fn anchor_rect(trigger: [f32; 4], size: (f32, f32), side: Side, align: Align, gap: f32, window: (f32, f32)) -> [f32; 4] {
    anchor_rect_in(trigger, size, side, align, gap, [0.0, 0.0, window.0, window.1])
}

/// Like [`anchor_rect`], bounded inside `bounds` (`[x0, y0, x1, y1]`) instead of the full window,
/// matching [`El::anchored_in`].
///
/// ```
/// use rune::{Align, Side, anchor_rect_in};
/// // A 256 x 80 card beside a trigger near the right edge of a [100, 0, 500, 600] pane
/// // flips to the left side inside the pane instead of spilling into an adjacent drawer.
/// let r = anchor_rect_in([380.0, 100.0, 480.0, 130.0], (256.0, 80.0), Side::Right, Align::Start, 4.0, [100.0, 0.0, 500.0, 600.0]);
/// assert_eq!(r, [120.0, 100.0, 376.0, 180.0]);
/// ```
pub fn anchor_rect_in(trigger: [f32; 4], size: (f32, f32), side: Side, align: Align, gap: f32, bounds: [f32; 4]) -> [f32; 4] {
    let a = Anchor {
        key: String::new(),
        rect: None,
        side,
        align,
        gap,
        margin: Anchor::DEFAULT_MARGIN,
        fit: false,
        unscaled: false,
        round: false,
        backdrop: false,
    };
    let (x, y, _, _) = anchor_position(&a, trigger, size, bounds);
    [x, y, x + size.0, y + size.1]
}

/// Where an anchored overlay of `size` goes next to `t` (x0, y0, x1, y1) inside `bounds`
/// (x0, y0, x1, y1), flipped to the opposite side and alignment when it doesn't fit, then kept
/// `a.margin` points (default 8) inside `bounds`. Returns `(x, y, resolved_side, resolved_align)`.
#[doc(hidden)] pub fn anchor_position(a: &Anchor, t: [f32; 4], size: (f32, f32), bounds: [f32; 4]) -> (f32, f32, Side, Align) {
    debug_assert!(t.iter().all(|v| v.is_finite()), "anchor_position called with non-finite target {t:?}");
    debug_assert!(bounds.iter().all(|v| v.is_finite()), "anchor_position called with non-finite bounds {bounds:?}");
    if a.backdrop {
        return (bounds[0], bounds[1], a.side, a.align);
    }
    let (w, h) = size;
    let margin = a.effective_margin();
    let mx = margin.min((bounds[2] - bounds[0]).max(0.0) * 0.5);
    let my = margin.min((bounds[3] - bounds[1]).max(0.0) * 0.5);
    let (left_min, top_min) = (bounds[0] + mx, bounds[1] + my);
    let (right_max, bottom_max) = (bounds[2] - mx, bounds[3] - my);
    let along = |lo: f32, hi: f32, len: f32| match a.align {
        Align::Start => lo,
        Align::Center => (lo + hi - len) * 0.5,
        Align::End => hi - len,
    };
    let (mut side, mut align) = (a.side, a.align);
    let (mut x, mut y) = match a.side {
        Side::Top => (along(t[0], t[2], w), t[1] - h - a.gap),
        Side::Bottom => (along(t[0], t[2], w), t[3] + a.gap),
        Side::Left => (t[0] - w - a.gap, along(t[1], t[3], h)),
        Side::Right => (t[2] + a.gap, along(t[1], t[3], h)),
    };
    // Flip the side when the other one fits (Floating UI's `flip`).
    match a.side {
        Side::Bottom if y + h > bottom_max && t[1] - h - a.gap >= top_min => {
            y = t[1] - h - a.gap;
            side = Side::Top;
        }
        Side::Top if y < top_min && t[3] + a.gap + h <= bottom_max => {
            y = t[3] + a.gap;
            side = Side::Bottom;
        }
        Side::Right if x + w > right_max && t[0] - w - a.gap >= left_min => {
            x = t[0] - w - a.gap;
            side = Side::Left;
        }
        Side::Left if x < left_min && t[2] + a.gap + w <= right_max => {
            x = t[2] + a.gap;
            side = Side::Right;
        }
        _ => {}
    }
    // Flip the alignment when it overflows and the other end fits, then shift along the side.
    let vertical = matches!(a.side, Side::Top | Side::Bottom);
    let (pos, lo, hi, len, b_lo, b_hi) = if vertical {
        (&mut x, t[0], t[2], w, left_min, right_max)
    } else {
        (&mut y, t[1], t[3], h, top_min, bottom_max)
    };
    match a.align {
        Align::End if *pos < b_lo && lo + len <= b_hi => {
            *pos = lo;
            align = Align::Start;
        }
        Align::Start if *pos + len > b_hi && hi - len >= b_lo => {
            *pos = hi - len;
            align = Align::End;
        }
        _ => {}
    }
    *pos = pos.clamp(b_lo, (b_hi - len).max(b_lo));
    // Along the main axis only keep the start edge inside; a long list may run off the far end
    // (`El::anchored_fit` bounds it instead).
    if vertical { y = y.max(top_min) } else { x = x.max(left_min) }
    if a.round {
        // `Math.round`: halves go up.
        return ((x + 0.5).floor(), (y + 0.5).floor(), side, align);
    }
    (x, y, side, align)
}