//! Grow, padding, margins, gaps, flex alignment and min and max sizes.

use super::*;

#[inline]
fn non_neg_finite(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

impl El {
    el_setter_pairs! {
        /// Take a `g` share of the free space along the parent's main axis (CSS `flex: g 1 0`).
        ///
        /// This also sets flex-basis to 0 and allows shrinking, so the element's own content does
        /// not size it: it is only as big as the space the parent has left over. Inside a parent
        /// with no bounded height (an auto-height column) there is no free space, and a grown
        /// `.scroll(..)` viewport collapses to 0 pt. Bound an ancestor's height (`.h(..)`,
        /// `.h_full()`, or a grown child of a bounded parent), or use `.min_h(..)` for a floor.
        /// A grown column that holds its own flex content also needs `.min_h(0.0)` (see
        /// [`El::min_h`]).
        [style(set_grow)] grow / set_grow(g: f32) => g;
        [style(set_padding_all)] padding / set_padding(p: f32) => p;
        [fn(e)] px / set_px(p: f32) => { e.style.set_pad_left(p); e.style.set_pad_right(p); };
        [fn(e)] py / set_py(p: f32) => { e.style.set_pad_top(p); e.style.set_pad_bottom(p); };
        [style(set_pad_top)] pt / set_pt(p: f32) => p;
        [style(set_pad_bottom)] pb / set_pb(p: f32) => p;
        [style(set_pad_left)] pl / set_pl(p: f32) => p;
        [style(set_margin_left)] ml / set_ml(m: f32) => m;
        [style(set_margin_right)] mr / set_mr(m: f32) => m;
        [style(set_gap)] gap / set_gap(g: f32) => g, g;
        /// Centre children on the cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-items: center`, same as [`El::items_center`]).
        [style(set_align_items)] center_y / set_center_y() => AlignItems::CENTER;
        /// Centre children on both axes in `row()`/`el()` and `col()` (sets `align-items: center` and `justify-content: center`).
        [fn(e)] center / set_center() => {
            e.style.set_align_items(AlignItems::CENTER);
            e.style.set_justify_content(JustifyContent::CENTER);
        };
        /// Space children evenly along the main axis with flush ends (horizontal in `row()`/`el()`, vertical in `col()`; CSS `justify-content: space-between`).
        [style(set_justify_content)] justify_between / set_justify_between() => JustifyContent::SPACE_BETWEEN;
        /// Pack children at the end of the main axis (horizontal in `row()`/`el()`, vertical in `col()`; CSS `justify-content: flex-end`).
        [style(set_justify_content)] justify_end / set_justify_end() => JustifyContent::FLEX_END;
        /// Wrap children onto new lines (CSS `flex-wrap: wrap`).
        [style(set_flex_wrap)] flex_wrap / set_flex_wrap() => FlexWrap::Wrap;
        /// Align children to the start of the cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-items: flex-start`).
        [style(set_align_items)] items_start / set_items_start() => AlignItems::FLEX_START;
        /// Align children to the end of the cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-items: flex-end`).
        [style(set_align_items)] items_end / set_items_end() => AlignItems::FLEX_END;
        /// Centre children on the cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-items: center`, same as [`El::center_y`]).
        [style(set_align_items)] items_center / set_items_center() => AlignItems::CENTER;
        /// Stretch children across the cross axis (vertical in `row()`/`el()`, horizontal in `col()`; default CSS `align-items: stretch`).
        [style(set_align_items)] items_stretch / set_items_stretch() => AlignItems::STRETCH;
        /// Align children on their first baselines along the cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-items: baseline`).
        ///
        /// On a horizontal row, text, rich text, and text input leaves align by their first line's
        /// alphabetic baseline, containers synthesize their first baseline from their startmost
        /// baseline-aligned (or first in-flow) child per CSS Flexbox, and elements without text fall
        /// back to their bottom edge.
        [style(set_align_items)] items_baseline / set_items_baseline() => AlignItems::BASELINE;
        /// Align this child to the start of the parent's cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-self: flex-start`).
        [style(set_align_self)] self_start / set_self_start() => Some(AlignSelf::FLEX_START);
        /// Centre this child on the parent's cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-self: center`).
        [style(set_align_self)] self_center / set_self_center() => Some(AlignSelf::CENTER);
        /// Align this child to the end of the parent's cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-self: flex-end`).
        [style(set_align_self)] self_end / set_self_end() => Some(AlignSelf::FLEX_END);
        /// Stretch this child across the parent's cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-self: stretch`).
        [style(set_align_self)] self_stretch / set_self_stretch() => Some(AlignSelf::STRETCH);
        /// Align this child on its first baseline along the parent's cross axis (vertical in `row()`/`el()`, horizontal in `col()`; CSS `align-self: baseline`).
        [style(set_align_self)] self_baseline / set_self_baseline() => Some(AlignSelf::BASELINE);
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
        [style(set_align_self)] self_auto /
        /// [`El::self_auto`] in place.
        ///
        /// ```
        /// # use rune::el;
        /// # let mut control = el();
        /// control.set_self_auto();
        /// ```
        set_self_auto() => None;
        /// Pack children at the start of the main axis (horizontal in `row()`/`el()`, vertical in `col()`; default CSS `justify-content: flex-start`).
        [style(set_justify_content)] justify_start / set_justify_start() => JustifyContent::FLEX_START;
        /// Centre children on the main axis (horizontal in `row()`/`el()`, vertical in `col()`; CSS `justify-content: center`).
        [style(set_justify_content)] justify_center / set_justify_center() => JustifyContent::CENTER;
        /// Initial main-axis size of a flex item in points before growing or shrinking (CSS
        /// `flex-basis: <points>px`). Non-finite or negative values clamp to `0.0`.
        ///
        /// Call after [`El::grow`] to combine a non-zero basis with growth and shrinking
        /// (CSS `flex: g 1 <points>px`).
        [style(set_flex_basis)] flex_basis / set_flex_basis(points: f32) => length(non_neg_finite(points));
        /// Initial main-axis size of a flex item as a fraction of its flex container's main size
        /// before growing or shrinking (CSS `flex-basis: 50%` is `.flex_basis_frac(0.5)`).
        /// Non-finite or negative values clamp to `0.0`.
        ///
        /// Call after [`El::grow`] to combine a fractional basis with growth and shrinking
        /// (CSS `flex: g 1 <percent>`).
        [style(set_flex_basis)] flex_basis_frac / set_flex_basis_frac(f: f32) => percent(non_neg_finite(f));
        /// Minimum width in points. Preserved by [`El::shrink`], [`El::shrink_by`], and the
        /// single-line truncation builders in either call order; pass `.min_w(0.0)` after an earlier
        /// explicit minimum to override it down to zero.
        [style(set_min_width)] min_w / set_min_w(w: f32) => length(w);
        /// Minimum width as a fraction of the parent's width (CSS `min-width: 40%` is
        /// `.min_w_frac(0.4)`). Non-finite or negative values clamp to `0.0`. Preserved by
        /// [`El::shrink`], [`El::shrink_by`], and the single-line truncation builders in either
        /// call order.
        [style(set_min_width)] min_w_frac / set_min_w_frac(f: f32) => percent(non_neg_finite(f));
        [style(set_max_height)] max_h / set_max_h(h: f32) => length(h);
        /// Cap height to the parent's height (CSS `max-height: 100%`; shorthand for
        /// `.max_h_frac(1.0)`).
        [style(set_max_height)] max_h_full / set_max_h_full() => percent(1.0);
        /// Maximum height as a fraction of the parent's height (CSS `max-height: 80%` is
        /// `.max_h_frac(0.8)`). Non-finite or negative values clamp to `0.0`.
        [style(set_max_height)] max_h_frac / set_max_h_frac(f: f32) => percent(non_neg_finite(f));
        /// Separate row and column gaps (CSS `row-gap`, `column-gap`).
        [style(set_gap)] gaps / set_gaps(row: f32, column: f32) => column, row;
        [style(set_max_width)] max_w / set_max_w(w: f32) => length(w);
        /// Cap width to the parent's width (CSS `max-width: 100%`; shorthand for
        /// `.max_w_frac(1.0)`).
        [style(set_max_width)] max_w_full / set_max_w_full() => percent(1.0);
        /// Maximum width as a fraction of the parent's width (CSS `max-width: 80%` is
        /// `.max_w_frac(0.8)`). Non-finite or negative values clamp to `0.0`.
        [style(set_max_width)] max_w_frac / set_max_w_frac(f: f32) => percent(non_neg_finite(f));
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
        [style(set_min_height)] min_h / set_min_h(h: f32) => length(h);
        /// Minimum height as a fraction of the parent's height (CSS `min-height: 40%` is
        /// `.min_h_frac(0.4)`). Non-finite or negative values clamp to `0.0`.
        [style(set_min_height)] min_h_frac / set_min_h_frac(f: f32) => percent(non_neg_finite(f));
        /// Left and right margin together (CSS `margin-inline`).
        [style(set_margin_x)] mx / set_mx(m: f32) => m;
        /// Top and bottom margin together (CSS `margin-block`).
        [style(set_margin_y)] my / set_my(m: f32) => m;
        [style(set_margin_top)] mt / set_mt(m: f32) => m;
        [style(set_margin_bottom)] mb / set_mb(m: f32) => m;
        [style(set_pad_right)] pr / set_pr(p: f32) => p;
    }

    el_cold_setters! {
        /// Space children along the main axis with half-size outer gaps (horizontal in `row()`/`el()`, vertical in `col()`; CSS `justify-content: space-around`).
        [style(set_justify_content)] justify_around() => JustifyContent::SPACE_AROUND;
        /// Space children along the main axis with equal gaps including edges (horizontal in `row()`/`el()`, vertical in `col()`; CSS `justify-content: space-evenly`).
        [style(set_justify_content)] justify_evenly() => JustifyContent::SPACE_EVENLY;
    }

    /// Like [`El::self_center`], clamping the border box inside `[0, line_cross_size]` after
    /// cross-axis margins so a stale one-sided nudge margin cannot push a child past either edge.
    #[doc(hidden)]
    #[inline]
    pub fn self_center_clamped(mut self) -> Self {
        self.style.set_align_self(Some(AlignSelf::CENTER_CLAMPED));
        self
    }
}

/// A horizontal flex container laying children out in reverse main-axis order (CSS
/// `flex-direction: row-reverse`).
///
/// In left-to-right flow, children start at the right edge and flow leftward; in right-to-left
/// flow ([`El::dir`]), layout mirrors so children start at the left edge and flow rightward.
/// Logical child order and `Tab` focus order remain unchanged.
#[inline]
pub fn row_reverse() -> El {
    crate::el::base(FlexDirection::RowReverse)
}

/// A vertical flex container laying children out in reverse main-axis order (CSS
/// `flex-direction: column-reverse`).
///
/// Children start at the bottom edge and flow upward. Logical child order and `Tab` focus order
/// remain unchanged.
#[inline]
pub fn col_reverse() -> El {
    crate::el::base(FlexDirection::ColumnReverse)
}
