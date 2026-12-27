//! HLSL SM 5.1 lowering for WGSL `var<storage>` buffers mapped to DX12 raw
//! `ByteAddressBuffer` / `RWByteAddressBuffer` views.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::{HlslWriter, Indent};
use super::helpers::{
    assign_to_bin_op, collect_hlsl_buffer_structs, hlsl_ident, hlsl_type_from_resolved,
    is_abstract_literal,
};
use super::ptr::PtrTarget;
use crate::WgslError;
use crate::ast::{AccessMode, AssignOp, Expr, UnOp};
use crate::check::{Scalar, Type, ValidatedModule};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexCache {
    None,
    NonTrivial,
    NonLiteral,
}

#[derive(Clone)]
pub(super) struct RawStoragePlace {
    pub(super) buf: String,
    pub(super) is_rw: bool,
    pub(super) off: String,
    pub(super) ty: Type,
}

/// Strips leading address-of (`&`) operators from a place expression.
pub(super) fn unwrap_addr_of(mut expr: &Expr) -> &Expr {
    while let Expr::Unary { op: UnOp::AddrOf, expr: inner } = expr {
        expr = inner;
    }
    expr
}

pub(super) fn raw_load_expr(buf_expr: &str, off_expr: &str, ty: &Type, is_rw: bool) -> String {
    match ty {
        Type::Scalar(Scalar::U32) | Type::Atomic(Scalar::U32) => {
            format!("{buf_expr}.Load({off_expr})")
        }
        Type::Scalar(Scalar::I32) | Type::Atomic(Scalar::I32) => {
            format!("asint({buf_expr}.Load({off_expr}))")
        }
        Type::Scalar(Scalar::F32) => format!("asfloat({buf_expr}.Load({off_expr}))"),
        Type::Vec(n, Scalar::U32) => format!("{buf_expr}.Load{n}({off_expr})"),
        Type::Vec(n, Scalar::I32) => format!("asint({buf_expr}.Load{n}({off_expr}))"),
        Type::Vec(n, Scalar::F32) => format!("asfloat({buf_expr}.Load{n}({off_expr}))"),
        Type::Mat(c, r, Scalar::F32) => {
            let col_stride = if *r == 2 { 8u32 } else { 16u32 };
            let cols: Vec<String> = (0..*c)
                .map(|i| {
                    format!(
                        "asfloat({buf_expr}.Load{r}(({off_expr}) + {}u))",
                        u32::from(i) * col_stride
                    )
                })
                .collect();
            format!("float{c}x{r}({})", cols.join(", "))
        }
        Type::Struct(sn) => {
            let tag = if is_rw { "rw" } else { "ro" };
            format!("_rune_load_{tag}_{sn}({buf_expr}, {off_expr})")
        }
        _ => format!("{buf_expr}.Load({off_expr})"),
    }
}

pub(super) fn raw_store_stmt(buf_expr: &str, off_expr: &str, ty: &Type, val: &str) -> String {
    match ty {
        Type::Scalar(Scalar::U32) | Type::Atomic(Scalar::U32) => {
            format!("{buf_expr}.Store({off_expr}, (uint)({val}))")
        }
        Type::Scalar(Scalar::I32 | Scalar::F32) | Type::Atomic(Scalar::I32) => {
            format!("{buf_expr}.Store({off_expr}, asuint({val}))")
        }
        Type::Vec(n, Scalar::U32) => format!("{buf_expr}.Store{n}({off_expr}, {val})"),
        Type::Vec(n, Scalar::I32 | Scalar::F32) => {
            format!("{buf_expr}.Store{n}({off_expr}, asuint({val}))")
        }
        Type::Mat(c, r, Scalar::F32) => {
            format!("_rune_store_mat{c}x{r}({buf_expr}, {off_expr}, {val})")
        }
        Type::Struct(sn) => format!("_rune_store_{sn}({buf_expr}, {off_expr}, {val})"),
        _ => format!("{buf_expr}.Store({off_expr}, asuint({val}))"),
    }
}

const MAX_RAW_STORAGE_ARRAY_DEPTH: usize = 16;
const MAX_RAW_STORAGE_TYPE_DEPTH: usize = 64;
const RAW_ARRAY_DEPTH_ERR: &str = "HLSL: storage struct array nesting exceeds maximum depth (16)";
/// SM 5.1 `ByteAddressBuffer` / `RWByteAddressBuffer` only provides 32-bit aligned loads/stores
/// (and FXC treats legacy `half` as `float`), so `f16` storage blocks cannot be lowered race-free
/// or with native 16-bit packing (matching SPIR-V 1.3's `F16_BLOCK_ERR`).
const F16_STORAGE_ERR: &str = "HLSL: f16 in storage buffers is not supported in SM 5.1";
const RAW_TYPE_DEPTH_ERR: &str = "HLSL: packed f16 or overly nested struct in raw storage buffer";
const RAW_TYPE_CYCLE_ERR: &str = "HLSL: cyclic struct type in raw storage buffer";

#[derive(Clone, Copy)]
enum Visit {
    Visiting,
    Done(usize),
}

fn raw_array_stride(stride: u32) -> u32 {
    stride.max(1)
}

fn check_raw_storage_type<'m>(
    ty: &'m Type,
    module: &'m ValidatedModule,
    depth: usize,
    visits: &mut HashMap<&'m str, Visit>,
) -> Result<usize, &'static str> {
    if depth > MAX_RAW_STORAGE_TYPE_DEPTH {
        return Err(RAW_TYPE_DEPTH_ERR);
    }
    match ty {
        Type::Scalar(Scalar::F16)
        | Type::Vec(_, Scalar::F16)
        | Type::Mat(_, _, Scalar::F16)
        | Type::Atomic(Scalar::F16) => Err(F16_STORAGE_ERR),
        Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } => {
            Ok(check_raw_storage_type(elem, module, depth + 1, visits)?.saturating_add(1))
        }
        Type::Struct(sn) => {
            let name = sn.as_str();
            match visits.get(name).copied() {
                Some(Visit::Visiting) => return Err(RAW_TYPE_CYCLE_ERR),
                Some(Visit::Done(height)) => {
                    return if depth.saturating_add(height) > MAX_RAW_STORAGE_TYPE_DEPTH {
                        Err(RAW_TYPE_DEPTH_ERR)
                    } else {
                        Ok(height)
                    };
                }
                None => {}
            }
            visits.insert(name, Visit::Visiting);
            let mut max_child = 0usize;
            if let Some(sl) = module.struct_layout_for(sn, false) {
                for fl in &sl.fields {
                    max_child =
                        max_child.max(check_raw_storage_type(&fl.ty, module, depth + 1, visits)?);
                }
            }
            let height = max_child.saturating_add(1);
            visits.insert(name, Visit::Done(height));
            Ok(height)
        }
        _ => Ok(0),
    }
}

/// Collects the bitmask of `matCxR<f32>` types reachable inside a raw storage buffer type,
/// deduplicating visited structs in `visited` so struct DAGs are traversed in linear time.
pub(super) fn collect_raw_storage_mats<'a>(
    ty: &'a Type,
    module: &'a ValidatedModule,
    visited: &mut HashSet<&'a str>,
    out: &mut u16,
) {
    let mut stack = vec![ty];
    while let Some(cur) = stack.pop() {
        match cur {
            Type::Mat(c, r, Scalar::F32) => {
                debug_assert!((2..=4).contains(c) && (2..=4).contains(r));
                if (2..=4).contains(c) && (2..=4).contains(r) {
                    *out |= 1u16 << ((*c - 2) * 3 + (*r - 2));
                }
            }
            Type::Array { elem, .. } => stack.push(elem),
            Type::Struct(name) => {
                if visited.insert(name.as_str())
                    && let Some(sl) = module.struct_layout(name)
                {
                    stack.extend(sl.fields.iter().map(|f| &f.ty));
                }
            }
            _ => {}
        }
    }
}

/// Returns whether `ty` contains any `atomic<T>` field/element, memoizing per struct name in
/// `cache` so struct DAGs are traversed in linear time.
pub(super) fn type_contains_atomic<'a>(
    module: &'a ValidatedModule,
    mut ty: &Type,
    cache: &mut HashMap<&'a str, bool>,
) -> bool {
    loop {
        match ty {
            Type::Atomic(_) => return true,
            Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } => ty = elem,
            Type::Struct(sn) => return struct_contains_atomic(module, sn, cache),
            _ => return false,
        }
    }
}

fn struct_contains_atomic<'a>(
    module: &'a ValidatedModule,
    root: &str,
    cache: &mut HashMap<&'a str, bool>,
) -> bool {
    if let Some(&has) = cache.get(root) {
        return has;
    }
    let Some((root_key, root_sl)) = module.structs().get_key_value(root) else {
        return false;
    };
    let mut stack = vec![(root_key.as_str(), root_sl.fields.as_slice(), 0usize, false)];
    let mut visiting = HashSet::from([root_key.as_str()]);
    while let Some((name, fields, idx, has_atomic)) = stack.pop() {
        if has_atomic || idx >= fields.len() {
            visiting.remove(name);
            cache.insert(name, has_atomic);
            if let Some(parent) = stack.last_mut() {
                parent.3 |= has_atomic;
            }
            continue;
        }
        let mut cur = &fields[idx].ty;
        let resolved = loop {
            match cur {
                Type::Atomic(_) => break Some(true),
                Type::Array { elem, .. } | Type::Ptr { inner: elem, .. } => cur = elem,
                Type::Struct(sn) => {
                    if let Some(&has) = cache.get(sn.as_str()) {
                        break Some(has);
                    }
                    if visiting.contains(sn.as_str()) {
                        break Some(false);
                    }
                    let Some((child_key, child_sl)) = module.structs().get_key_value(sn.as_str())
                    else {
                        break Some(false);
                    };
                    stack.push((name, fields, idx + 1, false));
                    visiting.insert(child_key.as_str());
                    stack.push((child_key.as_str(), child_sl.fields.as_slice(), 0, false));
                    break None;
                }
                _ => break Some(false),
            }
        };
        if let Some(has) = resolved {
            stack.push((name, fields, idx + 1, has));
        }
    }
    cache.get(root_key.as_str()).copied().unwrap_or(false)
}

fn emit_raw_storage_field_load(
    out: &mut String,
    dst: &str,
    off: &str,
    ty: &Type,
    is_buf: bool,
    is_rw: bool,
    depth: usize,
) -> bool {
    let pad = Indent(depth + 1);
    if depth > 0 && is_buf && let Type::Mat(c, 2, Scalar::F32) = *ty {
        for k in 0..c {
            writeln!(out, "{pad}{dst}.col{k} = asfloat(_b.Load2({off} + {}u));", u32::from(k) * 8)
                .ok();
        }
        return true;
    }
    if let Type::Array { elem, len: Some(n), stride } = ty {
        if depth >= MAX_RAW_STORAGE_ARRAY_DEPTH {
            return false;
        }
        let st = raw_array_stride(*stride);
        let iv = format!("_i{depth}");
        let eoff = format!("({off} + {iv} * {st}u)");
        let edst = format!("{dst}[{iv}]");
        writeln!(out, "{pad}for (uint {iv} = 0u; {iv} < {n}u; {iv}++) {{").ok();
        let ok = emit_raw_storage_field_load(out, &edst, &eoff, elem, is_buf, is_rw, depth + 1);
        writeln!(out, "{pad}}}").ok();
        return ok;
    }
    let load = raw_load_expr("_b", off, ty, is_rw);
    writeln!(out, "{pad}{dst} = {load};").ok();
    true
}

fn emit_raw_storage_field_store(
    out: &mut String,
    src: &str,
    off: &str,
    ty: &Type,
    is_buf: bool,
    depth: usize,
) -> bool {
    let pad = Indent(depth + 1);
    if depth > 0 && is_buf && let Type::Mat(c, 2, Scalar::F32) = *ty {
        for k in 0..c {
            writeln!(
                out,
                "{pad}_b.Store2({off} + {}u, asuint({src}.col{k}));",
                u32::from(k) * 8
            )
            .ok();
        }
        return true;
    }
    if let Type::Array { elem, len: Some(n), stride } = ty {
        if depth >= MAX_RAW_STORAGE_ARRAY_DEPTH {
            return false;
        }
        let step = raw_array_stride(*stride);
        let iv = format!("_i{depth}");
        let eoff = format!("({off} + {iv} * {step}u)");
        let esrc = format!("{src}[{iv}]");
        writeln!(out, "{pad}for (uint {iv} = 0u; {iv} < {n}u; {iv}++) {{").ok();
        let ok = emit_raw_storage_field_store(out, &esrc, &eoff, elem, is_buf, depth + 1);
        writeln!(out, "{pad}}}").ok();
        return ok;
    }
    let st = raw_store_stmt("_b", off, ty, src);
    writeln!(out, "{pad}{st};").ok();
    true
}

impl<'a> HlslWriter<'a> {
    fn reject_f16_storage(&self, ty: &Type) -> bool {
        let mut visits = HashMap::new();
        if let Err(msg) = check_raw_storage_type(ty, self.module, 0, &mut visits) {
            self.record_emit_error(WgslError::msg(msg));
            return true;
        }
        false
    }

    pub(super) fn write_raw_storage_struct_helpers(&mut self) {
        for ty in self.raw_storage.values() {
            if self.reject_f16_storage(ty) {
                return;
            }
        }
        let mut needed = HashSet::new();
        for ty in self.raw_storage.values() {
            collect_hlsl_buffer_structs(ty, self.module, &mut needed);
        }
        if needed.is_empty() {
            return;
        }
        for s in &self.module.ast.structs {
            if !needed.contains(&s.name) {
                continue;
            }
            let Some(sl) = self.module.struct_layout_for(&s.name, false) else { continue };
            if sl.fields.iter().any(|fl| matches!(fl.ty, Type::Array { len: None, .. })) {
                continue;
            }
            let sid = hlsl_ident(&s.name);
            let is_buf = self.buffer_structs.contains(&s.name);
            for (tag, buf_ty, is_rw) in
                [("ro", "ByteAddressBuffer", false), ("rw", "RWByteAddressBuffer", true)]
            {
                writeln!(
                    self.out,
                    "{sid} _rune_load_{tag}_{}({buf_ty} _b, uint _off) {{",
                    s.name
                )
                .ok();
                writeln!(self.out, "    {sid} _r = ({sid})0;").ok();
                for fl in &sl.fields {
                    let fid = hlsl_ident(&fl.name);
                    if is_buf && let Type::Mat(c, 2, Scalar::F32) = fl.ty {
                        for i in 0..c {
                            writeln!(
                                self.out,
                                "    _r.{fid}_col{i} = asfloat(_b.Load2(_off + {}u));",
                                fl.offset + u32::from(i) * 8
                            )
                            .ok();
                        }
                    } else if !emit_raw_storage_field_load(
                        &mut self.out,
                        &format!("_r.{fid}"),
                        &format!("(_off + {}u)", fl.offset),
                        &fl.ty,
                        is_buf,
                        is_rw,
                        0,
                    ) {
                        self.record_emit_error(WgslError::msg(RAW_ARRAY_DEPTH_ERR));
                        return;
                    }
                }
                self.out.push_str("    return _r;\n}\n");
            }
            writeln!(
                self.out,
                "void _rune_store_{}(RWByteAddressBuffer _b, uint _off, {sid} _v) {{",
                s.name
            )
            .ok();
            for fl in &sl.fields {
                let fid = hlsl_ident(&fl.name);
                if is_buf && let Type::Mat(c, 2, Scalar::F32) = fl.ty {
                    for i in 0..c {
                        writeln!(
                            self.out,
                            "    _b.Store2(_off + {}u, asuint(_v.{fid}_col{i}));",
                            fl.offset + u32::from(i) * 8
                        )
                        .ok();
                    }
                } else if !emit_raw_storage_field_store(
                    &mut self.out,
                    &format!("_v.{fid}"),
                    &format!("(_off + {}u)", fl.offset),
                    &fl.ty,
                    is_buf,
                    0,
                ) {
                    self.record_emit_error(WgslError::msg(RAW_ARRAY_DEPTH_ERR));
                    return;
                }
            }
            self.out.push_str("}\n\n");
        }
    }

    fn is_rw_storage(&self, name: &str) -> bool {
        self.module
            .globals()
            .iter()
            .find(|g| g.name == name)
            .is_some_and(|g| g.access == Some(AccessMode::ReadWrite))
    }

    pub(super) fn has_rw_storage(&self) -> bool {
        self.raw_storage.keys().any(|name| self.is_rw_storage(name))
    }

    fn resolve_raw_storage_place(&self, expr: &Expr) -> Option<RawStoragePlace> {
        self.resolve_raw_storage_place_with(expr, IndexCache::None)
    }

    pub(super) fn resolve_raw_storage_place_with(
        &self,
        expr: &Expr,
        cache: IndexCache,
    ) -> Option<RawStoragePlace> {
        let saved = self.hoisted_stmts.borrow().len();
        let saved_ptrs = self.ptr_idx_pre_decls.borrow().as_ref().map_or(0, Vec::len);
        let res = self.resolve_raw_storage_place_inner(expr, cache);
        if res.is_none() {
            self.hoisted_stmts.borrow_mut().truncate(saved);
            if let Some(decls) = self.ptr_idx_pre_decls.borrow_mut().as_mut() {
                decls.truncate(saved_ptrs);
            }
        }
        res
    }

    fn resolve_raw_storage_place_inner(
        &self,
        expr: &Expr,
        cache: IndexCache,
    ) -> Option<RawStoragePlace> {
        match expr {
            Expr::Unary { op: UnOp::AddrOf | UnOp::Deref, expr: inner } => {
                self.resolve_raw_storage_place_inner(inner, cache)
            }
            Expr::Ident(name) => {
                if let Some(PtrTarget::RawStorage(place)) = self.ptr_lets.get(name) {
                    return Some(place.clone());
                }
                if self.locals.contains_key(name) || self.local_array_elems.contains_key(name) {
                    return None;
                }
                let ty = self.raw_storage.get(name)?;
                Some(RawStoragePlace {
                    buf: hlsl_ident(name),
                    is_rw: self.is_rw_storage(name),
                    off: "0u".to_owned(),
                    ty: ty.clone(),
                })
            }
            Expr::Member { base, field } => {
                let place = self.resolve_raw_storage_place_inner(base, cache)?;
                let Type::Struct(sn) = place.ty else { return None };
                let sl = self.module.struct_layout_for(&sn, false)?;
                let fl = sl.fields.iter().find(|f| f.name == *field)?;
                let off = if place.off == "0u" {
                    format!("{}u", fl.offset)
                } else {
                    format!("({} + {}u)", place.off, fl.offset)
                };
                Some(RawStoragePlace { buf: place.buf, is_rw: place.is_rw, off, ty: fl.ty.clone() })
            }
            Expr::Index { base, index } => {
                let place = self.resolve_raw_storage_place_inner(base, cache)?;
                let (step_stride, elem_ty) = match place.ty {
                    Type::Array { elem, stride, .. } => (raw_array_stride(stride), *elem),
                    Type::Mat(_, r, Scalar::F32) => {
                        (if r == 2 { 8 } else { 16 }, Type::Vec(r, Scalar::F32))
                    }
                    _ => return None,
                };
                let idx = match cache {
                    IndexCache::None => self.emit_expr(index),
                    IndexCache::NonTrivial => self.emit_index_cached(index),
                    IndexCache::NonLiteral => self.emit_ptr_index_captured(index),
                };
                let step = format!("((uint)({idx}) * {step_stride}u)");
                let off =
                    if place.off == "0u" { step } else { format!("({} + {step})", place.off) };
                Some(RawStoragePlace { buf: place.buf, is_rw: place.is_rw, off, ty: elem_ty })
            }
            _ => None,
        }
    }

    /// Resolves `arrayLength(&buf)` or `arrayLength(&buf.tail)` into
    /// `(buffer_ident, is_rw, byte_offset_expr, elem_stride_bytes, static_len)`.
    pub(super) fn resolve_raw_storage_array_info(
        &self,
        expr: &Expr,
    ) -> Option<(String, bool, String, u32, Option<u32>)> {
        let place = self.resolve_raw_storage_place(unwrap_addr_of(expr))?;
        let Type::Array { len, stride, .. } = place.ty else { return None };
        Some((place.buf, place.is_rw, place.off, raw_array_stride(stride), len))
    }

    /// Resolves an `atomic*(&place, ...)` operand backed by a raw storage buffer into
    /// `(buffer_ident, is_rw, byte_offset_expr, atomic_scalar)`.
    pub(super) fn resolve_raw_storage_atomic_place(
        &self,
        expr: &Expr,
    ) -> Option<(String, bool, String, Scalar)> {
        let place = self.resolve_raw_storage_place(unwrap_addr_of(expr))?;
        let Type::Atomic(scalar) = place.ty else { return None };
        Some((place.buf, place.is_rw, place.off, scalar))
    }

    pub(super) fn try_emit_raw_storage_ident_load(&self, name: &str) -> Option<String> {
        if self.locals.contains_key(name) || self.local_array_elems.contains_key(name) {
            return None;
        }
        let ty = self.raw_storage.get(name)?;
        if matches!(ty, Type::Array { .. }) || self.reject_f16_storage(ty) {
            return None;
        }
        Some(raw_load_expr(&hlsl_ident(name), "0u", ty, self.is_rw_storage(name)))
    }

    pub(super) fn try_emit_raw_storage_place_load(&self, expr: &Expr) -> Option<String> {
        let saved = self.hoisted_stmts.borrow().len();
        let place = self.resolve_raw_storage_place(expr)?;
        if matches!(place.ty, Type::Array { .. }) || self.reject_f16_storage(&place.ty) {
            self.hoisted_stmts.borrow_mut().truncate(saved);
            return None;
        }
        Some(raw_load_expr(&place.buf, &place.off, &place.ty, place.is_rw))
    }

    pub(super) fn try_emit_raw_storage_store(
        &self,
        lhs: &Expr,
        op: AssignOp,
        rhs: &Expr,
    ) -> Option<String> {
        let saved_hoisted = self.hoisted_stmts.borrow().len();
        let cache = if op != AssignOp::Assign { IndexCache::NonTrivial } else { IndexCache::None };
        let place = self.resolve_raw_storage_place_with(lhs, cache)?;
        if matches!(place.ty, Type::Array { .. }) || self.reject_f16_storage(&place.ty) {
            self.hoisted_stmts.borrow_mut().truncate(saved_hoisted);
            return None;
        }
        let rhs_s = self.emit_expr(rhs);
        let val = if op == AssignOp::Assign {
            rhs_s
        } else {
            let cur_load = raw_load_expr(&place.buf, &place.off, &place.ty, true);
            let lt = hlsl_type_from_resolved(&place.ty);
            let rt = self.infer_hlsl_expr_type(rhs);
            self.format_binary_op(
                assign_to_bin_op(op),
                &cur_load,
                &lt,
                false,
                &rhs_s,
                &rt,
                is_abstract_literal(rhs),
            )
        };
        Some(raw_store_stmt(&place.buf, &place.off, &place.ty, &val))
    }
}
