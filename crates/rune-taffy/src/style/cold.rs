//! Two-tier cold style storage ([`ColdStyle`]) shared behind `Rc` on [`CompactStyle`].
//!
//! - [`ColdStyle::BoxModel`] (~120 B inline payload) covers common box-model and item-placement
//!   properties (`margin`, `inset`, `border`, exact-`f32` `padding` / `gap` / `flex_grow` /
//!   `flex_shrink`, `flex_basis`, `aspect_ratio`, non-named `grid_row` / `grid_column`,
//!   `position`, `contain`, `justify_items`, `justify_self`, `grid_auto_flow`) without
//!   allocating a 552-byte `taffy::Style`.
//! - [`ColdStyle::Full`] boxes `taffy::Style` behind `Box<Style>` so `size_of::<ColdStyle>()`
//!   stays bounded by the compact `BoxModelStyle` variant rather than the full 552-byte `Style`.

#![forbid(unsafe_code)]

use super::*;

const BM_MARGIN_SHIFT: u32 = 0;
const BM_INSET_SHIFT: u32 = 8;
const BM_BORDER_SHIFT: u32 = 16;
const BM_GAP_W_BIT: u32 = 1 << 20;
const BM_GAP_H_BIT: u32 = 1 << 21;
const BM_BASIS_SHIFT: u32 = 22;
const BM_PAD_SHIFT: u32 = 24;
const BM_PAD_ACTIVE: u32 = 1 << 28;

const BM_INSET_ALL_AUTO: u32 = 0xAA << BM_INSET_SHIFT;
const BM_BASIS_AUTO: u32 = 2 << BM_BASIS_SHIFT;

pub(super) const AUTO_COMPACT_LINE: Line<CompactGridPlacement> = Line {
    start: CompactGridPlacement::Auto,
    end: CompactGridPlacement::Auto,
};

/// Compact 4-byte non-named CSS Grid placement (`Auto`, `Line(i16)`, or `Span(u16)`).
/// Named grid lines/spans spill to [`ColdStyle::Full`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum CompactGridPlacement {
    #[default]
    Auto,
    Line(i16),
    Span(u16),
}

impl CompactGridPlacement {
    #[inline(always)]
    pub(super) fn from_taffy(p: &GridPlacement<<Style as CoreStyle>::CustomIdent>) -> Option<Self> {
        match p {
            GridPlacement::Auto => Some(Self::Auto),
            GridPlacement::Line(gl) => Some(Self::Line(gl.as_i16())),
            GridPlacement::Span(n) => Some(Self::Span(*n)),
            GridPlacement::NamedLine(_, _) | GridPlacement::NamedSpan(_, _) => None,
        }
    }

    #[inline(always)]
    pub(super) fn to_taffy(self) -> GridPlacement<<Style as CoreStyle>::CustomIdent> {
        match self {
            Self::Auto => GridPlacement::Auto,
            Self::Line(idx) => line(idx),
            Self::Span(n) => span(n),
        }
    }
}

#[inline(always)]
pub(super) fn pack_rect_lpa(r: &Rect<LengthPercentageAuto>) -> Option<([u32; 4], u8)> {
    let sides = [
        r.left.into_raw(),
        r.right.into_raw(),
        r.top.into_raw(),
        r.bottom.into_raw(),
    ];
    let mut vals = [0u32; 4];
    let mut tags = 0u8;
    for (i, raw) in sides.into_iter().enumerate() {
        let (v, t) = pack_raw_len(raw);
        let code = match t as usize {
            CompactLength::LENGTH_TAG => 0u8,
            CompactLength::PERCENT_TAG => 1u8,
            CompactLength::AUTO_TAG => 2u8,
            _ => return None,
        };
        vals[i] = if code == 2 { 0 } else { v };
        tags |= code << (i * 2);
    }
    Some((vals, tags))
}

#[inline(always)]
fn pack_rect_lp(r: &Rect<LengthPercentage>) -> Option<([u32; 4], u8)> {
    let sides = [
        r.left.into_raw(),
        r.right.into_raw(),
        r.top.into_raw(),
        r.bottom.into_raw(),
    ];
    let mut vals = [0u32; 4];
    let mut tags = 0u8;
    for (i, raw) in sides.into_iter().enumerate() {
        let (v, t) = pack_raw_len(raw);
        match t as usize {
            CompactLength::LENGTH_TAG => {}
            CompactLength::PERCENT_TAG => tags |= 1 << i,
            _ => return None,
        }
        vals[i] = v;
    }
    Some((vals, tags))
}

/// Inline fields restored on [`CompactStyle`] when a [`BoxModelStyle`] collapses back to inline.
pub(super) struct InlineResume {
    pub(super) gap_w_f16: u16,
    pub(super) gap_h_f16: u16,
    pub(super) flex_grow_f16: u16,
    pub(super) flex_shrink_f16: u16,
    pub(super) mode_non_display: u8,
}

/// Compact box-model and placement cold tier (~120 bytes) for styles that outgrow the 48-byte
/// inline struct without needing CSS Grid tracks or exotic layout keywords.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BoxModelStyle {
    /// `[left, right, top, bottom]` raw `f32` bits for `margin`.
    pub(super) margin_vals: [u32; 4],
    /// `[left, right, top, bottom]` raw `f32` bits for `inset`.
    pub(super) inset_vals: [u32; 4],
    /// `[left, right, top, bottom]` raw `f32` bits for `border`.
    pub(super) border_vals: [u32; 4],
    /// `[left, right, top, bottom]` raw `f32` bits for `padding` (active iff `BM_PAD_ACTIVE`).
    pub(super) padding_vals: [u32; 4],
    /// `[width, height]` raw `f32` bits for `gap`.
    pub(super) gap_vals: [u32; 2],
    /// Raw `f32` bits for `flex_basis` (0 for `Auto` / `MaxContent`).
    pub(super) flex_basis_val: u32,
    pub(super) flex_grow: f32,
    pub(super) flex_shrink: f32,
    pub(super) aspect_ratio: Option<f32>,
    /// Packed unit tags:
    /// - bits 0..8: `margin` L/R/T/B (2 bits each: `0=Len, 1=Pct, 2=Auto`)
    /// - bits 8..16: `inset` L/R/T/B (2 bits each: `0=Len, 1=Pct, 2=Auto`)
    /// - bits 16..20: `border` L/R/T/B (1 bit each: `0=Len, 1=Pct`)
    /// - bits 20..22: `gap` W/H (1 bit each: `0=Len, 1=Pct`)
    /// - bits 22..24: `flex_basis` (2 bits: `0=Len, 1=Pct, 2=Auto, 3=MaxContent`)
    /// - bits 24..28: `padding` L/R/T/B (1 bit each: `0=Len, 1=Pct`)
    /// - bit 28: `padding_vals` is active (otherwise padding lives inline in `CompactStyle::f16_vals`)
    pub(super) tags: u32,
    pub(super) grid_row: Line<CompactGridPlacement>,
    pub(super) grid_column: Line<CompactGridPlacement>,
    pub(super) position: Position,
    pub(super) contain: Contain,
    pub(super) justify_items_u8: u8,
    pub(super) justify_self_u8: u8,
    pub(super) grid_auto_flow: GridAutoFlow,
}

impl BoxModelStyle {
    #[inline]
    pub(super) fn from_inline(cs: &CompactStyle) -> Self {
        let gap_w_bits = unpack_f16_bits(cs.gap_w_f16);
        let gap_h_bits = unpack_f16_bits(cs.gap_h_f16);
        let mut tags = BM_INSET_ALL_AUTO;
        if (cs.mode_flags & MODE_GAP_W_PCT) != 0 {
            tags |= BM_GAP_W_BIT;
        }
        if (cs.mode_flags & MODE_GAP_H_PCT) != 0 {
            tags |= BM_GAP_H_BIT;
        }
        if (cs.mode_flags & MODE_BASIS_ZERO) == 0 {
            tags |= BM_BASIS_AUTO;
        }
        Self {
            margin_vals: [0; 4],
            inset_vals: [0; 4],
            border_vals: [0; 4],
            padding_vals: [0; 4],
            gap_vals: [gap_w_bits, gap_h_bits],
            flex_basis_val: 0,
            flex_grow: unpack_f16(cs.flex_grow_f16),
            flex_shrink: unpack_f16(cs.flex_shrink_f16),
            aspect_ratio: None,
            tags,
            grid_row: AUTO_COMPACT_LINE,
            grid_column: AUTO_COMPACT_LINE,
            position: decode_position(cs.mode_flags, None),
            contain: Contain::NONE,
            justify_items_u8: pack_align_items(AlignItems::NORMAL),
            justify_self_u8: ALIGN_SELF_NONE,
            grid_auto_flow: GridAutoFlow::Row,
        }
    }

    pub(super) fn from_style(s: &Style, pad_in_cold: bool) -> Option<Self> {
        let (margin_vals, margin_tags) = pack_rect_lpa(&s.margin)?;
        let (inset_vals, inset_tags) = pack_rect_lpa(&s.inset)?;
        let (border_vals, border_tags) = pack_rect_lp(&s.border)?;
        let (padding_vals, pad_tag_bits) = if pad_in_cold {
            let (vals, pad_tags) = pack_rect_lp(&s.padding)?;
            (vals, ((pad_tags as u32) << BM_PAD_SHIFT) | BM_PAD_ACTIVE)
        } else {
            ([0; 4], 0)
        };

        let (gw_bits, gw_tag) = pack_raw_len(s.gap.width.into_raw());
        let (gh_bits, gh_tag) = pack_raw_len(s.gap.height.into_raw());
        let mut tags = (margin_tags as u32)
            | ((inset_tags as u32) << BM_INSET_SHIFT)
            | ((border_tags as u32) << BM_BORDER_SHIFT)
            | pad_tag_bits;
        match gw_tag as usize {
            CompactLength::LENGTH_TAG => {}
            CompactLength::PERCENT_TAG => tags |= BM_GAP_W_BIT,
            _ => return None,
        }
        match gh_tag as usize {
            CompactLength::LENGTH_TAG => {}
            CompactLength::PERCENT_TAG => tags |= BM_GAP_H_BIT,
            _ => return None,
        }

        let (basis_bits, basis_tag) = pack_raw_len(s.flex_basis.into_raw());
        let basis_code = encode_dim_tag(basis_tag)?;
        tags |= (basis_code as u32) << BM_BASIS_SHIFT;
        let flex_basis_val = if basis_code >= 2 { 0 } else { basis_bits };

        let grid_row = Line {
            start: CompactGridPlacement::from_taffy(&s.grid_row.start)?,
            end: CompactGridPlacement::from_taffy(&s.grid_row.end)?,
        };
        let grid_column = Line {
            start: CompactGridPlacement::from_taffy(&s.grid_column.start)?,
            end: CompactGridPlacement::from_taffy(&s.grid_column.end)?,
        };

        Some(Self {
            margin_vals,
            inset_vals,
            border_vals,
            padding_vals,
            gap_vals: [gw_bits, gh_bits],
            flex_basis_val,
            flex_grow: s.flex_grow,
            flex_shrink: s.flex_shrink,
            aspect_ratio: s.aspect_ratio,
            tags,
            grid_row,
            grid_column,
            position: s.position,
            contain: s.contain,
            justify_items_u8: pack_align_items(s.justify_items),
            justify_self_u8: pack_align_self(s.justify_self),
            grid_auto_flow: s.grid_auto_flow,
        })
    }

    #[inline(always)]
    pub(super) fn margin(&self) -> Rect<LengthPercentageAuto> {
        let t = self.tags >> BM_MARGIN_SHIFT;
        Rect {
            left: unpack_lpa(self.margin_vals[0], (t & 0b11) as u16),
            right: unpack_lpa(self.margin_vals[1], ((t >> 2) & 0b11) as u16),
            top: unpack_lpa(self.margin_vals[2], ((t >> 4) & 0b11) as u16),
            bottom: unpack_lpa(self.margin_vals[3], ((t >> 6) & 0b11) as u16),
        }
    }

    #[inline(always)]
    pub(super) fn inset(&self) -> Rect<LengthPercentageAuto> {
        let t = self.tags >> BM_INSET_SHIFT;
        Rect {
            left: unpack_lpa(self.inset_vals[0], (t & 0b11) as u16),
            right: unpack_lpa(self.inset_vals[1], ((t >> 2) & 0b11) as u16),
            top: unpack_lpa(self.inset_vals[2], ((t >> 4) & 0b11) as u16),
            bottom: unpack_lpa(self.inset_vals[3], ((t >> 6) & 0b11) as u16),
        }
    }

    #[inline(always)]
    pub(super) fn border(&self) -> Rect<LengthPercentage> {
        let t = self.tags >> BM_BORDER_SHIFT;
        Rect {
            left: unpack_lp(self.border_vals[0], (t & 1) != 0),
            right: unpack_lp(self.border_vals[1], (t & (1 << 1)) != 0),
            top: unpack_lp(self.border_vals[2], (t & (1 << 2)) != 0),
            bottom: unpack_lp(self.border_vals[3], (t & (1 << 3)) != 0),
        }
    }

    #[inline(always)]
    pub(super) const fn has_padding(&self) -> bool {
        (self.tags & BM_PAD_ACTIVE) != 0
    }

    #[inline(always)]
    pub(super) fn padding(&self) -> Rect<LengthPercentage> {
        let t = self.tags >> BM_PAD_SHIFT;
        Rect {
            left: unpack_lp(self.padding_vals[0], (t & 1) != 0),
            right: unpack_lp(self.padding_vals[1], (t & (1 << 1)) != 0),
            top: unpack_lp(self.padding_vals[2], (t & (1 << 2)) != 0),
            bottom: unpack_lp(self.padding_vals[3], (t & (1 << 3)) != 0),
        }
    }

    /// Returns `[left, top, right, bottom]` in px when active cold padding has no `Percent` sides.
    #[inline(always)]
    pub(super) fn length_padding(&self) -> Option<[f32; 4]> {
        if ((self.tags >> BM_PAD_SHIFT) & 0xF) == 0 {
            Some([
                f32::from_bits(self.padding_vals[0]),
                f32::from_bits(self.padding_vals[2]),
                f32::from_bits(self.padding_vals[1]),
                f32::from_bits(self.padding_vals[3]),
            ])
        } else {
            None
        }
    }

    #[inline(always)]
    pub(super) fn ensure_padding(&mut self, (vals, pct_mask): ([u32; 4], u8)) {
        if !self.has_padding() {
            self.padding_vals = vals;
            self.tags = (self.tags & !(0xF << BM_PAD_SHIFT))
                | (((pct_mask & 0xF) as u32) << BM_PAD_SHIFT)
                | BM_PAD_ACTIVE;
        }
    }

    #[inline(always)]
    pub(super) fn set_padding_side(&mut self, side_idx: usize, p: f32) {
        self.padding_vals[side_idx] = p.to_bits();
        self.tags &= !(1 << (BM_PAD_SHIFT + side_idx as u32));
        self.tags |= BM_PAD_ACTIVE;
    }

    #[inline(always)]
    pub(super) fn set_padding_all_lengths(&mut self, p: f32) {
        self.padding_vals = [p.to_bits(); 4];
        self.tags = (self.tags & !(0xF << BM_PAD_SHIFT)) | BM_PAD_ACTIVE;
    }

    /// If active cold padding fits bit-exactly in IEEE `f16`, clears cold padding and returns
    /// `([L, R, T, B] f16 bits, 4-bit percent mask)` to restore inline on [`CompactStyle`].
    #[inline]
    pub(super) fn try_pack_padding_inline(&mut self) -> Option<([u16; 4], u8)> {
        if !self.has_padding() {
            return None;
        }
        let l = pack_f16_bits_exact(self.padding_vals[0])?;
        let r = pack_f16_bits_exact(self.padding_vals[1])?;
        let t = pack_f16_bits_exact(self.padding_vals[2])?;
        let b = pack_f16_bits_exact(self.padding_vals[3])?;
        let pct_mask = ((self.tags >> BM_PAD_SHIFT) & 0xF) as u8;
        self.padding_vals = [0; 4];
        self.tags &= !((0xF << BM_PAD_SHIFT) | BM_PAD_ACTIVE);
        Some(([l, r, t, b], pct_mask))
    }

    #[inline(always)]
    pub(super) fn gap(&self) -> Size<LengthPercentage> {
        Size {
            width: unpack_lp(self.gap_vals[0], (self.tags & BM_GAP_W_BIT) != 0),
            height: unpack_lp(self.gap_vals[1], (self.tags & BM_GAP_H_BIT) != 0),
        }
    }

    #[inline(always)]
    pub(super) fn flex_basis(&self) -> Dimension {
        unpack_dim(self.flex_basis_val, ((self.tags >> BM_BASIS_SHIFT) & 0b11) as u16)
    }

    #[inline(always)]
    pub(super) fn grid_row(&self) -> Line<GridPlacement<<Style as CoreStyle>::CustomIdent>> {
        Line {
            start: self.grid_row.start.to_taffy(),
            end: self.grid_row.end.to_taffy(),
        }
    }

    #[inline(always)]
    pub(super) fn grid_column(&self) -> Line<GridPlacement<<Style as CoreStyle>::CustomIdent>> {
        Line {
            start: self.grid_column.start.to_taffy(),
            end: self.grid_column.end.to_taffy(),
        }
    }

    #[inline(always)]
    pub(super) fn set_margin_side(&mut self, side_idx: usize, m: f32) {
        self.margin_vals[side_idx] = m.to_bits();
        let shift = BM_MARGIN_SHIFT + (side_idx as u32) * 2;
        self.tags &= !(0b11 << shift);
    }

    #[inline(always)]
    pub(super) fn set_inset_raw(&mut self, vals: [u32; 4], tag_byte: u8) {
        self.inset_vals = vals;
        self.tags = (self.tags & !(0xFF << BM_INSET_SHIFT)) | ((tag_byte as u32) << BM_INSET_SHIFT);
    }

    #[inline(always)]
    pub(super) fn set_border_lengths(&mut self, [left, right, top, bottom]: [f32; 4]) {
        self.border_vals = [left.to_bits(), right.to_bits(), top.to_bits(), bottom.to_bits()];
        self.tags &= !(0xF << BM_BORDER_SHIFT);
    }

    #[inline(always)]
    pub(super) fn set_gap_lengths(&mut self, width: f32, height: f32) {
        self.gap_vals = [width.to_bits(), height.to_bits()];
        self.tags &= !(BM_GAP_W_BIT | BM_GAP_H_BIT);
    }

    #[inline(always)]
    pub(super) fn set_flex_basis_raw(&mut self, bits: u32, code: u16) {
        self.flex_basis_val = if code >= 2 { 0 } else { bits };
        self.tags = (self.tags & !(0b11 << BM_BASIS_SHIFT)) | (((code & 0b11) as u32) << BM_BASIS_SHIFT);
    }

    #[inline(always)]
    const fn has_percent_margin(&self) -> bool {
        let m = self.tags >> BM_MARGIN_SHIFT;
        (m & 0b11) == 1
            || ((m >> 2) & 0b11) == 1
            || ((m >> 4) & 0b11) == 1
            || ((m >> 6) & 0b11) == 1
    }

    #[inline(always)]
    pub(super) const fn ignores_parent_width(&self) -> bool {
        self.aspect_ratio.is_none()
            && ((self.tags >> BM_BORDER_SHIFT) & 0xF) == 0
            && ((self.tags >> BM_PAD_SHIFT) & 0xF) == 0
            && !self.has_percent_margin()
    }

    #[inline(always)]
    pub(super) const fn ignores_parent_height(&self) -> bool {
        self.aspect_ratio.is_none()
    }

    /// Returns the packed inline fields iff every property in `self` fits back inside
    /// [`CompactStyle`]'s 48-byte inline struct with zero loss of precision.
    #[inline]
    pub(super) fn can_pack_inline(&self) -> Option<InlineResume> {
        if self.has_padding()
            || self.margin_vals != [0; 4]
            || (self.tags & 0xFF) != 0
            || self.inset_vals != [0; 4]
            || ((self.tags >> BM_INSET_SHIFT) & 0xFF) != 0xAA
            || self.border_vals != [0; 4]
            || ((self.tags >> BM_BORDER_SHIFT) & 0xF) != 0
            || self.aspect_ratio.is_some()
            || self.contain != Contain::NONE
            || self.justify_items_u8 != pack_align_items(AlignItems::NORMAL)
            || self.justify_self_u8 != ALIGN_SELF_NONE
            || self.grid_auto_flow != GridAutoFlow::Row
            || self.grid_row != AUTO_COMPACT_LINE
            || self.grid_column != AUTO_COMPACT_LINE
        {
            return None;
        }
        let pos_code = encode_position(self.position)?;
        let gap_w_f16 = pack_f16_bits_exact(self.gap_vals[0])?;
        let gap_h_f16 = pack_f16_bits_exact(self.gap_vals[1])?;
        let flex_grow_f16 = pack_f16_exact(self.flex_grow)?;
        let flex_shrink_f16 = pack_f16_exact(self.flex_shrink)?;
        let basis_code = (self.tags >> BM_BASIS_SHIFT) & 0b11;
        let basis_zero = match basis_code {
            2 => false,
            0 if self.flex_basis_val == 0 => true,
            _ => return None,
        };
        let mut mode_non_display = pos_code << MODE_POS_SHIFT;
        if (self.tags & BM_GAP_W_BIT) != 0 {
            mode_non_display |= MODE_GAP_W_PCT;
        }
        if (self.tags & BM_GAP_H_BIT) != 0 {
            mode_non_display |= MODE_GAP_H_PCT;
        }
        if basis_zero {
            mode_non_display |= MODE_BASIS_ZERO;
        }
        Some(InlineResume {
            gap_w_f16,
            gap_h_f16,
            flex_grow_f16,
            flex_shrink_f16,
            mode_non_display,
        })
    }
}

/// Two-tier cold style payload shared via `Rc<ColdStyle>` on [`CompactStyle`].
///
/// `Full` boxes `taffy::Style` so `BoxModel` allocations stay ~120–128 bytes instead of
/// inheriting `taffy::Style`'s 552-byte size.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ColdStyle {
    BoxModel(BoxModelStyle),
    Full(Box<Style>),
}

const _: () = assert!(core::mem::size_of::<BoxModelStyle>() <= 128);
const _: () = assert!(core::mem::size_of::<ColdStyle>() <= 160);

#[inline(always)]
fn raw_uses_percentage(raw: CompactLength) -> bool {
    (raw.tag() & CompactLength::PERCENTAGE_BIT) != 0
}

#[inline(always)]
fn rect_lp_uses_percentage(r: &Rect<LengthPercentage>) -> bool {
    raw_uses_percentage(r.left.into_raw())
        || raw_uses_percentage(r.right.into_raw())
        || raw_uses_percentage(r.top.into_raw())
        || raw_uses_percentage(r.bottom.into_raw())
}

#[inline(always)]
fn rect_lpa_uses_percentage(r: &Rect<LengthPercentageAuto>) -> bool {
    raw_uses_percentage(r.left.into_raw())
        || raw_uses_percentage(r.right.into_raw())
        || raw_uses_percentage(r.top.into_raw())
        || raw_uses_percentage(r.bottom.into_raw())
}

impl ColdStyle {
    #[inline(always)]
    pub(super) fn ignores_parent_width(&self, inline_ok: bool) -> bool {
        match self {
            Self::BoxModel(bm) => inline_ok && bm.ignores_parent_width(),
            Self::Full(s) => {
                s.aspect_ratio.is_none()
                    && !raw_uses_percentage(s.size.width.into_raw())
                    && !raw_uses_percentage(s.min_size.width.into_raw())
                    && !raw_uses_percentage(s.max_size.width.into_raw())
                    && !rect_lp_uses_percentage(&s.padding)
                    && !rect_lp_uses_percentage(&s.border)
                    && !rect_lpa_uses_percentage(&s.margin)
            }
        }
    }

    #[inline(always)]
    pub(super) fn ignores_parent_height(&self, inline_ok: bool) -> bool {
        match self {
            Self::BoxModel(bm) => inline_ok && bm.ignores_parent_height(),
            Self::Full(s) => {
                s.aspect_ratio.is_none()
                    && !raw_uses_percentage(s.size.height.into_raw())
                    && !raw_uses_percentage(s.min_size.height.into_raw())
                    && !raw_uses_percentage(s.max_size.height.into_raw())
            }
        }
    }

    /// Heap bytes owned by one `Rc<ColdStyle>` allocation (including the `Rc` strong/weak
    /// counters and any nested `Box<Style>` / CSS Grid track vectors).
    pub(super) fn heap_bytes(&self) -> usize {
        let rc_bytes = 2 * core::mem::size_of::<usize>() + core::mem::size_of::<Self>();
        match self {
            Self::BoxModel(_) => rc_bytes,
            Self::Full(s) => {
                type Ident = <Style as CoreStyle>::CustomIdent;
                rc_bytes
                    + core::mem::size_of::<Style>()
                    + s.grid_template_rows.capacity()
                        * core::mem::size_of::<taffy::GridTemplateComponent<Ident>>()
                    + s.grid_template_columns.capacity()
                        * core::mem::size_of::<taffy::GridTemplateComponent<Ident>>()
                    + s.grid_auto_rows.capacity() * core::mem::size_of::<TrackSizingFunction>()
                    + s.grid_auto_columns.capacity() * core::mem::size_of::<TrackSizingFunction>()
            }
        }
    }
}

/// Packing decision returned by [`CompactStyle::pack_inline`].
pub(super) enum ColdTier {
    Inline,
    BoxModel(BoxModelStyle),
    Full,
}
