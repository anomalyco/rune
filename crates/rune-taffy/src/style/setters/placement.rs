//! Visibility and placement of a box in its parent layout.

use crate::style::*;

#[inline(always)]
fn is_definite_dim(d: Dimension) -> bool {
    let raw = d.into_raw();
    (raw.tag() == CompactLength::LENGTH_TAG || raw.tag() == CompactLength::PERCENT_TAG)
        && raw.value().is_finite()
}

fn split_box_placement_style(b: &mut Style) -> Style {
    let definite_main =
        is_definite_dim(b.size.height) || (is_definite_dim(b.flex_basis) && b.overflow.y == Overflow::Scroll);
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
    b.size = Size::auto();
    b.min_size = Size::zero();
    b.max_size = Size::auto();
    b.margin = Rect::zero();
    b.flex_grow = 1.0;
    b.flex_shrink = 1.0;
    b.flex_basis = if definite_main {
        Dimension::ZERO
    } else {
        Dimension::AUTO
    };
    b.align_self = None;
    b.justify_self = None;
    b.aspect_ratio = None;
    outer
}

impl CompactStyle {
    #[inline(always)]
    fn set_pos_absolute_bits(&mut self) {
        self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (2 << MODE_POS_SHIFT);
    }

    #[inline(always)]
    fn set_display_bits(&mut self, display: Display) {
        self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | encode_display(display);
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
                self.set_display_bits(Display::None);
            } else {
                self.modify_cold_preserve_display(|s| s.display = Display::None);
            }
        } else if self.is_hidden() {
            if !self.is_full() {
                self.set_display_bits(Display::Flex);
            } else {
                self.modify_cold_preserve_display(|s| {
                    s.display = if has_grid_container_fields(s) {
                        Display::Grid
                    } else {
                        Display::Flex
                    };
                });
            }
        }
    }

    /// In a grid, over columns `col..col + cols` and rows `row..row + rows` (0-based).
    #[inline(always)]
    pub fn set_grid_place(&mut self, col: usize, cols: usize, row: usize, rows: usize) {
        let at = |i: usize| (i.min(i16::MAX as usize - 1) + 1) as i16;
        let over = |n: usize| n.clamp(1, u16::MAX as usize) as u16;
        self.set_grid_lines(at(col), over(cols), at(row), over(rows));
    }

    #[inline(always)]
    pub fn set_grid_cell(&mut self, column: usize) {
        self.set_grid_lines(column as i16 + 1, 1, 1, 1);
    }

    /// Spans all explicit columns of a grid container (`grid-column: 1 / -1`) while leaving
    /// `grid-row` automatic so CSS Grid auto-placement puts the item on its own full row in
    /// document order.
    #[inline(always)]
    pub fn set_grid_column_full(&mut self) {
        if !self.is_full() {
            self.modify_box_model(|bm| {
                bm.grid_column = Line {
                    start: CompactGridPlacement::Line(1),
                    end: CompactGridPlacement::Line(-1),
                };
            });
        } else {
            self.modify_cold_preserve_display(|s| {
                s.grid_column = Line {
                    start: line(1),
                    end: line(-1),
                };
            });
        }
    }

    /// Places the item at 1-based lines `col` / `row`, spanning `cols` / `rows` tracks.
    #[inline(always)]
    fn set_grid_lines(&mut self, col: i16, cols: u16, row: i16, rows: u16) {
        if !self.is_full() {
            self.modify_box_model(|bm| {
                let at = |l, n| Line {
                    start: CompactGridPlacement::Line(l),
                    end: CompactGridPlacement::Span(n),
                };
                (bm.grid_column, bm.grid_row) = (at(col, cols), at(row, rows));
            });
        } else {
            self.modify_cold_preserve_display(|s| {
                let at = |l, n| Line {
                    start: line(l),
                    end: span(n),
                };
                (s.grid_column, s.grid_row) = (at(col, cols), at(row, rows));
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
            self.set_pos_absolute_bits();
            return;
        }
        if !self.is_full() {
            self.modify_box_model(|bm| bm.position = Position::Absolute);
        } else {
            self.sync_full(|s| s.position = Position::Absolute);
            self.set_pos_absolute_bits();
        }
    }

    #[inline(always)]
    pub fn set_absolute_inset(&mut self, inset: Rect<LengthPercentageAuto>) {
        if self.extra.is_none() && rect_is_auto_lpa(&inset) {
            self.set_pos_absolute_bits();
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
        self.modify_cold_preserve_display(|s| {
            s.position = Position::Absolute;
            s.inset = inset;
        });
    }

    /// Moves this style's outer box sizing and placement onto a fresh column wrapper style and
    /// resets this style's outer box to fill that column (`min_size: 0`, `flex: 1 1 0px` when
    /// the authored box had definite `height` or a vertical-scrolling definite `flex_basis`, else
    /// `flex: 1 1 auto` so horizontal scrollports and content-sized popovers still measure their
    /// content height). The wrapper keeps the overflow too, so a scroll viewport's wrapper is a
    /// scroll container: its automatic minimum size is zero and its content doesn't size the
    /// ancestors around it.
    pub fn take_box_placement(&mut self) -> Self {
        if self.extra.is_none() {
            let hidden = (self.mode_flags & MODE_DISPLAY_MASK) == encode_display(Display::None);
            let definite_height = ((self.len_tags >> 2) & 0b11) <= 1
                && f32::from_bits(self.size_vals[IDX_SIZE_H]).is_finite();
            let scrolls_y = decode_overflow(self.box_flags >> 6) == Overflow::Scroll;
            let keep_basis_zero =
                definite_height || ((self.mode_flags & MODE_BASIS_ZERO) != 0 && scrolls_y);
            let moved = MODE_POS_MASK | MODE_BASIS_ZERO;
            let mut outer = Self::rune_base(FlexDirection::Column);
            outer.size_vals = self.size_vals;
            outer.f16_vals[..4].copy_from_slice(&self.f16_vals[..4]);
            outer.len_tags = (outer.len_tags & !0x0FFF) | (self.len_tags & 0x0FFF);
            outer.flex_grow_f16 = self.flex_grow_f16;
            outer.flex_shrink_f16 = self.flex_shrink_f16;
            outer.mode_flags = (outer.mode_flags & !(MODE_DISPLAY_MASK | moved))
                | encode_display(if hidden { Display::None } else { Display::Flex })
                | (self.mode_flags & moved);
            outer.align_self_u8 = self.align_self_u8;
            outer.box_flags = (outer.box_flags & 0x0F) | (self.box_flags & 0xF0);

            self.size_vals = [0; 2];
            self.f16_vals[..4].fill(0);
            self.len_tags = (self.len_tags & 0xF000) | 0b0000_1010_0000_1010;
            self.flex_grow_f16 = ONE_F16;
            self.flex_shrink_f16 = ONE_F16;
            self.mode_flags = (self.mode_flags & !(MODE_DISPLAY_MASK | moved))
                | encode_display(Display::Flex)
                | (1 << MODE_POS_SHIFT)
                | if keep_basis_zero { MODE_BASIS_ZERO } else { 0 };
            self.align_self_u8 = ALIGN_SELF_NONE;
            return outer;
        }
        let whole = self.whole_rows();
        let Some(rc) = self.extra.take() else {
            unreachable!("checked self.extra.is_none() above");
        };
        let outer = match Rc::unwrap_or_clone(rc) {
            ColdStyle::Full(mut b) => {
                let outer = split_box_placement_style(&mut b);
                *self = Self::from_boxed_style_unhooked(b);
                outer
            }
            ColdStyle::BoxModel(bm) => {
                let mut b = self.box_model_to_style(&bm);
                let outer = split_box_placement_style(&mut b);
                *self = Self::from_style_unhooked(b);
                outer
            }
        };
        if whole {
            self.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
        }
        Self::from_style_unhooked(outer)
    }
}
