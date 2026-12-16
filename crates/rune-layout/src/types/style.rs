//! Expanded cold-path CSS [`Style`] struct (never stored inline inside `LayoutStyle`).

use crate::geom::{Line, Point, Rect, Size};
use crate::length::{
    AUTO_GRID_LINE, Dimension, GridPlacement, GridTemplateComponent, GridTrack, LengthPercentage,
    LengthPercentageAuto,
};

use super::{
    AlignContent, AlignItems, AlignSelf, BoxSizing, Contain, Direction, Display, FlexDirection,
    FlexWrap, GridAutoFlow, JustifyContent, JustifyItems, JustifySelf, Overflow, Position,
    TextAlign,
};

/// Expanded CSS layout style used on cold conversion paths (`to_style`, `from_style`, `modify_cold`).
///
/// Never stored inline inside [`crate::LayoutStyle`] or [`crate::LayoutStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub display: Display,
    pub item_is_table: bool,
    pub item_is_replaced: bool,
    pub item_is_compressible_replaced: bool,
    pub box_sizing: BoxSizing,
    pub overflow: Point<Overflow>,
    pub scrollbar_width: f32,
    pub position: Position,
    pub inset: Rect<LengthPercentageAuto>,
    pub size: Size<Dimension>,
    pub min_size: Size<LengthPercentageAuto>,
    pub max_size: Size<LengthPercentageAuto>,
    pub aspect_ratio: Option<f32>,
    pub margin: Rect<LengthPercentageAuto>,
    pub padding: Rect<LengthPercentage>,
    pub border: Rect<LengthPercentage>,
    pub align_items: AlignItems,
    pub align_self: Option<AlignSelf>,
    pub justify_items: JustifyItems,
    pub justify_self: Option<JustifySelf>,
    pub align_content: AlignContent,
    pub justify_content: JustifyContent,
    pub gap: Size<LengthPercentage>,
    pub text_align: TextAlign,
    pub direction: Direction,
    pub contain: Contain,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_basis: Dimension,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub order: i32,
    pub grid_template_rows: Vec<GridTemplateComponent>,
    pub grid_template_columns: Vec<GridTemplateComponent>,
    pub grid_auto_rows: Vec<GridTrack>,
    pub grid_auto_columns: Vec<GridTrack>,
    pub grid_auto_flow: GridAutoFlow,
    pub grid_row: Line<GridPlacement>,
    pub grid_column: Line<GridPlacement>,
}

impl Style {
    pub const DEFAULT: Self = Self {
        display: Display::Flex,
        item_is_table: false,
        item_is_replaced: false,
        item_is_compressible_replaced: false,
        box_sizing: BoxSizing::BorderBox,
        overflow: Point { x: Overflow::Visible, y: Overflow::Visible },
        scrollbar_width: 0.0,
        position: Position::Static,
        inset: Rect {
            left: LengthPercentageAuto::AUTO,
            right: LengthPercentageAuto::AUTO,
            top: LengthPercentageAuto::AUTO,
            bottom: LengthPercentageAuto::AUTO,
        },
        size: Size { width: Dimension::AUTO, height: Dimension::AUTO },
        min_size: Size {
            width: LengthPercentageAuto::AUTO,
            height: LengthPercentageAuto::AUTO,
        },
        max_size: Size {
            width: LengthPercentageAuto::AUTO,
            height: LengthPercentageAuto::AUTO,
        },
        aspect_ratio: None,
        margin: Rect {
            left: LengthPercentageAuto::ZERO,
            right: LengthPercentageAuto::ZERO,
            top: LengthPercentageAuto::ZERO,
            bottom: LengthPercentageAuto::ZERO,
        },
        padding: Rect {
            left: LengthPercentage::ZERO,
            right: LengthPercentage::ZERO,
            top: LengthPercentage::ZERO,
            bottom: LengthPercentage::ZERO,
        },
        border: Rect {
            left: LengthPercentage::ZERO,
            right: LengthPercentage::ZERO,
            top: LengthPercentage::ZERO,
            bottom: LengthPercentage::ZERO,
        },
        align_items: AlignItems::NORMAL,
        align_self: None,
        justify_items: JustifyItems::NORMAL,
        justify_self: None,
        align_content: AlignContent::NORMAL,
        justify_content: JustifyContent::NORMAL,
        gap: Size { width: LengthPercentage::ZERO, height: LengthPercentage::ZERO },
        text_align: TextAlign::Auto,
        direction: Direction::Ltr,
        contain: Contain::NONE,
        flex_direction: FlexDirection::Row,
        flex_wrap: FlexWrap::NoWrap,
        flex_basis: Dimension::AUTO,
        flex_grow: 0.0,
        flex_shrink: 1.0,
        order: 0,
        grid_template_rows: Vec::new(),
        grid_template_columns: Vec::new(),
        grid_auto_rows: Vec::new(),
        grid_auto_columns: Vec::new(),
        grid_auto_flow: GridAutoFlow::Row,
        grid_row: AUTO_GRID_LINE,
        grid_column: AUTO_GRID_LINE,
    };
}

impl Default for Style {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}
