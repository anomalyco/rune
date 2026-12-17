//! CSS Grid track sizing definitions (`12 B` `GridTrack`, `<= 64 B` `GridStyle`) and placement tokens.

use crate::geom::Line;

use super::CompactLength;

/// Sizing kind for a [`GridTrack`] minimum or maximum bound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TrackTag {
    Fixed = 0,
    Percent = 1,
    Fr = 2,
    #[default]
    Auto = 3,
    MinContent = 4,
    MaxContent = 5,
    FitContentPx = 6,
    FitContentPercent = 7,
}

/// Compact 12-byte CSS Grid track sizing function (`Copy`, zero strings or heap allocations).
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct GridTrack {
    pub min_val: f32,
    pub max_val: f32,
    pub min_tag: TrackTag,
    pub max_tag: TrackTag,
}

const _: () = assert!(core::mem::size_of::<GridTrack>() == 12);

/// Compatibility alias for [`GridTrack`].
pub type TrackSizingFunction = GridTrack;
/// Compatibility alias for minimum track sizing bound.
pub type MinTrackSizingFunction = CompactLength;
/// Compatibility alias for maximum track sizing bound.
pub type MaxTrackSizingFunction = CompactLength;

impl Default for GridTrack {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn default() -> Self {
        Self::AUTO
    }
}

impl GridTrack {
    pub const AUTO: Self = Self {
        min_val: 0.0,
        max_val: 0.0,
        min_tag: TrackTag::Auto,
        max_tag: TrackTag::Auto,
    };
    pub const MIN_CONTENT: Self = Self {
        min_val: 0.0,
        max_val: 0.0,
        min_tag: TrackTag::MinContent,
        max_tag: TrackTag::MinContent,
    };
    pub const MAX_CONTENT: Self = Self {
        min_val: 0.0,
        max_val: 0.0,
        min_tag: TrackTag::MaxContent,
        max_tag: TrackTag::MaxContent,
    };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fixed(px: f32) -> Self {
        Self { min_val: px, max_val: px, min_tag: TrackTag::Fixed, max_tag: TrackTag::Fixed }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn percent(pct: f32) -> Self {
        Self { min_val: pct, max_val: pct, min_tag: TrackTag::Percent, max_tag: TrackTag::Percent }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fr(share: f32) -> Self {
        Self { min_val: 0.0, max_val: share, min_tag: TrackTag::Auto, max_tag: TrackTag::Fr }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content_px(px: f32) -> Self {
        Self {
            min_val: 0.0,
            max_val: px,
            min_tag: TrackTag::Auto,
            max_tag: TrackTag::FitContentPx,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fit_content_percent(pct: f32) -> Self {
        Self {
            min_val: 0.0,
            max_val: pct,
            min_tag: TrackTag::Auto,
            max_tag: TrackTag::FitContentPercent,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn from_min_share(min: f32, share: f32) -> Self {
        let min = if min.is_finite() && min > 0.0 { min } else { 0.0 };
        if share.is_finite() && share > 0.0 {
            Self { min_val: min, max_val: share, min_tag: TrackTag::Fixed, max_tag: TrackTag::Fr }
        } else {
            Self::fixed(min)
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn minmax(min: Self, max: Self) -> Self {
        let min_tag = match min.min_tag {
            TrackTag::Fixed | TrackTag::Percent | TrackTag::MinContent | TrackTag::MaxContent => {
                min.min_tag
            }
            _ => TrackTag::Auto,
        };
        let min_val = match min_tag {
            TrackTag::Fixed | TrackTag::Percent => min.min_val,
            _ => 0.0,
        };
        Self { min_val, max_val: max.max_val, min_tag, max_tag: max.max_tag }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn min_raw(self) -> CompactLength {
        match self.min_tag {
            TrackTag::Fixed => CompactLength::length(self.min_val),
            TrackTag::Percent => CompactLength::percent(self.min_val),
            TrackTag::MinContent => CompactLength::MIN_CONTENT,
            TrackTag::MaxContent => CompactLength::MAX_CONTENT,
            _ => CompactLength::AUTO,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn max_raw(self) -> CompactLength {
        match self.max_tag {
            TrackTag::Fixed => CompactLength::length(self.max_val),
            TrackTag::Percent => CompactLength::percent(self.max_val),
            TrackTag::Fr => CompactLength::fr(self.max_val),
            TrackTag::MinContent => CompactLength::MIN_CONTENT,
            TrackTag::MaxContent => CompactLength::MAX_CONTENT,
            TrackTag::FitContentPx => CompactLength::fit_content_px(self.max_val),
            TrackTag::FitContentPercent => CompactLength::fit_content_percent(self.max_val),
            TrackTag::Auto => CompactLength::AUTO,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn fixed_length(self) -> Option<f32> {
        if matches!(self.min_tag, TrackTag::Fixed)
            && matches!(self.max_tag, TrackTag::Fixed)
            && self.min_val.is_finite()
            && self.max_val.is_finite()
            && self.min_val >= 0.0
            && self.max_val == self.min_val
        {
            Some(self.min_val)
        } else {
            None
        }
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub const fn minmax(min: GridTrack, max: GridTrack) -> GridTrack {
    GridTrack::minmax(min, max)
}

/// Upper bound on stored explicit/auto tracks per grid axis and general CSS Grid solver axis length.
pub const MAX_GRID_TRACKS: usize = 4096;

#[inline]
pub fn evenly_sized_tracks(count: usize) -> Vec<GridTrack> {
    vec![GridTrack::fr(1.0); count.clamp(1, MAX_GRID_TRACKS)]
}

/// Auto-repeat mode for CSS `repeat(auto-fit | auto-fill, ...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AutoRepeatMode {
    AutoFit = 0,
    AutoFill = 1,
}

/// Repetition count for CSS `repeat(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RepetitionCount {
    Count(u16),
    AutoFit,
    AutoFill,
}

/// Repeated track list component in [`GridTemplateComponent`].
#[derive(Debug, Clone, PartialEq)]
pub struct GridTemplateRepetition {
    pub count: RepetitionCount,
    pub tracks: Vec<GridTrack>,
}

/// Expanded grid template track entry (used in [`crate::types::Style`]).
#[derive(Debug, Clone, PartialEq)]
pub enum GridTemplateComponent {
    Single(GridTrack),
    Repeat(GridTemplateRepetition),
}

#[inline]
pub fn repeat(count: RepetitionCount, tracks: Vec<GridTrack>) -> GridTemplateComponent {
    GridTemplateComponent::Repeat(GridTemplateRepetition { count, tracks })
}

/// Compact grid axis template stored inline inside [`GridStyle`].
#[derive(Debug, Clone, PartialEq)]
pub enum TrackDef {
    /// Explicit track list (`grid_columns`, `equal_columns`).
    Explicit(Box<[GridTrack]>),
    /// Inline `repeat(auto-fit | auto-fill, minmax(min_px, share fr))` with zero heap allocation.
    AutoRepeat { mode: AutoRepeatMode, min_px: f32, share: f32 },
}

/// Optional non-default implicit track lists (`grid-auto-columns` / `grid-auto-rows`).
#[derive(Debug, Clone, PartialEq)]
pub struct AutoTracks {
    pub cols: Box<[GridTrack]>,
    pub rows: Box<[GridTrack]>,
}

/// Compact CSS Grid container track definition (`56 B <= 64 B` on 64-bit).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GridStyle {
    pub cols: Option<TrackDef>,
    pub rows: Option<TrackDef>,
    pub auto_tracks: Option<Box<AutoTracks>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<GridStyle>() <= 64);

impl GridStyle {
    #[inline]
    pub fn auto_cols(&self) -> &[GridTrack] {
        self.auto_tracks.as_deref().map_or(&[], |a| &a.cols)
    }

    #[inline]
    pub fn auto_rows(&self) -> &[GridTrack] {
        self.auto_tracks.as_deref().map_or(&[], |a| &a.rows)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cols.is_none()
            && self.rows.is_none()
            && self
                .auto_tracks
                .as_deref()
                .is_none_or(|a| a.cols.is_empty() && a.rows.is_empty())
    }

    pub fn heap_bytes(&self) -> usize {
        let track_def_bytes = |td: &Option<TrackDef>| match td {
            Some(TrackDef::Explicit(b)) => b.len() * core::mem::size_of::<GridTrack>(),
            _ => 0,
        };
        let auto_bytes = self.auto_tracks.as_deref().map_or(0, |a| {
            core::mem::size_of::<AutoTracks>()
                + (a.cols.len() + a.rows.len()) * core::mem::size_of::<GridTrack>()
        });
        track_def_bytes(&self.cols) + track_def_bytes(&self.rows) + auto_bytes
    }
}

/// 1-based signed CSS Grid line index (`1` = first explicit line, `-1` = last explicit line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct GridLine(pub i16);

impl GridLine {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(v: i16) -> Self {
        Self(v)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn as_i16(self) -> i16 {
        self.0
    }
}

impl From<i16> for GridLine {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(v: i16) -> Self {
        Self(v)
    }
}

/// Non-named CSS Grid item placement token (4 bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GridPlacement {
    #[default]
    Auto,
    Line(GridLine),
    Span(u16),
}

/// Compact placement alias.
pub type CompactGridPlacement = GridPlacement;

const _: () = assert!(core::mem::size_of::<GridPlacement>() == 4);

pub const AUTO_GRID_LINE: Line<GridPlacement> =
    Line { start: GridPlacement::Auto, end: GridPlacement::Auto };

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub const fn line(index: i16) -> GridPlacement {
    GridPlacement::Line(GridLine(index))
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub const fn span(count: u16) -> GridPlacement {
    GridPlacement::Span(count)
}
