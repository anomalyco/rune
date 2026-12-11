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

#[cfg(feature = "media")]
use super::super::HashMap;
use super::super::{
    Color, HashSet, Node, P_FILL, P_HOVER, P_HOVER_C, P_PRESS, P_PRESS_C, RuntimeCore,
    group_paint_lit, over, paint, paint_tracks, premul, step_up, types,
};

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
    pub(crate) fn record_u32_bounds(&mut self, rects: &[[u32; 4]], scale: f32) {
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
    if scale.is_finite() && scale > 0.0 {
        1.0 / scale
    } else {
        1.0
    }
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
    tables: &types::NodeTables,
    viewport_w: f32,
) -> ([f32; 4], Option<FlexInfo>) {
    let margin_basis = parent
        .map_or(viewport_w, |p| {
            let pins = tables.node_inset(p);
            p.local.w - pins[0] - pins[2]
        })
        .max(0.0);
    let m = CoreStyle::margin(style);
    let mut margin = [
        resolve_compact(m.left.into_raw(), margin_basis),
        resolve_compact(m.top.into_raw(), margin_basis),
        resolve_compact(m.right.into_raw(), margin_basis),
        resolve_compact(m.bottom.into_raw(), margin_basis),
    ];
    if parent
        .is_some_and(|p| p.flow() == crate::el::Flow::Rtl && node.pin() == crate::el::Pin::Flowing)
    {
        margin.swap(0, 2);
    }
    let layout = (style.display() == Display::Flex).then(|| {
        let g = style.gap();
        let nins = tables.node_inset(node);
        let inner_w = (node.local.w - nins[0] - nins[2]).max(0.0);
        let inner_h = (node.local.h - nins[1] - nins[3]).max(0.0);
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
        self.frame
            .last_damage
            .record_i32_bounds(rects, self.env.scale);
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn record_presented_damage_u32(&mut self, rects: &[[u32; 4]]) {
        self.record_presented_damage_u32_at_scale(rects, self.env.scale);
    }

    /// Records CPU-painted damage rectangles whose pixel coordinates were rasterized at `scale`
    /// (for example a `2.0x` boot-capped web `CpuCanvas` backing buffer on a `3.0x` display).
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn record_presented_damage_u32_at_scale(&mut self, rects: &[[u32; 4]], scale: f32) {
        self.frame.last_damage.record_u32_bounds(rects, scale);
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

impl types::TreeState {
    /// Authored geometry goals, before scroll and spring sampling, in parent space.
    pub(crate) fn trace_goals(&self) -> impl Iterator<Item = (&str, [f32; 7])> {
        self.nodes.iter().map(|n| {
            (
                n.path.as_str(),
                [
                    n.local.x,
                    n.local.y,
                    n.local.w,
                    n.local.h,
                    n.vis.offset[0],
                    n.vis.offset[1],
                    n.static_scale,
                ],
            )
        })
    }

    /// Elements that draw nothing and hold nothing: no paint of their own, no text, no field,
    /// no focus, no children. Hit and hover zones, spacers. A trace flags them: nobody can see
    /// them come, go or move.
    pub(crate) fn blank_leaves(&self) -> HashSet<&str> {
        let mut parents = vec![false; self.nodes.len()];
        for n in &self.nodes {
            if let Some(p) = n.parent() {
                parents[p] = true;
            }
        }
        self.nodes
            .iter()
            .enumerate()
            .filter(|&(i, n)| {
                let v = &n.vis;
                !parents[i]
                    && n.text().is_none()
                    && n.input.is_none()
                    && !n.focus.enabled
                    && n.material.is_none()
                    && n.native_view.is_none()
                    && v.fill.a == 0.0
                    && (v.border_width() == 0.0
                        || v.border().a == 0.0
                            && v.border_bottom.is_none_or(|c| c.a == 0.0)
                            && n.focus.border.is_none_or(|c| c.a == 0.0))
                    && v.shadows.is_empty()
                    && !v.has_surface()
                    && v.icon.is_none()
                    && v.gradient.is_none()
                    && v.radial.is_none()
                    && v.outline.is_none()
                    && !v.has_shape()
                    && v.grid.is_none()
                    && v.pixels.is_none()
                    && v.web_image.is_none()
                    && v.effect.is_none()
                    && v.hover().a == 0.0
                    && v.press().a == 0.0
            })
            .map(|(_, n)| n.path.as_str())
            .collect()
    }

    /// Video elements' playback state by element path, for `--tree`.
    #[cfg(feature = "media")]
    pub(crate) fn videos(&self) -> HashMap<String, crate::video::Snapshot> {
        self.nodes
            .iter()
            .filter_map(|n| {
                Some((
                    n.path.to_string(),
                    n.vis.surface.as_ref()?.0.video()?.snapshot(),
                ))
            })
            .collect()
    }

    /// Whether node `i` in `nodes` is secure itself or lies inside a secure ancestor (or a
    /// portal owned by one), matching accessibility subtree suppression.
    pub(crate) fn node_is_secure_in(nodes: &[Node], i: usize) -> bool {
        let Some(first) = nodes.get(i) else {
            return false;
        };
        if first.in_secure() || first.is_secure() {
            return true;
        }
        let limit = nodes.len();
        let mut cur = first.parent();
        let mut steps = 1usize;
        while let Some(j) = cur {
            if steps >= limit {
                break;
            }
            let Some(n) = nodes.get(j) else {
                break;
            };
            if n.in_secure() || n.is_secure() {
                return true;
            }
            cur = n.parent();
            steps += 1;
        }
        false
    }

    /// Whether node `i` is secure itself or lies inside a secure ancestor (or a portal owned
    /// by one), matching accessibility subtree suppression.
    #[inline]
    pub(crate) fn node_is_secure(&self, i: usize) -> bool {
        let Some(n) = self.nodes.get(i) else {
            return false;
        };
        if n.in_secure() || n.is_secure() {
            return true;
        }
        if let Some(ix) = self.fresh_input_indices()
            && !ix.inputs.iter().any(|&k| {
                self.nodes
                    .get(k)
                    .is_some_and(|inp| inp.is_secure() && !inp.in_secure())
            })
        {
            return false;
        }
        Self::node_is_secure_in(&self.nodes, i)
    }

    /// Whether an element path is secure itself or lies inside a secure ancestor, hidden or
    /// revealed. Accessibility adapters and inspector queries use this alongside
    /// [`Runtime::elements`] to protect sensitive content. Unknown paths (including synthetic
    /// flight paths) return false.
    pub(crate) fn element_is_secure(&self, path: &str) -> bool {
        let idx = self.find_path(path, |_| true).or_else(|| {
            let base = path
                .rsplit_once("#link-")
                .or_else(|| path.rsplit_once("#mark-"))
                .map(|(head, _)| head)?;
            self.find_path(base, |_| true)
        });
        idx.is_some_and(|i| self.node_is_secure(i))
    }

    /// Effective static layer opacity ([`El::layer_opacity`]) for node `i`: its own value
    /// multiplied by every ancestor's, clamped to `0.0..=1.0`.
    pub(crate) fn effective_layer_opacity(&self, i: usize) -> f32 {
        std::iter::successors(Some(i), |&j| self.nodes[j].parent())
            .map(|j| self.nodes[j].vis.layer_opacity)
            .product::<f32>()
            .clamp(0.0, 1.0)
    }
}

impl RuntimeCore {
    /// Effective resolved surface fill for node `i`, including `El::system_material` fallback,
    /// `group_fill` / `hover_fill` / `press_fill` replacements, and composited `focus_highlight` /
    /// `focus_fill` / `hover` / `press` overlays, prior to element opacity. Returns `None` when
    /// transparent (`alpha <= 0.0005`).
    pub(super) fn effective_surface_fill(&self, i: usize) -> Option<Color> {
        let n = &self.tree.nodes[i];
        let node_id = n.id;
        let focus_flat = n.focus.flat_within && self.focus_within(i);
        let store = self.scene.store();
        let hov_v = if !focus_flat
            && (n.vis.tracks_hover_paint() || store.is_animating(node_id, P_HOVER_C))
        {
            self.scene
                .get(node_id, P_HOVER)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || store.is_animating(node_id, P_PRESS_C) {
            self.scene
                .get(node_id, P_PRESS)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let group_fill = n.vis.cold.get().and_then(|c| c.group_fill);
        let grp_v = if group_fill.is_some() {
            let parent_group = n
                .parent()
                .and_then(|p| self.paint.inh_scratch.get(p))
                .map_or(0.0, |h| h.group);
            group_paint_lit(
                &self.scene,
                self.kbd.focus.keyboard(),
                self.kbd.focus.path(),
                n,
                parent_group,
            )
        } else {
            0.0
        };
        let is_native_material = n.material.is_some()
            && self.paint.tracks_native_materials()
            && !self.paint.material_fallback(node_id);
        let rest_fill = if is_native_material {
            Color::TRANSPARENT
        } else if n.material.is_some() {
            let fallback = crate::system_material::fallback_fill(n.vis.fill, self.env.system_dark);
            self.color(node_id, P_FILL, fallback)
        } else {
            self.color(node_id, P_FILL, n.vis.fill)
        };
        let (resolved_fill, _) = paint_tracks::replace_color(
            rest_fill,
            (group_fill, grp_v),
            (if focus_flat { None } else { n.vis.hover_fill }, hov_v),
            (n.vis.press_fill, prs_v),
        );
        let srgb = self.paint.srgb_blend;
        let mut overlay = [0.0f32; 4];
        if let Some(c) = n.focus.highlight
            && self.highlight_visible(i)
        {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if let Some(c) = n.focus.fill
            && self.focus_ring_visible(i)
        {
            overlay = over(premul(c, 1.0, srgb), overlay);
        }
        if !focus_flat
            && (n.vis.hover().a > 0.0 || store.is_animating(node_id, P_HOVER_C))
            && hov_v > 0.0
        {
            overlay = over(
                premul(self.color(node_id, P_HOVER_C, n.vis.hover()), hov_v, srgb),
                overlay,
            );
        }
        if (n.vis.press().a > 0.0 || store.is_animating(node_id, P_PRESS_C)) && prs_v > 0.0 {
            overlay = over(
                premul(self.color(node_id, P_PRESS_C, n.vis.press()), prs_v, srgb),
                overlay,
            );
        }
        let final_fill = if overlay[3] <= 0.0 {
            resolved_fill
        } else {
            let base_pre = premul(resolved_fill, 1.0, srgb);
            paint::blend::unpremul_to_color(over(overlay, base_pre), srgb)
        };
        (final_fill.a > 0.0005).then_some(final_fill)
    }
}

#[cfg(test)]
#[path = "inspect_tests.rs"]
mod tests;
