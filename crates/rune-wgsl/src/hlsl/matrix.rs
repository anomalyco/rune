//! HLSL SM 5.1 matrix lowering (Naga-identical `H = M^T` with `#pragma pack_matrix(row_major)`),
//! `matCx2` 8-byte-stride cbuffer splitting, shape-aware binary typing, and struct emission.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;

use super::HlslWriter;
use super::helpers::{
    assign_op_str, assign_to_bin_op, bin_op_str, hlsl_emitted_type_size, hlsl_ident, hlsl_scalar,
    hlsl_type_from_resolved, is_abstract_literal,
};
use super::io::{hlsl_field_io, ordered_struct_field_indices};
use crate::WgslError;
use crate::ast::{AddressSpace, AssignOp, BinOp, ConstDecl, Expr, StructDecl};
use crate::check::{Scalar, Type, ValidatedModule};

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

pub(super) fn infer_hlsl_binary_type(
    op: BinOp,
    lt: &str,
    rt: &str,
    l_abstract: bool,
    r_abstract: bool,
) -> String {
    let (ls, rs) = (parse_hlsl_shape(lt), parse_hlsl_shape(rt));
    if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) {
        return match (ls, rs) {
            (HlslShape::Vec(_, n), _) | (_, HlslShape::Vec(_, n)) => format!("bool{n}"),
            _ => "bool".to_owned(),
        };
    }
    if matches!(op, BinOp::LogAnd | BinOp::LogOr) {
        return "bool".to_owned();
    }
    if op == BinOp::Mul {
        return match (ls, rs) {
            (HlslShape::Mat(s, _, r), HlslShape::Vec(..)) => format!("{s}{r}"),
            (HlslShape::Vec(..), HlslShape::Mat(s, c, _)) => format!("{s}{c}"),
            (HlslShape::Mat(s, _, r), HlslShape::Mat(_, c, _)) => format!("{s}{c}x{r}"),
            (HlslShape::Mat(s, c, r), HlslShape::Scalar(_))
            | (HlslShape::Scalar(_), HlslShape::Mat(s, c, r)) => format!("{s}{c}x{r}"),
            (HlslShape::Vec(..), _) => lt.to_owned(),
            (_, HlslShape::Vec(..)) => rt.to_owned(),
            (HlslShape::Scalar(_), HlslShape::Scalar(_)) if l_abstract && !r_abstract => {
                rt.to_owned()
            }
            (HlslShape::Scalar("int"), HlslShape::Scalar("float")) if l_abstract => {
                "float".to_owned()
            }
            _ => lt.to_owned(),
        };
    }
    let is_shift = matches!(op, BinOp::Shl | BinOp::Shr);
    match (ls, rs) {
        (HlslShape::Mat(..), _) => lt.to_owned(),
        (_, HlslShape::Mat(..)) => rt.to_owned(),
        (HlslShape::Vec(..), _) => lt.to_owned(),
        (_, HlslShape::Vec(..)) => rt.to_owned(),
        (HlslShape::Scalar(_), HlslShape::Scalar(_)) if !is_shift && l_abstract && !r_abstract => {
            rt.to_owned()
        }
        (HlslShape::Scalar("int"), HlslShape::Scalar("float")) if !is_shift && l_abstract => {
            "float".to_owned()
        }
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

fn collect_raw_storage_mats(ty: &Type, module: &ValidatedModule, out: &mut u16) {
    match ty {
        Type::Mat(c, r, Scalar::F32) => {
            debug_assert!((2..=4).contains(c) && (2..=4).contains(r));
            if (2..=4).contains(c) && (2..=4).contains(r) {
                *out |= 1u16 << ((*c - 2) * 3 + (*r - 2));
            }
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

fn mat_elem_struct_name(c: u8, s: Scalar) -> String {
    if s == Scalar::F16 {
        format!("_rune_mat_elem_h{c}x2")
    } else {
        format!("_rune_mat_elem_{c}x2")
    }
}

fn collect_const_refs<'a>(expr: &'a Expr, out: &mut Vec<&'a str>) {
    match expr {
        Expr::Ident(n) => out.push(n.as_str()),
        Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => collect_const_refs(expr, out),
        Expr::Binary { left, right, .. } => {
            collect_const_refs(left, out);
            collect_const_refs(right, out);
        }
        Expr::Index { base, index } => {
            collect_const_refs(base, out);
            collect_const_refs(index, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                collect_const_refs(a, out);
            }
        }
        Expr::Lit(_) => {}
    }
}

pub(super) fn topo_sorted_consts(consts: &[ConstDecl]) -> Vec<&ConstDecl> {
    let by_name: HashMap<&str, usize> =
        consts.iter().enumerate().map(|(i, c)| (c.name.as_str(), i)).collect();
    let mut visited = vec![false; consts.len()];
    let mut order: Vec<&ConstDecl> = Vec::with_capacity(consts.len());
    let mut stack: Vec<(usize, bool)> = Vec::new();
    let mut refs: Vec<&str> = Vec::new();
    for (i, c) in consts.iter().enumerate() {
        let start_slot = by_name[c.name.as_str()];
        if visited[start_slot] {
            continue;
        }
        // Canonical last-wins slot keeps duplicate-name visits identical to HashSet<&str>.
        let mut root_slot = Some(start_slot);
        stack.push((i, false));
        while let Some((cur, done)) = stack.pop() {
            if done {
                order.push(&consts[cur]);
                continue;
            }
            let slot = root_slot.take().unwrap_or(cur);
            if visited[slot] {
                continue;
            }
            visited[slot] = true;
            stack.push((cur, true));
            refs.clear();
            collect_const_refs(&consts[cur].init, &mut refs);
            for &name in refs.iter().rev() {
                if let Some(&dep) = by_name.get(name)
                    && !visited[dep]
                {
                    stack.push((dep, false));
                }
            }
        }
    }
    order
}

const HLSL_MAX_CBUFFER_BYTES: u32 = 65_536;
const HLSL_CBUFFER_LIMIT_ERR: &str = "HLSL: constant buffer exceeds SM 5.1 65536-byte limit";

pub(super) fn emit_cbuffer_global(
    out: &mut String,
    module: &ValidatedModule,
    prefix: &str,
    name: &str,
    ty: &Type,
    reg: u32,
    sp: u32,
) -> Result<(), WgslError> {
    if hlsl_emitted_type_size(ty, module) > u64::from(HLSL_MAX_CBUFFER_BYTES) {
        return Err(WgslError::msg(HLSL_CBUFFER_LIMIT_ERR));
    }
    match ty {
        Type::Mat(c, 2, s) => emit_cbuffer_mat_cx2(out, prefix, name, reg, sp, *c, *s),
        Type::Array { elem, len: Some(n), .. } => {
            let ident = hlsl_ident(name);
            let ety = if let Type::Mat(c, 2, s) = **elem {
                mat_elem_struct_name(c, s)
            } else {
                hlsl_type_from_resolved(elem)
            };
            writeln!(
                out,
                "cbuffer {prefix}_{ident} : register(b{reg}, space{sp}) {{ {ety} {ident}[{n}]; }};"
            )
            .ok();
        }
        _ => {
            let ident = hlsl_ident(name);
            let hlsl_ty = hlsl_type_from_resolved(ty);
            writeln!(
                out,
                "cbuffer {prefix}_{ident} : register(b{reg}, space{sp}) {{ {hlsl_ty} {ident}; }};"
            )
            .ok();
        }
    }
    Ok(())
}

fn record_array_mat_cx2(ty: &Type, needed: &mut u8) {
    let mut cur = ty;
    let mut in_array = false;
    while let Type::Array { elem, .. } = cur {
        in_array = true;
        cur = elem;
    }
    if in_array && let Type::Mat(c, 2, sc) = *cur {
        debug_assert!((2..=4).contains(&c));
        if (2..=4).contains(&c) {
            *needed |= 1u8 << ((c - 2) * 2 + u8::from(sc == Scalar::F16));
        }
    }
}

impl<'a> HlslWriter<'a> {
    pub(super) fn write_cbuffer_mat_elem_helpers(&mut self) {
        let mut needed = 0u8;
        for sn in &self.buffer_structs {
            if let Some(sl) = self.module.struct_layout(sn) {
                for fl in &sl.fields {
                    record_array_mat_cx2(&fl.ty, &mut needed);
                }
            }
        }
        for g in self.module.globals() {
            if matches!(g.space, AddressSpace::Uniform | AddressSpace::Immediate)
                && self.reachable.includes_global(&g.name)
            {
                record_array_mat_cx2(&g.ty, &mut needed);
            }
        }
        for c in 2..=4u8 {
            for is_f16 in [false, true] {
                if needed & (1u8 << ((c - 2) * 2 + u8::from(is_f16))) == 0 {
                    continue;
                }
                let sc = if is_f16 { Scalar::F16 } else { Scalar::F32 };
                let sty = hlsl_scalar(sc);
                let sname = mat_elem_struct_name(c, sc);
                let fields: Vec<String> = (0..c).map(|i| format!("{sty}2 col{i};")).collect();
                let cols: Vec<String> = (0..c).map(|i| format!("_e.col{i}")).collect();
                writeln!(self.out, "struct {sname} {{ {} }};", fields.join(" ")).ok();
                writeln!(
                    self.out,
                    "{sty}{c}x2 {sname}_load({sname} _e) {{ return {sty}{c}x2({}); }}\n",
                    cols.join(", ")
                )
                .ok();
            }
        }
    }

    pub(super) fn write_raw_storage_mat_helpers(&mut self) {
        let mut mats = 0u16;
        for ty in self.raw_storage.values() {
            collect_raw_storage_mats(ty, self.module, &mut mats);
        }
        for c in 2..=4u8 {
            for r in 2..=4u8 {
                if mats & (1u16 << ((c - 2) * 3 + (r - 2))) == 0 {
                    continue;
                }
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
    }

    pub(super) fn write_struct(&mut self, s: &StructDecl) -> Result<(), WgslError> {
        let io_kind = self.io_struct_kinds.get(&s.name).copied();
        let is_buf = self.buffer_structs.contains(&s.name);
        let layout = self.module.struct_layout_for(&s.name, is_buf);
        if layout.is_some_and(|sl| sl.fields.iter().any(|fl| matches!(fl.ty, Type::Array { len: None, .. })))
        {
            return Ok(());
        }
        if is_buf && layout.is_some_and(|sl| sl.size > HLSL_MAX_CBUFFER_BYTES) {
            return Err(WgslError::msg(HLSL_CBUFFER_LIMIT_ERR));
        }
        let mut has_array_field = false;
        let sid = hlsl_ident(&s.name);
        let mut split_mats: Vec<(String, u8, Scalar)> = Vec::new();
        writeln!(self.out, "struct {sid} {{").ok();
        let mut cursor = 0u64;
        let mut pad_idx = 0u32;
        for idx in ordered_struct_field_indices(s.fields.len(), is_buf, io_kind, layout) {
            let f = &s.fields[idx];
            let fl = layout.and_then(|sl| sl.fields.get(idx));
            if is_buf && let Some(fl) = fl {
                while cursor + 4 <= u64::from(fl.offset) {
                    writeln!(self.out, "    uint _pad_{pad_idx};").ok();
                    pad_idx += 1;
                    cursor += 4;
                }
                cursor = u64::from(fl.offset).saturating_add(hlsl_emitted_type_size(&fl.ty, self.module));
                if cursor > u64::from(HLSL_MAX_CBUFFER_BYTES) {
                    return Err(WgslError::msg(HLSL_CBUFFER_LIMIT_ERR));
                }
            }
            if is_buf && let Some(fl) = fl && let Type::Mat(c, 2, sc) = fl.ty {
                let fid = hlsl_ident(&f.name);
                let sty = hlsl_scalar(sc);
                for i in 0..c {
                    writeln!(self.out, "    {sty}2 {fid}_col{i};").ok();
                }
                split_mats.push((fid, c, sc));
            } else if let Some(fl) = fl && let Type::Array { len: Some(_), .. } = &fl.ty {
                has_array_field = true;
                let (mut cur, mut dims) = (&fl.ty, String::new());
                while let Type::Array { elem, len: Some(n), .. } = cur {
                    write!(dims, "[{n}]").ok();
                    cur = elem;
                }
                let ety = if is_buf && let Type::Mat(c, 2, sc) = *cur {
                    mat_elem_struct_name(c, sc)
                } else {
                    hlsl_type_from_resolved(cur)
                };
                writeln!(self.out, "    {ety} {}{dims};", hlsl_ident(&f.name)).ok();
            } else {
                let ty = self.hlsl_type_expr(&f.ty);
                let (mods, sem) =
                    fl.map(|fl| hlsl_field_io(fl, io_kind)).unwrap_or(("", String::new()));
                writeln!(self.out, "    {mods}{ty} {}{sem};", hlsl_ident(&f.name)).ok();
            }
        }
        if is_buf && let Some(sl) = layout {
            while cursor + 4 <= u64::from(sl.size) {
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
                "{sty}{c}x2 _rune_mat_{sid}_{fid}({sid} _s) {{ return {sty}{c}x2({}); }}",
                cols.join(", ")
            )
            .ok();
        }
        if !has_array_field {
            write!(self.out, "{sid} _ctor_{sid}(").ok();
            for (idx, f) in s.fields.iter().enumerate() {
                if idx > 0 {
                    self.out.push_str(", ");
                }
                write!(self.out, "{} _a{idx}", self.hlsl_type_expr(&f.ty)).ok();
            }
            writeln!(self.out, ") {{").ok();
            writeln!(self.out, "    {sid} _r = ({sid})0;").ok();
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
        Ok(())
    }

    fn rhs_needs_short_circuit(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Call { .. } | Expr::Index { .. } => true,
            Expr::Unary { expr, .. } | Expr::Member { base: expr, .. } => {
                self.rhs_needs_short_circuit(expr)
            }
            Expr::Binary { op, left, right } => {
                if matches!(op, BinOp::Div | BinOp::Mod) {
                    let lt = self.infer_hlsl_expr_type(left);
                    let rt = self.infer_hlsl_expr_type(right);
                    let res = infer_hlsl_binary_type(
                        *op,
                        &lt,
                        &rt,
                        is_abstract_literal(left),
                        is_abstract_literal(right),
                    );
                    if matches!(
                        parse_hlsl_shape(&res),
                        HlslShape::Scalar("int" | "uint") | HlslShape::Vec("int" | "uint", _)
                    ) {
                        return true;
                    }
                }
                self.rhs_needs_short_circuit(left) || self.rhs_needs_short_circuit(right)
            }
            Expr::Lit(_) | Expr::Ident(_) => false,
        }
    }

    pub(super) fn format_binary_op(
        &self,
        op: BinOp,
        l: &str,
        lt: &str,
        l_abs: bool,
        r: &str,
        rt: &str,
        r_abs: bool,
    ) -> String {
        if op == BinOp::Mul && needs_hlsl_mul(op, lt, rt) {
            return format!("mul({r}, {l})");
        }
        if matches!(op, BinOp::Shl | BinOp::Shr) {
            return format!("({l} {} (({r}) & 31u))", bin_op_str(op));
        }
        let res_ty = infer_hlsl_binary_type(op, lt, rt, l_abs, r_abs);
        let scalar = match parse_hlsl_shape(&res_ty) {
            HlslShape::Scalar(s) | HlslShape::Vec(s, _) | HlslShape::Mat(s, ..) => Some(s),
            HlslShape::Other => None,
        };
        if op == BinOp::Mod && matches!(scalar, Some("float" | "half")) {
            return format!("fmod({l}, {r})");
        }
        if self.in_function_body && matches!(op, BinOp::Div | BinOp::Mod) {
            let helper = match (op, scalar) {
                (BinOp::Div, Some("int")) => Some("_rune_div_int"),
                (BinOp::Div, Some("uint")) => Some("_rune_div_uint"),
                (BinOp::Mod, Some("int")) => Some("_rune_mod_int"),
                (BinOp::Mod, Some("uint")) => Some("_rune_mod_uint"),
                _ => None,
            };
            if let Some(h) = helper {
                let lc = if !l_abs && lt == res_ty { l.to_owned() } else { format!("({res_ty})({l})") };
                let rc = if !r_abs && rt == res_ty { r.to_owned() } else { format!("({res_ty})({r})") };
                return format!("{h}({lc}, {rc})");
            }
        }
        format!("({l} {} {r})", bin_op_str(op))
    }

    pub(super) fn emit_binary(&self, op: BinOp, left: &Expr, right: &Expr) -> String {
        if self.in_function_body
            && matches!(op, BinOp::LogAnd | BinOp::LogOr)
            && self.rhs_needs_short_circuit(right)
        {
            let l = self.emit_expr(left);
            let tmp = self.alloc_temp("_rune_sc");
            let outer = std::mem::take(&mut *self.hoisted_stmts.borrow_mut());
            let r = self.emit_expr(right);
            let rhs_hoisted = std::mem::replace(&mut *self.hoisted_stmts.borrow_mut(), outer);
            let mut body = rhs_hoisted.join(" ");
            if !body.is_empty() {
                body.push(' ');
            }
            write!(body, "{tmp} = {r};").ok();
            let guard = if op == BinOp::LogAnd { tmp.clone() } else { format!("!{tmp}") };
            self.hoisted_stmts
                .borrow_mut()
                .push(format!("bool {tmp} = {l}; if ({guard}) {{ {body} }}"));
            return tmp;
        }
        let l = self.emit_expr(left);
        let r = self.emit_expr(right);
        let lt = self.infer_hlsl_expr_type(left);
        let rt = self.infer_hlsl_expr_type(right);
        self.format_binary_op(op, &l, &lt, is_abstract_literal(left), &r, &rt, is_abstract_literal(right))
    }

    pub(super) fn emit_assign_expr(&self, lhs: &Expr, op: AssignOp, rhs: &Expr) -> String {
        let l = if op == AssignOp::Assign {
            self.emit_expr(lhs)
        } else {
            self.emit_lhs_cached(lhs)
        };
        let r = self.emit_expr(rhs);
        if op == AssignOp::Assign {
            return format!("{l} = {r}");
        }
        let lt = self.infer_hlsl_expr_type(lhs);
        let rt = self.infer_hlsl_expr_type(rhs);
        if op == AssignOp::Mul && is_hlsl_matrix(&rt) {
            return format!("{l} = mul({r}, {l})");
        }
        if matches!(op, AssignOp::Shl | AssignOp::Shr) {
            return format!("{l} {} (({r}) & 31u)", assign_op_str(op));
        }
        if op == AssignOp::Mod || (self.in_function_body && op == AssignOp::Div) {
            let bop = assign_to_bin_op(op);
            let r_abs = is_abstract_literal(rhs);
            let res_ty = infer_hlsl_binary_type(bop, &lt, &rt, false, r_abs);
            let is_int = matches!(
                parse_hlsl_shape(&res_ty),
                HlslShape::Scalar("int" | "uint") | HlslShape::Vec("int" | "uint", _)
            );
            if op == AssignOp::Mod || is_int {
                return format!("{l} = {}", self.format_binary_op(bop, &l, &lt, false, &r, &rt, r_abs));
            }
        }
        format!("{l} {} {r}", assign_op_str(op))
    }

    pub(super) fn try_emit_split_mat_member_read(&self, base: &Expr, field: &str) -> Option<String> {
        let base_ty = self.infer_hlsl_expr_type(base);
        let raw = self.raw_struct_name(&base_ty)?;
        if !self.buffer_structs.contains(raw) {
            return None;
        }
        let sl = self.module.struct_layout(raw)?;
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
        let raw = self.raw_struct_name(&base_ty)?;
        if !self.buffer_structs.contains(raw) {
            return None;
        }
        let sl = self.module.struct_layout(raw)?;
        let fl = sl.fields.iter().find(|f| f.name == *field)?;
        let Type::Mat(c, 2, sc) = fl.ty else { return None };
        let b = self.emit_lhs_cached(base);
        let fid = hlsl_ident(field);
        let r = self.emit_expr(rhs);
        let mat_ty = format!("{}{c}x2", hlsl_scalar(sc));
        let cur = format!("_rune_mat_{base_ty}_{fid}({b})");
        let val = if op == AssignOp::Assign {
            r
        } else {
            let rt = self.infer_hlsl_expr_type(rhs);
            self.format_binary_op(
                assign_to_bin_op(op),
                &cur,
                &mat_ty,
                false,
                &r,
                &rt,
                is_abstract_literal(rhs),
            )
        };
        let mut out = format!("{{ {mat_ty} _rm = {val}; ");
        for i in 0..c {
            write!(out, "{b}.{fid}_col{i} = _rm[{i}]; ").ok();
        }
        out.push('}');
        Some(out)
    }

    pub(super) fn try_emit_split_mat_array_read(&self, base: &Expr, index: &Expr) -> Option<String> {
        match base {
            Expr::Ident(name)
                if !self.locals.contains_key(name) && !self.local_array_elems.contains_key(name) =>
            {
                let g = self.module.globals().iter().find(|g| g.name == *name)?;
                if !matches!(g.space, AddressSpace::Uniform | AddressSpace::Immediate) {
                    return None;
                }
                let Type::Array { elem, .. } = &g.ty else { return None };
                let Type::Mat(c, 2, sc) = **elem else { return None };
                let sname = mat_elem_struct_name(c, sc);
                Some(format!("{sname}_load({}[{}])", hlsl_ident(name), self.emit_expr(index)))
            }
            Expr::Member { base: owner, field } => {
                let owner_ty = self.infer_hlsl_expr_type(owner);
                let raw = self.raw_struct_name(&owner_ty)?;
                if !self.buffer_structs.contains(raw) {
                    return None;
                }
                let sl = self.module.struct_layout(raw)?;
                let fl = sl.fields.iter().find(|f| f.name == *field)?;
                let Type::Array { elem, .. } = &fl.ty else { return None };
                let Type::Mat(c, 2, sc) = **elem else { return None };
                let sname = mat_elem_struct_name(c, sc);
                Some(format!("{sname}_load({}[{}])", self.emit_expr(base), self.emit_expr(index)))
            }
            _ => None,
        }
    }

    pub(super) fn infer_hlsl_builtin_type(&self, callee: &str, args: &[Expr]) -> Option<String> {
        let first = || {
            args.first().map(|e| self.infer_hlsl_expr_type(e)).unwrap_or_else(|| "float".to_owned())
        };
        let first_vec_or_first = || {
            args.iter()
                .map(|e| self.infer_hlsl_expr_type(e))
                .find(|t| matches!(parse_hlsl_shape(t), HlslShape::Vec(..)))
                .unwrap_or_else(first)
        };
        match callee {
            "textureSample"
            | "textureSampleBias"
            | "textureSampleGrad"
            | "textureSampleLevel"
            | "textureLoad" => {
                Some(self.hlsl_texture_elem_type(args.first()).unwrap_or("float4").to_owned())
            }
            "textureGather" => Some(
                match self.hlsl_texture_elem_type(args.get(1)) {
                    Some("uint4") => "uint4",
                    Some("int4") => "int4",
                    _ => "float4",
                }
                .to_owned(),
            ),
            "textureSampleBaseClampToEdge"
            | "textureGatherCompare"
            | "unpack4x8snorm"
            | "unpack4x8unorm" => Some("float4".to_owned()),
            "unpack2x16float" | "unpack2x16snorm" | "unpack2x16unorm" => Some("float2".to_owned()),
            "textureDimensions" => Some(
                if self.is_hlsl_texture_3d(args.first()) { "uint3" } else { "uint2" }.to_owned(),
            ),
            "textureNumLayers"
            | "textureNumLevels"
            | "textureNumSamples"
            | "arrayLength"
            | "pack2x16float"
            | "pack2x16snorm"
            | "pack2x16unorm"
            | "pack4x8snorm"
            | "pack4x8unorm" => Some("uint".to_owned()),
            "atomicLoad" | "atomicAdd" | "atomicSub" | "atomicMax" | "atomicMin" | "atomicAnd"
            | "atomicOr" | "atomicXor" | "atomicExchange" => Some(
                if self.atomic_arg_is_signed(args.first()) { "int" } else { "uint" }.to_owned(),
            ),
            "atomicCompareExchangeWeak" => Some(
                if self.atomic_arg_is_signed(args.first()) {
                    "_rune_atomic_cmp_exch_i32"
                } else {
                    "_rune_atomic_cmp_exch_u32"
                }
                .to_owned(),
            ),
            "atomicStore" => Some("void".to_owned()),
            "length"
            | "dot"
            | "distance"
            | "textureSampleCompare"
            | "textureSampleCompareLevel" => Some("float".to_owned()),
            "determinant" => Some(
                args.first()
                    .and_then(|e| match parse_hlsl_shape(&self.infer_hlsl_expr_type(e)) {
                        HlslShape::Mat(s, ..) => Some(s.to_owned()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "float".to_owned()),
            ),
            "transpose" => Some(
                args.first()
                    .and_then(|e| match parse_hlsl_shape(&self.infer_hlsl_expr_type(e)) {
                        HlslShape::Mat(s, c, r) => Some(format!("{s}{r}x{c}")),
                        _ => None,
                    })
                    .unwrap_or_else(|| "float".to_owned()),
            ),
            "any" | "all" => Some("bool".to_owned()),
            "cross" => {
                let is_half = args
                    .first()
                    .is_some_and(|e| self.infer_hlsl_expr_type(e).starts_with("half"));
                Some(if is_half { "half3" } else { "float3" }.to_owned())
            }
            "select" => {
                let a = args.first().map(|e| self.infer_hlsl_expr_type(e));
                let b = args.get(1).map(|e| self.infer_hlsl_expr_type(e));
                Some(match (a, b) {
                    (Some(at), _) if matches!(parse_hlsl_shape(&at), HlslShape::Vec(..)) => at,
                    (_, Some(bt)) if matches!(parse_hlsl_shape(&bt), HlslShape::Vec(..)) => bt,
                    (Some(at), _) => at,
                    _ => "float".to_owned(),
                })
            }
            "min" | "max" | "clamp" => Some(first_vec_or_first()),
            "abs" | "sign" | "floor" | "ceil" | "round" | "trunc" | "fract" | "sqrt"
            | "inverseSqrt" | "exp" | "exp2" | "log" | "log2" | "sin" | "cos" | "tan" | "asin"
            | "acos" | "atan" | "sinh" | "cosh" | "tanh" | "asinh" | "acosh" | "atanh"
            | "saturate" | "radians" | "degrees" | "dpdx" | "dpdxCoarse" | "dpdxFine" | "dpdy"
            | "dpdyCoarse" | "dpdyFine" | "fwidth" | "fwidthCoarse" | "fwidthFine"
            | "quantizeToF16" | "normalize" | "ldexp" | "countLeadingZeros" | "countOneBits"
            | "countTrailingZeros" | "firstLeadingBit" | "firstTrailingBit" | "reverseBits"
            | "extractBits" | "insertBits" => Some(first()),
            "atan2" | "pow" | "fma" | "mix" | "smoothstep" | "step" | "reflect" | "refract"
            | "faceForward" => {
                let mut vec_hit = None;
                let mut has_half = false;
                for arg in args {
                    let t = self.infer_hlsl_expr_type(arg);
                    match parse_hlsl_shape(&t) {
                        HlslShape::Vec(s, n) if vec_hit.is_none() => {
                            let fs = if s == "half" { "half" } else { "float" };
                            vec_hit = Some(format!("{fs}{n}"));
                        }
                        HlslShape::Scalar("half") => has_half = true,
                        _ => {}
                    }
                }
                Some(vec_hit.unwrap_or_else(|| if has_half { "half" } else { "float" }.to_owned()))
            }
            _ => None,
        }
    }
}
