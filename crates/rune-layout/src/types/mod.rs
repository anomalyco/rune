//! CSS layout enums, solver I/O records, and expanded [`Style`].

mod io;
mod style;

pub use io::*;
pub use style::Style;

use core::ops::{BitAnd, BitOr, BitOrAssign};

/// Opaque node handle matching [`crate::SlotId`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct NodeId(u64);

impl NodeId {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl From<NodeId> for u64 {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(id: NodeId) -> Self {
        id.0
    }
}

impl From<u64> for NodeId {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl From<usize> for NodeId {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(id: usize) -> Self {
        Self(id as u64)
    }
}

impl From<NodeId> for usize {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(id: NodeId) -> Self {
        id.0 as usize
    }
}

/// CSS `display` mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Display {
    #[default]
    Flex = 0,
    Block = 1,
    Grid = 2,
    FlowRoot = 3,
    None = 4,
}

/// Whether a node generates a layout box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BoxGenerationMode {
    #[default]
    Normal = 0,
    None = 1,
}

/// CSS `position` scheme.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Position {
    #[default]
    Static = 0,
    Relative = 1,
    Absolute = 2,
    Fixed = 3,
    Sticky = 4,
}

impl Position {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_out_of_flow(self) -> bool {
        matches!(self, Self::Absolute | Self::Fixed)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_positioned(self) -> bool {
        !matches!(self, Self::Static)
    }
}

/// CSS `overflow` per axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Overflow {
    #[default]
    Visible = 0,
    Clip = 1,
    Hidden = 2,
    Scroll = 3,
}

impl Overflow {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_scroll_container(self) -> bool {
        matches!(self, Self::Hidden | Self::Scroll)
    }
}

/// CSS `box-sizing`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BoxSizing {
    #[default]
    BorderBox = 0,
    ContentBox = 1,
}

/// Inline base writing direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Direction {
    #[default]
    Ltr = 0,
    Rtl = 1,
}

impl Direction {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }
}

/// Legacy block `text-align` used by `Display::Block` / `FlowRoot`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TextAlign {
    #[default]
    Auto = 0,
    LegacyLeft = 1,
    LegacyRight = 2,
    LegacyCenter = 3,
}

/// CSS `contain` bitflags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Contain(u8);

impl Contain {
    pub const NONE: Self = Self(0);
    pub const SIZE: Self = Self(1 << 0);
    pub const INLINE_SIZE: Self = Self(1 << 1);
    pub const LAYOUT: Self = Self(1 << 2);
    pub const STYLE: Self = Self(1 << 3);
    pub const PAINT: Self = Self(1 << 4);
    pub const CONTENT: Self = Self(Self::LAYOUT.0 | Self::PAINT.0 | Self::STYLE.0);
    pub const STRICT: Self = Self(Self::SIZE.0 | Self::CONTENT.0);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::STRICT.0)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn suppresses_baseline(self) -> bool {
        self.contains(Self::LAYOUT)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn contains_scrollable_overflow(self) -> bool {
        self.contains(Self::PAINT)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn establishes_containing_block(self) -> bool {
        self.contains(Self::LAYOUT) || self.contains(Self::PAINT)
    }
}

impl BitOr for Contain {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
}
impl BitOrAssign for Contain {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
}
impl BitAnd for Contain {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
}

/// CSS Box Alignment overflow position safety modifier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AlignmentSafety {
    #[default]
    Default = 0,
    Unsafe = 1,
    Safe = 2,
    /// Clamps a centred item's border box inside `[0, line_cross_size]` after applying
    /// cross-axis margins (falling back to `0` when the border box itself is wider).
    Clamp = 3,
}

/// Self/item alignment keyword.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AlignItemsKeyword {
    #[default]
    Normal = 0,
    Start = 1,
    End = 2,
    FlexStart = 3,
    FlexEnd = 4,
    SelfStart = 5,
    SelfEnd = 6,
    Center = 7,
    Baseline = 8,
    Stretch = 9,
}

/// Self/item alignment keyword paired with safety modifier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AlignItems {
    pub keyword: AlignItemsKeyword,
    pub safety: AlignmentSafety,
}

pub type AlignSelf = AlignItems;
pub type JustifyItems = AlignItems;
pub type JustifySelf = AlignItems;

impl AlignItems {
    pub const NORMAL: Self = Self::new(AlignItemsKeyword::Normal);
    pub const START: Self = Self::new(AlignItemsKeyword::Start);
    pub const END: Self = Self::new(AlignItemsKeyword::End);
    pub const FLEX_START: Self = Self::new(AlignItemsKeyword::FlexStart);
    pub const FLEX_END: Self = Self::new(AlignItemsKeyword::FlexEnd);
    pub const SELF_START: Self = Self::new(AlignItemsKeyword::SelfStart);
    pub const SELF_END: Self = Self::new(AlignItemsKeyword::SelfEnd);
    pub const CENTER: Self = Self::new(AlignItemsKeyword::Center);
    pub const CENTER_CLAMPED: Self = Self {
        keyword: AlignItemsKeyword::Center,
        safety: AlignmentSafety::Clamp,
    };
    pub const BASELINE: Self = Self::new(AlignItemsKeyword::Baseline);
    pub const STRETCH: Self = Self::new(AlignItemsKeyword::Stretch);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(keyword: AlignItemsKeyword) -> Self {
        Self { keyword, safety: AlignmentSafety::Default }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn safe(keyword: AlignItemsKeyword) -> Self {
        Self { keyword, safety: AlignmentSafety::Safe }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_safe(self) -> bool {
        matches!(self.safety, AlignmentSafety::Safe)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn resolve_self_relative(
        self,
        item_dir: Direction,
        container_dir: Direction,
        is_inline_axis: bool,
    ) -> Self {
        let same = !is_inline_axis || (item_dir as u8 == container_dir as u8);
        let keyword = match self.keyword {
            AlignItemsKeyword::SelfStart => {
                if same { AlignItemsKeyword::Start } else { AlignItemsKeyword::End }
            }
            AlignItemsKeyword::SelfEnd => {
                if same { AlignItemsKeyword::End } else { AlignItemsKeyword::Start }
            }
            other => other,
        };
        Self { keyword, safety: self.safety }
    }
}

/// Content distribution keyword (`justify-content` / `align-content`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AlignContentKeyword {
    #[default]
    Normal = 0,
    Start = 1,
    End = 2,
    FlexStart = 3,
    FlexEnd = 4,
    Center = 5,
    Stretch = 6,
    SpaceBetween = 7,
    SpaceEvenly = 8,
    SpaceAround = 9,
}

/// Content distribution paired with safety modifier.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AlignContent {
    pub keyword: AlignContentKeyword,
    pub safety: AlignmentSafety,
}

pub type JustifyContent = AlignContent;

impl AlignContent {
    pub const NORMAL: Self = Self::new(AlignContentKeyword::Normal);
    pub const START: Self = Self::new(AlignContentKeyword::Start);
    pub const END: Self = Self::new(AlignContentKeyword::End);
    pub const FLEX_START: Self = Self::new(AlignContentKeyword::FlexStart);
    pub const FLEX_END: Self = Self::new(AlignContentKeyword::FlexEnd);
    pub const CENTER: Self = Self::new(AlignContentKeyword::Center);
    pub const STRETCH: Self = Self::new(AlignContentKeyword::Stretch);
    pub const SPACE_BETWEEN: Self = Self::new(AlignContentKeyword::SpaceBetween);
    pub const SPACE_EVENLY: Self = Self::new(AlignContentKeyword::SpaceEvenly);
    pub const SPACE_AROUND: Self = Self::new(AlignContentKeyword::SpaceAround);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(keyword: AlignContentKeyword) -> Self {
        Self { keyword, safety: AlignmentSafety::Default }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn safe(keyword: AlignContentKeyword) -> Self {
        Self { keyword, safety: AlignmentSafety::Safe }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn keyword(self) -> AlignContentKeyword {
        self.keyword
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_safe(self) -> bool {
        matches!(self.safety, AlignmentSafety::Safe)
    }
}

/// CSS `flex-direction`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FlexDirection {
    #[default]
    Row = 0,
    Column = 1,
    RowReverse = 2,
    ColumnReverse = 3,
}

impl FlexDirection {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_row(self) -> bool {
        matches!(self, Self::Row | Self::RowReverse)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_column(self) -> bool {
        matches!(self, Self::Column | Self::ColumnReverse)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_reverse(self) -> bool {
        matches!(self, Self::RowReverse | Self::ColumnReverse)
    }
}

/// CSS `flex-wrap`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FlexWrap {
    #[default]
    NoWrap = 0,
    Wrap = 1,
    WrapReverse = 2,
}

/// CSS `grid-auto-flow`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GridAutoFlow {
    #[default]
    Row = 0,
    Column = 1,
    RowDense = 2,
    ColumnDense = 3,
}

impl GridAutoFlow {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_row(self) -> bool {
        matches!(self, Self::Row | Self::RowDense)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_dense(self) -> bool {
        matches!(self, Self::RowDense | Self::ColumnDense)
    }
}
