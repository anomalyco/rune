//! Compact 48-byte inline CSS layout style ([`LayoutStyle`]) with two-tier `Rc` cold storage.

mod cold;
mod eq;
mod half;
mod placement;
mod setters;
mod traits;

use std::rc::Rc;
mod overflow;
mod pack;

use crate::geom::{Line, Point, Rect, Size};
use crate::length::{
    AUTO_GRID_LINE, CompactLength, Dimension, GridPlacement, GridStyle, LengthPercentage,
    LengthPercentageAuto,
};
use crate::types::{
    AlignContent, AlignItems, AlignSelf,
    BoxGenerationMode, BoxSizing, Contain, Direction, Display, FlexDirection, FlexWrap,
    GridAutoFlow, JustifyContent, JustifyItems, JustifySelf, Overflow, Position, TextAlign,
};

use cold::{
    BM_BASIS_SHIFT, BoxModelStyle, ColdStyle, MISC_IS_COMP_REPLACED, MISC_IS_REPLACED,
    MISC_IS_TABLE,
};
use half::{ONE_F16, unpack_f16, unpack_f16_bits};

#[cfg(test)]
pub(crate) use cold::BoxModelStyle as TestBoxModelStyle;
#[cfg(test)]
pub(crate) use cold::ColdStyle as TestColdStyle;

pub use traits::{
    BlockContainerStyle, BlockItemStyle, CoreStyle, FlexboxContainerStyle, FlexboxItemStyle,
    GridContainerStyle, GridItemStyle, OofItemStyle,
};

use overflow::{OV_GAP, OV_MAX_H, OV_MAX_W, OV_MIN_H, OV_MIN_W, OV_PAD, OV_SIZE_H, OV_SIZE_W};
use pack::*;

/// Compatibility alias matching `rune_taffy::CompactStyle`.
pub type CompactStyle = LayoutStyle;

/// Threshold below which up to 7 additions/subtractions of coordinates cannot overflow `f32`.
pub(crate) const EXTREME_LAYOUT_COORD: f32 = f32::MAX * 0.125;

/// Bit flag in precomputed `SlotMeta` style flags: output ignores `parent_size.width`.
pub(crate) const CACHE_IGNORE_PW: u8 = 1 << 0;
/// Bit flag in precomputed `SlotMeta` style flags: output ignores `parent_size.height`.
pub(crate) const CACHE_IGNORE_PH: u8 = 1 << 1;
/// Bit flag in precomputed `SlotMeta` style flags: `size.width` is `%` with a potential length `max_w`.
pub(crate) const CACHE_MAY_CLAMP_PW: u8 = 1 << 2;
/// Bit flag in precomputed `SlotMeta` style flags: visible, in-flow, simple box model
/// (non-negative inline length padding, zero border, auto inset, border-box, LTR, no overflow/
/// aspect/contain, finite grow/shrink, safe non-negative length margins).
pub(crate) const STYLE_SIMPLE_BOX: u8 = 1 << 3;
/// Precomputed style flags for `LayoutStyle::default()`.
pub(crate) const DEFAULT_STYLE_FLAGS_U8: u8 = CACHE_IGNORE_PW | CACHE_IGNORE_PH | STYLE_SIMPLE_BOX;

#[derive(Debug)]
pub struct LayoutStyle {
    size_vals: [u32; 2],
    f16_vals: [u16; 8],
    gap_w_f16: u16,
    gap_h_f16: u16,
    flex_grow_f16: u16,
    flex_shrink_f16: u16,
    len_tags: u16,
    box_flags: u8,
    mode_flags: u8,
    align_items_u8: u8,
    align_self_u8: u8,
    justify_content_u8: u8,
    align_content_u8: u8,
    extra: Option<Rc<ColdStyle>>,
}

const _: () = assert!(core::mem::size_of::<LayoutStyle>() <= 48);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<LayoutStyle>() == 48);

impl Clone for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn clone(&self) -> Self {
        if self.extra.is_none() {
            Self { extra: None, ..self.copy_hot() }
        } else {
            self.clone_cold()
        }
    }
}

impl Default for LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self {
        Self {
            size_vals: [0; 2],
            f16_vals: [0; 8],
            gap_w_f16: 0,
            gap_h_f16: 0,
            flex_grow_f16: 0,
            flex_shrink_f16: ONE_F16,
            len_tags: BASE_LEN_TAGS,
            box_flags: 0,
            mode_flags: DISP_FLEX,
            align_items_u8: pack_align_items(AlignItems::NORMAL),
            align_self_u8: ALIGN_SELF_NONE,
            justify_content_u8: pack_align_content(JustifyContent::NORMAL),
            align_content_u8: pack_align_content(AlignContent::NORMAL),
            extra: None,
        }
    }
}

impl LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) const fn copy_hot(&self) -> Self {
        Self {
            size_vals: self.size_vals,
            f16_vals: self.f16_vals,
            gap_w_f16: self.gap_w_f16,
            gap_h_f16: self.gap_h_f16,
            flex_grow_f16: self.flex_grow_f16,
            flex_shrink_f16: self.flex_shrink_f16,
            len_tags: self.len_tags,
            box_flags: self.box_flags,
            mode_flags: self.mode_flags,
            align_items_u8: self.align_items_u8,
            align_self_u8: self.align_self_u8,
            justify_content_u8: self.justify_content_u8,
            align_content_u8: self.align_content_u8,
            extra: None,
        }
    }

    #[cold]
    #[inline(never)]
    fn clone_cold(&self) -> Self {
        Self { extra: self.extra.clone(), ..self.copy_hot() }
    }

    /// Base element style used by Rune (`Display::Flex`, `Position::Relative`, `flex_shrink: 0.0`).
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn rune_base(dir: FlexDirection) -> Self {
        Self {
            size_vals: [0; 2],
            f16_vals: [0; 8],
            gap_w_f16: 0,
            gap_h_f16: 0,
            flex_grow_f16: 0,
            flex_shrink_f16: 0,
            len_tags: BASE_LEN_TAGS,
            box_flags: encode_dir(dir),
            mode_flags: DISP_FLEX | (1 << MODE_POS_SHIFT),
            align_items_u8: pack_align_items(AlignItems::NORMAL),
            align_self_u8: ALIGN_SELF_NONE,
            justify_content_u8: pack_align_content(JustifyContent::NORMAL),
            align_content_u8: pack_align_content(AlignContent::NORMAL),
            extra: None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn inline_pad_raw(&self) -> ([u32; 4], u8) {
        (
            [
                unpack_f16_bits(self.f16_vals[F16_PAD_L]),
                unpack_f16_bits(self.f16_vals[F16_PAD_R]),
                unpack_f16_bits(self.f16_vals[F16_PAD_T]),
                unpack_f16_bits(self.f16_vals[F16_PAD_B]),
            ],
            (self.len_tags >> 12) as u8,
        )
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn bm(&self) -> Option<&BoxModelStyle> {
        self.extra.as_deref().map(ColdStyle::bm)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn grid_style(&self) -> Option<&GridStyle> {
        self.extra.as_deref().and_then(ColdStyle::grid)
    }

    #[inline]
    pub(super) fn modify_bm(&mut self, f: impl FnOnce(&mut BoxModelStyle)) {
        let mut f = Some(f);
        self.modify_bm_dyn(&mut |bm| {
            if let Some(func) = f.take() {
                func(bm);
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn modify_bm_dyn(&mut self, f: &mut dyn FnMut(&mut BoxModelStyle)) {
        if self.extra.is_none() {
            let mut bm = BoxModelStyle::from_inline(self);
            f(&mut bm);
            if let Some(resume) = bm.can_pack_inline() {
                self.apply_inline_resume(resume);
                return;
            }
            let pos = encode_position(bm.position()).unwrap_or(0b11);
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (pos << MODE_POS_SHIFT);
            self.extra = Some(Rc::new(ColdStyle::BoxModel(bm)));
            return;
        }
        let snap = self.copy_hot();
        let collapse = {
            let rc = self.extra.as_mut().expect("checked is_some");
            let cold = Rc::make_mut(rc);
            f(cold.bm_mut());
            match cold {
                ColdStyle::BoxModel(bm) => bm.can_pack_inline(),
                ColdStyle::Grid(pair) => {
                    if pair.1.is_empty() {
                        let bm = core::mem::replace(&mut pair.0, BoxModelStyle::from_inline(&snap));
                        let resume = bm.can_pack_inline();
                        if resume.is_none() {
                            *cold = ColdStyle::BoxModel(bm);
                        }
                        resume
                    } else {
                        None
                    }
                }
            }
        };
        if let Some(resume) = collapse {
            self.apply_inline_resume(resume);
            self.extra = None;
        } else if let Some(bm) = self.bm() {
            let pos = encode_position(bm.position()).unwrap_or(0b11);
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (pos << MODE_POS_SHIFT);
        }
    }

    #[inline]
    pub(super) fn modify_grid(&mut self, f: impl FnOnce(&mut GridStyle)) {
        let mut f = Some(f);
        self.modify_grid_dyn(&mut |g| {
            if let Some(func) = f.take() {
                func(g);
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn modify_grid_dyn(&mut self, f: &mut dyn FnMut(&mut GridStyle)) {
        let snap = self.copy_hot();
        let rc = self.extra.get_or_insert_with(|| {
            Rc::new(ColdStyle::Grid(Box::new((
                BoxModelStyle::from_inline(&snap),
                GridStyle::default(),
            ))))
        });
        let cold = Rc::make_mut(rc);
        if matches!(cold, ColdStyle::BoxModel(_)) {
            let dummy = ColdStyle::BoxModel(BoxModelStyle::from_inline(&snap));
            let ColdStyle::BoxModel(bm) = core::mem::replace(cold, dummy) else {
                unreachable!()
            };
            *cold = ColdStyle::Grid(Box::new((bm, GridStyle::default())));
        }
        let ColdStyle::Grid(pair) = cold else { unreachable!() };
        f(&mut pair.1);
        let collapse = if pair.1.is_empty() {
            let bm = core::mem::replace(&mut pair.0, BoxModelStyle::from_inline(&snap));
            let resume = bm.can_pack_inline();
            if resume.is_none() {
                *cold = ColdStyle::BoxModel(bm);
            }
            resume
        } else {
            None
        };
        if let Some(r) = collapse {
            self.extra = None;
            self.apply_inline_resume(r);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn apply_inline_resume(&mut self, r: cold::InlineResume) {
        self.flex_grow_f16 = r.flex_grow_f16;
        self.flex_shrink_f16 = r.flex_shrink_f16;
        let keep = MODE_DISPLAY_MASK | MODE_GAP_W_PCT | MODE_GAP_H_PCT;
        self.mode_flags = (self.mode_flags & keep)
            | ((r.pos_code & 0b11) << MODE_POS_SHIFT)
            | if r.basis_zero { MODE_BASIS_ZERO } else { 0 };
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn display(&self) -> Display { decode_display(self.mode_flags) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_hidden(&self) -> bool { (self.mode_flags & MODE_DISPLAY_MASK) >= DISP_NONE_WAS_FLEX }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn box_generation_mode(&self) -> BoxGenerationMode {
        if self.is_hidden() { BoxGenerationMode::None } else { BoxGenerationMode::Normal }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn position(&self) -> Position { decode_position(self.mode_flags, self.extra.as_deref()) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn flex_direction(&self) -> FlexDirection { decode_dir(self.box_flags) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn flex_wrap(&self) -> FlexWrap { decode_wrap(self.box_flags) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn overflow(&self) -> Point<Overflow> {
        Point { x: decode_overflow(self.box_flags >> 4), y: decode_overflow(self.box_flags >> 6) }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn box_sizing(&self) -> BoxSizing { self.bm().map_or(BoxSizing::BorderBox, BoxModelStyle::box_sizing) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn direction(&self) -> Direction { self.bm().map_or(Direction::Ltr, BoxModelStyle::direction) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn text_align(&self) -> TextAlign { self.bm().map_or(TextAlign::Auto, BoxModelStyle::text_align) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn contain(&self) -> Contain { self.bm().map_or(Contain::NONE, BoxModelStyle::contain) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn aspect_ratio(&self) -> Option<f32> { self.bm().and_then(BoxModelStyle::aspect_ratio) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn order(&self) -> i32 { self.bm().map_or(0, BoxModelStyle::order) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn scrollbar_width(&self) -> f32 { self.bm().map_or(0.0, BoxModelStyle::scrollbar_width) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn is_table(&self) -> bool { self.bm().is_some_and(|b| (b.misc_flags & MISC_IS_TABLE) != 0) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn is_replaced(&self) -> bool { self.bm().is_some_and(|b| (b.misc_flags & MISC_IS_REPLACED) != 0) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn is_compressible_replaced(&self) -> bool {
        self.bm().is_some_and(|b| (b.misc_flags & (MISC_IS_REPLACED | MISC_IS_COMP_REPLACED)) != 0)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn size(&self) -> Size<Dimension> {
        let mut w = unpack_dim_2bit(self.size_vals[IDX_SIZE_W], self.len_tags);
        let mut h = unpack_dim_2bit(self.size_vals[IDX_SIZE_H], self.len_tags >> 2);
        if let Some(ov) = self.bm().and_then(|b| b.overflow.as_deref()) {
            if (ov.present & OV_SIZE_W) != 0 {
                w = Dimension::from_raw(CompactLength::from_raw(f32::from_bits(ov.size_vals[0]), ov.size_tags[0]));
            }
            if (ov.present & OV_SIZE_H) != 0 {
                h = Dimension::from_raw(CompactLength::from_raw(f32::from_bits(ov.size_vals[1]), ov.size_tags[1]));
            }
        }
        Size { width: w, height: h }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn min_size(&self) -> Size<LengthPercentageAuto> {
        let mut w = unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MIN_W]), self.len_tags >> 4);
        let mut h = unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MIN_H]), self.len_tags >> 6);
        if let Some(ov) = self.bm().and_then(|b| b.overflow.as_deref()) {
            if (ov.present & OV_MIN_W) != 0 {
                w = LengthPercentageAuto::from_raw(CompactLength::from_raw(f32::from_bits(ov.min_vals[0]), ov.min_tags[0]));
            }
            if (ov.present & OV_MIN_H) != 0 {
                h = LengthPercentageAuto::from_raw(CompactLength::from_raw(f32::from_bits(ov.min_vals[1]), ov.min_tags[1]));
            }
        }
        Size { width: w, height: h }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn max_size(&self) -> Size<LengthPercentageAuto> {
        let mut w = unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MAX_W]), self.len_tags >> 8);
        let mut h = unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MAX_H]), self.len_tags >> 10);
        if let Some(ov) = self.bm().and_then(|b| b.overflow.as_deref()) {
            if (ov.present & OV_MAX_W) != 0 {
                w = LengthPercentageAuto::from_raw(CompactLength::from_raw(f32::from_bits(ov.max_vals[0]), ov.max_tags[0]));
            }
            if (ov.present & OV_MAX_H) != 0 {
                h = LengthPercentageAuto::from_raw(CompactLength::from_raw(f32::from_bits(ov.max_vals[1]), ov.max_tags[1]));
            }
        }
        Size { width: w, height: h }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn padding(&self) -> Rect<LengthPercentage> {
        if let Some(ov) = self.bm().and_then(|b| b.overflow.as_deref())
            && (ov.present & OV_PAD) != 0
        {
            return ov.padding();
        }
        Rect {
            left: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_L]), (self.len_tags & (1 << 12)) != 0),
            right: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_R]), (self.len_tags & (1 << 13)) != 0),
            top: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_T]), (self.len_tags & (1 << 14)) != 0),
            bottom: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_B]), (self.len_tags & (1 << 15)) != 0),
        }
    }


    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn margin(&self) -> Rect<LengthPercentageAuto> {
        self.bm().map_or(Rect {
            left: LengthPercentageAuto::ZERO,
            right: LengthPercentageAuto::ZERO,
            top: LengthPercentageAuto::ZERO,
            bottom: LengthPercentageAuto::ZERO,
        }, BoxModelStyle::margin)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn inset(&self) -> Rect<LengthPercentageAuto> {
        self.bm().map_or(Rect {
            left: LengthPercentageAuto::AUTO,
            right: LengthPercentageAuto::AUTO,
            top: LengthPercentageAuto::AUTO,
            bottom: LengthPercentageAuto::AUTO,
        }, BoxModelStyle::inset)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn border(&self) -> Rect<LengthPercentage> {
        self.bm().map_or(Rect {
            left: LengthPercentage::ZERO,
            right: LengthPercentage::ZERO,
            top: LengthPercentage::ZERO,
            bottom: LengthPercentage::ZERO,
        }, BoxModelStyle::border)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn gap(&self) -> Size<LengthPercentage> {
        if let Some(ov) = self.bm().and_then(|b| b.overflow.as_deref())
            && (ov.present & OV_GAP) != 0
        {
            return ov.gap();
        }
        Size {
            width: unpack_lp(unpack_f16_bits(self.gap_w_f16), (self.mode_flags & MODE_GAP_W_PCT) != 0),
            height: unpack_lp(unpack_f16_bits(self.gap_h_f16), (self.mode_flags & MODE_GAP_H_PCT) != 0),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn flex_grow(&self) -> f32 {
        self.bm().map_or_else(|| unpack_f16(self.flex_grow_f16), |b| b.flex_grow)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn flex_shrink(&self) -> f32 {
        self.bm().map_or_else(|| unpack_f16(self.flex_shrink_f16), |b| b.flex_shrink)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn flex_basis(&self) -> Dimension {
        if let Some(bm) = self.bm() {
            bm.flex_basis()
        } else if (self.mode_flags & MODE_BASIS_ZERO) != 0 {
            Dimension::ZERO
        } else {
            Dimension::AUTO
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn align_items(&self) -> AlignItems { unpack_align_items(self.align_items_u8) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn align_self(&self) -> Option<AlignSelf> { unpack_align_self(self.align_self_u8) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn justify_content(&self) -> JustifyContent { unpack_align_content(self.justify_content_u8) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn align_content(&self) -> AlignContent { unpack_align_content(self.align_content_u8) }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn justify_items(&self) -> JustifyItems {
        self.bm().map_or(AlignItems::NORMAL, |b| unpack_align_items(b.justify_items_u8))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn justify_self(&self) -> Option<JustifySelf> {
        self.bm().and_then(|b| unpack_align_self(b.justify_self_u8))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn grid_auto_flow(&self) -> GridAutoFlow {
        self.bm().map_or(GridAutoFlow::Row, BoxModelStyle::grid_auto_flow)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn grid_row(&self) -> Line<GridPlacement> {
        self.bm().map_or(AUTO_GRID_LINE, |b| b.grid_row)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn grid_column(&self) -> Line<GridPlacement> {
        self.bm().map_or(AUTO_GRID_LINE, |b| b.grid_column)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn whole_rows(&self) -> bool { (self.justify_content_u8 & JUSTIFY_WHOLE_ROWS) != 0 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn no_whole_rows(&self) -> bool { (self.justify_content_u8 & JUSTIFY_NO_WHOLE_ROWS) != 0 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn whole_rows_column(&self) -> bool {
        self.whole_rows()
            && matches!(self.display(), Display::Flex)
            && matches!(self.flex_direction(), FlexDirection::Column)
            && ((self.box_flags >> 2) & 0b11) == 0
    }

    /// Whether a leaf's `ComputeSize` probes are fully determined by style so a `leaf_hash` change
    /// only needs to clear `PerformLayout` (`clear_final`) and keep ancestor `ComputeSize` caches.
    #[inline]
    pub(crate) fn is_leaf_sized_by_style(&self) -> bool {
        use crate::length::ExpandedDimension;
        use crate::types::AlignItemsKeyword;
        let sz = self.size();
        let def_w = matches!(sz.width.expand(), ExpandedDimension::Length(v) if v.is_finite() && v > 0.0);
        let def_h = matches!(sz.height.expand(), ExpandedDimension::Length(v) if v.is_finite() && v > 0.0);
        if !def_w || !def_h || self.is_table() || self.is_replaced() || self.aspect_ratio().is_some() {
            return false;
        }
        let basis_ok = match self.flex_basis().expand() {
            ExpandedDimension::Auto => true,
            ExpandedDimension::Length(v) => v.is_finite(),
            _ => false,
        };
        if !basis_ok
            || self.align_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
            || self.justify_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
        {
            return false;
        }
        let (min, ov) = (self.min_size(), self.overflow());
        (!min.width.is_auto() || ov.x.is_scroll_container())
            && (!min.height.is_auto() || ov.y.is_scroll_container())
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_inline_only(&self) -> bool { self.extra.is_none() }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn inline_padding_is_length(&self) -> bool { (self.len_tags & 0xF000) == 0 }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn inline_minmax_all_auto(&self) -> bool { (self.len_tags & 0x0FF0) == 0x0AA0 }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) const fn inline_height_minmax_auto(&self) -> bool { (self.len_tags & 0x0CC0) == 0x0880 }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn inline_length_padding(&self) -> Rect<f32> {
        if self.f16_vals[4..8] == [0; 4] {
            return Rect::ZERO;
        }
        Rect {
            left: unpack_f16(self.f16_vals[F16_PAD_L]),
            right: unpack_f16(self.f16_vals[F16_PAD_R]),
            top: unpack_f16(self.f16_vals[F16_PAD_T]),
            bottom: unpack_f16(self.f16_vals[F16_PAD_B]),
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn inline_padding(&self) -> Rect<LengthPercentage> {
        Rect {
            left: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_L]), (self.len_tags & (1 << 12)) != 0),
            right: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_R]), (self.len_tags & (1 << 13)) != 0),
            top: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_T]), (self.len_tags & (1 << 14)) != 0),
            bottom: unpack_lp(unpack_f16_bits(self.f16_vals[F16_PAD_B]), (self.len_tags & (1 << 15)) != 0),
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn inline_size(&self) -> Size<Dimension> {
        Size {
            width: unpack_dim_2bit(self.size_vals[IDX_SIZE_W], self.len_tags),
            height: unpack_dim_2bit(self.size_vals[IDX_SIZE_H], self.len_tags >> 2),
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn inline_min_size(&self) -> Size<LengthPercentageAuto> {
        if (self.len_tags & 0x00F0) == 0x00A0 {
            return Size::new(LengthPercentageAuto::AUTO, LengthPercentageAuto::AUTO);
        }
        Size {
            width: unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MIN_W]), self.len_tags >> 4),
            height: unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MIN_H]), self.len_tags >> 6),
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn inline_max_size(&self) -> Size<LengthPercentageAuto> {
        if (self.len_tags & 0x0F00) == 0x0A00 {
            return Size::new(LengthPercentageAuto::AUTO, LengthPercentageAuto::AUTO);
        }
        Size {
            width: unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MAX_W]), self.len_tags >> 8),
            height: unpack_lpa_2bit(unpack_f16_bits(self.f16_vals[F16_MAX_H]), self.len_tags >> 10),
        }
    }

    /// Reads `(flex_grow, flex_shrink, margin, flex_basis)` for a `STYLE_SIMPLE_BOX` node with at
    /// most one cold `BoxModelStyle` dereference (and zero `overflow` checks).
    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn simple_box_flex_fields(&self) -> (f32, f32, Rect<f32>, Dimension) {
        if let Some(bm) = self.bm() {
            let fb = unpack_dim_2bit(bm.flex_basis_val, ((bm.tags >> BM_BASIS_SHIFT) & 0b11) as u16);
            (bm.flex_grow, bm.flex_shrink, bm.margin_length_rect(), fb)
        } else {
            let fb = if (self.mode_flags & MODE_BASIS_ZERO) != 0 { Dimension::ZERO } else { Dimension::AUTO };
            (unpack_f16(self.flex_grow_f16), unpack_f16(self.flex_shrink_f16), Rect::ZERO, fb)
        }
    }

    /// Returns `(pct, max_w)` when `size.width` is a positive finite `Percent(pct)` (always stored
    /// inline in `size_vals[0]`), `max_size.width` is a finite non-negative `Length(max_w)`
    /// (inline `f16` or spilled in `OV_MAX_W`), and no other field on `self` resolves against
    /// `parent_size.width` (matching [`Self::compute_style_flags`]).
    #[inline]
    fn clamped_percent_width_cap(&self) -> Option<(f32, f32)> {
        let t = self.len_tags;
        if (t & 0b11) != 1
            || ((t >> 4) & 0b11) == 1
            || ((t >> 8) & 0b11) == 1
            || (t & 0xF000) != 0
        {
            return None;
        }
        let max_w = if ((t >> 8) & 0b11) == 0 {
            if !self.bm().is_none_or(BoxModelStyle::ignores_parent_width) {
                return None;
            }
            unpack_f16(self.f16_vals[F16_MAX_W])
        } else {
            let bm = self.bm()?;
            let ov = bm.overflow.as_deref()?;
            if (ov.present & OV_MAX_W) == 0
                || ov.max_tags[0] != CompactLength::LENGTH_TAG
                || !bm.ignores_parent_width()
            {
                return None;
            }
            f32::from_bits(ov.max_vals[0])
        };
        let pct = f32::from_bits(self.size_vals[IDX_SIZE_W]);
        if !pct.is_finite() || pct <= 0.0 || !max_w.is_finite() || max_w < 0.0 {
            return None;
        }
        Some((pct, if max_w == 0.0 { 0.0 } else { max_w }))
    }

    /// Computes the 4-bit precomputed style flags stored in `SlotMeta` bits `22..26`
    /// ([`CACHE_IGNORE_PW`], [`CACHE_IGNORE_PH`], [`CACHE_MAY_CLAMP_PW`], [`STYLE_SIMPLE_BOX`])
    /// with one `len_tags` load and at most one cold `BoxModelStyle` load.
    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn compute_style_flags(&self) -> u8 {
        let t = self.len_tags;
        let w_tag = t & 0b11;
        let max_w_tag = (t >> 8) & 0b11;
        let pad_len = (t & 0xF000) == 0;
        let no_other_w_pct = ((t >> 4) & 0b11) != 1 && max_w_tag != 1 && pad_len;
        let inline_w_ok = w_tag != 1 && no_other_w_pct;
        let inline_h_ok =
            ((t >> 2) & 0b11) != 1 && ((t >> 6) & 0b11) != 1 && ((t >> 10) & 0b11) != 1;
        let pad_non_neg = pad_len
            && ((self.f16_vals[F16_PAD_L]
                | self.f16_vals[F16_PAD_R]
                | self.f16_vals[F16_PAD_T]
                | self.f16_vals[F16_PAD_B])
                & 0x8000)
                == 0;
        let pos_code = (self.mode_flags & MODE_POS_MASK) >> MODE_POS_SHIFT;
        let inline_simple = !self.is_hidden() && pad_non_neg && pos_code != 2;
        let Some(bm) = self.bm() else {
            let mut flags = 0u8;
            if inline_w_ok {
                flags |= CACHE_IGNORE_PW;
            } else if w_tag == 1 && no_other_w_pct && max_w_tag == 0 {
                flags |= CACHE_MAY_CLAMP_PW;
            }
            if inline_h_ok {
                flags |= CACHE_IGNORE_PH;
            }
            if inline_simple {
                flags |= STYLE_SIMPLE_BOX;
            }
            return flags;
        };
        let mut flags = 0u8;
        if inline_simple && bm.is_simple_box() {
            flags |= STYLE_SIMPLE_BOX;
            if inline_w_ok {
                flags |= CACHE_IGNORE_PW;
            } else if w_tag == 1 && no_other_w_pct && max_w_tag == 0 {
                flags |= CACHE_MAY_CLAMP_PW;
            }
            if inline_h_ok {
                flags |= CACHE_IGNORE_PH;
            }
            return flags;
        }
        if inline_w_ok {
            if bm.ignores_parent_width() {
                flags |= CACHE_IGNORE_PW;
            }
        } else if w_tag == 1
            && no_other_w_pct
            && (max_w_tag == 0
                || bm.overflow.as_deref().is_some_and(|ov| (ov.present & OV_MAX_W) != 0))
        {
            flags |= CACHE_MAY_CLAMP_PW;
        }
        if inline_h_ok && bm.ignores_parent_height() {
            flags |= CACHE_IGNORE_PH;
        }
        flags
    }

    /// Computes `(canon_parent_w, clamped_avail_w)` when `self` has `size.width = Percent(pct)` and
    /// `max_size.width = Length(max_w)` with no other parent-width-dependent fields, and `parent_w`
    /// already reaches `max_w`.
    ///
    /// Returns the smallest finite `canon_pw >= 0.0` satisfying `pct * canon_pw >= max_w` (rather
    /// than masking to `None`), so clamped queries never collide with `parent_size.width = None`
    /// (`NONE_BITS`) or with unclamped `parent_w < canon_pw`.
    #[inline]
    pub(crate) fn canonical_clamped_width(
        &self,
        parent_w: Option<f32>,
        inherent_auto_avail_w: Option<f32>,
    ) -> Option<(f32, Option<f32>)> {
        let (pct, max_w) = self.clamped_percent_width_cap()?;
        if let Some(min_w) = self.min_size().width.resolve_to_option(None)
            && (!min_w.is_finite() || min_w > max_w)
        {
            return None;
        }
        let pw = parent_w?;
        if !pw.is_finite() || pw < 0.0 {
            return None;
        }
        let resolved = pct * pw;
        if !resolved.is_finite() || resolved < max_w {
            return None;
        }
        let outer_cap = if self.box_sizing() == BoxSizing::ContentBox {
            let pad = self.padding();
            let border = self.border();
            let (pl, pr) = (pad.left.value(), pad.right.value());
            let (bl, br) = (border.left.value(), border.right.value());
            if pl < 0.0 || pr < 0.0 || bl < 0.0 || br < 0.0 {
                return None;
            }
            let pb_w = pl + pr + bl + br;
            let cap = max_w + pb_w;
            if !pb_w.is_finite() || !cap.is_finite() || !(resolved + pb_w).is_finite() {
                return None;
            }
            cap
        } else {
            max_w
        };
        let mut canon_pw = if pct == 1.0 {
            max_w
        } else {
            let mut c = max_w / pct;
            if pct * c < max_w {
                c = c.next_up();
            }
            if !c.is_finite() || c < 0.0 {
                return None;
            }
            let c_res = pct * c;
            if !c_res.is_finite() || c_res < max_w {
                return None;
            }
            c
        };
        if canon_pw == 0.0 {
            canon_pw = 0.0;
        }
        let clamped_aw =
            inherent_auto_avail_w.filter(|&aw| aw.is_finite() && aw >= outer_cap).map(|_| outer_cap);
        Some((canon_pw, clamped_aw))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn ignores_parent_height(&self) -> bool {
        let t = self.len_tags;
        let inline_ok =
            ((t >> 2) & 0b11) != 1 && ((t >> 6) & 0b11) != 1 && ((t >> 10) & 0b11) != 1;
        if !inline_ok {
            return false;
        }
        self.bm().is_none_or(BoxModelStyle::ignores_parent_height)
    }
}
