//! Compact node style representation (48 bytes inline vs 552 bytes for `taffy::Style`).
//!
//! Stores the hot Flexbox/Block/Core properties inline in 40 bytes (exact `f32` `size.width` /
//! `size.height` plus exact IEEE-754 `f16` `min_size`, `max_size`, `padding`, `gap`,
//! `flex_grow`, and `flex_shrink`) plus an 8-byte `Option<Rc<ColdStyle>>` shared across
//! clones (`El`, `Node`, and `LayoutStore`):
//! - `ColdStyle::BoxModel` (~120 B) holds common box-model and item-placement fields (`margin`,
//!   `inset`, `border`, exact-`f32` `padding` / `gap` / `flex_grow` / `flex_shrink`, `flex_basis`,
//!   `aspect_ratio`, non-named `grid_row` / `grid_column`, `position`, `contain`,
//!   `justify_items`, `justify_self`, `grid_auto_flow`).
//! - `ColdStyle::Full(Box<Style>)` handles CSS Grid container tracks/areas/names and exotic
//!   layout properties without inflating `size_of::<ColdStyle>()`.

#![forbid(unsafe_code)]

use std::rc::Rc;

use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AlignmentSafety,
    BlockContainerStyle, BlockItemStyle, BoxGenerationMode, BoxSizing, CompactLength, Contain,
    CoreStyle, Dimension, Direction, Display, FlexDirection, FlexWrap, FlexboxContainerStyle,
    FlexboxItemStyle, GridAutoFlow, GridContainerStyle, GridItemStyle, GridPlacement,
    GridTemplateComponent, JustifyContent, JustifyItems, JustifySelf, LengthPercentage,
    LengthPercentageAuto, OofItemStyle, Overflow, Position, RepetitionCount, Style, TextAlign,
    TrackSizingFunction,
};
use taffy::style_helpers::{TaffyAuto, TaffyZero, fr, length, line, minmax, repeat, span};

use cold::{BoxModelStyle, ColdStyle, ColdTier, CompactGridPlacement, pack_rect_lpa};
use half::{ONE_F16, pack_f16_bits_exact, pack_f16_exact, unpack_f16, unpack_f16_bits};

const IDX_SIZE_W: usize = 0;
const IDX_SIZE_H: usize = 1;
const F16_MIN_W: usize = 0;
const F16_MIN_H: usize = 1;
const F16_MAX_W: usize = 2;
const F16_MAX_H: usize = 3;
const F16_PAD_L: usize = 4;
const F16_PAD_R: usize = 5;
const F16_PAD_T: usize = 6;
const F16_PAD_B: usize = 7;
const F16_VAL_COUNT: usize = 8;

const MODE_DISPLAY_MASK: u8 = 0b0000_0111;
const MODE_POS_SHIFT: u8 = 3;
const MODE_POS_MASK: u8 = 0b0001_1000;
const MODE_GAP_W_PCT: u8 = 1 << 5;
const MODE_GAP_H_PCT: u8 = 1 << 6;
const MODE_BASIS_ZERO: u8 = 1 << 7;
const JUSTIFY_WHOLE_ROWS: u8 = 1 << 7;

const BASE_LEN_TAGS: u16 = 0b0000_1010_1010_1010;

#[inline(always)]
fn pack_raw_len(len: CompactLength) -> (u32, u8) {
    (len.value().to_bits(), len.tag() as u8)
}

#[inline(always)]
fn encode_dim_tag(raw_tag: u8) -> Option<u16> {
    match raw_tag as usize {
        CompactLength::LENGTH_TAG => Some(0),
        CompactLength::PERCENT_TAG => Some(1),
        CompactLength::AUTO_TAG => Some(2),
        CompactLength::MAX_CONTENT_TAG => Some(3),
        _ => None,
    }
}

#[inline(always)]
fn unpack_dim(bits: u32, code: u16) -> Dimension {
    match code & 0b11 {
        0 => Dimension::length(f32::from_bits(bits)),
        1 => Dimension::percent(f32::from_bits(bits)),
        2 => Dimension::auto(),
        _ => Dimension::max_content(),
    }
}

#[inline(always)]
fn unpack_lpa(bits: u32, code: u16) -> LengthPercentageAuto {
    match code & 0b11 {
        0 => LengthPercentageAuto::length(f32::from_bits(bits)),
        1 => LengthPercentageAuto::percent(f32::from_bits(bits)),
        _ => LengthPercentageAuto::auto(),
    }
}

#[inline(always)]
fn unpack_lp(bits: u32, is_pct: bool) -> LengthPercentage {
    let val = f32::from_bits(bits);
    if is_pct {
        LengthPercentage::percent(val)
    } else {
        LengthPercentage::length(val)
    }
}

#[inline(always)]
fn rect_is_zero_lpa(r: &Rect<LengthPercentageAuto>) -> bool {
    const ZERO: Rect<LengthPercentageAuto> = Rect {
        left: LengthPercentageAuto::ZERO,
        right: LengthPercentageAuto::ZERO,
        top: LengthPercentageAuto::ZERO,
        bottom: LengthPercentageAuto::ZERO,
    };
    *r == ZERO
}

#[inline(always)]
fn rect_is_zero_lp(r: &Rect<LengthPercentage>) -> bool {
    const ZERO: Rect<LengthPercentage> = Rect {
        left: LengthPercentage::ZERO,
        right: LengthPercentage::ZERO,
        top: LengthPercentage::ZERO,
        bottom: LengthPercentage::ZERO,
    };
    *r == ZERO
}

#[inline(always)]
fn rect_is_auto_lpa(r: &Rect<LengthPercentageAuto>) -> bool {
    const AUTO: Rect<LengthPercentageAuto> = Rect {
        left: LengthPercentageAuto::AUTO,
        right: LengthPercentageAuto::AUTO,
        top: LengthPercentageAuto::AUTO,
        bottom: LengthPercentageAuto::AUTO,
    };
    *r == AUTO
}

#[inline(always)]
fn has_grid_container_fields(s: &Style) -> bool {
    !s.grid_template_rows.is_empty()
        || !s.grid_template_columns.is_empty()
        || !s.grid_auto_rows.is_empty()
        || !s.grid_auto_columns.is_empty()
        || s.grid_template_areas.is_some()
        || !s.grid_template_column_names.is_empty()
        || !s.grid_template_row_names.is_empty()
}

#[inline(always)]
fn has_full_only_fields(s: &Style) -> bool {
    s.display == Display::Grid
        || s.box_sizing != BoxSizing::BorderBox
        || s.direction != Direction::Ltr
        || s.scrollbar_width != 0.0
        || s.text_align != TextAlign::Auto
        || s.item_is_table
        || s.item_is_replaced
        || s.item_is_compressible_replaced
        || has_grid_container_fields(s)
}

#[inline(always)]
fn has_cold_fields(s: &Style) -> bool {
    has_full_only_fields(s)
        || s.aspect_ratio.is_some()
        || !rect_is_zero_lpa(&s.margin)
        || !rect_is_auto_lpa(&s.inset)
        || !rect_is_zero_lp(&s.border)
        || s.contain != Contain::NONE
        || s.justify_items != AlignItems::NORMAL
        || s.justify_self.is_some()
        || s.grid_auto_flow != GridAutoFlow::Row
        || s.grid_row != Line { start: GridPlacement::Auto, end: GridPlacement::Auto }
        || s.grid_column != Line { start: GridPlacement::Auto, end: GridPlacement::Auto }
}

#[inline(always)]
const fn encode_display(d: Display) -> u8 {
    match d {
        Display::Flex => 0,
        Display::Block => 1,
        Display::Grid => 2,
        Display::FlowRoot => 3,
        Display::None => 4,
    }
}

#[inline(always)]
const fn decode_display(b: u8) -> Display {
    match b & MODE_DISPLAY_MASK {
        0 => Display::Flex,
        1 => Display::Block,
        2 => Display::Grid,
        3 => Display::FlowRoot,
        _ => Display::None,
    }
}

#[inline(always)]
const fn encode_position(p: Position) -> Option<u8> {
    match p {
        Position::Static => Some(0),
        Position::Relative => Some(1),
        Position::Absolute => Some(2),
        Position::Fixed | Position::Sticky => None,
    }
}

#[inline(always)]
fn decode_position(mode_flags: u8, extra: Option<&ColdStyle>) -> Position {
    match (mode_flags & MODE_POS_MASK) >> MODE_POS_SHIFT {
        0 => Position::Static,
        1 => Position::Relative,
        2 => Position::Absolute,
        _ => match extra {
            Some(ColdStyle::BoxModel(bm)) => bm.position,
            Some(ColdStyle::Full(s)) => s.position,
            None => Position::Static,
        },
    }
}

const ALIGN_SELF_NONE: u8 = 0xFF;

#[inline(always)]
const fn pack_align_items(a: AlignItems) -> u8 {
    ((a.safety as u8) << 4) | (a.keyword as u8)
}

#[inline(always)]
const fn unpack_align_items(b: u8) -> AlignItems {
    let safety = match (b >> 4) & 0b11 {
        0 => AlignmentSafety::Default,
        1 => AlignmentSafety::Unsafe,
        _ => AlignmentSafety::Safe,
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

#[inline(always)]
const fn pack_align_self(a: Option<AlignSelf>) -> u8 {
    match a {
        Some(v) => pack_align_items(v),
        None => ALIGN_SELF_NONE,
    }
}

#[inline(always)]
const fn unpack_align_self(b: u8) -> Option<AlignSelf> {
    if b == ALIGN_SELF_NONE {
        None
    } else {
        Some(unpack_align_items(b))
    }
}

#[inline(always)]
const fn pack_align_content(a: AlignContent) -> u8 {
    ((a.safety as u8) << 4) | (a.keyword as u8)
}

#[inline(always)]
const fn unpack_align_content(b: u8) -> AlignContent {
    let safety = match (b >> 4) & 0b11 {
        0 => AlignmentSafety::Default,
        1 => AlignmentSafety::Unsafe,
        _ => AlignmentSafety::Safe,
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

#[inline(always)]
const fn encode_overflow(o: Overflow) -> u8 {
    match o {
        Overflow::Visible => 0,
        Overflow::Clip => 1,
        Overflow::Hidden => 2,
        Overflow::Scroll => 3,
    }
}

#[inline(always)]
const fn decode_overflow(b: u8) -> Overflow {
    match b & 0b11 {
        0 => Overflow::Visible,
        1 => Overflow::Clip,
        2 => Overflow::Hidden,
        _ => Overflow::Scroll,
    }
}

#[inline(always)]
const fn encode_wrap(w: FlexWrap) -> Option<u8> {
    match w {
        FlexWrap::NoWrap => Some(0),
        FlexWrap::Wrap => Some(1),
        FlexWrap::WrapReverse => Some(2),
        // Another crate in the graph may unify `taffy/flexbox_balance`, adding
        // balanced wrap variants; spill them to `extra` via sentinel `0b11`.
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

#[inline(always)]
fn decode_wrap(box_flags: u8, extra: Option<&ColdStyle>) -> FlexWrap {
    match (box_flags >> 2) & 0b11 {
        0 => FlexWrap::NoWrap,
        1 => FlexWrap::Wrap,
        2 => FlexWrap::WrapReverse,
        _ => match extra {
            Some(ColdStyle::Full(s)) => s.flex_wrap,
            _ => FlexWrap::Wrap,
        },
    }
}

#[inline(always)]
const fn encode_dir(d: FlexDirection) -> u8 {
    match d {
        FlexDirection::Row => 0,
        FlexDirection::Column => 1,
        FlexDirection::RowReverse => 2,
        FlexDirection::ColumnReverse => 3,
    }
}

#[inline(always)]
const fn decode_dir(b: u8) -> FlexDirection {
    match b & 0b11 {
        0 => FlexDirection::Row,
        1 => FlexDirection::Column,
        2 => FlexDirection::RowReverse,
        _ => FlexDirection::ColumnReverse,
    }
}

#[inline(always)]
const fn pack_box_flags(dir: FlexDirection, wrap_code: u8, ox: Overflow, oy: Overflow) -> u8 {
    encode_dir(dir) | ((wrap_code & 0b11) << 2) | (encode_overflow(ox) << 4) | (encode_overflow(oy) << 6)
}

/// Compact representation of `taffy::Style` (48 bytes inline on 64-bit).
#[derive(Debug)]
pub struct CompactStyle {
    size_vals: [u32; 2],
    f16_vals: [u16; F16_VAL_COUNT],
    gap_w_f16: u16,
    gap_h_f16: u16,
    flex_grow_f16: u16,
    flex_shrink_f16: u16,
    /// Bits 0..12: 2-bit tags for `size.w/h`, `min_size.w/h`, `max_size.w/h`.
    /// Bits 12..16: 1-bit tags (`0 = Length`, `1 = Percent`) for `pad.l/r/t/b`.
    len_tags: u16,
    box_flags: u8,
    /// Bits 0..3: `Display`.
    /// Bits 3..5: `Position` (`Static`, `Relative`, `Absolute`, or `0b11` sentinel for cold).
    /// Bit 5: `gap.width` is `Percent`.
    /// Bit 6: `gap.height` is `Percent`.
    /// Bit 7: `flex_basis` is `Length(0.0)` (otherwise `Auto`).
    mode_flags: u8,
    align_items_u8: u8,
    align_self_u8: u8,
    justify_content_u8: u8,
    align_content_u8: u8,
    extra: Option<Rc<ColdStyle>>,
}

const _: () = assert!(core::mem::size_of::<CompactStyle>() <= 48);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<CompactStyle>() == 48);

impl Clone for CompactStyle {
    #[inline(always)]
    fn clone(&self) -> Self {
        if self.extra.is_none() {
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
        } else {
            self.clone_cold()
        }
    }
}

impl Default for CompactStyle {
    #[inline(always)]
    fn default() -> Self {
        Self {
            size_vals: [0; 2],
            f16_vals: [0; F16_VAL_COUNT],
            gap_w_f16: 0,
            gap_h_f16: 0,
            flex_grow_f16: 0,
            flex_shrink_f16: ONE_F16,
            len_tags: BASE_LEN_TAGS,
            box_flags: 0,
            mode_flags: encode_display(Display::Flex),
            align_items_u8: pack_align_items(AlignItems::NORMAL),
            align_self_u8: ALIGN_SELF_NONE,
            justify_content_u8: pack_align_content(JustifyContent::NORMAL),
            align_content_u8: pack_align_content(AlignContent::NORMAL),
            extra: None,
        }
    }
}

impl CompactStyle {
    /// Base element style used by Rune (`Display::Flex`, `Position::Relative`, `flex_shrink: 0.0`).
    #[inline(always)]
    pub const fn rune_base(dir: FlexDirection) -> Self {
        Self {
            size_vals: [0; 2],
            f16_vals: [0; F16_VAL_COUNT],
            gap_w_f16: 0,
            gap_h_f16: 0,
            flex_grow_f16: 0,
            flex_shrink_f16: 0,
            len_tags: BASE_LEN_TAGS,
            box_flags: encode_dir(dir),
            mode_flags: encode_display(Display::Flex) | (1 << MODE_POS_SHIFT),
            align_items_u8: pack_align_items(AlignItems::NORMAL),
            align_self_u8: ALIGN_SELF_NONE,
            justify_content_u8: pack_align_content(JustifyContent::NORMAL),
            align_content_u8: pack_align_content(AlignContent::NORMAL),
            extra: None,
        }
    }

    #[inline(always)]
    fn is_full(&self) -> bool {
        matches!(self.extra.as_deref(), Some(ColdStyle::Full(_)))
    }

    #[inline(always)]
    fn full_style(&self) -> Option<&Style> {
        match self.extra.as_deref() {
            Some(ColdStyle::Full(s)) => Some(s),
            _ => None,
        }
    }

    #[inline(always)]
    fn has_cold_padding(&self) -> bool {
        matches!(self.extra.as_deref(), Some(ColdStyle::BoxModel(bm)) if bm.has_padding())
    }

    #[inline(always)]
    fn inline_pad_raw(&self) -> ([u32; 4], u8) {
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

    #[inline(always)]
    fn sync_pad_from_box_model(&mut self, pad_sync: Option<([u16; 4], u8)>, cold_pad_active: bool) {
        if let Some((f16s, pct_mask)) = pad_sync {
            self.f16_vals[F16_PAD_L..=F16_PAD_B].copy_from_slice(&f16s);
            self.len_tags = (self.len_tags & 0x0FFF) | ((pct_mask as u16) << 12);
        } else if cold_pad_active {
            self.f16_vals[F16_PAD_L..=F16_PAD_B].fill(0);
            self.len_tags &= 0x0FFF;
        }
    }

    /// Returns `[left, top, right, bottom]` padding in px when `self` uses `Length` padding
    /// (inline or `BoxModel`, with no `Full` style override and no `Percent` padding sides).
    #[inline(always)]
    pub(crate) fn inline_length_padding(&self) -> Option<[f32; 4]> {
        match self.extra.as_deref() {
            Some(ColdStyle::Full(_)) => None,
            Some(ColdStyle::BoxModel(bm)) if bm.has_padding() => bm.length_padding(),
            _ if (self.len_tags >> 12) == 0 => Some([
                unpack_f16(self.f16_vals[F16_PAD_L]),
                unpack_f16(self.f16_vals[F16_PAD_T]),
                unpack_f16(self.f16_vals[F16_PAD_R]),
                unpack_f16(self.f16_vals[F16_PAD_B]),
            ]),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn clone_cold(&self) -> Self {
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
            extra: self.extra.clone(),
        }
    }

    #[inline(always)]
    fn apply_inline_resume(&mut self, r: cold::InlineResume) {
        self.gap_w_f16 = r.gap_w_f16;
        self.gap_h_f16 = r.gap_h_f16;
        self.flex_grow_f16 = r.flex_grow_f16;
        self.flex_shrink_f16 = r.flex_shrink_f16;
        self.mode_flags = (self.mode_flags & MODE_DISPLAY_MASK) | r.mode_non_display;
    }

    /// Mutates a non-`Full` style in the compact `BoxModelStyle` cold tier using copy-on-write
    /// (`Rc::make_mut`), collapsing back to inline (`extra = None`) if all cold properties
    /// return to their inline-representable values.
    #[cold]
    #[inline(never)]
    fn modify_box_model(&mut self, f: impl FnOnce(&mut BoxModelStyle)) {
        debug_assert!(!self.is_full());
        if let Some(rc) = &mut self.extra {
            let (pad_sync, cold_pad_active, outcome) = {
                let ColdStyle::BoxModel(bm) = Rc::make_mut(rc) else {
                    unreachable!("caller checked !self.is_full()");
                };
                f(bm);
                let pad_sync = bm.try_pack_padding_inline();
                let cold_pad_active = bm.has_padding();
                let outcome = match bm.can_pack_inline() {
                    Some(resume) => Ok(resume),
                    None => Err(encode_position(bm.position).unwrap_or(0b11)),
                };
                (pad_sync, cold_pad_active, outcome)
            };
            self.sync_pad_from_box_model(pad_sync, cold_pad_active);
            match outcome {
                Ok(resume) => {
                    self.apply_inline_resume(resume);
                    self.extra = None;
                }
                Err(pos_code) => {
                    self.mode_flags =
                        (self.mode_flags & !MODE_POS_MASK) | (pos_code << MODE_POS_SHIFT);
                }
            }
        } else {
            let mut bm = BoxModelStyle::from_inline(self);
            f(&mut bm);
            let pad_sync = bm.try_pack_padding_inline();
            let cold_pad_active = bm.has_padding();
            self.sync_pad_from_box_model(pad_sync, cold_pad_active);
            if let Some(resume) = bm.can_pack_inline() {
                self.apply_inline_resume(resume);
                return;
            }
            let pos_code = encode_position(bm.position).unwrap_or(0b11);
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (pos_code << MODE_POS_SHIFT);
            self.extra = Some(Rc::new(ColdStyle::BoxModel(bm)));
        }
    }

    #[cold]
    #[inline(never)]
    pub fn modify_cold(&mut self, f: impl FnOnce(&mut Style)) {
        let whole = self.whole_rows();
        if let Some(rc) = &mut self.extra
            && matches!(rc.as_ref(), ColdStyle::Full(_))
        {
            let (mut next, tier) = {
                let ColdStyle::Full(b) = Rc::make_mut(rc) else {
                    unreachable!();
                };
                f(b);
                if b.display == Display::Grid {
                    crate::register_css_grid_layout();
                }
                Self::pack_inline(b)
            };
            if whole {
                next.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
            }
            match tier {
                ColdTier::Full => {
                    // Reuse the uniquely owned `Rc<ColdStyle::Full(Box<Style>)>` in place.
                    next.extra = self.extra.take();
                }
                ColdTier::BoxModel(bm) => {
                    next.extra = Some(Rc::new(ColdStyle::BoxModel(bm)));
                }
                ColdTier::Inline => {}
            }
            *self = next;
            return;
        }
        let mut s = self.to_style();
        f(&mut s);
        let mut next = Self::from_style(s);
        if whole {
            next.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
        }
        *self = next;
    }

    #[inline(always)]
    pub fn display(&self) -> Display {
        decode_display(self.mode_flags)
    }

    #[inline(always)]
    pub const fn is_hidden(&self) -> bool {
        (self.mode_flags & MODE_DISPLAY_MASK) == encode_display(Display::None)
    }

    #[inline(always)]
    pub fn position(&self) -> Position {
        decode_position(self.mode_flags, self.extra.as_deref())
    }

    #[inline(always)]
    pub fn flex_direction(&self) -> FlexDirection {
        decode_dir(self.box_flags)
    }

    #[inline(always)]
    pub fn flex_wrap(&self) -> FlexWrap {
        decode_wrap(self.box_flags, self.extra.as_deref())
    }

    #[inline(always)]
    pub fn size(&self) -> Size<Dimension> {
        CoreStyle::size(self)
    }

    #[inline(always)]
    pub fn min_size(&self) -> Size<LengthPercentageAuto> {
        CoreStyle::min_size(self)
    }

    #[inline(always)]
    pub fn max_size(&self) -> Size<LengthPercentageAuto> {
        CoreStyle::max_size(self)
    }

    #[inline(always)]
    pub fn padding(&self) -> Rect<LengthPercentage> {
        CoreStyle::padding(self)
    }

    #[inline(always)]
    pub fn inset(&self) -> Rect<LengthPercentageAuto> {
        CoreStyle::inset(self)
    }

    #[inline(always)]
    pub fn gap(&self) -> Size<LengthPercentage> {
        FlexboxContainerStyle::gap(self)
    }

    #[inline(always)]
    pub fn flex_grow(&self) -> f32 {
        FlexboxItemStyle::flex_grow(self)
    }

    #[inline(always)]
    pub fn flex_shrink(&self) -> f32 {
        FlexboxItemStyle::flex_shrink(self)
    }

    #[inline(always)]
    pub fn flex_basis(&self) -> Dimension {
        FlexboxItemStyle::flex_basis(self)
    }

    #[inline(always)]
    pub fn aspect_ratio(&self) -> Option<f32> {
        CoreStyle::aspect_ratio(self)
    }

    #[inline(always)]
    pub fn contain(&self) -> Contain {
        CoreStyle::contain(self)
    }

    #[inline(always)]
    pub fn align_self(&self) -> Option<AlignSelf> {
        unpack_align_self(self.align_self_u8)
    }

    #[inline(always)]
    pub fn align_content(&self) -> AlignContent {
        unpack_align_content(self.align_content_u8)
    }

    #[inline(always)]
    pub fn justify_items(&self) -> JustifyItems {
        GridContainerStyle::justify_items(self)
    }

    #[inline(always)]
    pub fn justify_self(&self) -> Option<JustifySelf> {
        GridItemStyle::justify_self(self)
    }

    #[inline(always)]
    pub fn grid_auto_flow(&self) -> GridAutoFlow {
        GridContainerStyle::grid_auto_flow(self)
    }

    #[inline(always)]
    pub const fn whole_rows(&self) -> bool {
        (self.justify_content_u8 & JUSTIFY_WHOLE_ROWS) != 0
    }

    #[inline(always)]
    pub const fn whole_rows_column(&self) -> bool {
        self.whole_rows()
            && matches!(decode_display(self.mode_flags), Display::Flex)
            && matches!(decode_dir(self.box_flags), FlexDirection::Column)
            && ((self.box_flags >> 2) & 0b11) == 0
    }

    /// Whether this node's layout computation is independent of `inputs.parent_size.width`
    /// (no aspect ratio, no percentage horizontal `size`/`min_size`/`max_size`, and no
    /// percentage `padding`, `border`, or `margin` on any side).
    #[inline(always)]
    pub(crate) fn ignores_parent_width(&self) -> bool {
        let t = self.len_tags;
        let inline_ok = (t & 0b11) != 1
            && ((t >> 4) & 0b11) != 1
            && ((t >> 8) & 0b11) != 1
            && (t & 0xF000) == 0;
        match self.extra.as_deref() {
            None => inline_ok,
            Some(cold) => cold.ignores_parent_width(inline_ok),
        }
    }

    /// Whether this node's layout computation is independent of `inputs.parent_size.height`
    /// (no aspect ratio and no percentage vertical `size`/`min_size`/`max_size`).
    #[inline(always)]
    pub(crate) fn ignores_parent_height(&self) -> bool {
        let t = self.len_tags;
        let inline_ok =
            ((t >> 2) & 0b11) != 1 && ((t >> 6) & 0b11) != 1 && ((t >> 10) & 0b11) != 1;
        match self.extra.as_deref() {
            None => inline_ok,
            Some(cold) => cold.ignores_parent_height(inline_ok),
        }
    }
}

mod cold;
mod convert;
mod half;
mod setters;
#[cfg(test)]
mod tests;
mod traits;
