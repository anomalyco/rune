//! WGSL semantic validation, constant evaluation, and std140/std430/WGSL struct layouter.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use super::ast::*;
use super::lexer::Span;
mod bindings;
mod body;
mod enable;
#[cfg(test)]
mod enable_tests;
pub(crate) mod eval;
mod io;
#[cfg(test)]
mod io_tests;
mod matrix;
mod ops;
mod order;
#[cfg(all(test, feature = "hlsl", feature = "msl", feature = "spv"))]
mod order_tests;
#[cfg(all(test, feature = "spv"))]
mod soundness_tests;
pub(crate) mod subgroup;

pub use io::{EntryPointIo, InterpolationSampling, InterpolationType};
#[cfg(any(feature = "hlsl", feature = "msl"))]
pub(crate) use io::is_integer_io_type;
use super::{WgslCapabilities, WgslError, WgslStage};

/// Scalar element type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scalar {
    Bool,
    I32,
    U32,
    F32,
    F16,
}

impl Scalar {
    pub const fn size(self) -> u32 {
        match self {
            Self::F16 => 2,
            Self::Bool | Self::I32 | Self::U32 | Self::F32 => 4,
        }
    }
}

/// Resolved WGSL type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Void,
    Scalar(Scalar),
    Vec(u8, Scalar),
    Mat(u8, u8, Scalar),
    Array {
        elem: Box<Type>,
        len: Option<u32>,
        stride: u32,
    },
    Struct(String),
    Atomic(Scalar),
    Texture2d(Scalar),
    Texture3d(Scalar),
    Texture2dArray(Scalar),
    TextureCube(Scalar),
    TextureDepth2d,
    TextureStorage2d {
        format: String,
        access: AccessMode,
    },
    TextureExternal,
    BindingArray { elem: Box<Type>, len: u32 },
    Sampler,
    SamplerComparison,
    Ptr {
        space: AddressSpace,
        inner: Box<Type>,
        access: AccessMode,
    },
}

/// Evaluated compile-time constant scalar value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConstValue {
    Bool(bool),
    U32(u32),
    I32(i32),
    F32(f32),
    AbstractInt(i64),
    AbstractFloat(f64),
}

impl ConstValue {
    pub fn as_u32(self) -> Option<u32> {
        match self {
            Self::U32(v) => Some(v),
            Self::I32(v) => u32::try_from(v).ok(),
            Self::AbstractInt(v) => u32::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn as_i32(self) -> Option<i32> {
        match self {
            Self::I32(v) => Some(v),
            Self::U32(v) => i32::try_from(v).ok(),
            Self::AbstractInt(v) => i32::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn as_f32(self) -> Option<f32> {
        match self {
            Self::F32(v) => Some(v),
            Self::U32(v) => Some(v as f32),
            Self::I32(v) => Some(v as f32),
            Self::AbstractFloat(v) => Some(v as f32),
            Self::AbstractInt(v) => Some(v as f32),
            _ => None,
        }
    }

    pub fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(v),
            _ => None,
        }
    }
}

/// Field-level I/O binding attribute (`@location`, `@builtin`, `@blend_src`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldBinding {
    Location { location: u32, blend_src: Option<u32> },
    Builtin(String),
}

/// Layout metadata for one field inside a WGSL struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldLayout {
    pub name: String,
    pub offset: u32,
    pub size: u32,
    pub align: u32,
    pub ty: Type,
    pub binding: Option<FieldBinding>,
    pub interpolation: Option<InterpolationType>,
    pub sampling: Option<InterpolationSampling>,
    pub invariant: bool,
}

/// Exact WGSL/std140/std430 memory layout for a struct declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructLayout {
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub fields: Vec<FieldLayout>,
}

/// Reflected entry-point metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryPointInfo {
    pub name: String,
    pub stage: WgslStage,
    pub workgroup_size: [u32; 3],
    pub input_locations: Vec<u32>,
    pub output_locations: Vec<u32>,
    pub inputs: Vec<EntryPointIo>,
    pub output: Option<EntryPointIo>,
}

/// Reflected `@group/@binding` or `var<immediate>` global variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalBindingInfo {
    pub name: String,
    pub space: AddressSpace,
    pub access: Option<AccessMode>,
    pub group: Option<u32>,
    pub binding: Option<u32>,
    pub ty: Type,
}

/// Validated WGSL module carrying AST, resolved struct layouts, evaluated constants/overrides,
/// and reflected entry points and bindings.
#[derive(Clone, Debug)]
pub struct ValidatedModule {
    pub(crate) ast: Module,
    pub(crate) structs: BTreeMap<String, StructLayout>,
    pub(crate) uniform_structs: BTreeMap<String, StructLayout>,
    pub(crate) consts: BTreeMap<String, ConstValue>,
    pub(crate) overrides: BTreeMap<String, (Type, Option<ConstValue>)>,
    pub(crate) entry_points: Vec<EntryPointInfo>,
    pub(crate) entry_point_globals: Vec<Box<[u32]>>,
    pub(crate) globals: Vec<GlobalBindingInfo>,
    #[cfg_attr(not(any(feature = "hlsl", feature = "msl", feature = "spv")), allow(dead_code))]
    pub(crate) aliases: HashMap<String, Type>,
}

impl ValidatedModule {
    pub fn entry_points(&self) -> &[EntryPointInfo] {
        &self.entry_points
    }

    pub fn entry_point(&self, name: &str) -> Option<&EntryPointInfo> {
        self.entry_points.iter().find(|e| e.name == name)
    }

    pub fn struct_layout(&self, name: &str) -> Option<&StructLayout> {
        self.structs.get(name)
    }

    #[cfg_attr(not(any(feature = "hlsl", feature = "msl", feature = "spv")), allow(dead_code))]
    pub(crate) fn struct_layout_for(&self, name: &str, is_uniform: bool) -> Option<&StructLayout> {
        if is_uniform {
            self.uniform_structs.get(name).or_else(|| self.structs.get(name))
        } else {
            self.structs.get(name)
        }
    }

    pub fn structs(&self) -> &BTreeMap<String, StructLayout> {
        &self.structs
    }

    pub fn globals(&self) -> &[GlobalBindingInfo] {
        &self.globals
    }

    pub fn has_function(&self, name: &str) -> bool {
        self.ast.functions.iter().any(|f| f.name == name)
    }

    pub fn const_value(&self, name: &str) -> Option<ConstValue> {
        self.consts.get(name).copied()
    }

    pub fn const_u32(&self, name: &str) -> Option<u32> {
        self.const_value(name)?.as_u32()
    }

    #[cfg_attr(not(any(feature = "msl", feature = "spv")), allow(dead_code))]
    pub(crate) fn eval_const_u32(&self, expr: &Expr) -> Option<u32> {
        eval::eval_const_in(&self.consts, expr, None, Span::default(), 0).ok()?.as_u32()
    }

    pub fn const_i32(&self, name: &str) -> Option<i32> {
        self.const_value(name)?.as_i32()
    }

    pub fn const_f32(&self, name: &str) -> Option<f32> {
        self.const_value(name)?.as_f32()
    }

    pub fn const_bool(&self, name: &str) -> Option<bool> {
        self.const_value(name)?.as_bool()
    }

    pub fn override_default(&self, name: &str) -> Option<ConstValue> {
        self.overrides.get(name)?.1
    }

    pub fn override_u32(&self, name: &str) -> Option<u32> {
        self.override_default(name)?.as_u32()
    }

    pub fn override_bool(&self, name: &str) -> Option<bool> {
        self.override_default(name)?.as_bool()
    }

    pub fn override_f32(&self, name: &str) -> Option<f32> {
        self.override_default(name)?.as_f32()
    }
}

pub fn round_up(val: u32, align: u32) -> u32 {
    checked_round_up(val, align).unwrap_or(u32::MAX)
}

pub fn checked_round_up(val: u32, align: u32) -> Result<u32, WgslError> {
    if align <= 1 {
        return Ok(val);
    }
    let rem = val % align;
    if rem == 0 {
        Ok(val)
    } else {
        val.checked_add(align - rem)
            .ok_or_else(|| WgslError::msg("WGSL layout byte offset overflowed u32"))
    }
}

pub fn validate_module(
    mut ast: Module,
    caps: WgslCapabilities,
) -> Result<ValidatedModule, WgslError> {
    let enables = enable::validate_enables(&ast.enables, caps)?;

    let mut ctx = CheckCtx {
        aliases: HashMap::new(),
        alias_depths: HashMap::new(),
        struct_depths: HashMap::new(),
        structs: BTreeMap::new(),
        uniform_structs: BTreeMap::new(),
        consts: BTreeMap::new(),
        composite_consts: HashSet::new(),
        f16_consts: HashSet::new(),
        overrides: BTreeMap::new(),
        dual_enabled: enables.dual_source_blending,
        f16_enabled: enables.f16,
        subgroups_enabled: enables.subgroups,
        multiview_enabled: caps.contains(WgslCapabilities::MULTIVIEW),
    };

    // 1-2. Detect cycles/duplicates and resolve module-scope constants, aliases, and structs
    // in topological dependency order (rewriting `ast` so downstream emitters see dependencies first).
    order::resolve_module_declarations(&mut ast, &mut ctx)?;

    // 3. Evaluate overrides, borrowing module const tables until an override extends them.
    let mut f16_names = Cow::Borrowed(&ctx.f16_consts);
    let mut override_consts = Cow::Borrowed(&ctx.consts);
    let mut override_names = Cow::Borrowed(&ctx.composite_consts);
    for o in &ast.overrides {
        let declared_ty = o.ty.as_ref().map(|t| ctx.resolve_type(t, o.span)).transpose()?;
        let hint = declared_ty.as_ref().and_then(eval::scalar_type_hint);
        let eval_res = match &o.init {
            Some(expr) => eval::ConstEnv {
                consts: &override_consts, composite_consts: &override_names,
                f16_names: eval::F16Lookup::Set(&f16_names), locals: &[], overrides: None,
                structs: &ctx.structs, aliases: &ctx.aliases, span: o.span,
            }
            .check(expr, hint.as_ref().or(o.ty.as_ref()), 0)?,
            None => None,
        };
        let default = eval_res
            .map(|(v, _)| if declared_ty.is_none() { eval::materialize_abstract(v, o.span) } else { Ok(v) })
            .transpose()?;
        let ty = declared_ty.unwrap_or_else(|| match (default, eval_res) {
            (Some(v), Some((_, f))) => eval::const_value_type(v, f),
            _ => o.init.as_ref().map_or(Type::Scalar(Scalar::F32), |e| ctx.infer_const_type(e)),
        });
        if eval_res.is_some_and(|(_, f)| f) { f16_names.to_mut().insert(o.name.clone()); }
        if let Some(v) = default { override_consts.to_mut().entry(o.name.clone()).or_insert(v); }
        else { override_names.to_mut().insert(o.name.clone()); }
        ctx.overrides.insert(o.name.clone(), (ty, default));
    }

    // 4. Resolve globals & binding coordinates.
    let mut globals = Vec::with_capacity(ast.globals.len());
    let mut seen_global_names = HashSet::with_capacity(ast.globals.len());
    for g in &ast.globals {
        if !seen_global_names.insert(g.name.as_str()) {
            return Err(WgslError::at(g.span, format!("duplicate global '{}'", g.name)));
        }
        if ctx.consts.contains_key(&g.name) || ctx.composite_consts.contains(&g.name)
            || ctx.overrides.contains_key(&g.name) || ctx.structs.contains_key(&g.name)
            || ctx.aliases.contains_key(&g.name)
        {
            return Err(WgslError::at(g.span, format!("duplicate global declaration '{}' (conflicts with module declaration)", g.name)));
        }
        if let Some(init) = &g.init {
            if g.space != AddressSpace::Private {
                return Err(WgslError::at(g.span, format!("global '{}' cannot have an initializer in {:?} address space", g.name, g.space)));
            }
            let _ = eval::ConstEnv {
                consts: &override_consts, composite_consts: &override_names,
                f16_names: eval::F16Lookup::Set(&f16_names), locals: &[], overrides: None,
                structs: &ctx.structs, aliases: &ctx.aliases, span: g.span,
            }
            .check(init, g.ty.as_ref(), 0)?;
        }
        let ty = match &g.ty {
            Some(t) => ctx.resolve_type_with_uniform(t, g.span, g.space == AddressSpace::Uniform)?,
            None => match &g.init {
                Some(init) => ctx.infer_const_type(init),
                None => return Err(WgslError::at(g.span, format!("global '{}' requires type annotation", g.name))),
            },
        };
        if g.space != AddressSpace::Storage && matrix::contains_runtime_sized_array(&ctx.structs, &ty) {
            return Err(WgslError::at(g.span, format!("runtime-sized array in global '{}' is only valid in storage address space", g.name)));
        }
        if matches!(ty, Type::BindingArray { .. }) && g.space != AddressSpace::Handle {
            return Err(WgslError::at(g.span, format!("binding_array in global '{}' is only valid in handle address space", g.name)));
        }
        for attr in ["group", "binding"] {
            if g.attrs.iter().filter(|a| a.name == attr).count() > 1 {
                return Err(WgslError::at(g.span, format!("duplicate @{attr} attribute on '{}'", g.name)));
            }
        }
        let group = ctx.attr_u32(&g.attrs, "group")?;
        let binding = ctx.attr_u32(&g.attrs, "binding")?;
        if g.space == AddressSpace::Immediate && !caps.contains(WgslCapabilities::IMMEDIATES) {
            return Err(WgslError::at(g.span, "var<immediate> requires WgslCapabilities::IMMEDIATES"));
        }
        if ty == Type::TextureExternal && !caps.contains(WgslCapabilities::EXTERNAL_TEXTURE) {
            return Err(WgslError::at(g.span, "texture_external requires WgslCapabilities::EXTERNAL_TEXTURE"));
        }
        let access = match (g.space, g.access) {
            (AddressSpace::Storage, None) => Some(AccessMode::Read),
            (_, a) => a,
        };
        globals.push(GlobalBindingInfo {
            name: g.name.clone(),
            space: g.space,
            access,
            group,
            binding,
            ty,
        });
    }

    // 5. Validate functions & collect entry points.
    let mut seen_fns = HashSet::new();
    let mut entry_points = Vec::new();
    for f in &ast.functions {
        if !seen_fns.insert(f.name.clone()) {
            return Err(WgslError::at(f.span, format!("duplicate function '{}'", f.name)));
        }
        if seen_global_names.contains(f.name.as_str()) {
            return Err(WgslError::at(f.span, format!("duplicate function declaration '{}' (conflicts with global)", f.name)));
        }
        let mut stage = None;
        let mut wg_size = [1u32, 1, 1];
        for attr in &f.attrs {
            match attr.name.as_str() {
                "vertex" => stage = Some(WgslStage::Vertex),
                "fragment" => stage = Some(WgslStage::Fragment),
                "compute" => stage = Some(WgslStage::Compute),
                "workgroup_size" => {
                    for (idx, arg) in attr.args.iter().enumerate().take(3) {
                        if let AttrArg::Expr(e) = arg {
                            let val = eval::eval_const_in(&override_consts, e, None, attr.span, 0)?
                                .as_u32()
                                .ok_or_else(|| {
                                    WgslError::at(attr.span, "workgroup_size must be positive integer")
                                })?;
                            if val == 0 {
                                return Err(WgslError::at(attr.span, "workgroup_size dimension cannot be 0"));
                            }
                            wg_size[idx] = val;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut param_tys = Vec::with_capacity(f.params.len());
        for p in &f.params {
            let pt = ctx.resolve_type(&p.ty, p.span)?;
            let inner = match &pt { Type::Ptr { inner, .. } => inner.as_ref(), t => t };
            if !matches!(pt, Type::Ptr { space: AddressSpace::Storage, .. })
                && matrix::contains_runtime_sized_array(&ctx.structs, inner)
            {
                return Err(WgslError::at(p.span, format!("parameter '{}' cannot contain a runtime-sized array outside ptr<storage, ...>", p.name)));
            }
            param_tys.push(pt);
        }
        let return_ty = f.return_ty.as_ref().map(|rt| ctx.resolve_type(rt, f.span)).transpose()?;
        if let Some(stage) = stage {
            let ep = io::collect_entry_point(&ctx, f, stage, wg_size, param_tys, return_ty)?;
            validate_frag_depth(&ctx, f, &ep)?;
            entry_points.push(ep);
        } else {
            io::validate_helper_builtins(f, ctx.multiview_enabled, ctx.subgroups_enabled)?;
        }
    }

    // 6. Validate function bodies (undefined identifiers, immutability, return types, arity).
    let entry_point_globals = body::validate_all_bodies(&ast, &ctx, &globals)?;
    for (name, (_, default)) in &ctx.overrides {
        if let Some(v) = default { ctx.consts.entry(name.clone()).or_insert(*v); }
    }

    Ok(ValidatedModule {
        ast,
        structs: ctx.structs,
        uniform_structs: ctx.uniform_structs,
        consts: ctx.consts,
        overrides: ctx.overrides,
        entry_points,
        entry_point_globals,
        globals,
        aliases: ctx.aliases,
    })
}

fn validate_frag_depth(ctx: &CheckCtx, f: &FnDecl, ep: &EntryPointInfo) -> Result<(), WgslError> {
    let check = |b: Option<&FieldBinding>, ty: &Type, allow: bool| -> Result<(), WgslError> {
        if !matches!(b, Some(FieldBinding::Builtin(n)) if n == "frag_depth") { return Ok(()); }
        if !allow { return Err(WgslError::at(f.span, "@builtin(frag_depth) is only valid on fragment outputs")); }
        (*ty == Type::Scalar(Scalar::F32)).then_some(()).ok_or_else(|| WgslError::at(f.span, "@builtin(frag_depth) requires type f32"))
    };
    let out_ok = ep.stage == WgslStage::Fragment;
    for (io, allow) in ep.inputs.iter().map(|i| (i, false)).chain(ep.output.iter().map(|o| (o, out_ok))) {
        check(io.binding.as_ref(), &io.ty, allow)?;
        if let Type::Struct(sn) = &io.ty && let Some(sl) = ctx.structs.get(sn) {
            for fl in &sl.fields { check(fl.binding.as_ref(), &fl.ty, allow)?; }
        }
    }
    Ok(())
}

const MAX_TYPE_DEPTH: usize = 64;

pub(super) struct CheckCtx {
    pub(super) aliases: HashMap<String, Type>,
    pub(super) alias_depths: HashMap<String, usize>,
    pub(super) struct_depths: HashMap<String, usize>,
    pub(super) structs: BTreeMap<String, StructLayout>,
    pub(super) uniform_structs: BTreeMap<String, StructLayout>,
    pub(super) consts: BTreeMap<String, ConstValue>,
    pub(super) composite_consts: HashSet<String>,
    pub(super) f16_consts: HashSet<String>,
    pub(super) overrides: BTreeMap<String, (Type, Option<ConstValue>)>,
    pub(super) dual_enabled: bool,
    pub(super) f16_enabled: bool,
    pub(super) subgroups_enabled: bool,
    pub(super) multiview_enabled: bool,
}

impl CheckCtx {
    pub(super) fn attr_u32(&self, attrs: &[Attribute], name: &str) -> Result<Option<u32>, WgslError> {
        for a in attrs {
            if a.name == name {
                if let Some(AttrArg::Expr(e)) = a.args.first() {
                    let v = self.eval_const(e, None)?.as_u32().ok_or_else(|| {
                        WgslError::at(a.span, format!("@{name} argument must be a u32 constant"))
                    })?;
                    return Ok(Some(v));
                }
            }
        }
        Ok(None)
    }

    pub(super) fn layout_struct(&self, decl: &StructDecl, in_uniform: bool) -> Result<(StructLayout, usize), WgslError> {
        let mut fields = Vec::with_capacity(decl.fields.len());
        let mut offset = 0u32;
        let mut max_align = 1u32;
        let mut max_field_depth = 0usize;

        for (idx, f) in decl.fields.iter().enumerate() {
            let (ty, field_depth) = self.resolve_type_at_depth(&f.ty, f.span, in_uniform, 1)?;
            max_field_depth = max_field_depth.max(field_depth);
            let has_rta = matrix::contains_runtime_sized_array(&self.structs, &ty);
            if has_rta && idx + 1 != decl.fields.len() {
                return Err(WgslError::at(f.span, format!("runtime-sized array field '{}' must be the last field of struct '{}'", f.name, decl.name)));
            }
            let (base_size, mut base_align) = self.size_and_align_for(&ty, in_uniform)?;
            if in_uniform && matches!(ty, Type::Array { .. }) {
                base_align = checked_round_up(base_align, 16)?;
            }
            let explicit_align = self.attr_u32(&f.attrs, "align")?;
            let explicit_size = self.attr_u32(&f.attrs, "size")?;
            let (size, align) = matrix::resolve_field_align_size(base_size, base_align, explicit_align, explicit_size, has_rta, f.span)?;
            offset = checked_round_up(offset, align)?;
            max_align = max_align.max(align);

            let (binding, io) = io::resolve_io_item(self, &f.attrs, &ty, f.span)?;

            fields.push(FieldLayout { name: f.name.clone(), offset, size, align, ty, binding, interpolation: io.interpolation, sampling: io.sampling, invariant: io.invariant });
            offset = offset.checked_add(size).ok_or_else(|| WgslError::at(f.span, "struct size overflowed u32"))?;
        }
        let total_size = checked_round_up(offset, max_align)?;
        Ok((StructLayout { name: decl.name.clone(), size: total_size, align: max_align, fields }, max_field_depth.saturating_add(1)))
    }

    pub(crate) fn size_and_align_for(&self, ty: &Type, in_uniform: bool) -> Result<(u32, u32), WgslError> {
        Ok(match ty {
            Type::Scalar(s) | Type::Atomic(s) => (s.size(), s.size()),
            Type::Vec(n, s) => {
                let ss = s.size();
                let align = if *n == 3 { ss * 4 } else { ss * u32::from(*n) };
                (ss * u32::from(*n), align)
            }
            Type::Mat(cols, rows, s) => {
                let (_, col_align) = self.size_and_align_for(&Type::Vec(*rows, *s), in_uniform)?;
                let col_stride = checked_round_up(s.size() * u32::from(*rows), col_align)?;
                let total = col_stride
                    .checked_mul(u32::from(*cols))
                    .ok_or_else(|| WgslError::msg("matrix size overflowed u32"))?;
                (total, col_align)
            }
            Type::Array { elem, len, stride } => {
                let (_, align) = self.size_and_align_for(elem, in_uniform)?;
                let size = match len {
                    Some(n) => stride
                        .checked_mul(*n)
                        .ok_or_else(|| WgslError::msg("array byte size overflowed u32"))?,
                    None => *stride,
                };
                (size, align)
            }
            Type::Struct(name) => {
                let map = if in_uniform { &self.uniform_structs } else { &self.structs };
                map.get(name).or_else(|| self.structs.get(name)).map_or((0, 1), |s| (s.size, s.align))
            }
            _ => (0, 1),
        })
    }

    pub(crate) fn resolve_type(&self, expr: &TypeExpr, span: Span) -> Result<Type, WgslError> {
        self.resolve_type_with_uniform(expr, span, false)
    }

    pub(super) fn resolve_type_with_uniform(
        &self,
        expr: &TypeExpr,
        span: Span,
        in_uniform: bool,
    ) -> Result<Type, WgslError> {
        self.resolve_type_at_depth(expr, span, in_uniform, 0).map(|(ty, _)| ty)
    }

    pub(super) fn resolve_type_at_depth(
        &self,
        expr: &TypeExpr,
        span: Span,
        in_uniform: bool,
        depth: usize,
    ) -> Result<(Type, usize), WgslError> {
        if depth > MAX_TYPE_DEPTH {
            return Err(WgslError::at(span, "type nesting exceeds maximum depth"));
        }
        match expr {
            TypeExpr::Named(name) => {
                if let Some(aliased) = self.aliases.get(name) {
                    let alias_depth = self.alias_depths.get(name).copied().unwrap_or(0);
                    if depth.saturating_add(alias_depth) > MAX_TYPE_DEPTH {
                        return Err(WgslError::at(span, "type nesting exceeds maximum depth"));
                    }
                    let ty = if in_uniform {
                        matrix::apply_uniform_array_stride(self, aliased.clone())?
                    } else {
                        aliased.clone()
                    };
                    return Ok((ty, alias_depth));
                }
                if self.structs.contains_key(name) {
                    let struct_depth = self.struct_depths.get(name).copied().unwrap_or(1);
                    if depth.saturating_add(struct_depth) > MAX_TYPE_DEPTH {
                        return Err(WgslError::at(span, "type nesting exceeds maximum depth"));
                    }
                    return Ok((Type::Struct(name.clone()), struct_depth));
                }
                let ty = match name.as_str() {
                    "bool" => Type::Scalar(Scalar::Bool),
                    "i32" => Type::Scalar(Scalar::I32),
                    "u32" => Type::Scalar(Scalar::U32),
                    "f32" => Type::Scalar(Scalar::F32),
                    "f16" => Type::Scalar(Scalar::F16),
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
                    "sampler" => Type::Sampler,
                    "sampler_comparison" => Type::SamplerComparison,
                    "texture_depth_2d" | "texture_depth_2d_array" | "texture_depth_cube"
                    | "texture_depth_cube_array" | "texture_depth_multisampled_2d" => Type::TextureDepth2d,
                    "texture_external" => Type::TextureExternal,
                    other => {
                        if let Some((c, r, s)) = parse_mat_alias(other) {
                            Type::Mat(c, r, s)
                        } else {
                            return Err(WgslError::at(span, format!("unknown WGSL type '{other}'")));
                        }
                    }
                };
                Ok((ty, 0))
            }
            TypeExpr::Template { name, args } => match name.as_str() {
                "vec2" | "vec3" | "vec4" => {
                    let n = name.as_bytes()[3] - b'0';
                    let s = self.resolve_scalar_arg(name, args, span, depth)?;
                    Ok((Type::Vec(n, s), 0))
                }
                _ if parse_mat_dims(name).is_some() => {
                    let (c, r) = parse_mat_dims(name).unwrap();
                    let s = self.resolve_scalar_arg(name, args, span, depth)?;
                    if !matches!(s, Scalar::F32 | Scalar::F16) {
                        return Err(WgslError::at(
                            span,
                            format!("matrix element type must be floating-point, got {s:?}"),
                        ));
                    }
                    Ok((Type::Mat(c, r, s), 0))
                }
                "atomic" => match self.resolve_scalar_arg(name, args, span, depth)? {
                    s @ (Scalar::I32 | Scalar::U32) => Ok((Type::Atomic(s), 0)),
                    s => Err(WgslError::at(span, format!("atomic<> requires i32 or u32, got {s:?}"))),
                },
                "array" => {
                    if args.len() > 2 {
                        return Err(WgslError::at(span, format!("array<> expects 1 or 2 template arguments, got {}", args.len())));
                    }
                    let Some(TemplateArg::Type(elem_expr)) = args.first() else {
                        return Err(WgslError::at(span, "array<> requires element type"));
                    };
                    let (elem, elem_depth) =
                        self.resolve_type_at_depth(elem_expr, span, in_uniform, depth + 1)?;
                    if matrix::contains_runtime_sized_array(&self.structs, &elem) {
                        return Err(WgslError::at(span, "array element type cannot contain a runtime-sized array"));
                    }
                    let (esize, ealign) = self.size_and_align_for(&elem, in_uniform)?;
                    let raw_stride = checked_round_up(esize, ealign)?;
                    let stride = if in_uniform { checked_round_up(raw_stride, 16)? } else { raw_stride };
                    let len = match args.get(1) {
                        None => None,
                        Some(TemplateArg::Expr(e)) => Some(
                            self.eval_const(e, None)?.as_u32().filter(|&n| n > 0).ok_or_else(|| {
                                WgslError::at(span, "array length must be a positive integer")
                            })?,
                        ),
                        Some(TemplateArg::Type(TypeExpr::Named(c))) => Some(
                            self.consts
                                .get(c)
                                .and_then(|v| v.as_u32())
                                .filter(|&n| n > 0)
                                .ok_or_else(|| {
                                    WgslError::at(span, format!("array length const '{c}' must be a positive integer"))
                                })?,
                        ),
                        Some(_) => return Err(WgslError::at(span, "array length must be a positive integer")),
                    };
                    if let Some(n) = len && stride.checked_mul(n).is_none() {
                        return Err(WgslError::at(span, "array byte size overflowed u32"));
                    }
                    Ok((Type::Array { elem: Box::new(elem), len, stride }, elem_depth + 1))
                }
                "texture_2d" | "texture_multisampled_2d" => Ok((Type::Texture2d(self.resolve_sampled_scalar(name, args, span, depth)?), 0)),
                "texture_3d" => Ok((Type::Texture3d(self.resolve_sampled_scalar(name, args, span, depth)?), 0)),
                "texture_2d_array" => Ok((Type::Texture2dArray(self.resolve_sampled_scalar(name, args, span, depth)?), 0)),
                "texture_cube" | "texture_cube_array" => Ok((Type::TextureCube(self.resolve_sampled_scalar(name, args, span, depth)?), 0)),
                "texture_storage_2d" | "texture_storage_2d_array" | "texture_storage_3d" => {
                    io::resolve_storage_texture(name, args, span)
                }
                "binding_array" => io::resolve_binding_array(self, args, span, depth),
                "ptr" => matrix::resolve_ptr_type(self, args, span, depth),
                _ => Err(WgslError::at(span, format!("unknown template type '{name}'"))),
            },
        }
    }

    fn resolve_scalar_arg(&self, name: &str, args: &[TemplateArg], span: Span, depth: usize) -> Result<Scalar, WgslError> {
        if args.len() != 1 {
            return Err(WgslError::at(span, format!("{name}<> expects 1 template argument, got {}", args.len())));
        }
        let TemplateArg::Type(te) = &args[0] else {
            return Err(WgslError::at(span, "expected scalar type argument"));
        };
        match self.resolve_type_at_depth(te, span, false, depth + 1)?.0 {
            Type::Scalar(s) => Ok(s),
            other => Err(WgslError::at(span, format!("expected scalar type, found {other:?}"))),
        }
    }

    fn resolve_sampled_scalar(&self, name: &str, args: &[TemplateArg], span: Span, depth: usize) -> Result<Scalar, WgslError> {
        match self.resolve_scalar_arg(name, args, span, depth)? {
            s @ (Scalar::F32 | Scalar::I32 | Scalar::U32) => Ok(s),
            s => Err(WgslError::at(span, format!("{name}<> requires f32, i32, or u32, got {s:?}"))),
        }
    }
}

pub(crate) fn parse_mat_dims(name: &str) -> Option<(u8, u8)> {
    let b = name.as_bytes();
    if b.len() == 6
        && &b[..3] == b"mat"
        && b[4] == b'x'
        && matches!(b[3], b'2'..=b'4')
        && matches!(b[5], b'2'..=b'4')
    {
        Some((b[3] - b'0', b[5] - b'0'))
    } else {
        None
    }
}

pub(crate) fn parse_mat_alias(name: &str) -> Option<(u8, u8, Scalar)> {
    let (base, scalar) = if let Some(s) = name.strip_suffix('f') {
        (s, Scalar::F32)
    } else if let Some(s) = name.strip_suffix('h') {
        (s, Scalar::F16)
    } else {
        return None;
    };
    let (c, r) = parse_mat_dims(base)?;
    Some((c, r, scalar))
}
