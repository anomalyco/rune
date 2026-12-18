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
    /// Whether the overlay flips to the opposite side when overflowing (`true` by default).
    pub flip: bool,
    /// Whether `Start`/`End` alignment flips when overflowing (`true` by default).
    pub flip_align: bool,
    /// Whether the overlay shifts/clamps inside its bounds (`true` by default).
    pub shift: bool,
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
            flip: true,
            flip_align: true,
            shift: true,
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
            flip: true,
            flip_align: true,
            shift: true,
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
            flip: true,
            flip_align: true,
            shift: true,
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
    /// Whether this anchored overlay flips to the opposite side when it does not fit (default `true`).
    pub fn anchored_flip(mut self, flip: bool) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.flip = flip;
        }
        self
    }
    /// Whether this anchored overlay flips `Start`/`End` alignment when it overflows (default `true`).
    pub fn anchored_flip_align(mut self, flip_align: bool) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.flip_align = flip_align;
        }
        self
    }
    /// Whether this anchored overlay shifts/clamps inside its bounds (default `true`).
    pub fn anchored_shift(mut self, shift: bool) -> Self {
        if let Some(a) = self.cold.rare_get_mut_if_some().and_then(|r| r.above.as_mut()) {
            a.shift = shift;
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
    let (w, h) = (fin_size(size.0), fin_size(size.1));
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
        flip: true,
        flip_align: true,
        shift: true,
    };
    let (x, y, _, _) = anchor_position(&a, trigger, (w, h), bounds);
    let x1 = clamp_f32(f64::from(x) + f64::from(w));
    let y1 = clamp_f32(f64::from(y) + f64::from(h));
    [x, y, x1, y1]
}

/// Where an anchored overlay of `size` goes next to `t` (x0, y0, x1, y1) inside `bounds`
/// (x0, y0, x1, y1), flipped to the opposite side and alignment when it doesn't fit, then kept
/// `a.margin` points (default 8) inside `bounds`. Returns `(x, y, resolved_side, resolved_align)`.
#[doc(hidden)] pub fn anchor_position(a: &Anchor, t: [f32; 4], size: (f32, f32), bounds: [f32; 4]) -> (f32, f32, Side, Align) {
    let b0_f32 = fin(bounds[0]);
    let b1_f32 = fin(bounds[1]);
    let b2_f32 = fin(bounds[2]).max(b0_f32);
    let b3_f32 = fin(bounds[3]).max(b1_f32);
    if a.backdrop {
        return (b0_f32, b1_f32, a.side, a.align);
    }
    let [t0, t1, t2, t3] = t.map(|v| f64::from(fin(v)));
    let (b0, b1, b2, b3) = (f64::from(b0_f32), f64::from(b1_f32), f64::from(b2_f32), f64::from(b3_f32));
    let (w, h) = (f64::from(fin_size(size.0)), f64::from(fin_size(size.1)));
    let gap = f64::from(fin(a.gap));
    let margin = f64::from(a.effective_margin());
    let mx = margin.min((b2 - b0) * 0.5);
    let my = margin.min((b3 - b1) * 0.5);
    let (left_min, top_min) = (b0 + mx, b1 + my);
    let (right_max, bottom_max) = ((b2 - mx).max(left_min), (b3 - my).max(top_min));
    let along = |lo: f64, hi: f64, len: f64| match a.align {
        Align::Start => lo,
        Align::Center => lo + (hi - lo - len) * 0.5,
        Align::End => hi - len,
    };
    let (mut side, mut align) = (a.side, a.align);
    let (mut x, mut y) = match a.side {
        Side::Top => (along(t0, t2, w), t1 - h - gap),
        Side::Bottom => (along(t0, t2, w), t3 + gap),
        Side::Left => (t0 - w - gap, along(t1, t3, h)),
        Side::Right => (t2 + gap, along(t1, t3, h)),
    };
    // Flip the side when the other one fits (Floating UI's `flip`).
    if a.flip {
        match a.side {
            Side::Bottom if y + h > bottom_max && t1 - h - gap >= top_min => {
                y = t1 - h - gap;
                side = Side::Top;
            }
            Side::Top if y < top_min && t3 + gap + h <= bottom_max => {
                y = t3 + gap;
                side = Side::Bottom;
            }
            Side::Right if x + w > right_max && t0 - w - gap >= left_min => {
                x = t0 - w - gap;
                side = Side::Left;
            }
            Side::Left if x < left_min && t2 + gap + w <= right_max => {
                x = t2 + gap;
                side = Side::Right;
            }
            _ => {}
        }
    }
    // Flip the alignment when it overflows and the other end fits, then shift along the side.
    let vertical = matches!(a.side, Side::Top | Side::Bottom);
    let (pos, lo, hi, len, b_lo, b_hi) = if vertical {
        (&mut x, t0, t2, w, left_min, right_max)
    } else {
        (&mut y, t1, t3, h, top_min, bottom_max)
    };
    if a.flip_align {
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
    }
    if a.shift {
        let clamp_hi = (b_hi - len).max(b_lo);
        *pos = if pos.is_finite() { pos.clamp(b_lo, clamp_hi) } else { b_lo };
        // Along the main axis only keep the start edge inside; a long list may run off the far end
        // (`El::anchored_fit` bounds it instead).
        if vertical { y = y.max(top_min) } else { x = x.max(left_min) }
    }
    if a.round {
        // `Math.round`: halves go up.
        return (clamp_f32((x + 0.5).floor()), clamp_f32((y + 0.5).floor()), side, align);
    }
    (clamp_f32(x), clamp_f32(y), side, align)
}

#[inline]
fn fin(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn fin_size(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[inline]
fn clamp_f32(v: f64) -> f32 {
    if v.is_finite() {
        v.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_anchor(side: Side, align: Align, gap: f32, margin: f32, round: bool, backdrop: bool) -> Anchor {
        Anchor {
            key: String::new(),
            rect: None,
            side,
            align,
            gap,
            margin,
            fit: false,
            unscaled: false,
            round,
            backdrop,
            flip: true,
            flip_align: true,
            shift: true,
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn anchor_size_stays_64_bytes() {
        assert_eq!(std::mem::size_of::<Anchor>(), 64);
    }

    #[test]
    fn anchor_sanitizes_non_finite_negative_and_inverted_inputs() {
        let sides = [Side::Top, Side::Bottom, Side::Left, Side::Right];
        let aligns = [Align::Start, Align::Center, Align::End];
        let bad_vals = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -10.0, 0.0];
        for &side in &sides {
            for &align in &aligns {
                for &round in &[false, true] {
                    for &bad in &bad_vals {
                        let a = mk_anchor(side, align, bad, bad, round, false);
                        let (x, y, _, _) = anchor_position(&a, [bad; 4], (bad, bad), [bad; 4]);
                        assert!(x.is_finite() && y.is_finite(), "({x}, {y}) for {side:?} {align:?} {bad}");
                        let r = anchor_rect_in([bad, 10.0, bad, 20.0], (bad, bad), side, align, bad, [bad, 0.0, bad, 100.0]);
                        assert!(r.iter().all(|v| v.is_finite()), "{r:?}");
                        assert!(r[2] >= r[0] && r[3] >= r[1], "{r:?}");
                    }
                }
            }
        }

        // Inverted bounds collapse to [b0, b1, b0, b1] without panicking in clamp.
        let a = mk_anchor(Side::Bottom, Align::Start, 4.0, 8.0, false, false);
        let (x, y, _, _) = anchor_position(&a, [0.0, 0.0, 10.0, 10.0], (20.0, 20.0), [300.0, 200.0, 100.0, 50.0]);
        assert_eq!((x, y), (300.0, 200.0));

        // Backdrop sanitizes non-finite bounds origin.
        let bd = mk_anchor(Side::Bottom, Align::Start, 0.0, 8.0, false, true);
        let (bx, by, _, _) = anchor_position(&bd, [0.0; 4], (10.0, 10.0), [f32::NAN, f32::INFINITY, 100.0, 100.0]);
        assert_eq!((bx, by), (0.0, 0.0));

        // Negative overlay dimensions clamp to 0 in anchor_rect_in.
        let r = anchor_rect_in([20.0, 20.0, 60.0, 40.0], (-50.0, -30.0), Side::Bottom, Align::Start, 4.0, [0.0, 0.0, 400.0, 300.0]);
        assert_eq!(r, [20.0, 44.0, 20.0, 44.0]);
    }

    #[test]
    fn anchor_avoids_f32_overflow_on_center_and_extreme_coords() {
        let a = mk_anchor(Side::Bottom, Align::Center, 4.0, 8.0, false, false);
        let (x, y, _, _) = anchor_position(&a, [-2e38, 0.0, 2e38, 10.0], (100.0, 40.0), [-3e38, -100.0, 3e38, 100.0]);
        assert!(x.is_finite() && x.abs() <= 100.0, "x={x}");
        assert_eq!(y, 14.0);

        let (x2, _, _, _) = anchor_position(&a, [2e38, 0.0, 3e38, 10.0], (100.0, 40.0), [-3e38, -100.0, 3e38, 100.0]);
        assert!(x2.is_finite() && (x2 - 2.5e38).abs() < 1e33, "x2={x2}");

        let (x3, y3, _, _) = anchor_position(&a, [0.0; 4], (f32::MAX, f32::MAX), [-2e38, -2e38, 2e38, 2e38]);
        assert!(x3.is_finite() && y3.is_finite(), "({x3}, {y3})");

        let r = anchor_rect_in(
            [f32::MAX, f32::MAX, f32::MAX, f32::MAX],
            (f32::MAX, f32::MAX),
            Side::Right,
            Align::Start,
            f32::MAX,
            [0.0, 0.0, f32::MAX, f32::MAX],
        );
        assert!(r.iter().all(|v| v.is_finite()), "{r:?}");
        assert!(r[2] >= r[0] && r[3] >= r[1], "{r:?}");

        // Normal placement remains unchanged.
        assert_eq!(
            anchor_rect([20.0, 250.0, 60.0, 270.0], (100.0, 80.0), Side::Bottom, Align::Start, 4.0, (400.0, 300.0)),
            [20.0, 166.0, 120.0, 246.0],
        );
        assert_eq!(
            anchor_rect_in([380.0, 100.0, 480.0, 130.0], (256.0, 80.0), Side::Right, Align::Start, 4.0, [100.0, 0.0, 500.0, 600.0]),
            [120.0, 100.0, 376.0, 180.0],
        );
    }
}