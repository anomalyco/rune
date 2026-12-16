//! HLSL SM 5.1 matrix lowering (Naga-identical `H = M^T` with `#pragma pack_matrix(row_major)`),
//! `matCx2` 8-byte-stride cbuffer splitting, shape-aware binary typing, and struct emission.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::HlslWriter;
use super::helpers::{
    assign_bin_op_str, assign_op_str, bin_op_str, hlsl_emitted_type_size, hlsl_field_semantic,
    hlsl_ident, hlsl_scalar, hlsl_type_from_resolved,
};
use crate::wgsl::ast::{AssignOp, BinOp, Expr, StructDecl};
use crate::wgsl::check::{Scalar, Type, ValidatedModule};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HlslShape<'a> {
    Scalar(&'a str),
    Vec(&'a str, u8),
    Mat(&'a str, u8, u8),
    Other,
}

fn is_hlsl_scalar_name(s: &str) -> bool {
    matches!(s, "float" | "half" | "int" | "uint" | "bool")
}

pub(super) fn parse_hlsl_shape(ty: &str) -> HlslShape<'_> {
    let b = ty.as_bytes();
    if b.len() >= 4
        && b[b.len() - 2] == b'x'
        && matches!(b[b.len() - 3], b'2'..=b'4')
        && matches!(b[b.len() - 1], b'2'..=b'4')
    {
        let scalar = &ty[..b.len() - 3];
        if is_hlsl_scalar_name(scalar) {
            return HlslShape::Mat(scalar, b[b.len() - 3] - b'0', b[b.len() - 1] - b'0');
        }
    }
    if b.len() >= 2 && matches!(b[b.len() - 1], b'2'..=b'4') {
        let scalar = &ty[..b.len() - 1];
        if is_hlsl_scalar_name(scalar) {
            return HlslShape::Vec(scalar, b[b.len() - 1] - b'0');
        }
    }
    if is_hlsl_scalar_name(ty) { HlslShape::Scalar(ty) } else { HlslShape::Other }
}

pub(super) fn is_hlsl_matrix(ty: &str) -> bool {
    matches!(parse_hlsl_shape(ty), HlslShape::Mat(..))
}

pub(super) fn needs_hlsl_mul(op: BinOp, lt: &str, rt: &str) -> bool {
    op == BinOp::Mul
        && matches!(
            (parse_hlsl_shape(lt), parse_hlsl_shape(rt)),
            (HlslShape::Mat(..), HlslShape::Vec(..) | HlslShape::Mat(..))
                | (HlslShape::Vec(..), HlslShape::Mat(..))
        )
}

pub(super) fn infer_hlsl_binary_type(op: BinOp, lt: &str, rt: &str) -> String {
    if matches!(
        op,
        BinOp::Eq
            | BinOp::Ne
            | BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge
            | BinOp::LogAnd
            | BinOp::LogOr
    ) {
        return "bool".to_owned();
    }
    let (ls, rs) = (parse_hlsl_shape(lt), parse_hlsl_shape(rt));
    if op == BinOp::Mul {
        return match (ls, rs) {
            (HlslShape::Mat(s, _, r), HlslShape::Vec(..)) => format!("{s}{r}"),
            (HlslShape::Vec(..), HlslShape::Mat(s, c, _)) => format!("{s}{c}"),
            (HlslShape::Mat(s, _, r), HlslShape::Mat(_, c, _)) => format!("{s}{c}x{r}"),
            (HlslShape::Mat(s, c, r), HlslShape::Scalar(_))
            | (HlslShape::Scalar(_), HlslShape::Mat(s, c, r)) => format!("{s}{c}x{r}"),
            (HlslShape::Vec(..), _) => lt.to_owned(),
            (_, HlslShape::Vec(..)) => rt.to_owned(),
            _ => lt.to_owned(),
        };
    }
    match (ls, rs) {
        (HlslShape::Mat(..), _) => lt.to_owned(),
        (_, HlslShape::Mat(..)) => rt.to_owned(),
        (HlslShape::Vec(..), _) => lt.to_owned(),
        (_, HlslShape::Vec(..)) => rt.to_owned(),
        _ => lt.to_owned(),
    }
}

pub(super) fn emit_cbuffer_mat_cx2(
    out: &mut String,
    prefix: &str,
    name: &str,
    reg: u32,
    sp: u32,
    c: u8,
    s: Scalar,
) {
    let ident = hlsl_ident(name);
    let sty = hlsl_scalar(s);
    let fields: Vec<String> = (0..c).map(|i| format!("{sty}2 _rune_g_{ident}_col{i};")).collect();
    let cols: Vec<String> = (0..c).map(|i| format!("_rune_g_{ident}_col{i}")).collect();
    writeln!(
        out,
        "cbuffer {prefix}_{ident} : register(b{reg}, space{sp}) {{ {} }};",
        fields.join(" ")
    )
    .ok();
    writeln!(out, "#define {ident} {sty}{c}x2({})", cols.join(", ")).ok();
}

fn collect_raw_storage_mats(ty: &Type, module: &ValidatedModule, out: &mut BTreeSet<(u8, u8)>) {
    match ty {
        Type::Mat(c, r, Scalar::F32) => {
            out.insert((*c, *r));
        }
        Type::Array { elem, .. } => collect_raw_storage_mats(elem, module, out),
        Type::Struct(name) => {
            if let Some(sl) = module.struct_layout(name) {
                for f in &sl.fields {
                    collect_raw_storage_mats(&f.ty, module, out);
                }
            }
        }
        _ => {}
    }
}

impl<'a> HlslWriter<'a> {
    pub(super) fn write_raw_storage_mat_helpers(&mut self) {
        let mut mats = BTreeSet::new();
        for ty in self.raw_storage.values() {
            collect_raw_storage_mats(ty, self.module, &mut mats);
        }
        for (c, r) in mats {
            let stride = if r == 2 { 8u32 } else { 16u32 };
            writeln!(
                self.out,
                "void _rune_store_mat{c}x{r}(RWByteAddressBuffer _b, uint _off, float{c}x{r} _v) {{"
            )
            .ok();
            for i in 0..c {
                writeln!(
                    self.out,
                    "    _b.Store{r}(_off + {}u, asuint(_v[{i}]));",
                    u32::from(i) * stride
                )
                .ok();
            }
            self.out.push_str("}\n\n");
        }
    }

    pub(super) fn write_struct(&mut self, s: &StructDecl) {
        let layout = self.module.struct_layout(&s.name);
        let io_kind = self.io_struct_kinds.get(&s.name).copied();
        let is_buf = self.buffer_structs.contains(&s.name);
        let mut has_array_field = false;
        let mut split_mats: Vec<(String, u8, Scalar)> = Vec::new();
        writeln!(self.out, "struct {} {{", s.name).ok();
        let mut cursor = 0u32;
        let mut pad_idx = 0u32;
        for (idx, f) in s.fields.iter().enumerate() {
            let fl = layout.and_then(|sl| sl.fields.get(idx));
            if is_buf && let Some(fl) = fl {
                while cursor + 4 <= fl.offset {
                    writeln!(self.out, "    uint _pad_{pad_idx};").ok();
                    pad_idx += 1;
                    cursor += 4;
                }
                cursor = fl.offset + hlsl_emitted_type_size(&fl.ty, self.module);
            }
            if is_buf && let Some(fl) = fl && let Type::Mat(c, 2, sc) = fl.ty {
                let fid = hlsl_ident(&f.name);
                let sty = hlsl_scalar(sc);
                for i in 0..c {
                    writeln!(self.out, "    {sty}2 {fid}_col{i};").ok();
                }
                split_mats.push((fid, c, sc));
            } else if let Some(fl) = fl && let Type::Array { elem, len: Some(n), .. } = &fl.ty {
                has_array_field = true;
                let ety = hlsl_type_from_resolved(elem);
                writeln!(self.out, "    {ety} {}[{n}];", hlsl_ident(&f.name)).ok();
            } else {
                let ty = self.hlsl_type_expr(&f.ty);
                let sem = fl
                    .and_then(|fl| fl.binding.as_ref())
                    .map(|b| hlsl_field_semantic(b, io_kind))
                    .unwrap_or_default();
                writeln!(self.out, "    {ty} {}{sem};", hlsl_ident(&f.name)).ok();
            }
        }
        if is_buf && let Some(sl) = layout {
            while cursor + 4 <= sl.size {
                writeln!(self.out, "    uint _pad_{pad_idx};").ok();
                pad_idx += 1;
                cursor += 4;
            }
        }
        self.out.push_str("};\n");
        for (fid, c, sc) in &split_mats {
            let sty = hlsl_scalar(*sc);
            let cols: Vec<String> = (0..*c).map(|i| format!("_s.{fid}_col{i}")).collect();
            writeln!(
                self.out,
                "{sty}{c}x2 _rune_mat_{}_{fid}({} _s) {{ return {sty}{c}x2({}); }}",
                s.name,
                s.name,
                cols.join(", ")
            )
            .ok();
        }
        if !has_array_field {
            write!(self.out, "{} _ctor_{}(", s.name, s.name).ok();
            for (idx, f) in s.fields.iter().enumerate() {
                if idx > 0 {
                    self.out.push_str(", ");
                }
                write!(self.out, "{} _a{idx}", self.hlsl_type_expr(&f.ty)).ok();
            }
            writeln!(self.out, ") {{").ok();
            writeln!(self.out, "    {} _r = ({})0;", s.name, s.name).ok();
            for (idx, f) in s.fields.iter().enumerate() {
                let fid = hlsl_ident(&f.name);
                let fl = layout.and_then(|sl| sl.fields.get(idx));
                if is_buf && let Some(fl) = fl && let Type::Mat(c, 2, _) = fl.ty {
                    for i in 0..c {
                        writeln!(self.out, "    _r.{fid}_col{i} = _a{idx}[{i}];").ok();
                    }
                } else {
                    writeln!(self.out, "    _r.{fid} = _a{idx};").ok();
                }
            }
            self.out.push_str("    return _r;\n}\n\n");
        } else {
            self.out.push('\n');
        }
    }

    pub(super) fn emit_binary(&self, op: BinOp, left: &Expr, right: &Expr) -> String {
        let l = self.emit_expr(left);
        let r = self.emit_expr(right);
        if op == BinOp::Mul
            && needs_hlsl_mul(op, &self.infer_hlsl_expr_type(left), &self.infer_hlsl_expr_type(right))
        {
            format!("mul({r}, {l})")
        } else {
            format!("({l} {} {r})", bin_op_str(op))
        }
    }

    pub(super) fn emit_assign_expr(&self, lhs: &Expr, op: AssignOp, rhs: &Expr) -> String {
        let l = self.emit_expr(lhs);
        let r = self.emit_expr(rhs);
        if op == AssignOp::Mul && is_hlsl_matrix(&self.infer_hlsl_expr_type(rhs)) {
            format!("{l} = mul({r}, {l})")
        } else {
            format!("{l} {} {r}", assign_op_str(op))
        }
    }

    pub(super) fn try_emit_split_mat_member_read(&self, base: &Expr, field: &str) -> Option<String> {
        let base_ty = self.infer_hlsl_expr_type(base);
        if !self.buffer_structs.contains(&base_ty) {
            return None;
        }
        let sl = self.module.struct_layout(&base_ty)?;
        let fl = sl.fields.iter().find(|f| f.name == field)?;
        matches!(fl.ty, Type::Mat(_, 2, _))
            .then(|| format!("_rune_mat_{base_ty}_{}({})", hlsl_ident(field), self.emit_expr(base)))
    }

    pub(super) fn try_emit_split_mat_member_write(
        &self,
        lhs: &Expr,
        op: AssignOp,
        rhs: &Expr,
    ) -> Option<String> {
        let Expr::Member { base, field } = lhs else { return None };
        let base_ty = self.infer_hlsl_expr_type(base);
        if !self.buffer_structs.contains(&base_ty) {
            return None;
        }
        let sl = self.module.struct_layout(&base_ty)?;
        let fl = sl.fields.iter().find(|f| f.name == *field)?;
        let Type::Mat(c, 2, sc) = fl.ty else { return None };
        let b = self.emit_expr(base);
        let fid = hlsl_ident(field);
        let r = self.emit_expr(rhs);
        let cur = format!("_rune_mat_{base_ty}_{fid}({b})");
        let val = if op == AssignOp::Assign {
            r
        } else if op == AssignOp::Mul && is_hlsl_matrix(&self.infer_hlsl_expr_type(rhs)) {
            format!("mul({r}, {cur})")
        } else {
            format!("({cur} {} {r})", assign_bin_op_str(op))
        };
        let mut out = format!("{{ {}{c}x2 _rm = {val}; ", hlsl_scalar(sc));
        for i in 0..c {
            write!(out, "{b}.{fid}_col{i} = _rm[{i}]; ").ok();
        }
        out.push('}');
        Some(out)
    }
}
