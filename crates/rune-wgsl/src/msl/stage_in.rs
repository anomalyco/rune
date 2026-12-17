//! Synthesized MSL `[[stage_in]]` packing, param-only builtin hoisting, and expression typing.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::MslWriter;
use super::ext_sizes::scalar_of_type;
use super::helpers::{
    MslIoRole, builtin_attr_name, collect_buffer_structs_for, entry_stage, msl_builtin_attr,
    msl_field_attr, msl_ident, msl_struct_needs_uniform_variant,
};
use super::ptr_ident::parse_ptr_args;
use crate::WgslStage;
use crate::ast::*;
use crate::check::{
    FieldBinding, InterpolationType, Scalar, Type, ValidatedModule, parse_mat_alias,
    parse_mat_dims,
};

/// Returns `true` for WGSL `@builtin` names that MSL requires on entry-point parameters rather
/// than inside `[[stage_in]]` structs.
pub(super) fn is_param_only_builtin(b: &str) -> bool {
    matches!(
        b,
        "vertex_index"
            | "instance_index"
            | "front_facing"
            | "sample_index"
            | "sample_mask"
            | "global_invocation_id"
            | "local_invocation_id"
            | "workgroup_id"
            | "local_invocation_index"
            | "num_workgroups"
    )
}

pub(super) fn resolve_struct_name(module: &ValidatedModule, ty: &TypeExpr) -> Option<String> {
    let TypeExpr::Named(n) = ty else { return None };
    if module.structs().contains_key(n) {
        return Some(n.clone());
    }
    match module.aliases.get(n) {
        Some(Type::Struct(sn)) if module.structs().contains_key(sn) => Some(sn.clone()),
        _ => None,
    }
}

pub(super) fn struct_has_param_only_builtin(module: &ValidatedModule, name: &str) -> bool {
    module.struct_layout(name).is_some_and(|sl| {
        sl.fields.iter().any(|f| {
            matches!(&f.binding, Some(FieldBinding::Builtin(b)) if is_param_only_builtin(b))
        })
    })
}

pub(super) fn expr_contains_call(expr: &Expr) -> bool {
    match expr {
        Expr::Call { .. } => true,
        Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => expr_contains_call(expr),
        Expr::Binary { left, right, .. } | Expr::Index { base: left, index: right } => {
            expr_contains_call(left) || expr_contains_call(right)
        }
        Expr::Lit(_) | Expr::Ident(_) => false,
    }
}

fn has_location_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| a.name == "location")
}

fn parse_location_attr(attrs: &[Attribute]) -> Option<u32> {
    attrs.iter().find_map(|a| {
        if a.name == "location"
            && let Some(AttrArg::Expr(Expr::Lit(Literal::Int(loc, _)))) = a.args.first()
        {
            u32::try_from(*loc).ok()
        } else {
            None
        }
    })
}

fn parse_flat_attr(attrs: &[Attribute]) -> Option<InterpolationType> {
    attrs.iter().find_map(|a| {
        if a.name == "interpolate"
            && let Some(AttrArg::Ident(s) | AttrArg::Expr(Expr::Ident(s))) = a.args.first()
            && s == "flat"
        {
            Some(InterpolationType::Flat)
        } else {
            None
        }
    })
}

fn struct_has_invariant(module: &ValidatedModule, name: &str) -> bool {
    module.struct_layout(name).is_some_and(|sl| sl.fields.iter().any(|f| f.invariant))
}

/// Entry-point I/O struct classifications and reachable helper function names for one module.
pub(super) struct IoStructRoles {
    pub(super) io_structs: HashMap<String, WgslStage>,
    pub(super) vs_out_structs: HashSet<String>,
    pub(super) frag_out_structs: HashSet<String>,
    /// Structs used in two or more incompatible attribute roles (`vs_in` `[[attribute]]`,
    /// `vs_out`/`fs_in` `[[user(locnN)]]`, `vs_out`+`fs_in` with `@invariant`, and `fs_out`).
    pub(super) conflicting_io_structs: HashSet<String>,
    pub(super) helper_names: HashSet<String>,
}

/// Classifies structs into `(buffer_structs, uniform_only_structs, shared_uniform_structs)`.
pub(super) fn collect_struct_usage(
    module: &ValidatedModule,
    io_structs: &HashMap<String, WgslStage>,
) -> (HashSet<String>, HashSet<String>, HashSet<String>) {
    let mut uniform_structs = HashSet::new();
    let mut storage_structs = HashSet::new();
    let mut buffer_structs = HashSet::new();
    for g in module.globals() {
        match g.space {
            AddressSpace::Uniform => {
                collect_buffer_structs_for(&g.ty, module, true, &mut uniform_structs);
                collect_buffer_structs_for(&g.ty, module, true, &mut buffer_structs);
            }
            AddressSpace::Storage | AddressSpace::Immediate => {
                collect_buffer_structs_for(&g.ty, module, false, &mut storage_structs);
                collect_buffer_structs_for(&g.ty, module, false, &mut buffer_structs);
            }
            _ => {}
        }
    }
    let mut uniform_only = HashSet::new();
    let mut shared_uniform = HashSet::new();
    for sn in &uniform_structs {
        if msl_struct_needs_uniform_variant(sn, module, &mut HashSet::new()) {
            if storage_structs.contains(sn) || io_structs.contains_key(sn) {
                shared_uniform.insert(sn.clone());
            } else {
                uniform_only.insert(sn.clone());
            }
        }
    }
    (buffer_structs, uniform_only, shared_uniform)
}

fn type_expr_is_f16(ty: &TypeExpr, aliases: &HashMap<String, Type>) -> bool {
    match ty {
        TypeExpr::Named(n) => {
            matches!(n.as_str(), "f16" | "vec2h" | "vec3h" | "vec4h")
                || parse_mat_alias(n).is_some_and(|(_, _, s)| s == Scalar::F16)
                || aliases.get(n).and_then(scalar_of_type) == Some(Scalar::F16)
        }
        TypeExpr::Template { name, args }
            if matches!(name.as_str(), "vec2" | "vec3" | "vec4")
                || parse_mat_dims(name).is_some() =>
        {
            matches!(args.first(), Some(TemplateArg::Type(t)) if type_expr_is_f16(t, aliases))
        }
        _ => false,
    }
}

fn expr_is_f16(expr: &Expr, f16s: &HashSet<String>, module: &ValidatedModule) -> bool {
    match expr {
        Expr::Lit(Literal::Float(_, Some('h'))) => true,
        Expr::Ident(n) => f16s.contains(n.as_str()),
        Expr::Unary { op: UnOp::Neg, expr } => expr_is_f16(expr, f16s, module),
        Expr::Binary { op, left, right }
            if !matches!(
                op,
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                    | BinOp::LogAnd | BinOp::LogOr
            ) => expr_is_f16(left, f16s, module) || expr_is_f16(right, f16s, module),
        Expr::Member { base, field }
            if matches!(field.len(), 1..=4) && field.bytes().all(|b| b"xyzwrgba".contains(&b)) => {
            expr_is_f16(base, f16s, module)
        }
        Expr::Call { callee, template_args, args } => {
            if let Some((_, _, s)) = parse_mat_alias(callee) { return s == Scalar::F16; }
            if matches!(callee.as_str(), "f16" | "vec2h" | "vec3h" | "vec4h")
                || module.aliases.get(callee).and_then(scalar_of_type) == Some(Scalar::F16)
            { return true; }
            if matches!(callee.as_str(), "vec2" | "vec3" | "vec4") || parse_mat_dims(callee).is_some() {
                return match template_args.first() {
                    Some(TemplateArg::Type(t)) => type_expr_is_f16(t, &module.aliases),
                    _ => args.iter().any(|a| expr_is_f16(a, f16s, module)),
                };
            }
            if callee == "bitcast" {
                return matches!(template_args.first(), Some(TemplateArg::Type(t)) if type_expr_is_f16(t, &module.aliases));
            }
            !module.structs().contains_key(callee.as_str())
                && !matches!(
                    callee.as_str(),
                    "array" | "f32" | "i32" | "u32" | "bool" | "vec2f" | "vec3f" | "vec4f"
                        | "vec2i" | "vec3i" | "vec4i" | "vec2u" | "vec3u" | "vec4u" | "any" | "all"
                )
                && args.iter().any(|a| expr_is_f16(a, f16s, module))
        }
        _ => false,
    }
}

/// Collects module-scope `const` and `override` names whose concrete scalar type is `f16`.
pub(super) fn collect_f16_consts(module: &ValidatedModule) -> HashSet<String> {
    let mut out = HashSet::new();
    for c in &module.ast.consts {
        if c.ty.as_ref().map_or_else(
            || expr_is_f16(&c.init, &out, module),
            |ty| type_expr_is_f16(ty, &module.aliases),
        ) { out.insert(c.name.clone()); }
    }
    for (name, (ty, _)) in &module.overrides {
        if scalar_of_type(ty) == Some(Scalar::F16) { out.insert(name.clone()); }
    }
    out
}

pub(super) fn collect_io_struct_roles(
    module: &ValidatedModule,
    reachable_fns: Option<&HashSet<String>>,
) -> IoStructRoles {
    const VS_IN: u8 = 1 << 0;
    const VS_OUT: u8 = 1 << 1;
    const FS_IN: u8 = 1 << 2;
    const FS_OUT: u8 = 1 << 3;
    let mut helper_names = HashSet::new();
    let mut io_structs = HashMap::new();
    let mut vs_out_structs = HashSet::new();
    let mut frag_out_structs = HashSet::new();
    let mut roles: HashMap<String, u8> = HashMap::new();
    for f in &module.ast.functions {
        if let Some(st) = entry_stage(&f.attrs) {
            let in_bit = match st {
                WgslStage::Vertex => VS_IN,
                WgslStage::Fragment => FS_IN,
                WgslStage::Compute => 0,
            };
            for p in &f.params {
                if let Some(sn) = resolve_struct_name(module, &p.ty) {
                    if in_bit != 0 {
                        *roles.entry(sn.clone()).or_insert(0) |= in_bit;
                    }
                    io_structs.insert(sn, st);
                }
            }
            if let Some(rt) = &f.return_ty
                && let Some(sn) = resolve_struct_name(module, rt)
            {
                match st {
                    WgslStage::Vertex => {
                        *roles.entry(sn.clone()).or_insert(0) |= VS_OUT;
                        vs_out_structs.insert(sn);
                    }
                    WgslStage::Fragment => {
                        *roles.entry(sn.clone()).or_insert(0) |= FS_OUT;
                        frag_out_structs.insert(sn);
                    }
                    WgslStage::Compute => {}
                }
            }
        } else if reachable_fns.is_none_or(|rf| rf.contains(&f.name)) {
            helper_names.insert(f.name.clone());
        }
    }
    let conflicting_io_structs = roles
        .into_iter()
        .filter(|(k, bits)| {
            bits.count_ones() > 1 && (*bits != (VS_OUT | FS_IN) || struct_has_invariant(module, k))
        })
        .map(|(k, _)| k)
        .collect();
    IoStructRoles {
        io_structs,
        vs_out_structs,
        frag_out_structs,
        conflicting_io_structs,
        helper_names,
    }
}

/// Synthesized wrapper struct for an entry-point return value.
pub(super) enum RetWrap {
    /// Bare `@builtin(position)` or `@builtin(frag_depth)` wrapped in a single-field struct.
    Bare(String),
    /// Conflicting I/O struct packed field-by-field into a stage-specific output wrapper.
    Struct { wrap_name: String, src_name: String, fields: Vec<String> },
}

impl RetWrap {
    pub(super) fn msl_type(&self) -> &str {
        match self {
            Self::Bare(name) | Self::Struct { wrap_name: name, .. } => name,
        }
    }
}

fn needs_stage_in_synthesis(
    module: &ValidatedModule,
    conflicting: &HashSet<String>,
    f: &FnDecl,
) -> bool {
    let mut struct_count = 0usize;
    for p in &f.params {
        if has_location_attr(&p.attrs) {
            return true;
        }
        if let Some(sn) = resolve_struct_name(module, &p.ty) {
            if struct_has_param_only_builtin(module, &sn) || conflicting.contains(&sn) {
                return true;
            }
            struct_count += 1;
            if struct_count > 1 {
                return true;
            }
        }
    }
    false
}

/// Synthesized `[[stage_in]]` plan for an entry point with bare `@location` params, multiple
/// struct params, or a struct param containing a parameter-only `@builtin`.
pub(super) struct StageInPlan {
    pub(super) struct_name: String,
    pub(super) param_name: String,
    pub(super) fields: Vec<(String, String, String)>,
    pub(super) extra_params: Vec<String>,
    pub(super) unpacks: Vec<String>,
}

fn resolve_named_value_type(n: &str) -> Option<Type> {
    Some(match n {
        "f32" => Type::Scalar(Scalar::F32),
        "f16" => Type::Scalar(Scalar::F16),
        "u32" => Type::Scalar(Scalar::U32),
        "i32" => Type::Scalar(Scalar::I32),
        "bool" => Type::Scalar(Scalar::Bool),
        "vec2f" => Type::Vec(2, Scalar::F32),
        "vec3f" => Type::Vec(3, Scalar::F32),
        "vec4f" => Type::Vec(4, Scalar::F32),
        "vec2u" => Type::Vec(2, Scalar::U32),
        "vec3u" => Type::Vec(3, Scalar::U32),
        "vec4u" => Type::Vec(4, Scalar::U32),
        "vec2i" => Type::Vec(2, Scalar::I32),
        "vec3i" => Type::Vec(3, Scalar::I32),
        "vec4i" => Type::Vec(4, Scalar::I32),
        "vec2h" => Type::Vec(2, Scalar::F16),
        "vec3h" => Type::Vec(3, Scalar::F16),
        "vec4h" => Type::Vec(4, Scalar::F16),
        other => {
            let (c, r, s) = parse_mat_alias(other)?;
            Type::Mat(c, r, s)
        }
    })
}

fn extract_scalar(ty: &Type) -> Option<Scalar> {
    match ty {
        Type::Scalar(s) | Type::Vec(_, s) | Type::Mat(_, _, s) => Some(*s),
        _ => None,
    }
}

impl<'a> MslWriter<'a> {
    pub(super) fn alloc_unique(&mut self, base: &str) -> String {
        if !self.param_names.contains(base) && self.used_names.insert(base.to_owned()) {
            return base.to_owned();
        }
        self.alloc_numbered(base)
    }

    pub(super) fn alloc_numbered(&mut self, prefix: &str) -> String {
        let mut id = 0usize;
        loop {
            let candidate = format!("{prefix}_{id}");
            id += 1;
            if !self.param_names.contains(&candidate) && self.used_names.insert(candidate.clone()) {
                return candidate;
            }
        }
    }

    pub(super) fn plan_ret_wrap(
        &mut self,
        f: &FnDecl,
        stage: Option<WgslStage>,
        ret_ty: &str,
    ) -> Option<RetWrap> {
        // Bare vertex @builtin(position) and fragment @builtin(frag_depth) need wrapper structs.
        match (stage, builtin_attr_name(&f.return_attrs)) {
            (Some(WgslStage::Vertex), Some("position")) => {
                let wrap = format!("_RuneVsOut_{}", f.name);
                let inv = if f.return_attrs.iter().any(|a| a.name == "invariant") {
                    " [[invariant]]"
                } else {
                    ""
                };
                writeln!(self.out, "struct {wrap} {{ {ret_ty} _pos [[position]]{inv}; }};").ok();
                return Some(RetWrap::Bare(wrap));
            }
            (Some(WgslStage::Fragment), Some("frag_depth")) => {
                let wrap = format!("_RuneFsOut_{}", f.name);
                writeln!(self.out, "struct {wrap} {{ {ret_ty} _depth [[depth(any)]]; }};").ok();
                return Some(RetWrap::Bare(wrap));
            }
            (Some(WgslStage::Fragment), Some("sample_mask")) => {
                let wrap = format!("_RuneFsOut_{}", f.name);
                writeln!(self.out, "struct {wrap} {{ {ret_ty} _mask [[sample_mask]]; }};").ok();
                return Some(RetWrap::Bare(wrap));
            }
            _ => {}
        }
        let st @ (WgslStage::Vertex | WgslStage::Fragment) = stage? else { return None };
        let module = self.module;
        let sn = resolve_struct_name(module, f.return_ty.as_ref()?)?;
        if !self.conflicting_io_structs.contains(&sn) {
            return None;
        }
        let is_frag_out = st == WgslStage::Fragment;
        let role = if is_frag_out { MslIoRole::FsOut } else { MslIoRole::VsOut };
        let prefix = if is_frag_out { "_RuneFsOut" } else { "_RuneVsOut" };
        let wrap_name = format!("{prefix}_{}", f.name);
        let decl = module.ast.structs.iter().find(|s| s.name == sn);
        let sl = module.struct_layout(&sn)?;
        let mut field_defs = Vec::with_capacity(sl.fields.len());
        let mut fields = Vec::with_capacity(sl.fields.len());
        for (fidx, fl) in sl.fields.iter().enumerate() {
            let f_msl_ty = decl
                .and_then(|d| d.fields.get(fidx))
                .map(|df| self.msl_type_expr(&df.ty))
                .unwrap_or_else(|| self.msl_type_resolved(&fl.ty));
            let fname = msl_ident(&fl.name);
            let attr = fl
                .binding
                .as_ref()
                .map(|b| msl_field_attr(b, role, fl.interpolation, fl.sampling, fl.invariant, &fl.ty))
                .unwrap_or_default();
            field_defs.push(format!("    {f_msl_ty} {fname}{attr};"));
            fields.push(fname);
        }
        writeln!(self.out, "struct {wrap_name} {{").ok();
        for line in &field_defs {
            writeln!(self.out, "{line}").ok();
        }
        writeln!(self.out, "}};").ok();
        Some(RetWrap::Struct { wrap_name, src_name: self.module_ident(&sn), fields })
    }

    pub(super) fn plan_stage_in(&mut self, f: &FnDecl, stage: WgslStage) -> Option<StageInPlan> {
        let module = self.module;
        if !needs_stage_in_synthesis(module, &self.conflicting_io_structs, f) {
            return None;
        }
        let role = if stage == WgslStage::Vertex { MslIoRole::VsIn } else { MslIoRole::FsIn };
        let ep_info = module.entry_point(&f.name);
        let struct_name = format!("_RuneStageIn_{}", f.name);
        let mut param_name = String::new();
        let mut fields = Vec::new();
        let mut extra_params = Vec::new();
        let mut unpacks = Vec::new();

        for (idx, p) in f.params.iter().enumerate() {
            let pname = self.bind_param(&p.name);
            self.locals.insert(p.name.clone(), None);
            self.local_ast_tys.insert(p.name.clone(), p.ty.clone());
            if let Some(pt) = self.resolve_type_expr(&p.ty) {
                self.local_tys.insert(p.name.clone(), pt);
            }

            if has_location_attr(&p.attrs) {
                let io = ep_info.and_then(|ep| ep.inputs.get(idx));
                let binding = io.and_then(|i| i.binding.clone()).or_else(|| {
                    parse_location_attr(&p.attrs)
                        .map(|location| FieldBinding::Location { location, blend_src: None })
                });
                let interp = io.and_then(|i| i.interpolation).or_else(|| parse_flat_attr(&p.attrs));
                let sampling = io.and_then(|i| i.sampling);
                let invariant = io.is_some_and(|i| i.invariant);
                let resolved_ty = io
                    .map(|i| i.ty.clone())
                    .or_else(|| self.resolve_type_expr(&p.ty))
                    .unwrap_or(Type::Void);
                let msl_ty = self.msl_type_expr(&p.ty);
                let attr = binding
                    .as_ref()
                    .map(|b| msl_field_attr(b, role, interp, sampling, invariant, &resolved_ty))
                    .unwrap_or_default();
                if param_name.is_empty() {
                    param_name = self.alloc_unique("_rune_in");
                    self.param_names.insert(param_name.clone());
                }
                let fname = format!("_f{}", fields.len());
                fields.push((msl_ty.clone(), fname.clone(), attr));
                unpacks.push(format!("const {msl_ty} {pname} = {param_name}.{fname};"));
            } else if let Some(sn) = resolve_struct_name(module, &p.ty) {
                let decl = module.ast.structs.iter().find(|s| s.name == sn);
                let mut inits = Vec::new();
                if let Some(sl) = module.struct_layout(&sn) {
                    for (fidx, fl) in sl.fields.iter().enumerate() {
                        let f_msl_ty = decl
                            .and_then(|d| d.fields.get(fidx))
                            .map(|df| self.msl_type_expr(&df.ty))
                            .unwrap_or_else(|| self.msl_type_resolved(&fl.ty));
                        match &fl.binding {
                            Some(b @ FieldBinding::Location { .. }) => {
                                let attr = msl_field_attr(
                                    b,
                                    role,
                                    fl.interpolation,
                                    fl.sampling,
                                    fl.invariant,
                                    &fl.ty,
                                );
                                if param_name.is_empty() {
                                    param_name = self.alloc_unique("_rune_in");
                                    self.param_names.insert(param_name.clone());
                                }
                                let fname = format!("_f{}", fields.len());
                                fields.push((f_msl_ty, fname.clone(), attr));
                                inits.push(format!("{param_name}.{fname}"));
                            }
                            Some(FieldBinding::Builtin(b)) => {
                                let bi_name = self.alloc_numbered(&format!("_rune_bi_{}", fl.name));
                                self.param_names.insert(bi_name.clone());
                                let attr = msl_builtin_attr(b);
                                extra_params.push(format!("{f_msl_ty} {bi_name}{attr}"));
                                inits.push(bi_name);
                            }
                            None => inits.push("{}".to_owned()),
                        }
                    }
                }
                let msl_sn = self.module_ident(&sn);
                unpacks.push(format!("const {msl_sn} {pname} = {msl_sn}{{ {} }};", inits.join(", ")));
            } else {
                let msl_ty = self.msl_type_expr(&p.ty);
                let attr = builtin_attr_name(&p.attrs).map(msl_builtin_attr).unwrap_or("");
                extra_params.push(format!("{msl_ty} {pname}{attr}"));
            }
        }

        Some(StageInPlan { struct_name, param_name, fields, extra_params, unpacks })
    }

    fn template_scalar_arg(&self, arg: Option<&TemplateArg>) -> Option<Scalar> {
        let TemplateArg::Type(te) = arg? else { return None };
        match self.resolve_type_expr(te)? {
            Type::Scalar(s) => Some(s),
            _ => None,
        }
    }

    pub(super) fn resolve_type_expr(&self, ty: &TypeExpr) -> Option<Type> {
        match ty {
            TypeExpr::Named(n) => {
                if let Some(aliased) = self.module.aliases.get(n) {
                    return Some(aliased.clone());
                }
                if self.struct_names.contains(n) {
                    return Some(Type::Struct(n.clone()));
                }
                resolve_named_value_type(n)
            }
            TypeExpr::Template { name, args } => match name.as_str() {
                "vec2" | "vec3" | "vec4" => {
                    let n = name.as_bytes()[3] - b'0';
                    let s = self.template_scalar_arg(args.first()).unwrap_or(Scalar::F32);
                    Some(Type::Vec(n, s))
                }
                _ if parse_mat_dims(name).is_some() => {
                    let (c, r) = parse_mat_dims(name)?;
                    let s = self.template_scalar_arg(args.first()).unwrap_or(Scalar::F32);
                    Some(Type::Mat(c, r, s))
                }
                "array" => {
                    let TemplateArg::Type(elem_te) = args.first()? else { return None };
                    let elem = self.resolve_type_expr(elem_te)?;
                    let len = match args.get(1) {
                        Some(TemplateArg::Expr(e)) => self.module.eval_const_u32(e),
                        _ => None,
                    };
                    Some(Type::Array { elem: Box::new(elem), len, stride: 0 })
                }
                "atomic" => {
                    Some(Type::Atomic(self.template_scalar_arg(args.first()).unwrap_or(Scalar::U32)))
                }
                "ptr" => {
                    let (space, inner_te, access) = parse_ptr_args(args)?;
                    let inner = self.resolve_type_expr(inner_te)?;
                    Some(Type::Ptr { space, inner: Box::new(inner), access })
                }
                _ => None,
            },
        }
    }

    pub(super) fn resolve_expr_type(&self, expr: &Expr) -> Option<Type> {
        match expr {
            Expr::Lit(Literal::Bool(_)) => Some(Type::Scalar(Scalar::Bool)),
            Expr::Lit(Literal::Int(_, Some('u'))) => Some(Type::Scalar(Scalar::U32)),
            Expr::Lit(Literal::Int(_, _)) => Some(Type::Scalar(Scalar::I32)),
            Expr::Lit(Literal::Float(_, Some('h'))) => Some(Type::Scalar(Scalar::F16)),
            Expr::Lit(Literal::Float(_, _)) => Some(Type::Scalar(Scalar::F32)),
            Expr::Ident(name) => {
                if let Some(ty) = self.local_tys.get(name) {
                    return Some(ty.clone());
                }
                if self.locals.contains_key(name) {
                    return None;
                }
                if let Some(g) = self.module.globals().iter().find(|g| g.name == *name) {
                    return Some(g.ty.clone());
                }
                if let Some((ty, _)) = self.module.overrides.get(name) {
                    return Some(ty.clone());
                }
                self.module.ast.consts.iter().find(|c| c.name == *name).and_then(|c| {
                    let ty = c
                        .ty
                        .as_ref()
                        .and_then(|t| self.resolve_type_expr(t))
                        .or_else(|| self.resolve_expr_type(&c.init))?;
                    if self.f16_consts.contains(name.as_str()) {
                        return Some(match ty {
                            Type::Scalar(Scalar::F32) => Type::Scalar(Scalar::F16),
                            Type::Vec(n, Scalar::F32) => Type::Vec(n, Scalar::F16),
                            other => other,
                        });
                    }
                    Some(ty)
                })
            }
            Expr::Unary { op, expr } => match op {
                UnOp::Deref => match self.resolve_expr_type(expr)? {
                    Type::Ptr { inner, .. } => Some(*inner),
                    other => Some(other),
                },
                UnOp::AddrOf => {
                    let inner = self.resolve_expr_type(expr)?;
                    let (space, access) = self.resolve_place_view(expr);
                    Some(Type::Ptr { space, inner: Box::new(inner), access })
                }
                UnOp::Neg | UnOp::BitNot | UnOp::Not => self.resolve_expr_type(expr),
            },
            Expr::Member { base, field } => {
                let base_ty = match self.resolve_expr_type(base)? {
                    Type::Ptr { inner, .. } => *inner,
                    other => other,
                };
                match base_ty {
                    Type::Struct(sn) => self
                        .module
                        .struct_layout(&sn)?
                        .fields
                        .iter()
                        .find(|f| f.name == *field)
                        .map(|f| f.ty.clone()),
                    Type::Vec(_, s) => match field.len() {
                        1 => Some(Type::Scalar(s)),
                        2..=4 => Some(Type::Vec(field.len() as u8, s)),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Expr::Index { base, .. } => {
                let base_ty = match self.resolve_expr_type(base)? {
                    Type::Ptr { inner, .. } => *inner,
                    other => other,
                };
                match base_ty {
                    Type::Array { elem, .. } => Some(*elem),
                    Type::Mat(_, r, s) => Some(Type::Vec(r, s)),
                    Type::Vec(_, s) => Some(Type::Scalar(s)),
                    _ => None,
                }
            }
            Expr::Binary { op, left, right } => {
                let lt = self.resolve_expr_type(left);
                let rt = self.resolve_expr_type(right);
                match op {
                    BinOp::LogAnd | BinOp::LogOr => Some(Type::Scalar(Scalar::Bool)),
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        match (lt, rt) {
                            (Some(Type::Vec(n, _)), _) | (_, Some(Type::Vec(n, _))) => {
                                Some(Type::Vec(n, Scalar::Bool))
                            }
                            _ => Some(Type::Scalar(Scalar::Bool)),
                        }
                    }
                    BinOp::Mul => match (lt, rt) {
                        (Some(Type::Mat(_, r, s)), Some(Type::Vec(..))) => Some(Type::Vec(r, s)),
                        (Some(Type::Vec(..)), Some(Type::Mat(c, _, s))) => Some(Type::Vec(c, s)),
                        (Some(Type::Mat(_, r, s)), Some(Type::Mat(c, _, _))) => {
                            Some(Type::Mat(c, r, s))
                        }
                        (Some(m @ Type::Mat(..)), _) | (_, Some(m @ Type::Mat(..))) => Some(m),
                        (Some(v @ Type::Vec(..)), _) | (_, Some(v @ Type::Vec(..))) => Some(v),
                        (l, r) => l.or(r),
                    },
                    _ => match (lt, rt) {
                        (Some(m @ Type::Mat(..)), _) | (_, Some(m @ Type::Mat(..))) => Some(m),
                        (Some(v @ Type::Vec(..)), _) | (_, Some(v @ Type::Vec(..))) => Some(v),
                        (l, r) => l.or(r),
                    },
                }
            }
            Expr::Call { callee, template_args, args } => match callee.as_str() {
                "transpose" => match args.first().and_then(|a| self.resolve_expr_type(a)) {
                    Some(Type::Mat(c, r, s)) => Some(Type::Mat(r, c, s)),
                    _ => None,
                },
                "determinant" => match args.first().and_then(|a| self.resolve_expr_type(a)) {
                    Some(Type::Mat(_, _, s)) => Some(Type::Scalar(s)),
                    _ => None,
                },
                "select" => args.first().and_then(|a| self.resolve_expr_type(a)),
                "bitcast" => match template_args.first() {
                    Some(TemplateArg::Type(t)) => self.resolve_type_expr(t),
                    _ => None,
                },
                "array" => {
                    let elem = match template_args.first() {
                        Some(TemplateArg::Type(t)) => self.resolve_type_expr(t),
                        _ => args.first().and_then(|a| self.resolve_expr_type(a)),
                    }?;
                    let len = self.resolve_array_ctor_len(template_args, args.len());
                    Some(Type::Array { elem: Box::new(elem), len, stride: 0 })
                }
                "vec2" | "vec3" | "vec4" => {
                    let n = callee.as_bytes()[3] - b'0';
                    let s = self
                        .template_scalar_arg(template_args.first())
                        .or_else(|| {
                            args.first()
                                .and_then(|a| self.resolve_expr_type(a))
                                .and_then(|t| extract_scalar(&t))
                        })
                        .unwrap_or(Scalar::F32);
                    Some(Type::Vec(n, s))
                }
                other => {
                    if let Some((c, r, s)) = parse_mat_alias(other) {
                        Some(Type::Mat(c, r, s))
                    } else if let Some((c, r)) = parse_mat_dims(other) {
                        let s = self
                            .template_scalar_arg(template_args.first())
                            .or_else(|| {
                                args.first()
                                    .and_then(|a| self.resolve_expr_type(a))
                                    .and_then(|t| extract_scalar(&t))
                            })
                            .unwrap_or(Scalar::F32);
                        Some(Type::Mat(c, r, s))
                    } else if let Some(t) = resolve_named_value_type(other) {
                        Some(t)
                    } else if self.struct_names.contains(other) {
                        Some(Type::Struct(other.to_owned()))
                    } else if let Some(t) = self.module.aliases.get(other) {
                        Some(t.clone())
                    } else {
                        self.module
                            .ast
                            .functions
                            .iter()
                            .find(|f| f.name == other)
                            .and_then(|f| f.return_ty.as_ref())
                            .and_then(|rt| self.resolve_type_expr(rt))
                    }
                }
            },
        }
    }
}
