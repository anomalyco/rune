//! Opt-in pre-rasterization semantic frame snapshot API (`Runtime::frame_snapshot`).
//!
//! Captures the final resolved paint pass in logical view points without emitting GPU `Instance`
//! buffers or rasterizing into the glyph / image atlases. Normal [`Runtime::frame`] calls leave
//! `PaintFastState::snapshot` as `None` and pay zero snapshot allocation or dispatch cost.

mod headless_step;
mod layers;
mod masked_layout;
mod node;
mod text;

#[cfg(test)]
mod crop_and_run_tests;
#[cfg(test)]
mod custom_text_tests;
#[cfg(test)]
mod dot_cycle_tests;
#[cfg(test)]
mod fill_text_bytes_tests;
#[cfg(test)]
mod headless_step_tests;
#[cfg(test)]
mod metadata_tests;
#[cfg(test)]
mod provenance_tests;
#[cfg(test)]
mod rtl_ime_trailing_tests;
#[cfg(test)]
mod secure_auto_size_tests;
#[cfg(test)]
mod secure_redaction_tests;
#[cfg(test)]
mod tests;

use super::*;

/// Output of [`Runtime::frame_snapshot`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SnapshotFrame {
    /// Whether animations, motion tracks, reveals, or active timers request another frame
    /// (matches the boolean returned by [`Runtime::frame`]).
    pub animating: bool,
    /// Complete pre-rasterization semantic snapshot of the final resolved paint pass.
    pub snapshot: FrameSnapshot,
}

/// Complete pre-rasterization semantic representation of one resolved frame in logical view
/// points (matching `El`, `ElementInfo`, `Runtime::presented`, and input coordinates).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FrameSnapshot {
    /// Logical viewport size `[width, height]` in view points.
    pub viewport: [f32; 2],
    /// Device pixel scale factor (`physical_px / logical_pt`).
    pub device_scale: f32,
    /// Window clear colour in linear sRGB with straight alpha.
    pub clear_color: Color,
    /// Whether translucent fills blend in gamma-encoded sRGB space (`true` by default).
    pub srgb_blend: bool,
    /// Semantic paint commands in exact back-to-front painter order. Every `Push*` variant is
    /// strictly paired with a matching [`PaintCommand::Pop`].
    pub commands: Vec<PaintCommand>,
    /// Structured diagnostics for GPU-specific or deferred paint features skipped or degraded in
    /// this snapshot. Strict lossless exporters (e.g. SVG/PDF) can assert
    /// `snapshot.diagnostics.is_empty()`.
    pub diagnostics: Vec<UnsupportedPaint>,
}

/// Diagnostic recorded when a frame uses a GPU-specific or deferred paint feature that the v1
/// semantic [`PaintCommand`] stream skips or degrades instead of aborting the frame.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnsupportedPaint {
    /// Stable machine-readable feature identifier (e.g. `"shadow"`, `"gradient"`, `"shape"`,
    /// `"grid"`, `"backdrop_blur"`, `"shader"`, `"soft_clip"`, `"text_flight"`).
    pub feature: &'static str,
    /// Explicit `El::key` of the element that triggered this diagnostic, when present.
    pub element_key: Option<String>,
}

/// Axis-aligned rectangle with per-corner radii in logical view points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundedBox {
    /// Rectangle `[x, y, width, height]` in logical view points (origin at top-left, y down).
    pub rect: [f32; 4],
    /// Corner radii `[top_left, top_right, bottom_right, bottom_left]` in logical view points,
    /// non-negative and clamped to half the shorter side.
    pub radii: [f32; 4],
}

/// One shaped character cluster inside a [`PaintTextRun`] in logical view points.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintCluster {
    /// UTF-8 byte range inside [`PaintTextRun::display`].
    pub bytes: std::ops::Range<usize>,
    /// Horizontal offset from [`PaintTextRun::baseline_origin`]`[0]` in logical view points.
    pub x: f32,
    /// Horizontal advance width in logical view points.
    pub advance: f32,
}

/// One shaped inline UTF-8 text run in logical view points.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PaintTextRun {
    /// Owning element's index in [`Runtime::elements`](crate::Runtime::elements), when this run
    /// belongs to a presented tree node.
    pub element_index: Option<usize>,
    /// Explicit `El::key` of the owning element, when present.
    pub key: Option<Arc<str>>,
    /// 0-based visual line index within the owning text element.
    pub line_index: usize,
    /// Drawn display string for this layout piece (elided when truncated; masked when secure —
    /// never the raw secret). Shared across runs of the same piece via `Arc`.
    pub display: Arc<str>,
    /// UTF-8 byte range inside `display` covered by this run (always valid UTF-8 boundaries).
    pub bytes: std::ops::Range<usize>,
    /// Run baseline origin `[x, y]` in logical view points.
    pub baseline_origin: [f32; 2],
    /// Resolved text style for this run (including span weight/size/italic/mono overrides).
    pub style: crate::TextStyle,
    /// Resolved font family name reported by the shaped layout or configured slot fallback.
    pub resolved_family: Arc<str>,
    /// Resolved straight-alpha linear sRGB ink colour (including tinting and non-isolated
    /// opacity).
    pub color: Color,
    /// Stroke style of an underline covering this run, if any (`Span::underline`,
    /// `El::double_underline`, `El::text_decoration`, or active link underline).
    pub underline: Option<crate::DecorationStyle>,
    /// Stroke style of a strikethrough covering this run, if any (`El::strikethrough`,
    /// `El::double_strikethrough`, or `El::text_decoration`).
    pub strikethrough: Option<crate::DecorationStyle>,
    /// Stroke style of an overline covering this run, if any (`El::overline` or
    /// `El::text_decoration`).
    pub overline: Option<crate::DecorationStyle>,
    /// Resolved hyperlink URL covering this run when it belongs to an inline
    /// [`Link`](crate::Link) span or an element with [`El::href`](crate::El::href) (including
    /// ancestor link wrappers), or `None` for plain text or redacted/secure content.
    pub link_url: Option<Arc<str>>,
    /// Whether this run flows right-to-left.
    pub rtl: bool,
    /// Whether the owning text or input is redacted / secure (masked display text only).
    pub redacted: bool,
    /// Whether this run was emitted for an empty text field's placeholder string.
    pub placeholder: bool,
    /// Whether this run was emitted for a synthetic rich-text block marker (list bullet,
    /// numbered list label, or code-block gutter line number) rather than element content.
    pub marker: bool,
    /// Shaped clusters in visual order within this run.
    pub clusters: Vec<PaintCluster>,
}

/// Semantic role of a text caret emitted in [`PaintCommand::Caret`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaretKind {
    /// Primary insertion caret of a focused editable text field.
    Primary,
    /// Secondary insertion caret in a multi-cursor text field.
    Secondary,
    /// Read-only caret-browsing cursor on selectable non-editable text.
    Browse,
}

/// A pre-rasterization semantic paint command in logical view points (back-to-front painter
/// order). Every `Push*` variant is strictly paired with a matching [`PaintCommand::Pop`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum PaintCommand {
    /// Pushes a 2×3 row-major affine transform `[a, b, c, d, tx, ty]` in logical view points
    /// mapping `(x, y)` to `(a * x + b * y + tx, c * x + d * y + ty)`.
    PushTransform([f32; 6]),
    /// Pushes a rounded (or rectangular, when `radii == [0.0; 4]`) clip mask.
    PushClip(RoundedBox),
    /// Pushes an isolated opacity compositing group (`0.0..=1.0`). Descendants inside the group
    /// emit unattenuated internal alpha and composite once at [`Self::Pop`].
    PushOpacityGroup(f32),
    /// Closes the most recently pushed transform, clip, or opacity group.
    Pop,
    /// Fills a rounded rectangle with a resolved straight-alpha linear sRGB colour.
    ///
    /// `role` identifies semantic intent: `"surface"`, `"dot_cycle"`, `"selection"`, `"highlight"`,
    /// `"span_background"`, `"underline"`, `"strikethrough"`, `"overline"`, `"composition"`,
    /// `"spelling"`, `"block_background"`, `"line_fill"`, `"tooltip"`, or `"tooltip_keycap"`.
    #[non_exhaustive]
    Fill {
        /// Owning element's index in [`Runtime::elements`](crate::Runtime::elements), or `None`
        /// for synthetic commands such as tooltips.
        element_index: Option<usize>,
        key: Option<Arc<str>>,
        role: &'static str,
        shape: RoundedBox,
        color: Color,
        /// 0-based visual line index within the owning text element for text-line-bound fills
        /// (`"underline"`, `"strikethrough"`, `"overline"`, `"highlight"`, `"selection"`,
        /// `"span_background"`, `"spelling"`, `"composition"`), or `None` otherwise.
        text_line_index: Option<usize>,
        /// UTF-8 byte range within the owning text element's drawn display string covered by this
        /// text-bound fill (empty `byte..byte` for collapsed caret highlights; `0..mask_len` for
        /// masked secure selections), or `None` for non-text fills.
        text_bytes: Option<std::ops::Range<usize>>,
        /// Stroke pattern for line-decoration fills (`"underline"`, `"strikethrough"`,
        /// `"overline"`, `"spelling"`, `"composition"`), or `None` for area fills.
        decoration_style: Option<crate::DecorationStyle>,
        /// Whether an IME `"composition"` underline marks the active target clause (`true` when
        /// `clause.is_target()` on `"composition"` fills, `false` elsewhere).
        composition_target: bool,
    },
    /// Draws a border ring with per-side widths `[top, right, bottom, left]` in logical view
    /// points and a single resolved straight-alpha colour.
    #[non_exhaustive]
    Border {
        /// Owning element's index in [`Runtime::elements`](crate::Runtime::elements), or `None`
        /// for synthetic commands such as tooltips.
        element_index: Option<usize>,
        shape: RoundedBox,
        widths: [f32; 4],
        color: Color,
        dash: Option<[f32; 2]>,
    },
    /// Draws an outer outline or keyboard focus ring around `shape`.
    #[non_exhaustive]
    Outline {
        /// Owning element's index in [`Runtime::elements`](crate::Runtime::elements).
        element_index: Option<usize>,
        shape: RoundedBox,
        width: f32,
        offset: f32,
        color: Color,
    },
    /// Draws one shaped inline UTF-8 text run (including empty-field placeholders and rich-text
    /// block markers).
    Text(PaintTextRun),
    /// Draws a text caret rectangle in logical view points.
    #[non_exhaustive]
    Caret {
        /// Owning text element's index in [`Runtime::elements`](crate::Runtime::elements).
        element_index: Option<usize>,
        rect: [f32; 4],
        color: Color,
        /// Resolved caret geometry and animation style (`CaretStyle::DEFAULT` when unset).
        style: crate::CaretStyle,
        /// Whether this caret is a primary field caret, a multi-cursor secondary caret, or a
        /// read-only browse caret.
        kind: CaretKind,
        /// 0-based visual line index within the owning text element, matching
        /// [`PaintTextRun::line_index`], or `None` if unavailable.
        line_index: Option<usize>,
        /// UTF-8 byte offset within the owning text element's drawn display string (for redacted
        /// or unmasked secure fields, the constant-length masked display offset), or `None` if
        /// unavailable.
        byte_offset: Option<usize>,
        /// Unrounded, uncentered logical view-point X coordinate of the insertion edge before
        /// [`CaretStyle::width`](crate::CaretStyle::width) centering or device-pixel snapping, or
        /// `None` if unavailable.
        anchor_x: Option<f32>,
    },
    /// Draws a vector SVG icon without rasterizing it into an atlas.
    #[non_exhaustive]
    Icon {
        /// Owning element's index in [`Runtime::elements`](crate::Runtime::elements).
        element_index: Option<usize>,
        rect: [f32; 4],
        name: std::borrow::Cow<'static, str>,
        svg: std::borrow::Cow<'static, str>,
        view_box: [f32; 4],
        tint: Option<Color>,
        rotation: f32,
    },
    /// Draws an RGBA8 image buffer resolved directly from `Pixels` without populating
    /// `ImageAtlas`.
    #[non_exhaustive]
    Image {
        /// Owning element's index in [`Runtime::elements`](crate::Runtime::elements).
        element_index: Option<usize>,
        rect: [f32; 4],
        size_px: [u32; 2],
        rgba8: Arc<[u8]>,
        /// Normalized source crop window `[u0, v0, u1, v1]` in `0.0..=1.0` matching
        /// `SurfaceFit` / `SurfacePlace` framing (`[0.0, 0.0, 1.0, 1.0]` for uncropped images).
        crop: [f32; 4],
        tint: Option<Color>,
    },
}

/// Active per-pass recorder stored behind `Option<Box<SnapshotRecorder>>` inside
/// `PaintFastState` strictly during [`Runtime::frame_snapshot`].
#[derive(Default)]
pub(in crate::runtime::paint) struct SnapshotRecorder {
    pub(super) commands: Vec<PaintCommand>,
    pub(super) diagnostics: Vec<UnsupportedPaint>,
    pub(super) scopes: Vec<OpenScope>,
    /// Per-node `(start, end)` range inside `ancestor_ops` recording every `PushTransform` /
    /// `PushClip` opened by node `i`, replayed verbatim when a raised descendant escapes its
    /// ancestors' layers.
    pub(super) node_op_ranges: Vec<(u32, u32)>,
    pub(super) ancestor_ops: Vec<PaintCommand>,
    /// Index into `commands` where the current node's own leaf commands began (for brightness
    /// adjustment in `finish_node_paint`).
    pub(super) node_cmd_start: usize,
    /// Last `PushClip` rect pushed directly by the current node (device px), used to avoid
    /// duplicating an identical rectangular child clip when `clip_rounded` already clipped it.
    pub(super) node_round_mask: Option<(usize, [f32; 4])>,
    /// Active device-pixel fallback edges for open `NO_CLIP` axes on the current node.
    pub(super) node_open_bounds_px: [f32; 4],
    /// Whether `build()` is currently running the scratch masked-layout snapshot pass.
    pub(super) masked_pass: bool,
    /// Per-node masked layout poses computed by [`RuntimeCore::rebuild_masked_snapshot`] for
    /// `0..present_len` (empty outside a masked snapshot rebuild).
    pub(super) masked_poses: Vec<masked_layout::MaskedNodePose>,
}

#[derive(Clone, Copy)]
pub(super) struct OpenScope {
    pub(super) ancestor: usize,
    pub(super) pops: u8,
}

impl SnapshotRecorder {
    pub(super) fn reset_pass(&mut self, n_nodes: usize) {
        self.commands.clear();
        self.diagnostics.clear();
        self.scopes.clear();
        self.ancestor_ops.clear();
        self.node_op_ranges.clear();
        self.node_op_ranges.resize(n_nodes, (0, 0));
        self.node_cmd_start = 0;
        self.node_round_mask = None;
        self.node_open_bounds_px = [0.0; 4];
    }

    #[inline]
    pub(in crate::runtime::paint::build) fn masked_pose(&self, i: usize) -> Option<masked_layout::MaskedNodePose> {
        self.masked_poses.get(i).copied()
    }

    #[inline]
    pub(super) fn push(&mut self, cmd: PaintCommand) {
        self.commands.push(cmd);
    }

    #[inline]
    pub(super) fn record_ancestor_op(&mut self, node_idx: usize, cmd: PaintCommand) {
        if let Some(slot) = self.node_op_ranges.get_mut(node_idx) {
            let start = self.ancestor_ops.len() as u32;
            self.ancestor_ops.push(cmd);
            let end = self.ancestor_ops.len() as u32;
            if slot.0 == slot.1 {
                *slot = (start, end);
            } else if slot.1 == start {
                slot.1 = end;
            }
        }
    }

    #[inline]
    pub(super) fn push_scope(&mut self, ancestor: usize, pops: u8) {
        if pops > 0 {
            self.scopes.push(OpenScope { ancestor, pops });
        }
    }

    #[inline]
    pub(super) fn pop_one(&mut self) {
        if matches!(
            self.commands.last(),
            Some(
                PaintCommand::PushTransform(_)
                    | PaintCommand::PushClip(_)
                    | PaintCommand::PushOpacityGroup(_)
            )
        ) {
            self.commands.pop();
        } else {
            self.commands.push(PaintCommand::Pop);
        }
    }

    #[inline]
    pub(super) fn pop_scope(&mut self, scope: OpenScope) {
        for _ in 0..scope.pops {
            self.pop_one();
        }
    }

    #[inline]
    pub(super) fn warn(&mut self, feature: &'static str, key: Option<&str>) {
        self.diagnostics.push(UnsupportedPaint {
            feature,
            element_key: key.map(str::to_owned),
        });
    }
}

#[inline]
pub(super) fn inv_scale(s: f32) -> f32 {
    if s > 0.0 && s.is_finite() { 1.0 / s } else { 1.0 }
}

#[inline]
pub(super) fn xywh_pt(rect_px: [f32; 4], inv_s: f32) -> [f32; 4] {
    [
        rect_px[0] * inv_s,
        rect_px[1] * inv_s,
        rect_px[2].max(0.0) * inv_s,
        rect_px[3].max(0.0) * inv_s,
    ]
}

#[inline]
pub(super) fn edges_to_xywh_pt(edges_px: [f32; 4], inv_s: f32) -> [f32; 4] {
    [
        edges_px[0] * inv_s,
        edges_px[1] * inv_s,
        (edges_px[2] - edges_px[0]).max(0.0) * inv_s,
        (edges_px[3] - edges_px[1]).max(0.0) * inv_s,
    ]
}

#[inline]
pub(super) fn rounded_box_pt(rect_px: [f32; 4], radii_px: [f32; 4], inv_s: f32) -> RoundedBox {
    let rect = xywh_pt(rect_px, inv_s);
    let half = rect[2].min(rect[3]) * 0.5;
    let radii = radii_px.map(|v| (v.abs() * inv_s).clamp(0.0, half));
    RoundedBox { rect, radii }
}

/// True when all four edges of `clip` are finite and at least one edge is closed (inside
/// `NO_CLIP * 0.5`), including single-axis and single-edge half-open clips (`El::clip_x`,
/// `El::clip_y`, `truncate_clip`, `text_clip`, and `row_mask`).
#[inline]
pub(super) fn is_finite_clip(clip: [f32; 4]) -> bool {
    clip != NO_CLIP
        && clip[0].is_finite()
        && clip[1].is_finite()
        && clip[2].is_finite()
        && clip[3].is_finite()
        && (clip[0] > NO_CLIP[0] * 0.5
            || clip[1] > NO_CLIP[1] * 0.5
            || clip[2] < NO_CLIP[2] * 0.5
            || clip[3] < NO_CLIP[3] * 0.5)
}

/// Replaces any open [`NO_CLIP`] sentinel edge in `clip` with the matching edge of
/// `open_bounds_px` (the snapshot viewport in device pixels, or its inverse-mapped bounding box
/// inside a transformed layer) and converts the resulting edges to logical `[x, y, w, h]`.
#[inline]
pub(super) fn clip_edges_to_xywh_pt(
    clip: [f32; 4],
    open_bounds_px: [f32; 4],
    inv_s: f32,
) -> [f32; 4] {
    let clamped = [
        if clip[0] <= NO_CLIP[0] * 0.5 { open_bounds_px[0] } else { clip[0] },
        if clip[1] <= NO_CLIP[1] * 0.5 { open_bounds_px[1] } else { clip[1] },
        if clip[2] >= NO_CLIP[2] * 0.5 { open_bounds_px[2] } else { clip[2] },
        if clip[3] >= NO_CLIP[3] * 0.5 { open_bounds_px[3] } else { clip[3] },
    ];
    edges_to_xywh_pt(clamped, inv_s)
}

#[inline]
pub(super) fn turn_matrix_pt(angle: f32, pivot_px: [f32; 2], inv_s: f32) -> [f32; 6] {
    let px = pivot_px[0] * inv_s;
    let py = pivot_px[1] * inv_s;
    let (sn, c) = angle.sin_cos();
    [c, -sn, sn, c, px - c * px + sn * py, py - sn * px - c * py]
}

pub(super) use crate::runtime::paint::blend::unpremul_to_color;

#[inline]
pub(super) fn scale_color_alpha(c: Color, alpha: f32) -> Color {
    Color { a: (c.a * alpha).clamp(0.0, 1.0), ..c }
}

#[inline]
pub(super) fn icon_view_box(ic: &'static crate::text::Icon) -> [f32; 4] {
    ic.view_box().unwrap_or([0.0, 0.0, ic.view, ic.view])
}

#[inline]
pub(super) fn icon_source_view_box(ic: &crate::text::IconSource) -> [f32; 4] {
    let v = ic.view();
    ic.view_box().unwrap_or([0.0, 0.0, v, v])
}

#[inline]
pub(super) fn pixels_to_rgba_arc(pixels: &crate::pixels::Pixels) -> Option<([u32; 2], Arc<[u8]>)> {
    let (w, h, rgba) = pixels.to_rgba()?;
    (w > 0 && h > 0).then(|| ([w, h], Arc::<[u8]>::from(rgba)))
}

impl paint_state::PaintState {
    /// Whether this runtime is currently executing inside [`Runtime::frame_snapshot`] or
    /// [`Runtime::step_headless`].
    #[inline(always)]
    pub(in crate::runtime) fn is_snapshot(&self) -> bool {
        self.fast.snapshot.is_some() || self.fast.headless_step
    }

    /// Whether `build()` is currently running the scratch masked-layout snapshot rebuild.
    #[inline(always)]
    pub(in crate::runtime::paint::build) fn is_masked_snapshot_pass(&self) -> bool {
        self.fast.snapshot.as_deref().is_some_and(|rec| rec.masked_pass)
    }

    #[inline]
    pub(in crate::runtime::paint) fn snapshot_reset_pass(&mut self, n_nodes: usize) {
        if let Some(rec) = self.fast.snapshot.as_deref_mut() {
            rec.reset_pass(n_nodes);
        }
    }

    #[inline]
    pub(in crate::runtime) fn snapshot_warn(&mut self, feature: &'static str, key: Option<&str>) {
        if let Some(rec) = self.fast.snapshot.as_deref_mut() {
            rec.warn(feature, key);
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(super) fn open_turned_or_snapshot(
    paint: &mut paint_state::PaintState,
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    (i, key, surfaces): (usize, Option<&str>, usize),
    rect: [f32; 4],
    turn: crate::render::LayerTransform,
    clips: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>),
    s: f32,
) -> Option<usize> {
    if paint.is_snapshot() {
        paint.snapshot_open_turned_layer(i, key, turn, clips, s);
        None
    } else {
        Some(open_turned_layer(instances, layers, (i, surfaces), rect, turn, clips))
    }
}

impl RuntimeCore {
    /// Linear sRGB straight-alpha window clear colour (matches `blend::clear_color` prior to
    /// optional sRGB encoding).
    fn snapshot_clear_color(&self) -> Color {
        if self.transparent {
            if !self.host.backdrop_opaque_fallback {
                return Color::TRANSPARENT;
            }
            let root_fill = self
                .tree
                .nodes
                .get(self.app_root())
                .map_or(Color::TRANSPARENT, |n| self.color(n.id, P_FILL, n.vis.fill));
            let c = if root_fill.a >= 1.0 {
                root_fill
            } else {
                crate::system_material::fallback_fill(Color::TRANSPARENT, self.env.system_dark)
            };
            return Color { a: 1.0, ..c };
        }
        self.tree
            .nodes
            .get(self.app_root())
            .map_or(Color::BLACK, |n| Color { a: 1.0, ..self.color(n.id, P_FILL, n.vis.fill) })
    }

    /// Fallback device-pixel bounds for open [`NO_CLIP`] clip edges in [`Self::frame_snapshot`].
    /// Uses `[0, 0, viewport.w * s, viewport.h * s]` for upright nodes, or its inverse-mapped
    /// local bounding box inside a transformed (`Turn`) layer so visible rotated ink is not
    /// cropped against upright viewport edges.
    #[inline]
    pub(super) fn snapshot_open_bounds_px(&self, turn: Option<&Turn>, s: f32) -> [f32; 4] {
        let vp = [0.0, 0.0, self.viewport.0 * s, self.viewport.1 * s];
        let Some(turn) = turn else { return vp };
        let Some(mapped) = turn.inverse_bounds(vp) else { return vp };
        if mapped.iter().all(|v| v.is_finite()) { mapped } else { vp }
    }

    /// Advances one frame identically to [`Self::frame`] with GPU instance emission and
    /// glyph/image atlas rasterization suppressed strictly for the duration of this call.
    pub(crate) fn frame_snapshot(&mut self, app: &mut dyn AppDriver, dt: f64) -> SnapshotFrame {
        struct Guard<'a> {
            core: &'a mut RuntimeCore,
            completed: bool,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.core.paint.fast.snapshot = None;
                self.core.paint.keep.off_once = true;
                self.core.paint.keep.cycles.begin(0);
                self.core.paint.fast.headless_geom_only = true;
                if self.completed {
                    self.core.paint.fast.invalidate_upload_prefix();
                } else {
                    self.core.paint.fast.invalidate_idle();
                }
            }
        }
        self.paint.fast.snapshot = Some(Box::default());
        let mut guard = Guard { core: self, completed: false };
        let animating = guard.core.frame(app, dt);
        if guard.core.has_unmasked_secure_text() {
            guard.core.rebuild_masked_snapshot();
        }
        guard.completed = true;
        let mut rec = guard.core.paint.fast.snapshot.take().unwrap_or_default();
        while let Some(scope) = rec.scopes.pop() {
            rec.pop_scope(scope);
        }
        // Remap tree-node indices to presented `Runtime::elements()` indices when any tree node is
        // unpresented (keeps `element_index` exact even if hidden/unpresented nodes precede it).
        if guard.core.tree.nodes.iter().any(|n| guard.core.scene.presented(n.id).is_none()) {
            let mut next_elem = 0usize;
            let remap: Vec<Option<usize>> = guard
                .core
                .tree
                .nodes
                .iter()
                .map(|n| {
                    guard.core.scene.presented(n.id).map(|_| {
                        let idx = next_elem;
                        next_elem += 1;
                        idx
                    })
                })
                .collect();
            let map_idx = |slot: &mut Option<usize>| {
                *slot = slot.and_then(|i| remap.get(i).copied().flatten());
            };
            for cmd in &mut rec.commands {
                match cmd {
                    PaintCommand::Fill { element_index, .. }
                    | PaintCommand::Border { element_index, .. }
                    | PaintCommand::Outline { element_index, .. }
                    | PaintCommand::Caret { element_index, .. }
                    | PaintCommand::Icon { element_index, .. }
                    | PaintCommand::Image { element_index, .. } => map_idx(element_index),
                    PaintCommand::Text(run) => map_idx(&mut run.element_index),
                    PaintCommand::PushTransform(_)
                    | PaintCommand::PushClip(_)
                    | PaintCommand::PushOpacityGroup(_)
                    | PaintCommand::Pop => {}
                }
            }
        }
        let snapshot = FrameSnapshot {
            viewport: [guard.core.viewport.0, guard.core.viewport.1],
            device_scale: guard.core.env.scale,
            clear_color: guard.core.snapshot_clear_color(),
            srgb_blend: guard.core.paint.srgb_blend,
            commands: rec.commands,
            diagnostics: rec.diagnostics,
        };
        drop(guard);
        SnapshotFrame { animating, snapshot }
    }

    #[inline]
    pub(super) fn paint_or_snapshot_node_box(
        &mut self,
        node: primitives::NodePaint<'_>,
    ) -> (Option<usize>, Option<usize>, [f32; 4]) {
        if self.paint.fast.headless_step {
            (None, None, self.headless_step_node_box(node))
        } else if self.paint.is_snapshot() {
            (None, None, self.snapshot_node_box(node))
        } else {
            self.paint_node_box(node)
        }
    }



    /// Snapshot stand-in for `paint_app_drag_preview` (emits no GPU instances).
    #[cold]
    #[inline(never)]
    pub(super) fn snapshot_drag_preview(&mut self) {
        self.pointer.app_drag.preview.clear_drawn();
        if crate::app_drag::peek_global().is_some() && self.app_drag_window_pointer().is_some() {
            self.paint.snapshot_warn("drag_preview", None);
        }
    }

    /// Snapshot stand-in for `help::draw_tooltip` (emits card fill/border and a diagnostic for
    /// tooltip text/arrow/shadows without rasterizing into the glyph atlas).
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn snapshot_tooltip(
        &mut self,
        r_px: [f32; 4],
        bounds_pt: [f32; 4],
        radius_pt: f32,
        fill: Color,
        ring: Option<(f32, Color)>,
        alpha: f32,
        s: f32,
        has_shadow: bool,
        has_arrow: bool,
        has_content: bool,
    ) -> [f32; 4] {
        let inv_s = inv_scale(s);
        let shape = rounded_box_pt(r_px, [radius_pt * s; 4], inv_s);
        if let Some(rec) = self.paint.fast.snapshot.as_deref_mut() {
            if has_shadow {
                rec.warn("shadow", None);
            }
            let fc = scale_color_alpha(fill, alpha);
            if shape.rect[2] > 0.0 && shape.rect[3] > 0.0 && fc.a > 0.0005 {
                rec.push(PaintCommand::Fill {
                    element_index: None,
                    key: None,
                    role: "tooltip",
                    shape,
                    color: fc,
                    text_line_index: None,
                    text_bytes: None,
                    decoration_style: None,
                    composition_target: false,
                });
            }
            if let Some((rw, rc)) = ring {
                let bc = scale_color_alpha(rc, alpha);
                if rw > 0.0 && bc.a > 0.0005 {
                    rec.push(PaintCommand::Border {
                        element_index: None,
                        shape,
                        widths: [rw; 4],
                        color: bc,
                        dash: None,
                    });
                }
            }
            if has_arrow || has_content {
                rec.warn("tooltip", None);
            }
        }
        bounds_pt
    }
}
