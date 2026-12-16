//! Deterministic unit tests for WGSL `atan2` and `sign` lowering across SPIR-V 1.3
//! (`GLSL.std.450` `Atan2`, `FSign`, `SSign`), MSL, and HLSL SM 5.1.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::calls::{GLSL_ATAN2, GLSL_F_SIGN, GLSL_ROUND_EVEN, GLSL_S_SIGN, GLSL_SMOOTH_STEP};
use super::matrix::OP_CONSTANT_NULL;
use super::{
    DEC_ARRAY_STRIDE, DEC_OFFSET, OP_ACCESS_CHAIN, OP_CAPABILITY, OP_COMPOSITE_CONSTRUCT,
    OP_COMPOSITE_EXTRACT, OP_CONSTANT, OP_CONVERT_F_TO_S, OP_CONVERT_F_TO_U, OP_DECORATE,
    OP_EXT_INST, OP_F_UNORD_NOT_EQUAL, OP_FUNCTION, OP_FUNCTION_END, OP_IMAGE_FETCH,
    OP_IMAGE_QUERY_SIZE_LOD, OP_IMAGE_SAMPLE_EXPLICIT_LOD, OP_IMAGE_SAMPLE_IMPLICIT_LOD,
    OP_I_NOT_EQUAL, OP_LOAD, OP_MEMBER_DECORATE, OP_RETURN, OP_RETURN_VALUE, OP_SELECT, OP_STORE,
    OP_SWITCH, OP_TYPE_FLOAT, OP_TYPE_IMAGE, OP_TYPE_INT, OP_TYPE_POINTER, OP_TYPE_RUNTIME_ARRAY,
    OP_TYPE_VECTOR, OP_TYPE_VOID, OP_VARIABLE, OP_VECTOR_SHUFFLE, SC_FUNCTION, SC_STORAGE_BUFFER,
    SPIRV_MAGIC, SPIRV_VERSION_1_3, SpvOptions,
};
use crate::wgsl::tests::{verify_hlsl_with_fxc, verify_msl_with_xcrun, verify_spirv_with_spirv_val};
use crate::wgsl::{
    HlslOptions, MslOptions, compile_to_hlsl, compile_to_msl, compile_to_spv, parse_and_validate,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodedType {
    F32,
    I32,
    U32,
    VecF32(u32),
    VecI32(u32),
    VecU32(u32),
}

struct ExtInstInfo {
    result_ty: Option<DecodedType>,
    ext_set: u32,
    opcode: u32,
    operands: Vec<u32>,
}

struct SpvInspection {
    ext_insts: Vec<ExtInstInfo>,
    /// Maps an `OpLoad` SSA result ID back to the uniform struct member index it loaded.
    loaded_member_index: HashMap<u32, u32>,
    /// All SPIR-V opcodes emitted in the module.
    opcodes: Vec<u16>,
    types: HashMap<u32, DecodedType>,
}

fn inspect_spv(words: &[u32]) -> SpvInspection {
    assert!(words.len() >= 10, "SPIR-V binary too short: {} words", words.len());
    assert_eq!(words[0], SPIRV_MAGIC, "bad SPIR-V magic");
    assert_eq!(words[1], SPIRV_VERSION_1_3, "expected SPIR-V 1.3 header");
    assert!(words[3] > 1, "SPIR-V ID bound must exceed 1");
    assert_eq!(words[4], 0, "SPIR-V reserved schema word must be 0");

    let mut types: HashMap<u32, DecodedType> = HashMap::new();
    let mut const_vals: HashMap<u32, u32> = HashMap::new();
    let mut ptr_member: HashMap<u32, u32> = HashMap::new();
    let mut loaded_member_index: HashMap<u32, u32> = HashMap::new();
    let mut ext_insts = Vec::new();
    let mut opcodes = Vec::new();

    let mut idx = 5usize;
    while idx < words.len() {
        let header = words[idx];
        let op = (header & 0xFFFF) as u16;
        let wc = (header >> 16) as usize;
        assert!(wc >= 1 && idx + wc <= words.len(), "malformed SPIR-V instruction at word {idx}");
        opcodes.push(op);
        let inst = &words[idx..idx + wc];
        match op {
            OP_TYPE_FLOAT if wc >= 3 && inst[2] == 32 => {
                types.insert(inst[1], DecodedType::F32);
            }
            OP_TYPE_INT if wc >= 4 && inst[2] == 32 => {
                let ty = if inst[3] == 1 { DecodedType::I32 } else { DecodedType::U32 };
                types.insert(inst[1], ty);
            }
            OP_TYPE_VECTOR if wc >= 4 => {
                let vec_ty = match types.get(&inst[2]) {
                    Some(DecodedType::F32) => Some(DecodedType::VecF32(inst[3])),
                    Some(DecodedType::I32) => Some(DecodedType::VecI32(inst[3])),
                    Some(DecodedType::U32) => Some(DecodedType::VecU32(inst[3])),
                    _ => None,
                };
                if let Some(ty) = vec_ty {
                    types.insert(inst[1], ty);
                }
            }
            OP_CONSTANT if wc >= 4 => {
                const_vals.insert(inst[2], inst[3]);
            }
            OP_ACCESS_CHAIN if wc >= 5 => {
                if let Some(&member) = const_vals.get(&inst[4]) {
                    ptr_member.insert(inst[2], member);
                }
            }
            OP_LOAD if wc >= 4 => {
                if let Some(&member) = ptr_member.get(&inst[3]) {
                    loaded_member_index.insert(inst[2], member);
                }
            }
            OP_EXT_INST if wc >= 6 => {
                ext_insts.push(ExtInstInfo {
                    result_ty: types.get(&inst[1]).copied(),
                    ext_set: inst[3],
                    opcode: inst[4],
                    operands: inst[5..].to_vec(),
                });
            }
            _ => {}
        }
        idx += wc;
    }

    SpvInspection { ext_insts, loaded_member_index, opcodes, types }
}

const ATAN2_SHADER: &str = r#"
struct Atan2In {
    x: f32,
    y: f32,
    vx: vec2<f32>,
    vy: vec2<f32>,
    _pad_xy: vec2<f32>,
    v3x: vec3<f32>,
    _pad0: f32,
    v3y: vec3<f32>,
    _pad1: f32,
    v4x: vec4<f32>,
    v4y: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Atan2In;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u), 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    let a1 = atan2(u.y, u.x);
    let a2 = atan2(u.vy, u.vx);
    let a3 = atan2(u.v3y, u.v3x);
    let a4 = atan2(u.v4y, u.v4x);
    return vec4<f32>(a1 + a2.x + a3.x, a2.y + a3.y, a3.z + a4.z, a4.w);
}
"#;

const SIGN_SHADER: &str = r#"
struct SignIn {
    sf: f32,
    si: i32,
    vf2: vec2<f32>,
    vi2: vec2<i32>,
    _pad0: vec2<u32>,
    vf3: vec3<f32>,
    _pad1: f32,
    vi3: vec3<i32>,
    _pad2: i32,
    vf4: vec4<f32>,
    vi4: vec4<i32>,
};

@group(0) @binding(0) var<uniform> u: SignIn;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u), 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    let sf = sign(u.sf);
    let sf2 = sign(u.vf2);
    let sf3 = sign(u.vf3);
    let sf4 = sign(u.vf4);
    let si = sign(u.si);
    let si2 = sign(u.vi2);
    let si3 = sign(u.vi3);
    let si4 = sign(u.vi4);
    let fi2 = vec2<f32>(si2);
    let fi3 = vec3<f32>(si3);
    let fi4 = vec4<f32>(si4);
    return vec4<f32>(
        sf + f32(si) + sf2.x + fi2.x,
        sf2.y + fi2.y + sf3.y + fi3.y,
        sf3.z + fi3.z + sf4.z + fi4.z,
        sf4.w + fi4.w,
    );
}
"#;

#[test]
fn atan2_scalar_and_vector_emit_glsl_atan2_preserving_y_x_order() {
    assert_eq!(GLSL_ATAN2, 25);

    let spv = compile_to_spv(ATAN2_SHADER, &SpvOptions::default())
        .expect("atan2 shader must compile to SPIR-V");
    let info = inspect_spv(&spv);

    let atan2_insts: Vec<&ExtInstInfo> = info
        .ext_insts
        .iter()
        .filter(|e| e.ext_set == 1 && e.opcode == GLSL_ATAN2)
        .collect();
    assert_eq!(atan2_insts.len(), 4, "expected 4 GLSL.std.450 Atan2 instructions");

    assert_eq!(atan2_insts[0].result_ty, Some(DecodedType::F32));
    assert_eq!(atan2_insts[1].result_ty, Some(DecodedType::VecF32(2)));
    assert_eq!(atan2_insts[2].result_ty, Some(DecodedType::VecF32(3)));
    assert_eq!(atan2_insts[3].result_ty, Some(DecodedType::VecF32(4)));

    // Verify exact WGSL (y, x) operand order: Atan2In.y is member 1, Atan2In.x is member 0.
    assert_eq!(atan2_insts[0].operands.len(), 2);
    assert_eq!(info.loaded_member_index.get(&atan2_insts[0].operands[0]), Some(&1));
    assert_eq!(info.loaded_member_index.get(&atan2_insts[0].operands[1]), Some(&0));

    // Atan2In.vy is member 3, Atan2In.vx is member 2.
    assert_eq!(atan2_insts[1].operands.len(), 2);
    assert_eq!(info.loaded_member_index.get(&atan2_insts[1].operands[0]), Some(&3));
    assert_eq!(info.loaded_member_index.get(&atan2_insts[1].operands[1]), Some(&2));

    let msl = compile_to_msl(ATAN2_SHADER, &MslOptions::default())
        .expect("atan2 shader must compile to MSL");
    assert!(msl.source.contains("atan2(u.y, u.x)"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("atan2(u.vy, u.vx)"), "MSL:\n{}", msl.source);
    assert!(!msl.source.contains("_rune_sign"), "MSL should omit sign helpers when unused");

    let hlsl = compile_to_hlsl(ATAN2_SHADER, &HlslOptions::default())
        .expect("atan2 shader must compile to HLSL");
    assert!(hlsl.source.contains("const float a1 = atan2(u.y, u.x);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 a2 = atan2(u.vy, u.vx);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 a3 = atan2(u.v3y, u.v3x);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float4 a4 = atan2(u.v4y, u.v4x);"), "HLSL:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("_rune_sign"), "HLSL should omit sign helpers when unused");

    verify_spirv_with_spirv_val("atan2_scalar_and_vector", &spv);
    verify_msl_with_xcrun("atan2_scalar_and_vector", &msl.source);
    verify_hlsl_with_fxc("atan2_scalar_and_vector", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn sign_float_and_signed_int_scalar_and_vector_emit_fsign_and_ssign() {
    assert_eq!(GLSL_F_SIGN, 6);
    assert_eq!(GLSL_S_SIGN, 7);

    let spv = compile_to_spv(SIGN_SHADER, &SpvOptions::default())
        .expect("sign shader must compile to SPIR-V");
    let info = inspect_spv(&spv);

    let fsign_types: Vec<Option<DecodedType>> = info
        .ext_insts
        .iter()
        .filter(|e| e.ext_set == 1 && e.opcode == GLSL_F_SIGN)
        .map(|e| e.result_ty)
        .collect();
    assert_eq!(
        fsign_types,
        [
            Some(DecodedType::F32),
            Some(DecodedType::VecF32(2)),
            Some(DecodedType::VecF32(3)),
            Some(DecodedType::VecF32(4)),
        ],
        "expected GLSL.std.450 FSign (6) for scalar and vec2/3/4<f32>"
    );

    let ssign_types: Vec<Option<DecodedType>> = info
        .ext_insts
        .iter()
        .filter(|e| e.ext_set == 1 && e.opcode == GLSL_S_SIGN)
        .map(|e| e.result_ty)
        .collect();
    assert_eq!(
        ssign_types,
        [
            Some(DecodedType::I32),
            Some(DecodedType::VecI32(2)),
            Some(DecodedType::VecI32(3)),
            Some(DecodedType::VecI32(4)),
        ],
        "expected GLSL.std.450 SSign (7) for scalar and vec2/3/4<i32>"
    );

    // Unsigned integers are invalid for WGSL sign() and must fail cleanly rather than emit SSign.
    let bad_u32 = r#"
        @group(0) @binding(0) var<uniform> u: vec4<u32>;
        @fragment fn fs() -> @location(0) vec4<f32> {
            let bad = sign(u.x);
            return vec4<f32>(f32(bad), 0.0, 0.0, 1.0);
        }
    "#;
    assert!(compile_to_spv(bad_u32, &SpvOptions::default()).is_err());

    let msl = compile_to_msl(SIGN_SHADER, &MslOptions::default())
        .expect("sign shader must compile to MSL");
    assert!(msl.source.contains("inline int _rune_sign(int x)"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("inline int2 _rune_sign(int2 x)"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("_rune_sign(u.sf)"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("_rune_sign(u.vi2)"), "MSL:\n{}", msl.source);

    let hlsl = compile_to_hlsl(SIGN_SHADER, &HlslOptions::default())
        .expect("sign shader must compile to HLSL");
    assert!(hlsl.source.contains("const float sf = _rune_sign(u.sf);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 sf3 = _rune_sign(u.vf3);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const int si = _rune_sign(u.si);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const int2 si2 = _rune_sign(u.vi2);"), "HLSL:\n{}", hlsl.source);

    verify_spirv_with_spirv_val("sign_float_and_signed_int", &spv);
    verify_msl_with_xcrun("sign_float_and_signed_int", &msl.source);
    verify_hlsl_with_fxc("sign_float_and_signed_int", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn desktop_clip_wgsl_with_egg_and_office_shaders_compile_across_spv_msl_hlsl() {
    let clip_wgsl = include_str!("../../../../rune-render/src/shaders/clip.wgsl");

    let egg_with_clip = format!(
        "{clip_wgsl}\n{}",
        r#"
struct Slot {
    frame: vec4<f32>,
    clip: vec4<f32>,
    fade: vec4<u32>,
    flags: vec4<f32>,
    dest: vec4<f32>,
};
@group(0) @binding(0) var<uniform> slot: Slot;
@group(0) @binding(1) var layer_tex: texture_2d<f32>;
@group(0) @binding(2) var layer_sampler: sampler;

struct Dist {
    d: f32,
    g: vec2<f32>,
};

fn sd_para(p: vec2<f32>, o: vec2<f32>, e1: vec2<f32>, e2: vec2<f32>) -> Dist {
    let n1 = normalize(vec2<f32>(e1.y, -e1.x));
    let n2 = normalize(vec2<f32>(e2.y, -e2.x));
    let q = p - (o + (e1 + e2) * 0.5);
    let a1 = dot(q, n1);
    let a2 = dot(q, n2);
    let d1 = abs(a1) - abs(dot(e2, n1)) * 0.5;
    let d2 = abs(a2) - abs(dot(e1, n2)) * 0.5;
    var out: Dist;
    if (d1 > d2) {
        out.d = d1;
        out.g = n1 * sign(a1);
    } else {
        out.d = d2;
        out.g = n2 * sign(a2);
    }
    return out;
}

fn erf2(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    var r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    r = r * r;
    return s - s / (r * r);
}

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> Out {
    let corner = vec2<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u));
    var o: Out;
    o.pos = vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
    o.uv = corner * slot.flags.yz;
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let texel = textureSample(layer_tex, layer_sampler, i.uv);
    let dist = sd_para(i.uv, vec2<f32>(-1.0, -1.0), vec2<f32>(2.0, 0.0), vec2<f32>(0.5, 1.5));
    let e = erf2(dist.g);
    let alpha = clip_alpha(i.pos.xy + slot.frame.xy, slot.clip, slot.fade);
    return vec4<f32>(texel.rgb * (0.5 + 0.5 * e.x), texel.a * alpha);
}
"#
    );

    let spv = compile_to_spv(&egg_with_clip, &SpvOptions::default())
        .expect("CLIP_WGSL + egg shader must compile to SPIR-V");
    let info = inspect_spv(&spv);
    assert!(
        info.ext_insts.iter().any(|e| e.ext_set == 1 && e.opcode == GLSL_ATAN2),
        "CLIP_WGSL sd_continuous must emit GLSL.std.450 Atan2 (25)"
    );
    assert!(
        info.ext_insts
            .iter()
            .any(|e| e.ext_set == 1 && e.opcode == GLSL_F_SIGN && e.result_ty == Some(DecodedType::F32)),
        "sd_para must emit scalar FSign (6)"
    );
    assert!(
        info.ext_insts
            .iter()
            .any(|e| e.ext_set == 1 && e.opcode == GLSL_F_SIGN && e.result_ty == Some(DecodedType::VecF32(2))),
        "erf2 must emit vec2 FSign (6)"
    );

    let msl = compile_to_msl(&egg_with_clip, &MslOptions::default())
        .expect("CLIP_WGSL + egg shader must compile to MSL");
    assert!(msl.source.contains("atan2(v.y, v.x)"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("_rune_sign(x)"), "MSL:\n{}", msl.source);

    let hlsl = compile_to_hlsl(&egg_with_clip, &HlslOptions::default())
        .expect("CLIP_WGSL + egg shader must compile to HLSL");
    assert!(hlsl.source.contains("atan2(v.y, v.x)"), "HLSL:\n{}", hlsl.source);
    assert!(
        hlsl.source.contains("const float2 s = _rune_sign(x);"),
        "HLSL must preserve float2 type for `let s = sign(x)` in erf2:\n{}",
        hlsl.source
    );

    verify_spirv_with_spirv_val("desktop_clip_and_egg", &spv);
    verify_msl_with_xcrun("desktop_clip_and_egg", &msl.source);
    verify_hlsl_with_fxc("desktop_clip_and_egg", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn sign_rejects_unsigned_scalar_and_vector_in_shared_validator() {
    let scalar_u32 = r#"
        @group(0) @binding(0) var<uniform> u: vec4<u32>;
        @fragment fn fs() -> @location(0) vec4<f32> {
            let bad = sign(u.x);
            return vec4<f32>(f32(bad), 0.0, 0.0, 1.0);
        }
    "#;
    let vec_u32 = r#"
        @group(0) @binding(0) var<uniform> u: vec4<u32>;
        @fragment fn fs() -> @location(0) vec4<f32> {
            let bad = sign(u.xy);
            return vec4<f32>(vec2<f32>(bad), 0.0, 1.0);
        }
    "#;

    for (label, src) in [("scalar_u32", scalar_u32), ("vec_u32", vec_u32)] {
        let err = match parse_and_validate(src) {
            Err(e) => e,
            Ok(_) => panic!("{label}: validator must reject unsigned sign()"),
        };
        assert!(
            err.message.contains("sign()"),
            "{label}: unexpected validator error: {err}"
        );
        assert!(compile_to_spv(src, &SpvOptions::default()).is_err());
        assert!(compile_to_msl(src, &MslOptions::default()).is_err());
        assert!(compile_to_hlsl(src, &HlslOptions::default()).is_err());
    }
}

#[test]
fn atan2_mixed_abstract_int_operands_coerce_directly_to_float_and_infer_hlsl_float() {
    let src = r#"
struct In {
    x: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var<uniform> u: In;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u), 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    let a = atan2(1, u.x);
    let b = atan2(vec2(1, 1), vec2f(0.5, 0.5));
    return vec4<f32>(a, b.x, b.y, 1.0);
}
"#;

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("mixed abstract-int atan2 shader must compile to SPIR-V");
    let info = inspect_spv(&spv);
    let atan2_types: Vec<Option<DecodedType>> = info
        .ext_insts
        .iter()
        .filter(|e| e.ext_set == 1 && e.opcode == GLSL_ATAN2)
        .map(|e| e.result_ty)
        .collect();
    assert_eq!(atan2_types, [Some(DecodedType::F32), Some(DecodedType::VecF32(2))]);
    assert!(
        !info.opcodes.contains(&OP_CONVERT_F_TO_S) && !info.opcodes.contains(&OP_CONVERT_F_TO_U),
        "atan2(vec2(1, 1), vec2f(0.5, 0.5)) must coerce directly to float without truncating float RHS to int"
    );

    let msl = compile_to_msl(src, &MslOptions::default())
        .expect("mixed abstract-int atan2 shader must compile to MSL");
    assert!(msl.source.contains("atan2(1, u.x)"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("atan2(float2(1, 1), float2(0.5f, 0.5f))"), "MSL:\n{}", msl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default())
        .expect("mixed abstract-int atan2 shader must compile to HLSL");
    assert!(
        hlsl.source.contains("const float a = atan2(1, u.x);"),
        "HLSL must infer `float` (not `int`) for `let a = atan2(1, u.x)`:\n{}",
        hlsl.source
    );
    assert!(
        hlsl.source.contains("const float2 b = atan2(float2(1, 1), float2(0.5, 0.5));"),
        "HLSL must infer `float2` for `let b = atan2(vec2(1, 1), vec2f(0.5, 0.5))`:\n{}",
        hlsl.source
    );

    verify_spirv_with_spirv_val("atan2_mixed_abstract_int", &spv);
    verify_msl_with_xcrun("atan2_mixed_abstract_int", &msl.source);
    verify_hlsl_with_fxc("atan2_mixed_abstract_int", &hlsl.source, &hlsl.entry_points);
}

pub(super) fn for_each_spv_inst(words: &[u32], mut f: impl FnMut(u16, &[u32])) {
    let mut idx = 5usize;
    while idx < words.len() {
        let header = words[idx];
        let op = (header & 0xFFFF) as u16;
        let wc = (header >> 16) as usize;
        assert!(wc >= 1 && idx + wc <= words.len(), "malformed SPIR-V instruction at word {idx}");
        f(op, &words[idx..idx + wc]);
        idx += wc;
    }
}

#[test]
fn const_expr_local_arrays_and_zero_value_ctors_pass_spirv_val() {
    let src = r#"
const LEN: u32 = 2u + 1u;

struct Leaf {
    a: vec2f,
    b: array<u32, 2>,
}

@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;
@group(0) @binding(1) var<uniform> u: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    var local_named: array<f32, LEN>;
    local_named[0u] = 1.0;
    var local_expr: array<u32, 2 * 2>;
    local_expr[3u] = 4u;

    let z_f = f32();
    let z_h = f16();
    let z_u = u32();
    let z_i = i32();
    let z_b = bool();
    let z_v2 = vec2f();
    let z_v3 = vec3<u32>();
    let z_v4 = vec4i();
    let z_vb = vec2<bool>();
    let z_s = Leaf();
    let z_a = array<f32, LEN>();
    var z_ae = array<Leaf, 1 + 1>();

    let bf = bool(u.x);
    let bi = bool(i32(u.y));
    let bu = bool(u32(u.z));
    let hb = f16(bf);
    let bh = bool(hb);
    let vb_f = vec2<f32>(vec2<bool>(bf, bu));
    let vf_b = vec2<bool>(vb_f);

    let s0 = local_named[0u] + z_f + f32(z_h) + z_v2.x + z_s.a.y + z_a[0u] + z_ae[1u].a.x;
    let s1 = f32(local_expr[3u] + z_u + z_v3.y + z_s.b[0u] + z_ae[0u].b[1u] + u32(bi));
    let s2 = f32(z_i + z_v4.w + i32(bu));
    let s3 = f32(z_b) + f32(any(z_vb)) + f32(bf) + f32(bh) + f32(any(vf_b));
    out = vec4f(s0, s1, s2, s3);
}
"#;

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("const-expr local arrays, zero ctors, and bool casts must compile to SPIR-V");
    let info = inspect_spv(&spv);
    assert!(
        !info.opcodes.contains(&OP_TYPE_RUNTIME_ARRAY),
        "fixed local arrays must never emit OpTypeRuntimeArray"
    );
    assert!(info.opcodes.contains(&OP_CONSTANT_NULL), "expected OpConstantNull for zero composites");
    assert!(info.opcodes.contains(&OP_SELECT), "expected OpSelect for bool -> numeric cast");
    assert!(info.opcodes.contains(&OP_I_NOT_EQUAL), "expected OpINotEqual for int -> bool cast");
    assert!(
        info.opcodes.contains(&OP_F_UNORD_NOT_EQUAL),
        "expected OpFUnordNotEqual for float -> bool cast"
    );
    for_each_spv_inst(&spv, |op, inst| {
        if op == OP_COMPOSITE_CONSTRUCT {
            assert!(inst.len() > 3, "must never emit 0-constituent OpCompositeConstruct");
        }
    });
    verify_spirv_with_spirv_val("const_expr_local_arrays_and_zero_ctors", &spv);

    for (label, bad_stmt) in [
        ("zero_len_var", "var bad: array<f32, 0>;"),
        ("zero_expr_ctor", "let bad = array<f32, 1 - 1>();"),
        ("unsized_ctor", "let bad = array<f32>();"),
    ] {
        let bad_src = format!("@compute @workgroup_size(1) fn cs_main() {{ {bad_stmt} }}");
        assert!(
            compile_to_spv(&bad_src, &SpvOptions::default()).is_err(),
            "{label}: invalid array length or unsized zero ctor must fail SPIR-V emission"
        );
    }
}

#[test]
fn strided_storage_and_uniform_struct_arrays_and_shadowed_globals_pass_spirv_val() {
    let src = r#"
struct Inner {
    mats: array<mat3x2f, 2>,
    pad: vec4f,
}

struct Packet {
    vals: array<vec4f, 2>,
    mats: array<mat3x2f, 2>,
    grid: array<array<vec4f, 2>, 2>,
    inner: Inner,
    flag: u32,
}

@group(0) @binding(0) var<uniform> u_pkt: Packet;
@group(0) @binding(1) var<storage, read_write> pkt: Packet;
@group(0) @binding(2) var<storage, read_write> raw_arr: array<vec4f, 2>;
@group(0) @binding(3) var<uniform> raw_mats: array<mat3x2f, 2>;
@group(0) @binding(4) var<storage, read_write> out: array<f32>;

fn read_shadow(u_pkt: Packet) -> f32 {
    return u_pkt.vals[0u].x + u_pkt.inner.pad.y;
}

@compute @workgroup_size(1)
fn cs_main() {
    let copy_u = u_pkt;
    let copy_s = pkt;
    let u_mats = u_pkt.mats;
    let s_mats = pkt.mats;
    let rm = raw_mats;
    let ra = raw_arr;
    pkt = copy_u;
    pkt.mats = u_mats;
    pkt.vals = copy_s.vals;
    pkt.grid = copy_u.grid;
    pkt.flag += 1u;
    pkt.mats[0u] += s_mats[1u];
    raw_arr = ra;
    var sum = read_shadow(copy_u) + rm[1u][0u].x;
    if (pkt.flag > 0u) {
        var pkt = Packet();
        pkt.flag = 7u;
        pkt.vals[0u] = vec4f(1.0, 2.0, 3.0, 4.0);
        pkt.mats = s_mats;
        pkt = copy_u;
        let u_pkt = Packet();
        sum += pkt.vals[0u].x + f32(pkt.flag) + u_pkt.vals[0u].y;
    }
    out[0u] = sum;
}
"#;

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("strided block arrays and shadowed globals must compile to SPIR-V");
    let _ = inspect_spv(&spv);

    let mut offset_structs = HashSet::new();
    let mut stride_arrays = HashSet::new();
    let mut ptr_info: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut val_ty: HashMap<u32, u32> = HashMap::new();
    let mut saw_block_struct_store = false;
    let mut saw_strided_array_store = false;
    let mut saw_fn_plain_store = false;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_MEMBER_DECORATE if inst.len() >= 4 && inst[3] == DEC_OFFSET => {
            offset_structs.insert(inst[1]);
        }
        OP_DECORATE if inst.len() >= 3 && inst[2] == DEC_ARRAY_STRIDE => {
            stride_arrays.insert(inst[1]);
        }
        OP_TYPE_POINTER if inst.len() >= 4 => {
            ptr_info.insert(inst[1], (inst[2], inst[3]));
        }
        OP_VARIABLE | OP_COMPOSITE_CONSTRUCT | OP_CONSTANT_NULL if inst.len() >= 3 => {
            val_ty.insert(inst[2], inst[1]);
        }
        OP_ACCESS_CHAIN if inst.len() >= 4 => {
            let res_ty = inst[1];
            if let Some(&base_ty) = val_ty.get(&inst[3])
                && let (Some(&(base_sc, _)), Some(&(res_sc, _))) =
                    (ptr_info.get(&base_ty), ptr_info.get(&res_ty))
            {
                assert_eq!(base_sc, res_sc, "OpAccessChain storage class mismatch for shadowed local");
            }
            val_ty.insert(inst[2], res_ty);
        }
        OP_LOAD if inst.len() >= 4 => {
            if let Some(&pty) = val_ty.get(&inst[3])
                && let Some(&(_, pointee)) = ptr_info.get(&pty)
            {
                assert_eq!(pointee, inst[1], "OpLoad pointee/result type mismatch");
            }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_STORE if inst.len() >= 3 => {
            if let Some(&pty) = val_ty.get(&inst[1])
                && let Some(&(sc, pointee)) = ptr_info.get(&pty)
                && let Some(&obj_ty) = val_ty.get(&inst[2])
            {
                assert_eq!(pointee, obj_ty, "OpStore pointee/object type mismatch");
                if sc == SC_STORAGE_BUFFER && offset_structs.contains(&obj_ty) {
                    saw_block_struct_store = true;
                }
                if sc == SC_STORAGE_BUFFER && stride_arrays.contains(&obj_ty) {
                    saw_strided_array_store = true;
                }
                if sc == SC_FUNCTION
                    && !offset_structs.contains(&obj_ty)
                    && !stride_arrays.contains(&obj_ty)
                {
                    saw_fn_plain_store = true;
                }
            }
        }
        _ => {}
    });

    assert!(saw_block_struct_store, "expected decorated block struct store to storage buffer");
    assert!(saw_strided_array_store, "expected strided array store to storage buffer");
    assert!(saw_fn_plain_store, "expected plain store to shadowing Function local");
    verify_spirv_with_spirv_val("strided_block_arrays_and_shadowed_globals", &spv);
}

#[test]
fn non_void_helper_exhaustive_switch_and_const_case_selectors_pass_spirv_val() {
    let src = r#"
const NEG_ONE: i32 = -1i;
const POS_TWO: i32 = 2i;
const BASE_U: u32 = 10u;

struct Pick {
    v: vec2f,
    tag: i32,
}

fn classify_i(x: i32) -> Pick {
    switch (x) {
        case -3i: {
            return Pick(vec2f(-3.0, 0.0), -3i);
        }
        case NEG_ONE: {
            return Pick(vec2f(-1.0, 1.0), NEG_ONE);
        }
        case -POS_TWO: {
            return Pick(vec2f(-2.0, 2.0), -2i);
        }
        case NEG_ONE - 3i: {
            return Pick(vec2f(-4.0, 4.0), -4i);
        }
        case POS_TWO + 1i: {
            return Pick(vec2f(3.0, 3.0), 3i);
        }
        case 0i, default: {
            return Pick();
        }
    }
}

fn classify_u(x: u32) -> u32 {
    switch (x) {
        case BASE_U: {
            return 1u;
        }
        case BASE_U + 2u * 3u: {
            return 2u;
        }
        default: {
            return 3u;
        }
    }
}

fn with_break(x: i32) -> i32 {
    var acc: i32 = 0i;
    switch (x) {
        case 0i: {
            acc = 5i;
            break;
        }
        default: {
            return 9i;
        }
    }
    return acc;
}

fn void_exhaustive(x: i32) {
    switch (x) {
        case 0i: { return; }
        default: { return; }
    }
}

@group(0) @binding(0) var<uniform> params: vec4<i32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let p = classify_i(params.x);
    let u = classify_u(u32(params.y));
    let b = with_break(params.z);
    void_exhaustive(params.w);
    out = vec4f(p.v.x, f32(p.tag), f32(u), f32(b));
}
"#;

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("exhaustive non-void switches and const selectors must compile to SPIR-V");
    let _ = inspect_spv(&spv);

    let mut void_ty = None;
    let mut in_non_void_fn = false;
    let mut non_void_fn_returns = 0usize;
    let mut non_void_loads = 0usize;
    let mut switch_lits = HashSet::new();

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_VOID if inst.len() >= 2 => void_ty = Some(inst[1]),
        OP_FUNCTION if inst.len() >= 5 => {
            in_non_void_fn = Some(inst[1]) != void_ty;
            non_void_fn_returns = 0;
        }
        OP_FUNCTION_END => {
            if in_non_void_fn {
                assert!(non_void_fn_returns > 0, "non-void function must emit OpReturnValue");
            }
            in_non_void_fn = false;
        }
        OP_RETURN if in_non_void_fn => {
            panic!("non-void helper emitted bare OpReturn instead of OpReturnValue");
        }
        OP_RETURN_VALUE if in_non_void_fn => non_void_fn_returns += 1,
        OP_LOAD if in_non_void_fn => non_void_loads += 1,
        OP_SWITCH if inst.len() >= 3 => {
            for pair in inst[3..].chunks_exact(2) {
                switch_lits.insert(pair[0]);
            }
        }
        _ => {}
    });

    for expected in [
        (-4i32) as u32,
        (-3i32) as u32,
        (-2i32) as u32,
        (-1i32) as u32,
        0u32,
        3u32,
        10u32,
        16u32,
    ] {
        assert!(switch_lits.contains(&expected), "missing OpSwitch literal {expected:#x}");
    }
    assert!(non_void_loads > 0, "switch with break must still reach post-switch return load");
    verify_spirv_with_spirv_val("non_void_exhaustive_switch_const_selectors", &spv);

    for (label, bad_fn) in [
        ("neg_on_u32", "fn f(x: u32) -> u32 { switch (x) { case -1i: { return 1u; } default: { return 0u; } } }"),
        ("u32_max_on_i32", "fn f(x: i32) -> i32 { switch (x) { case 0xFFFFFFFFu: { return 1i; } default: { return 0i; } } }"),
    ] {
        let bad_src = format!("{bad_fn} @compute @workgroup_size(1) fn cs_main() {{}}");
        assert!(
            compile_to_spv(&bad_src, &SpvOptions::default()).is_err(),
            "{label}: mismatched switch selector signedness must fail SPIR-V emission"
        );
    }
}
#[test]
fn round_and_smoothstep_emit_round_even_and_smooth_step() {
    assert_eq!(GLSL_ROUND_EVEN, 2);
    assert_eq!(GLSL_SMOOTH_STEP, 49);
    let src = r#"
struct MathIn {
    x: f32, lo: f32, hi: f32, _p0: f32,
    v3: vec3<f32>, _p1: f32, v3a: vec3<f32>, _p2: f32, v3b: vec3<f32>, _p3: f32,
    v4: vec4<f32>,
}
@group(0) @binding(0) var<uniform> u: MathIn;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let rs: f32 = round(u.x);
    let rv: vec4<f32> = round(u.v4);
    let ss: f32 = smoothstep(u.lo, u.hi, u.x);
    let sv: vec3<f32> = smoothstep(u.v3a, u.v3b, u.v3);
    let sm: vec3<f32> = smoothstep(0.0, 1.0, u.v3);
    out[0u] = rs + rv.w + ss + sv.z + sm.x;
}"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("round/smoothstep compile");
    let info = inspect_spv(&spv);
    assert!(!info.ext_insts.iter().any(|e| e.ext_set == 1 && e.opcode == 1), "must not emit Round (1)");
    let rounds: Vec<_> = info.ext_insts.iter().filter(|e| e.ext_set == 1 && e.opcode == GLSL_ROUND_EVEN).map(|e| e.result_ty).collect();
    let smooths: Vec<_> = info.ext_insts.iter().filter(|e| e.ext_set == 1 && e.opcode == GLSL_SMOOTH_STEP).map(|e| e.result_ty).collect();
    assert_eq!(rounds, vec![Some(DecodedType::F32), Some(DecodedType::VecF32(4))]);
    assert_eq!(smooths, vec![Some(DecodedType::F32), Some(DecodedType::VecF32(3)), Some(DecodedType::VecF32(3))]);
    verify_spirv_with_spirv_val("round_and_smoothstep", &spv);
}

#[test]
fn texture_2d_array_sample_load_dims_and_layers_pass_spirv_val() {
    let src = r#"
@group(0) @binding(0) var ta_f: texture_2d_array<f32>;
@group(0) @binding(1) var ta_u: texture_2d_array<u32>;
@group(0) @binding(2) var ta_i: texture_2d_array<i32>;
@group(0) @binding(3) var smp: sampler;
fn helper_layers(t: texture_2d_array<u32>) -> u32 { return textureNumLayers(t); }
@fragment
fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = vec2<i32>(1, 2);
    let s0: vec4<f32> = textureSample(ta_f, smp, uv, 1);
    let s1: vec4<f32> = textureSample(ta_f, smp, uv, 1u, vec2<i32>(1, -1));
    let l0: vec4<f32> = textureSampleLevel(ta_f, smp, uv, 0, 1.0);
    let l1: vec4<f32> = textureSampleLevel(ta_f, smp, uv, 2, 0.5, vec2<i32>(-1, 0));
    let lf: vec4<f32> = textureLoad(ta_f, c, 0, 0);
    let lu: vec4<u32> = textureLoad(ta_u, c, 1u, 0);
    let li: vec4<i32> = textureLoad(ta_i, c, 2, 0);
    let d0: vec2<u32> = textureDimensions(ta_f);
    let d1: vec2<u32> = textureDimensions(ta_i, 1);
    let n: u32 = textureNumLayers(ta_f) + helper_layers(ta_u);
    return s0 + s1 + l0 + l1 + lf + vec4<f32>(f32(lu.x), f32(li.x), f32(d0.x + d1.y), f32(n));
}"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("texture_2d_array compile");
    let info = inspect_spv(&spv);
    let (mut has_iq, mut arr_elems, mut imp, mut exp, mut fetches) = (false, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut size_ids, mut shuffles, mut extracts) = (HashSet::new(), 0usize, 0usize);
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.get(1) == Some(&50) => has_iq = true,
        OP_TYPE_IMAGE if matches!(inst.get(3..9), Some([1, 0, 1, 0, 1, 0])) => arr_elems.push(info.types.get(&inst[2]).copied()),
        OP_IMAGE_SAMPLE_IMPLICIT_LOD => imp.push(inst.get(5).copied()),
        OP_IMAGE_SAMPLE_EXPLICIT_LOD => exp.push(inst.get(5).copied()),
        OP_IMAGE_FETCH if inst.len() >= 2 => fetches.push(info.types.get(&inst[1]).copied()),
        OP_IMAGE_QUERY_SIZE_LOD if inst.len() >= 5 => {
            assert_eq!(info.types.get(&inst[1]), Some(&DecodedType::VecU32(3)));
            size_ids.insert(inst[2]);
        }
        OP_VECTOR_SHUFFLE if inst.len() >= 7 && info.types.get(&inst[1]) == Some(&DecodedType::VecU32(2)) && size_ids.contains(&inst[3]) && matches!(inst.get(5..), Some([0, 1])) => shuffles += 1,
        OP_COMPOSITE_EXTRACT if inst.len() >= 5 && info.types.get(&inst[1]) == Some(&DecodedType::U32) && size_ids.contains(&inst[3]) && matches!(inst.get(4..), Some([2])) => extracts += 1,
        _ => {}
    });
    assert!(has_iq, "expected Capability ImageQuery (50)");
    assert_eq!(arr_elems, vec![Some(DecodedType::F32), Some(DecodedType::U32), Some(DecodedType::I32)]);
    assert_eq!(imp, vec![None, Some(0x08)]);
    assert_eq!(exp, vec![Some(0x02), Some(0x0A)]);
    assert_eq!(fetches, vec![Some(DecodedType::VecF32(4)), Some(DecodedType::VecU32(4)), Some(DecodedType::VecI32(4))]);
    assert_eq!((size_ids.len(), shuffles, extracts), (4, 2, 2));
    verify_spirv_with_spirv_val("texture_2d_array_builtins", &spv);
}
