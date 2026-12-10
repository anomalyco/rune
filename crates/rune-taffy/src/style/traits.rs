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
        is_compressible_replaced -> bool = self.extra.as_ref().is_some_and(|s| s.item_is_replaced || s.item_is_compressible_replaced);
        is_replaced -> bool = self.extra.as_ref().is_some_and(|s| s.item_is_replaced);
        box_sizing -> BoxSizing = self.extra.as_ref().map_or(BoxSizing::BorderBox, |s| s.box_sizing);
        direction -> Direction = self.extra.as_ref().map_or(Direction::Ltr, |s| s.direction);
        overflow -> Point<Overflow> = Point { x: decode_overflow(self.box_flags >> 4), y: decode_overflow(self.box_flags >> 6) };
        scrollbar_width -> f32 = self.extra.as_ref().map_or(0.0, |s| s.scrollbar_width);
        position -> Position = decode_position(self.mode_flags, self.extra.as_deref());
        inset -> Rect<LengthPercentageAuto> = self.extra.as_ref().map_or(Rect::auto(), |s| s.inset);
        aspect_ratio -> Option<f32> = self.extra.as_ref().and_then(|s| s.aspect_ratio);
        margin -> Rect<LengthPercentageAuto> = self.extra.as_ref().map_or(Rect::zero(), |s| s.margin);
        border -> Rect<LengthPercentage> = self.extra.as_ref().map_or(Rect::zero(), |s| s.border);
        contain -> Contain = self.extra.as_ref().map_or(Contain::NONE, |s| s.contain);
    );

    #[inline(always)]
    fn size(&self) -> Size<Dimension> {
        if let Some(s) = &self.extra {
            return s.size;
        }
        Size {
            width: unpack_dim(self.vals[IDX_SIZE_W], self.len_tags),
            height: unpack_dim(self.vals[IDX_SIZE_H], self.len_tags >> 2),
        }
    }

    #[inline(always)]
    fn min_size(&self) -> Size<LengthPercentageAuto> {
        if let Some(s) = &self.extra {
            return s.min_size;
        }
        Size {
            width: unpack_lpa(self.vals[IDX_MIN_W], self.len_tags >> 4),
            height: unpack_lpa(self.vals[IDX_MIN_H], self.len_tags >> 6),
        }
    }

    #[inline(always)]
    fn max_size(&self) -> Size<LengthPercentageAuto> {
        if let Some(s) = &self.extra {
            return s.max_size;
        }
        Size {
            width: unpack_lpa(self.vals[IDX_MAX_W], self.len_tags >> 8),
            height: unpack_lpa(self.vals[IDX_MAX_H], self.len_tags >> 10),
        }
    }

    #[inline(always)]
    fn padding(&self) -> Rect<LengthPercentage> {
        if let Some(s) = &self.extra {
            return s.padding;
        }
        Rect {
            left: unpack_lp(self.vals[IDX_PAD_L], (self.len_tags & (1 << 12)) != 0),
            right: unpack_lp(self.vals[IDX_PAD_R], (self.len_tags & (1 << 13)) != 0),
            top: unpack_lp(self.vals[IDX_PAD_T], (self.len_tags & (1 << 14)) != 0),
            bottom: unpack_lp(self.vals[IDX_PAD_B], (self.len_tags & (1 << 15)) != 0),
        }
    }
}

impl OofItemStyle for CompactStyle {
    inline_getters!(self =>
        align_self -> Option<AlignSelf> = unpack_align_self(self.align_self_u8);
        justify_self -> Option<AlignSelf> = self.extra.as_ref().and_then(|s| s.justify_self);
        is_table -> bool = self.extra.as_ref().is_some_and(|s| s.item_is_table);
        grid_row -> Line<GridPlacement<Self::CustomIdent>> = self.extra.as_ref().map_or_else(auto_grid_line, |s| s.grid_row.clone());
        grid_column -> Line<GridPlacement<Self::CustomIdent>> = self.extra.as_ref().map_or_else(auto_grid_line, |s| s.grid_column.clone());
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
        if let Some(s) = &self.extra {
            return s.gap;
        }
        Size {
            width: unpack_lp(
                (self.gap_w_bf16 as u32) << 16,
                (self.mode_flags & MODE_GAP_W_PCT) != 0,
            ),
            height: unpack_lp(
                (self.gap_h_bf16 as u32) << 16,
                (self.mode_flags & MODE_GAP_H_PCT) != 0,
            ),
        }
    }
}

impl FlexboxItemStyle for CompactStyle {
    inline_getters!(self =>
        flex_basis -> Dimension = if let Some(s) = &self.extra {
            s.flex_basis
        } else if (self.mode_flags & MODE_BASIS_ZERO) != 0 {
            Dimension::ZERO
        } else {
            Dimension::AUTO
        };
        flex_grow -> f32 = if let Some(s) = &self.extra { s.flex_grow } else { unpack_bf16(self.flex_grow_bf16) };
        flex_shrink -> f32 = if let Some(s) = &self.extra { s.flex_shrink } else { unpack_bf16(self.flex_shrink_bf16) };
        align_self -> Option<AlignSelf> = OofItemStyle::align_self(self);
    );
}

impl GridContainerStyle for CompactStyle {
    forward_grid_gats!(
        Style => Repetition, TemplateTrackList, AutoTrackList, TemplateLineNames, GridTemplateAreas
    );
    inline_getters!(self =>
        grid_template_rows -> Option<Self::TemplateTrackList<'_>> = self.extra.as_ref().and_then(|s| GridContainerStyle::grid_template_rows(&**s));
        grid_template_columns -> Option<Self::TemplateTrackList<'_>> = self.extra.as_ref().and_then(|s| GridContainerStyle::grid_template_columns(&**s));
        grid_auto_rows -> Self::AutoTrackList<'_> = self.extra.as_ref().map_or_else(|| [].iter().copied(), |s| GridContainerStyle::grid_auto_rows(&**s));
        grid_auto_columns -> Self::AutoTrackList<'_> = self.extra.as_ref().map_or_else(|| [].iter().copied(), |s| GridContainerStyle::grid_auto_columns(&**s));
        grid_auto_flow -> GridAutoFlow = self.extra.as_ref().map_or(GridAutoFlow::Row, |s| s.grid_auto_flow);
        gap -> Size<LengthPercentage> = FlexboxContainerStyle::gap(self);
        align_content -> AlignContent = FlexboxContainerStyle::align_content(self);
        justify_content -> JustifyContent = FlexboxContainerStyle::justify_content(self);
        align_items -> AlignItems = FlexboxContainerStyle::align_items(self);
        justify_items -> AlignItems = self.extra.as_ref().map_or(AlignItems::NORMAL, |s| s.justify_items);
        grid_template_areas -> Option<Self::GridTemplateAreas<'_>> = self.extra.as_ref().and_then(|s| GridContainerStyle::grid_template_areas(&**s));
        grid_template_area_row_count -> u16 = self.extra.as_ref().map_or(0, |s| GridContainerStyle::grid_template_area_row_count(&**s));
        grid_template_area_column_count -> u16 = self.extra.as_ref().map_or(0, |s| GridContainerStyle::grid_template_area_column_count(&**s));
        grid_template_column_names -> Option<Self::TemplateLineNames<'_>> = self.extra.as_ref().and_then(|s| GridContainerStyle::grid_template_column_names(&**s));
        grid_template_row_names -> Option<Self::TemplateLineNames<'_>> = self.extra.as_ref().and_then(|s| GridContainerStyle::grid_template_row_names(&**s));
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
        text_align -> TextAlign = self.extra.as_ref().map_or(TextAlign::Auto, |s| s.text_align);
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
