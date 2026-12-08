//! Grow, padding, margins, gaps, flex alignment and min and max sizes.

use super::*;

impl El {
    /// Take a `g` share of the free space along the parent's main axis (CSS `flex: g 1 0`).
    ///
    /// This also sets flex-basis to 0 and allows shrinking, so the element's own content does
    /// not size it: it is only as big as the space the parent has left over. Inside a parent
    /// with no bounded height (an auto-height column) there is no free space, and a grown
    /// `.scroll(..)` viewport collapses to 0 pt. Bound an ancestor's height (`.h(..)`,
    /// `.h_full()`, or a grown child of a bounded parent), or use `.min_h(..)` for a floor.
    /// A grown column that holds its own flex content also needs `.min_h(0.0)` (see
    /// [`El::min_h`]).
    #[inline]
    pub fn grow(mut self, g: f32) -> Self {
        self.set_grow(g);
        self
    }
    /// [`El::grow`] in place.
    #[inline]
    pub fn set_grow(&mut self, g: f32) -> &mut Self {
        self.style.set_grow(g);
        self
    }
    #[inline]
    pub fn padding(mut self, p: f32) -> Self {
        self.set_padding(p);
        self
    }
    /// [`El::padding`] in place.
    #[inline]
    pub fn set_padding(&mut self, p: f32) -> &mut Self {
        self.style.set_padding_all(p);
        self
    }
    #[inline]
    pub fn px(mut self, p: f32) -> Self {
        self.set_px(p);
        self
    }
    /// [`El::px`] in place.
    #[inline]
    pub fn set_px(&mut self, p: f32) -> &mut Self {
        self.style.set_pad_left(p);
        self.style.set_pad_right(p);
        self
    }
    #[inline]
    pub fn py(mut self, p: f32) -> Self {
        self.set_py(p);
        self
    }
    /// [`El::py`] in place.
    #[inline]
    pub fn set_py(&mut self, p: f32) -> &mut Self {
        self.style.set_pad_top(p);
        self.style.set_pad_bottom(p);
        self
    }
    #[inline]
    pub fn pt(mut self, p: f32) -> Self {
        self.set_pt(p);
        self
    }
    /// [`El::pt`] in place.
    #[inline]
    pub fn set_pt(&mut self, p: f32) -> &mut Self {
        self.style.set_pad_top(p);
        self
    }
    #[inline]
    pub fn pb(mut self, p: f32) -> Self {
        self.set_pb(p);
        self
    }
    /// [`El::pb`] in place.
    #[inline]
    pub fn set_pb(&mut self, p: f32) -> &mut Self {
        self.style.set_pad_bottom(p);
        self
    }
    #[inline]
    pub fn pl(mut self, p: f32) -> Self {
        self.set_pl(p);
        self
    }
    /// [`El::pl`] in place.
    #[inline]
    pub fn set_pl(&mut self, p: f32) -> &mut Self {
        self.style.set_pad_left(p);
        self
    }
    #[inline]
    pub fn ml(mut self, m: f32) -> Self {
        self.set_ml(m);
        self
    }
    /// [`El::ml`] in place.
    #[inline]
    pub fn set_ml(&mut self, m: f32) -> &mut Self {
        self.style.set_margin_left(m);
        self
    }
    #[inline]
    pub fn mr(mut self, m: f32) -> Self {
        self.set_mr(m);
        self
    }
    /// [`El::mr`] in place.
    #[inline]
    pub fn set_mr(&mut self, m: f32) -> &mut Self {
        self.style.set_margin_right(m);
        self
    }
    #[inline]
    pub fn gap(mut self, g: f32) -> Self {
        self.set_gap(g);
        self
    }
    /// [`El::gap`] in place.
    #[inline]
    pub fn set_gap(&mut self, g: f32) -> &mut Self {
        self.style.set_gap(g, g);
        self
    }
    /// Centre children on the cross axis.
    #[inline]
    pub fn center_y(mut self) -> Self {
        self.set_center_y();
        self
    }
    /// [`El::center_y`] in place.
    #[inline]
    pub fn set_center_y(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::CENTER);
        self
    }
    #[inline]
    pub fn center(mut self) -> Self {
        self.set_center();
        self
    }
    /// [`El::center`] in place.
    #[inline]
    pub fn set_center(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::CENTER);
        self.style.set_justify_content(JustifyContent::CENTER);
        self
    }
    #[inline]
    pub fn justify_between(mut self) -> Self {
        self.set_justify_between();
        self
    }
    /// [`El::justify_between`] in place.
    #[inline]
    pub fn set_justify_between(&mut self) -> &mut Self {
        self.style.set_justify_content(JustifyContent::SPACE_BETWEEN);
        self
    }
    #[inline]
    pub fn justify_end(mut self) -> Self {
        self.set_justify_end();
        self
    }
    /// [`El::justify_end`] in place.
    #[inline]
    pub fn set_justify_end(&mut self) -> &mut Self {
        self.style.set_justify_content(JustifyContent::FLEX_END);
        self
    }
    /// Wrap children onto new lines (CSS `flex-wrap: wrap`).
    #[inline]
    pub fn flex_wrap(mut self) -> Self {
        self.set_flex_wrap();
        self
    }
    /// [`El::flex_wrap`] in place.
    #[inline]
    pub fn set_flex_wrap(&mut self) -> &mut Self {
        self.style.set_flex_wrap(FlexWrap::Wrap);
        self
    }
    /// Align children to the start of the cross axis (CSS `align-items: flex-start`).
    #[inline]
    pub fn items_start(mut self) -> Self {
        self.set_items_start();
        self
    }
    /// [`El::items_start`] in place.
    #[inline]
    pub fn set_items_start(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::FLEX_START);
        self
    }
    /// Align children to the end of the cross axis (CSS `align-items: flex-end`).
    #[inline]
    pub fn items_end(mut self) -> Self {
        self.set_items_end();
        self
    }
    /// [`El::items_end`] in place.
    #[inline]
    pub fn set_items_end(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::FLEX_END);
        self
    }
    /// Centre children on the cross axis (CSS `align-items: center`; same as `center_y`).
    #[inline]
    pub fn items_center(mut self) -> Self {
        self.set_items_center();
        self
    }
    /// [`El::items_center`] in place.
    #[inline]
    pub fn set_items_center(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::CENTER);
        self
    }
    /// Stretch children across the cross axis (CSS `align-items: stretch`).
    #[inline]
    pub fn items_stretch(mut self) -> Self {
        self.set_items_stretch();
        self
    }
    /// [`El::items_stretch`] in place.
    #[inline]
    pub fn set_items_stretch(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::STRETCH);
        self
    }
    /// Align children on their first baselines along the cross axis (CSS `align-items: baseline`).
    ///
    /// On a horizontal row, text, rich text, and text input leaves align by their first line's
    /// alphabetic baseline, containers synthesize their first baseline from their startmost
    /// baseline-aligned (or first in-flow) child per CSS Flexbox, and elements without text fall
    /// back to their bottom edge.
    #[inline]
    pub fn items_baseline(mut self) -> Self {
        self.set_items_baseline();
        self
    }
    /// [`El::items_baseline`] in place.
    #[inline]
    pub fn set_items_baseline(&mut self) -> &mut Self {
        self.style.set_align_items(AlignItems::BASELINE);
        self
    }
    /// This element's own cross-axis alignment (CSS `align-self`).
    #[inline]
    pub fn self_start(mut self) -> Self {
        self.set_self_start();
        self
    }
    /// [`El::self_start`] in place.
    #[inline]
    pub fn set_self_start(&mut self) -> &mut Self {
        self.style.set_align_self(Some(AlignSelf::FLEX_START));
        self
    }
    #[inline]
    pub fn self_center(mut self) -> Self {
        self.set_self_center();
        self
    }
    /// [`El::self_center`] in place.
    #[inline]
    pub fn set_self_center(&mut self) -> &mut Self {
        self.style.set_align_self(Some(AlignSelf::CENTER));
        self
    }
    #[inline]
    pub fn self_end(mut self) -> Self {
        self.set_self_end();
        self
    }
    /// [`El::self_end`] in place.
    #[inline]
    pub fn set_self_end(&mut self) -> &mut Self {
        self.style.set_align_self(Some(AlignSelf::FLEX_END));
        self
    }
    #[inline]
    pub fn self_stretch(mut self) -> Self {
        self.set_self_stretch();
        self
    }
    /// [`El::self_stretch`] in place.
    #[inline]
    pub fn set_self_stretch(&mut self) -> &mut Self {
        self.style.set_align_self(Some(AlignSelf::STRETCH));
        self
    }
    /// This element's own cross-axis alignment on its first baseline (CSS `align-self: baseline`).
    #[inline]
    pub fn self_baseline(mut self) -> Self {
        self.set_self_baseline();
        self
    }
    /// [`El::self_baseline`] in place.
    #[inline]
    pub fn set_self_baseline(&mut self) -> &mut Self {
        self.style.set_align_self(Some(AlignSelf::BASELINE));
        self
    }
    /// Reset this element's cross-axis alignment to defer to the parent's `align-items`
    /// (CSS `align-self: auto`).
    ///
    /// ```
    /// # use rune::el;
    /// # let control = el();
    /// # let _ =
    /// control.self_start().self_auto()
    /// # ;
    /// ```
    #[inline]
    pub fn self_auto(mut self) -> Self {
        self.set_self_auto();
        self
    }
    /// [`El::self_auto`] in place.
    ///
    /// ```
    /// # use rune::el;
    /// # let mut control = el();
    /// control.set_self_auto();
    /// ```
    #[inline]
    pub fn set_self_auto(&mut self) -> &mut Self {
        self.style.set_align_self(None);
        self
    }
    /// Pack children at the start of the main axis (CSS `justify-content: flex-start`).
    #[inline]
    pub fn justify_start(mut self) -> Self {
        self.set_justify_start();
        self
    }
    /// [`El::justify_start`] in place.
    #[inline]
    pub fn set_justify_start(&mut self) -> &mut Self {
        self.style.set_justify_content(JustifyContent::FLEX_START);
        self
    }
    /// Centre children on the main axis (CSS `justify-content: center`).
    #[inline]
    pub fn justify_center(mut self) -> Self {
        self.set_justify_center();
        self
    }
    /// [`El::justify_center`] in place.
    #[inline]
    pub fn set_justify_center(&mut self) -> &mut Self {
        self.style.set_justify_content(JustifyContent::CENTER);
        self
    }
    /// CSS `justify-content: space-around`.
    pub fn justify_around(mut self) -> Self {
        self.style.set_justify_content(JustifyContent::SPACE_AROUND);
        self
    }
    /// CSS `justify-content: space-evenly`.
    pub fn justify_evenly(mut self) -> Self {
        self.style.set_justify_content(JustifyContent::SPACE_EVENLY);
        self
    }
    /// Minimum width in points. Preserved by [`El::shrink`], [`El::shrink_by`], and the
    /// single-line truncation builders in either call order; pass `.min_w(0.0)` after an earlier
    /// explicit minimum to override it down to zero.
    #[inline]
    pub fn min_w(mut self, w: f32) -> Self {
        self.set_min_w(w);
        self
    }
    /// [`El::min_w`] in place.
    #[inline]
    pub fn set_min_w(&mut self, w: f32) -> &mut Self {
        self.style.set_min_width(length(w));
        self
    }
    #[inline]
    pub fn max_h(mut self, h: f32) -> Self {
        self.set_max_h(h);
        self
    }
    /// [`El::max_h`] in place.
    #[inline]
    pub fn set_max_h(&mut self, h: f32) -> &mut Self {
        self.style.set_max_height(length(h));
        self
    }
    /// Separate row and column gaps (CSS `row-gap`, `column-gap`).
    #[inline]
    pub fn gaps(mut self, row: f32, column: f32) -> Self {
        self.set_gaps(row, column);
        self
    }
    /// [`El::gaps`] in place.
    #[inline]
    pub fn set_gaps(&mut self, row: f32, column: f32) -> &mut Self {
        self.style.set_gap(column, row);
        self
    }
    #[inline]
    pub fn max_w(mut self, w: f32) -> Self {
        self.set_max_w(w);
        self
    }
    /// [`El::max_w`] in place.
    #[inline]
    pub fn set_max_w(&mut self, w: f32) -> &mut Self {
        self.style.set_max_width(length(w));
        self
    }
    /// Minimum height in points.
    ///
    /// Flex items default to a minimum of their content height (CSS `min-height: auto`), so a
    /// nested flex column with tall content overflows its parent instead of shrinking, and a
    /// scroll viewport inside it never gets to scroll. Put `.min_h(0.0)` on each flex column
    /// between the bounded ancestor and the viewport:
    ///
    /// ```
    /// # use rune::{ScrollSpec, col, el};
    /// # let (header, list) = (el(), el());
    /// # let _ =
    /// col().h_full().child(header).child(
    ///     col().grow(1.0).min_h(0.0).child(col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(list)),
    /// )
    /// # ;
    /// ```
    #[inline]
    pub fn min_h(mut self, h: f32) -> Self {
        self.set_min_h(h);
        self
    }
    /// [`El::min_h`] in place.
    #[inline]
    pub fn set_min_h(&mut self, h: f32) -> &mut Self {
        self.style.set_min_height(length(h));
        self
    }
    /// Left and right margin together (CSS `margin-inline`).
    #[inline]
    pub fn mx(mut self, m: f32) -> Self {
        self.set_mx(m);
        self
    }
    /// [`El::mx`] in place.
    #[inline]
    pub fn set_mx(&mut self, m: f32) -> &mut Self {
        self.style.set_margin_x(m);
        self
    }
    /// Top and bottom margin together (CSS `margin-block`).
    #[inline]
    pub fn my(mut self, m: f32) -> Self {
        self.set_my(m);
        self
    }
    /// [`El::my`] in place.
    #[inline]
    pub fn set_my(&mut self, m: f32) -> &mut Self {
        self.style.set_margin_y(m);
        self
    }
    #[inline]
    pub fn mt(mut self, m: f32) -> Self {
        self.set_mt(m);
        self
    }
    /// [`El::mt`] in place.
    #[inline]
    pub fn set_mt(&mut self, m: f32) -> &mut Self {
        self.style.set_margin_top(m);
        self
    }
    #[inline]
    pub fn mb(mut self, m: f32) -> Self {
        self.set_mb(m);
        self
    }
    /// [`El::mb`] in place.
    #[inline]
    pub fn set_mb(&mut self, m: f32) -> &mut Self {
        self.style.set_margin_bottom(m);
        self
    }
    #[inline]
    pub fn pr(mut self, p: f32) -> Self {
        self.set_pr(p);
        self
    }
    /// [`El::pr`] in place.
    #[inline]
    pub fn set_pr(&mut self, p: f32) -> &mut Self {
        self.style.set_pad_right(p);
        self
    }
}
