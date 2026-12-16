//! HLSL SM 5.1 semantic and interpolation/invariance modifier formatting for shader I/O.

#![forbid(unsafe_code)]

use crate::wgsl::WgslStage;
use crate::wgsl::ast::{AttrArg, Attribute, Expr, Literal};
use crate::wgsl::check::{
    EntryPointIo, FieldBinding, FieldLayout, InterpolationSampling, InterpolationType, Type,
    is_integer_io_type,
};

use super::IoKind;

fn is_inter_stage_location(binding: &FieldBinding, io_kind: Option<IoKind>) -> bool {
    matches!(binding, FieldBinding::Location { blend_src: None, .. })
        && matches!(io_kind, Some(IoKind::InterStage) | None)
}

/// Formats the leading HLSL SM 5.1 modifier prefix (including a trailing space when non-empty)
/// for a shader I/O field, entry-point parameter, or entry-point return value.
///
/// - `@invariant` (`@builtin(position)`) emits `precise `.
/// - Inter-stage `TEXCOORD{N}` varyings emit `nointerpolation ` for `Flat` and automatically for
///   integer scalar/vector types (`i32`/`u32`) to avoid FXC `error X4576`.
/// - `Linear` emits `noperspective` (plus `centroid` or `sample` when requested).
/// - `Perspective` omits the default prefix for `None`/`Center` and emits `linear centroid ` or
///   `linear sample ` when a non-default sampling mode is requested (required by strict FXC).
/// - Vertex inputs (`LOC{N}`) and fragment outputs (`SV_Target{N}`) receive no interpolation
///   modifier.
pub(super) fn hlsl_io_modifier(
    binding: &FieldBinding,
    ty: &Type,
    io_kind: Option<IoKind>,
    interpolation: Option<InterpolationType>,
    sampling: Option<InterpolationSampling>,
    invariant: bool,
) -> &'static str {
    if invariant {
        return "precise ";
    }
    if !is_inter_stage_location(binding, io_kind) {
        return "";
    }
    match (interpolation, sampling) {
        (Some(InterpolationType::Flat), _) => "nointerpolation ",
        (None, _) if is_integer_io_type(ty) => "nointerpolation ",
        (Some(InterpolationType::Linear), Some(InterpolationSampling::Centroid)) => {
            "noperspective centroid "
        }
        (Some(InterpolationType::Linear), Some(InterpolationSampling::Sample)) => {
            "noperspective sample "
        }
        (Some(InterpolationType::Linear), _) => "noperspective ",
        (Some(InterpolationType::Perspective), Some(InterpolationSampling::Centroid)) => {
            "linear centroid "
        }
        (Some(InterpolationType::Perspective), Some(InterpolationSampling::Sample)) => {
            "linear sample "
        }
        (Some(InterpolationType::Perspective), _) | (None, _) => "",
    }
}

/// Formats the trailing HLSL semantic (` : SV_Position`, ` : TEXCOORD{N}`, ` : LOC{N}`,
/// ` : SV_Target{N}`) for `binding` under `io_kind`.
pub(super) fn hlsl_field_semantic(binding: &FieldBinding, io_kind: Option<IoKind>) -> String {
    match binding {
        FieldBinding::Builtin(b) => match b.as_str() {
            "position" => " : SV_Position".to_owned(),
            "vertex_index" => " : SV_VertexID".to_owned(),
            "instance_index" => " : SV_InstanceID".to_owned(),
            "front_facing" => " : SV_IsFrontFace".to_owned(),
            "frag_depth" => " : SV_Depth".to_owned(),
            "sample_index" => " : SV_SampleIndex".to_owned(),
            "sample_mask" => " : SV_Coverage".to_owned(),
            "global_invocation_id" => " : SV_DispatchThreadID".to_owned(),
            "local_invocation_id" => " : SV_GroupThreadID".to_owned(),
            "workgroup_id" => " : SV_GroupID".to_owned(),
            "local_invocation_index" => " : SV_GroupIndex".to_owned(),
            _ => String::new(),
        },
        FieldBinding::Location { location, blend_src } => match (io_kind, blend_src) {
            (_, Some(src)) => format!(" : SV_Target{src}"),
            (Some(IoKind::FragmentOutput), None) => format!(" : SV_Target{location}"),
            (Some(IoKind::VertexInput), None) => format!(" : LOC{location}"),
            _ => format!(" : TEXCOORD{location}"),
        },
    }
}

/// Returns `(modifier_prefix, semantic_suffix)` for a struct field layout.
pub(super) fn hlsl_field_io(field: &FieldLayout, io_kind: Option<IoKind>) -> (&'static str, String) {
    let Some(binding) = field.binding.as_ref() else {
        return ("", String::new());
    };
    let mods = hlsl_io_modifier(
        binding,
        &field.ty,
        io_kind,
        field.interpolation,
        field.sampling,
        field.invariant,
    );
    (mods, hlsl_field_semantic(binding, io_kind))
}

fn hlsl_entry_io(io: &EntryPointIo, io_kind: IoKind) -> (&'static str, String) {
    let Some(binding) = io.binding.as_ref() else {
        return ("", String::new());
    };
    let kind = Some(io_kind);
    let mods = hlsl_io_modifier(binding, &io.ty, kind, io.interpolation, io.sampling, io.invariant);
    (mods, hlsl_field_semantic(binding, kind))
}

fn hlsl_attr_semantic(attrs: &[Attribute], location_kind: IoKind) -> String {
    for a in attrs {
        if a.name == "builtin"
            && let Some(AttrArg::Ident(b)) = a.args.first()
        {
            return hlsl_field_semantic(&FieldBinding::Builtin(b.clone()), None);
        }
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            return hlsl_field_semantic(
                &FieldBinding::Location { location: *loc as u32, blend_src: None },
                Some(location_kind),
            );
        }
    }
    String::new()
}

/// Returns `(modifier_prefix, semantic_suffix)` for a standalone entry-point parameter.
pub(super) fn hlsl_param_io(
    io: Option<&EntryPointIo>,
    attrs: &[Attribute],
    stage: WgslStage,
) -> (&'static str, String) {
    let kind = if stage == WgslStage::Vertex { IoKind::VertexInput } else { IoKind::InterStage };
    match io {
        Some(entry) => hlsl_entry_io(entry, kind),
        None => ("", hlsl_attr_semantic(attrs, kind)),
    }
}

/// Returns `(modifier_prefix, semantic_suffix)` for a standalone entry-point return value.
pub(super) fn hlsl_return_io(
    io: Option<&EntryPointIo>,
    attrs: &[Attribute],
    stage: WgslStage,
) -> (&'static str, String) {
    let kind =
        if stage == WgslStage::Fragment { IoKind::FragmentOutput } else { IoKind::InterStage };
    match io {
        Some(entry) => hlsl_entry_io(entry, kind),
        None => ("", hlsl_attr_semantic(attrs, kind)),
    }
}
