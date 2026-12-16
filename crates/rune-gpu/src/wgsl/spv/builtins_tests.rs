//! Deterministic unit tests for WGSL `atan2` and `sign` lowering across SPIR-V 1.3
//! (`GLSL.std.450` `Atan2`, `FSign`, `SSign`), MSL, and HLSL SM 5.1.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::calls::{GLSL_ATAN2, GLSL_F_SIGN, GLSL_S_SIGN};
use super::{
    OP_ACCESS_CHAIN, OP_CONSTANT, OP_CONVERT_F_TO_S, OP_CONVERT_F_TO_U, OP_EXT_INST, OP_LOAD,
    OP_TYPE_FLOAT, OP_TYPE_INT, OP_TYPE_VECTOR, SPIRV_MAGIC, SPIRV_VERSION_1_3, SpvOptions,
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

    SpvInspection { ext_insts, loaded_member_index, opcodes }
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
        hlsl.source.contains("const float2 b = atan2(float2(1, 1), float2(0.5f, 0.5f));"),
        "HLSL must infer `float2` for `let b = atan2(vec2(1, 1), vec2f(0.5, 0.5))`:\n{}",
        hlsl.source
    );

    verify_spirv_with_spirv_val("atan2_mixed_abstract_int", &spv);
    verify_msl_with_xcrun("atan2_mixed_abstract_int", &msl.source);
    verify_hlsl_with_fxc("atan2_mixed_abstract_int", &hlsl.source, &hlsl.entry_points);
}