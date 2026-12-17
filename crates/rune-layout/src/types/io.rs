//! Solver input/output records, baselines, collapsible margins, OOF candidates, and grid info.

use core::ops::Range;

use crate::geom::{AvailableSpace, Line, Point, Rect, Size};

use super::{AlignmentSafety, NodeId, Position};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RunMode {
    PerformLayout = 0,
    ComputeSize = 1,
    PerformHiddenLayout = 2,
}

/// Whether `size` style properties are applied during sizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SizingMode {
    ContentSize = 0,
    InherentSize = 1,
}

/// Axis requested during `RunMode::ComputeSize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RequestedAxis {
    Horizontal = 0,
    Vertical = 1,
    Both = 2,
}

/// Result of clearing a node's layout cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClearState {
    Cleared,
    AlreadyEmpty,
}

/// First and last baselines propagated upward from a box.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Baselines {
    pub first: Option<f32>,
    pub last: Option<f32>,
}

impl Baselines {
    pub const NONE: Self = Self { first: None, last: None };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_first(first: Option<f32>) -> Self {
        Self { first, last: None }
    }
}

/// CSS Block collapsible vertical margin pair.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CollapsibleMarginSet {
    pub positive: f32,
    pub negative: f32,
}

impl CollapsibleMarginSet {
    pub const ZERO: Self = Self { positive: 0.0, negative: 0.0 };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn from_margin(margin: f32) -> Self {
        if !margin.is_finite() {
            return Self::ZERO;
        }
        if margin.is_sign_positive() {
            Self { positive: margin, negative: 0.0 }
        } else {
            Self { positive: 0.0, negative: margin }
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn collapse_with_margin(mut self, margin: f32) -> Self {
        if !margin.is_finite() {
            return self;
        }
        if margin.is_sign_positive() {
            self.positive = self.positive.max(margin);
        } else {
            self.negative = self.negative.min(margin);
        }
        self
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn collapse_with_set(self, other: Self) -> Self {
        Self {
            positive: self.positive.max(other.positive),
            negative: self.negative.min(other.negative),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resolve(self) -> f32 {
        self.positive + self.negative
    }
}

/// Static-position alignment edge for out-of-flow candidates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AxisStaticEdge {
    #[default]
    Start = 0,
    Center = 1,
    End = 2,
}

/// Static-position alignment descriptor on one axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct AxisStaticAlign {
    pub keyword: AxisStaticEdge,
    pub safety: AlignmentSafety,
    pub fallback: AxisStaticEdge,
}

impl AxisStaticAlign {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_keyword(keyword: AxisStaticEdge) -> Self {
        Self { keyword, safety: AlignmentSafety::Default, fallback: keyword }
    }
}

/// Static-position rectangle edge and alignment along one axis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AxisStaticPosition {
    pub area: Line<f32>,
    pub align: AxisStaticAlign,
}

/// An out-of-flow descendant bubbling upward to its containing block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OofCandidate {
    pub node: NodeId,
    pub order: u32,
    pub position: Position,
    pub static_position: Point<AxisStaticPosition>,
}

/// Zero-allocation-when-empty collection of [`OofCandidate`]s.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OofCandidates(Option<Vec<OofCandidate>>);

impl OofCandidates {
    pub const NONE: Self = Self(None);

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new() -> Self {
        Self(None)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(Vec::is_empty)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, Vec::len)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.0.as_ref().map_or(0, |v| v.capacity() * core::mem::size_of::<OofCandidate>())
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn as_slice(&self) -> &[OofCandidate] {
        self.0.as_deref().unwrap_or(&[])
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn as_mut_slice(&mut self) -> &mut [OofCandidate] {
        self.0.as_deref_mut().unwrap_or(&mut [])
    }

    #[inline]
    pub fn push(&mut self, cand: OofCandidate) {
        self.0.get_or_insert_with(Vec::new).push(cand);
    }

    #[inline]
    pub fn append(&mut self, other: &mut Self) {
        let Some(mut src) = other.0.take() else { return };
        if src.is_empty() {
            return;
        }
        match &mut self.0 {
            Some(dst) => dst.append(&mut src),
            None => self.0 = Some(src),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn take(&mut self) -> Self {
        Self(self.0.take())
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn into_vec(self) -> Vec<OofCandidate> {
        self.0.unwrap_or_default()
    }

    #[inline]
    pub fn translate(&mut self, delta: Point<f32>) {
        for cand in self.as_mut_slice() {
            cand.static_position.x.area.start += delta.x;
            cand.static_position.x.area.end += delta.x;
            cand.static_position.y.area.start += delta.y;
            cand.static_position.y.area.end += delta.y;
        }
    }
}

/// Containing-block rectangle established by a container for its out-of-flow descendants.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OofPositioningArea {
    pub size: Size<f32>,
    pub offset: Point<f32>,
}

/// Input parameters passed into each node's layout evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutInput {
    pub run_mode: RunMode,
    pub sizing_mode: SizingMode,
    pub axis: RequestedAxis,
    pub known_dimensions: Size<Option<f32>>,
    pub known_dimensions_are_definite: Size<bool>,
    pub parent_size: Size<Option<f32>>,
    pub available_space: Size<AvailableSpace>,
    pub vertical_margins_are_collapsible: Line<bool>,
}

impl LayoutInput {
    pub const HIDDEN: Self = Self {
        run_mode: RunMode::PerformHiddenLayout,
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size::NONE,
        known_dimensions_are_definite: Size { width: false, height: false },
        parent_size: Size::NONE,
        available_space: Size::MAX_CONTENT,
        vertical_margins_are_collapsible: Line::FALSE,
    };
}

/// Output produced by evaluating a node's layout.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutOutput {
    pub size: Size<f32>,
    pub scrollable_overflow_rect: Rect<f32>,
    pub baselines: Baselines,
    pub top_margin: CollapsibleMarginSet,
    pub bottom_margin: CollapsibleMarginSet,
    pub margins_can_collapse_through: bool,
    pub oof_candidates: OofCandidates,
    pub oof_positioning_area: Option<OofPositioningArea>,
}

impl Default for LayoutOutput {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self {
        Self::HIDDEN
    }
}

impl LayoutOutput {
    pub const HIDDEN: Self = Self {
        size: Size::ZERO,
        scrollable_overflow_rect: Rect::ZERO,
        baselines: Baselines::NONE,
        top_margin: CollapsibleMarginSet::ZERO,
        bottom_margin: CollapsibleMarginSet::ZERO,
        margins_can_collapse_through: false,
        oof_candidates: OofCandidates::NONE,
        oof_positioning_area: None,
    };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_outer_size(size: Size<f32>) -> Self {
        Self {
            size,
            scrollable_overflow_rect: Rect::ZERO,
            baselines: Baselines::NONE,
            top_margin: CollapsibleMarginSet::ZERO,
            bottom_margin: CollapsibleMarginSet::ZERO,
            margins_can_collapse_through: false,
            oof_candidates: OofCandidates::NONE,
            oof_positioning_area: None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_sizes(size: Size<f32>, content_size: Size<f32>) -> Self {
        Self {
            size,
            scrollable_overflow_rect: Rect {
                left: 0.0,
                top: 0.0,
                right: content_size.width,
                bottom: content_size.height,
            },
            baselines: Baselines::NONE,
            top_margin: CollapsibleMarginSet::ZERO,
            bottom_margin: CollapsibleMarginSet::ZERO,
            margins_can_collapse_through: false,
            oof_candidates: OofCandidates::NONE,
            oof_positioning_area: None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_sizes_and_baselines(
        size: Size<f32>,
        scrollable_overflow_rect: Rect<f32>,
        baselines: Baselines,
    ) -> Self {
        Self {
            size,
            scrollable_overflow_rect,
            baselines,
            top_margin: CollapsibleMarginSet::ZERO,
            bottom_margin: CollapsibleMarginSet::ZERO,
            margins_can_collapse_through: false,
            oof_candidates: OofCandidates::NONE,
            oof_positioning_area: None,
        }
    }
}

/// Full transient layout record written for a placed child.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Layout {
    pub order: u32,
    pub location: Point<f32>,
    pub size: Size<f32>,
    pub scrollable_overflow_rect: Rect<f32>,
    pub scrollbar_size: Size<f32>,
    pub border: Rect<f32>,
    pub padding: Rect<f32>,
    pub margin: Rect<f32>,
}

impl Layout {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new() -> Self {
        Self {
            order: 0,
            location: Point::ZERO,
            size: Size::ZERO,
            scrollable_overflow_rect: Rect::ZERO,
            scrollbar_size: Size::ZERO,
            border: Rect::ZERO,
            padding: Rect::ZERO,
            margin: Rect::ZERO,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn with_order(order: u32) -> Self {
        Self { order, ..Self::new() }
    }
}

/// Resolved grid track geometry along one axis.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DetailedGridTracksInfo {
    pub negative_implicit_tracks: u16,
    pub explicit_tracks: u16,
    pub positive_implicit_tracks: u16,
    /// `(start, end)` coordinate pair for each track in `0..total_tracks` (including gutters at even indices or content tracks at `0..count`).
    pub positions: Vec<Line<f32>>,
    pub collapsed_tracks: Vec<Range<usize>>,
}

/// Resolved grid item placement range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DetailedGridItemsInfo {
    pub row_start: u16,
    pub row_end: u16,
    pub column_start: u16,
    pub column_end: u16,
}

/// Detailed resolved grid state for OOF positioning and inspection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DetailedGridInfo {
    pub rows: DetailedGridTracksInfo,
    pub columns: DetailedGridTracksInfo,
    pub items: Vec<DetailedGridItemsInfo>,
}

/// Optional detailed layout payload retained for a container.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum DetailedLayoutInfo {
    #[default]
    None,
    Grid(Box<DetailedGridInfo>),
}
