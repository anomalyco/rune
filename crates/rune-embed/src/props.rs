//! Node property definitions ([`NodeProps`], [`PropsPatch`], [`PropChange`]) and
//! finite-float sanitization / patch-application helpers.

use crate::types::{
    ClipMode, ColorSpec, CursorKind, InputModeKind, ItemsAlign, Justify, Limits, PatchError,
    RoleKind, ScrollMode, TextAlign,
};
/// Three-state change wrapper for partial property patches ([`PropsPatch`]).
///
/// In JSON:
/// - omitted field -> [`Self::Keep`]
/// - explicit `null` -> [`Self::Clear`]
/// - value -> [`Self::Set`]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PropChange<T> {
    /// Leave the existing property unchanged.
    #[default]
    Keep,
    /// Reset the optional property to `None`.
    Clear,
    /// Replace the optional property with `Some(value)`.
    Set(T),
}

impl<T> PropChange<T> {
    /// Returns `true` when this change leaves the property untouched.
    #[inline]
    pub const fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }

    /// Applies this change to `slot`, returning `true` when `slot` changed.
    #[inline]
    pub fn apply_to(self, slot: &mut Option<T>) -> bool
    where
        T: PartialEq,
    {
        match self {
            Self::Keep => false,
            Self::Clear => slot.take().is_some(),
            Self::Set(value) => {
                if slot.as_ref() == Some(&value) {
                    false
                } else {
                    *slot = Some(value);
                    true
                }
            }
        }
    }
}

#[cfg(feature = "json")]
impl<T: serde::Serialize> serde::Serialize for PropChange<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Keep | Self::Clear => serializer.serialize_none(),
            Self::Set(v) => v.serialize(serializer),
        }
    }
}

#[cfg(feature = "json")]
impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for PropChange<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Option::<T>::deserialize(deserializer)? {
            Some(v) => Ok(Self::Set(v)),
            None => Ok(Self::Clear),
        }
    }
}

/// Full declarative property set for an embedded Rune node.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(default))]
pub struct NodeProps {
    // ── Layout ───────────────────────────────────────────────────────────────
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub w_full: bool,
    pub h_full: bool,
    pub w_fit: bool,
    pub h_fit: bool,
    pub w_frac: Option<f32>,
    pub h_frac: Option<f32>,
    pub min_w: Option<f32>,
    pub max_w: Option<f32>,
    pub min_h: Option<f32>,
    pub max_h: Option<f32>,
    pub grow: Option<f32>,
    pub shrink: Option<f32>,
    pub aspect_ratio: Option<f32>,
    pub pad: Option<f32>,
    pub px: Option<f32>,
    pub py: Option<f32>,
    pub pt: Option<f32>,
    pub pr: Option<f32>,
    pub pb: Option<f32>,
    pub pl: Option<f32>,
    pub mt: Option<f32>,
    pub mr: Option<f32>,
    pub mb: Option<f32>,
    pub ml: Option<f32>,
    pub gap: Option<f32>,
    pub flex_wrap: bool,
    pub align_items: Option<ItemsAlign>,
    pub justify: Option<Justify>,
    pub absolute: Option<[f32; 2]>,

    // ── Visual ───────────────────────────────────────────────────────────────
    pub fill: Option<ColorSpec>,
    pub radius: Option<f32>,
    pub corners: Option<[f32; 4]>,
    pub border_width: Option<f32>,
    pub border_color: Option<ColorSpec>,
    pub opacity: Option<f32>,
    pub clip: Option<ClipMode>,
    pub cursor: Option<CursorKind>,

    // ── Scroll ───────────────────────────────────────────────────────────────
    pub scroll: Option<ScrollMode>,

    // ── Text ─────────────────────────────────────────────────────────────────
    pub text: Option<String>,
    pub font_size: Option<f32>,
    pub font_weight: Option<f32>,
    pub line_height: Option<f32>,
    pub tracking: Option<f32>,
    pub mono: bool,
    pub italic: bool,
    pub color: Option<ColorSpec>,
    pub text_align: Option<TextAlign>,
    pub wrap_text: bool,
    pub truncate: bool,
    pub max_lines: Option<usize>,
    pub selectable: bool,

    // ── Controlled text input ────────────────────────────────────────────────
    pub value: Option<String>,
    pub ack_seq: Option<u64>,
    pub placeholder: Option<String>,
    pub placeholder_color: Option<ColorSpec>,
    pub caret_color: Option<ColorSpec>,
    pub selection_color: Option<ColorSpec>,
    pub single_line: bool,
    pub secure: bool,
    pub read_only: bool,
    pub max_len: Option<usize>,
    pub input_mode: Option<InputModeKind>,

    // ── Events & focus ───────────────────────────────────────────────────────
    pub on_press: bool,
    pub on_double_press: bool,
    pub on_input: bool,
    pub on_submit: bool,
    pub on_focus: bool,
    pub on_hover: bool,
    pub want_rect: bool,
    pub focusable: Option<bool>,
    pub disabled: bool,

    // ── Accessibility & test hooks ───────────────────────────────────────────
    pub label: Option<String>,
    pub role: Option<RoleKind>,
    pub test_id: Option<String>,
}

/// Partial property update applied by [`TreeOp::PatchProps`].
///
/// Only fields set to `PropChange::Set` / `PropChange::Clear` (or `Some(bool)` for boolean flags)
/// are modified.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(feature = "json", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "json", serde(default))]
pub struct PropsPatch {
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub w: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub h: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub w_full: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub h_full: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub w_fit: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub h_fit: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub w_frac: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub h_frac: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub min_w: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub max_w: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub min_h: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub max_h: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub grow: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub shrink: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub aspect_ratio: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub pad: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub px: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub py: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub pt: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub pr: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub pb: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub pl: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub mt: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub mr: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub mb: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub ml: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub gap: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub flex_wrap: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub align_items: PropChange<ItemsAlign>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub justify: PropChange<Justify>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub absolute: PropChange<[f32; 2]>,

    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub fill: PropChange<ColorSpec>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub radius: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub corners: PropChange<[f32; 4]>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub border_width: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub border_color: PropChange<ColorSpec>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub opacity: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub clip: PropChange<ClipMode>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub cursor: PropChange<CursorKind>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub scroll: PropChange<ScrollMode>,

    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub text: PropChange<String>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub font_size: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub font_weight: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub line_height: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub tracking: PropChange<f32>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub mono: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub italic: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub color: PropChange<ColorSpec>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub text_align: PropChange<TextAlign>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub wrap_text: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub truncate: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub max_lines: PropChange<usize>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub selectable: Option<bool>,

    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub value: PropChange<String>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub ack_seq: PropChange<u64>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub placeholder: PropChange<String>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub placeholder_color: PropChange<ColorSpec>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub caret_color: PropChange<ColorSpec>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub selection_color: PropChange<ColorSpec>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub single_line: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub secure: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub read_only: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub max_len: PropChange<usize>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub input_mode: PropChange<InputModeKind>,

    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub on_press: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub on_double_press: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub on_input: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub on_submit: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub on_focus: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub on_hover: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub want_rect: Option<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub focusable: PropChange<bool>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "Option::is_none"))]
    pub disabled: Option<bool>,

    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub label: PropChange<String>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub role: PropChange<RoleKind>,
    #[cfg_attr(feature = "json", serde(skip_serializing_if = "PropChange::is_keep"))]
    pub test_id: PropChange<String>,
}

pub(crate) fn check_str(s: &str, what: &'static str, limits: Limits) -> Result<(), PatchError> {
    if s.len() > limits.max_string_bytes {
        return Err(PatchError::LimitExceeded {
            what,
            limit: limits.max_string_bytes,
        });
    }
    Ok(())
}

fn check_opt_str(s: Option<&str>, what: &'static str, limits: Limits) -> Result<(), PatchError> {
    if let Some(v) = s {
        check_str(v, what, limits)?;
    }
    Ok(())
}

fn check_color(c: Option<&ColorSpec>) -> Result<(), PatchError> {
    if let Some(spec) = c {
        spec.to_color()?;
    }
    Ok(())
}

pub(crate) fn validate_props(p: &NodeProps, limits: Limits) -> Result<(), PatchError> {
    check_opt_str(p.text.as_deref(), "text", limits)?;
    check_opt_str(p.value.as_deref(), "value", limits)?;
    check_opt_str(p.placeholder.as_deref(), "placeholder", limits)?;
    check_opt_str(p.label.as_deref(), "label", limits)?;
    check_opt_str(p.test_id.as_deref(), "test_id", limits)?;
    check_color(p.fill.as_ref())?;
    check_color(p.border_color.as_ref())?;
    check_color(p.color.as_ref())?;
    check_color(p.placeholder_color.as_ref())?;
    check_color(p.caret_color.as_ref())?;
    check_color(p.selection_color.as_ref())?;
    Ok(())
}

pub(crate) fn validate_props_patch(p: &PropsPatch, limits: Limits) -> Result<(), PatchError> {
    if let PropChange::Set(s) = &p.text {
        check_str(s, "text", limits)?;
    }
    if let PropChange::Set(s) = &p.value {
        check_str(s, "value", limits)?;
    }
    if let PropChange::Set(s) = &p.placeholder {
        check_str(s, "placeholder", limits)?;
    }
    if let PropChange::Set(s) = &p.label {
        check_str(s, "label", limits)?;
    }
    if let PropChange::Set(s) = &p.test_id {
        check_str(s, "test_id", limits)?;
    }
    for c in [
        &p.fill,
        &p.border_color,
        &p.color,
        &p.placeholder_color,
        &p.caret_color,
        &p.selection_color,
    ] {
        if let PropChange::Set(spec) = c {
            spec.to_color()?;
        }
    }
    Ok(())
}
#[inline]
fn clean_f32(v: f32) -> Option<f32> {
    if v.is_finite() {
        Some(if v == 0.0 { 0.0 } else { v })
    } else {
        None
    }
}

#[inline]
fn clean_pair(v: [f32; 2]) -> Option<[f32; 2]> {
    Some([clean_f32(v[0])?, clean_f32(v[1])?])
}

#[inline]
fn clean_quad(v: [f32; 4]) -> Option<[f32; 4]> {
    Some([
        clean_f32(v[0])?,
        clean_f32(v[1])?,
        clean_f32(v[2])?,
        clean_f32(v[3])?,
    ])
}

#[inline]
fn clean_clip(c: ClipMode) -> Option<ClipMode> {
    match c {
        ClipMode::Rounded { radius } => Some(ClipMode::Rounded {
            radius: clean_f32(radius)?.max(0.0),
        }),
        ClipMode::Soft { fade } => Some(ClipMode::Soft {
            fade: clean_f32(fade)?.max(0.0),
        }),
        ClipMode::X => Some(ClipMode::X),
        ClipMode::Y => Some(ClipMode::Y),
    }
}

pub(crate) fn sanitize_props(src: &NodeProps) -> NodeProps {
    let mut out = src.clone();
    out.w = out.w.and_then(clean_f32);
    out.h = out.h.and_then(clean_f32);
    out.w_frac = out.w_frac.and_then(clean_f32);
    out.h_frac = out.h_frac.and_then(clean_f32);
    out.min_w = out.min_w.and_then(clean_f32);
    out.max_w = out.max_w.and_then(clean_f32);
    out.min_h = out.min_h.and_then(clean_f32);
    out.max_h = out.max_h.and_then(clean_f32);
    out.grow = out.grow.and_then(clean_f32);
    out.shrink = out.shrink.and_then(clean_f32);
    out.aspect_ratio = out.aspect_ratio.and_then(clean_f32);
    out.pad = out.pad.and_then(clean_f32);
    out.px = out.px.and_then(clean_f32);
    out.py = out.py.and_then(clean_f32);
    out.pt = out.pt.and_then(clean_f32);
    out.pr = out.pr.and_then(clean_f32);
    out.pb = out.pb.and_then(clean_f32);
    out.pl = out.pl.and_then(clean_f32);
    out.mt = out.mt.and_then(clean_f32);
    out.mr = out.mr.and_then(clean_f32);
    out.mb = out.mb.and_then(clean_f32);
    out.ml = out.ml.and_then(clean_f32);
    out.gap = out.gap.and_then(clean_f32);
    out.absolute = out.absolute.and_then(clean_pair);
    out.radius = out.radius.and_then(clean_f32);
    out.corners = out.corners.and_then(clean_quad);
    out.border_width = out.border_width.and_then(clean_f32);
    out.opacity = out.opacity.and_then(clean_f32).map(|o| o.clamp(0.0, 1.0));
    out.clip = out.clip.and_then(clean_clip);
    out.font_size = out.font_size.and_then(clean_f32);
    out.font_weight = out.font_weight.and_then(clean_f32);
    out.line_height = out.line_height.and_then(clean_f32);
    out.tracking = out.tracking.and_then(clean_f32);
    out
}

#[inline]
fn apply_bool(slot: &mut bool, next: Option<bool>) -> bool {
    if let Some(v) = next
        && *slot != v
    {
        *slot = v;
        return true;
    }
    false
}

#[inline]
fn apply_f32(slot: &mut Option<f32>, change: PropChange<f32>) -> bool {
    let cleaned = match change {
        PropChange::Keep => PropChange::Keep,
        PropChange::Clear => PropChange::Clear,
        PropChange::Set(v) => match clean_f32(v) {
            Some(f) => PropChange::Set(f),
            None => PropChange::Clear,
        },
    };
    cleaned.apply_to(slot)
}

pub(crate) fn apply_props_patch(dst: &mut NodeProps, p: &PropsPatch, apply_value: bool) -> bool {
    let mut c = false;
    c |= apply_f32(&mut dst.w, p.w);
    c |= apply_f32(&mut dst.h, p.h);
    c |= apply_bool(&mut dst.w_full, p.w_full);
    c |= apply_bool(&mut dst.h_full, p.h_full);
    c |= apply_bool(&mut dst.w_fit, p.w_fit);
    c |= apply_bool(&mut dst.h_fit, p.h_fit);
    c |= apply_f32(&mut dst.w_frac, p.w_frac);
    c |= apply_f32(&mut dst.h_frac, p.h_frac);
    c |= apply_f32(&mut dst.min_w, p.min_w);
    c |= apply_f32(&mut dst.max_w, p.max_w);
    c |= apply_f32(&mut dst.min_h, p.min_h);
    c |= apply_f32(&mut dst.max_h, p.max_h);
    c |= apply_f32(&mut dst.grow, p.grow);
    c |= apply_f32(&mut dst.shrink, p.shrink);
    c |= apply_f32(&mut dst.aspect_ratio, p.aspect_ratio);
    c |= apply_f32(&mut dst.pad, p.pad);
    c |= apply_f32(&mut dst.px, p.px);
    c |= apply_f32(&mut dst.py, p.py);
    c |= apply_f32(&mut dst.pt, p.pt);
    c |= apply_f32(&mut dst.pr, p.pr);
    c |= apply_f32(&mut dst.pb, p.pb);
    c |= apply_f32(&mut dst.pl, p.pl);
    c |= apply_f32(&mut dst.mt, p.mt);
    c |= apply_f32(&mut dst.mr, p.mr);
    c |= apply_f32(&mut dst.mb, p.mb);
    c |= apply_f32(&mut dst.ml, p.ml);
    c |= apply_f32(&mut dst.gap, p.gap);
    c |= apply_bool(&mut dst.flex_wrap, p.flex_wrap);
    c |= p.align_items.apply_to(&mut dst.align_items);
    c |= p.justify.apply_to(&mut dst.justify);
    c |= match p.absolute {
        PropChange::Keep => PropChange::Keep,
        PropChange::Clear => PropChange::Clear,
        PropChange::Set(pair) => clean_pair(pair).map_or(PropChange::Clear, PropChange::Set),
    }
    .apply_to(&mut dst.absolute);

    c |= p.fill.clone().apply_to(&mut dst.fill);
    c |= apply_f32(&mut dst.radius, p.radius);
    c |= match p.corners {
        PropChange::Keep => PropChange::Keep,
        PropChange::Clear => PropChange::Clear,
        PropChange::Set(q) => clean_quad(q).map_or(PropChange::Clear, PropChange::Set),
    }
    .apply_to(&mut dst.corners);
    c |= apply_f32(&mut dst.border_width, p.border_width);
    c |= p.border_color.clone().apply_to(&mut dst.border_color);
    c |= match p.opacity {
        PropChange::Keep => PropChange::Keep,
        PropChange::Clear => PropChange::Clear,
        PropChange::Set(o) => {
            clean_f32(o).map_or(PropChange::Clear, |v| PropChange::Set(v.clamp(0.0, 1.0)))
        }
    }
    .apply_to(&mut dst.opacity);
    c |= match p.clip {
        PropChange::Keep => PropChange::Keep,
        PropChange::Clear => PropChange::Clear,
        PropChange::Set(m) => clean_clip(m).map_or(PropChange::Clear, PropChange::Set),
    }
    .apply_to(&mut dst.clip);
    c |= p.cursor.apply_to(&mut dst.cursor);
    c |= p.scroll.apply_to(&mut dst.scroll);

    c |= p.text.clone().apply_to(&mut dst.text);
    c |= apply_f32(&mut dst.font_size, p.font_size);
    c |= apply_f32(&mut dst.font_weight, p.font_weight);
    c |= apply_f32(&mut dst.line_height, p.line_height);
    c |= apply_f32(&mut dst.tracking, p.tracking);
    c |= apply_bool(&mut dst.mono, p.mono);
    c |= apply_bool(&mut dst.italic, p.italic);
    c |= p.color.clone().apply_to(&mut dst.color);
    c |= p.text_align.apply_to(&mut dst.text_align);
    c |= apply_bool(&mut dst.wrap_text, p.wrap_text);
    c |= apply_bool(&mut dst.truncate, p.truncate);
    c |= p.max_lines.apply_to(&mut dst.max_lines);
    c |= apply_bool(&mut dst.selectable, p.selectable);

    if apply_value {
        c |= p.value.clone().apply_to(&mut dst.value);
        c |= p.ack_seq.apply_to(&mut dst.ack_seq);
    }
    c |= p.placeholder.clone().apply_to(&mut dst.placeholder);
    c |= p
        .placeholder_color
        .clone()
        .apply_to(&mut dst.placeholder_color);
    c |= p.caret_color.clone().apply_to(&mut dst.caret_color);
    c |= p.selection_color.clone().apply_to(&mut dst.selection_color);
    c |= apply_bool(&mut dst.single_line, p.single_line);
    c |= apply_bool(&mut dst.secure, p.secure);
    c |= apply_bool(&mut dst.read_only, p.read_only);
    c |= p.max_len.apply_to(&mut dst.max_len);
    c |= p.input_mode.apply_to(&mut dst.input_mode);

    c |= apply_bool(&mut dst.on_press, p.on_press);
    c |= apply_bool(&mut dst.on_double_press, p.on_double_press);
    c |= apply_bool(&mut dst.on_input, p.on_input);
    c |= apply_bool(&mut dst.on_submit, p.on_submit);
    c |= apply_bool(&mut dst.on_focus, p.on_focus);
    c |= apply_bool(&mut dst.on_hover, p.on_hover);
    c |= apply_bool(&mut dst.want_rect, p.want_rect);
    c |= p.focusable.apply_to(&mut dst.focusable);
    c |= apply_bool(&mut dst.disabled, p.disabled);

    c |= p.label.clone().apply_to(&mut dst.label);
    c |= p.role.apply_to(&mut dst.role);
    c |= p.test_id.clone().apply_to(&mut dst.test_id);
    c
}
