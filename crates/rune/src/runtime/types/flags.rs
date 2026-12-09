//! Bit-packed boolean and small-enum flags on [`super::Node`].
//!
//! Packs 26 single-byte fields into one `u32` (all 32 bits used) so `Node` stays packed in
//! 192 bytes (three 64-byte cache lines) without extra heap indirection.

use super::RowLayout;
use crate::el::{Pin, WindowDrag};
use crate::{ImePurpose, OptionAsAlt, ResizeEdge};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct NodeFlags(u32);

impl NodeFlags {
    const IN_ROW_SHIFT: u32 = 0;
    const IN_ROW_MASK: u32 = 0b11 << Self::IN_ROW_SHIFT;

    pub(in crate::runtime) const WIDTH_LEADS: u32 = 1 << 2;
    pub(in crate::runtime) const INSTANT_CHANGES: u32 = 1 << 3;
    pub(in crate::runtime) const ANIMATED_CHANGES: u32 = 1 << 4;
    pub(in crate::runtime) const INSTANT_ENTRANCES: u32 = 1 << 5;
    pub(in crate::runtime) const STREAMING: u32 = 1 << 6;
    pub(in crate::runtime) const WHOLE: u32 = 1 << 7;
    pub(in crate::runtime) const DIRECTED: u32 = 1 << 8;
    const PIN_PHYSICAL: u32 = 1 << 9;
    pub(in crate::runtime) const SCALE_TRACK: u32 = 1 << 10;
    pub(in crate::runtime) const GROUP_FADE: u32 = 1 << 11;
    pub(in crate::runtime) const VIRTUAL_MOUNT: u32 = 1 << 12;
    pub(in crate::runtime) const VIRTUAL_LIST: u32 = 1 << 13;
    pub(in crate::runtime) const VIRTUAL_ITEMS: u32 = 1 << 14;
    pub(in crate::runtime) const SELECTION_GROUP: u32 = 1 << 15;

    const WINDOW_DRAG_SHIFT: u32 = 16;
    const WINDOW_DRAG_MASK: u32 = 0b1111 << Self::WINDOW_DRAG_SHIFT;

    pub(in crate::runtime) const IME_CURSOR: u32 = 1 << 20;

    const OPT_ALT_SHIFT: u32 = 21;
    const OPT_ALT_MASK: u32 = 0b11 << Self::OPT_ALT_SHIFT;

    const IME_PURPOSE_SHIFT: u32 = 23;
    const IME_PURPOSE_MASK: u32 = 0b11 << Self::IME_PURPOSE_SHIFT;

    pub(in crate::runtime) const IN_FLOW: u32 = 1 << 25;
    pub(in crate::runtime) const COLLAPSING: u32 = 1 << 26;
    pub(in crate::runtime) const MOVED_STUB: u32 = 1 << 27;
    /// Flattened by the last commit rather than reused from a memo/virtual-list cache.
    pub(in crate::runtime) const REBUILT: u32 = 1 << 28;
    /// Subset of `REBUILT` whose paint epoch changed after `preserve_unchanged_epochs`.
    pub(in crate::runtime) const REPAINTED: u32 = 1 << 29;
    /// Inside an `El::freeze_while_selected(true)` subtree no `false` opts out of.
    pub(in crate::runtime) const FREEZE_WHILE_SELECTED: u32 = 1 << 30;
    /// Inside an `El::secure()` element or ancestor subtree.
    pub(in crate::runtime) const IN_SECURE: u32 = 1 << 31;

    const COMMIT_MARKS: u32 = Self::REBUILT | Self::REPAINTED;

    const MOVED_STUB_KEEP: u32 = Self::INSTANT_CHANGES
        | Self::ANIMATED_CHANGES
        | Self::INSTANT_ENTRANCES
        | Self::DIRECTED
        | Self::PIN_PHYSICAL
        | Self::SCALE_TRACK
        | Self::GROUP_FADE
        | Self::IN_FLOW
        | Self::FREEZE_WHILE_SELECTED
        | Self::IN_SECURE;

    #[inline(always)]
    pub(in crate::runtime) const fn moved_stub(old: Self) -> Self {
        Self((old.0 & Self::MOVED_STUB_KEEP) | Self::MOVED_STUB)
    }

    #[inline(always)]
    pub(in crate::runtime) const fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    pub(in crate::runtime) fn set(&mut self, bit: u32, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    #[inline(always)]
    pub(in crate::runtime) const fn same_for_epoch(self, other: Self) -> bool {
        (self.0 & !Self::COMMIT_MARKS) == (other.0 & !Self::COMMIT_MARKS)
    }

    #[inline(always)]
    pub(in crate::runtime) fn clear_commit_marks(&mut self) {
        self.0 &= !Self::COMMIT_MARKS;
    }

    #[inline(always)]
    pub(in crate::runtime) const fn in_row(self) -> RowLayout {
        match (self.0 & Self::IN_ROW_MASK) >> Self::IN_ROW_SHIFT {
            1 => RowLayout::Snaps,
            2 => RowLayout::Horizontal,
            _ => RowLayout::Free,
        }
    }

    #[inline(always)]
    pub(in crate::runtime) fn set_in_row(&mut self, row: RowLayout) {
        let bits = match row {
            RowLayout::Free => 0,
            RowLayout::Snaps => 1,
            RowLayout::Horizontal => 2,
        };
        self.0 = (self.0 & !Self::IN_ROW_MASK) | (bits << Self::IN_ROW_SHIFT);
    }

    #[inline(always)]
    pub(in crate::runtime) const fn pin(self) -> Pin {
        if self.has(Self::PIN_PHYSICAL) { Pin::Physical } else { Pin::Flowing }
    }

    #[inline(always)]
    pub(in crate::runtime) fn set_pin(&mut self, pin: Pin) {
        self.set(Self::PIN_PHYSICAL, matches!(pin, Pin::Physical));
    }

    #[inline(always)]
    pub(in crate::runtime) const fn window_drag(self) -> WindowDrag {
        match (self.0 & Self::WINDOW_DRAG_MASK) >> Self::WINDOW_DRAG_SHIFT {
            1 => WindowDrag::Drag,
            2 => WindowDrag::NoDrag,
            3 => WindowDrag::Resize(ResizeEdge::North),
            4 => WindowDrag::Resize(ResizeEdge::South),
            5 => WindowDrag::Resize(ResizeEdge::East),
            6 => WindowDrag::Resize(ResizeEdge::West),
            7 => WindowDrag::Resize(ResizeEdge::NorthEast),
            8 => WindowDrag::Resize(ResizeEdge::NorthWest),
            9 => WindowDrag::Resize(ResizeEdge::SouthEast),
            10 => WindowDrag::Resize(ResizeEdge::SouthWest),
            _ => WindowDrag::None,
        }
    }

    #[inline(always)]
    pub(in crate::runtime) fn set_window_drag(&mut self, drag: WindowDrag) {
        let bits = match drag {
            WindowDrag::None => 0,
            WindowDrag::Drag => 1,
            WindowDrag::NoDrag => 2,
            WindowDrag::Resize(ResizeEdge::North) => 3,
            WindowDrag::Resize(ResizeEdge::South) => 4,
            WindowDrag::Resize(ResizeEdge::East) => 5,
            WindowDrag::Resize(ResizeEdge::West) => 6,
            WindowDrag::Resize(ResizeEdge::NorthEast) => 7,
            WindowDrag::Resize(ResizeEdge::NorthWest) => 8,
            WindowDrag::Resize(ResizeEdge::SouthEast) => 9,
            WindowDrag::Resize(ResizeEdge::SouthWest) => 10,
        };
        self.0 = (self.0 & !Self::WINDOW_DRAG_MASK) | (bits << Self::WINDOW_DRAG_SHIFT);
    }

    #[inline(always)]
    pub(in crate::runtime) const fn ime_option_as_alt(self) -> OptionAsAlt {
        match (self.0 & Self::OPT_ALT_MASK) >> Self::OPT_ALT_SHIFT {
            1 => OptionAsAlt::Left,
            2 => OptionAsAlt::Right,
            3 => OptionAsAlt::Both,
            _ => OptionAsAlt::None,
        }
    }

    #[inline(always)]
    pub(in crate::runtime) fn set_ime_option_as_alt(&mut self, mode: OptionAsAlt) {
        let bits = match mode {
            OptionAsAlt::None => 0,
            OptionAsAlt::Left => 1,
            OptionAsAlt::Right => 2,
            OptionAsAlt::Both => 3,
        };
        self.0 = (self.0 & !Self::OPT_ALT_MASK) | (bits << Self::OPT_ALT_SHIFT);
    }

    #[inline(always)]
    pub(in crate::runtime) const fn ime_purpose(self) -> ImePurpose {
        match (self.0 & Self::IME_PURPOSE_MASK) >> Self::IME_PURPOSE_SHIFT {
            1 => ImePurpose::Password,
            2 => ImePurpose::Terminal,
            _ => ImePurpose::Normal,
        }
    }

    #[inline(always)]
    pub(in crate::runtime) fn set_ime_purpose(&mut self, purpose: ImePurpose) {
        let bits = match purpose {
            ImePurpose::Normal => 0,
            ImePurpose::Password => 1,
            ImePurpose::Terminal => 2,
        };
        self.0 = (self.0 & !Self::IME_PURPOSE_MASK) | (bits << Self::IME_PURPOSE_SHIFT);
    }
}
