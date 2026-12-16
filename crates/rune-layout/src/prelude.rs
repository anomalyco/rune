//! Drop-in prelude re-exporting core geometry, length helpers, enums, and layout engine types.

pub use crate::geom::{
    AbsoluteAxis, AbstractAxis, AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect,
    ResolveOrZero, Size,
};
pub use crate::length::{
    AutoRepeatMode, CompactGridPlacement, CompactLength, Dim, Dimension, ExpandedDimension,
    ExpandedLengthPercentageAuto, FromFr, FromLength, FromPercent, GridLine, GridPlacement,
    GridStyle, GridTemplateComponent, GridTemplateRepetition, GridTrack, LayoutAuto,
    LayoutFitContent, LayoutMaxContent, LayoutMinContent, LayoutZero, LengthPercentage,
    LengthPercentageAuto, Lp, Lpa, MaxTrackSizingFunction, MinTrackSizingFunction, RepetitionCount,
    TaffyAuto, TaffyFitContent, TaffyMaxContent, TaffyMinContent, TaffyZero, TrackDef,
    TrackSizingFunction, TrackTag, auto, evenly_sized_tracks, fit_content, flex, fr, length, line,
    max_content, min_content, minmax, percent, repeat, span, zero,
};
pub use crate::store::{BoxLayout, LayoutStore, ParkedSlotLayout, SlotId};
pub use crate::style::{
    BlockContainerStyle, BlockItemStyle, CompactStyle, CoreStyle, FlexboxContainerStyle,
    FlexboxItemStyle, GridContainerStyle, GridItemStyle, LayoutStyle, OofItemStyle,
};
pub use crate::types::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AlignmentSafety,
    BoxGenerationMode, BoxSizing, ClearState, Contain, DetailedGridInfo, DetailedGridItemsInfo,
    DetailedGridTracksInfo, DetailedLayoutInfo, Direction, Display, FlexDirection, FlexWrap,
    GridAutoFlow, JustifyContent, JustifyItems, JustifySelf, Layout, LayoutInput, LayoutOutput,
    NodeId, Overflow, Position, RequestedAxis, RunMode, SizingMode, Style, TextAlign,
};
pub use crate::LayoutEngine;