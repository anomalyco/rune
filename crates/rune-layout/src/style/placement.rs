//! Visibility, grid placement, absolute positioning, and box-placement splitting.

use crate::geom::{Line, Rect};
use crate::length::{AUTO_GRID_LINE, Dimension, GridLine, GridPlacement, LengthPercentageAuto};
use crate::types::{Display, FlexDirection, Overflow, Position};

use super::overflow::pack_rect_lpa;
use super::half::ONE_F16;
use super::*;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn is_definite_dim(d: Dimension) -> bool {
    let raw = d.into_raw();
    (raw.is_length() || raw.is_percent()) && raw.value().is_finite()
}

impl LayoutStyle {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_pos_absolute_bits(&mut self) {
        self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (2 << MODE_POS_SHIFT);
    }

    /// Toggles `Display::None` in `O(1)` without touching `Rc<ColdStyle>`.
    /// Restores `Display::Grid` / `Block` / `FlowRoot` / `Flex` when unhidden.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_hidden(&mut self, hidden: bool) {
        let cur = self.mode_flags & MODE_DISPLAY_MASK;
        let next = if hidden {
            match cur {
                DISP_FLEX => DISP_NONE_WAS_FLEX,
                DISP_GRID => DISP_NONE_WAS_GRID,
                DISP_BLOCK => DISP_NONE_WAS_BLOCK,
                DISP_FLOW_ROOT => DISP_NONE_WAS_FLOW_ROOT,
                already => already,
            }
        } else {
            match cur {
                DISP_NONE_WAS_FLEX => DISP_FLEX,
                DISP_NONE_WAS_GRID => DISP_GRID,
                DISP_NONE_WAS_BLOCK => DISP_BLOCK,
                DISP_NONE_WAS_FLOW_ROOT => DISP_FLOW_ROOT,
                already => already,
            }
        };
        self.mode_flags = (self.mode_flags & !MODE_DISPLAY_MASK) | next;
    }

    /// Places a grid item over columns `col..col + cols` and rows `row..row + rows` (0-based).
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_place(&mut self, col: usize, cols: usize, row: usize, rows: usize) {
        let at = |i: usize| (i.min(i16::MAX as usize - 1) + 1) as i16;
        let over = |n: usize| n.clamp(1, u16::MAX as usize) as u16;
        self.set_grid_lines(at(col), over(cols), at(row), over(rows));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_cell(&mut self, column: usize) {
        self.set_grid_place(column, 1, 0, 1);
    }

    /// Spans all explicit columns (`grid-column: 1 / -1`) while leaving `grid-row: auto`.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_column_full(&mut self) {
        self.modify_bm(|bm| {
            bm.grid_column = Line {
                start: GridPlacement::Line(GridLine(1)),
                end: GridPlacement::Line(GridLine(-1)),
            };
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_column(&mut self, col: Line<GridPlacement>) {
        if self.extra.is_none() && col == AUTO_GRID_LINE { return; }
        self.modify_bm(|bm| bm.grid_column = col);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_grid_row(&mut self, row: Line<GridPlacement>) {
        if self.extra.is_none() && row == AUTO_GRID_LINE { return; }
        self.modify_bm(|bm| bm.grid_row = row);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn set_grid_lines(&mut self, col: i16, cols: u16, row: i16, rows: u16) {
        let at = |l, n| Line {
            start: GridPlacement::Line(GridLine(l)),
            end: GridPlacement::Span(n),
        };
        self.modify_bm(|bm| {
            bm.grid_column = at(col, cols);
            bm.grid_row = at(row, rows);
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_position(&mut self, pos: Position) {
        if self.extra.is_none() && let Some(code) = encode_position(pos) {
            self.mode_flags = (self.mode_flags & !MODE_POS_MASK) | (code << MODE_POS_SHIFT);
            return;
        }
        self.modify_bm(|bm| bm.set_position(pos));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_position_absolute(&mut self) {
        let already_abs = self.bm().is_some_and(|bm| bm.position() == Position::Absolute);
        if self.extra.is_none() || already_abs {
            self.set_pos_absolute_bits();
            return;
        }
        self.modify_bm(|bm| bm.set_position(Position::Absolute));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_absolute_inset(&mut self, inset: Rect<LengthPercentageAuto>) {
        if self.extra.is_none() && rect_is_auto_lpa(&inset) {
            self.set_pos_absolute_bits();
            return;
        }
        let (vals, tags) = pack_rect_lpa(&inset).unwrap_or(([0; 4], 0xAA));
        self.modify_bm(|bm| {
            bm.set_position(Position::Absolute);
            bm.set_inset_raw(vals, tags);
        });
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_inset(&mut self, inset: Rect<LengthPercentageAuto>) {
        if self.extra.is_none() && rect_is_auto_lpa(&inset) {
            return;
        }
        let (vals, tags) = pack_rect_lpa(&inset).unwrap_or(([0; 4], 0xAA));
        self.modify_bm(|bm| bm.set_inset_raw(vals, tags));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_margin(&mut self, margin: Rect<LengthPercentageAuto>) {
        let (vals, tags) = pack_rect_lpa(&margin).unwrap_or(([0; 4], 0));
        if self.extra.is_none() && vals == [0; 4] && tags == 0 {
            return;
        }
        self.modify_bm(|bm| bm.set_margin_raw(vals, tags));
    }

    /// Moves this style's outer box sizing and placement onto a fresh column wrapper style and
    /// resets this style's outer box to fill that column.
    pub fn take_box_placement(&mut self) -> Self {
        let prev_disp_bits = self.mode_flags & MODE_DISPLAY_MASK;
        if self.extra.is_none() {
            let hidden = prev_disp_bits >= DISP_NONE_WAS_FLEX;
            let inner_disp_bits = match prev_disp_bits {
                DISP_GRID | DISP_NONE_WAS_GRID => DISP_GRID,
                DISP_BLOCK | DISP_NONE_WAS_BLOCK => DISP_BLOCK,
                DISP_FLOW_ROOT | DISP_NONE_WAS_FLOW_ROOT => DISP_FLOW_ROOT,
                _ => DISP_FLEX,
            };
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
                | inner_disp_bits
                | (1 << MODE_POS_SHIFT)
                | if keep_basis_zero { MODE_BASIS_ZERO } else { 0 };
            self.align_self_u8 = ALIGN_SELF_NONE;
            return outer;
        }
        let whole = self.whole_rows();
        let mut b = self.to_style();
        let was_grid = self.extra.as_deref().is_some_and(ColdStyle::has_grid_fields);
        let definite_main = is_definite_dim(b.size.height)
            || (is_definite_dim(b.flex_basis) && b.overflow.y == Overflow::Scroll);
        let outer = crate::types::Style {
            display: if b.display == Display::None { Display::None } else { Display::Flex },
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
            grid_row: core::mem::replace(&mut b.grid_row, AUTO_GRID_LINE),
            grid_column: core::mem::replace(&mut b.grid_column, AUTO_GRID_LINE),
            ..crate::types::Style::DEFAULT
        };
        if b.display == Display::None {
            b.display = if was_grid || prev_disp_bits == DISP_NONE_WAS_GRID {
                Display::Grid
            } else {
                match prev_disp_bits {
                    DISP_NONE_WAS_BLOCK => Display::Block,
                    DISP_NONE_WAS_FLOW_ROOT => Display::FlowRoot,
                    _ => Display::Flex,
                }
            };
        }
        b.position = Position::Relative;
        b.inset = Rect {
            left: LengthPercentageAuto::AUTO,
            right: LengthPercentageAuto::AUTO,
            top: LengthPercentageAuto::AUTO,
            bottom: LengthPercentageAuto::AUTO,
        };
        b.size = crate::geom::Size { width: Dimension::AUTO, height: Dimension::AUTO };
        b.min_size = crate::geom::Size {
            width: LengthPercentageAuto::ZERO,
            height: LengthPercentageAuto::ZERO,
        };
        b.max_size = crate::geom::Size {
            width: LengthPercentageAuto::AUTO,
            height: LengthPercentageAuto::AUTO,
        };
        b.margin = Rect {
            left: LengthPercentageAuto::ZERO,
            right: LengthPercentageAuto::ZERO,
            top: LengthPercentageAuto::ZERO,
            bottom: LengthPercentageAuto::ZERO,
        };
        b.flex_grow = 1.0;
        b.flex_shrink = 1.0;
        b.flex_basis = if definite_main { Dimension::ZERO } else { Dimension::AUTO };
        b.align_self = None;
        b.justify_self = None;
        b.aspect_ratio = None;
        *self = Self::from_style_unhooked(b);
        if whole {
            self.justify_content_u8 |= JUSTIFY_WHOLE_ROWS;
        }
        Self::from_style_unhooked(outer)
    }

}