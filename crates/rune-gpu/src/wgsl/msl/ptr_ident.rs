//! MSL pointer lowering, float `fmod` and angle-conversion helpers, parameter/global
//! disambiguation, and reserved C++/MSL identifier escaping.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::bindings::{PrivateGlobal, collect_reachable_from_fn};
use super::ext_sizes::scalar_of_type;
use super::helpers::{
    assign_op_str, builtin_attr_name, entry_stage, msl_global_param, msl_scalar,
    msl_type_from_resolved_with, msl_uniform_array_wrap,
};
use super::stage_in::{StageInPlan, expr_contains_call};
use super::texture::format_ext_tex_params;
use super::{GlobalSlot, MslWriter};
use crate::wgsl::WgslError;
use crate::wgsl::ast::*;
use crate::wgsl::check::{Scalar, Type, ValidatedModule};

/// Strictly sorted table of C++14/17/20 keywords and alternative tokens, MSL address spaces,
/// stage qualifiers, scalar/vector/packed/matrix/atomic/texture/sampler types, `<metal_types>`
/// macros, and unqualified `metal::` intrinsic names emitted by this backend.
pub(super) const MSL_RESERVED_IDENTS: &[&str] = &[
    "CHAR_BIT", "CHAR_MAX", "CHAR_MIN", "DBL_DIG", "DBL_EPSILON", "DBL_MANT_DIG", "DBL_MAX",
    "DBL_MAX_10_EXP", "DBL_MAX_EXP", "DBL_MIN", "DBL_MIN_10_EXP", "DBL_MIN_EXP", "FLT_DIG",
    "FLT_EPSILON", "FLT_MANT_DIG", "FLT_MAX", "FLT_MAX_10_EXP", "FLT_MAX_EXP", "FLT_MIN",
    "FLT_MIN_10_EXP", "FLT_MIN_EXP", "FLT_RADIX", "HALF_DIG", "HALF_EPSILON", "HALF_MANT_DIG",
    "HALF_MAX", "HALF_MAX_10_EXP", "HALF_MAX_EXP", "HALF_MIN", "HALF_MIN_10_EXP", "HALF_MIN_EXP",
    "HUGE_VAL", "HUGE_VALF", "HUGE_VALH", "INFINITY", "INT_MAX", "INT_MIN", "LLONG_MAX",
    "LLONG_MIN", "LONG_MAX", "LONG_MIN", "MAXFLOAT", "MAXHALF", "M_1_PI", "M_1_PI_F", "M_1_PI_H",
    "M_2_PI", "M_2_PI_F", "M_2_PI_H", "M_2_SQRTPI", "M_2_SQRTPI_F", "M_2_SQRTPI_H", "M_E", "M_E_F",
    "M_E_H", "M_LN10", "M_LN10_F", "M_LN10_H", "M_LN2", "M_LN2_F", "M_LN2_H", "M_LOG10E",
    "M_LOG10E_F", "M_LOG10E_H", "M_LOG2E", "M_LOG2E_F", "M_LOG2E_H", "M_PI", "M_PI_2", "M_PI_2_F",
    "M_PI_2_H", "M_PI_4", "M_PI_4_F", "M_PI_4_H", "M_PI_F", "M_PI_H", "M_SQRT1_2", "M_SQRT1_2_F",
    "M_SQRT1_2_H", "M_SQRT2", "M_SQRT2_F", "M_SQRT2_H", "NAN", "NULL", "SCHAR_MAX", "SCHAR_MIN",
    "SHRT_MAX", "SHRT_MIN", "UCHAR_MAX", "UINT_MAX", "ULLONG_MAX", "ULONG_MAX", "USHRT_MAX",
    "access", "alignas", "alignof", "and", "and_eq", "as_type", "asm", "assert", "atomic",
    "atomic_bool", "atomic_exchange_explicit", "atomic_fetch_add_explicit",
    "atomic_fetch_and_explicit", "atomic_fetch_max_explicit", "atomic_fetch_min_explicit",
    "atomic_fetch_or_explicit", "atomic_fetch_sub_explicit", "atomic_fetch_xor_explicit",
    "atomic_float", "atomic_int", "atomic_load_explicit", "atomic_store_explicit", "atomic_uint",
    "auto", "bfloat", "bfloat2", "bfloat3", "bfloat4", "bias", "bitand", "bitor", "bool", "bool2",
    "bool3", "bool4", "break", "case", "catch", "char", "char16_t", "char2", "char3", "char32_t",
    "char4", "char8_t", "class", "co_await", "co_return", "co_yield", "compl", "component",
    "concept", "const", "const_cast", "constant", "consteval", "constexpr", "constinit", "continue",
    "decltype", "default", "delete", "depth2d", "depth2d_array", "depth2d_ms", "depth2d_ms_array",
    "depthcube", "depthcube_array", "device", "dfdx", "dfdy", "discard_fragment", "do", "double",
    "dynamic_cast", "else", "enum", "explicit", "export", "extern", "false", "final", "float",
    "float2", "float2x2", "float2x3", "float2x4", "float3", "float3x2", "float3x3", "float3x4",
    "float4", "float4x2", "float4x3", "float4x4", "fmod", "for", "fragment", "friend", "goto",
    "gradient2d", "gradient3d", "gradientcube", "half", "half2", "half2x2", "half2x3", "half2x4",
    "half3", "half3x2", "half3x3", "half3x4", "half4", "half4x2", "half4x3", "half4x4", "if",
    "imageblock", "inline", "instance_acceleration_structure", "int", "int16_t", "int2", "int3",
    "int32_t", "int4", "int64_t", "int8_t", "intersection_function_table", "intptr_t", "kernel",
    "level", "llong", "long", "long2", "long3", "long4", "matrix", "mem_flags",
    "memory_order_relaxed", "mesh", "metal", "mutable", "namespace", "new", "noexcept", "not",
    "not_eq", "nullptr", "object", "object_data", "operator", "or", "or_eq", "override",
    "packed_bfloat2", "packed_bfloat3", "packed_bfloat4", "packed_bool2", "packed_bool3",
    "packed_bool4", "packed_char2", "packed_char3", "packed_char4", "packed_float2",
    "packed_float3", "packed_float4", "packed_half2", "packed_half3", "packed_half4", "packed_int2",
    "packed_int3", "packed_int4", "packed_long2", "packed_long3", "packed_long4", "packed_short2",
    "packed_short3", "packed_short4", "packed_uchar2", "packed_uchar3", "packed_uchar4",
    "packed_uint2", "packed_uint3", "packed_uint4", "packed_ulong2", "packed_ulong3",
    "packed_ulong4", "packed_ushort2", "packed_ushort3", "packed_ushort4", "packed_vec",
    "primitive_acceleration_structure", "private", "protected", "ptrdiff_t", "public", "ray_data",
    "register", "reinterpret_cast", "requires", "return", "rsqrt", "sampler", "short", "short2",
    "short3", "short4", "signed", "size_t", "sizeof", "static", "static_assert", "static_cast",
    "stitchable", "struct", "switch", "template", "texture", "texture1d", "texture1d_array",
    "texture2d", "texture2d_array", "texture2d_ms", "texture2d_ms_array", "texture3d",
    "texture_buffer", "texturecube", "texturecube_array", "this", "thread", "thread_local",
    "threadgroup", "threadgroup_barrier", "threadgroup_imageblock", "throw", "true", "try",
    "typedef", "typeid", "typename", "uchar", "uchar2", "uchar3", "uchar4", "uint", "uint16_t",
    "uint2", "uint3", "uint32_t", "uint4", "uint64_t", "uint8_t", "uintptr_t", "ullong", "ulong",
    "ulong2", "ulong3", "ulong4", "union", "unsigned", "ushort", "ushort2", "ushort3", "ushort4",
    "using", "vec", "vertex", "virtual", "visible", "visible_function_table", "void", "volatile",
    "wchar_t", "while", "xor", "xor_eq",
];

pub(super) fn msl_ident(name: &str) -> String {
    if MSL_RESERVED_IDENTS.binary_search(&name).is_ok() {
        format!("_r_{name}")
    } else {
        name.to_owned()
    }
}

pub(super) fn msl_fn_name(name: &str, _is_entry: bool) -> String {
    if name == "main" { "main_".to_owned() } else { msl_ident(name) }
}

fn alloc_mod_ident(claimed: &mut HashSet<String>, raw: &HashSet<String>, preferred: String) -> String {
    if claimed.insert(preferred.clone()) {
        return preferred;
    }
    let mut id = 0usize;
    loop {
        let cand = format!("{preferred}_{id}");
        id += 1;
        if !raw.contains(&cand)
            && MSL_RESERVED_IDENTS.binary_search(&cand.as_str()).is_err()
            && claimed.insert(cand.clone())
        {
            return cand;
        }
    }
}

/// Assigns collision-free emitted MSL names for all module-scope declarations (`const`,
/// `override`, `struct`, `var`, `fn`), returning `(wgsl -> emitted, emitted -> wgsl)`.
pub(super) fn build_module_idents(
    module: &ValidatedModule,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut raw = HashSet::new();
    for c in &module.ast.consts { raw.insert(c.name.clone()); }
    for o in &module.ast.overrides { raw.insert(o.name.clone()); }
    for s in &module.ast.structs { raw.insert(s.name.clone()); }
    for g in module.globals() { raw.insert(g.name.clone()); }
    for f in &module.ast.functions { raw.insert(f.name.clone()); }
    let mut claimed = HashSet::with_capacity(raw.len());
    let mut idents = HashMap::with_capacity(raw.len());
    let mut owners = HashMap::with_capacity(raw.len());
    let mut reg = |wgsl: &str, preferred: String| {
        let chosen = alloc_mod_ident(&mut claimed, &raw, preferred);
        owners.insert(chosen.clone(), wgsl.to_owned());
        idents.insert(wgsl.to_owned(), chosen);
    };
    for c in &module.ast.consts { reg(&c.name, msl_ident(&c.name)); }
    for o in &module.ast.overrides { reg(&o.name, msl_ident(&o.name)); }
    for s in &module.ast.structs { reg(&s.name, msl_ident(&s.name)); }
    for g in module.globals() { reg(&g.name, msl_ident(&g.name)); }
    for f in &module.ast.functions {
        reg(&f.name, msl_fn_name(&f.name, entry_stage(&f.attrs).is_some()));
    }
    (idents, owners)
}

/// Address-space-overloaded compound matrix multiply-assign helpers so side-effecting LHS
/// expressions evaluate exactly once in both statements and `for`-loop updates.
pub(super) fn write_msl_mat_mul_assign_helpers(out: &mut String, name: &str) {
    for space in ["device", "thread", "threadgroup"] {
        writeln!(
            out,
            "template<typename L, typename R> inline void {name}({space} L& a, R b) {{ a = (a * b); }}"
        )
        .ok();
    }
    out.push('\n');
}

/// Address-space-overloaded compound floating-point modulo-assign helpers so side-effecting LHS
/// expressions evaluate exactly once.
pub(super) fn write_msl_fmod_assign_helpers(out: &mut String, name: &str) {
    for space in ["device", "thread", "threadgroup"] {
        writeln!(
            out,
            "template<typename L, typename R> inline void {name}({space} L& a, R b) {{ a = metal::fmod(a, L(b)); }}"
        )
        .ok();
    }
    out.push('\n');
}

/// Texture dimension helpers so non-trivial mip-level arguments evaluate exactly once.
pub(super) fn write_msl_tex_dims_helpers(out: &mut String, dims2: &str, dims3: &str) {
    writeln!(
        out,
        "template<typename T> inline uint2 {dims2}(T t, uint l) {{ return uint2(t.get_width(l), t.get_height(l)); }}"
    )
    .ok();
    writeln!(
        out,
        "template<typename T> inline uint3 {dims3}(T t, uint l) {{ return uint3(t.get_width(l), t.get_height(l), t.get_depth(l)); }}"
    )
    .ok();
    out.push('\n');
}

/// Maps helpers transitively referencing `workgroup_globals` to their reachable subset.
pub(super) fn collect_helper_workgroups(
    module: &ValidatedModule,
    helper_names: &HashSet<String>,
    workgroup_globals: &[(String, Type)],
) -> HashMap<String, Vec<(String, Type)>> {
    let mut map = HashMap::new();
    if workgroup_globals.is_empty() { return map; }
    for h in helper_names {
        let (_, reach_g) = collect_reachable_from_fn(module, h);
        let wgs: Vec<_> =
            workgroup_globals.iter().filter(|(n, _)| reach_g.contains(n)).cloned().collect();
        if !wgs.is_empty() { map.insert(h.clone(), wgs); }
    }
    map
}

/// Emits `struct _mslBufferSizes { uint size0; ... };`.
pub(super) fn write_sizes_struct(out: &mut String, struct_name: &str, count: usize) {
    writeln!(out, "struct {struct_name} {{").ok();
    for i in 0..count {
        writeln!(out, "    uint size{i};").ok();
    }
    out.push_str("};\n\n");
}

/// Returns the raw MSL byte size of a `var<workgroup>` global (unrounded; Metal rounds up to 16B).
pub(super) fn msl_workgroup_type_size(ty: &Type, module: &ValidatedModule) -> u32 {
    match ty {
        Type::Scalar(s) | Type::Atomic(s) => s.size(),
        Type::Vec(3, s) => s.size().saturating_mul(4),
        Type::Vec(n, s) => s.size().saturating_mul(u32::from(*n)),
        Type::Mat(c, r, s) => {
            let col = if *r == 3 { s.size() * 4 } else { s.size() * u32::from(*r) };
            col.saturating_mul(u32::from(*c))
        }
        Type::Array { len: Some(n), stride, .. } => stride.saturating_mul(*n),
        Type::Struct(sn) => module.struct_layout(sn).map_or(0, |sl| sl.size),
        _ => 0,
    }
}

/// Returns the emitted MSL parameter name if `f` already binds `@builtin(local_invocation_index)`.
pub(super) fn existing_local_idx_param(
    f: &FnDecl,
    stage_in: Option<&StageInPlan>,
    renames: &HashMap<String, String>,
) -> Option<String> {
    if let Some(plan) = stage_in {
        return plan.extra_params.iter().find_map(|ep| {
            ep.strip_suffix(" [[thread_index_in_threadgroup]]")?
                .rsplit_once(' ')
                .map(|(_, name)| name.to_owned())
        });
    }
    f.params
        .iter()
        .find(|p| builtin_attr_name(&p.attrs) == Some("local_invocation_index"))
        .map(|p| renames.get(&p.name).cloned().unwrap_or_else(|| msl_ident(&p.name)))
}

/// Parses 2- or 3-argument WGSL `ptr<space, T[, access]>` template arguments with WGSL defaults.
pub(super) fn parse_ptr_args(
    args: &[TemplateArg],
) -> Option<(AddressSpace, &TypeExpr, AccessMode)> {
    if !matches!(args.len(), 2 | 3) {
        return None;
    }
    let space = match args.first()? {
        TemplateArg::Type(TypeExpr::Named(s)) => match s.as_str() {
            "function" => AddressSpace::Function,
            "private" => AddressSpace::Private,
            "workgroup" => AddressSpace::Workgroup,
            "uniform" => AddressSpace::Uniform,
            "storage" => AddressSpace::Storage,
            _ => return None,
        },
        _ => return None,
    };
    let TemplateArg::Type(inner) = args.get(1)? else { return None };
    let explicit = match args.get(2) {
        Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read" => Some(AccessMode::Read),
        Some(TemplateArg::Type(TypeExpr::Named(a))) if a == "read_write" => {
            Some(AccessMode::ReadWrite)
        }
        Some(_) => return None,
        None => None,
    };
    let access = match (space, explicit) {
        (
            AddressSpace::Function | AddressSpace::Private | AddressSpace::Workgroup,
            None | Some(AccessMode::ReadWrite),
        )
        | (AddressSpace::Storage, Some(AccessMode::ReadWrite)) => AccessMode::ReadWrite,
        (AddressSpace::Uniform | AddressSpace::Storage, None | Some(AccessMode::Read)) => {
            AccessMode::Read
        }
        _ => return None,
    };
    Some((space, inner, access))
}

pub(super) fn format_msl_ptr_type(
    space: AddressSpace,
    inner: &Type,
    access: AccessMode,
    shared: Option<&HashSet<String>>,
    idents: Option<&HashMap<String, String>>,
) -> String {
    match space {
        AddressSpace::Function | AddressSpace::Private => {
            format!("thread {}*", msl_type_from_resolved_with(inner, idents))
        }
        AddressSpace::Workgroup => {
            format!("threadgroup {}*", msl_type_from_resolved_with(inner, idents))
        }
        AddressSpace::Uniform => {
            let is_shared = |sn: &str| shared.is_some_and(|s| s.contains(sn));
            match inner {
                Type::Array { elem, len: Some(n), .. } => {
                    if let Some((tag, _, _)) = msl_uniform_array_wrap(elem) {
                        format!("constant metal::array<{tag}, {n}>*")
                    } else if let Type::Struct(sn) = &**elem
                        && is_shared(sn)
                    {
                        format!("constant metal::array<_rune_u_{sn}, {n}>*")
                    } else {
                        format!(
                            "constant metal::array<{}, {n}>*",
                            msl_type_from_resolved_with(elem, idents)
                        )
                    }
                }
                Type::Struct(sn) if is_shared(sn) => format!("constant _rune_u_{sn}*"),
                _ => format!("constant {}*", msl_type_from_resolved_with(inner, idents)),
            }
        }
        AddressSpace::Storage => {
            let qual = if access == AccessMode::Read { "const device" } else { "device" };
            match inner {
                Type::Array { elem, .. } => {
                    format!("{qual} {}*", msl_type_from_resolved_with(elem, idents))
                }
                _ => format!("{qual} {}*", msl_type_from_resolved_with(inner, idents)),
            }
        }
        _ => format!("thread {}*", msl_type_from_resolved_with(inner, idents)),
    }
}

pub(super) fn msl_type_with_shared(
    ty: &Type,
    shared: &HashSet<String>,
    idents: &HashMap<String, String>,
) -> String {
    match ty {
        Type::Ptr { space, inner, access } => {
            format_msl_ptr_type(*space, inner, *access, Some(shared), Some(idents))
        }
        other => msl_type_from_resolved_with(other, Some(idents)),
    }
}

pub(super) fn emit_angle_conv(callee: &str, arg: &str, scalar: Scalar) -> String {
    let k = match (callee, scalar) {
        ("radians", Scalar::F16) => "0.017453292h",
        ("radians", _) => "0.017453292519943295f",
        (_, Scalar::F16) => "57.29578h",
        (_, _) => "57.29577951308232f",
    };
    format!("({arg} * {k})")
}

pub(super) fn format_fmod_operand(
    expr: &Expr,
    emitted: &str,
    ty: Option<&Type>,
    other_ty: Option<&Type>,
    scalar: Scalar,
) -> String {
    let sc = msl_scalar(scalar);
    fn unwrap_ptr(t: Option<&Type>) -> Option<&Type> {
        match t {
            Some(Type::Ptr { inner, .. }) => Some(inner.as_ref()),
            other => other,
        }
    }
    let is_vec = matches!(unwrap_ptr(ty), Some(Type::Vec(..)));
    if !is_vec
        && let Some(Type::Vec(n, _)) = unwrap_ptr(other_ty)
    {
        return format!("{sc}{n}({emitted})");
    }
    let needs_cast = !is_vec
        && (matches!(expr, Expr::Lit(Literal::Int(_, None)))
            || (scalar == Scalar::F16 && matches!(expr, Expr::Lit(Literal::Float(_, None)))));
    if needs_cast { format!("{sc}({emitted})") } else { emitted.to_owned() }
}

pub(super) fn emit_fmod_binary(
    left: &Expr,
    l_str: &str,
    lt: Option<&Type>,
    right: &Expr,
    r_str: &str,
    rt: Option<&Type>,
    scalar: Scalar,
) -> String {
    let l = format_fmod_operand(left, l_str, lt, rt, scalar);
    let r = format_fmod_operand(right, r_str, rt, lt, scalar);
    format!("metal::fmod({l}, {r})")
}

fn is_storage_array_ptr(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Ptr { space: AddressSpace::Storage, inner, .. }
            if matches!(inner.as_ref(), Type::Array { .. })
    )
}

impl<'a> MslWriter<'a> {
    pub(super) fn module_ident(&self, name: &str) -> String {
        self.module_idents.get(name).cloned().unwrap_or_else(|| msl_ident(name))
    }

    pub(super) fn module_fn_name(&self, name: &str) -> String {
        self.module_idents.get(name).cloned().unwrap_or_else(|| msl_fn_name(name, false))
    }

    pub(super) fn record_array_length_error(&self) {
        let mut slot = self.emit_error.borrow_mut();
        if slot.is_none() {
            *slot = Some(WgslError::msg(
                "MSL: arrayLength on pointer parameter is not supported; pass a direct storage binding or local alias",
            ));
        }
    }

    pub(super) fn msl_ptr_type_from_ast(&self, args: &[TemplateArg]) -> Option<String> {
        let (space, inner_te, access) = parse_ptr_args(args)?;
        match space {
            AddressSpace::Function | AddressSpace::Private => {
                Some(format!("thread {}*", self.msl_type_expr(inner_te)))
            }
            AddressSpace::Workgroup => {
                Some(format!("threadgroup {}*", self.msl_type_expr(inner_te)))
            }
            AddressSpace::Uniform | AddressSpace::Storage => {
                let inner = self.resolve_type_expr(inner_te)?;
                Some(format_msl_ptr_type(
                    space,
                    &inner,
                    access,
                    Some(&self.shared_uniform_structs),
                    Some(&self.module_idents),
                ))
            }
            _ => None,
        }
    }

    pub(super) fn resolve_place_view(&self, expr: &Expr) -> (AddressSpace, AccessMode) {
        match expr {
            Expr::Ident(name) => {
                if self.locals.contains_key(name) {
                    if let Some(Type::Ptr { space, access, .. }) = self.local_tys.get(name) {
                        return (*space, *access);
                    }
                    return (AddressSpace::Function, AccessMode::ReadWrite);
                }
                if let Some(g) = self.module.globals().iter().find(|g| g.name == *name) {
                    return match g.space {
                        AddressSpace::Private => (AddressSpace::Private, AccessMode::ReadWrite),
                        AddressSpace::Workgroup => (AddressSpace::Workgroup, AccessMode::ReadWrite),
                        AddressSpace::Uniform | AddressSpace::Immediate => {
                            (AddressSpace::Uniform, AccessMode::Read)
                        }
                        AddressSpace::Storage => {
                            (AddressSpace::Storage, g.access.unwrap_or(AccessMode::Read))
                        }
                        _ => (AddressSpace::Function, AccessMode::ReadWrite),
                    };
                }
                (AddressSpace::Function, AccessMode::ReadWrite)
            }
            Expr::Unary { op: UnOp::Deref, expr: base }
            | Expr::Member { base, .. }
            | Expr::Index { base, .. } => {
                if let Some(Type::Ptr { space, access, .. }) = self.resolve_expr_type(base) {
                    (space, access)
                } else {
                    self.resolve_place_view(base)
                }
            }
            _ => (AddressSpace::Function, AccessMode::ReadWrite),
        }
    }

    fn is_storage_array_ptr_expr(&self, expr: &Expr) -> bool {
        self.resolve_msl_expr_type(expr, None).as_ref().is_some_and(is_storage_array_ptr)
    }

    pub(super) fn emit_addr_of_storage_array(&self, inner: &Expr) -> Option<String> {
        match inner {
            Expr::Unary { op: UnOp::Deref, expr: ptr } if self.is_storage_array_ptr_expr(ptr) => {
                Some(self.emit_expr(ptr))
            }
            Expr::Ident(name) if !self.locals.contains_key(name) => {
                let is_sa = self.globals.iter().any(|g| {
                    g.name == *name
                        && g.space == AddressSpace::Storage
                        && matches!(g.ty, Type::Array { .. })
                });
                is_sa.then(|| self.emit_expr(inner))
            }
            Expr::Member { .. } | Expr::Index { .. } => {
                if self.resolve_place_view(inner).0 != AddressSpace::Storage {
                    return None;
                }
                match self.resolve_msl_expr_type(inner, None) {
                    Some(Type::Array { len: None, .. }) => Some(self.emit_expr(inner)),
                    Some(Type::Array { len: Some(_), .. }) => {
                        Some(format!("{}.data()", self.emit_expr(inner)))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn emit_member_access(&self, base: &Expr, field: &str) -> String {
        let base_str = self.emit_expr_with_expected(base, None);
        let fld = msl_ident(field);
        if matches!(self.resolve_msl_expr_type(base, None), Some(Type::Ptr { .. })) {
            format!("(*{base_str}).{fld}")
        } else {
            format!("{base_str}.{fld}")
        }
    }

    pub(super) fn emit_index_access(&self, base: &Expr, index: &Expr) -> String {
        let idx_str = self.emit_expr_with_expected(index, None);
        let suffix = if self.is_wrapped_msl_uniform_array(base) { ".v" } else { "" };
        if let Expr::Unary { op: UnOp::Deref, expr: ptr } = base
            && self.is_storage_array_ptr_expr(ptr)
        {
            return format!("{}[{idx_str}]{suffix}", self.emit_expr_with_expected(ptr, None));
        }
        let base_str = self.emit_expr_with_expected(base, None);
        if let Some(ty) = self.resolve_msl_expr_type(base, None)
            && matches!(ty, Type::Ptr { .. })
        {
            if is_storage_array_ptr(&ty) {
                format!("{base_str}[{idx_str}]{suffix}")
            } else {
                format!("(*{base_str})[{idx_str}]{suffix}")
            }
        } else {
            format!("{base_str}[{idx_str}]{suffix}")
        }
    }

    pub(super) fn emit_helper_call(
        &self,
        callee: &str,
        args: &[Expr],
        emitted: Vec<String>,
    ) -> String {
        let (callee_globals, callee_privates, callee_workgroups, pass_sizes) = match &self.fn_scopes {
            Some(scopes) => match scopes.get(callee) {
                Some(sc) => (
                    sc.globals.as_slice(),
                    sc.private_globals.as_slice(),
                    sc.workgroup_globals.as_slice(),
                    sc.sizes_buffer.is_some(),
                ),
                None => (&[][..], &[][..], &[][..], false),
            },
            None => (
                self.globals.as_slice(),
                self.private_globals.as_slice(),
                self.helper_workgroups.get(callee).map_or(&[][..], Vec::as_slice),
                self.sizes_buffer.is_some() && self.array_len_fns.contains(callee),
            ),
        };
        let mut full = Vec::with_capacity(
            emitted.len()
                + callee_globals.len()
                + callee_privates.len()
                + callee_workgroups.len()
                + usize::from(pass_sizes),
        );
        for (arg_expr, arg_str) in args.iter().zip(emitted) {
            if let Some(parts) = self.ext_tex_parts_of(Some(arg_expr)) {
                full.extend(parts.iter().cloned());
            } else {
                full.push(arg_str);
            }
        }
        for g in callee_globals {
            if g.ty == Type::TextureExternal {
                if let Some(parts) = self
                    .ext_global_arg_names
                    .get(&g.name)
                    .or_else(|| self.ext_global_names.get(&g.name))
                {
                    full.extend(parts.iter().cloned());
                }
            } else {
                let arg = self
                    .global_arg_names
                    .get(&g.name)
                    .cloned()
                    .unwrap_or_else(|| self.module_ident(&g.name));
                full.push(arg);
            }
        }
        for pg in callee_privates {
            let arg = self
                .private_arg_names
                .get(&pg.name)
                .cloned()
                .unwrap_or_else(|| self.module_ident(&pg.name));
            full.push(arg);
        }
        for (wname, _) in callee_workgroups {
            let arg = self
                .wg_arg_names
                .get(wname)
                .cloned()
                .unwrap_or_else(|| self.module_ident(wname));
            full.push(arg);
        }
        if pass_sizes {
            full.push(self.names.sizes_param.clone());
        }
        format!("{}({})", self.module_fn_name(callee), full.join(", "))
    }

    pub(super) fn emit_assign_expr(&mut self, lhs: &Expr, op: AssignOp, rhs: &Expr) -> String {
        let l = self.emit_expr(lhs);
        let lhs_ty = (!matches!(op, AssignOp::Shl | AssignOp::Shr))
            .then(|| self.resolve_msl_expr_type(lhs, None))
            .flatten();
        let rhs_exp = if matches!(op, AssignOp::Shl | AssignOp::Shr) {
            Some(Scalar::U32)
        } else {
            lhs_ty.as_ref().and_then(scalar_of_type)
        };
        let r = self.emit_expr_with_expected(rhs, rhs_exp);
        if op == AssignOp::Mul
            && matches!(self.resolve_msl_expr_type(rhs, rhs_exp), Some(Type::Mat(..)))
        {
            if expr_contains_call(lhs) {
                self.need_mat_mul_assign = true;
                format!("{}({l}, {r})", self.names.mat_mul_assign)
            } else {
                format!("{l} = ({l} * {r})")
            }
        } else if op == AssignOp::Mod {
            let rhs_ty = self.resolve_msl_expr_type(rhs, rhs_exp);
            let f_scalar = rhs_exp.or_else(|| rhs_ty.as_ref().and_then(scalar_of_type));
            if let Some(s @ (Scalar::F32 | Scalar::F16)) = f_scalar {
                if expr_contains_call(lhs) {
                    self.need_fmod_assign = true;
                    format!("{}({l}, {r})", self.names.fmod_assign)
                } else {
                    let r_matched = format_fmod_operand(rhs, &r, rhs_ty.as_ref(), lhs_ty.as_ref(), s);
                    format!("{l} = metal::fmod({l}, {r_matched})")
                }
            } else {
                format!("{l} %= {r}")
            }
        } else {
            format!("{l} {} {r}", assign_op_str(op))
        }
    }

    pub(super) fn bind_param(&mut self, name: &str) -> String {
        let base = msl_ident(name);
        let collides_mod = self.module_ident_owners.get(&base).is_some_and(|o| o != name);
        if self.param_names.contains(&base) || collides_mod {
            let renamed = self.alloc_numbered(&format!("_rune_param_{name}"));
            self.param_names.insert(renamed.clone());
            self.renames.insert(name.to_owned(), renamed.clone());
            renamed
        } else {
            self.param_names.insert(base.clone());
            self.used_names.insert(base.clone());
            base
        }
    }

    pub(super) fn resolve_global_name(&mut self, wgsl_name: &str) -> String {
        let base = self.module_ident(wgsl_name);
        let name = if self.param_names.contains(&base) {
            let renamed = self.alloc_numbered(&format!("_rune_glob_{wgsl_name}"));
            self.param_names.insert(renamed.clone());
            if !self.locals.contains_key(wgsl_name) {
                self.renames.insert(wgsl_name.to_owned(), renamed.clone());
            }
            renamed
        } else {
            self.param_names.insert(base.clone());
            base
        };
        self.global_arg_names.insert(wgsl_name.to_owned(), name.clone());
        name
    }

    fn resolve_ext_global_parts(&mut self, wgsl_name: &str) -> [String; 4] {
        let mut parts = self.ext_global_names[wgsl_name].clone();
        for part in &mut parts {
            if self.param_names.contains(part.as_str()) {
                *part = self.alloc_numbered(&format!("_rune_glob_{part}"));
            }
            self.param_names.insert(part.clone());
            self.used_names.insert(part.clone());
        }
        let base = self.module_ident(wgsl_name);
        self.param_names.insert(wgsl_name.to_owned());
        if base != wgsl_name {
            self.param_names.insert(base);
        }
        self.ext_global_arg_names.insert(wgsl_name.to_owned(), parts.clone());
        parts
    }

    pub(super) fn write_global_params(
        &mut self,
        globals: &[GlobalSlot],
        is_entry: bool,
        first: &mut bool,
    ) {
        for g in globals {
            if !*first {
                self.out.push_str(", ");
            }
            *first = false;
            let decl = if g.ty == Type::TextureExternal {
                let parts = self.resolve_ext_global_parts(&g.name);
                let slots = is_entry.then(|| g.slot.external_texture.unwrap_or(([0, 1, 2], 0)));
                format_ext_tex_params(&parts, slots, &self.names.ext_params)
            } else {
                let emitted = self.resolve_global_name(&g.name);
                msl_global_param(
                    g,
                    &emitted,
                    is_entry,
                    &self.shared_uniform_structs,
                    &self.module_idents,
                    self.module,
                )
            };
            self.out.push_str(&decl);
        }
    }

    fn resolve_scoped_global_name(&mut self, wgsl_name: &str, ty: &Type, prefix: &str) -> String {
        let base = self.module_ident(wgsl_name);
        if self.param_names.contains(&base) {
            let renamed = self.alloc_numbered(&format!("{prefix}_{wgsl_name}"));
            self.param_names.insert(renamed.clone());
            if !self.locals.contains_key(wgsl_name) {
                self.renames.insert(wgsl_name.to_owned(), renamed.clone());
                self.local_tys.insert(wgsl_name.to_owned(), ty.clone());
            }
            renamed
        } else {
            self.param_names.insert(base.clone());
            self.local_tys.insert(wgsl_name.to_owned(), ty.clone());
            base
        }
    }

    pub(super) fn resolve_private_name(&mut self, pg: &PrivateGlobal) -> String {
        let name = self.resolve_scoped_global_name(&pg.name, &pg.ty, "_rune_priv");
        self.private_arg_names.insert(pg.name.clone(), name.clone());
        name
    }

    pub(super) fn resolve_workgroup_name(&mut self, wgsl_name: &str, ty: &Type) -> String {
        let name = self.resolve_scoped_global_name(wgsl_name, ty, "_rune_wg");
        self.wg_arg_names.insert(wgsl_name.to_owned(), name.clone());
        name
    }

    pub(super) fn bind_local(&mut self, name: &str, init_uniform: Option<Type>) -> String {
        let base = msl_ident(name);
        let needs_rename = self.param_names.contains(name)
            || self.param_names.contains(&base)
            || self.renames.contains_key(name)
            || self.emitted_locals.get(&base).is_some_and(|prev| prev != name)
            || self.module_ident_owners.get(&base).is_some_and(|o| o != name);
        self.locals.insert(name.to_owned(), init_uniform);
        if needs_rename {
            let renamed = loop {
                let id = self.rename_counter;
                self.rename_counter += 1;
                let candidate = format!("_rune_loc_{name}_{id}");
                if !self.param_names.contains(&candidate)
                    && self.used_names.insert(candidate.clone())
                {
                    break candidate;
                }
            };
            self.renames.insert(name.to_owned(), renamed.clone());
            self.emitted_locals.insert(renamed.clone(), name.to_owned());
            renamed
        } else {
            self.used_names.insert(base.clone());
            self.emitted_locals.insert(base.clone(), name.to_owned());
            base
        }
    }
}
