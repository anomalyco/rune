//! Public pre-rasterization semantic frame snapshot data types shared by
//! `runtime::paint::build::snapshot` and its lean no-`headless` stub.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::Color;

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
    /// `"backdrop_blur"`, `"shader"`, `"soft_clip"`, `"text_flight"`).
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
    /// `role` identifies semantic intent: `"surface"`, `"dot_cycle"`, `"grid_fill"`, `"selection"`, `"highlight"`,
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

// ---------------------------------------------------------------------------
// Internal cross-crate constructors preserving `#[non_exhaustive]` on the
// public snapshot types above (`rune-runtime-paint` constructs them without
// weakening semver guarantees for downstream consumers).
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub struct SnapshotFrameFields {
    pub animating: bool,
    pub snapshot: FrameSnapshot,
}

impl SnapshotFrame {
    #[doc(hidden)]
    #[inline]
    pub fn from_fields(f: SnapshotFrameFields) -> Self {
        Self {
            animating: f.animating,
            snapshot: f.snapshot,
        }
    }
}

#[doc(hidden)]
pub struct FrameSnapshotFields {
    pub viewport: [f32; 2],
    pub device_scale: f32,
    pub clear_color: Color,
    pub srgb_blend: bool,
    pub commands: Vec<PaintCommand>,
    pub diagnostics: Vec<UnsupportedPaint>,
}

impl FrameSnapshot {
    #[doc(hidden)]
    #[inline]
    pub fn from_fields(f: FrameSnapshotFields) -> Self {
        Self {
            viewport: f.viewport,
            device_scale: f.device_scale,
            clear_color: f.clear_color,
            srgb_blend: f.srgb_blend,
            commands: f.commands,
            diagnostics: f.diagnostics,
        }
    }
}

#[doc(hidden)]
pub struct UnsupportedPaintFields {
    pub feature: &'static str,
    pub element_key: Option<String>,
}

impl UnsupportedPaint {
    #[doc(hidden)]
    #[inline]
    pub fn from_fields(f: UnsupportedPaintFields) -> Self {
        Self {
            feature: f.feature,
            element_key: f.element_key,
        }
    }
}

#[doc(hidden)]
pub struct PaintTextRunFields {
    pub element_index: Option<usize>,
    pub key: Option<Arc<str>>,
    pub line_index: usize,
    pub display: Arc<str>,
    pub bytes: std::ops::Range<usize>,
    pub baseline_origin: [f32; 2],
    pub style: crate::TextStyle,
    pub resolved_family: Arc<str>,
    pub color: Color,
    pub underline: Option<crate::DecorationStyle>,
    pub strikethrough: Option<crate::DecorationStyle>,
    pub overline: Option<crate::DecorationStyle>,
    pub link_url: Option<Arc<str>>,
    pub rtl: bool,
    pub redacted: bool,
    pub placeholder: bool,
    pub marker: bool,
    pub clusters: Vec<PaintCluster>,
}

impl PaintTextRun {
    #[doc(hidden)]
    #[inline]
    pub fn from_fields(f: PaintTextRunFields) -> Self {
        Self {
            element_index: f.element_index,
            key: f.key,
            line_index: f.line_index,
            display: f.display,
            bytes: f.bytes,
            baseline_origin: f.baseline_origin,
            style: f.style,
            resolved_family: f.resolved_family,
            color: f.color,
            underline: f.underline,
            strikethrough: f.strikethrough,
            overline: f.overline,
            link_url: f.link_url,
            rtl: f.rtl,
            redacted: f.redacted,
            placeholder: f.placeholder,
            marker: f.marker,
            clusters: f.clusters,
        }
    }
}

#[doc(hidden)]
pub struct PaintFillFields {
    pub element_index: Option<usize>,
    pub key: Option<Arc<str>>,
    pub role: &'static str,
    pub shape: RoundedBox,
    pub color: Color,
    pub text_line_index: Option<usize>,
    pub text_bytes: Option<std::ops::Range<usize>>,
    pub decoration_style: Option<crate::DecorationStyle>,
    pub composition_target: bool,
}

#[doc(hidden)]
pub struct PaintBorderFields {
    pub element_index: Option<usize>,
    pub shape: RoundedBox,
    pub widths: [f32; 4],
    pub color: Color,
    pub dash: Option<[f32; 2]>,
}

#[doc(hidden)]
pub struct PaintOutlineFields {
    pub element_index: Option<usize>,
    pub shape: RoundedBox,
    pub width: f32,
    pub offset: f32,
    pub color: Color,
}

#[doc(hidden)]
pub struct PaintCaretFields {
    pub element_index: Option<usize>,
    pub rect: [f32; 4],
    pub color: Color,
    pub style: crate::CaretStyle,
    pub kind: CaretKind,
    pub line_index: Option<usize>,
    pub byte_offset: Option<usize>,
    pub anchor_x: Option<f32>,
}

#[doc(hidden)]
pub struct PaintIconFields {
    pub element_index: Option<usize>,
    pub rect: [f32; 4],
    pub name: std::borrow::Cow<'static, str>,
    pub svg: std::borrow::Cow<'static, str>,
    pub view_box: [f32; 4],
    pub tint: Option<Color>,
    pub rotation: f32,
}

#[doc(hidden)]
pub struct PaintImageFields {
    pub element_index: Option<usize>,
    pub rect: [f32; 4],
    pub size_px: [u32; 2],
    pub rgba8: Arc<[u8]>,
    pub crop: [f32; 4],
    pub tint: Option<Color>,
}

impl PaintCommand {
    #[doc(hidden)]
    #[inline]
    pub fn fill(f: PaintFillFields) -> Self {
        Self::Fill {
            element_index: f.element_index,
            key: f.key,
            role: f.role,
            shape: f.shape,
            color: f.color,
            text_line_index: f.text_line_index,
            text_bytes: f.text_bytes,
            decoration_style: f.decoration_style,
            composition_target: f.composition_target,
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn border(f: PaintBorderFields) -> Self {
        Self::Border {
            element_index: f.element_index,
            shape: f.shape,
            widths: f.widths,
            color: f.color,
            dash: f.dash,
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn outline(f: PaintOutlineFields) -> Self {
        Self::Outline {
            element_index: f.element_index,
            shape: f.shape,
            width: f.width,
            offset: f.offset,
            color: f.color,
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn caret(f: PaintCaretFields) -> Self {
        Self::Caret {
            element_index: f.element_index,
            rect: f.rect,
            color: f.color,
            style: f.style,
            kind: f.kind,
            line_index: f.line_index,
            byte_offset: f.byte_offset,
            anchor_x: f.anchor_x,
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn icon(f: PaintIconFields) -> Self {
        Self::Icon {
            element_index: f.element_index,
            rect: f.rect,
            name: f.name,
            svg: f.svg,
            view_box: f.view_box,
            tint: f.tint,
            rotation: f.rotation,
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn image(f: PaintImageFields) -> Self {
        Self::Image {
            element_index: f.element_index,
            rect: f.rect,
            size_px: f.size_px,
            rgba8: f.rgba8,
            crop: f.crop,
            tint: f.tint,
        }
    }
}
