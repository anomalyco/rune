//! Two-tier cold style storage ([`ColdStyle`]) shared behind `Rc` on [`LayoutStyle`](super::LayoutStyle).
//!
//! - [`ColdStyle::BoxModel`] (`96 B`) holds `margin`, `inset`, `border`, exact-`f32` `flex_grow` /
//!   `flex_shrink` / `flex_basis`, `aspect_ratio`, `grid_row` / `grid_column`, `position`,
//!   `contain`, `justify_items`, `justify_self`, `grid_auto_flow`, `box_sizing`, `direction`,
//!   `text_align`, item flags, and an optional boxed [`ColdOverflowSizes`] for non-`f16` values,
//!   exotic sizing tags, `order`, and `scrollbar_width`.
//! - [`ColdStyle::Grid`] boxes `(BoxModelStyle, GridStyle)` (`96 + 56 = 152 B <= 160 B`) so CSS
//!   Grid containers never inflate `BoxModel` nodes or allocate a `552 B` full style struct.

use crate::geom::{Line, Rect};
use crate::length::{
    AUTO_GRID_LINE, AutoTracks, CompactLength, Dimension, GridPlacement, GridStyle, GridTrack,
    LengthPercentage, LengthPercentageAuto, MAX_GRID_TRACKS,
};
use crate::types::{
    AlignItems, BoxSizing, Contain, Direction, GridAutoFlow, Position, TextAlign,
};

use super::half::{pack_f16_exact, unpack_f16, unpack_f16_bits};
use super::{
    ALIGN_SELF_NONE, LayoutStyle, MODE_BASIS_ZERO, encode_position,
    pack_align_items, unpack_dim_2bit, unpack_lp, unpack_lpa_2bit,
};

pub(super) const BM_MARGIN_SHIFT: u32 = 0;
pub(super) const BM_INSET_SHIFT: u32 = 8;
pub(super) const BM_BORDER_SHIFT: u32 = 16;
pub(super) const BM_BASIS_SHIFT: u32 = 22;
pub(super) const BM_POS_SHIFT: u32 = 24;
pub(super) const BM_HAS_ASPECT_BIT: u32 = 1 << 27;
pub(super) const BM_BOX_SIZING_BIT: u32 = 1 << 28;
pub(super) const BM_DIR_RTL_BIT: u32 = 1 << 29;
pub(super) const BM_FLOW_SHIFT: u32 = 30;

const BM_INSET_ALL_AUTO: u32 = 0xAA << BM_INSET_SHIFT;
const BM_BASIS_AUTO: u32 = 2 << BM_BASIS_SHIFT;
/// Mask of `BoxModelStyle::tags` bits that must match defaults for `STYLE_SIMPLE_BOX`:
/// all-length margin, all-auto inset, all-length border, no aspect ratio, border-box, LTR.
const BM_SIMPLE_MASK: u32 =
    0x000F_FFFF | BM_HAS_ASPECT_BIT | BM_BOX_SIZING_BIT | BM_DIR_RTL_BIT;

pub(super) const MISC_TEXT_ALIGN_MASK: u8 = 0b11;
pub(super) const MISC_IS_TABLE: u8 = 1 << 2;
pub(super) const MISC_IS_REPLACED: u8 = 1 << 3;
pub(super) const MISC_IS_COMP_REPLACED: u8 = 1 << 4;


pub(super) use super::overflow::*;

/// Inline fields restored when a [`BoxModelStyle`] collapses back into [`LayoutStyle`].
pub(super) struct InlineResume {
    pub(super) flex_grow_f16: u16,
    pub(super) flex_shrink_f16: u16,
    pub(super) pos_code: u8,
    pub(super) basis_zero: bool,
}

/// Compact 96-byte box-model and item-placement cold tier.
#[derive(Debug, Clone, PartialEq)]
#[repr(C)]
pub(crate) struct BoxModelStyle {
    pub(super) margin_vals: [u32; 4],
    pub(super) inset_vals: [u32; 4],
    pub(super) border_vals: [u32; 4],
    pub(super) overflow: Option<Box<ColdOverflowSizes>>,
    pub(super) flex_grow: f32,
    pub(super) flex_shrink: f32,
    pub(super) flex_basis_val: u32,
    pub(super) aspect_ratio_bits: u32,
    pub(super) grid_row: Line<GridPlacement>,
    pub(super) grid_column: Line<GridPlacement>,
    pub(super) tags: u32,
    pub(super) contain: u8,
    pub(super) justify_items_u8: u8,
    pub(super) justify_self_u8: u8,
    pub(super) misc_flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<BoxModelStyle>() == 96);

impl BoxModelStyle {
    #[inline]
    pub(super) fn from_inline(ls: &LayoutStyle) -> Self {
        let mut tags = BM_INSET_ALL_AUTO | (encode_pos_3bit(ls.position()) << BM_POS_SHIFT);
        if (ls.mode_flags & MODE_BASIS_ZERO) == 0 {
            tags |= BM_BASIS_AUTO;
        }
        Self {
            margin_vals: [0; 4],
            inset_vals: [0; 4],
            border_vals: [0; 4],
            overflow: None,
            flex_grow: unpack_f16(ls.flex_grow_f16),
            flex_shrink: unpack_f16(ls.flex_shrink_f16),
            flex_basis_val: 0,
            aspect_ratio_bits: 0,
            grid_row: AUTO_GRID_LINE,
            grid_column: AUTO_GRID_LINE,
            tags,
            contain: 0,
            justify_items_u8: pack_align_items(AlignItems::NORMAL),
            justify_self_u8: ALIGN_SELF_NONE,
            misc_flags: 0,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn ov_mut(&mut self) -> &mut ColdOverflowSizes {
        self.overflow.get_or_insert_with(Default::default)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn prune_ov(&mut self) {
        if self.overflow.as_deref().is_some_and(ColdOverflowSizes::is_empty) {
            self.overflow = None;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn position(&self) -> Position {
        decode_pos_3bit(self.tags >> BM_POS_SHIFT)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_position(&mut self, p: Position) {
        self.tags = (self.tags & !(0b111 << BM_POS_SHIFT)) | (encode_pos_3bit(p) << BM_POS_SHIFT);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn box_sizing(&self) -> BoxSizing {
        if (self.tags & BM_BOX_SIZING_BIT) != 0 {
            BoxSizing::ContentBox
        } else {
            BoxSizing::BorderBox
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_box_sizing(&mut self, bs: BoxSizing) {
        if bs == BoxSizing::ContentBox {
            self.tags |= BM_BOX_SIZING_BIT;
        } else {
            self.tags &= !BM_BOX_SIZING_BIT;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn direction(&self) -> Direction {
        if (self.tags & BM_DIR_RTL_BIT) != 0 { Direction::Rtl } else { Direction::Ltr }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_direction(&mut self, d: Direction) {
        if d == Direction::Rtl {
            self.tags |= BM_DIR_RTL_BIT;
        } else {
            self.tags &= !BM_DIR_RTL_BIT;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn grid_auto_flow(&self) -> GridAutoFlow {
        decode_flow(self.tags >> BM_FLOW_SHIFT)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_grid_auto_flow(&mut self, f: GridAutoFlow) {
        self.tags = (self.tags & !(0b11 << BM_FLOW_SHIFT)) | (encode_flow(f) << BM_FLOW_SHIFT);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn aspect_ratio(&self) -> Option<f32> {
        if (self.tags & BM_HAS_ASPECT_BIT) != 0 {
            Some(f32::from_bits(self.aspect_ratio_bits))
        } else {
            None
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_aspect_ratio(&mut self, ratio: Option<f32>) {
        match ratio {
            Some(r) => {
                self.tags |= BM_HAS_ASPECT_BIT;
                self.aspect_ratio_bits = r.to_bits();
            }
            None => {
                self.tags &= !BM_HAS_ASPECT_BIT;
                self.aspect_ratio_bits = 0;
            }
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn text_align(&self) -> TextAlign {
        match self.misc_flags & MISC_TEXT_ALIGN_MASK {
            0 => TextAlign::Auto,
            1 => TextAlign::LegacyLeft,
            2 => TextAlign::LegacyRight,
            _ => TextAlign::LegacyCenter,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_text_align(&mut self, ta: TextAlign) {
        self.misc_flags = (self.misc_flags & !MISC_TEXT_ALIGN_MASK) | (ta as u8);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn contain(&self) -> Contain {
        Contain::from_bits_truncate(self.contain)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn margin(&self) -> Rect<LengthPercentageAuto> {
        let t = self.tags >> BM_MARGIN_SHIFT;
        Rect {
            left: unpack_lpa_2bit(self.margin_vals[0], (t & 0b11) as u16),
            right: unpack_lpa_2bit(self.margin_vals[1], ((t >> 2) & 0b11) as u16),
            top: unpack_lpa_2bit(self.margin_vals[2], ((t >> 4) & 0b11) as u16),
            bottom: unpack_lpa_2bit(self.margin_vals[3], ((t >> 6) & 0b11) as u16),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn inset(&self) -> Rect<LengthPercentageAuto> {
        let t = self.tags >> BM_INSET_SHIFT;
        Rect {
            left: unpack_lpa_2bit(self.inset_vals[0], (t & 0b11) as u16),
            right: unpack_lpa_2bit(self.inset_vals[1], ((t >> 2) & 0b11) as u16),
            top: unpack_lpa_2bit(self.inset_vals[2], ((t >> 4) & 0b11) as u16),
            bottom: unpack_lpa_2bit(self.inset_vals[3], ((t >> 6) & 0b11) as u16),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn border(&self) -> Rect<LengthPercentage> {
        let t = self.tags >> BM_BORDER_SHIFT;
        Rect {
            left: unpack_lp(self.border_vals[0], (t & 1) != 0),
            right: unpack_lp(self.border_vals[1], (t & 2) != 0),
            top: unpack_lp(self.border_vals[2], (t & 4) != 0),
            bottom: unpack_lp(self.border_vals[3], (t & 8) != 0),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn flex_basis(&self) -> Dimension {
        if let Some(ov) = self.overflow.as_deref()
            && (ov.present & OV_BASIS) != 0
        {
            return Dimension::from_raw(CompactLength::from_raw(
                f32::from_bits(ov.basis_val),
                ov.basis_tag,
            ));
        }
        unpack_dim_2bit(self.flex_basis_val, ((self.tags >> BM_BASIS_SHIFT) & 0b11) as u16)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_flex_basis(&mut self, basis: Dimension) {
        let raw = basis.into_raw();
        let code = match raw.tag() {
            CompactLength::LENGTH_TAG => Some(0u32),
            CompactLength::PERCENT_TAG => Some(1),
            CompactLength::AUTO_TAG => Some(2),
            CompactLength::MAX_CONTENT_TAG => Some(3),
            _ => None,
        };
        if let Some(c) = code {
            self.flex_basis_val = if c >= 2 { 0 } else { raw.value().to_bits() };
            self.tags = (self.tags & !(0b11 << BM_BASIS_SHIFT)) | (c << BM_BASIS_SHIFT);
            if let Some(ov) = self.overflow.as_deref_mut() {
                ov.present &= !OV_BASIS;
                ov.basis_val = 0;
                ov.basis_tag = 0;
                self.prune_ov();
            }
        } else {
            self.flex_basis_val = 0;
            self.tags = (self.tags & !(0b11 << BM_BASIS_SHIFT)) | BM_BASIS_AUTO;
            let ov = self.ov_mut();
            ov.present |= OV_BASIS;
            ov.basis_val = raw.value().to_bits();
            ov.basis_tag = raw.tag();
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_margin_side(&mut self, side_idx: usize, m: f32) {
        self.margin_vals[side_idx] = m.to_bits();
        self.tags &= !(0b11 << (BM_MARGIN_SHIFT + (side_idx as u32) * 2));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_inset_raw(&mut self, vals: [u32; 4], tag_byte: u8) {
        self.inset_vals = vals;
        self.tags = (self.tags & !(0xFF << BM_INSET_SHIFT)) | ((tag_byte as u32) << BM_INSET_SHIFT);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_margin_raw(&mut self, vals: [u32; 4], tag_byte: u8) {
        self.margin_vals = vals;
        self.tags =
            (self.tags & !(0xFF << BM_MARGIN_SHIFT)) | ((tag_byte as u32) << BM_MARGIN_SHIFT);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_border_raw(&mut self, vals: [u32; 4], tag_bits: u8) {
        self.border_vals = vals;
        self.tags =
            (self.tags & !(0xF << BM_BORDER_SHIFT)) | (((tag_bits & 0xF) as u32) << BM_BORDER_SHIFT);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn order(&self) -> i32 {
        self.overflow
            .as_deref()
            .filter(|o| (o.present & OV_ORDER) != 0)
            .map_or(0, |o| o.order)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn scrollbar_width(&self) -> f32 {
        self.overflow
            .as_deref()
            .filter(|o| (o.present & OV_SCROLLBAR) != 0)
            .map_or(0.0, |o| f32::from_bits(o.scrollbar_bits))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn has_cold_padding(&self) -> bool {
        self.overflow.as_deref().is_some_and(|o| (o.present & OV_PAD) != 0)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn has_cold_gap(&self) -> bool {
        self.overflow.as_deref().is_some_and(|o| (o.present & OV_GAP) != 0)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn ensure_padding(&mut self, (vals, pct): ([u32; 4], u8)) {
        let ov = self.ov_mut();
        if (ov.present & OV_PAD) == 0 {
            ov.pad = vals;
            ov.pad_pct = pct & 0xF;
            ov.present |= OV_PAD;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn ensure_gap(&mut self, ls: &LayoutStyle) {
        let ov = self.ov_mut();
        if (ov.present & OV_GAP) == 0 {
            ov.gap = [unpack_f16_bits(ls.gap_w_f16), unpack_f16_bits(ls.gap_h_f16)];
            ov.gap_pct = (if (ls.mode_flags & super::MODE_GAP_W_PCT) != 0 { 1 } else { 0 })
                | (if (ls.mode_flags & super::MODE_GAP_H_PCT) != 0 { 2 } else { 0 });
            ov.present |= OV_GAP;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    const fn has_percent_margin(&self) -> bool {
        let m = self.tags >> BM_MARGIN_SHIFT;
        (m & 0b11) == 1 || ((m >> 2) & 0b11) == 1 || ((m >> 4) & 0b11) == 1 || ((m >> 6) & 0b11) == 1
    }

    #[inline]
    pub(super) fn ignores_parent_width(&self) -> bool {
        if (self.tags & BM_HAS_ASPECT_BIT) != 0
            || ((self.tags >> BM_BORDER_SHIFT) & 0xF) != 0
            || self.has_percent_margin()
        {
            return false;
        }
        if let Some(ov) = self.overflow.as_deref() {
            let uses_pct = |mask: u16, tag: u8| {
                (ov.present & mask) != 0 && CompactLength::from_raw(0.0, tag).uses_percentage()
            };
            if ((ov.present & OV_PAD) != 0 && ov.pad_pct != 0)
                || uses_pct(OV_SIZE_W, ov.size_tags[0])
                || uses_pct(OV_MIN_W, ov.min_tags[0])
                || uses_pct(OV_MAX_W, ov.max_tags[0])
            {
                return false;
            }
        }
        true
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(super) const fn margin_length_rect(&self) -> Rect<f32> {
        Rect {
            left: f32::from_bits(self.margin_vals[0]),
            right: f32::from_bits(self.margin_vals[1]),
            top: f32::from_bits(self.margin_vals[2]),
            bottom: f32::from_bits(self.margin_vals[3]),
        }
    }

    /// Returns `true` when this cold tier has no overflow, no border/inset/aspect/contain,
    /// `BorderBox` + `Ltr`, in-flow position, finite grow/shrink, and finite non-negative
    /// length margins whose sides and axis sums stay within `EXTREME_LAYOUT_COORD`.
    #[inline]
    pub(super) fn is_simple_box(&self) -> bool {
        if self.overflow.is_some()
            || (self.tags & BM_SIMPLE_MASK) != BM_INSET_ALL_AUTO
            || self.border_vals != [0; 4]
            || self.contain != 0
            || !self.flex_grow.is_finite()
            || !self.flex_shrink.is_finite()
            || self.position().is_out_of_flow()
        {
            return false;
        }
        let m = self.margin_length_rect();
        let lim = super::EXTREME_LAYOUT_COORD;
        m.left >= 0.0
            && m.right >= 0.0
            && m.top >= 0.0
            && m.bottom >= 0.0
            && (m.left + m.right) <= lim
            && (m.top + m.bottom) <= lim
    }

    #[inline]
    pub(super) fn ignores_parent_height(&self) -> bool {
        if (self.tags & BM_HAS_ASPECT_BIT) != 0 {
            return false;
        }
        if let Some(ov) = self.overflow.as_deref() {
            let uses_pct = |mask: u16, tag: u8| {
                (ov.present & mask) != 0 && CompactLength::from_raw(0.0, tag).uses_percentage()
            };
            if uses_pct(OV_SIZE_H, ov.size_tags[1])
                || uses_pct(OV_MIN_H, ov.min_tags[1])
                || uses_pct(OV_MAX_H, ov.max_tags[1])
            {
                return false;
            }
        }
        true
    }

    #[inline]
    pub(super) fn can_pack_inline(&self) -> Option<InlineResume> {
        if self.overflow.is_some()
            || self.margin_vals != [0; 4]
            || (self.tags & 0xFF) != 0
            || self.inset_vals != [0; 4]
            || ((self.tags >> BM_INSET_SHIFT) & 0xFF) != 0xAA
            || self.border_vals != [0; 4]
            || ((self.tags >> BM_BORDER_SHIFT) & 0xF) != 0
            || (self.tags & (BM_HAS_ASPECT_BIT | BM_BOX_SIZING_BIT | BM_DIR_RTL_BIT)) != 0
            || self.grid_auto_flow() != GridAutoFlow::Row
            || self.contain != 0
            || self.justify_items_u8 != pack_align_items(AlignItems::NORMAL)
            || self.justify_self_u8 != ALIGN_SELF_NONE
            || self.misc_flags != 0
            || self.grid_row != AUTO_GRID_LINE
            || self.grid_column != AUTO_GRID_LINE
        {
            return None;
        }
        let pos_code = encode_position(self.position())?;
        let flex_grow_f16 = pack_f16_exact(self.flex_grow)?;
        let flex_shrink_f16 = pack_f16_exact(self.flex_shrink)?;
        let basis_code = (self.tags >> BM_BASIS_SHIFT) & 0b11;
        let basis_zero = match basis_code {
            2 => false,
            0 if self.flex_basis_val == 0 => true,
            _ => return None,
        };
        Some(InlineResume { flex_grow_f16, flex_shrink_f16, pos_code, basis_zero })
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        if self.overflow.is_some() { core::mem::size_of::<ColdOverflowSizes>() } else { 0 }
    }
}

/// Two-tier cold style payload shared via `Rc<ColdStyle>` on [`LayoutStyle`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ColdStyle {
    BoxModel(BoxModelStyle),
    Grid(Box<(BoxModelStyle, GridStyle)>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<ColdStyle>() <= 112);

impl ColdStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn bm(&self) -> &BoxModelStyle {
        match self {
            Self::BoxModel(bm) => bm,
            Self::Grid(pair) => &pair.0,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn bm_mut(&mut self) -> &mut BoxModelStyle {
        match self {
            Self::BoxModel(bm) => bm,
            Self::Grid(pair) => &mut pair.0,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn grid(&self) -> Option<&GridStyle> {
        match self {
            Self::BoxModel(_) => None,
            Self::Grid(pair) => Some(&pair.1),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn has_grid_fields(&self) -> bool {
        self.grid().is_some_and(|g| !g.is_empty())
    }

    #[inline]
    pub(super) fn set_auto_tracks(
        gs: &mut GridStyle,
        mut cols: Vec<GridTrack>,
        mut rows: Vec<GridTrack>,
    ) {
        cols.truncate(MAX_GRID_TRACKS);
        rows.truncate(MAX_GRID_TRACKS);
        if cols.is_empty() && rows.is_empty() {
            gs.auto_tracks = None;
        } else {
            gs.auto_tracks = Some(Box::new(AutoTracks {
                cols: cols.into_boxed_slice(),
                rows: rows.into_boxed_slice(),
            }));
        }
    }

    #[inline]
    pub(super) fn set_auto_tracks_from_slices(
        gs: &mut GridStyle,
        cols: &[GridTrack],
        rows: &[GridTrack],
    ) {
        let cols = &cols[..cols.len().min(MAX_GRID_TRACKS)];
        let rows = &rows[..rows.len().min(MAX_GRID_TRACKS)];
        if cols.is_empty() && rows.is_empty() {
            gs.auto_tracks = None;
        } else {
            gs.auto_tracks = Some(Box::new(AutoTracks {
                cols: Box::<[GridTrack]>::from(cols),
                rows: Box::<[GridTrack]>::from(rows),
            }));
        }
    }

    #[inline]
    pub(super) fn set_auto_cols(gs: &mut GridStyle, cols: &[GridTrack]) {
        let cols = &cols[..cols.len().min(MAX_GRID_TRACKS)];
        if cols.is_empty() {
            if let Some(auto) = gs.auto_tracks.as_deref_mut() {
                if auto.rows.is_empty() {
                    gs.auto_tracks = None;
                } else if !auto.cols.is_empty() {
                    auto.cols = Box::default();
                }
            }
            return;
        }
        let boxed = Box::<[GridTrack]>::from(cols);
        match gs.auto_tracks.as_deref_mut() {
            Some(auto) => auto.cols = boxed,
            None => {
                gs.auto_tracks = Some(Box::new(AutoTracks {
                    cols: boxed,
                    rows: Box::default(),
                }));
            }
        }
    }

    #[inline]
    pub(super) fn set_auto_rows(gs: &mut GridStyle, rows: &[GridTrack]) {
        let rows = &rows[..rows.len().min(MAX_GRID_TRACKS)];
        if rows.is_empty() {
            if let Some(auto) = gs.auto_tracks.as_deref_mut() {
                if auto.cols.is_empty() {
                    gs.auto_tracks = None;
                } else if !auto.rows.is_empty() {
                    auto.rows = Box::default();
                }
            }
            return;
        }
        let boxed = Box::<[GridTrack]>::from(rows);
        match gs.auto_tracks.as_deref_mut() {
            Some(auto) => auto.rows = boxed,
            None => {
                gs.auto_tracks = Some(Box::new(AutoTracks {
                    cols: Box::default(),
                    rows: boxed,
                }));
            }
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let rc_bytes = 2 * core::mem::size_of::<usize>() + core::mem::size_of::<Self>();
        match self {
            Self::BoxModel(bm) => rc_bytes + bm.heap_bytes(),
            Self::Grid(pair) => {
                rc_bytes
                    + core::mem::size_of::<(BoxModelStyle, GridStyle)>()
                    + pair.0.heap_bytes()
                    + pair.1.heap_bytes()
            }
        }
    }
}
