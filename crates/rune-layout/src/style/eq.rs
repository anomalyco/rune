//! Conversions between [`LayoutStyle`] and [`Style`], equality, and heap byte accounting.

use core::hash::BuildHasher;
use std::collections::HashSet;
use std::rc::Rc;

use crate::length::{
    AutoRepeatMode, GridStyle, GridTemplateComponent, GridTemplateRepetition, GridTrack,
    MAX_GRID_TRACKS, RepetitionCount, TrackDef, TrackTag,
};
use crate::types::{Display, Style};

use super::cold::{MISC_IS_COMP_REPLACED, MISC_IS_REPLACED, MISC_IS_TABLE};
use super::overflow::pack_rect_lp;
use super::*;

fn track_def_to_components(td: &Option<TrackDef>) -> Vec<GridTemplateComponent> {
    match td {
        None => Vec::new(),
        Some(TrackDef::Explicit(tracks)) => {
            tracks.iter().copied().map(GridTemplateComponent::Single).collect()
        }
        Some(TrackDef::AutoRepeat { mode, min_px, share }) => {
            let count = match mode {
                AutoRepeatMode::AutoFit => RepetitionCount::AutoFit,
                AutoRepeatMode::AutoFill => RepetitionCount::AutoFill,
            };
            vec![GridTemplateComponent::Repeat(GridTemplateRepetition {
                count,
                tracks: vec![GridTrack::from_min_share(*min_px, *share)],
            })]
        }
    }
}

fn components_to_track_def(comps: &[GridTemplateComponent]) -> Option<TrackDef> {
    if comps.is_empty() {
        return None;
    }
    if comps.len() == 1
        && let GridTemplateComponent::Repeat(rep) = &comps[0]
        && rep.tracks.len() == 1
    {
        let mode = match rep.count {
            RepetitionCount::AutoFit => Some(AutoRepeatMode::AutoFit),
            RepetitionCount::AutoFill => Some(AutoRepeatMode::AutoFill),
            RepetitionCount::Count(_) => None,
        };
        if let Some(mode) = mode {
            let t = rep.tracks[0];
            if t.min_tag == TrackTag::Fixed && t.min_val.is_finite() && t.min_val >= 0.0 {
                if t.max_tag == TrackTag::Fr && t.max_val.is_finite() && t.max_val > 0.0 {
                    return Some(TrackDef::AutoRepeat { mode, min_px: t.min_val, share: t.max_val });
                }
                if t.max_tag == TrackTag::Fixed && t.max_val == t.min_val {
                    return Some(TrackDef::AutoRepeat { mode, min_px: t.min_val, share: 0.0 });
                }
            }
        }
    }
    let repeat_count = |count| match count {
        RepetitionCount::Count(n) => usize::from(n),
        RepetitionCount::AutoFit | RepetitionCount::AutoFill => 1,
    };
    let mut exact_len = 0usize;
    for c in comps {
        match c {
            GridTemplateComponent::Single(_) => exact_len = exact_len.saturating_add(1),
            GridTemplateComponent::Repeat(rep) => {
                exact_len = exact_len
                    .saturating_add(rep.tracks.len().saturating_mul(repeat_count(rep.count)));
            }
        }
        if exact_len >= MAX_GRID_TRACKS {
            exact_len = MAX_GRID_TRACKS;
            break;
        }
    }
    if exact_len == 0 {
        return None;
    }
    let mut flat = Vec::with_capacity(exact_len);
    for c in comps {
        if flat.len() == MAX_GRID_TRACKS {
            break;
        }
        match c {
            GridTemplateComponent::Single(t) => flat.push(*t),
            GridTemplateComponent::Repeat(rep) => {
                if rep.tracks.is_empty() {
                    continue;
                }
                for _ in 0..repeat_count(rep.count) {
                    let rem = MAX_GRID_TRACKS - flat.len();
                    if rem == 0 {
                        break;
                    }
                    let take = rep.tracks.len().min(rem);
                    flat.extend_from_slice(&rep.tracks[..take]);
                }
            }
        }
    }
    debug_assert_eq!(flat.len(), exact_len);
    Some(TrackDef::Explicit(flat.into_boxed_slice()))
}

#[inline(always)]
fn style_has_grid_tracks(s: &Style) -> bool {
    (s.grid_template_columns.len()
        | s.grid_template_rows.len()
        | s.grid_auto_columns.len()
        | s.grid_auto_rows.len())
        != 0
}

#[inline(always)]
fn mark_style_modes(s: &Style) {
    crate::solver::mark_display(s.display);
    if style_has_grid_tracks(s) {
        crate::solver::mark_css_grid();
    }
}

#[inline(always)]
fn mark_style_mode_delta(prev_disp: Display, prev_has_grid: bool, next: &Style) {
    if next.display != prev_disp {
        crate::solver::mark_display(next.display);
    }
    if !prev_has_grid && style_has_grid_tracks(next) {
        crate::solver::mark_css_grid();
    }
}

enum AutoTracksInput<'a> {
    Owned(Vec<GridTrack>, Vec<GridTrack>),
    Slices(&'a [GridTrack], &'a [GridTrack]),
}

impl AutoTracksInput<'_> {
    #[inline]
    fn is_empty(&self) -> bool {
        match self {
            Self::Owned(cols, rows) => cols.is_empty() && rows.is_empty(),
            Self::Slices(cols, rows) => cols.is_empty() && rows.is_empty(),
        }
    }

    #[inline]
    fn apply(self, gs: &mut GridStyle) {
        match self {
            Self::Owned(cols, rows) => ColdStyle::set_auto_tracks(gs, cols, rows),
            Self::Slices(cols, rows) => ColdStyle::set_auto_tracks_from_slices(gs, cols, rows),
        }
    }
}

impl LayoutStyle {
    pub(super) fn from_style_unhooked(mut s: Style) -> Self {
        let auto_cols = core::mem::take(&mut s.grid_auto_columns);
        let auto_rows = core::mem::take(&mut s.grid_auto_rows);
        Self::from_style_parts(&s, AutoTracksInput::Owned(auto_cols, auto_rows))
    }

    fn from_style_ref_unhooked(s: &Style) -> Self {
        Self::from_style_parts(s, AutoTracksInput::Slices(&s.grid_auto_columns, &s.grid_auto_rows))
    }

    fn from_style_parts(s: &Style, auto_tracks: AutoTracksInput<'_>) -> Self {
        let mut out = Self {
            box_flags: pack_box_flags(s.flex_direction, s.flex_wrap, s.overflow.x, s.overflow.y),
            align_items_u8: pack_align_items(s.align_items),
            align_self_u8: pack_align_self(s.align_self),
            justify_content_u8: pack_align_content(s.justify_content),
            align_content_u8: pack_align_content(s.align_content),
            ..Self::default()
        };
        out.set_position(s.position);
        out.set_width(s.size.width);
        out.set_height(s.size.height);
        out.set_min_width(s.min_size.width);
        out.set_min_height(s.min_size.height);
        out.set_max_width(s.max_size.width);
        out.set_max_height(s.max_size.height);
        out.set_padding_rect(s.padding);
        out.set_gap_size(s.gap);
        out.set_flex_grow(s.flex_grow);
        out.set_flex_shrink(s.flex_shrink);
        out.set_flex_basis(s.flex_basis);
        out.set_margin(s.margin);
        out.set_inset(s.inset);
        let (b_vals, b_tags) = pack_rect_lp(&s.border);
        if b_vals != [0; 4] || b_tags != 0 {
            out.modify_bm(|bm| bm.set_border_raw(b_vals, b_tags));
        }
        out.set_aspect_ratio(s.aspect_ratio);
        out.set_contain(s.contain);
        out.set_justify_items(s.justify_items);
        out.set_justify_self(s.justify_self);
        out.set_grid_auto_flow(s.grid_auto_flow);
        out.set_grid_row(s.grid_row);
        out.set_grid_column(s.grid_column);
        out.set_box_sizing(s.box_sizing);
        out.set_direction(s.direction);
        out.set_text_align(s.text_align);
        out.set_order(s.order);
        out.set_scrollbar_width(s.scrollbar_width);
        let misc = (if s.item_is_table { MISC_IS_TABLE } else { 0 })
            | (if s.item_is_replaced { MISC_IS_REPLACED } else { 0 })
            | (if s.item_is_compressible_replaced { MISC_IS_COMP_REPLACED } else { 0 });
        if misc != 0 {
            out.modify_bm(|bm| bm.misc_flags |= misc);
        }
        let cols = components_to_track_def(&s.grid_template_columns);
        let rows = components_to_track_def(&s.grid_template_rows);
        if cols.is_some() || rows.is_some() || !auto_tracks.is_empty() {
            out.modify_grid(|g| {
                g.cols = cols;
                g.rows = rows;
                auto_tracks.apply(g);
            });
        }
        let disp_code = match s.display {
            Display::None => {
                if out.extra.as_deref().is_some_and(ColdStyle::has_grid_fields) {
                    DISP_NONE_WAS_GRID
                } else {
                    DISP_NONE_WAS_FLEX
                }
            }
            other => encode_display(other),
        };
        out.mode_flags = (out.mode_flags & !MODE_DISPLAY_MASK) | disp_code;
        out
    }

    #[inline]
    fn set_padding_rect(&mut self, p: crate::geom::Rect<crate::length::LengthPercentage>) {
        if self.extra.is_none() {
            let (vals, pct) = pack_rect_lp(&p);
            if vals == [0; 4] && pct == 0 {
                self.f16_vals[F16_PAD_L..=F16_PAD_B].fill(0);
                self.len_tags &= 0x0FFF;
                return;
            }
        }
        self.set_pad_side_lp(0, p.left);
        self.set_pad_side_lp(1, p.right);
        self.set_pad_side_lp(2, p.top);
        self.set_pad_side_lp(3, p.bottom);
    }

    #[inline(always)]
    pub fn from_style(s: Style) -> Self {
        mark_style_modes(&s);
        Self::from_style_unhooked(s)
    }

    #[inline(always)]
    pub fn from_style_ref(s: &Style) -> Self {
        mark_style_modes(s);
        Self::from_style_ref_unhooked(s)
    }

    #[inline(always)]
    pub fn from_style_preserving_display(&self, s: Style) -> Self {
        mark_style_modes(&s);
        let mut out = Self::from_style_unhooked(s);
        out.justify_content_u8 |= self.justify_content_u8 & JUSTIFY_ROW_FLAGS;
        out
    }

    #[inline(always)]
    pub fn modify_cold(&mut self, f: impl FnOnce(&mut Style)) {
        let row_flags = self.justify_content_u8 & JUSTIFY_ROW_FLAGS;
        let mut s = self.to_style();
        let prev_disp = s.display;
        let prev_has_grid = style_has_grid_tracks(&s);
        f(&mut s);
        mark_style_mode_delta(prev_disp, prev_has_grid, &s);
        *self = Self::from_style_unhooked(s);
        self.justify_content_u8 |= row_flags;
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub fn modify_cold_preserve_display(&mut self, f: impl FnOnce(&mut Style)) {
        let row_flags = self.justify_content_u8 & JUSTIFY_ROW_FLAGS;
        let prev_disp_bits = self.mode_flags & MODE_DISPLAY_MASK;
        let mut s = self.to_style();
        let prev_disp = s.display;
        let prev_has_grid = style_has_grid_tracks(&s);
        f(&mut s);
        let next_disp = s.display;
        mark_style_mode_delta(prev_disp, prev_has_grid, &s);
        *self = Self::from_style_unhooked(s);
        if next_disp == prev_disp && prev_disp == Display::None {
            self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | prev_disp_bits;
        }
        self.justify_content_u8 |= row_flags;
    }

    pub fn to_style(&self) -> Style {
        let (cols, rows, auto_cols, auto_rows) = match self.grid_style() {
            Some(g) => (
                track_def_to_components(&g.cols),
                track_def_to_components(&g.rows),
                g.auto_cols().to_vec(),
                g.auto_rows().to_vec(),
            ),
            None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
        };
        Style {
            display: self.display(),
            item_is_table: self.is_table(),
            item_is_replaced: self.is_replaced(),
            item_is_compressible_replaced: self.bm().is_some_and(|b| (b.misc_flags & MISC_IS_COMP_REPLACED) != 0),
            box_sizing: self.box_sizing(),
            overflow: self.overflow(),
            scrollbar_width: self.scrollbar_width(),
            position: self.position(),
            inset: self.inset(),
            size: self.size(),
            min_size: self.min_size(),
            max_size: self.max_size(),
            aspect_ratio: self.aspect_ratio(),
            margin: self.margin(),
            padding: self.padding(),
            border: self.border(),
            align_items: self.align_items(),
            align_self: self.align_self(),
            justify_items: self.justify_items(),
            justify_self: self.justify_self(),
            align_content: self.align_content(),
            justify_content: self.justify_content(),
            gap: self.gap(),
            text_align: self.text_align(),
            direction: self.direction(),
            contain: self.contain(),
            flex_direction: self.flex_direction(),
            flex_wrap: self.flex_wrap(),
            flex_basis: self.flex_basis(),
            flex_grow: self.flex_grow(),
            flex_shrink: self.flex_shrink(),
            order: self.order(),
            grid_template_rows: rows,
            grid_template_columns: cols,
            grid_auto_rows: auto_rows,
            grid_auto_columns: auto_cols,
            grid_auto_flow: self.grid_auto_flow(),
            grid_row: self.grid_row(),
            grid_column: self.grid_column(),
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.extra.as_deref().map_or(0, ColdStyle::heap_bytes)
    }

    pub fn heap_bytes_dedup<S: BuildHasher>(&self, seen: &mut HashSet<usize, S>) -> usize {
        self.heap_bytes_dedup_with(|ptr| seen.insert(ptr))
    }

    #[inline]
    pub(crate) fn heap_bytes_dedup_with(&self, mark_seen: impl FnOnce(usize) -> bool) -> usize {
        let Some(rc) = &self.extra else { return 0 };
        if Rc::strong_count(rc) == 1 || mark_seen(Rc::as_ptr(rc).addr()) {
            rc.heap_bytes()
        } else {
            0
        }
    }

    #[inline]
    pub fn eq_style(&self, other: &Style) -> bool {
        !self.whole_rows() && self.to_style() == *other
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn hot_fields_eq_ignoring_disp_hidden(&self, other: &Self) -> bool {
        let mode_mask = !(MODE_DISPLAY_MASK | MODE_BASIS_ZERO);
        self.size_vals == other.size_vals
            && self.f16_vals == other.f16_vals
            && self.gap_w_f16 == other.gap_w_f16
            && self.gap_h_f16 == other.gap_h_f16
            && self.len_tags == other.len_tags
            && self.box_flags == other.box_flags
            && self.display() == other.display()
            && (self.mode_flags & mode_mask) == (other.mode_flags & mode_mask)
            && self.align_items_u8 == other.align_items_u8
            && self.align_self_u8 == other.align_self_u8
            && self.justify_content_u8 == other.justify_content_u8
            && self.align_content_u8 == other.align_content_u8
    }

    #[cold]
    #[inline(never)]
    fn eq_cold(&self, other: &Self) -> bool {
        if self.whole_rows() != other.whole_rows() || self.display() != other.display() {
            return false;
        }
        if let (Some(a), Some(b)) = (&self.extra, &other.extra) {
            if Rc::ptr_eq(a, b) {
                return self.hot_fields_eq_ignoring_disp_hidden(other);
            }
            if self.hot_fields_eq_ignoring_disp_hidden(other) && a == b {
                return true;
            }
        }
        self.to_style() == other.to_style()
    }

    /// Bit-exact equality for inline-only styles (`extra` is `None` on both sides).
    ///
    /// Returns `false` whenever either style carries cold storage (`extra.is_some()`), so callers
    /// fail closed without inspecting `ColdStyle` or normalizing `±0.0` / `NaN`.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn bits_eq(&self, other: &Self) -> bool {
        let Self {
            size_vals,
            f16_vals,
            gap_w_f16,
            gap_h_f16,
            flex_grow_f16,
            flex_shrink_f16,
            len_tags,
            box_flags,
            mode_flags,
            align_items_u8,
            align_self_u8,
            justify_content_u8,
            align_content_u8,
            extra,
        } = self;
        let Self {
            size_vals: o_size_vals,
            f16_vals: o_f16_vals,
            gap_w_f16: o_gap_w_f16,
            gap_h_f16: o_gap_h_f16,
            flex_grow_f16: o_flex_grow_f16,
            flex_shrink_f16: o_flex_shrink_f16,
            len_tags: o_len_tags,
            box_flags: o_box_flags,
            mode_flags: o_mode_flags,
            align_items_u8: o_align_items_u8,
            align_self_u8: o_align_self_u8,
            justify_content_u8: o_justify_content_u8,
            align_content_u8: o_align_content_u8,
            extra: o_extra,
        } = other;
        extra.is_none()
            && o_extra.is_none()
            && size_vals == o_size_vals
            && f16_vals == o_f16_vals
            && gap_w_f16 == o_gap_w_f16
            && gap_h_f16 == o_gap_h_f16
            && flex_grow_f16 == o_flex_grow_f16
            && flex_shrink_f16 == o_flex_shrink_f16
            && len_tags == o_len_tags
            && box_flags == o_box_flags
            && mode_flags == o_mode_flags
            && align_items_u8 == o_align_items_u8
            && align_self_u8 == o_align_self_u8
            && justify_content_u8 == o_justify_content_u8
            && align_content_u8 == o_align_content_u8
    }
}

impl From<Style> for LayoutStyle {
    #[inline(always)]
    fn from(s: Style) -> Self { Self::from_style(s) }
}
impl From<&Style> for LayoutStyle {
    #[inline(always)]
    fn from(s: &Style) -> Self { Self::from_style_ref(s) }
}
impl From<LayoutStyle> for Style {
    #[inline]
    fn from(s: LayoutStyle) -> Self { s.to_style() }
}
impl From<&LayoutStyle> for Style {
    #[inline]
    fn from(s: &LayoutStyle) -> Self { s.to_style() }
}

impl PartialEq for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn eq(&self, other: &Self) -> bool {
        if self.extra.is_none() && other.extra.is_none() {
            return self.hot_fields_eq_ignoring_disp_hidden(other)
                && (self.mode_flags & MODE_BASIS_ZERO) == (other.mode_flags & MODE_BASIS_ZERO)
                && self.flex_grow_f16 == other.flex_grow_f16
                && self.flex_shrink_f16 == other.flex_shrink_f16;
        }
        self.eq_cold(other)
    }
}

impl PartialEq<Style> for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn eq(&self, other: &Style) -> bool {
        self.eq_style(other)
    }
}

#[cfg(test)]
mod tests {
    use super::LayoutStyle;
    use crate::length::length;
    use crate::types::{AlignSelf, Display, FlexDirection, Overflow};

    #[test]
    fn bits_eq_checks_raw_inline_bits_and_rejects_cold_extra() {
        let mut base = LayoutStyle::rune_base(FlexDirection::Row);
        base.set_height(length(34.0));
        base.set_pad_left(12.0);
        base.set_gap(10.0, 0.0);
        assert!(base.extra.is_none());
        assert!(base.bits_eq(&base.clone()));

        // `-0.0` vs `+0.0` differ in raw bits for both `size_vals` (`f32`) and `f16_vals`.
        let mut pos_zero = base.clone();
        pos_zero.set_width(length(0.0));
        let mut neg_zero = base.clone();
        neg_zero.set_width(length(-0.0));
        assert!(pos_zero.extra.is_none() && neg_zero.extra.is_none());
        assert!(!pos_zero.bits_eq(&neg_zero));
        assert!(neg_zero.bits_eq(&neg_zero.clone()));

        let mut pos_zero_min = base.clone();
        pos_zero_min.set_min_width(length(0.0));
        let mut neg_zero_min = base.clone();
        neg_zero_min.set_min_width(length(-0.0));
        assert!(!pos_zero_min.bits_eq(&neg_zero_min));

        // Differing `f16` fields (`f16_vals`, `gap_w_f16`, `flex_grow_f16`, `flex_shrink_f16`).
        let mut diff_pad = base.clone();
        diff_pad.set_pad_left(8.0);
        assert!(!base.bits_eq(&diff_pad));

        let mut diff_gap = base.clone();
        diff_gap.set_gap(12.0, 0.0);
        assert!(!base.bits_eq(&diff_gap));

        let mut diff_grow = base.clone();
        diff_grow.set_flex_grow(1.0);
        assert!(!base.bits_eq(&diff_grow));

        let mut diff_shrink = base.clone();
        diff_shrink.set_flex_shrink(1.0);
        assert!(!base.bits_eq(&diff_shrink));

        // Differing `u8` fields (`box_flags`, `mode_flags`, `align_self_u8`).
        let mut diff_overflow = base.clone();
        diff_overflow.set_overflow(Overflow::Hidden, Overflow::Visible);
        assert!(!base.bits_eq(&diff_overflow));

        let mut diff_display = base.clone();
        diff_display.set_display(Display::None);
        assert!(!base.bits_eq(&diff_display));

        let mut diff_align = base.clone();
        diff_align.set_align_self(Some(AlignSelf::CENTER));
        assert!(!base.bits_eq(&diff_align));

        // Any style with cold `extra` returns `false` (even against itself or a cloned `Rc`).
        let mut cold = base.clone();
        cold.set_margin_left(4.0);
        assert!(cold.extra.is_some());
        assert!(!cold.bits_eq(&cold));
        assert!(!cold.bits_eq(&cold.clone()));
        assert!(!cold.bits_eq(&base));
        assert!(!base.bits_eq(&cold));
    }
}
