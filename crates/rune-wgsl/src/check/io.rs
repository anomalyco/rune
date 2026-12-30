//! Validation and reflection helpers for WGSL `@builtin`, `@interpolate`, `@invariant`, and entry-point I/O.
//!
//! [`FieldBinding`] keeps its existing variant shapes (`Location { location, blend_src }` and
//! `Builtin(String)`) so downstream backends and callers stay source-compatible; interpolation,
//! sampling, and invariance live alongside `binding` on [`super::FieldLayout`] and
//! [`EntryPointIo`].

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::ast::{
    AccessMode, AttrArg, Attribute, Expr, FnDecl, Module, TemplateArg, TypeExpr, is_entry_point_fn,
};
use crate::lexer::Span;
use crate::{WgslError, WgslStage};

use super::{CheckCtx, EntryPointInfo, FieldBinding, GlobalBindingInfo, Scalar, Type};

/// WGSL `@interpolate(...)` interpolation type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterpolationType {
    Flat,
    Perspective,
    Linear,
}

/// WGSL `@interpolate(..., sampling)` sampling mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterpolationSampling {
    Center,
    Centroid,
    Sample,
    First,
    Either,
}

/// Validated `@interpolate` and `@invariant` attributes on a shader I/O item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct IoAttrs {
    pub(super) interpolation: Option<InterpolationType>,
    pub(super) sampling: Option<InterpolationSampling>,
    pub(super) invariant: bool,
}

/// Reflected I/O metadata for a single entry-point parameter or return value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryPointIo {
    pub name: Option<String>,
    pub ty: Type,
    pub binding: Option<FieldBinding>,
    pub interpolation: Option<InterpolationType>,
    pub sampling: Option<InterpolationSampling>,
    pub invariant: bool,
}

/// Returns `true` when `ty` is a signed or unsigned integer scalar or vector (`i32`/`u32`).
#[inline]
pub(crate) fn is_integer_io_type(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(Scalar::I32 | Scalar::U32) | Type::Vec(_, Scalar::I32 | Scalar::U32))
}

fn is_float_io_type(ty: &Type) -> bool {
    matches!(ty, Type::Scalar(Scalar::F32 | Scalar::F16) | Type::Vec(_, Scalar::F32 | Scalar::F16))
}

fn attr_arg_ident(arg: &AttrArg) -> Option<&str> {
    match arg {
        AttrArg::Ident(s) => Some(s.as_str()),
        AttrArg::Expr(Expr::Ident(s)) => Some(s.as_str()),
        AttrArg::Expr(_) => None,
    }
}

fn parse_interpolation_type(raw: &str, span: Span) -> Result<InterpolationType, WgslError> {
    match raw {
        "flat" => Ok(InterpolationType::Flat),
        "perspective" => Ok(InterpolationType::Perspective),
        "linear" => Ok(InterpolationType::Linear),
        _ => Err(WgslError::at(span, format!("unknown @interpolate type '{raw}'"))),
    }
}

fn parse_interpolation_sampling(raw: &str, span: Span) -> Result<InterpolationSampling, WgslError> {
    match raw {
        "center" => Ok(InterpolationSampling::Center),
        "centroid" => Ok(InterpolationSampling::Centroid),
        "sample" => Ok(InterpolationSampling::Sample),
        "first" => Ok(InterpolationSampling::First),
        "either" => Ok(InterpolationSampling::Either),
        _ => Err(WgslError::at(span, format!("unknown @interpolate sampling '{raw}'"))),
    }
}

fn validate_interpolation_pair(
    kind: InterpolationType,
    sampling: Option<InterpolationSampling>,
    span: Span,
) -> Result<(), WgslError> {
    match (kind, sampling) {
        (
            InterpolationType::Flat,
            None | Some(InterpolationSampling::First | InterpolationSampling::Either),
        ) => Ok(()),
        (InterpolationType::Flat, Some(_)) => Err(WgslError::at(
            span,
            "@interpolate(flat, ...) only allows 'first' or 'either' sampling",
        )),
        (
            InterpolationType::Perspective | InterpolationType::Linear,
            None
            | Some(
                InterpolationSampling::Center
                | InterpolationSampling::Centroid
                | InterpolationSampling::Sample,
            ),
        ) => Ok(()),
        (InterpolationType::Perspective | InterpolationType::Linear, Some(_)) => Err(WgslError::at(
            span,
            "@interpolate(perspective|linear, ...) only allows 'center', 'centroid', or 'sample' sampling",
        )),
    }
}

/// Parses and validates `@interpolate(...)` and `@invariant` against `binding` and resolved `ty`.
pub(super) fn parse_io_attrs(
    attrs: &[Attribute],
    binding: Option<&FieldBinding>,
    ty: &Type,
) -> Result<IoAttrs, WgslError> {
    let mut out = IoAttrs::default();
    let mut interp_span = None;
    let mut inv_span = None;

    for attr in attrs {
        match attr.name.as_str() {
            "interpolate" => {
                if interp_span.is_some() {
                    return Err(WgslError::at(attr.span, "duplicate @interpolate attribute"));
                }
                interp_span = Some(attr.span);
                let Some(first) = attr.args.first() else {
                    return Err(WgslError::at(attr.span, "@interpolate requires 1 or 2 arguments"));
                };
                if attr.args.len() > 2 {
                    return Err(WgslError::at(attr.span, "@interpolate accepts at most 2 arguments"));
                }
                let kind_str = attr_arg_ident(first).ok_or_else(|| {
                    WgslError::at(attr.span, "@interpolate type must be an identifier")
                })?;
                let kind = parse_interpolation_type(kind_str, attr.span)?;
                let sampling = match attr.args.get(1) {
                    Some(second) => {
                        let s_str = attr_arg_ident(second).ok_or_else(|| {
                            WgslError::at(attr.span, "@interpolate sampling must be an identifier")
                        })?;
                        Some(parse_interpolation_sampling(s_str, attr.span)?)
                    }
                    None => None,
                };
                validate_interpolation_pair(kind, sampling, attr.span)?;
                out.interpolation = Some(kind);
                out.sampling = sampling;
            }
            "invariant" => {
                if inv_span.is_some() {
                    return Err(WgslError::at(attr.span, "duplicate @invariant attribute"));
                }
                if !attr.args.is_empty() {
                    return Err(WgslError::at(attr.span, "@invariant takes no arguments"));
                }
                inv_span = Some(attr.span);
                out.invariant = true;
            }
            _ => {}
        }
    }

    if let (Some(span), Some(kind)) = (interp_span, out.interpolation) {
        if !matches!(binding, Some(FieldBinding::Location { .. })) {
            return Err(WgslError::at(span, "@interpolate requires a @location attribute"));
        }
        if is_integer_io_type(ty) && kind != InterpolationType::Flat {
            return Err(WgslError::at(
                span,
                "integer user-defined I/O only supports @interpolate(flat)",
            ));
        }
        if !is_integer_io_type(ty) && !is_float_io_type(ty) {
            return Err(WgslError::at(
                span,
                "@interpolate is only valid on numeric scalar or vector types",
            ));
        }
    }
    if let Some(span) = inv_span {
        if !matches!(binding, Some(FieldBinding::Builtin(b)) if b == "position") {
            return Err(WgslError::at(span, "@invariant is only valid on @builtin(position)"));
        }
        if !matches!(ty, Type::Vec(4, Scalar::F32)) {
            return Err(WgslError::at(
                span,
                "@invariant @builtin(position) requires type vec4<f32>",
            ));
        }
    }
    Ok(out)
}

fn validate_builtin_name(
    name: &str,
    span: Span,
    multiview_enabled: bool,
    subgroups_enabled: bool,
) -> Result<(), WgslError> {
    match name {
        "vertex_index"
        | "instance_index"
        | "position"
        | "front_facing"
        | "frag_depth"
        | "sample_index"
        | "sample_mask"
        | "local_invocation_id"
        | "local_invocation_index"
        | "global_invocation_id"
        | "workgroup_id"
        | "num_workgroups" => Ok(()),
        "view_index" if multiview_enabled => Ok(()),
        "view_index" => {
            Err(WgslError::at(span, "@builtin(view_index) requires WgslCapabilities::MULTIVIEW"))
        }
        "subgroup_size" | "subgroup_invocation_id" if subgroups_enabled => Ok(()),
        "subgroup_size" | "subgroup_invocation_id" => {
            Err(WgslError::at(span, format!("@builtin({name}) requires `enable subgroups;`")))
        }
        "subgroup_id" | "num_subgroups" => Err(WgslError::at(
            span,
            format!(
                "unsupported @builtin value '{name}': subgroup built-ins are not yet \
                 implemented in `rune-wgsl`"
            ),
        )),
        other => Err(WgslError::at(span, format!("unknown @builtin value '{other}'"))),
    }
}

fn parse_builtin_attr(
    attrs: &[Attribute],
    multiview_enabled: bool,
    subgroups_enabled: bool,
) -> Result<Option<(String, Span)>, WgslError> {
    let mut found: Option<(String, Span)> = None;
    for attr in attrs {
        if attr.name != "builtin" {
            continue;
        }
        if found.is_some() {
            return Err(WgslError::at(attr.span, "duplicate @builtin attribute"));
        }
        let [arg] = attr.args.as_slice() else {
            return Err(WgslError::at(attr.span, "@builtin requires exactly 1 argument"));
        };
        let AttrArg::Ident(name) = arg else {
            return Err(WgslError::at(attr.span, "@builtin argument must be an identifier"));
        };
        validate_builtin_name(name, attr.span, multiview_enabled, subgroups_enabled)?;
        found = Some((name.clone(), attr.span));
    }
    Ok(found)
}

fn reject_location_builtin_conflict(attrs: &[Attribute], span: Span) -> Result<(), WgslError> {
    if attrs.iter().any(|a| a.name == "location") {
        return Err(WgslError::at(span, "cannot combine @location and @builtin attributes"));
    }
    Ok(())
}

fn validate_helper_builtin_attrs(
    attrs: &[Attribute],
    span: Span,
    multiview_enabled: bool,
    subgroups_enabled: bool,
) -> Result<(), WgslError> {
    let Some((_, builtin_span)) = parse_builtin_attr(attrs, multiview_enabled, subgroups_enabled)? else {
        return Ok(());
    };
    reject_location_builtin_conflict(attrs, span)?;
    Err(WgslError::at(
        builtin_span,
        "@builtin is only valid on entry-point parameters, return values, and struct fields",
    ))
}

/// Validates and rejects direct `@builtin(...)` attributes on non-entry-point signatures.
pub(super) fn validate_helper_builtins(
    f: &FnDecl,
    multiview_enabled: bool,
    subgroups_enabled: bool,
) -> Result<(), WgslError> {
    for p in &f.params {
        validate_helper_builtin_attrs(&p.attrs, p.span, multiview_enabled, subgroups_enabled)?;
    }
    validate_helper_builtin_attrs(&f.return_attrs, f.span, multiview_enabled, subgroups_enabled)
}

fn validate_view_index_io(
    ctx: &CheckCtx,
    binding: Option<&FieldBinding>,
    ty: &Type,
    stage: WgslStage,
    is_input: bool,
    span: Span,
) -> Result<(), WgslError> {
    let is_vi = |b: Option<&FieldBinding>| {
        matches!(b, Some(FieldBinding::Builtin(name)) if name == "view_index")
    };
    let has_vi = is_vi(binding)
        || matches!(ty, Type::Struct(sn) if ctx.structs.get(sn).is_some_and(|sl| {
            sl.fields.iter().any(|f| is_vi(f.binding.as_ref()))
        }));
    if has_vi && (!is_input || !matches!(stage, WgslStage::Vertex | WgslStage::Fragment)) {
        return Err(WgslError::at(
            span,
            "@builtin(view_index) is only valid on vertex or fragment inputs",
        ));
    }
    fn is_sg(b: Option<&FieldBinding>) -> Option<&str> {
        match b {
            Some(FieldBinding::Builtin(name)) if super::subgroup::is_subgroup_builtin_value(name) => {
                Some(name.as_str())
            }
            _ => None,
        }
    }
    let sg = is_sg(binding).or_else(|| match ty {
        Type::Struct(sn) => ctx.structs.get(sn)?.fields.iter().find_map(|f| is_sg(f.binding.as_ref())),
        _ => None,
    });
    if let Some(name) = sg
        && (!is_input || !matches!(stage, WgslStage::Compute | WgslStage::Fragment))
    {
        return Err(WgslError::at(
            span,
            format!("@builtin({name}) is only valid on compute or fragment inputs"),
        ));
    }
    Ok(())
}

/// Resolves `@location` / `@blend_src` / `@builtin` plus `@interpolate` / `@invariant` on an I/O item.
pub(super) fn resolve_io_item(
    ctx: &CheckCtx,
    attrs: &[Attribute],
    ty: &Type,
    span: Span,
) -> Result<(Option<FieldBinding>, IoAttrs), WgslError> {
    let blend_src = ctx.attr_u32(attrs, "blend_src")?;
    if blend_src.is_some() && !ctx.dual_enabled {
        return Err(WgslError::at(span, "@blend_src requires `enable dual_source_blending;`"));
    }
    let location = ctx.attr_u32(attrs, "location")?;
    let builtin = parse_builtin_attr(attrs, ctx.multiview_enabled, ctx.subgroups_enabled)?;
    let binding = if let Some((name, builtin_span)) = builtin {
        reject_location_builtin_conflict(attrs, span)?;
        if (name == "view_index" || super::subgroup::is_subgroup_builtin_value(&name))
            && *ty != Type::Scalar(Scalar::U32)
        {
            return Err(WgslError::at(builtin_span, format!("@builtin({name}) requires type u32")));
        }
        Some(FieldBinding::Builtin(name))
    } else {
        location.map(|location| FieldBinding::Location { location, blend_src })
    };
    let io = parse_io_attrs(attrs, binding.as_ref(), ty)?;
    Ok((binding, io))
}

fn push_locations(ctx: &CheckCtx, binding: Option<&FieldBinding>, ty: &Type, out: &mut Vec<u32>) {
    if let Some(FieldBinding::Location { location, .. }) = binding {
        out.push(*location);
    } else if let Type::Struct(sn) = ty
        && let Some(sl) = ctx.structs.get(sn)
    {
        for field in &sl.fields {
            if let Some(FieldBinding::Location { location, .. }) = field.binding {
                out.push(location);
            }
        }
    }
}

/// Collects reflected [`EntryPointInfo`] (including per-parameter and return I/O metadata) for `f`.
pub(super) fn collect_entry_point(
    ctx: &CheckCtx,
    f: &FnDecl,
    stage: WgslStage,
    workgroup_size: [u32; 3],
    param_tys: Vec<Type>,
    return_ty: Option<Type>,
) -> Result<EntryPointInfo, WgslError> {
    let mut input_locations = Vec::new();
    let mut inputs = Vec::with_capacity(f.params.len());
    for (p, ty) in f.params.iter().zip(param_tys) {
        let (binding, io) = resolve_io_item(ctx, &p.attrs, &ty, p.span)?;
        validate_view_index_io(ctx, binding.as_ref(), &ty, stage, true, p.span)?;
        push_locations(ctx, binding.as_ref(), &ty, &mut input_locations);
        inputs.push(EntryPointIo {
            name: Some(p.name.clone()),
            ty,
            binding,
            interpolation: io.interpolation,
            sampling: io.sampling,
            invariant: io.invariant,
        });
    }

    let mut output_locations = Vec::new();
    let output = if let Some(ty) = return_ty {
        let (binding, io) = resolve_io_item(ctx, &f.return_attrs, &ty, f.span)?;
        validate_view_index_io(ctx, binding.as_ref(), &ty, stage, false, f.span)?;
        push_locations(ctx, binding.as_ref(), &ty, &mut output_locations);
        Some(EntryPointIo {
            name: None,
            ty,
            binding,
            interpolation: io.interpolation,
            sampling: io.sampling,
            invariant: io.invariant,
        })
    } else {
        let _ = resolve_io_item(ctx, &f.return_attrs, &Type::Void, f.span)?;
        None
    };

    Ok(EntryPointInfo {
        name: f.name.clone(),
        stage,
        workgroup_size,
        input_locations,
        output_locations,
        inputs,
        output,
    })
}

/// Flat CSR storage for per-function referenced globals and called user-function indices.
///
/// Uses a single SipHash `HashMap` over WGSL function names with last-wins insertion order to
/// preserve duplicate-name lookup semantics while avoiding per-function `Vec` allocations.
pub(super) struct FnUsageCsr<'a> {
    global_offsets: Vec<u32>,
    used_globals: Vec<usize>,
    callee_offsets: Vec<u32>,
    callees: Vec<u32>,
    fn_index: HashMap<&'a str, u32>,
}

impl<'a> FnUsageCsr<'a> {
    /// Allocates CSR offset tables and builds the last-wins name-to-index map for `functions`.
    pub(super) fn new(functions: &'a [FnDecl]) -> Self {
        let mut fn_index = HashMap::with_capacity(functions.len());
        for (idx, f) in functions.iter().enumerate() {
            let idx = u32::try_from(idx).expect("WGSL function count exceeds u32::MAX");
            fn_index.insert(f.name.as_str(), idx);
        }
        let mut global_offsets = Vec::with_capacity(functions.len() + 1);
        global_offsets.push(0);
        let mut callee_offsets = Vec::with_capacity(functions.len() + 1);
        callee_offsets.push(0);
        Self {
            global_offsets,
            used_globals: Vec::new(),
            callee_offsets,
            callees: Vec::new(),
            fn_index,
        }
    }

    /// Appends referenced globals and resolved callee indices for the next function in `functions`.
    pub(super) fn push(&mut self, used_globals: &[usize], callees: &[u32]) {
        self.used_globals.extend_from_slice(used_globals);
        let g_end = u32::try_from(self.used_globals.len())
            .expect("WGSL global usage table exceeds u32::MAX");
        self.global_offsets.push(g_end);
        self.callees.extend_from_slice(callees);
        let c_end =
            u32::try_from(self.callees.len()).expect("WGSL call usage table exceeds u32::MAX");
        self.callee_offsets.push(c_end);
    }

    #[inline]
    fn fn_count(&self) -> usize {
        self.global_offsets.len().saturating_sub(1)
    }

    #[inline]
    fn index_of(&self, name: &str) -> Option<u32> {
        self.fn_index.get(name).copied()
    }

    #[inline]
    fn globals(&self, idx: u32) -> &[usize] {
        let i = idx as usize;
        &self.used_globals[self.global_offsets[i] as usize..self.global_offsets[i + 1] as usize]
    }

    #[inline]
    fn callees(&self, idx: u32) -> &[u32] {
        let i = idx as usize;
        &self.callees[self.callee_offsets[i] as usize..self.callee_offsets[i + 1] as usize]
    }
}

/// Marks bit `idx` in `visited` and returns `true` when it transitions from unset to set.
#[inline]
fn mark_visited(visited: &mut [u64], idx: u32) -> bool {
    let i = idx as usize;
    let word = &mut visited[i >> 6];
    let bit = 1u64 << (i & 63);
    if (*word & bit) != 0 {
        return false;
    }
    *word |= bit;
    true
}

/// Validates that no entry point statically references two distinct globals with the same
/// `(@group, @binding)` coordinates, per WGSL's entry-point resource interface rules.
pub(super) fn validate_entry_point_bindings(
    ast: &Module,
    globals: &[GlobalBindingInfo],
    fn_usage: &FnUsageCsr<'_>,
) -> Result<(), WgslError> {
    if globals.len() < 2 {
        return Ok(());
    }
    let mut visited = vec![0u64; fn_usage.fn_count().div_ceil(64)];
    let mut stack: Vec<u32> = Vec::new();
    let mut reachable_globals = vec![false; globals.len()];
    let mut seen_bindings: HashMap<(u32, u32), usize> = HashMap::new();

    for ep in &ast.functions {
        if !is_entry_point_fn(ep) {
            continue;
        }
        let Some(start) = fn_usage.index_of(ep.name.as_str()) else {
            continue;
        };
        visited.fill(0);
        stack.clear();
        reachable_globals.fill(false);
        seen_bindings.clear();

        if mark_visited(&mut visited, start) {
            stack.push(start);
        }
        while let Some(fn_idx) = stack.pop() {
            for &g_idx in fn_usage.globals(fn_idx) {
                reachable_globals[g_idx] = true;
            }
            for &callee in fn_usage.callees(fn_idx) {
                if mark_visited(&mut visited, callee) {
                    stack.push(callee);
                }
            }
        }

        for (g_idx, g) in globals.iter().enumerate() {
            if !reachable_globals[g_idx] {
                continue;
            }
            if let (Some(gr), Some(bi)) = (g.group, g.binding)
                && let Some(prev_idx) = seen_bindings.insert((gr, bi), g_idx)
            {
                return Err(WgslError::at(
                    ast.globals[g_idx].span,
                    format!(
                        "duplicate @group({gr}) @binding({bi}) on '{}' (also used by '{}' in entry point '{}')",
                        g.name, globals[prev_idx].name, ep.name
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Validates that no `@vertex` entry point statically reaches a helper calling a subgroup builtin.
pub(super) fn validate_entry_point_subgroups(
    ast: &Module,
    fn_usage: &FnUsageCsr<'_>,
    subgroup_fns: &HashMap<&str, (String, Span)>,
) -> Result<(), WgslError> {
    if subgroup_fns.is_empty() {
        return Ok(());
    }
    let mut visited = vec![0u64; fn_usage.fn_count().div_ceil(64)];
    let mut stack: Vec<u32> = Vec::new();
    for ep in &ast.functions {
        if !ep.attrs.iter().any(|a| a.name == "vertex") {
            continue;
        }
        let Some(start) = fn_usage.index_of(ep.name.as_str()) else { continue };
        visited.fill(0);
        stack.clear();
        if mark_visited(&mut visited, start) { stack.push(start); }
        while let Some(fn_idx) = stack.pop() {
            let fn_name = ast.functions[fn_idx as usize].name.as_str();
            if let Some((builtin, span)) = subgroup_fns.get(fn_name) {
                return Err(WgslError::at(
                    *span,
                    format!("`{builtin}` in helper '{fn_name}' is only valid in compute or fragment shaders (called from @vertex entry point '{}')", ep.name),
                ));
            }
            for &callee in fn_usage.callees(fn_idx) {
                if mark_visited(&mut visited, callee) { stack.push(callee); }
            }
        }
    }
    Ok(())
}

/// Validates that no `@vertex` or `@compute` entry point statically reaches a helper function
/// calling a fragment-only derivative builtin.
pub(super) fn validate_entry_point_derivatives(
    ast: &Module,
    fn_usage: &FnUsageCsr<'_>,
    deriv_fns: &HashMap<&str, (String, Span)>,
) -> Result<(), WgslError> {
    if deriv_fns.is_empty() {
        return Ok(());
    }
    let mut visited = vec![0u64; fn_usage.fn_count().div_ceil(64)];
    let mut stack: Vec<u32> = Vec::new();
    for ep in &ast.functions {
        let Some(stage) = ep.attrs.iter().find_map(|a| match a.name.as_str() {
            "vertex" => Some("vertex"),
            "compute" => Some("compute"),
            _ => None,
        }) else {
            continue;
        };
        let Some(start) = fn_usage.index_of(ep.name.as_str()) else {
            continue;
        };
        visited.fill(0);
        stack.clear();
        if mark_visited(&mut visited, start) {
            stack.push(start);
        }
        while let Some(fn_idx) = stack.pop() {
            let fn_name = ast.functions[fn_idx as usize].name.as_str();
            if let Some((builtin, span)) = deriv_fns.get(fn_name) {
                return Err(WgslError::at(
                    *span,
                    format!(
                        "`{builtin}` in helper '{fn_name}' is only valid in fragment shaders (called from @{stage} entry point '{}')",
                        ep.name
                    ),
                ));
            }
            for &callee in fn_usage.callees(fn_idx) {
                if mark_visited(&mut visited, callee) {
                    stack.push(callee);
                }
            }
        }
    }
    Ok(())
}

/// Validates `texture_storage_{2d,2d_array,3d}<format, access>` against the 40 WGSL storage texel
/// formats in `wgsl::spv::tex_compare::storage_format_info` and the WGSL storage access modes.
pub(super) fn resolve_storage_texture(
    name: &str,
    args: &[TemplateArg],
    span: Span,
) -> Result<(Type, usize), WgslError> {
    if args.len() != 2 {
        return Err(WgslError::at(
            span,
            format!("{name}<> expects 2 template arguments, got {}", args.len()),
        ));
    }
    let format = match &args[0] {
        TemplateArg::Type(TypeExpr::Named(f)) if is_valid_storage_format(f) => f.clone(),
        TemplateArg::Type(TypeExpr::Named(f)) => {
            return Err(WgslError::at(span, format!("unsupported storage texture format '{f}'")));
        }
        _ => return Err(WgslError::at(span, "expected storage texture format identifier")),
    };
    let access = match &args[1] {
        TemplateArg::Type(TypeExpr::Named(a)) if a == "read" => AccessMode::Read,
        TemplateArg::Type(TypeExpr::Named(a)) if a == "write" => AccessMode::Write,
        TemplateArg::Type(TypeExpr::Named(a)) if a == "read_write" => AccessMode::ReadWrite,
        _ => {
            return Err(WgslError::at(
                span,
                "storage texture access mode must be 'read', 'write', or 'read_write'",
            ));
        }
    };
    Ok((Type::TextureStorage2d { format, access }, 0))
}

fn is_valid_storage_format(format: &str) -> bool {
    matches!(
        format,
        "rgba32float"
            | "rgba16float"
            | "r32float"
            | "rgba8unorm"
            | "rgba8snorm"
            | "rgba32sint"
            | "rgba16sint"
            | "rgba8sint"
            | "r32sint"
            | "rgba32uint"
            | "rgba16uint"
            | "rgba8uint"
            | "r32uint"
            | "rg32float"
            | "rg16float"
            | "rg11b10ufloat"
            | "r16float"
            | "rgba16unorm"
            | "rgb10a2unorm"
            | "rg16unorm"
            | "rg8unorm"
            | "r16unorm"
            | "r8unorm"
            | "rgba16snorm"
            | "rg16snorm"
            | "rg8snorm"
            | "r16snorm"
            | "r8snorm"
            | "rg32sint"
            | "rg16sint"
            | "rg8sint"
            | "r16sint"
            | "r8sint"
            | "rgb10a2uint"
            | "rg32uint"
            | "rg16uint"
            | "rg8uint"
            | "r16uint"
            | "r8uint"
            | "bgra8unorm"
    )
}

/// Resolves a fixed-size WGSL `binding_array<T, N>` of sampled or depth textures.
#[inline(never)]
pub(super) fn resolve_binding_array(
    ctx: &CheckCtx,
    args: &[TemplateArg],
    span: Span,
    depth: usize,
) -> Result<(Type, usize), WgslError> {
    if args.len() != 2 {
        return Err(WgslError::at(
            span,
            format!("binding_array<> expects 2 template arguments (element type and count), got {}", args.len()),
        ));
    }
    let TemplateArg::Type(elem_expr) = &args[0] else {
        return Err(WgslError::at(span, "binding_array<> requires a texture element type"));
    };
    let is_unsupported_ast = match elem_expr {
        TypeExpr::Template { name, .. } => {
            matches!(name.as_str(), "texture_multisampled_2d" | "texture_cube_array")
        }
        TypeExpr::Named(name) => matches!(
            name.as_str(),
            "texture_depth_multisampled_2d" | "texture_depth_2d_array" | "texture_depth_cube" | "texture_depth_cube_array"
        ),
    };
    let (elem, elem_depth) = ctx.resolve_type_at_depth(elem_expr, span, false, depth + 1)?;
    if is_unsupported_ast
        || !matches!(
            elem,
            Type::Texture2d(_)
                | Type::Texture2dArray(_)
                | Type::Texture3d(_)
                | Type::TextureCube(_)
                | Type::TextureDepth2d
        )
    {
        return Err(WgslError::at(
            span,
            format!("binding_array<> currently supports sampled 2D/2D-array/3D/cube and depth 2D textures, got {elem:?}"),
        ));
    }
    let len = match &args[1] {
        TemplateArg::Expr(e) => ctx.eval_const(e, None)?.as_u32().filter(|&n| n > 0).ok_or_else(|| {
            WgslError::at(span, "binding_array length must be a positive integer")
        })?,
        TemplateArg::Type(TypeExpr::Named(c)) => ctx
            .consts
            .get(c)
            .and_then(|v| v.as_u32())
            .filter(|&n| n > 0)
            .ok_or_else(|| {
                WgslError::at(span, format!("binding_array length const '{c}' must be a positive integer"))
            })?,
        _ => return Err(WgslError::at(span, "binding_array length must be a positive integer")),
    };
    Ok((Type::BindingArray { elem: Box::new(elem), len }, elem_depth + 1))
}
