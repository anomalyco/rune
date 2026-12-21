//! Unit tests for native SPIR-V 1.3 `f16` emission (`SpvOptions::shader_f16 = true`) and
//! IEEE-754 binary16 constant encoding.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::builtins_tests::for_each_spv_inst;
use super::f16::{
    CAP_FLOAT16, CAP_STORAGE_BUFFER_16BIT_ACCESS, CAP_STORAGE_INPUT_OUTPUT_16,
    CAP_STORAGE_PUSH_CONSTANT_16, CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS, OP_F_CONVERT,
    f64_to_f16_bits,
};
use super::{
    DEC_ARRAY_STRIDE, DEC_MATRIX_STRIDE, OP_BITCAST, OP_CAPABILITY, OP_CONSTANT,
    OP_CONVERT_F_TO_S, OP_CONVERT_F_TO_U, OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_DECORATE,
    OP_DOT, OP_EXT_INST, OP_F_ADD, OP_F_MUL, OP_MEMBER_DECORATE, OP_TYPE_ARRAY, OP_TYPE_FLOAT,
    OP_TYPE_RUNTIME_ARRAY, OP_TYPE_VECTOR, SpvOptions,
};
use crate::compile_to_spv;
use crate::tests::verify_spirv_with_spirv_val;

fn native_opts() -> SpvOptions {
    SpvOptions { shader_f16: true, ..Default::default() }
}

#[test]
fn f64_to_f16_bits_covers_specials_subnormals_and_ties_to_even() {
    let cases = [
        (0.0_f64, 0x0000_u16),
        (-0.0_f64, 0x8000),
        (1.0, 0x3c00),
        (-1.0, 0xbc00),
        (2.0, 0x4000),
        (-2.0, 0xc000),
        (0.5, 0x3800),
        (1.5, 0x3e00),
        (65_504.0, 0x7bff),
        (65_519.0, 0x7bff),
        (65_520.0, 0x7c00),
        (-65_520.0, 0xfc00),
        (f64::INFINITY, 0x7c00),
        (f64::NEG_INFINITY, 0xfc00),
        (f64::from_bits((1023 - 14) << 52), 0x0400),
        (f64::from_bits((1023 - 24) << 52), 0x0001),
        (-f64::from_bits((1023 - 24) << 52), 0x8001),
        (f64::from_bits((1023 - 25) << 52), 0x0000),
        (f64::from_bits(((1023 - 25) << 52) | 1), 0x0001),
        (2048.25, 0x6800),
        (2049.0, 0x6800),
        (2050.0, 0x6801),
        (2051.0, 0x6802),
        (1.00048829, 0x3c01),
    ];
    for (val, want) in cases {
        assert_eq!(f64_to_f16_bits(val), want, "f64_to_f16_bits({val:?})");
    }
    assert_eq!(f64_to_f16_bits(f64::NAN) & 0x7fff, 0x7e00);
}

#[test]
fn native_f16_storage_constants_conversions_bitcasts_and_builtins_pass_spirv_val() {
    let src = r#"
enable f16;

@group(0) @binding(0) var<storage, read> src_h: array<f16>;
@group(0) @binding(1) var<storage, read_write> dst_v4: array<vec4<f16>>;
@group(0) @binding(2) var<storage, read_write> dst_f: array<f32>;

var<private> p_neg0: f16 = -0.0h;
var<private> p_sub: f16 = 0.00000005960464477539063h;

fn mac(a: f16, b: f16, c: f16) -> f16 {
    return fma(a, b, c);
}

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    let x: f16 = src_h[i];
    let c0: f16 = 0.0h;
    let cm0: f16 = -0.0h;
    let c1: f16 = 1.0h;
    let cm2: f16 = -2.0h;
    let v = vec4<f16>(x, c1, cm2, p_sub);
    let m = mac(x, c1, cm2) * c1 + p_neg0 + cm0 + c0;

    let wf: f32 = f32(m);
    let nh: f16 = f16(wf);
    let wu: u32 = u32(nh);
    let wi: i32 = i32(nh);
    let from_ui: f16 = f16(wu) + f16(wi);
    let wb: bool = bool(nh);
    let from_b: f16 = f16(wb);

    let packed: u32 = bitcast<u32>(vec2<f16>(nh, c1));
    let unpacked: vec2<f16> = bitcast<vec2<f16>>(packed);
    let p4: vec2<u32> = bitcast<vec2<u32>>(v);
    let u4: vec4<f16> = bitcast<vec4<f16>>(p4);
    let pf: u32 = pack2x16float(vec2<f32>(wf, 1.0));
    let uf: vec2<f32> = unpack2x16float(pf);

    let math_s: f16 = sin(abs(nh)) + sign(nh) + sqrt(saturate(nh))
        + clamp(min(nh, c1), c0, max(c1, from_b))
        + mix(c0, c1, 0.5h)
        + ldexp(c1, 2i)
        + dot(unpacked, vec2<f16>(1.0h, 0.5h))
        + length(unpacked);
    let cr: vec3<f16> = cross(vec3<f16>(1.0h, 0.0h, 0.0h), normalize(vec3<f16>(0.0h, 1.0h, 0.0h)));
    dst_v4[i] = u4 + vec4<f16>(math_s, from_ui, cr.z, 0.0h);
    dst_f[i] = wf + uf.x + uf.y;
}
"#;
    let spv = compile_to_spv(src, &native_opts()).expect("native f16 storage shader compiles");
    let mut caps = HashSet::new();
    let mut float_widths: HashMap<u32, u32> = HashMap::new();
    let mut vec_types: Vec<(u32, u32, u32)> = Vec::new();
    let mut rt_arrays: HashMap<u32, u32> = HashMap::new();
    let mut array_strides: HashMap<u32, u32> = HashMap::new();
    let mut f16_consts: HashSet<u32> = HashSet::new();
    let mut opcodes = HashSet::new();
    let mut pack_half_count = 0usize;

    for_each_spv_inst(&spv, |op, inst| {
        opcodes.insert(op);
        match op {
            OP_CAPABILITY if inst.len() >= 2 => { caps.insert(inst[1]); }
            OP_TYPE_FLOAT if inst.len() >= 3 => { float_widths.insert(inst[1], inst[2]); }
            OP_TYPE_VECTOR if inst.len() >= 4 => vec_types.push((inst[1], inst[2], inst[3])),
            OP_TYPE_RUNTIME_ARRAY if inst.len() >= 3 => { rt_arrays.insert(inst[1], inst[2]); }
            OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_ARRAY_STRIDE => {
                array_strides.insert(inst[1], inst[3]);
            }
            OP_CONSTANT if inst.len() >= 4 => {
                if float_widths.get(&inst[1]) == Some(&16) {
                    assert!(inst[3] <= 0xffff, "f16 OpConstant must be zero-extended: 0x{:08x}", inst[3]);
                    f16_consts.insert(inst[3]);
                }
            }
            OP_EXT_INST if inst.len() >= 5 && inst[3] == 1 && inst[4] == 58 => {
                pack_half_count += 1;
            }
            _ => {}
        }
    });

    assert!(caps.contains(&CAP_FLOAT16), "missing Float16 capability");
    assert!(caps.contains(&CAP_STORAGE_BUFFER_16BIT_ACCESS), "missing StorageBuffer16BitAccess");
    assert!(!caps.contains(&CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS));
    assert!(!caps.contains(&CAP_STORAGE_PUSH_CONSTANT_16));
    assert!(!caps.contains(&CAP_STORAGE_INPUT_OUTPUT_16));

    let f16_id = *float_widths.iter().find(|&(_, &w)| w == 16).expect("missing OpTypeFloat 16").0;
    let f16_rt_stride = rt_arrays
        .iter()
        .find(|&(_, &elem)| elem == f16_id)
        .and_then(|(arr, _)| array_strides.get(arr))
        .copied();
    assert_eq!(f16_rt_stride, Some(2), "array<f16> must have ArrayStride 2");
    assert!(array_strides.values().any(|&s| s == 8), "array<vec4<f16>> must have ArrayStride 8");
    assert!(vec_types.iter().any(|&(_, elem, lanes)| elem == f16_id && lanes == 4), "missing vec4<f16>");

    for bits in [0x0000_u32, 0x8000, 0x3c00, 0xc000, 0x0001] {
        assert!(f16_consts.contains(&bits), "missing f16 OpConstant 0x{bits:04x}; got {f16_consts:x?}");
    }
    for req in [
        OP_F_CONVERT,
        OP_CONVERT_F_TO_U,
        OP_CONVERT_F_TO_S,
        OP_CONVERT_U_TO_F,
        OP_CONVERT_S_TO_F,
        OP_BITCAST,
        OP_F_ADD,
        OP_F_MUL,
        OP_DOT,
    ] {
        assert!(opcodes.contains(&req), "missing expected opcode {req}");
    }
    // Only the explicit `pack2x16float` call emits PackHalf2x16; `bitcast` uses `OpBitcast`.
    assert_eq!(pack_half_count, 1, "expected exactly 1 PackHalf2x16 (from pack2x16float)");

    verify_spirv_with_spirv_val("native_f16_storage_and_ops", &spv);
}

#[test]
fn native_f16_uniform_workgroup_matrices_and_immediate_pass_spirv_val() {
    let src = r#"
enable f16;

struct Uniforms {
    s: f16,
    v2: vec2<f16>,
    v3: vec3<f16>,
    v4: vec4<f16>,
    m22: mat2x2<f16>,
    m23: mat2x3<f16>,
    m24: mat2x4<f16>,
    arr: array<f16, 4>,
}

struct Storage {
    m22: mat2x2<f16>,
    m33: mat3x3<f16>,
    data: array<f16>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var<storage, read_write> st: Storage;
var<workgroup> wg: array<f16, 8>;
var<immediate> pc: vec2<f16>;

@compute @workgroup_size(1)
fn cs_main() {
    let mv: vec2<f16> = u.m22 * u.v2;
    let tr: mat3x2<f16> = transpose(u.m23);
    let det: f16 = determinant(u.m22);
    let scaled: mat2x2<f16> = mat2x2<f16>(1.0h, 0.0h, 0.0h, 1.0h) * 2.0h;
    let wide: mat2x2<f32> = mat2x2<f32>(scaled);
    wg[0] = u.s + pc.x + pc.y + u.arr[1] + mv.x + tr[0].x + det + f16(wide[0].x) + u.v3.z + u.v4.w;
    workgroupBarrier();
    st.m22 = scaled;
    st.data[0] = wg[0] + st.m33[0].x;
}
"#;
    let spv = compile_to_spv(src, &native_opts()).expect("native f16 uniform/matrix shader compiles");
    let mut caps = HashSet::new();
    let mut mat_strides = HashSet::new();
    let mut arr_strides: HashMap<u32, u32> = HashMap::new();
    let mut fixed_arr_ids = HashSet::new();
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 => { caps.insert(inst[1]); }
        OP_TYPE_ARRAY if inst.len() >= 2 => { fixed_arr_ids.insert(inst[1]); }
        OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_ARRAY_STRIDE => {
            arr_strides.insert(inst[1], inst[3]);
        }
        OP_MEMBER_DECORATE if inst.len() >= 5 && inst[3] == DEC_MATRIX_STRIDE => {
            mat_strides.insert(inst[4]);
        }
        _ => {}
    });
    assert!(caps.contains(&CAP_FLOAT16));
    assert!(caps.contains(&CAP_STORAGE_BUFFER_16BIT_ACCESS));
    assert!(caps.contains(&CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS));
    assert!(caps.contains(&CAP_STORAGE_PUSH_CONSTANT_16));
    assert!(!caps.contains(&CAP_STORAGE_INPUT_OUTPUT_16));
    assert!(mat_strides.contains(&4), "mat2x2<f16> in storage must have MatrixStride 4");
    assert!(mat_strides.contains(&8), "mat3x3<f16> in storage must have MatrixStride 8");
    assert!(
        fixed_arr_ids.iter().filter_map(|id| arr_strides.get(id)).any(|&s| s == 16),
        "uniform array<f16, 4> must keep std140 ArrayStride 16; got {arr_strides:?}"
    );
    assert!(arr_strides.values().any(|&s| s == 2), "storage array<f16> must have ArrayStride 2");
    verify_spirv_with_spirv_val("native_f16_uniform_matrices_immediate", &spv);
}

#[test]
fn native_f16_interstage_io_and_workgroup_only_capabilities() {
    let io_src = r#"
enable f16;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f16>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    return VsOut(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec2<f16>(f16(idx), 0.5h));
}

@fragment
fn fs_main(@location(0) uv: vec2<f16>) -> @location(0) vec4<f32> {
    return vec4<f32>(f32(uv.x), f32(uv.y), 0.0, 1.0);
}
"#;
    let io_spv = compile_to_spv(io_src, &native_opts()).expect("native f16 IO shader compiles");
    let mut io_caps = HashSet::new();
    for_each_spv_inst(&io_spv, |op, inst| {
        if op == OP_CAPABILITY && inst.len() >= 2 { io_caps.insert(inst[1]); }
    });
    assert!(io_caps.contains(&CAP_FLOAT16));
    assert!(io_caps.contains(&CAP_STORAGE_INPUT_OUTPUT_16));
    verify_spirv_with_spirv_val("native_f16_interstage_io", &io_spv);

    let wg_src = r#"
enable f16;
var<workgroup> wg: array<f16, 4>;
@compute @workgroup_size(1)
fn cs_main() {
    wg[0] = 1.0h;
}
"#;
    let wg_spv = compile_to_spv(wg_src, &native_opts()).expect("workgroup-only f16 compiles");
    let mut wg_caps = HashSet::new();
    for_each_spv_inst(&wg_spv, |op, inst| {
        if op == OP_CAPABILITY && inst.len() >= 2 { wg_caps.insert(inst[1]); }
    });
    assert!(wg_caps.contains(&CAP_FLOAT16));
    assert!(!wg_caps.contains(&CAP_STORAGE_BUFFER_16BIT_ACCESS));
    assert!(!wg_caps.contains(&CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS));
    assert!(!wg_caps.contains(&CAP_STORAGE_PUSH_CONSTANT_16));
    assert!(!wg_caps.contains(&CAP_STORAGE_INPUT_OUTPUT_16));
    verify_spirv_with_spirv_val("native_f16_workgroup_only", &wg_spv);
}

#[test]
fn f32_only_shader_is_byte_identical_with_shader_f16_enabled() {
    let src = r#"
struct U { m: mat3x2<f32>, v: vec4<f32> }
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = u.m * u.v.xyz;
    out[id.x] = p.x + p.y + sin(u.v.w);
}
"#;
    let off = compile_to_spv(src, &SpvOptions::default()).expect("f32 default compiles");
    let on = compile_to_spv(src, &native_opts()).expect("f32 with shader_f16 compiles");
    assert_eq!(off, on, "non-f16 SPIR-V output must stay byte-for-byte identical");
    for_each_spv_inst(&on, |op, inst| {
        if op == OP_CAPABILITY && inst.len() >= 2 {
            assert_ne!(inst[1], CAP_FLOAT16, "f32-only shader must not emit Float16");
            assert_ne!(inst[1], CAP_STORAGE_BUFFER_16BIT_ACCESS);
            assert_ne!(inst[1], CAP_UNIFORM_AND_STORAGE_BUFFER_16BIT_ACCESS);
        }
    });
}

#[test]
fn module_f16_const_avoids_double_rounding_through_f32() {
    let src = r#"
enable f16;
const H_LIT = 1.00048829h;
const H_TYPED: f16 = 1.00048829;
const H_CAST = f16(1.00048829);
const H_EXPR: f16 = 1.0 + 0.00048829;
override H_OVR = 1.00048829h;
@group(0) @binding(0) var<storage, read_write> out: array<f16>;

@compute @workgroup_size(1)
fn cs_main() {
    out[0] = H_LIT + H_TYPED + H_CAST + H_EXPR + H_OVR;
}
"#;
    let spv = compile_to_spv(src, &native_opts()).expect("f16 const shader compiles");
    let mut float_widths: HashMap<u32, u32> = HashMap::new();
    let mut f16_consts: HashSet<u32> = HashSet::new();
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 => { float_widths.insert(inst[1], inst[2]); }
        OP_CONSTANT if inst.len() >= 4 && float_widths.get(&inst[1]) == Some(&16) => {
            f16_consts.insert(inst[3]);
        }
        _ => {}
    });
    assert_eq!(f16_consts, HashSet::from([0x3c01]), "1.00048829h must not double-round to 0x3c00");
    verify_spirv_with_spirv_val("module_f16_const_no_double_rounding", &spv);
}

#[test]
fn typed_f32_local_abstract_int_is_byte_identical_with_shader_f16() {
    let src = r#"
const CV: vec2<f32> = vec2(1, 2);
@group(0) @binding(0) var<storage, read_write> out: array<f32>;

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let x: f32 = 1 + 2;
    _ = x;
    _ = CV;
    out[id.x] = 0.0;
}
"#;
    let off = compile_to_spv(src, &SpvOptions::default()).expect("default compiles");
    let on = compile_to_spv(src, &native_opts()).expect("shader_f16 compiles");
    assert_eq!(off, on, "typed f32 local and const must stay byte-identical with shader_f16");
    for_each_spv_inst(&on, |op, _| {
        assert_ne!(op, OP_CONVERT_S_TO_F, "unexpected OpConvertSToF for typed f32 local");
    });
}

#[test]
fn loop_continuing_sees_post_break_half_var_in_logical_half_env() {
    let src = r#"
enable f16;
const x = vec2<f32>(1.0, 2.0);
@group(0) @binding(0) var<storage, read_write> out: u32;

@compute @workgroup_size(1)
fn cs_main() {
    loop {
        break;
        var x: vec2h;
        continuing {
            let bits = bitcast<u32>(x);
            out = bits;
        }
    }
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("continuing block must match AST-scoped vec2h var over module f32 const");
    let mut pack_half = 0usize;
    for_each_spv_inst(&spv, |op, inst| {
        if op == OP_EXT_INST && inst.len() >= 5 && inst[3] == 1 && inst[4] == 58 {
            pack_half += 1;
        }
    });
    assert_eq!(pack_half, 1, "expected PackHalf2x16 for bitcast<u32>(x) of shadowed vec2h");
}
