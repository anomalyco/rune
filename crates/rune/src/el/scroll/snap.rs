//! Declarative CSS Scroll Snap types and [`El`] builders: `scroll_snap_type`,
//! `scroll_snap_align`, `scroll_snap_stop`, `scroll_padding` / `scroll_padding_sides`,
//! `scroll_snap_margin` / `scroll_snap_margin_sides`, and the `on_scroll_snap` settle observer.

use std::rc::Rc;

use super::super::{El, downcast};

/// Axis along which a scroll-snap container locks onto snap points (CSS `scroll-snap-type`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollSnapAxis {
    /// Snap along the horizontal axis only (`x`).
    X,
    /// Snap along the vertical axis only (`y`).
    #[default]
    Y,
    /// Snap along both horizontal and vertical axes (`both`).
    Both,
}

impl ScrollSnapAxis {
    /// Whether this axis includes horizontal snapping.
    #[inline]
    pub const fn x(self) -> bool {
        !matches!(self, Self::Y)
    }

    /// Whether this axis includes vertical snapping.
    #[inline]
    pub const fn y(self) -> bool {
        !matches!(self, Self::X)
    }

    /// Whether this axis includes `horizontal` (`true` for X, `false` for Y).
    #[inline]
    pub const fn has(self, horizontal: bool) -> bool {
        if horizontal { self.x() } else { self.y() }
    }
}

/// How strictly a scroll viewport snaps to descendant snap points (CSS `scroll-snap-type`).
///
/// Set on a scroll viewport via [`El::scroll_snap_type`]. Defaults to [`ScrollSnapType::None`],
/// incurring zero per-frame work on ordinary scroll containers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollSnapType {
    /// Scroll snapping disabled (the default).
    #[default]
    None,
    /// Always snaps to a snap point after user scrolling, programmatic scrolls
    /// (`Tx::scroll_to*` / `Tx::scroll_page`), and layout or resize changes (`mandatory`).
    Mandatory(ScrollSnapAxis),
    /// Snaps only when the natural resting offset falls within the proximity threshold
    /// (`min(snapport_extent / 3, 200)` points, matching Chromium; `proximity`).
    Proximity(ScrollSnapAxis),
}

impl ScrollSnapType {
    /// Horizontal mandatory snapping (`x mandatory`).
    #[inline]
    pub const fn x_mandatory() -> Self {
        Self::Mandatory(ScrollSnapAxis::X)
    }

    /// Vertical mandatory snapping (`y mandatory`).
    #[inline]
    pub const fn y_mandatory() -> Self {
        Self::Mandatory(ScrollSnapAxis::Y)
    }

    /// Two-axis mandatory snapping (`both mandatory`).
    #[inline]
    pub const fn both_mandatory() -> Self {
        Self::Mandatory(ScrollSnapAxis::Both)
    }

    /// Horizontal proximity snapping (`x proximity`).
    #[inline]
    pub const fn x_proximity() -> Self {
        Self::Proximity(ScrollSnapAxis::X)
    }

    /// Vertical proximity snapping (`y proximity`).
    #[inline]
    pub const fn y_proximity() -> Self {
        Self::Proximity(ScrollSnapAxis::Y)
    }

    /// Two-axis proximity snapping (`both proximity`).
    #[inline]
    pub const fn both_proximity() -> Self {
        Self::Proximity(ScrollSnapAxis::Both)
    }

    /// Whether scroll snapping is active on at least one axis.
    #[inline]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether snapping is mandatory (`ScrollSnapType::Mandatory`).
    #[inline]
    pub const fn is_mandatory(self) -> bool {
        matches!(self, Self::Mandatory(_))
    }

    /// Whether snapping is proximity (`ScrollSnapType::Proximity`).
    #[inline]
    pub const fn is_proximity(self) -> bool {
        matches!(self, Self::Proximity(_))
    }

    /// The active snap axis, or `None` when snapping is disabled.
    #[inline]
    pub const fn axis(self) -> Option<ScrollSnapAxis> {
        match self {
            Self::None => None,
            Self::Mandatory(axis) | Self::Proximity(axis) => Some(axis),
        }
    }

    /// Whether horizontal snapping is active.
    #[inline]
    pub const fn snaps_x(self) -> bool {
        match self {
            Self::None => false,
            Self::Mandatory(axis) | Self::Proximity(axis) => axis.x(),
        }
    }

    /// Whether vertical snapping is active.
    #[inline]
    pub const fn snaps_y(self) -> bool {
        match self {
            Self::None => false,
            Self::Mandatory(axis) | Self::Proximity(axis) => axis.y(),
        }
    }

    /// Whether snapping is active on `horizontal` (`true` for X, `false` for Y).
    #[inline]
    pub const fn snaps(self, horizontal: bool) -> bool {
        if horizontal { self.snaps_x() } else { self.snaps_y() }
    }
}

/// Which edge or center of a snap item aligns with the scroll container's snapport
/// (CSS `scroll-snap-align`).
///
/// On the horizontal axis, `Start` and `End` respect `El::dir` (`Flow::Rtl` aligns start to the
/// right edge and end to the left edge).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollSnapAlign {
    /// Not a snap target on this axis (the default).
    #[default]
    None,
    /// Align the start edge of the snap area with the start edge of the snapport.
    Start,
    /// Align the midpoint of the snap area with the midpoint of the snapport.
    Center,
    /// Align the end edge of the snap area with the end edge of the snapport.
    End,
}

/// Whether a fast fling, wheel step, or paging scroll may pass over a snap item
/// (CSS `scroll-snap-stop`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollSnapStop {
    /// Fast scrolls may pass over this snap item to land on a farther target (the default).
    #[default]
    Normal,
    /// A scroll crossing this snap item stops at it rather than skipping past.
    Always,
}

/// Cold per-element CSS Scroll Snap configuration stored behind `Option<Box<ScrollSnapSpec>>` on
/// `ElCold` and `NodeCold`. Keeping viewport and item fields separate lets a nested scroll
/// container act simultaneously as a vertical snap viewport and a horizontal snap item.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ScrollSnapSpec {
    /// Viewport snap type (`El::scroll_snap_type`).
    pub(crate) snap_type: ScrollSnapType,
    /// Explicit viewport snapport inset `[top, right, bottom, left]` in points
    /// (`El::scroll_padding` / `El::scroll_padding_sides`). `None` falls back to
    /// `ScrollEdges::margin` (`El::scroll_margin`).
    pub(crate) padding: Option<[f32; 4]>,
    /// Item horizontal snap alignment (`El::scroll_snap_align` / `El::scroll_snap_align_xy`).
    pub(crate) align_x: ScrollSnapAlign,
    /// Item vertical snap alignment (`El::scroll_snap_align` / `El::scroll_snap_align_xy`).
    pub(crate) align_y: ScrollSnapAlign,
    /// Item snap-stop rule (`El::scroll_snap_stop`).
    pub(crate) stop: ScrollSnapStop,
    /// Item snap-area outset `[top, right, bottom, left]` in points (`El::scroll_snap_margin` /
    /// `El::scroll_snap_margin_sides`). Positive expands the snap area; negative shrinks it.
    pub(crate) margin: [f32; 4],
}

impl ScrollSnapSpec {
    #[inline]
    pub(crate) fn is_default(&self) -> bool {
        self.snap_type == ScrollSnapType::None
            && self.padding.is_none()
            && self.align_x == ScrollSnapAlign::None
            && self.align_y == ScrollSnapAlign::None
            && self.stop == ScrollSnapStop::Normal
            && self.margin == [0.0; 4]
    }

    #[inline]
    pub(crate) fn align(&self, horizontal: bool) -> ScrollSnapAlign {
        if horizontal { self.align_x } else { self.align_y }
    }

    /// Effective viewport snapport inset `[top, right, bottom, left]`, falling back to the uniform
    /// `El::scroll_margin` viewport inset when `El::scroll_padding` was not set.
    #[inline]
    pub(crate) fn effective_padding(&self, fallback_margin: f32) -> [f32; 4] {
        self.padding.unwrap_or([fallback_margin.max(0.0); 4])
    }
}

/// Type-erased callback backing [`El::on_scroll_snap`], [`El::on_scroll_snap_if`], and
/// [`El::on_scroll_snap_handler`]. Returns `true` when the report changed view-visible state.
pub(crate) type ScrollSnapFn = Rc<dyn Fn(crate::states::States<'_>, Option<&str>) -> bool>;

#[inline]
fn sanitize_non_neg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn sanitize_signed(v: f32) -> f32 {
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

impl El {
    fn edit_scroll_snap(&mut self, f: impl FnOnce(&mut ScrollSnapSpec)) {
        let mut spec = self.cold.scroll_snap.as_deref().copied().unwrap_or_default();
        f(&mut spec);
        if spec.is_default() {
            if self.cold.scroll_snap.is_some() {
                self.cold_mut().scroll_snap = None;
            }
        } else {
            let slot = &mut self.cold_mut().scroll_snap;
            match slot {
                Some(b) => **b = spec,
                None => *slot = Some(Box::new(spec)),
            }
        }
    }

    /// Configures CSS Scroll Snap on a scroll viewport (`x`/`y`/`both`, `mandatory`/`proximity`).
    ///
    /// Applies to user scrolls (wheel notches, trackpad pan/momentum, touch drag/fling, keyboard
    /// scrolling), programmatic scrolls (`Tx::scroll_to*`, `Tx::scroll_page`), and post-layout /
    /// resize re-snapping across mounted descendants (stopping at nested scroll viewports).
    #[inline]
    pub fn scroll_snap_type(mut self, snap: ScrollSnapType) -> Self {
        self.set_scroll_snap_type(snap);
        self
    }

    /// [`El::scroll_snap_type`] in place.
    pub fn set_scroll_snap_type(&mut self, snap: ScrollSnapType) -> &mut Self {
        self.edit_scroll_snap(|s| s.snap_type = snap);
        self
    }

    /// Sets how this element aligns inside its nearest ancestor scroll-snap viewport on both axes
    /// (CSS `scroll-snap-align`). Use [`El::scroll_snap_align_xy`] for independent X/Y alignment.
    #[inline]
    pub fn scroll_snap_align(mut self, align: ScrollSnapAlign) -> Self {
        self.set_scroll_snap_align(align);
        self
    }

    /// [`El::scroll_snap_align`] in place.
    pub fn set_scroll_snap_align(&mut self, align: ScrollSnapAlign) -> &mut Self {
        self.edit_scroll_snap(|s| {
            s.align_x = align;
            s.align_y = align;
        });
        self
    }

    /// Sets independent horizontal (`x`) and vertical (`y`) snap alignment inside a 2D
    /// scroll-snap viewport ([`ScrollSnapAxis::Both`]).
    #[inline]
    pub fn scroll_snap_align_xy(mut self, x: ScrollSnapAlign, y: ScrollSnapAlign) -> Self {
        self.set_scroll_snap_align_xy(x, y);
        self
    }

    /// [`El::scroll_snap_align_xy`] in place.
    pub fn set_scroll_snap_align_xy(&mut self, x: ScrollSnapAlign, y: ScrollSnapAlign) -> &mut Self {
        self.edit_scroll_snap(|s| {
            s.align_x = x;
            s.align_y = y;
        });
        self
    }

    /// Controls whether fast flings, wheel steps, and paging scrolls may pass over this snap item
    /// without stopping (CSS `scroll-snap-stop`).
    #[inline]
    pub fn scroll_snap_stop(mut self, stop: ScrollSnapStop) -> Self {
        self.set_scroll_snap_stop(stop);
        self
    }

    /// [`El::scroll_snap_stop`] in place.
    pub fn set_scroll_snap_stop(&mut self, stop: ScrollSnapStop) -> &mut Self {
        self.edit_scroll_snap(|s| s.stop = stop);
        self
    }

    /// Sets a uniform snapport inset in points on all four sides of a scroll-snap viewport
    /// (CSS `scroll-padding`). Negative and non-finite values clamp to `0.0`.
    ///
    /// When unset, the snapport inset falls back to [`El::scroll_margin`] for backward
    /// compatibility; calling `scroll_padding(0.0)` explicitly overrides it to zero.
    #[inline]
    pub fn scroll_padding(mut self, pts: f32) -> Self {
        self.set_scroll_padding(pts);
        self
    }

    /// [`El::scroll_padding`] in place.
    pub fn set_scroll_padding(&mut self, pts: f32) -> &mut Self {
        let p = sanitize_non_neg(pts);
        self.set_scroll_padding_sides([p, p, p, p])
    }

    /// Sets per-side snapport insets `[top, right, bottom, left]` in points on a scroll-snap
    /// viewport (CSS `scroll-padding`). Negative and non-finite values clamp to `0.0`.
    #[inline]
    pub fn scroll_padding_sides(mut self, sides: [f32; 4]) -> Self {
        self.set_scroll_padding_sides(sides);
        self
    }

    /// [`El::scroll_padding_sides`] in place.
    pub fn set_scroll_padding_sides(&mut self, sides: [f32; 4]) -> &mut Self {
        let clean = sides.map(sanitize_non_neg);
        self.edit_scroll_snap(|s| s.padding = Some(clean));
        self
    }

    /// Sets a uniform snap-area outset in points on all four sides of a snap child
    /// (CSS `scroll-margin`). Positive values expand the snap area; negative values shrink it.
    /// Non-finite values normalize to `0.0`.
    ///
    /// Distinct from [`El::scroll_margin`] (which sets the viewport's legacy reveal inset) so a
    /// nested scroll container can declare both viewport padding and child snap margin cleanly.
    #[inline]
    pub fn scroll_snap_margin(mut self, pts: f32) -> Self {
        self.set_scroll_snap_margin(pts);
        self
    }

    /// [`El::scroll_snap_margin`] in place.
    pub fn set_scroll_snap_margin(&mut self, pts: f32) -> &mut Self {
        let m = sanitize_signed(pts);
        self.set_scroll_snap_margin_sides([m, m, m, m])
    }

    /// Sets per-side snap-area outsets `[top, right, bottom, left]` in points on a snap child
    /// (CSS `scroll-margin`). Signed finite values are preserved; non-finite values normalize to
    /// `0.0`.
    #[inline]
    pub fn scroll_snap_margin_sides(mut self, sides: [f32; 4]) -> Self {
        self.set_scroll_snap_margin_sides(sides);
        self
    }

    /// [`El::scroll_snap_margin_sides`] in place.
    pub fn set_scroll_snap_margin_sides(&mut self, sides: [f32; 4]) -> &mut Self {
        let clean = sides.map(sanitize_signed);
        self.edit_scroll_snap(|s| s.margin = clean);
        self
    }

    /// On a scroll-snap viewport, called once when scroll motion settles (and once after initial
    /// layout) whenever the snapped child's `.key(..)` changes, never mid-drag or mid-glide
    /// (like CSS `scrollsnapchange`). Reports `None` when settled off any snap point (for example
    /// in [`ScrollSnapType::Proximity`]) or when the snapped child has no explicit key.
    pub fn on_scroll_snap<S: 'static>(self, f: impl Fn(&mut S, Option<&str>) + 'static) -> Self {
        self.on_scroll_snap_if(move |s, key| {
            f(s, key);
            true
        })
    }

    /// Like [`El::on_scroll_snap`], but returning `false` skips rebuilding the view.
    pub fn on_scroll_snap_if<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>) -> bool + 'static,
    ) -> Self {
        self.handlers.on_scroll_snap = Some(Rc::new(move |s, key| f(downcast::<S>(s), key)));
        self
    }
}