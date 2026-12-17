//! Compatibility style traits forwarding to [`LayoutStyle`] inherent methods.

use crate::geom::{Line, Point, Rect, Size};
use crate::length::{Dimension, GridPlacement, GridStyle, LengthPercentage, LengthPercentageAuto};
use crate::types::{
    AlignContent, AlignItems, AlignSelf, BoxGenerationMode, BoxSizing, Contain, Direction, Display,
    FlexDirection, FlexWrap, GridAutoFlow, JustifyContent, JustifyItems, JustifySelf, Overflow,
    Position, TextAlign,
};

use super::LayoutStyle;

pub trait CoreStyle {
    fn box_generation_mode(&self) -> BoxGenerationMode;
    fn is_block(&self) -> bool;
    fn is_replaced(&self) -> bool;
    fn is_compressible_replaced(&self) -> bool;
    fn box_sizing(&self) -> BoxSizing;
    fn direction(&self) -> Direction;
    fn overflow(&self) -> Point<Overflow>;
    fn scrollbar_width(&self) -> f32;
    fn position(&self) -> Position;
    fn inset(&self) -> Rect<LengthPercentageAuto>;
    fn aspect_ratio(&self) -> Option<f32>;
    fn margin(&self) -> Rect<LengthPercentageAuto>;
    fn padding(&self) -> Rect<LengthPercentage>;
    fn border(&self) -> Rect<LengthPercentage>;
    fn contain(&self) -> Contain;
    fn size(&self) -> Size<Dimension>;
    fn min_size(&self) -> Size<LengthPercentageAuto>;
    fn max_size(&self) -> Size<LengthPercentageAuto>;
}

pub trait FlexboxContainerStyle: CoreStyle {
    fn flex_direction(&self) -> FlexDirection;
    fn flex_wrap(&self) -> FlexWrap;
    fn gap(&self) -> Size<LengthPercentage>;
    fn align_content(&self) -> AlignContent;
    fn align_items(&self) -> AlignItems;
    fn justify_content(&self) -> JustifyContent;
}

pub trait FlexboxItemStyle: CoreStyle {
    fn flex_basis(&self) -> Dimension;
    fn flex_grow(&self) -> f32;
    fn flex_shrink(&self) -> f32;
    fn align_self(&self) -> Option<AlignSelf>;
}

pub trait GridContainerStyle: CoreStyle {
    fn grid_style(&self) -> Option<&GridStyle>;
    fn grid_auto_flow(&self) -> GridAutoFlow;
    fn gap(&self) -> Size<LengthPercentage>;
    fn align_content(&self) -> AlignContent;
    fn justify_content(&self) -> JustifyContent;
    fn align_items(&self) -> AlignItems;
    fn justify_items(&self) -> JustifyItems;
}

pub trait GridItemStyle: CoreStyle {
    fn grid_row(&self) -> Line<GridPlacement>;
    fn grid_column(&self) -> Line<GridPlacement>;
    fn align_self(&self) -> Option<AlignSelf>;
    fn justify_self(&self) -> Option<JustifySelf>;
}

pub trait BlockContainerStyle: CoreStyle {
    fn text_align(&self) -> TextAlign;
    fn align_content(&self) -> AlignContent;
    fn justify_items(&self) -> JustifyItems;
}

pub trait BlockItemStyle: CoreStyle {
    fn is_table(&self) -> bool;
    fn align_self(&self) -> Option<AlignSelf>;
}

pub trait OofItemStyle: CoreStyle {
    fn align_self(&self) -> Option<AlignSelf>;
    fn justify_self(&self) -> Option<JustifySelf>;
    fn is_table(&self) -> bool;
    fn grid_row(&self) -> Line<GridPlacement>;
    fn grid_column(&self) -> Line<GridPlacement>;
}

impl CoreStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn box_generation_mode(&self) -> BoxGenerationMode { self.box_generation_mode() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn is_block(&self) -> bool { self.display() == Display::Block }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn is_replaced(&self) -> bool { self.is_replaced() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn is_compressible_replaced(&self) -> bool { self.is_compressible_replaced() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn box_sizing(&self) -> BoxSizing { self.box_sizing() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn direction(&self) -> Direction { self.direction() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn overflow(&self) -> Point<Overflow> { self.overflow() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn scrollbar_width(&self) -> f32 { self.scrollbar_width() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn position(&self) -> Position { self.position() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn inset(&self) -> Rect<LengthPercentageAuto> { self.inset() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn aspect_ratio(&self) -> Option<f32> { self.aspect_ratio() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn margin(&self) -> Rect<LengthPercentageAuto> { self.margin() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn padding(&self) -> Rect<LengthPercentage> { self.padding() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn border(&self) -> Rect<LengthPercentage> { self.border() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn contain(&self) -> Contain { self.contain() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn size(&self) -> Size<Dimension> { self.size() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn min_size(&self) -> Size<LengthPercentageAuto> { self.min_size() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn max_size(&self) -> Size<LengthPercentageAuto> { self.max_size() }
}

impl FlexboxContainerStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn flex_direction(&self) -> FlexDirection { self.flex_direction() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn flex_wrap(&self) -> FlexWrap { self.flex_wrap() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn gap(&self) -> Size<LengthPercentage> { self.gap() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_content(&self) -> AlignContent { self.align_content() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_items(&self) -> AlignItems { self.align_items() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn justify_content(&self) -> JustifyContent { self.justify_content() }
}

impl FlexboxItemStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn flex_basis(&self) -> Dimension { self.flex_basis() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn flex_grow(&self) -> f32 { self.flex_grow() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn flex_shrink(&self) -> f32 { self.flex_shrink() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_self(&self) -> Option<AlignSelf> { self.align_self() }
}

impl GridContainerStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn grid_style(&self) -> Option<&GridStyle> { self.grid_style() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn grid_auto_flow(&self) -> GridAutoFlow { self.grid_auto_flow() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn gap(&self) -> Size<LengthPercentage> { self.gap() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_content(&self) -> AlignContent { self.align_content() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn justify_content(&self) -> JustifyContent { self.justify_content() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_items(&self) -> AlignItems { self.align_items() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn justify_items(&self) -> JustifyItems { self.justify_items() }
}

impl GridItemStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn grid_row(&self) -> Line<GridPlacement> { self.grid_row() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn grid_column(&self) -> Line<GridPlacement> { self.grid_column() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_self(&self) -> Option<AlignSelf> { self.align_self() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn justify_self(&self) -> Option<JustifySelf> { self.justify_self() }
}

impl BlockContainerStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn text_align(&self) -> TextAlign { self.text_align() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_content(&self) -> AlignContent { self.align_content() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn justify_items(&self) -> JustifyItems { self.justify_items() }
}

impl BlockItemStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn is_table(&self) -> bool { self.is_table() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_self(&self) -> Option<AlignSelf> { self.align_self() }
}

impl OofItemStyle for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn align_self(&self) -> Option<AlignSelf> { self.align_self() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn justify_self(&self) -> Option<JustifySelf> { self.justify_self() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn is_table(&self) -> bool { self.is_table() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn grid_row(&self) -> Line<GridPlacement> { self.grid_row() }
    #[cfg_attr(not(feature = "size-lean"), inline(always))] fn grid_column(&self) -> Line<GridPlacement> { self.grid_column() }
}