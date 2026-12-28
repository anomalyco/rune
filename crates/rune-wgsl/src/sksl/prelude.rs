//! WGSL prelude, uniform struct, child-shader sampler, and on-demand helper emission for SkSL.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::{SkslChild, SkslScalar, SkslType, SkslUniform};

/// Tracks which optional helper functions the emitted shader actually references.
#[derive(Default)]
pub(super) struct HelperFlags {
    pub unpremul: bool,
    pub to_linear_srgb: bool,
    pub from_linear_srgb: bool,
    pub mod_f: bool,
    pub mod_v2: bool,
    pub mod_v3: bool,
    pub mod_v4: bool,
    pub diag_mat2: bool,
    pub diag_mat3: bool,
    pub diag_mat4: bool,
    pub mat_comp_mult: u16, // bitmask indexed by (c - 2) * 3 + (r - 2)
}

impl HelperFlags {
    #[inline]
    pub fn mark_mat_comp_mult(&mut self, c: u8, r: u8) {
        if (2..=4).contains(&c) && (2..=4).contains(&r) {
            self.mat_comp_mult |= 1u16 << ((c - 2) * 3 + (r - 2));
        }
    }
}

pub(super) const CHILD_SAMPLING_WGSL: &str = r#"fn sksl_rem_euclid(a: i32, b: i32) -> i32 {
    let r = a % b;
    return select(r, r + b, r < 0);
}

fn sksl_tile_index(idx: i32, len: i32, mode: u32) -> i32 {
    if (len <= 0) {
        return -1;
    }
    if (mode == 0u) {
        return clamp(idx, 0, len - 1);
    }
    if (mode == 1u) {
        return sksl_rem_euclid(idx, len);
    }
    if (mode == 2u) {
        let period = len * 2;
        let m = sksl_rem_euclid(idx, period);
        return select(period - 1 - m, m, m < len);
    }
    if (idx < 0 || idx >= len) {
        return -1;
    }
    return idx;
}

fn sksl_load_tiled(tex: texture_2d<f32>, x: i32, y: i32, size: vec2<i32>, tx_mode: u32, ty_mode: u32) -> vec4<f32> {
    let tx = sksl_tile_index(x, size.x, tx_mode);
    let ty = sksl_tile_index(y, size.y, ty_mode);
    if (tx < 0 || ty < 0) {
        return vec4<f32>(0.0);
    }
    return textureLoad(tex, vec2<i32>(tx, ty), 0);
}

fn sksl_sample_bilinear(tex: texture_2d<f32>, p: vec2<f32>, size: vec2<i32>, tx_mode: u32, ty_mode: u32) -> vec4<f32> {
    let l = p - vec2<f32>(0.5);
    let b = floor(l);
    let f = l - b;
    let x0 = i32(b.x);
    let y0 = i32(b.y);
    let c00 = sksl_load_tiled(tex, x0, y0, size, tx_mode, ty_mode);
    let c10 = sksl_load_tiled(tex, x0 + 1, y0, size, tx_mode, ty_mode);
    let c01 = sksl_load_tiled(tex, x0, y0 + 1, size, tx_mode, ty_mode);
    let c11 = sksl_load_tiled(tex, x0 + 1, y0 + 1, size, tx_mode, ty_mode);
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}
"#;

pub(super) fn emit_bindings(out: &mut String, children: &[SkslChild], uniforms: &[SkslUniform]) {
    out.push_str("struct SkslUniforms {\n");
    out.push_str("    sksl_origin_flags: vec4<f32>,\n");
    out.push_str("    sksl_inv0: vec4<f32>,\n");
    out.push_str("    sksl_inv1: vec4<f32>,\n");
    out.push_str("    sksl_inv2: vec4<f32>,\n");
    for c in children {
        let i = c.index;
        writeln!(out, "    sksl_c{i}_inv0: vec4<f32>,").ok();
        writeln!(out, "    sksl_c{i}_inv1: vec4<f32>,").ok();
        writeln!(out, "    sksl_c{i}_inv2: vec4<f32>,").ok();
        writeln!(out, "    sksl_c{i}_size_origin: vec4<f32>,").ok();
        writeln!(out, "    sksl_c{i}_modes: vec4<u32>,").ok();
    }
    for (idx, u) in uniforms.iter().enumerate() {
        match u.ty {
            SkslType::Scalar(SkslScalar::Float) | SkslType::Vec(_, SkslScalar::Float) => {
                writeln!(out, "    sk_u{idx}: vec4<f32>,").ok();
            }
            SkslType::Scalar(SkslScalar::Int) | SkslType::Vec(_, SkslScalar::Int) => {
                writeln!(out, "    sk_u{idx}: vec4<i32>,").ok();
            }
            SkslType::Scalar(SkslScalar::Bool) | SkslType::Vec(_, SkslScalar::Bool) => {
                writeln!(out, "    sk_u{idx}: vec4<u32>,").ok();
            }
            SkslType::Mat(cols, _) => {
                for col in 0..cols {
                    writeln!(out, "    sk_u{idx}_c{col}: vec4<f32>,").ok();
                }
            }
            SkslType::Void => {}
        }
    }
    out.push_str("};\n\n");
    out.push_str("@group(0) @binding(0) var<uniform> sksl_u: SkslUniforms;\n");
    for c in children {
        writeln!(
            out,
            "@group(0) @binding({}) var sksl_child_{}: texture_2d<f32>;",
            c.binding, c.index
        )
        .ok();
    }
    out.push('\n');
    if !children.is_empty() {
        out.push_str(CHILD_SAMPLING_WGSL);
        out.push('\n');
        for c in children {
            let i = c.index;
            writeln!(
                out,
                "fn sksl_eval_child_{i}(coord: vec2<f32>) -> vec4<f32> {{\n\
                 \x20   let modes = sksl_u.sksl_c{i}_modes;\n\
                 \x20   if (modes.w == 0u) {{ return vec4<f32>(0.0); }}\n\
                 \x20   let hp = vec3<f32>(coord, 1.0);\n\
                 \x20   let inv_w = dot(sksl_u.sksl_c{i}_inv2.xyz, hp);\n\
                 \x20   if (inv_w <= 1e-6) {{ return vec4<f32>(0.0); }}\n\
                 \x20   let mapped = vec2<f32>(dot(sksl_u.sksl_c{i}_inv0.xyz, hp), dot(sksl_u.sksl_c{i}_inv1.xyz, hp)) / inv_w;\n\
                 \x20   let local = mapped - sksl_u.sksl_c{i}_size_origin.zw;\n\
                 \x20   let size = vec2<i32>(sksl_u.sksl_c{i}_size_origin.xy);\n\
                 \x20   if (modes.z == 0u) {{\n\
                 \x20       let ic = vec2<i32>(floor(local));\n\
                 \x20       return sksl_load_tiled(sksl_child_{i}, ic.x, ic.y, size, modes.x, modes.y);\n\
                 \x20   }}\n\
                 \x20   return sksl_sample_bilinear(sksl_child_{i}, local, size, modes.x, modes.y);\n\
                 }}\n"
            )
            .ok();
        }
    }
}

pub(super) fn emit_helpers(out: &mut String, flags: &HelperFlags) {
    if flags.unpremul {
        out.push_str(
            "fn sksl_unpremul(c: vec4<f32>) -> vec4<f32> {\n\
             \x20   if (c.a <= 1e-6) { return vec4<f32>(0.0); }\n\
             \x20   return vec4<f32>(c.rgb / c.a, c.a);\n\
             }\n\n",
        );
    }
    if flags.to_linear_srgb {
        out.push_str(
            "fn sksl_srgb_decode_ch(v: f32) -> f32 {\n\
             \x20   let a = abs(v);\n\
             \x20   let d = select(pow((a + 0.055) / 1.055, 2.4), a / 12.92, a <= 0.04045);\n\
             \x20   return select(d, -d, v < 0.0);\n\
             }\n\
             fn sksl_to_linear_srgb(c: vec3<f32>) -> vec3<f32> {\n\
             \x20   return vec3<f32>(sksl_srgb_decode_ch(c.r), sksl_srgb_decode_ch(c.g), sksl_srgb_decode_ch(c.b));\n\
             }\n\n",
        );
    }
    if flags.from_linear_srgb {
        out.push_str(
            "fn sksl_srgb_encode_ch(v: f32) -> f32 {\n\
             \x20   let a = abs(v);\n\
             \x20   let e = select(1.055 * pow(max(a, 0.0), 1.0 / 2.4) - 0.055, a * 12.92, a <= 0.0031308);\n\
             \x20   return select(e, -e, v < 0.0);\n\
             }\n\
             fn sksl_from_linear_srgb(c: vec3<f32>) -> vec3<f32> {\n\
             \x20   return vec3<f32>(sksl_srgb_encode_ch(c.r), sksl_srgb_encode_ch(c.g), sksl_srgb_encode_ch(c.b));\n\
             }\n\n",
        );
    }
    for (enabled, name, ty) in [
        (flags.mod_f, "sksl_mod_f", "f32"),
        (flags.mod_v2, "sksl_mod_v2", "vec2<f32>"),
        (flags.mod_v3, "sksl_mod_v3", "vec3<f32>"),
        (flags.mod_v4, "sksl_mod_v4", "vec4<f32>"),
    ] {
        if enabled {
            writeln!(
                out,
                "fn {name}(x: {ty}, y: {ty}) -> {ty} {{ return x - y * floor(x / y); }}\n"
            )
            .ok();
        }
    }
    if flags.diag_mat2 {
        out.push_str("fn sksl_diag_mat2(s: f32) -> mat2x2<f32> { return mat2x2<f32>(s, 0.0, 0.0, s); }\n\n");
    }
    if flags.diag_mat3 {
        out.push_str(
            "fn sksl_diag_mat3(s: f32) -> mat3x3<f32> {\n\
             \x20   return mat3x3<f32>(s, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, s);\n\
             }\n\n",
        );
    }
    if flags.diag_mat4 {
        out.push_str(
            "fn sksl_diag_mat4(s: f32) -> mat4x4<f32> {\n\
             \x20   return mat4x4<f32>(s, 0.0, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 0.0, s);\n\
             }\n\n",
        );
    }
    if flags.mat_comp_mult != 0 {
        for c in 2u8..=4 {
            for r in 2u8..=4 {
                let bit = 1u16 << ((c - 2) * 3 + (r - 2));
                if (flags.mat_comp_mult & bit) != 0 {
                    let ty = SkslType::Mat(c, r).wgsl_name();
                    write!(out, "fn sksl_mcm_{c}x{r}(a: {ty}, b: {ty}) -> {ty} {{ return {ty}(").ok();
                    for col in 0..c {
                        if col > 0 {
                            out.push_str(", ");
                        }
                        write!(out, "a[{col}] * b[{col}]").ok();
                    }
                    out.push_str("); }\n\n");
                }
            }
        }
    }
}

pub(super) fn emit_entry_points(out: &mut String, main_wgsl_name: &str) {
    out.push_str(
        "@vertex\n\
         fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {\n\
         \x20   let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;\n\
         \x20   let y = 1.0 - f32(vi & 2u) * 2.0;\n\
         \x20   return vec4<f32>(x, y, 0.0, 1.0);\n\
         }\n\n\
         @fragment\n\
         fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {\n\
         \x20   let canvas = sksl_u.sksl_origin_flags.xy + pos.xy;\n\
         \x20   let hp = vec3<f32>(canvas, 1.0);\n\
         \x20   let inv_w = dot(sksl_u.sksl_inv2.xyz, hp);\n\
         \x20   if (inv_w <= 1e-6) { return vec4<f32>(0.0); }\n\
         \x20   let local = vec2<f32>(dot(sksl_u.sksl_inv0.xyz, hp), dot(sksl_u.sksl_inv1.xyz, hp)) / inv_w;\n",
    );
    writeln!(out, "    return {main_wgsl_name}(local);\n}}").ok();
}

pub(super) fn uniform_read_expr(idx: usize, ty: SkslType) -> String {
    match ty {
        SkslType::Scalar(SkslScalar::Float | SkslScalar::Int) => format!("sksl_u.sk_u{idx}.x"),
        SkslType::Vec(2, SkslScalar::Float | SkslScalar::Int) => format!("sksl_u.sk_u{idx}.xy"),
        SkslType::Vec(3, SkslScalar::Float | SkslScalar::Int) => format!("sksl_u.sk_u{idx}.xyz"),
        SkslType::Vec(4, SkslScalar::Float | SkslScalar::Int) => format!("sksl_u.sk_u{idx}"),
        SkslType::Scalar(SkslScalar::Bool) => format!("(sksl_u.sk_u{idx}.x != 0u)"),
        SkslType::Vec(2, SkslScalar::Bool) => format!("(sksl_u.sk_u{idx}.xy != vec2<u32>(0u))"),
        SkslType::Vec(3, SkslScalar::Bool) => format!("(sksl_u.sk_u{idx}.xyz != vec3<u32>(0u))"),
        SkslType::Vec(4, SkslScalar::Bool) => format!("(sksl_u.sk_u{idx} != vec4<u32>(0u))"),
        SkslType::Mat(cols, rows) => {
            let sw = match rows {
                2 => ".xy",
                3 => ".xyz",
                _ => "",
            };
            let mut s = format!("{}(", ty.wgsl_name());
            for col in 0..cols {
                if col > 0 {
                    s.push_str(", ");
                }
                write!(s, "sksl_u.sk_u{idx}_c{col}{sw}").ok();
            }
            s.push(')');
            s
        }
        _ => "0.0".to_owned(),
    }
}
