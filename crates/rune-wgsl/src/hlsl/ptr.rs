//! HLSL SM 5.1 pointer parameter/binding lowering, identifier escaping, aliased I/O struct
//! classification, and per-class occupied register tracking.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::bindings::Reachability;
use super::helpers::{entry_stage, hlsl_type_from_resolved};
use super::storage::{IndexCache, RawStoragePlace, raw_load_expr, raw_store_stmt, unwrap_addr_of};
use super::{HlslOptions, HlslWriter, Indent, IoKind};
use crate::{WgslError, WgslStage};
use crate::ast::{AccessMode, AddressSpace, BinOp, Expr, Literal, TemplateArg, TypeExpr, UnOp};
use crate::check::{ConstValue, GlobalBindingInfo, Scalar, Type, ValidatedModule};

const CLASS_CBV: u8 = 1 << 0;
const CLASS_SRV: u8 = 1 << 1;
const CLASS_UAV: u8 = 1 << 2;
const CLASS_SMP: u8 = 1 << 3;
const CLASS_ALL: u8 = 0x0f;

#[derive(Clone, Copy)]
pub(super) enum RegisterClass {
    Cbv,
    Srv,
    Uav,
    Sampler,
}

impl RegisterClass {
    const fn bit(self) -> u8 {
        match self {
            Self::Cbv => CLASS_CBV,
            Self::Srv => CLASS_SRV,
            Self::Uav => CLASS_UAV,
            Self::Sampler => CLASS_SMP,
        }
    }
}

pub(super) fn global_register_class(g: &GlobalBindingInfo) -> Option<RegisterClass> {
    if matches!(g.space, AddressSpace::Immediate | AddressSpace::Private | AddressSpace::Workgroup)
    {
        return None;
    }
    match &g.ty {
        Type::Sampler | Type::SamplerComparison => Some(RegisterClass::Sampler),
        Type::Texture2d(_)
        | Type::Texture3d(_)
        | Type::Texture2dArray(_)
        | Type::TextureCube(_)
        | Type::TextureDepth2d => Some(RegisterClass::Srv),
        Type::TextureStorage2d { .. } => Some(RegisterClass::Uav),
        _ if g.space == AddressSpace::Uniform => Some(RegisterClass::Cbv),
        _ if g.space == AddressSpace::Storage => Some(if g.access != Some(AccessMode::ReadWrite) {
            RegisterClass::Srv
        } else {
            RegisterClass::Uav
        }),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct OccupiedRegisters {
    pub(super) cbv: HashSet<(u32, u32)>,
    pub(super) srv: HashSet<(u32, u32)>,
    pub(super) uav: HashSet<(u32, u32)>,
    pub(super) smp: HashSet<(u32, u32)>,
}

impl OccupiedRegisters {
    pub(super) fn from_options(
        globals: &[GlobalBindingInfo],
        opts: &HlslOptions,
        reachable: &Reachability,
    ) -> Self {
        let mut occ = Self::default();
        for &sr in opts.sampler_index_buffers.values() {
            occ.srv.insert(sr);
        }
        let mut by_binding: HashMap<(u32, u32), u8> = HashMap::new();
        let mut declared: HashSet<(u32, u32)> = HashSet::new();
        for g in globals {
            if let (Some(group), Some(binding)) = (g.group, g.binding) {
                declared.insert((group, binding));
                if reachable.includes_global(&g.name) {
                    let bits = global_register_class(g).map_or(CLASS_ALL, RegisterClass::bit);
                    *by_binding.entry((group, binding)).or_insert(0) |= bits;
                }
            }
        }
        for (&gb, &sr) in &opts.resource_map {
            let (mask, is_declared) = match by_binding.get(&gb) {
                Some(&mask) => (mask, true),
                None if declared.contains(&gb) => continue,
                None => (CLASS_ALL, false),
            };
            if mask & CLASS_CBV != 0 {
                occ.cbv.insert(sr);
            }
            if mask & CLASS_SRV != 0 {
                occ.srv.insert(sr);
            }
            if mask & CLASS_UAV != 0 {
                occ.uav.insert(sr);
            }
            if mask & CLASS_SMP != 0
                && (!is_declared || !opts.sampler_index_buffers.contains_key(&gb.0))
            {
                occ.smp.insert(sr);
            }
        }
        occ
    }
}

pub(super) fn hlsl_ident(name: &str) -> String {
    match name {
        "in" | "out" | "inout" | "sample" | "linear" | "centroid" | "point" | "line" | "half"
        | "matrix" | "vector" | "register" | "stateblock" | "pass" | "technique" | "string"
        | "dword" | "min16float" | "cbuffer" | "tbuffer" | "groupshared" | "nointerpolation"
        | "noperspective" | "precise" | "shared" | "static" | "uniform" | "volatile"
        | "row_major" | "column_major" | "packoffset" | "globallycoherent" | "snorm" | "unorm"
        | "double" | "texture" | "triangle" | "triangleadj" | "lineadj" | "compile" | "export"
        | "extern" | "fxgroup" | "inline" | "namespace" | "typedef" | "unsigned" | "class"
        | "operator" | "min16int" | "min16uint" | "min12int" | "min10float" | "float" | "int"
        | "uint" | "void" | "bool2" | "bool3" | "bool4" | "int2" | "int3" | "int4" | "uint2"
        | "uint3" | "uint4" | "float2" | "float3" | "float4" | "half2" | "half3" | "half4"
        | "float2x2" | "float2x3" | "float2x4" | "float3x2" | "float3x3" | "float3x4"
        | "float4x2" | "float4x3" | "float4x4" | "half2x2" | "half2x3" | "half2x4" | "half3x2"
        | "half3x3" | "half3x4" | "half4x2" | "half4x3" | "half4x4" | "signed" | "short"
        | "long" | "char" | "auto" | "enum" | "union" | "template" | "typename" | "new"
        | "delete" | "this" | "private" | "public" | "protected" | "virtual" | "explicit"
        | "friend" | "mutable" | "try" | "catch" | "throw" | "goto" | "sizeof" | "asm"
        | "asm_fragment" | "Buffer" | "Texture1D" | "Texture2D" | "Texture2DMS"
        | "Texture2DArray" | "Texture3D" | "TextureCube" | "TextureCubeArray" | "RWTexture2D"
        | "ByteAddressBuffer" | "RWByteAddressBuffer" | "StructuredBuffer"
        | "RWStructuredBuffer" | "SamplerState" | "SamplerComparisonState" => {
            format!("_r_{name}")
        }
        _ => name.to_owned(),
    }
}

pub(super) fn resolve_io_struct_name<'a>(
    module: &'a ValidatedModule,
    ty: &'a TypeExpr,
) -> Option<&'a str> {
    let TypeExpr::Named(name) = ty else { return None };
    if module.structs().contains_key(name) {
        return Some(name.as_str());
    }
    match module.aliases.get(name) {
        Some(Type::Struct(sn)) if module.structs().contains_key(sn) => Some(sn.as_str()),
        _ => None,
    }
}

/// Classifies structs used as shader stage I/O across the active entry point(s), resolving
/// `module.aliases` so aliased entry-point parameters and returns receive the right semantics.
pub(super) fn collect_io_struct_kinds(
    module: &ValidatedModule,
    entry_point: Option<&str>,
) -> HashMap<String, IoKind> {
    let mut kinds = HashMap::new();
    for f in &module.ast.functions {
        if entry_point.is_some_and(|n| n != f.name) {
            continue;
        }
        let Some(st) = entry_stage(&f.attrs) else { continue };
        for p in &f.params {
            if let Some(sn) = resolve_io_struct_name(module, &p.ty) {
                let kind = match st {
                    WgslStage::Vertex => IoKind::VertexInput,
                    _ => IoKind::InterStage,
                };
                kinds.insert(sn.to_owned(), kind);
            }
        }
        if let Some(sn) = f.return_ty.as_ref().and_then(|ty| resolve_io_struct_name(module, ty)) {
            let kind = match st {
                WgslStage::Fragment => IoKind::FragmentOutput,
                _ => IoKind::InterStage,
            };
            kinds.insert(sn.to_owned(), kind);
        }
    }
    kinds
}

#[derive(Clone)]
pub(super) enum PtrTarget {
    Lvalue(String),
    RawStorage(RawStoragePlace),
}

pub(super) enum ScopeUndo {
    Local(String, Option<String>),
    Array(String, Option<String>),
    Rename(String, Option<String>),
    Ptr(String, Option<PtrTarget>),
    Const(String, Option<ConstValue>),
}

#[derive(Default)]
pub(super) struct ScopeLog { undo: Vec<ScopeUndo>, depth: usize }

impl ScopeLog {
    pub(super) fn clear(&mut self) { self.undo.clear(); self.depth = 0; }
    pub(super) fn set<V>(&mut self, map: &mut HashMap<String, V>, key: &str, val: Option<V>, wrap: fn(String, Option<V>) -> ScopeUndo) {
        if let Some(v) = val {
            let prev = map.insert(key.to_owned(), v);
            if self.depth > 0 { self.undo.push(wrap(key.to_owned(), prev)); }
        } else if let Some((k, prev)) = map.remove_entry(key) && self.depth > 0 {
            self.undo.push(wrap(k, Some(prev)));
        }
    }
}

fn restore_entry<V>(map: &mut HashMap<String, V>, key: String, prev: Option<V>) { if let Some(v) = prev { map.insert(key, v); } else { map.remove(&key); } }

fn format_resolved_param_type(ty: &Type) -> (String, String, Option<String>) {
    let mut cur = ty;
    let mut dims = String::new();
    while let Type::Array { elem, len: Some(n), .. } = cur {
        write!(dims, "[{n}]").ok();
        cur = elem;
    }
    let base_ty = hlsl_type_from_resolved(cur);
    let elem_ty = dims.split_once(']').map(|(_, rest)| format!("{base_ty}{rest}"));
    (base_ty, dims, elem_ty)
}

impl HlslWriter<'_> {
    pub(super) fn enter_local_scope(&mut self) -> usize { self.scope.depth += 1; self.scope.undo.len() }

    pub(super) fn leave_local_scope(&mut self, mark: usize) {
        self.scope.depth -= 1;
        while self.scope.undo.len() > mark {
            let Some(entry) = self.scope.undo.pop() else { break };
            match entry {
                ScopeUndo::Local(k, v) => restore_entry(&mut self.locals, k, v),
                ScopeUndo::Array(k, v) => restore_entry(&mut self.local_array_elems, k, v),
                ScopeUndo::Rename(k, v) => restore_entry(&mut self.local_renames, k, v),
                ScopeUndo::Ptr(k, v) => restore_entry(&mut self.ptr_lets, k, v),
                ScopeUndo::Const(k, v) => restore_entry(&mut self.local_consts, k, v),
            }
        }
    }

    /// Maps an emitted HLSL struct type name back to its unescaped WGSL struct name, returning
    /// `None` for built-in HLSL types even when a user struct shares the same unescaped name.
    pub(super) fn raw_struct_name<'b>(&self, hlsl_ty: &'b str) -> Option<&'b str> {
        if let Some(stripped) = hlsl_ty.strip_prefix("_r_")
            && self.struct_names.contains(stripped)
            && hlsl_ident(stripped) == hlsl_ty
        {
            return Some(stripped);
        }
        (self.struct_names.contains(hlsl_ty) && hlsl_ident(hlsl_ty) == hlsl_ty).then_some(hlsl_ty)
    }

    /// Unwraps `ptr<space, T[, access]>` (or a `module.aliases` entry targeting one) into
    /// `(qualifier, base_ty, array_dims, array_elem_ty)`.
    ///
    /// Mutable pointers (`read_write`, or `function`/`private`/`workgroup` unless `read`) lower to
    /// `"inout "`; read-only pointers (including `ptr<storage, T>` without an explicit access mode,
    /// which defaults to `read` in WGSL) lower to `""`.
    pub(super) fn resolve_hlsl_ptr_param(
        &self,
        ty: &TypeExpr,
    ) -> Option<(&'static str, String, String, Option<String>)> {
        match ty {
            TypeExpr::Named(name) => {
                let Type::Ptr { space, inner, access } = self.module.aliases.get(name)? else {
                    return None;
                };
                let is_mut = *access == AccessMode::ReadWrite
                    || (matches!(
                        space,
                        AddressSpace::Function | AddressSpace::Private | AddressSpace::Workgroup
                    ) && *access != AccessMode::Read);
                let (base_ty, dims, elem_ty) = format_resolved_param_type(inner);
                Some((if is_mut { "inout " } else { "" }, base_ty, dims, elem_ty))
            }
            TypeExpr::Template { name, args } if name == "ptr" => {
                let Some(TemplateArg::Type(TypeExpr::Named(space))) = args.first() else {
                    return None;
                };
                let Some(TemplateArg::Type(pointee)) = args.get(1) else {
                    return None;
                };
                let access = match args.get(2) {
                    Some(TemplateArg::Type(TypeExpr::Named(a))) => Some(a.as_str()),
                    _ => None,
                };
                let is_mut = match (space.as_str(), access) {
                    (_, Some("read_write")) => true,
                    ("function" | "private" | "workgroup", None) => true,
                    _ => false,
                };
                let (base_ty, dims, elem_ty) =
                    if let Some((b, d, e)) = self.resolve_hlsl_type_array_dims(pointee) {
                        (b, d, Some(e))
                    } else {
                        (self.hlsl_type_expr(pointee), String::new(), None)
                    };
                Some((if is_mut { "inout " } else { "" }, base_ty, dims, elem_ty))
            }
            _ => None,
        }
    }

    pub(super) fn record_emit_error(&self, err: WgslError) {
        let mut slot = self.emit_error.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    }

    fn contains_atomic(&self, ty: &Type) -> bool {
        match ty {
            Type::Atomic(_) => true,
            Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } => self.contains_atomic(elem),
            Type::Struct(sn) => self
                .module
                .struct_layout_for(sn, false)
                .is_some_and(|sl| sl.fields.iter().any(|fl| self.contains_atomic(&fl.ty))),
            _ => false,
        }
    }

    fn is_raw_storage_value_type(&self, ty: &Type) -> bool {
        match ty {
            Type::Scalar(Scalar::U32 | Scalar::I32 | Scalar::F32)
            | Type::Vec(_, Scalar::U32 | Scalar::I32 | Scalar::F32)
            | Type::Mat(_, _, Scalar::F32) => true,
            Type::Struct(sn) => self.module.struct_layout_for(sn, false).is_some_and(|sl| {
                !sl.fields.iter().any(|fl| {
                    matches!(fl.ty, Type::Array { len: None, .. }) || self.contains_atomic(&fl.ty)
                })
            }),
            _ => false,
        }
    }

    /// Emits a pointer subscript expression, hoisting every non-literal index (including plain
    /// variables) into a fresh temporary so later mutations cannot redirect the pointer.
    pub(super) fn emit_ptr_index_captured(&self, index: &Expr) -> String {
        let emitted = self.emit_expr(index);
        if !self.in_function_body || matches!(index, Expr::Lit(Literal::Int(..))) {
            return emitted;
        }
        let ty = if self.infer_hlsl_expr_type(index) == "int" { "int" } else { "uint" };
        let tmp = self.alloc_temp("_ptr_idx");
        if let Some(decls) = self.ptr_idx_pre_decls.borrow_mut().as_mut() {
            decls.push(format!("{ty} {tmp} = ({ty})0;"));
            self.hoisted_stmts.borrow_mut().push(format!("{tmp} = ({ty})({emitted});"));
        } else {
            self.hoisted_stmts
                .borrow_mut()
                .push(format!("const {ty} {tmp} = ({ty})({emitted});"));
        }
        tmp
    }

    fn emit_ptr_place_captured(&self, expr: &Expr) -> String {
        match expr {
            Expr::Index { base, index } => {
                let b = self.emit_ptr_place_captured(base);
                let i = self.emit_ptr_index_captured(index);
                format!("{b}[{i}]")
            }
            Expr::Member { base, field } => {
                format!("{}.{}", self.emit_ptr_place_captured(base), hlsl_ident(field))
            }
            Expr::Unary { op: UnOp::AddrOf | UnOp::Deref, expr: inner } => {
                self.emit_ptr_place_captured(inner)
            }
            _ => self.emit_expr(expr),
        }
    }

    /// Lowers user-function calls with `inout` parameters, performing copy-in / copy-out through
    /// hoisted temporaries whenever an `inout` argument resolves to a raw storage buffer (whose
    /// `.Load()` result is not a writable lvalue in FXC SM 5.1).
    pub(super) fn try_emit_user_inout_call(&self, callee: &str, args: &[Expr]) -> Option<String> {
        if !self.in_function_body {
            return None;
        }
        let decl = self.module.ast.functions.iter().find(|f| f.name == callee)?;
        if decl.params.len() != args.len()
            || !decl
                .params
                .iter()
                .any(|p| self.resolve_hlsl_ptr_param(&p.ty).is_some_and(|(q, ..)| q == "inout "))
        {
            return None;
        }
        let mut emitted_args = Vec::with_capacity(args.len());
        let mut writebacks: Vec<(RawStoragePlace, String)> = Vec::new();
        for (arg, param) in args.iter().zip(&decl.params) {
            let is_inout =
                self.resolve_hlsl_ptr_param(&param.ty).is_some_and(|(q, ..)| q == "inout ");
            if is_inout
                && let Some(place) =
                    self.resolve_raw_storage_place_with(unwrap_addr_of(arg), IndexCache::NonLiteral)
            {
                if self.contains_atomic(&place.ty) {
                    self.record_emit_error(WgslError::msg(format!(
                        "HLSL inout pointer copy-in/copy-out does not support atomic pointees (parameter '{}' of '{}')",
                        param.name, callee
                    )));
                    emitted_args.push("0".to_owned());
                    continue;
                }
                if !place.is_rw || !self.is_raw_storage_value_type(&place.ty) {
                    self.record_emit_error(WgslError::msg(format!(
                        "HLSL: cannot pass raw storage place to mutable pointer parameter '{}' of '{}'",
                        param.name, callee
                    )));
                    emitted_args.push("0".to_owned());
                    continue;
                }
                let tmp = self.alloc_temp("_inout");
                emitted_args.push(tmp.clone());
                writebacks.push((place, tmp));
            } else {
                emitted_args.push(self.emit_expr(arg));
            }
        }
        let fn_name =
            if entry_stage(&decl.attrs).is_some() { decl.name.clone() } else { hlsl_ident(callee) };
        let call = format!("{fn_name}({})", emitted_args.join(", "));
        if writebacks.is_empty() {
            return Some(call);
        }
        {
            let mut hoisted = self.hoisted_stmts.borrow_mut();
            for (place, tmp) in &writebacks {
                let ty = hlsl_type_from_resolved(&place.ty);
                let load = raw_load_expr(&place.buf, &place.off, &place.ty, true);
                hoisted.push(format!("{ty} {tmp} = {load};"));
            }
        }
        let result = match decl.return_ty.as_ref() {
            Some(ret_ty) => {
                let ret_str = self.hlsl_type_expr(ret_ty);
                if ret_str == "void" {
                    self.hoisted_stmts.borrow_mut().push(format!("{call};"));
                    String::new()
                } else {
                    let ret_tmp = self.alloc_temp("_rune_ret");
                    let decl_stmt =
                        if let Some((b, d, _)) = self.resolve_hlsl_type_array_dims(ret_ty) {
                            format!("{b} {ret_tmp}{d} = {call};")
                        } else {
                            format!("{ret_str} {ret_tmp} = {call};")
                        };
                    self.hoisted_stmts.borrow_mut().push(decl_stmt);
                    ret_tmp
                }
            }
            None => {
                self.hoisted_stmts.borrow_mut().push(format!("{call};"));
                String::new()
            }
        };
        let mut hoisted = self.hoisted_stmts.borrow_mut();
        for (place, tmp) in &writebacks {
            hoisted.push(format!("{};", raw_store_stmt(&place.buf, &place.off, &place.ty, tmp)));
        }
        Some(result)
    }

    /// Binds a top-level loop-body pointer `let`, hoisting captured `_ptr_idx_N` declarations into
    /// `pre_decls` (before `do {`) and flushing their assignments at `body_pad` so the pointer
    /// remains in scope inside `continuing`.
    pub(super) fn try_bind_loop_ptr_let(
        &mut self,
        name: &str,
        init: &Expr,
        pre_pad: Indent,
        body_pad: Indent,
        pre_decls: &mut Vec<String>,
    ) -> bool {
        let prev = self.ptr_idx_pre_decls.replace(Some(Vec::new()));
        let bound = self.try_bind_ptr_let(name, init);
        let collected = self.ptr_idx_pre_decls.replace(prev).unwrap_or_default();
        if !bound {
            return false;
        }
        for decl in collected {
            pre_decls.push(format!("{pre_pad}{decl}"));
        }
        self.flush_hoisted(body_pad);
        true
    }

    /// Binds a function-local pointer `let` (`let p = &place;` or `let p = other_ptr;`) to its
    /// resolved HLSL target in `ptr_lets`, hoisting every non-literal subscript into a `const`
    /// temporary at binding time. Returns `true` when handled as a pointer alias.
    pub(super) fn try_bind_ptr_let(&mut self, name: &str, init: &Expr) -> bool {
        let (target, arr_elem, scalar_ty) = match init {
            Expr::Unary { op: UnOp::AddrOf, expr: place } => {
                let target = if let Some(raw) =
                    self.resolve_raw_storage_place_with(place, IndexCache::NonLiteral)
                {
                    PtrTarget::RawStorage(raw)
                } else {
                    PtrTarget::Lvalue(self.emit_ptr_place_captured(place))
                };
                let arr_elem = self.resolve_place_array_elem(place);
                let scalar_ty =
                    if arr_elem.is_none() { Some(self.infer_hlsl_expr_type(place)) } else { None };
                (target, arr_elem, scalar_ty)
            }
            Expr::Ident(src) => {
                let Some(target) = self.ptr_lets.get(src).cloned() else {
                    return false;
                };
                let arr_elem = self.local_array_elems.get(src).cloned();
                let scalar_ty = if arr_elem.is_none() {
                    Some(
                        self.locals
                            .get(src)
                            .cloned()
                            .unwrap_or_else(|| self.infer_hlsl_expr_type(init)),
                    )
                } else {
                    None
                };
                (target, arr_elem, scalar_ty)
            }
            _ => return false,
        };
        if let Some(elem) = arr_elem {
            self.scope.set(&mut self.locals, name, None, ScopeUndo::Local);
            self.scope.set(&mut self.local_array_elems, name, Some(elem), ScopeUndo::Array);
        } else if let Some(ty) = scalar_ty {
            self.scope.set(&mut self.local_array_elems, name, None, ScopeUndo::Array);
            self.scope.set(&mut self.locals, name, Some(ty), ScopeUndo::Local);
        }
        self.scope.set(&mut self.local_renames, name, None, ScopeUndo::Rename);
        self.scope.set(&mut self.local_consts, name, None, ScopeUndo::Const);
        self.scope.set(&mut self.ptr_lets, name, Some(target), ScopeUndo::Ptr);
        true
    }

    fn resolve_place_array_elem(&self, place: &Expr) -> Option<String> {
        match place {
            Expr::Unary { op: UnOp::AddrOf | UnOp::Deref, expr } => {
                self.resolve_place_array_elem(expr)
            }
            Expr::Ident(n) => {
                if let Some(elem) = self.local_array_elems.get(n) {
                    return Some(elem.clone());
                }
                if !self.locals.contains_key(n) {
                    if let Some(elem) = self.global_array_elems.get(n) {
                        return Some(elem.clone());
                    }
                    if let Some(g) = self.module.globals().iter().find(|g| g.name == *n)
                        && let Type::Array { elem, .. } = &g.ty
                    {
                        return Some(hlsl_type_from_resolved(elem));
                    }
                }
                None
            }
            Expr::Member { base, field } => {
                let base_ty = self.infer_hlsl_expr_type(base);
                let raw = self.raw_struct_name(&base_ty)?;
                let fl = self.module.struct_layout(raw)?.fields.iter().find(|f| f.name == *field)?;
                match &fl.ty {
                    Type::Array { elem, .. } => Some(hlsl_type_from_resolved(elem)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn lookup_scoped_const(&self, name: &str) -> Option<ConstValue> {
        if let Some(&v) = self.local_consts.get(name) {
            return Some(v);
        }
        if self.locals.contains_key(name)
            || self.local_array_elems.contains_key(name)
            || self.ptr_lets.contains_key(name)
        {
            return None;
        }
        self.module.const_value(name)
    }

    pub(super) fn eval_const_u32_scoped(&self, expr: &Expr) -> Option<u32> {
        self.eval_const_scoped(expr, None)?.as_u32()
    }

    pub(super) fn eval_const_scoped(&self, expr: &Expr, hint: Option<&TypeExpr>) -> Option<ConstValue> {
        let val = self.eval_const_at(expr, 0)?;
        Some(apply_const_hint(val, hint))
    }

    fn eval_const_at(&self, expr: &Expr, depth: u32) -> Option<ConstValue> {
        const MAX_CONST_EVAL_DEPTH: u32 = 256;
        if depth > MAX_CONST_EVAL_DEPTH {
            return None;
        }
        match expr {
            Expr::Lit(Literal::Bool(b)) => Some(ConstValue::Bool(*b)),
            Expr::Lit(Literal::Int(v, Some('u'))) => Some(ConstValue::U32(*v as u32)),
            Expr::Lit(Literal::Int(v, Some('i'))) => Some(ConstValue::I32(*v as i32)),
            Expr::Lit(Literal::Int(v, _)) => Some(ConstValue::AbstractInt(*v)),
            Expr::Lit(Literal::Float(v, Some('f' | 'h'))) => Some(ConstValue::F32(*v as f32)),
            Expr::Lit(Literal::Float(v, _)) => Some(ConstValue::AbstractFloat(*v)),
            Expr::Ident(name) => self.lookup_scoped_const(name),
            Expr::Unary { op, expr } => eval_local_unary(*op, self.eval_const_at(expr, depth + 1)?),
            Expr::Binary { op, left, right } => {
                let l = self.eval_const_at(left, depth + 1)?;
                let r = self.eval_const_at(right, depth + 1)?;
                eval_local_bin(*op, l, r)
            }
            Expr::Call { callee, template_args, args } if template_args.is_empty() && args.is_empty() => {
                match callee.as_str() {
                    "u32" => Some(ConstValue::U32(0)),
                    "i32" => Some(ConstValue::I32(0)),
                    "f32" | "f16" => Some(ConstValue::F32(0.0)),
                    "bool" => Some(ConstValue::Bool(false)),
                    _ => None,
                }
            }
            Expr::Call { callee, template_args, args } if template_args.is_empty() && args.len() == 1 => {
                if !matches!(callee.as_str(), "u32" | "i32" | "f32" | "f16" | "bool") {
                    return None;
                }
                eval_local_scalar_cast(callee, self.eval_const_at(&args[0], depth + 1)?)
            }
            _ => None,
        }
    }
}

fn apply_const_hint(val: ConstValue, hint: Option<&TypeExpr>) -> ConstValue {
    match hint {
        Some(TypeExpr::Named(n)) if n == "u32" => val.as_u32().map_or(val, ConstValue::U32),
        Some(TypeExpr::Named(n)) if n == "i32" => val.as_i32().map_or(val, ConstValue::I32),
        Some(TypeExpr::Named(n)) if matches!(n.as_str(), "f32" | "f16") => {
            val.as_f32().map_or(val, ConstValue::F32)
        }
        _ => val,
    }
}

fn eval_local_scalar_cast(callee: &str, v: ConstValue) -> Option<ConstValue> {
    Some(match callee {
        "u32" => ConstValue::U32(match v {
            ConstValue::U32(x) => x,
            ConstValue::I32(x) => x as u32,
            ConstValue::AbstractInt(x) => u32::try_from(x).ok()?,
            ConstValue::F32(x) if x.is_finite() => x as u32,
            ConstValue::AbstractFloat(x) if x.is_finite() => x as u32,
            ConstValue::Bool(b) => u32::from(b),
            _ => return None,
        }),
        "i32" => ConstValue::I32(match v {
            ConstValue::I32(x) => x,
            ConstValue::U32(x) => x as i32,
            ConstValue::AbstractInt(x) => i32::try_from(x).ok()?,
            ConstValue::F32(x) if x.is_finite() => x as i32,
            ConstValue::AbstractFloat(x) if x.is_finite() => x as i32,
            ConstValue::Bool(b) => i32::from(b),
            _ => return None,
        }),
        "f32" | "f16" => ConstValue::F32(match v {
            ConstValue::F32(x) => x,
            ConstValue::AbstractFloat(x) => x as f32,
            ConstValue::AbstractInt(x) => x as f32,
            ConstValue::I32(x) => x as f32,
            ConstValue::U32(x) => x as f32,
            ConstValue::Bool(b) => if b { 1.0 } else { 0.0 },
        }),
        "bool" => ConstValue::Bool(match v {
            ConstValue::Bool(b) => b,
            ConstValue::U32(x) => x != 0,
            ConstValue::I32(x) => x != 0,
            ConstValue::F32(x) => x != 0.0,
            ConstValue::AbstractInt(x) => x != 0,
            ConstValue::AbstractFloat(x) => x != 0.0,
        }),
        _ => return None,
    })
}

fn eval_local_unary(op: UnOp, v: ConstValue) -> Option<ConstValue> {
    match (op, v) {
        (UnOp::Neg, ConstValue::F32(x)) => Some(ConstValue::F32(-x)),
        (UnOp::Neg, ConstValue::AbstractFloat(x)) => Some(ConstValue::AbstractFloat(-x)),
        (UnOp::Neg, ConstValue::I32(x)) => x.checked_neg().map(ConstValue::I32),
        (UnOp::Neg, ConstValue::AbstractInt(x)) => x.checked_neg().map(ConstValue::AbstractInt),
        (UnOp::Not, ConstValue::Bool(b)) => Some(ConstValue::Bool(!b)),
        (UnOp::BitNot, ConstValue::U32(x)) => Some(ConstValue::U32(!x)),
        (UnOp::BitNot, ConstValue::I32(x)) => Some(ConstValue::I32(!x)),
        (UnOp::BitNot, ConstValue::AbstractInt(x)) => Some(ConstValue::AbstractInt(!x)),
        _ => None,
    }
}

fn eval_local_bin(op: BinOp, l: ConstValue, r: ConstValue) -> Option<ConstValue> {
    if matches!(l, ConstValue::Bool(_)) || matches!(r, ConstValue::Bool(_)) {
        let (ConstValue::Bool(a), ConstValue::Bool(b)) = (l, r) else { return None };
        return Some(ConstValue::Bool(match op {
            BinOp::LogAnd | BinOp::BitAnd => a && b,
            BinOp::LogOr | BinOp::BitOr => a || b,
            BinOp::Eq => a == b,
            BinOp::Ne => a != b,
            _ => return None,
        }));
    }
    if matches!(l, ConstValue::F32(_) | ConstValue::AbstractFloat(_))
        || matches!(r, ConstValue::F32(_) | ConstValue::AbstractFloat(_))
    {
        let to_f64 = |v| match v {
            ConstValue::F32(x) => Some(f64::from(x)),
            ConstValue::AbstractFloat(x) => Some(x),
            ConstValue::AbstractInt(x) => Some(x as f64),
            _ => None,
        };
        let (a, b) = (to_f64(l)?, to_f64(r)?);
        let out = match op {
            BinOp::Add => a + b,
            BinOp::Sub => a - b,
            BinOp::Mul => a * b,
            BinOp::Div => a / b,
            BinOp::Mod => a % b,
            _ => return None,
        };
        return Some(if matches!(l, ConstValue::F32(_)) || matches!(r, ConstValue::F32(_)) {
            ConstValue::F32(out as f32)
        } else {
            ConstValue::AbstractFloat(out)
        });
    }
    let to_i64 = |v| match v {
        ConstValue::U32(x) => Some(i64::from(x)),
        ConstValue::I32(x) => Some(i64::from(x)),
        ConstValue::AbstractInt(x) => Some(x),
        _ => None,
    };
    let (a, b) = (to_i64(l)?, to_i64(r)?);
    let is_shift = matches!(op, BinOp::Shl | BinOp::Shr);
    if !is_shift
        && matches!(
            (l, r),
            (ConstValue::U32(_), ConstValue::I32(_)) | (ConstValue::I32(_), ConstValue::U32(_))
        )
    {
        return None;
    }
    if is_shift && matches!(r, ConstValue::I32(_)) {
        return None;
    }
    let is_u32 = matches!(l, ConstValue::U32(_)) || (!is_shift && matches!(r, ConstValue::U32(_)));
    let is_i32 = !is_u32
        && (matches!(l, ConstValue::I32(_)) || (!is_shift && matches!(r, ConstValue::I32(_))));
    let max_shift: u32 = if is_u32 || is_i32 { 32 } else { 64 };
    let out = match op {
        BinOp::Add => a.checked_add(b)?,
        BinOp::Sub => a.checked_sub(b)?,
        BinOp::Mul => a.checked_mul(b)?,
        BinOp::Div => a.checked_div(b)?,
        BinOp::Mod if is_i32 && a == i64::from(i32::MIN) && b == -1 => return None,
        BinOp::Mod => a.checked_rem(b)?,
        BinOp::Shl => {
            let s = u32::try_from(b).ok().filter(|&s| s < max_shift)?;
            a.checked_shl(s).filter(|&v| v.checked_shr(s) == Some(a))?
        }
        BinOp::Shr => a.checked_shr(u32::try_from(b).ok().filter(|&s| s < max_shift)?)?,
        BinOp::BitAnd => a & b,
        BinOp::BitOr => a | b,
        BinOp::BitXor => a ^ b,
        _ => return None,
    };
    if is_u32 {
        u32::try_from(out).ok().map(ConstValue::U32)
    } else if is_i32 {
        i32::try_from(out).ok().map(ConstValue::I32)
    } else {
        Some(ConstValue::AbstractInt(out))
    }
}
