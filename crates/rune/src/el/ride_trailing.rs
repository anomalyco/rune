//! `El::ride_trailing`: an element that keeps its place against its parent's trailing edge.
use crate::el::El;

impl El {
    /// While its parent's width animates, this element keeps its place against the parent's
    /// trailing (right) edge instead of riding its leading one. Children normally ride the
    /// parent's left edge, so in a row that widens to the left (right-aligned, or against a
    /// spacer) a child that holds its column moves right in the row on its own spring while the
    /// row's left edge moves left on another, and on screen it drifts out and back. Riding the
    /// trailing edge it doesn't move at all, whatever springs the ancestors use; one that also
    /// moves against that edge travels only that difference, on its own curve. Children
    /// leaving hold their place the same way.
    pub fn ride_trailing(mut self) -> Self {
        self.vis_flags.set(crate::el::VisualFlags::RIDE_TRAILING, true);
        self
    }
    /// Vertical twin of [`Self::ride_trailing`]: while an ancestor growth row's height glides,
    /// this element rides that row's visible bottom edge, clamped to at least `min_top` points
    /// below the row's top. Pinning a status row from its lane's bottom with `ride_bottom`
    /// keeps its screen Y steady through lane growth/shrink without a second spring. It also
    /// sets `frame_motion(Anim::INSTANT)`, so its own layout spring doesn't fight the ride.
    pub fn ride_bottom(mut self, min_top: f32) -> Self {
        self.cold_mut().ride_bottom = Some(super::RowBottom::Move { min_top_bits: min_top.to_bits() });
        self.frame_motion(rune_motion::Anim::INSTANT)
    }

    /// Resize this surface with its enclosing growth row, keeping its top and bottom
    /// inset fixed. The children keep their final layout. Unlike a rectangular reveal,
    /// a rounded card paints its bottom corners even partway through a reversal.
    pub fn stretch_bottom(mut self) -> Self {
        self.cold_mut().ride_bottom = Some(super::RowBottom::Stretch);
        self.frame_motion(rune_motion::Anim::INSTANT)
    }
}
