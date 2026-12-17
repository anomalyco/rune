//! Rare overflow storage for exact-`f32` style values, exotic sizing tags, `order`, and `scrollbar_width`.

use crate::geom::{Rect, Size};
use crate::length::{CompactLength, LengthPercentage, LengthPercentageAuto};
use crate::types::{GridAutoFlow, Position};

use super::pack::unpack_lp;

pub(super) const OV_PAD: u16 = 1 << 0;
pub(super) const OV_GAP: u16 = 1 << 1;
pub(super) const OV_MIN_W: u16 = 1 << 2;
pub(super) const OV_MIN_H: u16 = 1 << 3;
pub(super) const OV_MAX_W: u16 = 1 << 4;
pub(super) const OV_MAX_H: u16 = 1 << 5;
pub(super) const OV_SIZE_W: u16 = 1 << 6;
pub(super) const OV_SIZE_H: u16 = 1 << 7;
pub(super) const OV_BASIS: u16 = 1 << 8;
pub(super) const OV_ORDER: u16 = 1 << 9;
pub(super) const OV_SCROLLBAR: u16 = 1 << 10;

/// Rare overflow storage for exact-`f32` values that do not round-trip in `f16`, exotic sizing
/// keyword tags (`min-content`, `fit-content`, `stretch`, `content`), `order`, and `scrollbar_width`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ColdOverflowSizes {
    pub(super) present: u16,
    pub(super) pad_pct: u8,
    pub(super) gap_pct: u8,
    pub(super) pad: [u32; 4],
    pub(super) gap: [u32; 2],
    pub(super) min_vals: [u32; 2],
    pub(super) max_vals: [u32; 2],
    pub(super) size_vals: [u32; 2],
    pub(super) basis_val: u32,
    pub(super) order: i32,
    pub(super) scrollbar_bits: u32,
    pub(super) min_tags: [u8; 2],
    pub(super) max_tags: [u8; 2],
    pub(super) size_tags: [u8; 2],
    pub(super) basis_tag: u8,
}

impl ColdOverflowSizes {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn is_empty(&self) -> bool {
        self.present == 0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn padding(&self) -> Rect<LengthPercentage> {
        Rect {
            left: unpack_lp(self.pad[0], (self.pad_pct & 1) != 0),
            right: unpack_lp(self.pad[1], (self.pad_pct & 2) != 0),
            top: unpack_lp(self.pad[2], (self.pad_pct & 4) != 0),
            bottom: unpack_lp(self.pad[3], (self.pad_pct & 8) != 0),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn gap(&self) -> Size<LengthPercentage> {
        Size {
            width: unpack_lp(self.gap[0], (self.gap_pct & 1) != 0),
            height: unpack_lp(self.gap[1], (self.gap_pct & 2) != 0),
        }
    }

}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn pack_rect_lpa(r: &Rect<LengthPercentageAuto>) -> Option<([u32; 4], u8)> {
    let sides = [r.left.into_raw(), r.right.into_raw(), r.top.into_raw(), r.bottom.into_raw()];
    let mut vals = [0u32; 4];
    let mut tags = 0u8;
    for (i, raw) in sides.into_iter().enumerate() {
        let code = match raw.tag() {
            CompactLength::LENGTH_TAG => 0u8,
            CompactLength::PERCENT_TAG => 1u8,
            CompactLength::AUTO_TAG => 2u8,
            _ => return None,
        };
        vals[i] = if code == 2 { 0 } else { raw.value().to_bits() };
        tags |= code << (i * 2);
    }
    Some((vals, tags))
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn pack_rect_lp(r: &Rect<LengthPercentage>) -> ([u32; 4], u8) {
    let sides = [r.left.into_raw(), r.right.into_raw(), r.top.into_raw(), r.bottom.into_raw()];
    let mut vals = [0u32; 4];
    let mut tags = 0u8;
    for (i, raw) in sides.into_iter().enumerate() {
        if raw.is_percent() {
            tags |= 1 << i;
        }
        vals[i] = raw.value().to_bits();
    }
    (vals, tags)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_pos_3bit(p: Position) -> u32 {
    match p {
        Position::Static => 0,
        Position::Relative => 1,
        Position::Absolute => 2,
        Position::Fixed => 3,
        Position::Sticky => 4,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn decode_pos_3bit(bits: u32) -> Position {
    match bits & 0b111 {
        0 => Position::Static,
        1 => Position::Relative,
        2 => Position::Absolute,
        3 => Position::Fixed,
        _ => Position::Sticky,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn encode_flow(f: GridAutoFlow) -> u32 {
    f as u32
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn decode_flow(bits: u32) -> GridAutoFlow {
    match bits & 0b11 {
        0 => GridAutoFlow::Row,
        1 => GridAutoFlow::Column,
        2 => GridAutoFlow::RowDense,
        _ => GridAutoFlow::ColumnDense,
    }
}
