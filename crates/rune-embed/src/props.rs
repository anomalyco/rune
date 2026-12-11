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
    for (change, what) in [
        (&p.text, "text"),
        (&p.value, "value"),
        (&p.placeholder, "placeholder"),
        (&p.label, "label"),
        (&p.test_id, "test_id"),
    ] {
        if let PropChange::Set(s) = change {
            check_str(s, what, limits)?;
        }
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
    macro_rules! clean {
        ($($f:ident)*) => { $(out.$f = out.$f.and_then(clean_f32);)* };
    }
    clean!(w h w_frac h_frac min_w max_w min_h max_h grow shrink aspect_ratio pad px py pt pr pb pl mt
        mr mb ml gap radius border_width font_size font_weight line_height tracking);
    out.absolute = out.absolute.and_then(clean_pair);
    out.corners = out.corners.and_then(clean_quad);
    out.opacity = out.opacity.and_then(clean_f32).map(|o| o.clamp(0.0, 1.0));
    out.clip = out.clip.and_then(clean_clip);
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

/// Applies `change` to `slot` after passing a `Set` value through `clean` (`None` clears).
#[inline]
fn apply_clean<T: PartialEq>(
    slot: &mut Option<T>,
    change: PropChange<T>,
    clean: impl FnOnce(T) -> Option<T>,
) -> bool {
    match change {
        PropChange::Set(v) => clean(v).map_or(PropChange::Clear, PropChange::Set),
        other => other,
    }
    .apply_to(slot)
}

pub(crate) fn apply_props_patch(dst: &mut NodeProps, p: &PropsPatch, apply_value: bool) -> bool {
    let mut c = false;
    macro_rules! apply {
        (f32: $($f:ident)*) => { $(c |= apply_clean(&mut dst.$f, p.$f, clean_f32);)* };
        (bool: $($f:ident)*) => { $(c |= apply_bool(&mut dst.$f, p.$f);)* };
        (copy: $($f:ident)*) => { $(c |= p.$f.apply_to(&mut dst.$f);)* };
        (clone: $($f:ident)*) => { $(c |= p.$f.clone().apply_to(&mut dst.$f);)* };
    }
    apply!(f32: w h w_frac h_frac min_w max_w min_h max_h grow shrink aspect_ratio pad px py pt pr pb pl
        mt mr mb ml gap radius border_width font_size font_weight line_height tracking);
    apply!(bool: w_full h_full w_fit h_fit flex_wrap mono italic wrap_text truncate selectable
        single_line secure read_only on_press on_double_press on_input on_submit on_focus on_hover
        want_rect disabled);
    apply!(copy: align_items justify cursor scroll text_align max_lines max_len input_mode focusable
        role);
    apply!(clone: fill border_color text color placeholder placeholder_color caret_color
        selection_color label test_id);
    c |= apply_clean(&mut dst.absolute, p.absolute, clean_pair);
    c |= apply_clean(&mut dst.corners, p.corners, clean_quad);
    c |= apply_clean(&mut dst.opacity, p.opacity, |o| {
        clean_f32(o).map(|v| v.clamp(0.0, 1.0))
    });
    c |= apply_clean(&mut dst.clip, p.clip, clean_clip);
    if apply_value {
        c |= p.value.clone().apply_to(&mut dst.value);
        c |= p.ack_seq.apply_to(&mut dst.ack_seq);
    }
    c
}
