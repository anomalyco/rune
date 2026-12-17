//! Sticky elements: `El::sticky_top`, `El::sticky_top_showing`, `El::sticky_bottom`,
//! `El::sticky_left`, `El::sticky_right` and `El::stuck_shadow`. The shifts are worked out in
//! `runtime/scroll/sticky.rs`.
use crate::el::El;
use crate::el::Shadow;

/// Which viewport edge an [`El::sticky_top`], [`El::sticky_bottom`], [`El::sticky_left`] or
/// [`El::sticky_right`] element holds to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StickyEdge { Top, Bottom, Left, Right }

impl StickyEdge {
    /// True for horizontal sticky edges (`Left` and `Right`).
    #[inline]
    #[doc(hidden)] pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Vertical sticky constraint (`El::sticky_top`, `El::sticky_top_showing`, `El::sticky_bottom`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct StickyY {
    pub edge: StickyEdge,
    #[doc(hidden)] pub inset: f32,
    /// `inset` counts from the element's bottom (`El::sticky_top_showing`).
    #[doc(hidden)] pub tail: bool,
    /// Virtual sticky nesting depth (`0` = outermost, from `El::virtual_sticky_header_levels`).
    #[doc(hidden)] pub depth: u8,
}

/// Horizontal sticky constraint (`El::sticky_left`, `El::sticky_right`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct StickyX {
    pub edge: StickyEdge,
    #[doc(hidden)] pub inset: f32,
}

/// `El::sticky_top`, `El::sticky_bottom`, `El::sticky_left`, `El::sticky_right` and
/// `El::stuck_shadow`. Vertical (`y`) and horizontal (`x`) constraints are independent so a
/// single element can pin to both axes at once (for example, a frozen corner header cell).
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct Sticky {
    pub y: Option<StickyY>,
    #[doc(hidden)] pub x: Option<StickyX>,
    pub shadows: Vec<Shadow>,
    /// `El::stuck_fade`: lead and span, in points.
    pub fade: Option<[f32; 2]>,
    /// `El::stuck_reveal`: the parent's shift, in points, at which this element shows whole.
    pub reveal: Option<f32>,
}

impl Sticky {
    /// Whether this element carries a vertical or horizontal sticky constraint.
    #[inline]
    #[doc(hidden)] pub const fn has_edge(&self) -> bool {
        self.y.is_some() || self.x.is_some()
    }

    /// Whether this element has a vertical `Top` sticky constraint.
    #[inline]
    #[doc(hidden)] pub const fn is_top(&self) -> bool {
        matches!(self.y, Some(StickyY { edge: StickyEdge::Top, .. }))
    }

    /// Authored vertical sticky constraint `(edge, inset, tail)`, if any.
    #[inline]
    #[doc(hidden)] pub const fn vertical(&self) -> Option<(StickyEdge, f32, bool)> {
        match self.y {
            Some(y) => Some((y.edge, y.inset, y.tail)),
            None => None,
        }
    }

    /// Authored horizontal sticky constraint `(edge, inset)`, if any (before RTL mirroring).
    #[inline]
    #[doc(hidden)] pub const fn horizontal(&self) -> Option<(StickyEdge, f32)> {
        match self.x {
            Some(x) => Some((x.edge, x.inset)),
            None => None,
        }
    }

    /// Virtual sticky nesting depth (`0` = outermost, `1+` = nested beneath shallower headers).
    #[inline]
    #[doc(hidden)] pub const fn depth(&self) -> u8 {
        match self.y {
            Some(y) if matches!(y.edge, StickyEdge::Top) => y.depth,
            _ => 0,
        }
    }

    /// Ensure a vertical constraint is present, defaulting to `sticky_top(0.0)` without
    /// disturbing any existing vertical or horizontal sticky constraint, and tag its virtual
    /// sticky nesting `depth`.
    #[inline]
    #[doc(hidden)] pub fn ensure_top_with_depth(&mut self, depth: u8) {
        match &mut self.y {
            Some(y) => {
                if y.edge == StickyEdge::Top {
                    y.depth = depth;
                }
            }
            None => {
                self.y = Some(StickyY { edge: StickyEdge::Top, inset: 0.0, tail: false, depth });
            }
        }
    }
}

#[inline]
fn finite_inset(inset: f32) -> f32 {
    if inset.is_finite() { inset } else { 0.0 }
}

impl El {
    /// Hold this element `inset` points below the top of the nearest vertical scroll viewport
    /// around it while its parent is in view, as CSS `position: sticky; top: inset` does: a
    /// section header that stays put while its section scrolls under it. Its parent's bottom
    /// edge (inside its padding) pushes it up and out, so the next section's header takes over.
    /// It never moves above where scrolling puts it.
    ///
    /// Combines independently with [`El::sticky_left`] or [`El::sticky_right`] for simultaneous
    /// two-axis sticky positioning (for example, a frozen corner header cell in a bidirectional
    /// scroller). Setting `sticky_top` only replaces an earlier vertical sticky constraint.
    ///
    /// The shift is worked out each frame from that frame's scroll offset, so it never lags a
    /// scroll. Layout doesn't move; drawing, hit testing, the focus ring, children,
    /// [`El::on_drawn_layout`] and [`ElementInfo::rect`](crate::runtime::ElementInfo) follow the
    /// drawn place, and [`ElementInfo::stuck`](crate::runtime::ElementInfo) /
    /// [`ElementInfo::stuck_xy`](crate::runtime::ElementInfo) read the shift. It
    /// draws, and hit tests, above its later siblings, and [`El::scroll_edge_fade`] skips the
    /// edge(s) it sticks to so its fill and text stay opaque while rows scrolling under it fade.
    /// Give it a fill, so rows don't show through, and see [`El::stuck_shadow`] for a shadow or
    /// divider while it's stuck.
    ///
    /// In [`El::virtual_rows`] or [`El::virtualize`], mark section header row indices with
    /// [`El::virtual_sticky_headers`] so the active section's header stays mounted and pinned at
    /// the top of the viewport across scrolling and is smoothly pushed out by the next section's
    /// header. Without [`El::virtual_sticky_headers`], a header in a virtual row sticks only
    /// inside its own row and disappears when that row is unmounted. Without a
    /// vertical scroll ancestor this is a no-op (a horizontal-only viewport is skipped).
    /// Cached subtrees containing sticky elements draw live rather than baking their shifts.
    pub fn sticky_top(mut self, inset: f32) -> Self {
        let s = self.cold_mut().sticky.get_or_insert_with(Default::default);
        s.y = Some(StickyY { edge: StickyEdge::Top, inset: finite_inset(inset), tail: false, depth: 0 });
        self
    }
    /// [`El::sticky_top`] held with only its bottom `show` points in view: an item page's header
    /// that scrolls up until just its bar is left, then stays. Unlike `sticky_top(show - h)` it
    /// follows the element's height as laid out in the frame that draws it, so a header that
    /// grows or a new page's taller one sticks in the right place on its first frame.
    /// Preserves any horizontal sticky constraint set with [`El::sticky_left`] or
    /// [`El::sticky_right`].
    pub fn sticky_top_showing(mut self, show: f32) -> Self {
        let s = self.cold_mut().sticky.get_or_insert_with(Default::default);
        s.y = Some(StickyY { edge: StickyEdge::Top, inset: finite_inset(show), tail: true, depth: 0 });
        self
    }
    /// [`El::sticky_top`] against the viewport's bottom edge: held `inset` points above it while
    /// its parent is in view, and pushed down by its parent's top edge (a section footer).
    /// Combines independently with [`El::sticky_left`] or [`El::sticky_right`].
    pub fn sticky_bottom(mut self, inset: f32) -> Self {
        let s = self.cold_mut().sticky.get_or_insert_with(Default::default);
        s.y = Some(StickyY { edge: StickyEdge::Bottom, inset: finite_inset(inset), tail: false, depth: 0 });
        self
    }
    /// Hold this element `inset` points from the start edge (left in LTR, mirrored to right under
    /// [`Direction::Rtl`](crate::Direction::Rtl) unless [`El::unmirrored`] keeps it physical) of
    /// the nearest horizontal scroll viewport around it ([`El::scroll_x`] or [`El::scroll_xy`])
    /// while its parent is in view: [`El::sticky_top`] on the other axis.
    ///
    /// In LTR its parent's right edge pushes it out; when mirrored under `Direction::Rtl`, its
    /// parent's left edge pushes it out (with negative horizontal shift). Combines independently
    /// with [`El::sticky_top`], [`El::sticky_top_showing`] or [`El::sticky_bottom`] without
    /// overwriting the vertical axis. Without a horizontal scroll ancestor this is a no-op.
    /// [`ElementInfo::stuck_xy`](crate::runtime::ElementInfo) reads `[dx, dy]`;
    /// [`ElementInfo::stuck`](crate::runtime::ElementInfo) returns `dx` when `dy == 0.0`.
    pub fn sticky_left(mut self, inset: f32) -> Self {
        let s = self.cold_mut().sticky.get_or_insert_with(Default::default);
        s.x = Some(StickyX { edge: StickyEdge::Left, inset: finite_inset(inset) });
        self
    }
    /// Hold this element `inset` points from the end edge (right in LTR, mirrored to left under
    /// [`Direction::Rtl`](crate::Direction::Rtl) unless [`El::unmirrored`] keeps it physical) of
    /// the nearest horizontal scroll viewport around it ([`El::scroll_x`] or [`El::scroll_xy`])
    /// while its parent is in view: the horizontal counterpart to [`El::sticky_bottom`] and the
    /// trailing twin of [`El::sticky_left`].
    ///
    /// In LTR its parent's left edge clamps it and shifts are negative (moved left from where
    /// scrolling put it); when mirrored under `Direction::Rtl`, its parent's right edge clamps it
    /// and shifts are positive (moved right). Combines independently with [`El::sticky_top`],
    /// [`El::sticky_top_showing`] or [`El::sticky_bottom`] without overwriting the vertical axis.
    /// Without a horizontal scroll ancestor this is a no-op.
    /// [`ElementInfo::stuck_xy`](crate::runtime::ElementInfo) reads `[dx, dy]`;
    /// [`ElementInfo::stuck`](crate::runtime::ElementInfo) returns `dx` when `dy == 0.0`.
    pub fn sticky_right(mut self, inset: f32) -> Self {
        let s = self.cold_mut().sticky.get_or_insert_with(Default::default);
        s.x = Some(StickyX { edge: StickyEdge::Right, inset: finite_inset(inset) });
        self
    }
    /// A shadow drawn only while this [`El::sticky_top`], [`El::sticky_bottom`],
    /// [`El::sticky_left`] or [`El::sticky_right`] element is stuck, fading in over its first 8
    /// points of shift (using the larger axis shift when stuck on both axes), so it
    /// follows the scroll exactly: an elevation under a stuck header, or a hairline divider with
    /// `Shadow { y: 0.5, color, ..Default::default() }` under an opaque one. Several stack.
    /// Horizontal shadow offsets (`Shadow.x`) mirror under
    /// [`Direction::Rtl`](crate::Direction::Rtl) unless [`El::unmirrored`] keeps them physical.
    /// Active stuck shadows appear at their current fade in
    /// [`Runtime::presented_pose`](crate::Runtime::presented_pose) (`Pose::shadows`) and in
    /// `--tree` JSON under `shadows`.
    pub fn stuck_shadow(mut self, shadow: Shadow) -> Self {
        self.cold_mut().sticky.get_or_insert_with(Default::default).shadows.push(shadow);
        self
    }
    /// Fades this [`El::sticky_top`] element's first child (its title), not its own fill or its
    /// other children (a cover above it, a gradient under it), as the next sticky-top sibling
    /// rises to it: whole while that sibling's top is `lead + span` points or
    /// more below this one's drawn top, gone once it's `lead` below, linearly between, frame by
    /// frame with the scroll. Desktop's Home fades a stuck day header's title so as the next day
    /// comes up (`home/scroll.ts`), its fill still covering the rows under it until the next
    /// header, a later sibling drawn over it, takes its place. A header with no sticky sibling
    /// after it stays whole.
    pub fn stuck_fade(mut self, lead: f32, span: f32) -> Self {
        self.cold_mut().sticky.get_or_insert_with(Default::default).fade = Some([lead, span.max(0.0)]);
        self
    }
    /// Shows this child of a [`El::sticky_top`] element as far as its parent is stuck: hidden
    /// at rest, whole once the parent has held `span` points, linearly between, frame by frame
    /// with the scroll. A gradient hung under a stuck header with it fades in as rows scroll
    /// beneath, as Desktop's model dialog fades its header's `::after` by how far its rows have
    /// scrolled under it (`select-dialog.tsx` `--model-dialog-header-fade`).
    pub fn stuck_reveal(mut self, span: f32) -> Self {
        self.cold_mut().sticky.get_or_insert_with(Default::default).reveal = Some(span.max(1e-3));
        self
    }
}
