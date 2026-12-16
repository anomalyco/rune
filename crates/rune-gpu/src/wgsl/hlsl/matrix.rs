//! HLSL SM 5.1 matrix lowering (Naga-identical `H = M^T` with `#pragma pack_matrix(row_major)`),
//! `matCx2` 8-byte-stride cbuffer splitting, shape-aware binary typing, and struct emission.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use super::HlslWriter;
use super::helpers::{
    assign_bin_op_str, assign_op_str, bin_op_str, hlsl_emitted_type_size, hlsl_ident, hlsl_scalar,
    hlsl_storage_tex_elem, hlsl_type_from_resolved,
};
use super::io::hlsl_field_io;
use crate::wgsl::ast::{
    AddressSpace, AssignOp, BinOp, ConstDecl, Expr, StructDecl, TypeExpr, module_calls_builtin,
};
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
    let by_name: HashMap<&str, &ConstDecl> = consts.iter().map(|c| (c.name.as_str(), c)).collect();
    let mut visited: HashSet<&str> = HashSet::with_capacity(consts.len());
    let mut order: Vec<&ConstDecl> = Vec::with_capacity(consts.len());
    fn visit<'a>(
        c: &'a ConstDecl,
        by_name: &HashMap<&'a str, &'a ConstDecl>,
        visited: &mut HashSet<&'a str>,
        order: &mut Vec<&'a ConstDecl>,
    ) {
        if !visited.insert(c.name.as_str()) {
            return;
        }
        let mut refs = Vec::new();
        collect_const_refs(&c.init, &mut refs);
        for name in refs {
            if let Some(&dep) = by_name.get(name) {
                visit(dep, by_name, visited, order);
            }
        }
        order.push(c);
    }
    for c in consts {
        visit(c, &by_name, &mut visited, &mut order);
    }
    order
}

pub(super) fn emit_cbuffer_global(
    out: &mut String,
    prefix: &str,
    name: &str,
    ty: &Type,
    reg: u32,
    sp: u32,
) {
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
            let hlsl_ty = hlsl_type_from_resolved(ty);
            writeln!(out, "cbuffer {prefix}_{name} : register(b{reg}, space{sp}) {{ {hlsl_ty} {name}; }};")
                .ok();
        }
    }
}

const HLSL_UNPACK_HELPERS: &[(&str, &str)] = &[
    (
        "unpack2x16float",
        "float2 _rune_unpack2x16float(uint x) { return float2(f16tof32(x & 0xffffu), f16tof32(x >> 16u)); }\n",
    ),
    (
        "unpack2x16unorm",
        "float2 _rune_unpack2x16unorm(uint x) { return float2(x & 0xffffu, x >> 16u) / 65535.0; }\n",
    ),
    (
        "unpack2x16snorm",
        "float2 _rune_unpack2x16snorm(uint x) { return clamp(float2(asint(x << 16u) >> 16, asint(x) >> 16) / 32767.0, -1.0, 1.0); }\n",
    ),
    (
        "unpack4x8unorm",
        "float4 _rune_unpack4x8unorm(uint x) { return float4(x & 0xffu, (x >> 8u) & 0xffu, (x >> 16u) & 0xffu, (x >> 24u) & 0xffu) / 255.0; }\n",
    ),
    (
        "unpack4x8snorm",
        "float4 _rune_unpack4x8snorm(uint x) { return clamp(float4(asint(x << 24u) >> 24, asint(x << 16u) >> 24, asint(x << 8u) >> 24, asint(x) >> 24) / 127.0, -1.0, 1.0); }\n",
    ),
];

fn fmt_hlsl_sample(method: &str, a: &[String], arr2d: bool, extra: usize) -> Option<String> {
    let rest_start = if arr2d { 4 } else { 3 };
    if a.len() < rest_start + extra {
        return None;
    }
    let loc = if arr2d { format!("float3({}, (float)({}))", a[2], a[3]) } else { a[2].clone() };
    let mut out = format!("{}.{method}({}, {loc}", a[0], a[1]);
    for arg in a[rest_start..].iter().take(extra + 1) {
        out.push_str(", ");
        out.push_str(arg);
    }
    out.push(')');
    Some(out)
}

fn hlsl_elem_from_tex_type_name(ty: &str) -> Option<&'static str> {
    if !(ty.starts_with("Texture") || ty.starts_with("RWTexture")) {
        return None;
    }
    let start = ty.find('<')? + 1;
    let end = ty.rfind('>')?;
    Some(match ty.get(start..end)? {
        "uint4" => "uint4",
        "int4" => "int4",
        "float" => "float",
        _ => "float4",
    })
}

impl<'a> HlslWriter<'a> {
    fn is_hlsl_texture_2d_array(&self, expr: Option<&Expr>) -> bool {
        let Some(Expr::Ident(name)) = expr else { return false };
        if let Some(lt) = self.locals.get(name) {
            return lt.starts_with("Texture2DArray<");
        }
        let Some(g) = self.module.globals().iter().find(|g| g.name == *name) else {
            return false;
        };
        match &g.ty {
            Type::Texture2dArray(_) => true,
            Type::TextureDepth2d => matches!(
                self.global_ast_type(name),
                Some(TypeExpr::Named(n)) if n == "texture_depth_2d_array"
            ),
            _ => false,
        }
    }

    fn hlsl_texture_elem_type(&self, expr: Option<&Expr>) -> Option<&'static str> {
        let Expr::Ident(name) = expr? else { return None };
        if let Some(lt) = self.locals.get(name) {
            return hlsl_elem_from_tex_type_name(lt);
        }
        let g = self.module.globals().iter().find(|g| g.name == *name)?;
        match &g.ty {
            Type::Texture2d(s)
            | Type::Texture3d(s)
            | Type::Texture2dArray(s)
            | Type::TextureCube(s) => Some(match *s {
                Scalar::U32 => "uint4",
                Scalar::I32 => "int4",
                _ => "float4",
            }),
            Type::TextureDepth2d => Some("float"),
            Type::TextureStorage2d { format, .. } => Some(hlsl_storage_tex_elem(format)),
            _ => None,
        }
    }

    pub(super) fn emit_hlsl_builtin_call(
        &self,
        callee: &str,
        args: &[Expr],
        a: &[String],
    ) -> Option<String> {
        let arr2d = self.is_hlsl_texture_2d_array(args.first());
        match callee {
            "textureSample" => return fmt_hlsl_sample("Sample", a, arr2d, 0),
            "textureSampleBias" => return fmt_hlsl_sample("SampleBias", a, arr2d, 1),
            "textureSampleLevel" => return fmt_hlsl_sample("SampleLevel", a, arr2d, 1),
            "textureSampleGrad" => return fmt_hlsl_sample("SampleGrad", a, arr2d, 2),
            "textureSampleCompare" => return fmt_hlsl_sample("SampleCmp", a, arr2d, 1),
            "textureSampleCompareLevel" => {
                return fmt_hlsl_sample("SampleCmpLevelZero", a, arr2d, 1);
            }
            _ => {}
        }
        Some(match callee {
            "textureLoad" if arr2d && a.len() >= 4 => {
                format!("{}.Load(int4({}, (int)({}), (int)({})))", a[0], a[1], a[2], a[3])
            }
            "textureLoad" if a.len() >= 3 => {
                format!("{}.Load(int3({}, (int)({})))", a[0], a[1], a[2])
            }
            "textureLoad" if a.len() == 2 => format!("{}[{}]", a[0], a[1]),
            "textureStore" if a.len() >= 3 => format!("{}[{}] = {}", a[0], a[1], a[2]),
            "textureDimensions" if a.len() >= 2 => {
                format!("_rune_tex_dims_2d_lod({}, (uint)({}))", a[0], a[1])
            }
            "textureDimensions" if !a.is_empty() => format!("_rune_tex_dims_2d({})", a[0]),
            "select" if a.len() == 3 => format!("(({}) ? ({}) : ({}))", a[2], a[1], a[0]),
            "mix" if a.len() == 3 => format!("lerp({}, {}, {})", a[0], a[1], a[2]),
            "fma" if a.len() == 3 => format!("mad({}, {}, {})", a[0], a[1], a[2]),
            "faceForward" if a.len() == 3 => format!("faceforward({}, {}, {})", a[0], a[1], a[2]),
            "fract" if a.len() == 1 => format!("frac({})", a[0]),
            "inverseSqrt" if a.len() == 1 => format!("rsqrt({})", a[0]),
            "quantizeToF16" if a.len() == 1 => format!("f16tof32(f32tof16({}))", a[0]),
            "sign" if a.len() == 1 => format!("_rune_sign({})", a[0]),
            "dpdx" if a.len() == 1 => format!("ddx({})", a[0]),
            "dpdxCoarse" if a.len() == 1 => format!("ddx_coarse({})", a[0]),
            "dpdxFine" if a.len() == 1 => format!("ddx_fine({})", a[0]),
            "dpdy" if a.len() == 1 => format!("ddy({})", a[0]),
            "dpdyCoarse" if a.len() == 1 => format!("ddy_coarse({})", a[0]),
            "dpdyFine" if a.len() == 1 => format!("ddy_fine({})", a[0]),
            "countOneBits" if a.len() == 1 => format!("countbits({})", a[0]),
            "reverseBits" if a.len() == 1 => format!("reversebits({})", a[0]),
            "unpack2x16float" if a.len() == 1 => format!("_rune_unpack2x16float({})", a[0]),
            "unpack2x16unorm" if a.len() == 1 => format!("_rune_unpack2x16unorm({})", a[0]),
            "unpack2x16snorm" if a.len() == 1 => format!("_rune_unpack2x16snorm({})", a[0]),
            "unpack4x8unorm" if a.len() == 1 => format!("_rune_unpack4x8unorm({})", a[0]),
            "unpack4x8snorm" if a.len() == 1 => format!("_rune_unpack4x8snorm({})", a[0]),
            "workgroupBarrier" => "GroupMemoryBarrierWithGroupSync()".to_owned(),
            "storageBarrier" => "DeviceMemoryBarrierWithGroupSync()".to_owned(),
            _ => return None,
        })
    }
}

fn record_array_mat_cx2(ty: &Type, needed: &mut BTreeSet<(u8, bool)>) {
    let mut cur = ty;
    let mut in_array = false;
    while let Type::Array { elem, .. } = cur {
        in_array = true;
        cur = elem;
    }
    if in_array && let Type::Mat(c, 2, sc) = *cur {
        needed.insert((c, sc == Scalar::F16));
    }
}

impl<'a> HlslWriter<'a> {
    pub(super) fn write_unpack_helpers(&mut self) {
        let mut any = false;
        for &(name, def) in HLSL_UNPACK_HELPERS {
            if module_calls_builtin(&self.module.ast, name) {
                self.out.push_str(def);
                any = true;
            }
        }
        if any {
            self.out.push('\n');
        }
    }

    pub(super) fn write_cbuffer_mat_elem_helpers(&mut self) {
        let mut needed: BTreeSet<(u8, bool)> = BTreeSet::new();
        for sn in &self.buffer_structs {
            if let Some(sl) = self.module.struct_layout(sn) {
                for fl in &sl.fields {
                    record_array_mat_cx2(&fl.ty, &mut needed);
                }
            }
        }
        for g in self.module.globals() {
            if matches!(g.space, AddressSpace::Uniform | AddressSpace::Immediate) {
                record_array_mat_cx2(&g.ty, &mut needed);
            }
        }
        for (c, is_f16) in needed {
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
        let io_kind = self.io_struct_kinds.get(&s.name).copied();
        let is_buf = self.buffer_structs.contains(&s.name);
        let layout = self.module.struct_layout_for(&s.name, is_buf);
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
                let ety = if is_buf && let Type::Mat(c, 2, sc) = **elem {
                    mat_elem_struct_name(c, sc)
                } else {
                    hlsl_type_from_resolved(elem)
                };
                writeln!(self.out, "    {ety} {}[{n}];", hlsl_ident(&f.name)).ok();
            } else {
                let ty = self.hlsl_type_expr(&f.ty);
                let (mods, sem) =
                    fl.map(|fl| hlsl_field_io(fl, io_kind)).unwrap_or(("", String::new()));
                writeln!(self.out, "    {mods}{ty} {}{sem};", hlsl_ident(&f.name)).ok();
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
                if !self.buffer_structs.contains(&owner_ty) {
                    return None;
                }
                let sl = self.module.struct_layout(&owner_ty)?;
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
            "textureDimensions" => Some("uint2".to_owned()),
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
