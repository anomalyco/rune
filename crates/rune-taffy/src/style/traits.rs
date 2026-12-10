//! Taffy style trait implementations (`CoreStyle`, `Flexbox*`, `Grid*`, `Block*`, `OofItemStyle`) for [`CompactStyle`].

use crate::aspect::forward_grid_gats;

use super::*;

macro_rules! inline_getters {
    ($this:ident => $( $name:ident -> $ret:ty = $body:expr; )*) => {
        $(
            #[inline(always)]
            fn $name(&$this) -> $ret {
                $body
            }
        )*
    };
}

/// Reads a cold field: `$none` without cold storage, else from the box model or full style.
macro_rules! cold {
    ($this:ident, $none:expr, $bm:ident => $boxed:expr, $s:ident => $full:expr) => {
        match $this.extra.as_deref() {
            None => $none,
            Some(ColdStyle::BoxModel($bm)) => $boxed,
            Some(ColdStyle::Full($s)) => $full,
        }
    };
}

#[inline(always)]
fn auto_grid_line() -> Line<GridPlacement<<Style as CoreStyle>::CustomIdent>> {
    Line {
        start: GridPlacement::Auto,
        end: GridPlacement::Auto,
    }
}

impl CoreStyle for CompactStyle {
    type CustomIdent = <Style as CoreStyle>::CustomIdent;

    inline_getters!(self =>
        box_generation_mode -> BoxGenerationMode = match self.display() {
            Display::None => BoxGenerationMode::None,
            _ => BoxGenerationMode::Normal,
        };
        is_block -> bool = matches!(self.display(), Display::Block);
        is_compressible_replaced -> bool = self.full_style().is_some_and(|s| s.item_is_replaced || s.item_is_compressible_replaced);
        is_replaced -> bool = self.full_style().is_some_and(|s| s.item_is_replaced);
        box_sizing -> BoxSizing = self.full_style().map_or(BoxSizing::BorderBox, |s| s.box_sizing);
        direction -> Direction = self.full_style().map_or(Direction::Ltr, |s| s.direction);
        overflow -> Point<Overflow> = Point { x: decode_overflow(self.box_flags >> 4), y: decode_overflow(self.box_flags >> 6) };
        scrollbar_width -> f32 = self.full_style().map_or(0.0, |s| s.scrollbar_width);
        position -> Position = decode_position(self.mode_flags, self.extra.as_deref());
        inset -> Rect<LengthPercentageAuto> = cold!(self, Rect::auto(), bm => bm.inset(), s => s.inset);
        aspect_ratio -> Option<f32> = cold!(self, None, bm => bm.aspect_ratio, s => s.aspect_ratio);
        margin -> Rect<LengthPercentageAuto> = cold!(self, Rect::zero(), bm => bm.margin(), s => s.margin);
        border -> Rect<LengthPercentage> = cold!(self, Rect::zero(), bm => bm.border(), s => s.border);
        contain -> Contain = cold!(self, Contain::NONE, bm => bm.contain, s => s.contain);
        size -> Size<Dimension> = match self.full_style() {
            Some(s) => s.size,
            None => Size {
                width: unpack_dim(self.size_vals[IDX_SIZE_W], self.len_tags),
                height: unpack_dim(self.size_vals[IDX_SIZE_H], self.len_tags >> 2),
            },
        };
        min_size -> Size<LengthPercentageAuto> = match self.full_style() {
            Some(s) => s.min_size,
            None => Size {
                width: unpack_lpa(unpack_f16_bits(self.f16_vals[F16_MIN_W]), self.len_tags >> 4),
                height: unpack_lpa(unpack_f16_bits(self.f16_vals[F16_MIN_H]), self.len_tags >> 6),
            },
        };
        max_size -> Size<LengthPercentageAuto> = match self.full_style() {
            Some(s) => s.max_size,
            None => Size {
                width: unpack_lpa(unpack_f16_bits(self.f16_vals[F16_MAX_W]), self.len_tags >> 8),
                height: unpack_lpa(unpack_f16_bits(self.f16_vals[F16_MAX_H]), self.len_tags >> 10),
            },
        };
        padding -> Rect<LengthPercentage> = match self.extra.as_deref() {
            Some(ColdStyle::Full(s)) => s.padding,
            Some(ColdStyle::BoxModel(bm)) if bm.has_padding() => bm.padding(),
            _ => Rect {
                left: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_L]), (self.len_tags & (1 << 12)) != 0),
                right: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_R]), (self.len_tags & (1 << 13)) != 0),
                top: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_T]), (self.len_tags & (1 << 14)) != 0),
                bottom: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_B]), (self.len_tags & (1 << 15)) != 0),
            },
        };
    );
}

impl OofItemStyle for CompactStyle {
    inline_getters!(self =>
        align_self -> Option<AlignSelf> = unpack_align_self(self.align_self_u8);
        justify_self -> Option<AlignSelf> = cold!(self, None, bm => unpack_align_self(bm.justify_self_u8), s => s.justify_self);
        is_table -> bool = self.full_style().is_some_and(|s| s.item_is_table);
        grid_row -> Line<GridPlacement<Self::CustomIdent>> = cold!(self, auto_grid_line(), bm => bm.grid_row(), s => s.grid_row.clone());
        grid_column -> Line<GridPlacement<Self::CustomIdent>> = cold!(self, auto_grid_line(), bm => bm.grid_column(), s => s.grid_column.clone());
    );
}

impl FlexboxContainerStyle for CompactStyle {
    inline_getters!(self =>
        flex_direction -> FlexDirection = decode_dir(self.box_flags);
        flex_wrap -> FlexWrap = decode_wrap(self.box_flags, self.extra.as_deref());
        align_content -> AlignContent = unpack_align_content(self.align_content_u8);
        align_items -> AlignItems = unpack_align_items(self.align_items_u8);
        justify_content -> JustifyContent = unpack_align_content(self.justify_content_u8);
    );

    #[inline(always)]
    fn gap(&self) -> Size<LengthPercentage> {
        match self.extra.as_deref() {
            Some(ColdStyle::Full(s)) => s.gap,
            Some(ColdStyle::BoxModel(bm)) => bm.gap(),
            None => Size {
                width: unpack_lp(
                    unpack_f16_bits(self.gap_w_f16),
                    (self.mode_flags & MODE_GAP_W_PCT) != 0,
                ),
                height: unpack_lp(
                    unpack_f16_bits(self.gap_h_f16),
                    (self.mode_flags & MODE_GAP_H_PCT) != 0,
                ),
            },
        }
    }
}

impl FlexboxItemStyle for CompactStyle {
    inline_getters!(self =>
        flex_basis -> Dimension = match self.extra.as_deref() {
            Some(ColdStyle::Full(s)) => s.flex_basis,
            Some(ColdStyle::BoxModel(bm)) => bm.flex_basis(),
            None if (self.mode_flags & MODE_BASIS_ZERO) != 0 => Dimension::ZERO,
            None => Dimension::AUTO,
        };
        flex_grow -> f32 = cold!(self, unpack_f16(self.flex_grow_f16), bm => bm.flex_grow, s => s.flex_grow);
        flex_shrink -> f32 = cold!(self, unpack_f16(self.flex_shrink_f16), bm => bm.flex_shrink, s => s.flex_shrink);
        align_self -> Option<AlignSelf> = OofItemStyle::align_self(self);
    );
}

impl GridContainerStyle for CompactStyle {
    forward_grid_gats!(
        Style => Repetition, TemplateTrackList, AutoTrackList, TemplateLineNames, GridTemplateAreas
    );
    inline_getters!(self =>
        grid_template_rows -> Option<Self::TemplateTrackList<'_>> = self.full_style().and_then(GridContainerStyle::grid_template_rows);
        grid_template_columns -> Option<Self::TemplateTrackList<'_>> = self.full_style().and_then(GridContainerStyle::grid_template_columns);
        grid_auto_rows -> Self::AutoTrackList<'_> = self.full_style().map_or_else(|| [].iter().copied(), GridContainerStyle::grid_auto_rows);
        grid_auto_columns -> Self::AutoTrackList<'_> = self.full_style().map_or_else(|| [].iter().copied(), GridContainerStyle::grid_auto_columns);
        grid_auto_flow -> GridAutoFlow = cold!(self, GridAutoFlow::Row, bm => bm.grid_auto_flow, s => s.grid_auto_flow);
        gap -> Size<LengthPercentage> = FlexboxContainerStyle::gap(self);
        align_content -> AlignContent = FlexboxContainerStyle::align_content(self);
        justify_content -> JustifyContent = FlexboxContainerStyle::justify_content(self);
        align_items -> AlignItems = FlexboxContainerStyle::align_items(self);
        justify_items -> AlignItems = cold!(self, AlignItems::NORMAL, bm => unpack_align_items(bm.justify_items_u8), s => s.justify_items);
        grid_template_areas -> Option<Self::GridTemplateAreas<'_>> = self.full_style().and_then(GridContainerStyle::grid_template_areas);
        grid_template_area_row_count -> u16 = self.full_style().map_or(0, GridContainerStyle::grid_template_area_row_count);
        grid_template_area_column_count -> u16 = self.full_style().map_or(0, GridContainerStyle::grid_template_area_column_count);
        grid_template_column_names -> Option<Self::TemplateLineNames<'_>> = self.full_style().and_then(GridContainerStyle::grid_template_column_names);
        grid_template_row_names -> Option<Self::TemplateLineNames<'_>> = self.full_style().and_then(GridContainerStyle::grid_template_row_names);
    );
}

impl GridItemStyle for CompactStyle {
    inline_getters!(self =>
        grid_row -> Line<GridPlacement<Self::CustomIdent>> = OofItemStyle::grid_row(self);
        grid_column -> Line<GridPlacement<Self::CustomIdent>> = OofItemStyle::grid_column(self);
        align_self -> Option<AlignSelf> = OofItemStyle::align_self(self);
        justify_self -> Option<AlignSelf> = OofItemStyle::justify_self(self);
    );
}

impl BlockContainerStyle for CompactStyle {
    inline_getters!(self =>
        text_align -> TextAlign = self.full_style().map_or(TextAlign::Auto, |s| s.text_align);
        align_content -> AlignContent = FlexboxContainerStyle::align_content(self);
        justify_items -> AlignItems = GridContainerStyle::justify_items(self);
    );
}

impl BlockItemStyle for CompactStyle {
    inline_getters!(self =>
        is_table -> bool = OofItemStyle::is_table(self);
        align_self -> Option<AlignSelf> = OofItemStyle::align_self(self);
        justify_self -> Option<AlignSelf> = OofItemStyle::justify_self(self);
    );
}
