//! Hot and cold builder setters for [`LayoutStyle`].

use crate::geom::Size;
use crate::length::{
    AutoRepeatMode, CompactLength, Dimension, GridTrack, LengthPercentage, LengthPercentageAuto,
    MAX_GRID_TRACKS, TrackDef, TrackSizingFunction,
};
use crate::types::{
    AlignContent, AlignItems, AlignSelf, BoxSizing, Contain, Direction, Display, FlexDirection,
    FlexWrap, GridAutoFlow, JustifyContent, JustifyItems, JustifySelf, Overflow, TextAlign,
};

use super::overflow::{
    OV_GAP, OV_MAX_H, OV_MAX_W, OV_MIN_H, OV_MIN_W, OV_ORDER, OV_PAD, OV_SCROLLBAR, OV_SIZE_H,
    OV_SIZE_W,
};
use super::half::{ONE_F16, pack_f16_bits_exact, pack_f16_exact};
use super::*;

#[inline]
fn build_min_share_tracks(tracks: &[(f32, f32)]) -> Option<TrackDef> {
    if tracks.is_empty() {
        return None;
    }
    let tracks = &tracks[..tracks.len().min(MAX_GRID_TRACKS)];
    let boxed: Box<[GridTrack]> =
        tracks.iter().map(|&(min, share)| GridTrack::from_min_share(min, share)).collect();
    Some(TrackDef::Explicit(boxed))
}

#[inline]
fn build_auto_repeat(mode: AutoRepeatMode, min_size: f32) -> Option<TrackDef> {
    if min_size.is_finite() && min_size > 0.0 {
        Some(TrackDef::AutoRepeat { mode, min_px: min_size, share: 1.0 })
    } else {
        Some(TrackDef::Explicit(vec![GridTrack::fr(1.0)].into_boxed_slice()))
    }
}

impl LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_size_axis(&mut self, idx: usize, d: Dimension) {
        let raw = d.into_raw();
        let ov_bit = if idx == 0 { OV_SIZE_W } else { OV_SIZE_H };
        let shift = idx * 2;
        if let Some(code) = encode_dim_2bit(raw.tag()) {
            self.size_vals[idx] = if code >= 2 { 0 } else { raw.value().to_bits() };
            self.len_tags = (self.len_tags & !(0b11 << shift)) | (code << shift);
            if self.bm().and_then(|b| b.overflow.as_deref()).is_some_and(|o| (o.present & ov_bit) != 0)
            {
                self.clear_size_axis_ov(idx);
            }
        } else {
            self.set_size_axis_ov(idx, raw.value().to_bits(), raw.tag());
        }
    }

    #[cold]
    #[inline(never)]
    fn clear_size_axis_ov(&mut self, idx: usize) {
        let ov_bit = if idx == 0 { OV_SIZE_W } else { OV_SIZE_H };
        self.modify_bm(|bm| {
            if let Some(ov) = bm.overflow.as_deref_mut() {
                ov.present &= !ov_bit;
                ov.size_vals[idx] = 0;
                ov.size_tags[idx] = 0;
                bm.prune_ov();
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn set_size_axis_ov(&mut self, idx: usize, bits: u32, tag: u8) {
        let ov_bit = if idx == 0 { OV_SIZE_W } else { OV_SIZE_H };
        let shift = idx * 2;
        self.size_vals[idx] = 0;
        self.len_tags = (self.len_tags & !(0b11 << shift)) | (2 << shift);
        self.modify_bm(|bm| {
            let ov = bm.ov_mut();
            ov.present |= ov_bit;
            ov.size_vals[idx] = bits;
            ov.size_tags[idx] = tag;
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    const fn minmax_ov_bit(is_max: bool, axis: usize) -> u16 {
        match (is_max, axis) {
            (false, 0) => OV_MIN_W,
            (false, _) => OV_MIN_H,
            (true, 0) => OV_MAX_W,
            (true, _) => OV_MAX_H,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_minmax_axis(&mut self, is_max: bool, axis: usize, d: LengthPercentageAuto) {
        let raw = d.into_raw();
        let f16_idx = if is_max { F16_MAX_W + axis } else { F16_MIN_W + axis };
        let ov_bit = Self::minmax_ov_bit(is_max, axis);
        let shift = (f16_idx + 2) * 2;
        let inline_code = match raw.tag() {
            CompactLength::LENGTH_TAG => pack_f16_bits_exact(raw.value().to_bits()).map(|h| (0u16, h)),
            CompactLength::PERCENT_TAG => pack_f16_bits_exact(raw.value().to_bits()).map(|h| (1u16, h)),
            CompactLength::AUTO_TAG => Some((2u16, 0u16)),
            _ => None,
        };
        if let Some((code, h)) = inline_code {
            self.f16_vals[f16_idx] = h;
            self.len_tags = (self.len_tags & !(0b11 << shift)) | (code << shift);
            if self.bm().and_then(|b| b.overflow.as_deref()).is_some_and(|o| (o.present & ov_bit) != 0)
            {
                self.clear_minmax_axis_ov(is_max, axis);
            }
        } else {
            self.set_minmax_axis_ov(is_max, axis, raw.value().to_bits(), raw.tag());
        }
    }

    #[cold]
    #[inline(never)]
    fn clear_minmax_axis_ov(&mut self, is_max: bool, axis: usize) {
        let ov_bit = Self::minmax_ov_bit(is_max, axis);
        self.modify_bm(|bm| {
            if let Some(ov) = bm.overflow.as_deref_mut() {
                ov.present &= !ov_bit;
                if is_max {
                    ov.max_vals[axis] = 0;
                    ov.max_tags[axis] = 0;
                } else {
                    ov.min_vals[axis] = 0;
                    ov.min_tags[axis] = 0;
                }
                bm.prune_ov();
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn set_minmax_axis_ov(&mut self, is_max: bool, axis: usize, bits: u32, tag: u8) {
        let f16_idx = if is_max { F16_MAX_W + axis } else { F16_MIN_W + axis };
        let ov_bit = Self::minmax_ov_bit(is_max, axis);
        let shift = (f16_idx + 2) * 2;
        self.f16_vals[f16_idx] = 0;
        self.len_tags = (self.len_tags & !(0b11 << shift)) | (2 << shift);
        self.modify_bm(|bm| {
            let ov = bm.ov_mut();
            ov.present |= ov_bit;
            if is_max {
                ov.max_vals[axis] = bits;
                ov.max_tags[axis] = tag;
            } else {
                ov.min_vals[axis] = bits;
                ov.min_tags[axis] = tag;
            }
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_pad_side_lp(&mut self, side_idx: usize, lp: LengthPercentage) {
        let f16_idx = F16_PAD_L + side_idx;
        let bit = 12 + side_idx;
        let is_pct = lp.into_raw().is_percent();
        let bits = lp.value().to_bits();
        let has_cold = self.bm().is_some_and(BoxModelStyle::has_cold_padding);
        if !has_cold && let Some(h) = pack_f16_bits_exact(bits) {
            self.f16_vals[f16_idx] = h;
            if is_pct {
                self.len_tags |= 1 << bit;
            } else {
                self.len_tags &= !(1 << bit);
            }
            return;
        }
        self.set_pad_side_lp_cold(side_idx, bits, is_pct);
    }

    #[cold]
    #[inline(never)]
    fn set_pad_side_lp_cold(&mut self, side_idx: usize, bits: u32, is_pct: bool) {
        let cur = self.inline_pad_raw();
        let mut packed_inline: Option<([u16; 4], u8)> = None;
        self.modify_bm(|bm| {
            bm.ensure_padding(cur);
            let ov = bm.ov_mut();
            ov.pad[side_idx] = bits;
            if is_pct {
                ov.pad_pct |= 1 << side_idx;
            } else {
                ov.pad_pct &= !(1 << side_idx);
            }
            if let (Some(l), Some(r), Some(t), Some(b)) = (
                pack_f16_bits_exact(ov.pad[0]),
                pack_f16_bits_exact(ov.pad[1]),
                pack_f16_bits_exact(ov.pad[2]),
                pack_f16_bits_exact(ov.pad[3]),
            ) {
                packed_inline = Some(([l, r, t, b], ov.pad_pct));
                ov.present &= !OV_PAD;
                ov.pad = [0; 4];
                ov.pad_pct = 0;
                bm.prune_ov();
            }
        });
        if let Some((vals, pct)) = packed_inline {
            self.f16_vals[F16_PAD_L..=F16_PAD_B].copy_from_slice(&vals);
            self.len_tags = (self.len_tags & 0x0FFF) | ((pct as u16) << 12);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_width(&mut self, d: Dimension) { self.set_size_axis(0, d); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_height(&mut self, d: Dimension) { self.set_size_axis(1, d); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_size(&mut self, size: Size<Dimension>) {
        self.set_width(size.width);
        self.set_height(size.height);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_min_width(&mut self, d: LengthPercentageAuto) { self.set_minmax_axis(false, 0, d); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_min_height(&mut self, d: LengthPercentageAuto) { self.set_minmax_axis(false, 1, d); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_max_width(&mut self, d: LengthPercentageAuto) { self.set_minmax_axis(true, 0, d); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_max_height(&mut self, d: LengthPercentageAuto) { self.set_minmax_axis(true, 1, d); }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_pad_left(&mut self, p: f32) { self.set_pad_side_lp(0, LengthPercentage::length(p)); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_pad_right(&mut self, p: f32) { self.set_pad_side_lp(1, LengthPercentage::length(p)); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_pad_top(&mut self, p: f32) { self.set_pad_side_lp(2, LengthPercentage::length(p)); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_pad_bottom(&mut self, p: f32) { self.set_pad_side_lp(3, LengthPercentage::length(p)); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_padding_all(&mut self, p: f32) {
        let has_cold = self.bm().is_some_and(BoxModelStyle::has_cold_padding);
        if !has_cold && let Some(h) = pack_f16_exact(p) {
            self.f16_vals[F16_PAD_L..=F16_PAD_B].fill(h);
            self.len_tags &= !0xF000;
            return;
        }
        self.set_padding_all_cold(p);
    }

    #[cold]
    #[inline(never)]
    fn set_padding_all_cold(&mut self, p: f32) {
        let bits = p.to_bits();
        let packed = pack_f16_bits_exact(bits);
        self.modify_bm(|bm| {
            if packed.is_some() {
                if let Some(ov) = bm.overflow.as_deref_mut() {
                    ov.present &= !OV_PAD;
                    ov.pad = [0; 4];
                    ov.pad_pct = 0;
                    bm.prune_ov();
                }
            } else {
                let ov = bm.ov_mut();
                ov.present |= OV_PAD;
                ov.pad = [bits; 4];
                ov.pad_pct = 0;
            }
        });
        if let Some(h) = packed {
            self.f16_vals[F16_PAD_L..=F16_PAD_B].fill(h);
            self.len_tags &= !0xF000;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_gap_size(&mut self, gap: Size<LengthPercentage>) {
        let w_bits = gap.width.value().to_bits();
        let h_bits = gap.height.value().to_bits();
        let w_pct = gap.width.into_raw().is_percent();
        let h_pct = gap.height.into_raw().is_percent();
        if let (Some(cw), Some(rh)) = (pack_f16_bits_exact(w_bits), pack_f16_bits_exact(h_bits)) {
            self.gap_w_f16 = cw;
            self.gap_h_f16 = rh;
            self.mode_flags = (self.mode_flags & !(MODE_GAP_W_PCT | MODE_GAP_H_PCT))
                | if w_pct { MODE_GAP_W_PCT } else { 0 }
                | if h_pct { MODE_GAP_H_PCT } else { 0 };
            if self.bm().is_some_and(BoxModelStyle::has_cold_gap) {
                self.clear_gap_ov();
            }
        } else {
            self.set_gap_size_ov(w_bits, h_bits, (w_pct as u8) | ((h_pct as u8) << 1));
        }
    }

    #[cold]
    #[inline(never)]
    fn clear_gap_ov(&mut self) {
        self.modify_bm(|bm| {
            if let Some(ov) = bm.overflow.as_deref_mut() {
                ov.present &= !OV_GAP;
                ov.gap = [0; 2];
                ov.gap_pct = 0;
                bm.prune_ov();
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn set_gap_size_ov(&mut self, w_bits: u32, h_bits: u32, gap_pct: u8) {
        let snap = self.copy_hot();
        self.modify_bm(|bm| {
            bm.ensure_gap(&snap);
            let ov = bm.ov_mut();
            ov.gap = [w_bits, h_bits];
            ov.gap_pct = gap_pct;
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_gap(&mut self, column: f32, row: f32) {
        self.set_gap_size(Size {
            width: LengthPercentage::length(column),
            height: LengthPercentage::length(row),
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grow(&mut self, g: f32) {
        if self.extra.is_none() && let Some(gb) = pack_f16_exact(g) {
            self.flex_grow_f16 = gb;
            self.flex_shrink_f16 = ONE_F16;
            self.mode_flags |= MODE_BASIS_ZERO;
            return;
        }
        self.set_grow_cold(g);
    }

    #[cold]
    #[inline(never)]
    fn set_grow_cold(&mut self, g: f32) {
        self.modify_bm(|bm| {
            bm.flex_grow = g;
            bm.flex_shrink = 1.0;
            bm.set_flex_basis(Dimension::ZERO);
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_flex_grow(&mut self, v: f32) {
        if self.extra.is_none() && let Some(h) = pack_f16_exact(v) {
            self.flex_grow_f16 = h;
            return;
        }
        self.set_flex_grow_cold(v);
    }

    #[cold]
    #[inline(never)]
    fn set_flex_grow_cold(&mut self, v: f32) {
        self.modify_bm(|bm| bm.flex_grow = v);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_flex_shrink(&mut self, v: f32) {
        if self.extra.is_none() && let Some(h) = pack_f16_exact(v) {
            self.flex_shrink_f16 = h;
            return;
        }
        self.set_flex_shrink_cold(v);
    }

    #[cold]
    #[inline(never)]
    fn set_flex_shrink_cold(&mut self, v: f32) {
        self.modify_bm(|bm| bm.flex_shrink = v);
    }

    /// Sets `flex-shrink` to `1.0` when currently `0.0` and lowers an `auto` `min-width` to
    /// `0.0`, leaving any explicit non-zero `flex-shrink`, non-`auto` `min-width`, and
    /// `min-height` untouched.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn ensure_shrink_and_min_w_zero(&mut self) {
        if self.extra.is_none() {
            if (self.flex_shrink_f16 & 0x7FFF) == 0 {
                self.flex_shrink_f16 = ONE_F16;
            }
            if (self.len_tags & (0b10 << 4)) != 0 {
                self.len_tags &= !(0b11 << 4);
                self.f16_vals[F16_MIN_W] = 0;
            }
        } else {
            self.ensure_shrink_and_min_w_zero_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn ensure_shrink_and_min_w_zero_cold(&mut self) {
        if self.flex_shrink() == 0.0 {
            self.set_flex_shrink(1.0);
        }
        if self.min_size().width.is_auto() {
            self.set_min_width(LengthPercentageAuto::ZERO);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_flex_basis(&mut self, basis: Dimension) {
        if self.extra.is_none() {
            let raw = basis.into_raw();
            if raw.is_auto() {
                self.mode_flags &= !MODE_BASIS_ZERO;
                return;
            }
            if raw.is_length() && raw.value().to_bits() == 0 {
                self.mode_flags |= MODE_BASIS_ZERO;
                return;
            }
        }
        self.set_flex_basis_cold(basis);
    }

    #[cold]
    #[inline(never)]
    fn set_flex_basis_cold(&mut self, basis: Dimension) {
        self.modify_bm(|bm| bm.set_flex_basis(basis));
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub fn set_display(&mut self, display: Display) {
        crate::solver::mark_display(display);
        let code = match display {
            Display::None => {
                if self.extra.as_deref().is_some_and(ColdStyle::has_grid_fields)
                    || self.display() == Display::Grid
                {
                    DISP_NONE_WAS_GRID
                } else {
                    match self.display() {
                        Display::Block => DISP_NONE_WAS_BLOCK,
                        Display::FlowRoot => DISP_NONE_WAS_FLOW_ROOT,
                        _ => DISP_NONE_WAS_FLEX,
                    }
                }
            }
            other => encode_display(other),
        };
        self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | code;
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_flex_direction(&mut self, d: FlexDirection) {
        self.box_flags = (self.box_flags & !0b11) | encode_dir(d);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_flex_wrap(&mut self, w: FlexWrap) {
        self.box_flags = (self.box_flags & !(0b11 << 2)) | (encode_wrap(w) << 2);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_overflow(&mut self, x: Overflow, y: Overflow) {
        self.box_flags =
            (self.box_flags & 0x0F) | (encode_overflow(x) << 4) | (encode_overflow(y) << 6);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_align_items(&mut self, v: AlignItems) { self.align_items_u8 = pack_align_items(v); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_align_self(&mut self, v: Option<AlignSelf>) { self.align_self_u8 = pack_align_self(v); }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_justify_content(&mut self, v: JustifyContent) {
        self.justify_content_u8 =
            (self.justify_content_u8 & JUSTIFY_ROW_FLAGS) | pack_align_content(v);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_align_content(&mut self, v: AlignContent) {
        self.align_content_u8 = pack_align_content(v);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_whole_rows(&mut self) { self.justify_content_u8 = (self.justify_content_u8 & !JUSTIFY_NO_WHOLE_ROWS) | JUSTIFY_WHOLE_ROWS; }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_no_whole_rows(&mut self) { self.justify_content_u8 = (self.justify_content_u8 & !JUSTIFY_WHOLE_ROWS) | JUSTIFY_NO_WHOLE_ROWS; }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_justify_items(&mut self, j: JustifyItems) {
        if self.extra.is_none() && j == AlignItems::NORMAL { return; }
        self.modify_bm(|bm| bm.justify_items_u8 = pack_align_items(j));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_justify_self(&mut self, j: Option<JustifySelf>) {
        if self.extra.is_none() && j.is_none() { return; }
        self.modify_bm(|bm| bm.justify_self_u8 = pack_align_self(j));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_auto_flow(&mut self, flow: GridAutoFlow) {
        if self.extra.is_none() && flow == GridAutoFlow::Row { return; }
        self.modify_bm(|bm| bm.set_grid_auto_flow(flow));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_aspect_ratio(&mut self, ratio: Option<f32>) {
        if self.extra.is_none() && ratio.is_none() { return; }
        self.modify_bm(|bm| bm.set_aspect_ratio(ratio));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_contain(&mut self, contain: Contain) {
        if self.extra.is_none() && contain == Contain::NONE { return; }
        self.modify_bm(|bm| bm.contain = contain.bits());
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_box_sizing(&mut self, bs: BoxSizing) {
        if self.extra.is_none() && bs == BoxSizing::BorderBox { return; }
        self.modify_bm(|bm| bm.set_box_sizing(bs));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_direction(&mut self, d: Direction) {
        if self.extra.is_none() && d == Direction::Ltr { return; }
        self.modify_bm(|bm| bm.set_direction(d));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_text_align(&mut self, ta: TextAlign) {
        if self.extra.is_none() && ta == TextAlign::Auto { return; }
        self.modify_bm(|bm| bm.set_text_align(ta));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_order(&mut self, order: i32) {
        if self.extra.is_none() && order == 0 { return; }
        self.modify_bm(|bm| {
            if order == 0 {
                if let Some(ov) = bm.overflow.as_deref_mut() {
                    ov.present &= !OV_ORDER;
                    ov.order = 0;
                    bm.prune_ov();
                }
            } else {
                let ov = bm.ov_mut();
                ov.present |= OV_ORDER;
                ov.order = order;
            }
        });
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_scrollbar_width(&mut self, w: f32) {
        if self.extra.is_none() && w.to_bits() == 0 { return; }
        self.modify_bm(|bm| {
            if w.to_bits() == 0 {
                if let Some(ov) = bm.overflow.as_deref_mut() {
                    ov.present &= !OV_SCROLLBAR;
                    ov.scrollbar_bits = 0;
                    bm.prune_ov();
                }
            } else {
                let ov = bm.ov_mut();
                ov.present |= OV_SCROLLBAR;
                ov.scrollbar_bits = w.to_bits();
            }
        });
    }

    /// Border widths in points, `[top, right, bottom, left]`.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_border(&mut self, [top, right, bottom, left]: [f32; 4]) {
        if self.extra.is_none() && top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 {
            return;
        }
        let vals = [left.to_bits(), right.to_bits(), top.to_bits(), bottom.to_bits()];
        self.modify_bm(|bm| bm.set_border_raw(vals, 0));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin_left(&mut self, m: f32) {
        if self.extra.is_none() && m == 0.0 { return; }
        self.modify_bm(|bm| bm.set_margin_side(0, m));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin_right(&mut self, m: f32) {
        if self.extra.is_none() && m == 0.0 { return; }
        self.modify_bm(|bm| bm.set_margin_side(1, m));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin_top(&mut self, m: f32) {
        if self.extra.is_none() && m == 0.0 { return; }
        self.modify_bm(|bm| bm.set_margin_side(2, m));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin_bottom(&mut self, m: f32) {
        if self.extra.is_none() && m == 0.0 { return; }
        self.modify_bm(|bm| bm.set_margin_side(3, m));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin_x(&mut self, m: f32) {
        if self.extra.is_none() && m == 0.0 { return; }
        self.modify_bm(|bm| { bm.set_margin_side(0, m); bm.set_margin_side(1, m); });
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin_y(&mut self, m: f32) {
        if self.extra.is_none() && m == 0.0 { return; }
        self.modify_bm(|bm| { bm.set_margin_side(2, m); bm.set_margin_side(3, m); });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn activate_grid_display(&mut self, preserve_hidden: bool) {
        crate::solver::mark_css_grid();
        if self.is_hidden() {
            if preserve_hidden {
                self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | DISP_NONE_WAS_GRID;
            } else {
                self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | DISP_GRID;
            }
        } else {
            self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | DISP_GRID;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_equal_columns(&mut self, n: usize) {
        self.activate_grid_display(true);
        let tracks = vec![GridTrack::fr(1.0); n.clamp(1, MAX_GRID_TRACKS)].into_boxed_slice();
        self.modify_grid(|g| g.cols = Some(TrackDef::Explicit(tracks)));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_columns(&mut self, tracks: &[(f32, f32)]) {
        self.activate_grid_display(true);
        let def = build_min_share_tracks(tracks);
        self.modify_grid(|g| g.cols = def);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_column_tracks(&mut self, tracks: &[TrackSizingFunction]) {
        self.activate_grid_display(true);
        let tracks = &tracks[..tracks.len().min(MAX_GRID_TRACKS)];
        let def = (!tracks.is_empty()).then(|| TrackDef::Explicit(Box::<[GridTrack]>::from(tracks)));
        self.modify_grid(|g| g.cols = def);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_auto_fit_columns(&mut self, min_size: f32) {
        self.activate_grid_display(true);
        let def = build_auto_repeat(AutoRepeatMode::AutoFit, min_size);
        self.modify_grid(|g| g.cols = def);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_auto_fill_columns(&mut self, min_size: f32) {
        self.activate_grid_display(true);
        let def = build_auto_repeat(AutoRepeatMode::AutoFill, min_size);
        self.modify_grid(|g| g.cols = def);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_equal_rows(&mut self, n: usize) {
        self.activate_grid_display(true);
        let tracks = vec![GridTrack::fr(1.0); n.clamp(1, MAX_GRID_TRACKS)].into_boxed_slice();
        self.modify_grid(|g| g.rows = Some(TrackDef::Explicit(tracks)));
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_rows(&mut self, tracks: &[(f32, f32)]) {
        self.activate_grid_display(true);
        let def = build_min_share_tracks(tracks);
        self.modify_grid(|g| g.rows = def);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_row_tracks(&mut self, tracks: &[TrackSizingFunction]) {
        self.activate_grid_display(true);
        let tracks = &tracks[..tracks.len().min(MAX_GRID_TRACKS)];
        let def = (!tracks.is_empty()).then(|| TrackDef::Explicit(Box::<[GridTrack]>::from(tracks)));
        self.modify_grid(|g| g.rows = def);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_auto_fit_rows(&mut self, min_size: f32) {
        self.activate_grid_display(true);
        let def = build_auto_repeat(AutoRepeatMode::AutoFit, min_size);
        self.modify_grid(|g| g.rows = def);
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_auto_fill_rows(&mut self, min_size: f32) {
        self.activate_grid_display(true);
        let def = build_auto_repeat(AutoRepeatMode::AutoFill, min_size);
        self.modify_grid(|g| g.rows = def);
    }

    #[inline(always)]
    pub fn set_grid_auto_columns(&mut self, tracks: &[GridTrack]) {
        if !tracks.is_empty() {
            crate::solver::mark_css_grid();
        } else if self.grid_style().is_none() {
            return;
        }
        self.modify_grid(|g| ColdStyle::set_auto_cols(g, tracks));
    }
    #[inline(always)]
    pub fn set_grid_auto_rows(&mut self, tracks: &[GridTrack]) {
        if !tracks.is_empty() {
            crate::solver::mark_css_grid();
        } else if self.grid_style().is_none() {
            return;
        }
        self.modify_grid(|g| ColdStyle::set_auto_rows(g, tracks));
    }
}

#[cfg(test)]
mod tests {
    use super::LayoutStyle;
    use crate::length::LengthPercentageAuto;
    use crate::types::FlexDirection;

    fn reference_ensure(s: &mut LayoutStyle) {
        if s.flex_shrink() == 0.0 {
            s.set_flex_shrink(1.0);
        }
        if s.min_size().width.is_auto() {
            s.set_min_width(LengthPercentageAuto::ZERO);
        }
    }

    #[test]
    fn ensure_shrink_and_min_w_zero_matches_reference_inline_and_cold() {
        let shrinks = [0.0f32, -0.0, 0.5, 1.0, 2.0, -1.0, 0.3];
        let min_ws = [
            LengthPercentageAuto::AUTO,
            LengthPercentageAuto::length(0.0),
            LengthPercentageAuto::length(-0.0),
            LengthPercentageAuto::length(24.0),
            LengthPercentageAuto::length(12.345),
            LengthPercentageAuto::percent(0.5),
        ];
        for with_cold in [false, true] {
            for &shrink in &shrinks {
                for &min_w in &min_ws {
                    let mut fast = LayoutStyle::rune_base(FlexDirection::Row);
                    fast.set_min_height(LengthPercentageAuto::length(18.0));
                    if with_cold {
                        fast.set_margin_left(4.0);
                    }
                    fast.set_flex_shrink(shrink);
                    fast.set_min_width(min_w);
                    let mut expected = fast.clone();
                    fast.ensure_shrink_and_min_w_zero();
                    reference_ensure(&mut expected);
                    assert_eq!(fast.is_inline_only(), expected.is_inline_only());
                    assert_eq!(fast, expected);
                    assert_eq!(fast.flex_shrink().to_bits(), expected.flex_shrink().to_bits());
                    assert_eq!(fast.min_size().width.tag(), expected.min_size().width.tag());
                    assert_eq!(
                        fast.min_size().width.value().to_bits(),
                        expected.min_size().width.value().to_bits(),
                    );
                    assert_eq!(fast.min_size().height, LengthPercentageAuto::length(18.0));
                    if fast.is_inline_only() {
                        assert!(fast.bits_eq(&expected));
                    }
                }
            }
        }
        let mut neg_zero = LayoutStyle::rune_base(FlexDirection::Row);
        neg_zero.set_flex_shrink(-0.0);
        assert!(neg_zero.is_inline_only());
        neg_zero.ensure_shrink_and_min_w_zero();
        assert_eq!(neg_zero.flex_shrink().to_bits(), 1.0f32.to_bits());
        assert_eq!(neg_zero.min_size().width.tag(), LengthPercentageAuto::ZERO.tag());
        assert_eq!(neg_zero.min_size().width.value().to_bits(), 0.0f32.to_bits());
    }
}
