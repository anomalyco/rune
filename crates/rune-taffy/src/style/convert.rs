//! Conversions, heap accounting, and equality between [`CompactStyle`] and [`taffy::Style`].

use std::collections::HashSet;
use std::hash::BuildHasher;

use super::*;

impl CompactStyle {
    pub(super) fn pack_inline(s: &Style) -> (Self, ColdTier) {
        let mut size_vals = [0u32; 2];
        let mut f16_vals = [0u16; F16_VAL_COUNT];
        let mut len_tags: u16 = 0;
        let mut needs_full = has_full_only_fields(s);
        let mut needs_cold = needs_full || has_cold_fields(s);

        let sizes = [s.size.width.into_raw(), s.size.height.into_raw()];
        for (i, raw) in sizes.into_iter().enumerate() {
            let (v, t) = pack_raw_len(raw);
            if let Some(code) = encode_dim_tag(t) {
                size_vals[i] = if code >= 2 { 0 } else { v };
                len_tags |= code << (i * 2);
            } else {
                needs_full = true;
                needs_cold = true;
            }
        }

        let min_max = [
            s.min_size.width.into_raw(),
            s.min_size.height.into_raw(),
            s.max_size.width.into_raw(),
            s.max_size.height.into_raw(),
        ];
        for (i, raw) in min_max.into_iter().enumerate() {
            let (v, t) = pack_raw_len(raw);
            if let Some(code) = encode_dim_tag(t) {
                len_tags |= code << ((i + 2) * 2);
                if code >= 2 {
                    f16_vals[i] = 0;
                } else if let Some(h) = pack_f16_bits_exact(v) {
                    f16_vals[i] = h;
                } else {
                    needs_full = true;
                    needs_cold = true;
                }
            } else {
                needs_full = true;
                needs_cold = true;
            }
        }

        let mut pad_needs_cold = false;
        let pads = [
            s.padding.left.into_raw(),
            s.padding.right.into_raw(),
            s.padding.top.into_raw(),
            s.padding.bottom.into_raw(),
        ];
        for (i, raw) in pads.into_iter().enumerate() {
            let (v, t) = pack_raw_len(raw);
            if t as usize == CompactLength::PERCENT_TAG {
                len_tags |= 1 << (12 + i);
            } else if t as usize != CompactLength::LENGTH_TAG {
                needs_full = true;
                needs_cold = true;
            }
            if let Some(h) = pack_f16_bits_exact(v) {
                f16_vals[F16_PAD_L + i] = h;
            } else {
                pad_needs_cold = true;
                needs_cold = true;
            }
        }
        if pad_needs_cold {
            f16_vals[F16_PAD_L..=F16_PAD_B].fill(0);
            len_tags &= 0x0FFF;
        }

        let (gw_bits, gw_tag) = pack_raw_len(s.gap.width.into_raw());
        let (gh_bits, gh_tag) = pack_raw_len(s.gap.height.into_raw());
        let gap_w_f16 = match pack_f16_bits_exact(gw_bits) {
            Some(h) => h,
            None => {
                needs_cold = true;
                0
            }
        };
        let gap_h_f16 = match pack_f16_bits_exact(gh_bits) {
            Some(h) => h,
            None => {
                needs_cold = true;
                0
            }
        };

        let flex_grow_f16 = match pack_f16_exact(s.flex_grow) {
            Some(h) => h,
            None => {
                needs_cold = true;
                0
            }
        };
        let flex_shrink_f16 = match pack_f16_exact(s.flex_shrink) {
            Some(h) => h,
            None => {
                needs_cold = true;
                0
            }
        };

        let (basis_bits, basis_tag) = pack_raw_len(s.flex_basis.into_raw());
        let pos_code = match encode_position(s.position) {
            Some(c) => c,
            None => {
                needs_cold = true;
                0b11
            }
        };
        let mut mode_flags = encode_display(s.display) | (pos_code << MODE_POS_SHIFT);
        if gw_tag as usize == CompactLength::PERCENT_TAG {
            mode_flags |= MODE_GAP_W_PCT;
        } else if gw_tag as usize != CompactLength::LENGTH_TAG {
            needs_full = true;
            needs_cold = true;
        }
        if gh_tag as usize == CompactLength::PERCENT_TAG {
            mode_flags |= MODE_GAP_H_PCT;
        } else if gh_tag as usize != CompactLength::LENGTH_TAG {
            needs_full = true;
            needs_cold = true;
        }
        if basis_tag as usize == CompactLength::LENGTH_TAG && basis_bits == 0 {
            mode_flags |= MODE_BASIS_ZERO;
        } else if basis_tag as usize != CompactLength::AUTO_TAG {
            needs_cold = true;
        }

        let wrap_code = match encode_wrap(s.flex_wrap) {
            Some(c) => c,
            None => {
                needs_full = true;
                needs_cold = true;
                0b11
            }
        };
        let box_flags = pack_box_flags(s.flex_direction, wrap_code, s.overflow.x, s.overflow.y);
        let align_items_u8 = pack_align_items(s.align_items);
        let align_self_u8 = pack_align_self(s.align_self);
        let justify_content_u8 = pack_align_content(s.justify_content);
        let align_content_u8 = pack_align_content(s.align_content);

        let tier = if needs_full {
            ColdTier::Full
        } else if needs_cold {
            match BoxModelStyle::from_style(s, pad_needs_cold) {
                Some(bm) => ColdTier::BoxModel(bm),
                None => ColdTier::Full,
            }
        } else {
            ColdTier::Inline
        };

        (
            Self {
                size_vals,
                f16_vals,
                gap_w_f16,
                gap_h_f16,
                flex_grow_f16,
                flex_shrink_f16,
                len_tags,
                box_flags,
                mode_flags,
                align_items_u8,
                align_self_u8,
                justify_content_u8,
                align_content_u8,
                extra: None,
            },
            tier,
        )
    }

    #[inline]
    fn register_display_layout_hook(display: Display) {
        match display {
            Display::Grid => crate::register_css_grid_layout(),
            Display::Block | Display::FlowRoot => crate::register_block_layout(),
            Display::Flex | Display::None => {}
        }
    }

    /// Packs `s` without touching lazy Grid/Block solver registration hooks.
    ///
    /// Callers must guarantee `s.display` is either `Display::Flex` / `Display::None` or
    /// preserved from an already-constructed [`CompactStyle`] whose solver hook was registered on
    /// creation.
    pub(super) fn from_style_unhooked(s: Style) -> Self {
        let (mut out, tier) = Self::pack_inline(&s);
        out.extra = match tier {
            ColdTier::Inline => None,
            ColdTier::BoxModel(bm) => Some(Rc::new(ColdStyle::BoxModel(bm))),
            ColdTier::Full => Some(Rc::new(ColdStyle::Full(Box::new(s)))),
        };
        out
    }

    /// Re-packs an already-boxed `Style` without touching lazy Grid/Block solver hooks, reusing
    /// its `Box<Style>` allocation when [`ColdStyle::Full`] is still required.
    pub(super) fn from_boxed_style_unhooked(b: Box<Style>) -> Self {
        let (mut out, tier) = Self::pack_inline(&b);
        out.extra = match tier {
            ColdTier::Inline => None,
            ColdTier::BoxModel(bm) => Some(Rc::new(ColdStyle::BoxModel(bm))),
            ColdTier::Full => Some(Rc::new(ColdStyle::Full(b))),
        };
        out
    }

    pub fn from_style(s: Style) -> Self {
        Self::register_display_layout_hook(s.display);
        Self::from_style_unhooked(s)
    }

    /// Packs a modified `Style` derived from `self` without re-rooting lazy Grid/Block solver
    /// hooks. Requires `s.display == self.display()` (already registered when `self` was built).
    #[inline]
    pub fn from_style_preserving_display(&self, s: Style) -> Self {
        debug_assert_eq!(
            s.display,
            self.display(),
            "from_style_preserving_display requires preserving self.display()"
        );
        Self::from_style_unhooked(s)
    }

    /// Packs `s` by reference, avoiding allocating a 552-byte `taffy::Style` unless full cold
    /// fields (such as CSS Grid tracks or exotic layout keywords) require [`ColdStyle::Full`].
    pub fn from_style_ref(s: &Style) -> Self {
        Self::register_display_layout_hook(s.display);
        let (mut out, tier) = Self::pack_inline(s);
        out.extra = match tier {
            ColdTier::Inline => None,
            ColdTier::BoxModel(bm) => Some(Rc::new(ColdStyle::BoxModel(bm))),
            ColdTier::Full => Some(Rc::new(ColdStyle::Full(Box::new(s.clone())))),
        };
        out
    }

    #[cold]
    #[inline(never)]
    pub fn modify_cold(&mut self, f: impl FnOnce(&mut Style)) {
        self.modify_cold_inner(f, true);
    }

    /// Mutates the full cold [`Style`] when `f` is guaranteed not to introduce a newly
    /// unregistered `Display::Grid`, `Display::Block`, or `Display::FlowRoot` mode, avoiding
    /// statically rooting those solvers from Flex-only setters.
    #[cold]
    #[inline(never)]
    pub fn modify_cold_preserve_display(&mut self, f: impl FnOnce(&mut Style)) {
        self.modify_cold_inner(f, false);
    }

    #[inline(always)]
    fn modify_cold_inner(&mut self, f: impl FnOnce(&mut Style), register_display: bool) {
        let whole = self.whole_rows();
        if let Some(rc) = &mut self.extra
            && matches!(rc.as_ref(), ColdStyle::Full(_))
        {
            let (mut next, tier) = {
                let ColdStyle::Full(b) = Rc::make_mut(rc) else {
                    unreachable!();
                };
                f(b);
                if register_display {
                    Self::register_display_layout_hook(b.display);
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
        let mut next = if register_display {
            Self::from_style(s)
        } else {
            Self::from_style_unhooked(s)
        };
        if whole {
            next.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
        }
        *self = next;
    }

    pub(super) fn box_model_to_style(&self, bm: &BoxModelStyle) -> Style {
        Style {
            display: self.display(),
            position: bm.position,
            overflow: CoreStyle::overflow(self),
            contain: bm.contain,
            inset: bm.inset(),
            size: CoreStyle::size(self),
            min_size: CoreStyle::min_size(self),
            max_size: CoreStyle::max_size(self),
            aspect_ratio: bm.aspect_ratio,
            margin: bm.margin(),
            padding: CoreStyle::padding(self),
            border: bm.border(),
            align_items: unpack_align_items(self.align_items_u8),
            align_self: unpack_align_self(self.align_self_u8),
            justify_items: unpack_align_items(bm.justify_items_u8),
            justify_self: unpack_align_self(bm.justify_self_u8),
            align_content: unpack_align_content(self.align_content_u8),
            justify_content: unpack_align_content(self.justify_content_u8),
            gap: bm.gap(),
            flex_direction: FlexboxContainerStyle::flex_direction(self),
            flex_wrap: FlexboxContainerStyle::flex_wrap(self),
            flex_basis: bm.flex_basis(),
            flex_grow: bm.flex_grow,
            flex_shrink: bm.flex_shrink,
            grid_auto_flow: bm.grid_auto_flow,
            grid_row: bm.grid_row(),
            grid_column: bm.grid_column(),
            ..Style::DEFAULT
        }
    }

    pub fn to_style(&self) -> Style {
        match self.extra.as_deref() {
            Some(ColdStyle::Full(extra)) => (**extra).clone(),
            Some(ColdStyle::BoxModel(bm)) => self.box_model_to_style(bm),
            None => Style {
                display: self.display(),
                position: self.position(),
                overflow: CoreStyle::overflow(self),
                size: CoreStyle::size(self),
                min_size: CoreStyle::min_size(self),
                max_size: CoreStyle::max_size(self),
                aspect_ratio: None,
                padding: CoreStyle::padding(self),
                gap: FlexboxContainerStyle::gap(self),
                align_items: unpack_align_items(self.align_items_u8),
                align_self: unpack_align_self(self.align_self_u8),
                justify_content: unpack_align_content(self.justify_content_u8),
                align_content: unpack_align_content(self.align_content_u8),
                flex_direction: FlexboxContainerStyle::flex_direction(self),
                flex_wrap: FlexboxContainerStyle::flex_wrap(self),
                flex_grow: FlexboxItemStyle::flex_grow(self),
                flex_shrink: FlexboxItemStyle::flex_shrink(self),
                flex_basis: FlexboxItemStyle::flex_basis(self),
                ..Style::DEFAULT
            },
        }
    }

    /// Heap bytes owned by this style's cold tier (`0` when 100% inline).
    ///
    /// For collections where multiple styles share the same `Rc<ColdStyle>`, use
    /// [`Self::heap_bytes_dedup`] to avoid double-counting shared allocations.
    pub fn heap_bytes(&self) -> usize {
        self.extra.as_deref().map_or(0, ColdStyle::heap_bytes)
    }

    /// Heap bytes owned by this style's cold tier, deduplicating shared `Rc<ColdStyle>`
    /// allocations via `seen`.
    ///
    /// Uniquely owned cold styles (`Rc::strong_count == 1`) are counted directly without
    /// touching `seen` (so `seen` stays zero-allocation when no cold styles are shared).
    /// Shared styles insert `Rc::as_ptr(rc) as usize` into `seen` and report their size once.
    pub fn heap_bytes_dedup<S: BuildHasher>(&self, seen: &mut HashSet<usize, S>) -> usize {
        self.heap_bytes_dedup_with(|ptr| seen.insert(ptr))
    }

    /// Like [`Self::heap_bytes_dedup`], delegating shared `Rc<ColdStyle>` deduplication to
    /// `mark_seen` so callers can deduplicate small sets on the stack without allocating.
    #[inline]
    pub(crate) fn heap_bytes_dedup_with(&self, mark_seen: impl FnOnce(usize) -> bool) -> usize {
        let Some(rc) = &self.extra else {
            return 0;
        };
        if Rc::strong_count(rc) == 1 || mark_seen(Rc::as_ptr(rc) as usize) {
            rc.heap_bytes()
        } else {
            0
        }
    }

    #[inline(always)]
    fn hot_non_pad_eq(&self, other: &Self) -> bool {
        self.size_vals == other.size_vals
            && self.f16_vals[..F16_PAD_L] == other.f16_vals[..F16_PAD_L]
            && (self.len_tags & 0x0FFF) == (other.len_tags & 0x0FFF)
            && self.box_flags == other.box_flags
            && (self.mode_flags & (MODE_DISPLAY_MASK | MODE_POS_MASK))
                == (other.mode_flags & (MODE_DISPLAY_MASK | MODE_POS_MASK))
            && self.align_items_u8 == other.align_items_u8
            && self.align_self_u8 == other.align_self_u8
            && self.justify_content_u8 == other.justify_content_u8
            && self.align_content_u8 == other.align_content_u8
    }

    #[inline(always)]
    fn hot_inline_eq(&self, other: &Self) -> bool {
        self.hot_non_pad_eq(other)
            && self.f16_vals[F16_PAD_L..] == other.f16_vals[F16_PAD_L..]
            && (self.len_tags & 0xF000) == (other.len_tags & 0xF000)
    }

    #[inline(always)]
    pub fn eq_style(&self, other: &Style) -> bool {
        !self.whole_rows() && self.eq_style_ignoring_whole(other)
    }

    #[inline(always)]
    fn eq_style_ignoring_whole(&self, other: &Style) -> bool {
        match self.extra.as_deref() {
            Some(ColdStyle::Full(extra)) => &**extra == other,
            Some(ColdStyle::BoxModel(bm)) => {
                let Some(wrap_code) = encode_wrap(other.flex_wrap) else {
                    return false;
                };
                !has_full_only_fields(other)
                    && self.display() == other.display
                    && self.box_flags
                        == pack_box_flags(
                            other.flex_direction,
                            wrap_code,
                            other.overflow.x,
                            other.overflow.y,
                        )
                    && self.align_items_u8 == pack_align_items(other.align_items)
                    && self.align_self_u8 == pack_align_self(other.align_self)
                    && (self.justify_content_u8 & !JUSTIFY_WHOLE_ROWS)
                        == pack_align_content(other.justify_content)
                    && self.align_content_u8 == pack_align_content(other.align_content)
                    && CoreStyle::size(self) == other.size
                    && CoreStyle::min_size(self) == other.min_size
                    && CoreStyle::max_size(self) == other.max_size
                    && CoreStyle::padding(self) == other.padding
                    && bm.position == other.position
                    && bm.contain == other.contain
                    && bm.flex_grow == other.flex_grow
                    && bm.flex_shrink == other.flex_shrink
                    && bm.aspect_ratio == other.aspect_ratio
                    && bm.justify_items_u8 == pack_align_items(other.justify_items)
                    && bm.justify_self_u8 == pack_align_self(other.justify_self)
                    && bm.grid_auto_flow == other.grid_auto_flow
                    && bm.margin() == other.margin
                    && bm.inset() == other.inset
                    && bm.border() == other.border
                    && bm.gap() == other.gap
                    && bm.flex_basis() == other.flex_basis
                    && bm.grid_row() == other.grid_row
                    && bm.grid_column() == other.grid_column
            }
            None => {
                let Some(wrap_code) = encode_wrap(other.flex_wrap) else {
                    return false;
                };
                self.display() == other.display
                    && self.position() == other.position
                    && self.box_flags
                        == pack_box_flags(
                            other.flex_direction,
                            wrap_code,
                            other.overflow.x,
                            other.overflow.y,
                        )
                    && self.align_items_u8 == pack_align_items(other.align_items)
                    && self.align_self_u8 == pack_align_self(other.align_self)
                    && (self.justify_content_u8 & !JUSTIFY_WHOLE_ROWS)
                        == pack_align_content(other.justify_content)
                    && self.align_content_u8 == pack_align_content(other.align_content)
                    && FlexboxItemStyle::flex_grow(self) == other.flex_grow
                    && FlexboxItemStyle::flex_shrink(self) == other.flex_shrink
                    && other.aspect_ratio.is_none()
                    && CoreStyle::size(self) == other.size
                    && CoreStyle::min_size(self) == other.min_size
                    && CoreStyle::max_size(self) == other.max_size
                    && CoreStyle::padding(self) == other.padding
                    && FlexboxContainerStyle::gap(self) == other.gap
                    && FlexboxItemStyle::flex_basis(self) == other.flex_basis
                    && !has_cold_fields(other)
            }
        }
    }

    fn eq_box_model_with_inline(&self, bm: &BoxModelStyle, inline: &Self) -> bool {
        self.hot_non_pad_eq(inline)
            && CoreStyle::padding(self) == CoreStyle::padding(inline)
            && bm.position == inline.position()
            && bm.contain == Contain::NONE
            && bm.aspect_ratio.is_none()
            && bm.justify_items_u8 == pack_align_items(AlignItems::NORMAL)
            && bm.justify_self_u8 == ALIGN_SELF_NONE
            && bm.grid_auto_flow == GridAutoFlow::Row
            && bm.grid_row == cold::AUTO_COMPACT_LINE
            && bm.grid_column == cold::AUTO_COMPACT_LINE
            && rect_is_zero_lpa(&bm.margin())
            && rect_is_auto_lpa(&bm.inset())
            && rect_is_zero_lp(&bm.border())
            && bm.gap() == FlexboxContainerStyle::gap(inline)
            && bm.flex_grow == FlexboxItemStyle::flex_grow(inline)
            && bm.flex_shrink == FlexboxItemStyle::flex_shrink(inline)
            && bm.flex_basis() == FlexboxItemStyle::flex_basis(inline)
    }
}

impl From<Style> for CompactStyle {
    #[inline]
    fn from(s: Style) -> Self {
        Self::from_style(s)
    }
}

impl From<&Style> for CompactStyle {
    #[inline]
    fn from(s: &Style) -> Self {
        Self::from_style_ref(s)
    }
}

impl From<CompactStyle> for Style {
    #[inline]
    fn from(mut s: CompactStyle) -> Self {
        match s.extra.take() {
            Some(rc) => match Rc::try_unwrap(rc) {
                Ok(ColdStyle::Full(boxed)) => *boxed,
                Ok(ColdStyle::BoxModel(bm)) => s.box_model_to_style(&bm),
                Err(shared) => match shared.as_ref() {
                    ColdStyle::Full(boxed) => (**boxed).clone(),
                    ColdStyle::BoxModel(bm) => s.box_model_to_style(bm),
                },
            },
            None => s.to_style(),
        }
    }
}

impl From<&CompactStyle> for Style {
    #[inline]
    fn from(s: &CompactStyle) -> Self {
        s.to_style()
    }
}

impl PartialEq for CompactStyle {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        if self.extra.is_none() && other.extra.is_none() {
            return self.size_vals == other.size_vals
                && self.f16_vals == other.f16_vals
                && self.gap_w_f16 == other.gap_w_f16
                && self.gap_h_f16 == other.gap_h_f16
                && self.flex_grow_f16 == other.flex_grow_f16
                && self.flex_shrink_f16 == other.flex_shrink_f16
                && self.len_tags == other.len_tags
                && self.box_flags == other.box_flags
                && self.mode_flags == other.mode_flags
                && self.align_items_u8 == other.align_items_u8
                && self.align_self_u8 == other.align_self_u8
                && self.justify_content_u8 == other.justify_content_u8
                && self.align_content_u8 == other.align_content_u8;
        }
        self.eq_cold(other)
    }
}

impl CompactStyle {
    #[cold]
    #[inline(never)]
    fn eq_cold(&self, other: &Self) -> bool {
        if self.whole_rows() != other.whole_rows() {
            return false;
        }
        match (&self.extra, &other.extra) {
            (Some(a), Some(b)) => match (a.as_ref(), b.as_ref()) {
                (ColdStyle::Full(_), ColdStyle::Full(_)) if Rc::ptr_eq(a, b) => true,
                (ColdStyle::Full(sa), ColdStyle::Full(sb)) => sa == sb,
                (ColdStyle::BoxModel(_), ColdStyle::BoxModel(_)) if Rc::ptr_eq(a, b) => {
                    self.hot_inline_eq(other)
                }
                (ColdStyle::BoxModel(ba), ColdStyle::BoxModel(bb)) => {
                    self.hot_inline_eq(other) && ba == bb
                }
                (ColdStyle::Full(sa), ColdStyle::BoxModel(_)) => other.eq_style_ignoring_whole(sa),
                (ColdStyle::BoxModel(_), ColdStyle::Full(sb)) => self.eq_style_ignoring_whole(sb),
            },
            (Some(a), None) => match a.as_ref() {
                ColdStyle::Full(sa) => other.eq_style_ignoring_whole(sa),
                ColdStyle::BoxModel(bm) => self.eq_box_model_with_inline(bm, other),
            },
            (None, Some(b)) => match b.as_ref() {
                ColdStyle::Full(sb) => self.eq_style_ignoring_whole(sb),
                ColdStyle::BoxModel(bm) => other.eq_box_model_with_inline(bm, self),
            },
            (None, None) => unreachable!(),
        }
    }
}

impl PartialEq<Style> for CompactStyle {
    #[inline(always)]
    fn eq(&self, other: &Style) -> bool {
        self.eq_style(other)
    }
}
