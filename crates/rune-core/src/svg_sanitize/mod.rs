#![forbid(unsafe_code)]
//! Fail-closed hostile-SVG sanitizer and viewBox normalizer for restricted plain-geometry icons.
//!
//! This module implements strict admission for **restricted vector icons** (plain geometry plus
//! bounded monochrome SMIL animation), not a general security guarantee for arbitrary browser SVG.
//! Every untrusted input is checked against [`SvgLimits`] before re-emission:
//!
//! - Enforces hard caps on raw bytes, XML nesting depth, element count, shape count, opacity-layer
//!   count, SMIL animation count, attributes per tag, path bytes and commands, polyline/polygon
//!   numbers, keyframes, dash entries, transform operations, clock bounds, and coordinate bounds.
//! - Rejects NUL and disallowed XML 1.0 control bytes, `<!DOCTYPE>`, `<!ENTITY>`, `<![CDATA[`,
//!   all `<!` declarations, `--` inside XML comments, non-XML processing instructions (including
//!   `<?xml-stylesheet?>`), duplicate or non-leading `<?xml ...?>` declarations, and every entity
//!   reference outside the five built-in XML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`).
//! - Restricts elements to an exact unprefixed allowlist (`svg`, `g`, `path`, `circle`, `ellipse`,
//!   `rect`, `line`, `polyline`, `polygon`, `animate`, `animateTransform`, `set`, plus skipped
//!   `title`/`desc`), rejecting `<script>`, namespace-prefixed `<svg:script>`, `<foreignObject>`,
//!   `<iframe>`, `<object>`, `<embed>`, `<image>`, `<use>`, `<style>`, `<filter>`, `<mask>`,
//!   `<clipPath>`, nested `<svg>`, and all other elements.
//! - Rejects `on*` event handlers, external/local reference attributes (`href`, `xlink:href`,
//!   `src`, `filter`, `clip-path`, `mask`, `marker-*`), obfuscated URL schemes (`url(`,
//!   `javascript:`, `vbscript:`, `data:`, `http:`, `https:`, `file:`, `ftp:`, `blob:`,
//!   `expression(`, `@import`), CSS escapes, and arbitrary CSS properties.
//! - Re-emits canonical XML-escaped inner SVG markup normalized onto a square `0 0 view view`
//!   canvas, preserving root presentation attributes and centring translation on an outer `<g>`.

mod path;
mod scan;
mod scratch;
mod validate;
mod values;

use std::fmt;

use scan::{Scanner, Token, emit_attr_buf, eq_byte, find_swar, validate_entities};
use scratch::{AttrBuf, SanitizeScratch, StackEntry, with_sanitize_scratch};
use validate::{validate_anim, validate_group, validate_metadata, validate_root, validate_shape};
use values::{IDENTITY_CTM, push_fmt_num};

/// Hard admission limits for [`sanitize_svg`].
///
/// [`Self::DEFAULT_ICON`] is the single source of truth shared with Rune's bounded monochrome SMIL
/// icon compiler (`rune_text::icon::anim::parse`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvgLimits {
    pub max_svg_bytes: usize,
    pub max_output_bytes: usize,
    pub max_depth: usize,
    pub max_elements: usize,
    pub max_shapes: usize,
    pub max_layers: usize,
    pub max_animations: usize,
    pub max_attrs_per_tag: usize,
    pub max_path_bytes: usize,
    pub max_path_commands: usize,
    pub max_points_numbers: usize,
    pub max_keyframes: usize,
    pub max_dash_entries: usize,
    pub min_dash_sum: f32,
    pub max_transform_ops: usize,
    pub min_view_dim: f32,
    pub max_view_dim: f32,
    pub min_dur_secs: f32,
    pub max_clock_secs: f32,
    pub max_repeat_count: f32,
    pub max_coord: f32,
    pub max_stroke_width: f32,
    pub max_scale: f32,
    pub max_skew_deg: f32,
    pub min_spline_y: f32,
    pub max_spline_y: f32,
}

impl SvgLimits {
    pub const MAX_SVG_BYTES: usize = 32 * 1024;
    pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
    pub const MAX_DEPTH: usize = 16;
    pub const MAX_ELEMENTS: usize = 128;
    pub const MAX_SHAPES: usize = 64;
    pub const MAX_LAYERS: usize = 8;
    pub const MAX_ANIMATIONS: usize = 16;
    pub const MAX_ATTRS_PER_TAG: usize = 32;
    pub const MAX_PATH_BYTES: usize = 16 * 1024;
    pub const MAX_PATH_COMMANDS: usize = 1024;
    pub const MAX_POINTS_NUMBERS: usize = 1024;
    pub const MAX_KEYFRAMES: usize = 64;
    pub const MAX_DASH_ENTRIES: usize = 32;
    pub const MIN_DASH_SUM: f32 = 0.5;
    pub const MAX_TRANSFORM_OPS: usize = 8;
    pub const MIN_VIEW_DIM: f32 = 1.0;
    pub const MAX_VIEW_DIM: f32 = 4096.0;
    pub const MIN_DUR_SECS: f32 = 0.016;
    pub const MAX_CLOCK_SECS: f32 = 3600.0;
    pub const MAX_REPEAT_COUNT: f32 = 10_000.0;
    pub const MAX_COORD: f32 = 4096.0;
    pub const MAX_STROKE_WIDTH: f32 = 256.0;
    pub const MAX_SCALE: f32 = 64.0;
    pub const MAX_SKEW_DEG: f32 = 85.0;
    pub const MIN_SPLINE_Y: f32 = -4.0;
    pub const MAX_SPLINE_Y: f32 = 5.0;

    /// Default limits for untrusted plugin or runtime-registered icons.
    pub const DEFAULT_ICON: Self = Self {
        max_svg_bytes: Self::MAX_SVG_BYTES,
        max_output_bytes: Self::MAX_OUTPUT_BYTES,
        max_depth: Self::MAX_DEPTH,
        max_elements: Self::MAX_ELEMENTS,
        max_shapes: Self::MAX_SHAPES,
        max_layers: Self::MAX_LAYERS,
        max_animations: Self::MAX_ANIMATIONS,
        max_attrs_per_tag: Self::MAX_ATTRS_PER_TAG,
        max_path_bytes: Self::MAX_PATH_BYTES,
        max_path_commands: Self::MAX_PATH_COMMANDS,
        max_points_numbers: Self::MAX_POINTS_NUMBERS,
        max_keyframes: Self::MAX_KEYFRAMES,
        max_dash_entries: Self::MAX_DASH_ENTRIES,
        min_dash_sum: Self::MIN_DASH_SUM,
        max_transform_ops: Self::MAX_TRANSFORM_OPS,
        min_view_dim: Self::MIN_VIEW_DIM,
        max_view_dim: Self::MAX_VIEW_DIM,
        min_dur_secs: Self::MIN_DUR_SECS,
        max_clock_secs: Self::MAX_CLOCK_SECS,
        max_repeat_count: Self::MAX_REPEAT_COUNT,
        max_coord: Self::MAX_COORD,
        max_stroke_width: Self::MAX_STROKE_WIDTH,
        max_scale: Self::MAX_SCALE,
        max_skew_deg: Self::MAX_SKEW_DEG,
        min_spline_y: Self::MIN_SPLINE_Y,
        max_spline_y: Self::MAX_SPLINE_Y,
    };
}

impl Default for SvgLimits {
    fn default() -> Self {
        Self::DEFAULT_ICON
    }
}

/// Canonicalized, restricted plain-geometry icon SVG produced by [`sanitize_svg`].
#[derive(Clone, Debug, PartialEq)]
pub struct SanitizedSvg {
    /// Square normalized viewBox side (`0 0 view view`).
    pub view: f32,
    /// Re-emitted canonical XML-escaped inner SVG fragment (without the outer `<svg>` wrapper).
    pub body: String,
    /// True when at least one SMIL animation element (`<animate>`, `<animateTransform>`, `<set>`)
    /// was admitted.
    pub animated: bool,
    /// True when the canonical body paints explicit hex colours (`fill="#..."`, `stroke="#..."`,
    /// `stop-color="#..."`). Multi-colour icons render statically even when declaring SMIL tags.
    pub is_color: bool,
}

/// Category of rejection reported by [`SvgDiagnostic`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SvgDiagnosticKind {
    Empty,
    LimitExceeded,
    MalformedXml,
    DisallowedProlog,
    DisallowedElement,
    DisallowedAttribute,
    DisallowedReference,
    DisallowedEntity,
    DisallowedCssProperty,
    InvalidValue,
}

/// Structured diagnostic naming why [`sanitize_svg`] refused an SVG input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgDiagnostic {
    pub kind: SvgDiagnosticKind,
    pub message: String,
    pub element: Option<String>,
    pub attribute: Option<String>,
}

pub(super) type SanitizeResult<T> = Result<T, Box<SvgDiagnostic>>;

impl SvgDiagnostic {
    fn new(kind: SvgDiagnosticKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            element: None,
            attribute: None,
        }
    }

    fn on_element(
        kind: SvgDiagnosticKind,
        element: &str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            element: Some(element.to_owned()),
            attribute: None,
        }
    }

    fn on_attr(
        kind: SvgDiagnosticKind,
        element: &str,
        attribute: &str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            element: Some(element.to_owned()),
            attribute: Some(attribute.to_owned()),
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn err_new(kind: SvgDiagnosticKind, message: impl Into<String>) -> Box<Self> {
        Box::new(Self::new(kind, message))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn err_element(
        kind: SvgDiagnosticKind,
        element: &str,
        message: impl Into<String>,
    ) -> Box<Self> {
        Box::new(Self::on_element(kind, element, message))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn err_attr(
        kind: SvgDiagnosticKind,
        element: &str,
        attribute: &str,
        message: impl Into<String>,
    ) -> Box<Self> {
        Box::new(Self::on_attr(kind, element, attribute, message))
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Box<SvgDiagnostic>>() == 8);
    assert!(std::mem::size_of::<SanitizeResult<()>>() == 8);
};

impl fmt::Display for SvgDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SvgDiagnostic {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagKind {
    Svg,
    Group,
    Shape(ShapeKind),
    Anim(AnimKind),
    Skip,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ShapeKind {
    Path,
    Circle,
    Ellipse,
    Rect,
    Line,
    Polyline,
    Polygon,
}

impl ShapeKind {
    pub(super) const fn tag(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Circle => "circle",
            Self::Ellipse => "ellipse",
            Self::Rect => "rect",
            Self::Line => "line",
            Self::Polyline => "polyline",
            Self::Polygon => "polygon",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnimKind {
    Animate,
    AnimateTransform,
    Set,
}

impl AnimKind {
    pub(super) const fn tag(self) -> &'static str {
        match self {
            Self::Animate => "animate",
            Self::AnimateTransform => "animateTransform",
            Self::Set => "set",
        }
    }
}

/// Plain-geometry presentation attributes allowed on `<svg>`, `<g>`, shapes, and inside validated
/// `style="..."` declarations.
pub(super) const PRESENTATION_ATTRS: [&str; 19] = [
    "fill",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "fill-rule",
    "clip-rule",
    "opacity",
    "fill-opacity",
    "stroke-opacity",
    "paint-order",
    "shape-rendering",
    "vector-effect",
    "visibility",
    "display",
    "color",
];

/// Validates and canonicalizes an untrusted restricted icon SVG using [`SvgLimits::DEFAULT_ICON`].
pub fn admit_icon_svg(raw: &str) -> Result<SanitizedSvg, SvgDiagnostic> {
    sanitize_svg(raw, &SvgLimits::DEFAULT_ICON)
}

/// Validates and canonicalizes an untrusted restricted icon SVG against `limits`.
///
/// Fails closed on any malformed XML, DTD/entity declaration, non-XML processing instruction,
/// disallowed element (including namespace-prefixed tags such as `<svg:script>`), event handler,
/// URL reference, disallowed CSS property, or exceeded limit.
pub fn sanitize_svg(raw: &str, limits: &SvgLimits) -> Result<SanitizedSvg, SvgDiagnostic> {
    sanitize_svg_inner(raw, limits).map_err(|diag| *diag)
}

fn sanitize_svg_inner(raw: &str, limits: &SvgLimits) -> SanitizeResult<SanitizedSvg> {
    if raw.is_empty() {
        return Err(SvgDiagnostic::err_new(SvgDiagnosticKind::Empty, "empty SVG"));
    }
    if raw.len() > limits.max_svg_bytes {
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::LimitExceeded,
            format!(
                "SVG size {} bytes exceeds {} byte limit",
                raw.len(),
                limits.max_svg_bytes
            ),
        ));
    }
    check_control_bytes(raw)?;
    with_sanitize_scratch(|scratch| sanitize_svg_with_scratch(raw, limits, scratch))
}

fn sanitize_svg_with_scratch(
    raw: &str,
    limits: &SvgLimits,
    scratch: &mut SanitizeScratch,
) -> SanitizeResult<SanitizedSvg> {
    let mut parser = Scanner::new(raw, limits.max_attrs_per_tag);
    let src = parser.source();
    let raw_attrs = &mut scratch.raw_attrs;
    let out_attrs = &mut scratch.out_attrs;
    let stack = &mut scratch.stack;
    let work = &mut scratch.work;
    stack.clear();
    let mut elements = 0usize;
    let mut shapes = 0usize;
    let mut layers = 0usize;
    let mut animations = 0usize;
    let mut saw_root = false;
    let mut view_side = 16.0f32;
    let mut wrap_open = false;
    let mut body = String::with_capacity(raw.len().min(4096).min(limits.max_output_bytes));

    while let Some(tok) = parser.next_token_into(raw_attrs)? {
        match tok {
            Token::Text(txt) => {
                if stack.last().is_some_and(|e| e.kind == TagKind::Skip) {
                    validate_entities(txt)?;
                } else if !txt.trim().is_empty() {
                    return Err(SvgDiagnostic::err_new(
                        SvgDiagnosticKind::InvalidValue,
                        "unexpected text content in SVG",
                    ));
                }
            }
            Token::Close(name) => {
                let Some(entry) = stack.pop() else {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        format!("unmatched closing tag </{name}>"),
                    ));
                };
                if entry.name != name {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        format!(
                            "mismatched closing tag </{name}> (expected </{}>)",
                            entry.name
                        ),
                    ));
                }
                match entry.kind {
                    TagKind::Svg => {
                        if wrap_open {
                            body.push_str("</g>");
                            wrap_open = false;
                        }
                    }
                    TagKind::Skip => {}
                    TagKind::Group | TagKind::Shape(_) | TagKind::Anim(_) => {
                        body.push_str("</");
                        body.push_str(name);
                        body.push('>');
                    }
                }
            }
            Token::Open { name, self_closing } => {
                if stack.last().is_some_and(|e| e.kind == TagKind::Skip) {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::DisallowedElement,
                        name,
                        format!("nested element <{name}> inside metadata tag"),
                    ));
                }
                let (canon_name, kind) = classify_tag(name)?;
                if !saw_root {
                    if kind != TagKind::Svg {
                        return Err(SvgDiagnostic::err_element(
                            SvgDiagnosticKind::DisallowedElement,
                            name,
                            format!("root element must be <svg>, got <{name}>"),
                        ));
                    }
                    saw_root = true;
                } else if stack.is_empty() {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::MalformedXml,
                        name,
                        format!("trailing element <{name}> after </svg>"),
                    ));
                } else if kind == TagKind::Svg {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::DisallowedElement,
                        name,
                        "nested <svg> is not allowed",
                    ));
                }

                elements += 1;
                if elements > limits.max_elements {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::LimitExceeded,
                        name,
                        format!("SVG exceeds element limit ({})", limits.max_elements),
                    ));
                }
                if stack.last().is_some_and(|e| matches!(e.kind, TagKind::Anim(_))) {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::DisallowedElement,
                        name,
                        format!("nested element <{name}> inside animation tag"),
                    ));
                }
                if stack
                    .last()
                    .is_some_and(|e| matches!(e.kind, TagKind::Shape(_)))
                    && !matches!(kind, TagKind::Anim(_) | TagKind::Skip)
                {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::DisallowedElement,
                        name,
                        format!("nested element <{name}> inside shape tag"),
                    ));
                }
                if stack.len() + usize::from(wrap_open) + usize::from(!self_closing)
                    > limits.max_depth
                {
                    return Err(SvgDiagnostic::err_element(
                        SvgDiagnosticKind::LimitExceeded,
                        name,
                        format!("SVG exceeds nesting depth limit ({})", limits.max_depth),
                    ));
                }

                match kind {
                    TagKind::Svg => {
                        let (side, tx, ty) =
                            validate_root(src, raw_attrs, out_attrs, work, limits)?;
                        view_side = side;
                        if !self_closing {
                            let need_tx = tx.abs() > 1e-4 || ty.abs() > 1e-4;
                            if need_tx || !out_attrs.is_empty() {
                                if 2 > limits.max_depth {
                                    return Err(SvgDiagnostic::err_element(
                                        SvgDiagnosticKind::LimitExceeded,
                                        name,
                                        format!(
                                            "SVG exceeds nesting depth limit ({})",
                                            limits.max_depth
                                        ),
                                    ));
                                }
                                if has_translucent_opacity(out_attrs) {
                                    layers += 1;
                                    if layers > limits.max_layers {
                                        return Err(SvgDiagnostic::err_element(
                                            SvgDiagnosticKind::LimitExceeded,
                                            name,
                                            format!(
                                                "SVG exceeds opacity layer limit ({})",
                                                limits.max_layers
                                            ),
                                        ));
                                    }
                                }
                                body.push_str("<g");
                                if need_tx {
                                    body.push_str(r#" transform="translate("#);
                                    push_fmt_num(&mut body, tx);
                                    body.push(' ');
                                    push_fmt_num(&mut body, ty);
                                    body.push_str(r#")""#);
                                }
                                emit_attr_buf(&mut body, out_attrs);
                                body.push('>');
                                wrap_open = true;
                            }
                            let root_ctm = if need_tx {
                                [1.0, 0.0, 0.0, 1.0, f64::from(tx), f64::from(ty)]
                            } else {
                                IDENTITY_CTM
                            };
                            stack.push(StackEntry {
                                name: canon_name,
                                kind,
                                ctm: root_ctm,
                            });
                        }
                    }
                    TagKind::Skip => {
                        validate_metadata(name, src, raw_attrs, work)?;
                        let ctm = stack.last().map_or(IDENTITY_CTM, |e| e.ctm);
                        if !self_closing {
                            stack.push(StackEntry {
                                name: canon_name,
                                kind,
                                ctm,
                            });
                        }
                    }
                    TagKind::Group => {
                        let parent_ctm = stack.last().map_or(IDENTITY_CTM, |e| e.ctm);
                        let ctm =
                            validate_group(src, raw_attrs, parent_ctm, out_attrs, work, limits)?;
                        if has_translucent_opacity(out_attrs) {
                            layers += 1;
                            if layers > limits.max_layers {
                                return Err(SvgDiagnostic::err_element(
                                    SvgDiagnosticKind::LimitExceeded,
                                    name,
                                    format!(
                                        "SVG exceeds opacity layer limit ({})",
                                        limits.max_layers
                                    ),
                                ));
                            }
                        }
                        body.push_str("<g");
                        emit_attr_buf(&mut body, out_attrs);
                        if self_closing {
                            body.push_str("/>");
                        } else {
                            body.push('>');
                            stack.push(StackEntry {
                                name: canon_name,
                                kind,
                                ctm,
                            });
                        }
                    }
                    TagKind::Shape(sk) => {
                        shapes += 1;
                        if shapes > limits.max_shapes {
                            return Err(SvgDiagnostic::err_element(
                                SvgDiagnosticKind::LimitExceeded,
                                name,
                                format!("SVG exceeds shape limit ({})", limits.max_shapes),
                            ));
                        }
                        let parent_ctm = stack.last().map_or(IDENTITY_CTM, |e| e.ctm);
                        let ctm = validate_shape(
                            sk, src, raw_attrs, parent_ctm, out_attrs, work, limits,
                        )?;
                        body.push('<');
                        body.push_str(name);
                        emit_attr_buf(&mut body, out_attrs);
                        if self_closing {
                            body.push_str("/>");
                        } else {
                            body.push('>');
                            stack.push(StackEntry {
                                name: canon_name,
                                kind,
                                ctm,
                            });
                        }
                    }
                    TagKind::Anim(ak) => {
                        if !stack
                            .last()
                            .is_some_and(|e| matches!(e.kind, TagKind::Group | TagKind::Shape(_)))
                        {
                            return Err(SvgDiagnostic::err_element(
                                SvgDiagnosticKind::InvalidValue,
                                name,
                                format!("animation <{name}> must sit inside a shape or group"),
                            ));
                        }
                        animations += 1;
                        if animations > limits.max_animations {
                            return Err(SvgDiagnostic::err_element(
                                SvgDiagnosticKind::LimitExceeded,
                                name,
                                format!("SVG exceeds animation limit ({})", limits.max_animations),
                            ));
                        }
                        validate_anim(ak, src, raw_attrs, out_attrs, work, limits)?;
                        let ctm = stack.last().map_or(IDENTITY_CTM, |e| e.ctm);
                        body.push('<');
                        body.push_str(name);
                        emit_attr_buf(&mut body, out_attrs);
                        if self_closing {
                            body.push_str("/>");
                        } else {
                            body.push('>');
                            stack.push(StackEntry {
                                name: canon_name,
                                kind,
                                ctm,
                            });
                        }
                    }
                }
            }
        }
        if body.len() > limits.max_output_bytes {
            return Err(SvgDiagnostic::err_new(
                SvgDiagnosticKind::LimitExceeded,
                format!(
                    "sanitized SVG body {} bytes exceeds {} byte limit",
                    body.len(),
                    limits.max_output_bytes
                ),
            ));
        }
    }
    if !saw_root || !stack.is_empty() {
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::MalformedXml,
            "incomplete SVG document",
        ));
    }
    if shapes == 0 {
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::InvalidValue,
            "SVG draws no geometry",
        ));
    }
    let is_color = ["fill=\"#", "stroke=\"#", "stop-color=\"#"]
        .iter()
        .any(|p| body.contains(p));
    Ok(SanitizedSvg {
        view: view_side,
        body,
        animated: animations > 0,
        is_color,
    })
}

fn has_translucent_opacity(attrs: &AttrBuf) -> bool {
    attrs
        .get("opacity")
        .is_some_and(|v| v.parse::<f32>().is_ok_and(|o| o < 1.0))
}

const SWAR_CTRL_HI: u64 = 0xe0e0_e0e0_e0e0_e0e0u64;

/// Strictly carry-free mask setting bit 7 of each lane with `b < 0x20` and `b` not in `\t\n\r`.
#[inline]
const fn disallowed_ctrl_mask(w: u64) -> u64 {
    let ctrl = eq_byte(w & SWAR_CTRL_HI, 0);
    if ctrl == 0 {
        return 0;
    }
    ctrl & !(eq_byte(w, b'\t') | eq_byte(w, b'\n') | eq_byte(w, b'\r'))
}

#[inline]
const fn is_disallowed_ctrl(b: u8) -> bool {
    b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')
}

fn check_control_bytes(src: &str) -> SanitizeResult<()> {
    let bytes = src.as_bytes();
    let hit = find_swar(bytes, disallowed_ctrl_mask, is_disallowed_ctrl);
    let Some(&b) = bytes.get(hit) else {
        return Ok(());
    };
    if b == 0 {
        return Err(SvgDiagnostic::err_new(
            SvgDiagnosticKind::MalformedXml,
            "SVG contains NUL byte",
        ));
    }
    Err(SvgDiagnostic::err_new(
        SvgDiagnosticKind::MalformedXml,
        format!("SVG contains disallowed control byte 0x{b:02x}"),
    ))
}

fn classify_tag(name: &str) -> SanitizeResult<(&'static str, TagKind)> {
    match name {
        "svg" => Ok(("svg", TagKind::Svg)),
        "g" => Ok(("g", TagKind::Group)),
        "path" => Ok(("path", TagKind::Shape(ShapeKind::Path))),
        "circle" => Ok(("circle", TagKind::Shape(ShapeKind::Circle))),
        "ellipse" => Ok(("ellipse", TagKind::Shape(ShapeKind::Ellipse))),
        "rect" => Ok(("rect", TagKind::Shape(ShapeKind::Rect))),
        "line" => Ok(("line", TagKind::Shape(ShapeKind::Line))),
        "polyline" => Ok(("polyline", TagKind::Shape(ShapeKind::Polyline))),
        "polygon" => Ok(("polygon", TagKind::Shape(ShapeKind::Polygon))),
        "animate" => Ok(("animate", TagKind::Anim(AnimKind::Animate))),
        "animateTransform" => Ok(("animateTransform", TagKind::Anim(AnimKind::AnimateTransform))),
        "set" => Ok(("set", TagKind::Anim(AnimKind::Set))),
        "title" => Ok(("title", TagKind::Skip)),
        "desc" => Ok(("desc", TagKind::Skip)),
        _ => Err(SvgDiagnostic::err_element(
            SvgDiagnosticKind::DisallowedElement,
            name,
            format!("disallowed element <{name}>"),
        )),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "../svg_sanitize_fast_tests.rs"]
mod fast_tests;
