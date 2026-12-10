//! Layout/memo inspection types ([`FlexInfo`], [`FlexDirection`], [`FlexWrap`], [`FlexAlign`],
//! [`FlexJustify`]) and per-frame rebuild/damage snapshots ([`FrameDamage`], [`PresentedDamage`]).
//!
//! All inspection data is either already held on Taffy's `CompactStyle`, packed into two flag
//! bits on `Node` (`REBUILT` / `REPAINTED`), or recorded into a small reusable buffer on
//! `FrameState` (`LastDamage`), so apps that never query these readers pay zero per-frame
//! allocation overhead.

use taffy::style::{
    AlignContentKeyword, AlignItemsKeyword, CompactLength, CoreStyle, Display,
    FlexDirection as TaffyFlexDirection, FlexWrap as TaffyFlexWrap, FlexboxContainerStyle,
};

use super::super::{Node, RuntimeCore, step_up};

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
pub(crate) struct LastDamage {
    kind: LastDamageKind,
    rects: Vec<[f32; 4]>,
}

impl LastDamage {
    #[inline]
    pub(crate) fn record_whole(&mut self, reason: &'static str) {
        self.kind = LastDamageKind::Whole(reason);
        self.rects.clear();
    }

    #[inline]
    pub(crate) fn record_i32_bounds(&mut self, rects: &[[i32; 4]], scale: f32) {
        let inv = inv_scale(scale);
        self.kind = LastDamageKind::Rects;
        self.rects.clear();
        self.rects.extend(
            rects
                .iter()
                .filter(|&&[x0, y0, x1, y1]| x1 > x0 && y1 > y0)
                .map(|&[x0, y0, x1, y1]| [
                    x0 as f32 * inv,
                    y0 as f32 * inv,
                    (x1 - x0) as f32 * inv,
                    (y1 - y0) as f32 * inv,
                ]),
        );
    }

    #[inline]
    pub(crate) fn record_u32_bounds(&mut self, rects: &[[u32; 4]], scale: f32) {
        let inv = inv_scale(scale);
        self.kind = LastDamageKind::Rects;
        self.rects.clear();
        self.rects.extend(
            rects
                .iter()
                .filter(|&&[x0, y0, x1, y1]| x1 > x0 && y1 > y0)
                .map(|&[x0, y0, x1, y1]| [
                    x0 as f32 * inv,
                    y0 as f32 * inv,
                    (x1 - x0) as f32 * inv,
                    (y1 - y0) as f32 * inv,
                ]),
        );
    }

    pub(crate) fn to_public(&self) -> Option<PresentedDamage> {
        match self.kind {
            LastDamageKind::None => None,
            LastDamageKind::Rects => Some(PresentedDamage::Rects(self.rects.clone())),
            LastDamageKind::Whole(why) => Some(PresentedDamage::Whole(why)),
        }
    }
}

#[inline]
fn inv_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { 1.0 / scale } else { 1.0 }
}

#[inline]
fn resolve_compact(raw: CompactLength, basis: f32) -> f32 {
    match raw.tag() {
        CompactLength::LENGTH_TAG => raw.value(),
        CompactLength::PERCENT_TAG => raw.value() * basis.max(0.0),
        _ => 0.0,
    }
}

/// Resolves `margin: [left, top, right, bottom]` and optional `FlexInfo` lazily from Taffy's
/// retained `CompactStyle`. Mirrors horizontal margin edges when laid out inside an RTL parent.
pub(super) fn margin_and_flex(
    style: &rune_taffy::CompactStyle,
    node: &Node,
    parent: Option<&Node>,
    viewport_w: f32,
) -> ([f32; 4], Option<FlexInfo>) {
    let margin_basis = parent
        .map_or(viewport_w, |p| p.local.w - p.inset[0] - p.inset[2])
        .max(0.0);
    let m = CoreStyle::margin(style);
    let mut margin = [
        resolve_compact(m.left.into_raw(), margin_basis),
        resolve_compact(m.top.into_raw(), margin_basis),
        resolve_compact(m.right.into_raw(), margin_basis),
        resolve_compact(m.bottom.into_raw(), margin_basis),
    ];
    if parent.is_some_and(|p| p.flow == crate::el::Flow::Rtl && node.pin() == crate::el::Pin::Flowing) {
        margin.swap(0, 2);
    }
    let layout = (style.display() == Display::Flex).then(|| {
        let g = style.gap();
        let inner_w = (node.local.w - node.inset[0] - node.inset[2]).max(0.0);
        let inner_h = (node.local.h - node.inset[1] - node.inset[3]).max(0.0);
        FlexInfo {
            direction: style.flex_direction().into(),
            wrap: style.flex_wrap().into(),
            gap: [
                resolve_compact(g.height.into_raw(), inner_h),
                resolve_compact(g.width.into_raw(), inner_w),
            ],
            align: FlexboxContainerStyle::align_items(style).keyword.into(),
            align_self: style.align_self().map(|a| a.keyword.into()),
            justify: FlexboxContainerStyle::justify_content(style).keyword.into(),
            grow: style.flex_grow(),
            shrink: style.flex_shrink(),
        }
    });
    (margin, layout)
}

/// Walks up from `nodes[i]` to find the innermost enclosing `memo` / `region` `(path, version)`.
pub(super) fn innermost_memo(nodes: &[Node], i: usize) -> Option<(String, u64)> {
    let mut cur = i;
    let mut steps = 0usize;
    loop {
        if let Some((id, version)) = nodes[cur].cold.get().and_then(|c| c.memo.as_ref()) {
            return Some((id.to_string(), *version));
        }
        steps += 1;
        if steps >= nodes.len() {
            return None;
        }
        cur = step_up(nodes, cur)?;
    }
}

impl RuntimeCore {
    /// Snapshot of the last commit's rebuilt/repainted element paths and the last presented
    /// frame's damage rectangles (in logical window points).
    pub fn frame_damage(&self) -> FrameDamage {
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let mut rebuilt = Vec::new();
        let mut repainted = Vec::new();
        if self.commit.commits > 0 {
            for n in &self.tree.nodes[..present_len] {
                if n.rebuilt() {
                    rebuilt.push(n.path.to_string());
                    if n.repainted() {
                        repainted.push(n.path.to_string());
                    }
                }
            }
        }
        FrameDamage {
            commit: self.commit.commits,
            rebuilt,
            repainted,
            presented: self.frame.last_damage.to_public(),
        }
    }

    #[inline]
    pub(crate) fn record_presented_damage_whole(&mut self, reason: &'static str) {
        self.frame.last_damage.record_whole(reason);
    }

    #[inline]
    pub(crate) fn record_presented_damage_i32(&mut self, rects: &[[i32; 4]]) {
        self.frame.last_damage.record_i32_bounds(rects, self.env.scale);
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn record_presented_damage_u32(&mut self, rects: &[[u32; 4]]) {
        self.frame.last_damage.record_u32_bounds(rects, self.env.scale);
    }

    #[inline]
    pub(crate) fn record_gpu_present_damage(
        &mut self,
        present_rect: Option<&[[i32; 4]]>,
        whole_why: Option<&'static str>,
    ) {
        match present_rect {
            Some(rects) => self.record_presented_damage_i32(rects),
            None => self.record_presented_damage_whole(whole_why.unwrap_or("whole")),
        }
    }
}

#[cfg(test)]
#[path = "inspect_tests.rs"]
mod tests;
