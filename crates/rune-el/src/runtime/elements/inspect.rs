//! Layout/memo inspection types ([`FlexInfo`], [`FlexDirection`], [`FlexWrap`], [`FlexAlign`],
//! [`FlexJustify`]) and per-frame rebuild/damage snapshots ([`FrameDamage`], [`PresentedDamage`]).
//!
//! All inspection data is either already held on Taffy's `CompactStyle`, packed into two flag
//! bits on `Node` (`REBUILT` / `REPAINTED`), or recorded into a small reusable buffer on
//! `FrameState` (`LastDamage`), so apps that never query these readers pay zero per-frame
//! allocation overhead.

use rune_layout::prelude::{AlignContentKeyword, AlignItemsKeyword, FlexDirection as TaffyFlexDirection, FlexWrap as TaffyFlexWrap};


/// Main-axis direction of a flex element ([`FlexInfo::direction`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexDirection {
    /// Left-to-right (in LTR flow) or right-to-left (in RTL flow); Rune's `el()` / `row()` default.
    #[default]
    Row,
    /// Top-to-bottom (`col()`).
    Column,
    /// Reversed horizontal main axis.
    RowReverse,
    /// Reversed vertical main axis.
    ColumnReverse,
}

impl From<TaffyFlexDirection> for FlexDirection {
    #[inline]
    fn from(d: TaffyFlexDirection) -> Self {
        match d {
            TaffyFlexDirection::Row => Self::Row,
            TaffyFlexDirection::Column => Self::Column,
            TaffyFlexDirection::RowReverse => Self::RowReverse,
            TaffyFlexDirection::ColumnReverse => Self::ColumnReverse,
        }
    }
}

/// Line-wrapping mode of a flex container ([`FlexInfo::wrap`]).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexWrap {
    /// Single line (no wrapping); Rune's default.
    #[default]
    NoWrap,
    /// Wrap overflowing items onto subsequent cross-axis lines (`El::flex_wrap`).
    Wrap,
    /// Wrap overflowing items in the reverse cross-axis direction.
    WrapReverse,
}

impl From<TaffyFlexWrap> for FlexWrap {
    #[inline]
    fn from(w: TaffyFlexWrap) -> Self {
        match w {
            TaffyFlexWrap::NoWrap => Self::NoWrap,
            TaffyFlexWrap::Wrap => Self::Wrap,
            TaffyFlexWrap::WrapReverse => Self::WrapReverse,
            #[allow(unreachable_patterns)]
            _ => Self::Wrap,
        }
    }
}

/// Cross-axis item alignment keyword (`align-items` / `align-self`).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexAlign {
    /// Default alignment (`normal`, behaves as stretch for auto-sized flex items).
    #[default]
    Normal,
    Start,
    End,
    FlexStart,
    FlexEnd,
    SelfStart,
    SelfEnd,
    Center,
    Baseline,
    Stretch,
}

impl From<AlignItemsKeyword> for FlexAlign {
    #[inline]
    fn from(k: AlignItemsKeyword) -> Self {
        match k {
            AlignItemsKeyword::Normal => Self::Normal,
            AlignItemsKeyword::Start => Self::Start,
            AlignItemsKeyword::End => Self::End,
            AlignItemsKeyword::FlexStart => Self::FlexStart,
            AlignItemsKeyword::FlexEnd => Self::FlexEnd,
            AlignItemsKeyword::SelfStart => Self::SelfStart,
            AlignItemsKeyword::SelfEnd => Self::SelfEnd,
            AlignItemsKeyword::Center => Self::Center,
            AlignItemsKeyword::Baseline => Self::Baseline,
            AlignItemsKeyword::Stretch => Self::Stretch,
            #[allow(unreachable_patterns)]
            _ => Self::Normal,
        }
    }
}

/// Main-axis content distribution keyword (`justify-content`).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexJustify {
    /// Default distribution (`normal`).
    #[default]
    Normal,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Stretch,
    SpaceBetween,
    SpaceEvenly,
    SpaceAround,
}

impl From<AlignContentKeyword> for FlexJustify {
    #[inline]
    fn from(k: AlignContentKeyword) -> Self {
        match k {
            AlignContentKeyword::Normal => Self::Normal,
            AlignContentKeyword::Start => Self::Start,
            AlignContentKeyword::End => Self::End,
            AlignContentKeyword::FlexStart => Self::FlexStart,
            AlignContentKeyword::FlexEnd => Self::FlexEnd,
            AlignContentKeyword::Center => Self::Center,
            AlignContentKeyword::Stretch => Self::Stretch,
            AlignContentKeyword::SpaceBetween => Self::SpaceBetween,
            AlignContentKeyword::SpaceEvenly => Self::SpaceEvenly,
            AlignContentKeyword::SpaceAround => Self::SpaceAround,
            #[allow(unreachable_patterns)]
            _ => Self::Normal,
        }
    }
}

/// Authored flex layout properties of a `Display::Flex` element ([`crate::ElementInfo::layout`]).
///
/// [`Default`] matches a plain [`el()`](crate::el): `Row`, `NoWrap`, `[0.0, 0.0]` gap, `Normal`
/// align/justify, `align_self: None`, `grow: 0.0`, and `shrink: 0.0` (Rune elements do not shrink
/// unless opted in via [`El::shrink`](crate::El::shrink) or [`El::shrink_by`](crate::El::shrink_by)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlexInfo {
    /// Main-axis direction (`row()`, `col()`).
    pub direction: FlexDirection,
    /// Line-wrapping mode (`El::flex_wrap`).
    pub wrap: FlexWrap,
    /// Resolved `[row_gap, column_gap]` in logical window points (`El::gap`, `El::gaps`).
    pub gap: [f32; 2],
    /// Cross-axis alignment of children (`align-items`: `El::items_start`, `El::center_y`, ...).
    pub align: FlexAlign,
    /// This element's own cross-axis alignment override (`align-self`: `El::self_center`, ...),
    /// or `None` when `auto` (defers to the parent's `align`).
    pub align_self: Option<FlexAlign>,
    /// Main-axis distribution of children (`justify-content`: `El::justify_between`, ...).
    pub justify: FlexJustify,
    /// Flex grow factor (`El::grow`); `0.0` by default.
    pub grow: f32,
    /// Flex shrink factor (`El::shrink`, `El::shrink_by`); `0.0` by default in Rune.
    pub shrink: f32,
}

impl Default for FlexInfo {
    fn default() -> Self {
        Self {
            direction: FlexDirection::Row,
            wrap: FlexWrap::NoWrap,
            gap: [0.0; 2],
            align: FlexAlign::Normal,
            align_self: None,
            justify: FlexJustify::Normal,
            grow: 0.0,
            shrink: 0.0,
        }
    }
}

/// Region of the window the last presented frame redrew, in logical window points.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum PresentedDamage {
    /// Only these `[x, y, width, height]` rectangles in logical window points were redrawn.
    /// Empty when a presented frame had no changed pixels.
    Rects(Vec<[f32; 4]>),
    /// The whole window was redrawn, carrying the host damage planner's reason string
    /// (the same reason logged by `RUNE_FRAME_LOG`, such as `"first"`, `"size"`, `"alpha"`,
    /// `"image"`, `"kept behind"`, or `"drag resize sync"`).
    Whole(&'static str),
}

/// Snapshot of the last commit's rebuild markers and the last presented frame's damage.
///
/// Read from a handler or `poll` via [`Tx::read_frame_damage`](crate::Tx::read_frame_damage)
/// (or [`Tx::read_frame_damage_erased`](crate::Tx::read_frame_damage_erased)), or directly on
/// [`Runtime::frame_damage`](crate::Runtime::frame_damage) (including inside
/// [`App::on_frame_drawn`](crate::App::on_frame_drawn)).
///
/// Nothing is allocated per commit when unused; element paths are gathered lazily on read.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameDamage {
    /// Monotonic count of applied commits for this runtime (`0` before the first commit).
    /// Compare across frames to tell whether a new commit produced [`Self::rebuilt`].
    pub commit: u64,
    /// Element paths ([`ElementInfo::path`](crate::ElementInfo::path)) flattened by the last
    /// commit rather than reused whole from a `memo`, `region`, or virtual-list cache.
    /// Empty after a relayout-only commit.
    pub rebuilt: Vec<String>,
    /// Subset of [`Self::rebuilt`] whose paint epoch changed after unchanged-node epoch
    /// preservation (nodes `PaintKeep` could not reuse as-is).
    pub repainted: Vec<String>,
    /// Damage redrawn by the last presented window frame in logical window points, or `None`
    /// when no window host has presented a frame yet (such as headless `Runtime::frame()` runs).
    pub presented: Option<PresentedDamage>,
}

#[derive(Clone, Copy, Debug, Default)]
enum LastDamageKind {
    #[default]
    None,
    Rects,
    Whole(&'static str),
}

/// Host-fed storage for the last presented frame's damage. Reuses one small `Vec` across
/// partial frames and allocates nothing for whole-frame draws or unused runtimes.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct LastDamage {
    kind: LastDamageKind,
    rects: Vec<[f32; 4]>,
}

impl LastDamage {
    #[inline]
    #[doc(hidden)] pub fn record_whole(&mut self, reason: &'static str) {
        self.kind = LastDamageKind::Whole(reason);
        self.rects.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn record_i32_bounds(&mut self, rects: &[[i32; 4]], scale: f32) {
        let inv = inv_scale(scale);
        self.kind = LastDamageKind::Rects;
        self.rects.clear();
        self.rects.extend(
            rects
                .iter()
                .filter(|&&[x0, y0, x1, y1]| x1 > x0 && y1 > y0)
                .map(|&[x0, y0, x1, y1]| {
                    [
                        x0 as f32 * inv,
                        y0 as f32 * inv,
                        (x1 - x0) as f32 * inv,
                        (y1 - y0) as f32 * inv,
                    ]
                }),
        );
    }

    #[inline]
    #[doc(hidden)] pub fn record_u32_bounds(&mut self, rects: &[[u32; 4]], scale: f32) {
        let inv = inv_scale(scale);
        self.kind = LastDamageKind::Rects;
        self.rects.clear();
        self.rects.extend(
            rects
                .iter()
                .filter(|&&[x0, y0, x1, y1]| x1 > x0 && y1 > y0)
                .map(|&[x0, y0, x1, y1]| {
                    [
                        x0 as f32 * inv,
                        y0 as f32 * inv,
                        (x1 - x0) as f32 * inv,
                        (y1 - y0) as f32 * inv,
                    ]
                }),
        );
    }

    #[doc(hidden)] pub fn to_public(&self) -> Option<PresentedDamage> {
        match self.kind {
            LastDamageKind::None => None,
            LastDamageKind::Rects => Some(PresentedDamage::Rects(self.rects.clone())),
            LastDamageKind::Whole(why) => Some(PresentedDamage::Whole(why)),
        }
    }
}

#[inline]
fn inv_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        1.0 / scale
    } else {
        1.0
    }
}


impl FrameDamage {
    #[doc(hidden)]
    pub fn from_parts(commit: u64, rebuilt: Vec<String>, repainted: Vec<String>, presented: Option<PresentedDamage>) -> Self {
        Self { commit, rebuilt, repainted, presented }
    }
}
