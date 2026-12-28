//! Bit-level packing and unpacking helpers for [`LayoutStyle`](super::LayoutStyle).

use crate::geom::Rect;
use crate::length::{CompactLength, Dimension, LengthPercentage, LengthPercentageAuto};
use crate::types::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AlignmentSafety,
    Display, FlexDirection, FlexWrap, Overflow, Position,
};

use super::cold::ColdStyle;


pub(super) const IDX_SIZE_W: usize = 0;
pub(super) const IDX_SIZE_H: usize = 1;
pub(super) const F16_MIN_W: usize = 0;
pub(super) const F16_MIN_H: usize = 1;
pub(super) const F16_MAX_W: usize = 2;
pub(super) const F16_MAX_H: usize = 3;
pub(super) const F16_PAD_L: usize = 4;
pub(super) const F16_PAD_R: usize = 5;
pub(super) const F16_PAD_T: usize = 6;
pub(super) const F16_PAD_B: usize = 7;

pub(super) const MODE_DISPLAY_MASK: u8 = 0b0000_0111;
pub(super) const DISP_FLEX: u8 = 0;
pub(super) const DISP_BLOCK: u8 = 1;
pub(super) const DISP_GRID: u8 = 2;
pub(super) const DISP_FLOW_ROOT: u8 = 3;
pub(super) const DISP_NONE_WAS_FLEX: u8 = 4;
pub(super) const DISP_NONE_WAS_GRID: u8 = 5;
pub(super) const DISP_NONE_WAS_BLOCK: u8 = 6;
pub(super) const DISP_NONE_WAS_FLOW_ROOT: u8 = 7;

pub(super) const MODE_POS_SHIFT: u8 = 3;
pub(super) const MODE_POS_MASK: u8 = 0b0001_1000;
pub(super) const MODE_GAP_W_PCT: u8 = 1 << 5;
pub(super) const MODE_GAP_H_PCT: u8 = 1 << 6;
pub(super) const MODE_BASIS_ZERO: u8 = 1 << 7;
pub(super) const JUSTIFY_WHOLE_ROWS: u8 = 1 << 7;
pub(super) const JUSTIFY_NO_WHOLE_ROWS: u8 = 1 << 6;
pub(super) const JUSTIFY_ROW_FLAGS: u8 = JUSTIFY_WHOLE_ROWS | JUSTIFY_NO_WHOLE_ROWS;

/// Default `len_tags`: `size`, `min_size`, `max_size` = `Auto` (`0b10`), `padding` = `Length` (`0`).
pub(super) const BASE_LEN_TAGS: u16 = 0b0000_1010_1010_1010;
pub(super) const ALIGN_SELF_NONE: u8 = 0xFF;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_dim_2bit(tag: u8) -> Option<u16> {
    match tag {
        CompactLength::LENGTH_TAG => Some(0),
        CompactLength::PERCENT_TAG => Some(1),
        CompactLength::AUTO_TAG => Some(2),
        CompactLength::MAX_CONTENT_TAG => Some(3),
        _ => None,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn unpack_dim_2bit(bits: u32, code: u16) -> Dimension {
    match code & 0b11 {
        0 => Dimension::length(f32::from_bits(bits)),
        1 => Dimension::percent(f32::from_bits(bits)),
        2 => Dimension::AUTO,
        _ => Dimension::MAX_CONTENT,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn unpack_lpa_2bit(bits: u32, code: u16) -> LengthPercentageAuto {
    match code & 0b11 {
        0 => LengthPercentageAuto::length(f32::from_bits(bits)),
        1 => LengthPercentageAuto::percent(f32::from_bits(bits)),
        _ => LengthPercentageAuto::AUTO,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn unpack_lp(bits: u32, is_pct: bool) -> LengthPercentage {
    let v = f32::from_bits(bits);
    if is_pct { LengthPercentage::percent(v) } else { LengthPercentage::length(v) }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_display(d: Display) -> u8 {
    match d {
        Display::Flex => DISP_FLEX,
        Display::Block => DISP_BLOCK,
        Display::Grid => DISP_GRID,
        Display::FlowRoot => DISP_FLOW_ROOT,
        Display::None => DISP_NONE_WAS_FLEX,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn decode_display(mode: u8) -> Display {
    match mode & MODE_DISPLAY_MASK {
        DISP_FLEX => Display::Flex,
        DISP_BLOCK => Display::Block,
        DISP_GRID => Display::Grid,
        DISP_FLOW_ROOT => Display::FlowRoot,
        _ => Display::None,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_position(p: Position) -> Option<u8> {
    match p {
        Position::Static => Some(0),
        Position::Relative => Some(1),
        Position::Absolute => Some(2),
        Position::Fixed | Position::Sticky => None,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn decode_position(mode: u8, extra: Option<&ColdStyle>) -> Position {
    match (mode & MODE_POS_MASK) >> MODE_POS_SHIFT {
        0 => Position::Static,
        1 => Position::Relative,
        2 => Position::Absolute,
        _ => extra.map_or(Position::Static, |c| c.bm().position()),
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn pack_align_items(a: AlignItems) -> u8 {
    ((a.safety as u8) << 4) | (a.keyword as u8)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn unpack_align_items(b: u8) -> AlignItems {
    let safety = match (b >> 4) & 0b11 {
        0 => AlignmentSafety::Default,
        1 => AlignmentSafety::Unsafe,
        2 => AlignmentSafety::Safe,
        _ => AlignmentSafety::Clamp,
    };
    let keyword = match b & 0x0F {
        0 => AlignItemsKeyword::Normal,
        1 => AlignItemsKeyword::Start,
        2 => AlignItemsKeyword::End,
        3 => AlignItemsKeyword::FlexStart,
        4 => AlignItemsKeyword::FlexEnd,
        5 => AlignItemsKeyword::SelfStart,
        6 => AlignItemsKeyword::SelfEnd,
        7 => AlignItemsKeyword::Center,
        8 => AlignItemsKeyword::Baseline,
        _ => AlignItemsKeyword::Stretch,
    };
    AlignItems { keyword, safety }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn pack_align_self(a: Option<AlignSelf>) -> u8 {
    match a {
        Some(v) => pack_align_items(v),
        None => ALIGN_SELF_NONE,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn unpack_align_self(b: u8) -> Option<AlignSelf> {
    if b == ALIGN_SELF_NONE { None } else { Some(unpack_align_items(b)) }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn pack_align_content(a: AlignContent) -> u8 {
    ((a.safety as u8) << 4) | (a.keyword as u8)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn unpack_align_content(b: u8) -> AlignContent {
    let safety = match (b >> 4) & 0b11 {
        0 => AlignmentSafety::Default,
        1 => AlignmentSafety::Unsafe,
        2 => AlignmentSafety::Safe,
        _ => AlignmentSafety::Clamp,
    };
    let keyword = match b & 0x0F {
        0 => AlignContentKeyword::Normal,
        1 => AlignContentKeyword::Start,
        2 => AlignContentKeyword::End,
        3 => AlignContentKeyword::FlexStart,
        4 => AlignContentKeyword::FlexEnd,
        5 => AlignContentKeyword::Center,
        6 => AlignContentKeyword::Stretch,
        7 => AlignContentKeyword::SpaceBetween,
        8 => AlignContentKeyword::SpaceEvenly,
        _ => AlignContentKeyword::SpaceAround,
    };
    AlignContent { keyword, safety }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_overflow(o: Overflow) -> u8 {
    o as u8
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn decode_overflow(b: u8) -> Overflow {
    match b & 0b11 {
        0 => Overflow::Visible,
        1 => Overflow::Clip,
        2 => Overflow::Hidden,
        _ => Overflow::Scroll,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_wrap(w: FlexWrap) -> u8 {
    w as u8
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn decode_wrap(box_flags: u8) -> FlexWrap {
    match (box_flags >> 2) & 0b11 {
        0 => FlexWrap::NoWrap,
        1 => FlexWrap::Wrap,
        _ => FlexWrap::WrapReverse,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_dir(d: FlexDirection) -> u8 {
    d as u8
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn decode_dir(b: u8) -> FlexDirection {
    match b & 0b11 {
        0 => FlexDirection::Row,
        1 => FlexDirection::Column,
        2 => FlexDirection::RowReverse,
        _ => FlexDirection::ColumnReverse,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn pack_box_flags(dir: FlexDirection, wrap: FlexWrap, ox: Overflow, oy: Overflow) -> u8 {
    encode_dir(dir) | (encode_wrap(wrap) << 2) | (encode_overflow(ox) << 4) | (encode_overflow(oy) << 6)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn rect_is_auto_lpa(r: &Rect<LengthPercentageAuto>) -> bool {
    r.left.is_auto() && r.right.is_auto() && r.top.is_auto() && r.bottom.is_auto()
}
