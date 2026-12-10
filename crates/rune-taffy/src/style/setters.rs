//! Builder setters for [`CompactStyle`].

use super::*;

type TemplateTrack = GridTemplateComponent<<Style as CoreStyle>::CustomIdent>;

fn build_grid_tracks(tracks: &[(f32, f32)]) -> Vec<TemplateTrack> {
    tracks
        .iter()
        .map(|&(min, share)| {
            let min = if min.is_finite() { min.max(0.0) } else { 0.0 };
            if share.is_finite() && share > 0.0 {
                minmax(length(min), fr(share))
            } else {
                length(min)
            }
        })
        .collect()
}

fn build_auto_tracks(count: RepetitionCount, min_size: f32) -> Vec<TemplateTrack> {
    if min_size.is_finite() && min_size > 0.0 {
        vec![repeat(count, vec![minmax(length(min_size), fr(1.0))])]
    } else {
        vec![fr(1.0)]
    }
}

fn split_box_placement_style(b: &mut Style) -> Style {
    let restore = (b.display == Display::None).then(|| {
        if has_grid_container_fields(b) {
            Display::Grid
        } else {
            Display::Flex
        }
    });
    let auto_grid_line = || Line {
        start: GridPlacement::Auto,
        end: GridPlacement::Auto,
    };
    let outer = Style {
        display: if b.display == Display::None {
            Display::None
        } else {
            Display::Flex
        },
        flex_direction: FlexDirection::Column,
        overflow: b.overflow,
        flex_shrink: b.flex_shrink,
        flex_grow: b.flex_grow,
        flex_basis: b.flex_basis,
        position: b.position,
        inset: b.inset,
        size: b.size,
        min_size: b.min_size,
        max_size: b.max_size,
        margin: b.margin,
        align_self: b.align_self,
        justify_self: b.justify_self,
        aspect_ratio: b.aspect_ratio,
        grid_row: core::mem::replace(&mut b.grid_row, auto_grid_line()),
        grid_column: core::mem::replace(&mut b.grid_column, auto_grid_line()),
        ..Style::DEFAULT
    };
    if let Some(d) = restore {
        b.display = d;
    }
    b.position = Position::Relative;
    b.inset = Rect::auto();
    b.size = Size {
        width: Dimension::AUTO,
        height: Dimension::AUTO,
    };
    b.min_size = Size {
        width: LengthPercentageAuto::ZERO,
        height: LengthPercentageAuto::ZERO,
    };
    b.max_size = Size {
        width: LengthPercentageAuto::AUTO,
        height: LengthPercentageAuto::AUTO,
    };
    b.margin = Rect::zero();
    b.flex_grow = 1.0;
    b.flex_shrink = 1.0;
    b.flex_basis = Dimension::AUTO;
    b.align_self = None;
    b.justify_self = None;
    b.aspect_ratio = None;
    outer
}

macro_rules! compact_setters {
    (dim: $( $name:ident($ty:ty) => ($idx:ident, $field:ident . $axis:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, d: $ty) {
                self.set_dim_slot($idx, d.into_raw(), |s| s.$field.$axis = d);
            }
        )*
    };
    (pad: $( $name:ident => ($idx:ident, $bit:expr, $side:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, p: f32) {
                if !self.is_full() {
                    self.vals[$idx] = p.to_bits();
                    self.len_tags &= !(1 << $bit);
                } else {
                    self.modify_cold(|s| s.padding.$side = LengthPercentage::length(p));
                }
            }
        )*
    };
    (bf16: $( $name:ident => ($hot:ident, $cold:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, v: f32) {
                if self.extra.is_none()
                    && let Some(b) = pack_bf16_exact(v)
                {
                    self.$hot = b;
                    return;
                }
                if !self.is_full() {
                    self.modify_box_model(|bm| bm.$cold = v);
                } else {
                    self.modify_cold(|s| s.$cold = v);
                }
            }
        )*
    };
    (sync: $( $name:ident($ty:ty) => ($hot:ident $(& $mask:expr)?, $pack:ident, $cold:ident); )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, v: $ty) {
                self.$hot = $( (self.$hot & $mask) | )? $pack(v);
                if let Some(arc) = &mut self.extra
                    && matches!(arc.as_ref(), ColdStyle::Full(_))
                {
                    let ColdStyle::Full(s) = Arc::make_mut(arc) else {
                        unreachable!();
                    };
                    s.$cold = v;
                }
            }
        )*
    };
    (cold_bm: $( $(#[$meta:meta])* $name:ident($v:ident: $ty:ty) if $is_default:expr => ($bm:ident => $bm_set:expr, $field:ident); )*) => {
        $(
            $(#[$meta])*
            #[inline(always)]
            pub fn $name(&mut self, $v: $ty) {
                if self.extra.is_none() && $is_default {
                    return;
                }
                if !self.is_full() {
                    self.modify_box_model(|$bm| $bm_set);
                } else {
                    self.modify_cold(|s| s.$field = $v);
                }
            }
        )*
    };
    (margin: $( $name:ident => $( ($side:ident, $idx:expr) ),+; )*) => {
        $(
            #[inline(always)]
            pub fn $name(&mut self, m: f32) {
                if self.extra.is_none() && m == 0.0 {
                    return;
                }
                if !self.is_full() {
                    self.modify_box_model(|bm| { $( bm.set_margin_side($idx, m); )+ });
                } else {
                    let v = LengthPercentageAuto::length(m);
                    self.modify_cold(|s| { $( s.margin.$side = v; )+ });
                }
            }
        )*
    };
    (grid_axis: $( ($field:ident, $equal:ident, $grid:ident, $tracks:ident, $fit:ident, $fill:ident, $axis:literal, $other:literal); )*) => {
        $(
            #[inline(always)]
            pub fn $equal(&mut self, n: usize) {
                self.modify_grid_preserve_hidden(|s| s.$field = vec![fr(1.0); n.max(1)]);
            }
            #[doc = concat!("A grid of these ", $axis, ", each `(min, share)`: `minmax(min, share fr)`, or exactly `min`\nwith no share. Existing ", $other, " tracks are preserved (or remain automatic).")]
            #[inline(always)]
            pub fn $grid(&mut self, tracks: &[(f32, f32)]) {
                self.modify_grid_preserve_hidden(|s| s.$field = build_grid_tracks(tracks));
            }
            #[doc = concat!("A grid of these ", $axis, " using full CSS Grid [`TrackSizingFunction`]s (`auto`,\n`min-content`, `max-content`, `fit-content`, `fr`, fixed lengths, or `minmax`). Existing\n", $other, " tracks are preserved (or remain automatic).")]
            #[inline(always)]
            pub fn $tracks(&mut self, tracks: &[TrackSizingFunction]) {
                self.modify_cold(|s| {
                    s.display = Display::Grid;
                    s.$field = tracks.iter().copied().map(GridTemplateComponent::Single).collect();
                });
            }
            #[inline(always)]
            pub fn $fit(&mut self, min_size: f32) {
                self.modify_grid_preserve_hidden(|s| s.$field = build_auto_tracks(RepetitionCount::AutoFit, min_size));
            }
            #[inline(always)]
            pub fn $fill(&mut self, min_size: f32) {
                self.modify_grid_preserve_hidden(|s| s.$field = build_auto_tracks(RepetitionCount::AutoFill, min_size));
            }
        )*
    };
}

impl CompactStyle {
    #[inline(always)]
    fn set_dim_slot(&mut self, idx: usize, raw: CompactLength, cold_set: impl FnOnce(&mut Style)) {
        if !self.is_full() {
            let (v, t) = pack_raw_len(raw);
            if let Some(code) = encode_dim_tag(t) {
                self.vals[idx] = v;
                let shift = idx * 2;
                self.len_tags = (self.len_tags & !(0b11 << shift)) | (code << shift);
                return;
            }
        }
        self.modify_cold(cold_set);
    }

    #[inline(always)]
    fn modify_grid_preserve_hidden(&mut self, f: impl FnOnce(&mut Style)) {
        self.modify_cold(|s| {
            if s.display != Display::None {
                s.display = Display::Grid;
            }
            f(s);
        });
    }

    compact_setters! {
        dim:
        set_width(Dimension) => (IDX_SIZE_W, size.width);
        set_height(Dimension) => (IDX_SIZE_H, size.height);
        set_min_width(LengthPercentageAuto) => (IDX_MIN_W, min_size.width);
        set_min_height(LengthPercentageAuto) => (IDX_MIN_H, min_size.height);
        set_max_width(LengthPercentageAuto) => (IDX_MAX_W, max_size.width);
        set_max_height(LengthPercentageAuto) => (IDX_MAX_H, max_size.height);
    }

    #[inline(always)]
    pub fn set_size(&mut self, size: Size<Dimension>) {
        self.set_width(size.width);
        self.set_height(size.height);
    }

    compact_setters! {
        pad:
        set_pad_left => (IDX_PAD_L, 12, left);
        set_pad_right => (IDX_PAD_R, 13, right);
        set_pad_top => (IDX_PAD_T, 14, top);
        set_pad_bottom => (IDX_PAD_B, 15, bottom);
    }

    #[inline(always)]
    pub fn set_padding_all(&mut self, p: f32) {
        if !self.is_full() {
            self.vals[IDX_PAD_L..=IDX_PAD_B].fill(p.to_bits());
            self.len_tags &= !0xF000;
        } else {
            let lp = LengthPercentage::length(p);
            self.modify_cold(|s| {
                s.padding = Rect {
                    left: lp,
                    right: lp,
                    top: lp,
                    bottom: lp,
                };
            });
        }
    }

    #[inline(always)]
    pub fn set_gap(&mut self, column: f32, row: f32) {
        if self.extra.is_none()
            && let (Some(cw), Some(rh)) = (pack_bf16_exact(column), pack_bf16_exact(row))
        {
            self.gap_w_bf16 = cw;
            self.gap_h_bf16 = rh;
            self.mode_flags &= !(MODE_GAP_W_PCT | MODE_GAP_H_PCT);
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| bm.set_gap_lengths(column, row));
        } else {
            self.modify_cold(|s| {
                s.gap = Size {
                    width: LengthPercentage::length(column),
                    height: LengthPercentage::length(row),
                };
            });
        }
    }

    #[inline(always)]
    pub fn set_grow(&mut self, g: f32) {
        if self.extra.is_none()
            && let Some(gb) = pack_bf16_exact(g)
        {
            self.flex_grow_bf16 = gb;
            self.flex_shrink_bf16 = ONE_BF16;
            self.mode_flags |= MODE_BASIS_ZERO;
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| {
                bm.flex_grow = g;
                bm.flex_shrink = 1.0;
                bm.set_flex_basis_raw(0, 0);
            });
        } else {
            self.modify_cold(|s| {
                s.flex_grow = g;
                s.flex_shrink = 1.0;
                s.flex_basis = Dimension::ZERO;
            });
        }
    }

    compact_setters! {
        bf16:
        set_flex_grow => (flex_grow_bf16, flex_grow);
        set_flex_shrink => (flex_shrink_bf16, flex_shrink);
    }

    #[inline(always)]
    pub fn set_flex_basis(&mut self, basis: Dimension) {
        let (bits, tag) = pack_raw_len(basis.into_raw());
        if self.extra.is_none() {
            if tag as usize == CompactLength::AUTO_TAG {
                self.mode_flags &= !MODE_BASIS_ZERO;
                return;
            }
            if tag as usize == CompactLength::LENGTH_TAG && bits == 0 {
                self.mode_flags |= MODE_BASIS_ZERO;
                return;
            }
        }
        if !self.is_full()
            && let Some(code) = encode_dim_tag(tag)
        {
            self.modify_box_model(|bm| bm.set_flex_basis_raw(bits, code));
            return;
        }
        self.modify_cold(|s| s.flex_basis = basis);
    }

    #[inline(always)]
    pub fn set_flex_wrap(&mut self, wrap: FlexWrap) {
        if let Some(code) = encode_wrap(wrap) {
            self.box_flags = (self.box_flags & !(0b11 << 2)) | (code << 2);
            if let Some(arc) = &mut self.extra
                && matches!(arc.as_ref(), ColdStyle::Full(_))
            {
                let ColdStyle::Full(s) = Arc::make_mut(arc) else {
                    unreachable!();
                };
                s.flex_wrap = wrap;
            }
            return;
        }
        self.modify_cold(|s| s.flex_wrap = wrap);
    }

    #[inline(always)]
    pub fn set_overflow(&mut self, x: Overflow, y: Overflow) {
        self.box_flags =
            (self.box_flags & 0x0F) | (encode_overflow(x) << 4) | (encode_overflow(y) << 6);
        if let Some(arc) = &mut self.extra
            && matches!(arc.as_ref(), ColdStyle::Full(_))
        {
            let ColdStyle::Full(s) = Arc::make_mut(arc) else {
                unreachable!();
            };
            s.overflow = Point { x, y };
        }
    }

    compact_setters! {
        sync:
        set_flex_direction(FlexDirection) => (box_flags & !0b11, encode_dir, flex_direction);
        set_align_items(AlignItems) => (align_items_u8, pack_align_items, align_items);
        set_align_self(Option<AlignSelf>) => (align_self_u8, pack_align_self, align_self);
        set_justify_content(JustifyContent) => (justify_content_u8 & JUSTIFY_WHOLE_ROWS, pack_align_content, justify_content);
        set_align_content(AlignContent) => (align_content_u8, pack_align_content, align_content);
    }

    compact_setters! {
        cold_bm:
        set_justify_items(j: JustifyItems) if j == JustifyItems::NORMAL => (bm => bm.justify_items_u8 = pack_align_items(j), justify_items);
        set_justify_self(j: Option<JustifySelf>) if j.is_none() => (bm => bm.justify_self_u8 = pack_align_self(j), justify_self);
        set_grid_auto_flow(flow: GridAutoFlow) if flow == GridAutoFlow::Row => (bm => bm.grid_auto_flow = flow, grid_auto_flow);
        set_aspect_ratio(ratio: Option<f32>) if ratio.is_none() => (bm => bm.aspect_ratio = ratio, aspect_ratio);
        /// Sets CSS `contain` flags (e.g. `Contain::LAYOUT`, `Contain::PAINT`, `Contain::CONTENT`).
        set_contain(contain: Contain) if contain == Contain::NONE => (bm => bm.contain = contain, contain);
    }

    #[inline(always)]
    pub fn set_whole_rows(&mut self) {
        self.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
    }

    /// Toggles `Display::None` without disturbing existing flex or grid tracks.
    ///
    /// Restoring from `Display::None` recovers `Display::Grid` when grid container tracks or
    /// areas are configured, and `Display::Flex` otherwise. Calling `set_hidden(false)` on a
    /// non-hidden style is a no-op.
    #[inline(always)]
    pub fn set_hidden(&mut self, hidden: bool) {
        if hidden {
            if !self.is_full() {
                self.mode_flags =
                    (self.mode_flags & !MODE_DISPLAY_MASK) | encode_display(Display::None);
            } else {
                self.modify_cold(|s| s.display = Display::None);
            }
        } else if self.is_hidden() {
            if !self.is_full() {
                self.mode_flags =
                    (self.mode_flags & !MODE_DISPLAY_MASK) | encode_display(Display::Flex);
            } else {
                self.modify_cold(|s| {
                    s.display = if has_grid_container_fields(s) {
                        Display::Grid
                    } else {
                        Display::Flex
                    };
                });
            }
        }
    }

    compact_setters! {
        grid_axis:
        (grid_template_columns, set_equal_columns, set_grid_columns, set_grid_column_tracks, set_auto_fit_columns, set_auto_fill_columns, "columns", "row");
        (grid_template_rows, set_equal_rows, set_grid_rows, set_grid_row_tracks, set_auto_fit_rows, set_auto_fill_rows, "rows", "column");
    }

    /// In a grid, over columns `col..col + cols` and rows `row..row + rows` (0-based).
    #[inline(always)]
    pub fn set_grid_place(&mut self, col: usize, cols: usize, row: usize, rows: usize) {
        let at = |i: usize| (i.min(i16::MAX as usize - 1) + 1) as i16;
        let over = |n: usize| n.clamp(1, u16::MAX as usize) as u16;
        if !self.is_full() {
            self.modify_box_model(|bm| {
                bm.grid_column = Line {
                    start: CompactGridPlacement::Line(at(col)),
                    end: CompactGridPlacement::Span(over(cols)),
                };
                bm.grid_row = Line {
                    start: CompactGridPlacement::Line(at(row)),
                    end: CompactGridPlacement::Span(over(rows)),
                };
            });
        } else {
            self.modify_cold(|s| {
                s.grid_column = Line {
                    start: line(at(col)),
                    end: span(over(cols)),
                };
                s.grid_row = Line {
                    start: line(at(row)),
                    end: span(over(rows)),
                };
            });
        }
    }

    #[inline(always)]
    pub fn set_grid_cell(&mut self, column: usize) {
        if !self.is_full() {
            self.modify_box_model(|bm| {
                bm.grid_column = Line {
                    start: CompactGridPlacement::Line(column as i16 + 1),
                    end: CompactGridPlacement::Span(1),
                };
                bm.grid_row = Line {
                    start: CompactGridPlacement::Line(1),
                    end: CompactGridPlacement::Span(1),
                };
            });
        } else {
            self.modify_cold(|s| {
                s.grid_column = Line {
                    start: line(column as i16 + 1),
                    end: span(1),
                };
                s.grid_row = Line {
                    start: line(1),
                    end: span(1),
                };
            });
        }
    }

    #[inline(always)]
    pub fn set_position_absolute(&mut self) {
        let already_abs_bm = matches!(
            self.extra.as_deref(),
            Some(ColdStyle::BoxModel(bm)) if bm.position == Position::Absolute
        );
        if self.extra.is_none() || already_abs_bm {
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (2 << MODE_POS_SHIFT);
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| bm.position = Position::Absolute);
        } else {
            if let Some(arc) = &mut self.extra {
                let ColdStyle::Full(s) = Arc::make_mut(arc) else {
                    unreachable!();
                };
                s.position = Position::Absolute;
            }
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (2 << MODE_POS_SHIFT);
        }
    }

    #[inline(always)]
    pub fn set_absolute_inset(&mut self, inset: Rect<LengthPercentageAuto>) {
        if self.extra.is_none() && rect_is_auto_lpa(&inset) {
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (2 << MODE_POS_SHIFT);
            return;
        }
        if !self.is_full()
            && let Some((vals, tags)) = pack_rect_lpa(&inset)
        {
            self.modify_box_model(|bm| {
                bm.position = Position::Absolute;
                bm.set_inset_raw(vals, tags);
            });
            return;
        }
        self.modify_cold(|s| {
            s.position = Position::Absolute;
            s.inset = inset;
        });
    }

    /// Border widths in points, `[top, right, bottom, left]`, which the box's padding and
    /// content lay out inside.
    #[inline(always)]
    pub fn set_border(&mut self, [top, right, bottom, left]: [f32; 4]) {
        if self.extra.is_none() && top == 0.0 && right == 0.0 && bottom == 0.0 && left == 0.0 {
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| bm.set_border_lengths([left, right, top, bottom]));
            return;
        }
        let l = LengthPercentage::length;
        self.modify_cold(|s| {
            s.border = Rect {
                left: l(left),
                right: l(right),
                top: l(top),
                bottom: l(bottom),
            };
        });
    }

    compact_setters! {
        margin:
        set_margin_left => (left, 0);
        set_margin_right => (right, 1);
        set_margin_top => (top, 2);
        set_margin_bottom => (bottom, 3);
        set_margin_x => (left, 0), (right, 1);
        set_margin_y => (top, 2), (bottom, 3);
    }

    /// Moves this style's outer box sizing and placement onto a fresh column wrapper style and
    /// resets this style's outer box to fill that column (`flex: 1 1 auto`, `min_size: 0`). The
    /// wrapper keeps the overflow too, so a scroll viewport's wrapper is a scroll container: its
    /// automatic minimum size is zero and its content doesn't size the ancestors around it.
    pub fn take_box_placement(&mut self) -> Self {
        if self.extra.is_none() {
            let hidden = (self.mode_flags & MODE_DISPLAY_MASK) == encode_display(Display::None);
            let mut outer = Self::rune_base(FlexDirection::Column);
            outer.vals[..6].copy_from_slice(&self.vals[..6]);
            outer.len_tags = (outer.len_tags & !0x0FFF) | (self.len_tags & 0x0FFF);
            outer.flex_grow_bf16 = self.flex_grow_bf16;
            outer.flex_shrink_bf16 = self.flex_shrink_bf16;
            outer.mode_flags = (outer.mode_flags
                & !(MODE_DISPLAY_MASK | MODE_POS_MASK | MODE_BASIS_ZERO))
                | (if hidden {
                    encode_display(Display::None)
                } else {
                    encode_display(Display::Flex)
                })
                | (self.mode_flags & (MODE_POS_MASK | MODE_BASIS_ZERO));
            outer.align_self_u8 = self.align_self_u8;
            outer.box_flags = (outer.box_flags & 0x0F) | (self.box_flags & 0xF0);

            self.vals[..6].fill(0);
            self.len_tags = (self.len_tags & 0xF000) | 0b0000_1010_0000_1010;
            self.flex_grow_bf16 = ONE_BF16;
            self.flex_shrink_bf16 = ONE_BF16;
            self.mode_flags = (self.mode_flags
                & !(MODE_DISPLAY_MASK | MODE_POS_MASK | MODE_BASIS_ZERO))
                | encode_display(Display::Flex)
                | (1 << MODE_POS_SHIFT);
            self.align_self_u8 = ALIGN_SELF_NONE;
            return outer;
        }
        let whole = self.whole_rows();
        let Some(arc) = self.extra.take() else {
            unreachable!("checked self.extra.is_none() above");
        };
        let outer = match Arc::try_unwrap(arc) {
            Ok(ColdStyle::Full(mut b)) => {
                let outer = split_box_placement_style(&mut b);
                *self = Self::from_boxed_style(b);
                outer
            }
            Ok(ColdStyle::BoxModel(bm)) => {
                let mut b = self.box_model_to_style(&bm);
                let outer = split_box_placement_style(&mut b);
                *self = Self::from_style(b);
                outer
            }
            Err(shared) => match shared.as_ref() {
                ColdStyle::Full(boxed) => {
                    let mut b = boxed.clone();
                    let outer = split_box_placement_style(&mut b);
                    *self = Self::from_boxed_style(b);
                    outer
                }
                ColdStyle::BoxModel(bm) => {
                    let mut b = self.box_model_to_style(bm);
                    let outer = split_box_placement_style(&mut b);
                    *self = Self::from_style(b);
                    outer
                }
            },
        };
        if whole {
            self.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
        }
        Self::from_style(outer)
    }
}
