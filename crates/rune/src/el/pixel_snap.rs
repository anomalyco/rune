//! `El::pixel_snap`. The snapping itself is in `runtime/paint/pixel_snap.rs`.
use crate::el::El;

impl El {
    /// Whether this element and its children snap their fills, borders and clips to whole
    /// device pixels when they paint. On by default: a box laid out at a fractional position
    /// (a 1.1 pt gap at 2×) still draws hard edges, and boxes that share an edge still meet
    /// with no seam. Layout, hit testing and [`Cx::layout_size`](crate::Cx::layout_size) keep
    /// the exact fractional rects either way.
    ///
    /// While an element animates, its correction eases toward the pixels for where it comes to
    /// rest, in step with the distance left, so motion stays smooth and starts and lands
    /// without a jump. Content under an `El::scale` (a zoomed canvas) draws at its exact
    /// sub-pixel edges while the scale moves and eases onto whole pixels once it holds still.
    /// Turn it off for an element an app moves itself frame by frame at sub-pixel speeds
    /// (`El::offset` from a value it animates), so it glides instead of stepping a pixel at a
    /// time.
    pub fn pixel_snap(mut self, on: bool) -> Self {
        self.vis_flags.set(crate::el::VisualFlags::NO_PIXEL_SNAP, !on);
        self
    }

    /// Snaps this element's children as Blink does inside a box with paint containment
    /// (`contain: paint`, `content` or `strict`) whose top-left is `origin`, in window points:
    /// that box's origin rounds to a whole device pixel on its own, and each child's position
    /// in it rounds again, with no carry between the two. At 1.875x a box at 44 pt (82.5 px)
    /// starts at 83, so a child 17 pt into it (31.875 px) lands on 115, not on 114 where its
    /// own position would round. Pass the containing box's origin even when this element
    /// isn't it (a panel inset inside a `main` that has the containment).
    pub fn paint_contained(mut self, origin: [f32; 2]) -> Self {
        self.vis.cold_mut().paint_contain = Some(crate::el::PaintContain::Origin(origin));
        self
    }

    /// Snaps this element and its subtree rigidly against this element's own resting window
    /// origin: the outer box, borders, icons, shapes, and text baselines all move by one shared
    /// whole-pixel shift `round(origin * s)` without requiring the caller to compute or snap
    /// coordinates manually.
    ///
    /// Intended for containers outside a scroll viewport—floating `.absolute(x, y)` overlays,
    /// split-pane children, and resizing panels—rather than individual rows inside a scrolling
    /// list (it drops parent centring on this element and disables outer scroll shift-copy for
    /// its ancestors). Anchored overlays (`El::anchored`) already establish rigid containment.
    pub fn paint_contained_self(mut self) -> Self {
        self.vis.cold_mut().paint_contain = Some(crate::el::PaintContain::SelfOrigin);
        self
    }

    /// Whether this element's `El::offset` snaps to a whole device pixel via paint-only
    /// `offset_delta_px` (on by default). Turn off on internal reels whose children carry an
    /// equal-and-opposite layout offset (such as `RollingText`), so a fractional stride never
    /// shifts rolled children by ±1 device pixel relative to unrolled siblings.
    pub fn pixel_snap_offset(mut self, on: bool) -> Self {
        if !on {
            self.vis.cold_mut().paint_contain = Some(crate::el::PaintContain::NoOffsetSnap);
        } else if let Some(c) = self.vis.cold.get_mut_if_some()
            && c.paint_contain == Some(crate::el::PaintContain::NoOffsetSnap)
        {
            c.paint_contain = None;
        }
        self
    }

    /// While it moves, this element and everything in it snap to whole device pixels every
    /// frame, as Chromium paints a box that layout moves (a width or position that springs):
    /// its fill, border, shadow and ring keep the profile they have at rest, stepping a pixel
    /// at a time. By default a moving box glides at sub-pixel precision, as Chromium draws a
    /// CSS transform, and its edges blend over the pixels they cross.
    pub fn motion_snaps(mut self) -> Self {
        self.vis.cold_mut().motion_snaps = true;
        self
    }

    /// Scales this element's thin axis by half around its midpoint at paint time, matching
    /// Chromium's `height: 1px; transform: scaleY(0.5)` (or vertical `width: 1px; transform: scaleX(0.5)`):
    /// 0.50 coverage in one pixel at 1x, and 0.625 / 0.375 across two pixels at 1.5x, while layout
    /// keeps its full 1 pt slot.
    pub fn hairline(mut self) -> Self {
        self.vis.cold_mut().hairline = true;
        self
    }

    /// Clamps this card's painted bottom to its enclosing streaming growth row's presented bottom
    /// minus `inset_bottom` (clamped above `min_h`), clearing the row's bottom feather on the card
    /// frame so its rounded bottom border stays complete and crisp while content streams inside.
    pub fn growth_card(mut self, inset_bottom: f32, min_h: f32) -> Self {
        self.vis.cold_mut().growth_card = Some([inset_bottom.max(0.0), min_h.max(0.0)]);
        self
    }
}