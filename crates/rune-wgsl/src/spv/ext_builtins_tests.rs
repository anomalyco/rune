//! Deterministic SPIR-V 1.3 regression tests for extended float math, `quantizeToF16`, integer bit
//! builtins, compute control barriers, scalar-returning `StorageBuffer` atomics, and depth-compare,
//! bias, gradient, and `textureNumLevels` image builtins.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::ext_builtins::{
    GLSL_ACOS, GLSL_ACOSH, GLSL_ASIN, GLSL_ASINH, GLSL_ATANH, GLSL_COSH, GLSL_DEGREES,
    GLSL_DISTANCE, GLSL_EXP2, GLSL_FACE_FORWARD, GLSL_FIND_I_LSB, GLSL_FIND_S_MSB,
    GLSL_FIND_U_MSB, GLSL_FMA, GLSL_LDEXP, GLSL_LOG2, GLSL_RADIANS, GLSL_REFLECT, GLSL_REFRACT,
    GLSL_STEP, GLSL_TAN, GLSL_TANH, GLSL_TRUNC, MEM_SEM_NONE, MEM_SEM_STORAGE, MEM_SEM_TEXTURE,
    MEM_SEM_WORKGROUP, OP_ATOMIC_AND, OP_ATOMIC_EXCHANGE, OP_ATOMIC_I_ADD, OP_ATOMIC_I_SUB,
    OP_ATOMIC_LOAD, OP_ATOMIC_OR, OP_ATOMIC_S_MAX, OP_ATOMIC_S_MIN, OP_ATOMIC_STORE,
    OP_ATOMIC_U_MAX, OP_ATOMIC_U_MIN, OP_ATOMIC_XOR, OP_BIT_COUNT, OP_BIT_FIELD_INSERT,
    OP_BIT_FIELD_S_EXTRACT, OP_BIT_FIELD_U_EXTRACT, OP_BIT_REVERSE, OP_CONTROL_BARRIER,
    OP_QUANTIZE_TO_F16, SCOPE_DEVICE, SCOPE_WORKGROUP,
};
use super::super::builtins_tests::for_each_spv_inst;
use super::super::texture::{
    IMG_OP_BIAS, IMG_OP_CONST_OFFSET, IMG_OP_GRAD, IMG_OP_LOD, OP_IMAGE_DREF_GATHER,
    OP_IMAGE_GATHER, OP_IMAGE_QUERY_LEVELS, OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD,
    OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD,
};
use super::super::{
    OP_CAPABILITY, OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT,
    OP_CONSTANT_COMPOSITE, OP_CONVERT_S_TO_F, OP_EXT_INST, OP_I_EQUAL, OP_IMAGE_FETCH,
    OP_IMAGE_QUERY_SIZE_LOD, OP_IMAGE_SAMPLE_EXPLICIT_LOD, OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_LOAD,
    OP_SAMPLED_IMAGE, OP_SELECT, OP_TYPE_BOOL,
    OP_TYPE_FLOAT, OP_TYPE_IMAGE, OP_TYPE_INT, OP_TYPE_SAMPLED_IMAGE, OP_TYPE_VECTOR,
    OP_VECTOR_SHUFFLE, SpvOptions,
};
use super::{GLSL_F_CLAMP, GLSL_U_MIN};
use crate::compile_to_spv;
use crate::tests::verify_spirv_with_spirv_val;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TyKind {
    Bool,
    I32,
    U32,
    F32,
    VecBool(u32),
    VecI32(u32),
    VecU32(u32),
    VecF32(u32),
}

struct TypeTable {
    types: HashMap<u32, TyKind>,
    val_ty: HashMap<u32, u32>,
    const_u32: HashMap<u32, u32>,
}

impl TypeTable {
    fn from_spv(words: &[u32]) -> Self {
        let mut types = HashMap::new();
        let mut val_ty = HashMap::new();
        let mut const_u32 = HashMap::new();
        for_each_spv_inst(words, |op, inst| match op {
            OP_TYPE_BOOL if inst.len() >= 2 => {
                types.insert(inst[1], TyKind::Bool);
            }
            OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 => {
                types.insert(inst[1], if inst[3] == 1 { TyKind::I32 } else { TyKind::U32 });
            }
            OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => {
                types.insert(inst[1], TyKind::F32);
            }
            OP_TYPE_VECTOR if inst.len() >= 4 => {
                let vk = match types.get(&inst[2]) {
                    Some(TyKind::Bool) => Some(TyKind::VecBool(inst[3])),
                    Some(TyKind::I32) => Some(TyKind::VecI32(inst[3])),
                    Some(TyKind::U32) => Some(TyKind::VecU32(inst[3])),
                    Some(TyKind::F32) => Some(TyKind::VecF32(inst[3])),
                    _ => None,
                };
                if let Some(k) = vk {
                    types.insert(inst[1], k);
                }
            }
            OP_CONSTANT if inst.len() >= 4 => {
                val_ty.insert(inst[2], inst[1]);
                const_u32.insert(inst[2], inst[3]);
            }
            OP_LOAD
            | OP_COMPOSITE_CONSTRUCT
            | OP_COMPOSITE_EXTRACT
            | OP_VECTOR_SHUFFLE
            | OP_CONVERT_S_TO_F
            | OP_EXT_INST
            | OP_I_EQUAL
            | OP_SELECT
                if inst.len() >= 3 =>
            {
                val_ty.insert(inst[2], inst[1]);
            }
            _ => {}
        });
        Self { types, val_ty, const_u32 }
    }

    fn kind_of(&self, ty_id: u32) -> Option<TyKind> {
        self.types.get(&ty_id).copied()
    }

    fn val_kind(&self, val_id: u32) -> Option<TyKind> {
        self.val_ty.get(&val_id).and_then(|t| self.types.get(t)).copied()
    }
}

#[test]
fn extended_float_builtins_and_quantize_pass_spirv_val() {
    assert_eq!(GLSL_TRUNC, 3);
    assert_eq!(GLSL_RADIANS, 11);
    assert_eq!(GLSL_DEGREES, 12);
    assert_eq!(GLSL_TAN, 15);
    assert_eq!(GLSL_ASIN, 16);
    assert_eq!(GLSL_ACOS, 17);
    assert_eq!(GLSL_COSH, 20);
    assert_eq!(GLSL_TANH, 21);
    assert_eq!(GLSL_ASINH, 22);
    assert_eq!(GLSL_ACOSH, 23);
    assert_eq!(GLSL_ATANH, 24);
    assert_eq!(GLSL_EXP2, 29);
    assert_eq!(GLSL_LOG2, 30);
    assert_eq!(GLSL_F_CLAMP, 43);
    assert_eq!(GLSL_STEP, 48);
    assert_eq!(GLSL_FMA, 50);
    assert_eq!(GLSL_LDEXP, 53);
    assert_eq!(GLSL_DISTANCE, 67);
    assert_eq!(GLSL_FACE_FORWARD, 70);
    assert_eq!(GLSL_REFLECT, 71);
    assert_eq!(GLSL_REFRACT, 72);
    assert_eq!(OP_QUANTIZE_TO_F16, 116);

    let src = r#"
enable f16;
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<uniform> v: vec4<f32>;
@group(0) @binding(2) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let x = u.x;
    let u1 = trunc(x) + radians(x) + degrees(x) + tan(x) + asin(x) + acos(x)
        + cosh(x) + tanh(x) + asinh(x) + acosh(x) + atanh(x) + exp2(x) + log2(x);
    let sat_s = saturate(x) + saturate(1);
    let sat_v = saturate(u.xyz);
    let q_s = quantizeToF16(x);
    let q_v = quantizeToF16(u.xy);
    let st = step(0.5, x) + step(u.xy, v.xy).x;
    let ds = distance(x, v.x) + distance(u.xyz, v.xyz);
    let fm = fma(x, v.x, 1.0) + fma(u.xyz, v.xyz, vec3<f32>(1.0)).y;
    let rf = reflect(u.xyz, v.xyz);
    let ff = faceForward(u.xyz, v.xyz, vec3<f32>(0.0, 1.0, 0.0));
    let rr = refract(u.xyz, v.xyz, 0.75);
    let ld_s = ldexp(x, 2i);
    let ld_v = ldexp(u.xy, vec2<i32>(1, -1));

    let h: f16 = f16(x);
    let vh2: vec2<f16> = vec2<f16>(u.xy);
    let vh3: vec3<f16> = vec3<f16>(u.xyz);
    let hf: f16 = radians(h) + saturate(vh2).x + distance(vh2, vh2) + length(vh2)
        + ldexp(vh2, vec2<i32>(1, 0)).y + refract(vh3, vh3, h).z + fma(h, h, 1.0h);

    out = vec4<f32>(
        u1 + sat_s + q_s + st + ds + fm + ld_s + f32(hf),
        sat_v.x + q_v.x + rf.x + ff.x + rr.x + ld_v.x,
        sat_v.y + q_v.y + rf.y + ff.y + rr.y + ld_v.y,
        sat_v.z + rf.z + ff.z + rr.z,
    );
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("extended float math compiles");
    let tbl = TypeTable::from_spv(&spv);
    let mut ext_seen = HashSet::new();
    let mut quantize_count = 0usize;
    let mut refract_count = 0usize;
    let mut ldexp_count = 0usize;
    let mut dist_count = 0usize;
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 => {
            assert_eq!(inst[2], 32, "widened f16 must emit 32-bit OpTypeFloat");
        }
        OP_QUANTIZE_TO_F16 if inst.len() >= 4 => {
            quantize_count += 1;
            assert!(matches!(tbl.kind_of(inst[1]), Some(TyKind::F32 | TyKind::VecF32(2))));
        }
        OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 => {
            ext_seen.insert(inst[4]);
            match inst[4] {
                GLSL_REFRACT => {
                    refract_count += 1;
                    assert_eq!(inst.len(), 8);
                    assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::VecF32(3)));
                    assert_eq!(tbl.val_kind(inst[7]), Some(TyKind::F32), "refract eta must be scalar");
                }
                GLSL_LDEXP => {
                    ldexp_count += 1;
                    assert_eq!(inst.len(), 7);
                    match tbl.kind_of(inst[1]) {
                        Some(TyKind::F32) => assert_eq!(tbl.val_kind(inst[6]), Some(TyKind::I32)),
                        Some(TyKind::VecF32(2)) => {
                            assert_eq!(tbl.val_kind(inst[6]), Some(TyKind::VecI32(2)));
                        }
                        other => panic!("unexpected ldexp result type {other:?}"),
                    }
                }
                GLSL_DISTANCE => {
                    dist_count += 1;
                    assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::F32));
                }
                _ => {}
            }
        }
        _ => {}
    });
    for req in [
        GLSL_TRUNC, GLSL_RADIANS, GLSL_DEGREES, GLSL_TAN, GLSL_ASIN, GLSL_ACOS, GLSL_COSH,
        GLSL_TANH, GLSL_ASINH, GLSL_ACOSH, GLSL_ATANH, GLSL_EXP2, GLSL_LOG2, GLSL_F_CLAMP,
        GLSL_STEP, GLSL_FMA, GLSL_LDEXP, GLSL_DISTANCE, GLSL_FACE_FORWARD, GLSL_REFLECT,
        GLSL_REFRACT,
    ] {
        assert!(ext_seen.contains(&req), "missing GLSL.std.450 opcode {req}");
    }
    assert_eq!(quantize_count, 2);
    assert_eq!(refract_count, 2);
    assert_eq!(ldexp_count, 3);
    assert_eq!(dist_count, 3);
    verify_spirv_with_spirv_val("extended_float_builtins_and_quantize", &spv);

    let ok_q = "@compute @workgroup_size(1) fn f() { let a: f32 = quantizeToF16(1) + quantizeToF16(1.5); let b: vec2<f32> = quantizeToF16(vec2(1, 2)); _ = a + b.x; }";
    let ok_q_spv = compile_to_spv(ok_q, &SpvOptions::default()).expect("quantizeToF16 abstract args must pass");
    verify_spirv_with_spirv_val("quantize_to_f16_abstract", &ok_q_spv);
    for (label, bad_q) in [
        ("quantizeToF16(f16)", "enable f16; @compute @workgroup_size(1) fn f() { _ = quantizeToF16(1.0h); }"),
        ("quantizeToF16(vec2h)", "enable f16; @compute @workgroup_size(1) fn f() { _ = quantizeToF16(vec2h(1.0h, 2.0h)); }"),
        ("quantizeToF16(i32)", "@compute @workgroup_size(1) fn f() { _ = quantizeToF16(1i); }"),
        ("quantizeToF16(u32)", "@compute @workgroup_size(1) fn f() { _ = quantizeToF16(1u); }"),
        ("quantizeToF16(vec2<i32>)", "@compute @workgroup_size(1) fn f() { _ = quantizeToF16(vec2<i32>(1, 2)); }"),
        ("quantizeToF16(vec2<u32>)", "@compute @workgroup_size(1) fn f() { _ = quantizeToF16(vec2<u32>(1u, 2u)); }"),
        ("quantizeToF16(let i32)", "@compute @workgroup_size(1) fn f() { let v: i32 = 1; _ = quantizeToF16(v); }"),
        ("quantizeToF16(const i32)", "const CI: i32 = 1; @compute @workgroup_size(1) fn f() { _ = quantizeToF16(CI); }"),
        ("quantizeToF16(const vec2i)", "const CV = vec2<i32>(1, 2); @compute @workgroup_size(1) fn f() { _ = quantizeToF16(CV); }"),
    ] {
        let err = compile_to_spv(bad_q, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains("f32"), "{label}: {err}");
    }
    assert!(
        compile_to_spv("@compute @workgroup_size(1) fn f() { let _x: i32 = quantizeToF16(1); }", &SpvOptions::default()).is_err(),
        "quantizeToF16(1) must return f32, not i32"
    );
}

#[test]
fn integer_bit_builtins_clamp_and_zero_guard_pass_spirv_val() {
    assert_eq!(OP_BIT_FIELD_INSERT, 201);
    assert_eq!(OP_BIT_FIELD_S_EXTRACT, 202);
    assert_eq!(OP_BIT_FIELD_U_EXTRACT, 203);
    assert_eq!(OP_BIT_REVERSE, 204);
    assert_eq!(OP_BIT_COUNT, 205);
    assert_eq!(GLSL_FIND_I_LSB, 73);
    assert_eq!(GLSL_FIND_S_MSB, 74);
    assert_eq!(GLSL_FIND_U_MSB, 75);

    let src = r#"
struct In { vi: vec2<i32>, vu: vec2<u32>, i: i32, u: u32 }
struct Out { vi: vec2<i32>, vu: vec2<u32>, i: i32, u: u32 }
@group(0) @binding(0) var<storage, read> inp: In;
@group(0) @binding(1) var<storage, read_write> out: Out;

@compute @workgroup_size(1)
fn cs_main() {
    let i0 = inp.i;
    let u0 = inp.u;
    let vi = inp.vi;
    let vu = inp.vu;
    out.i = countOneBits(i0) + reverseBits(i0) + firstTrailingBit(i0) + firstLeadingBit(i0)
        + countTrailingZeros(i0) + countLeadingZeros(i0)
        + extractBits(i0, 4u, 8u) + insertBits(i0, 3i, 28u, 16u);
    out.u = countOneBits(u0) + reverseBits(u0) + firstTrailingBit(u0) + firstLeadingBit(u0)
        + countTrailingZeros(u0) + countLeadingZeros(u0)
        + extractBits(u0, 40u, 10u) + extractBits(u0, 4, 8) + insertBits(u0, 5u, 2u, 6u);
    out.vi = countOneBits(vi) + reverseBits(vi) + firstTrailingBit(vi) + firstLeadingBit(vi)
        + countTrailingZeros(vi) + countLeadingZeros(vi)
        + extractBits(vi, 1u, 12u) + insertBits(vi, vec2<i32>(1, -1), 0u, 4u);
    out.vu = countOneBits(vu) + reverseBits(vu) + firstTrailingBit(vu) + firstLeadingBit(vu)
        + countTrailingZeros(vu) + countLeadingZeros(vu)
        + extractBits(vu, 2u, 12u) + insertBits(vu, vec2<u32>(7u, 9u), 3u, 5u);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("integer bit builtins compile");
    let tbl = TypeTable::from_spv(&spv);
    let (mut bc, mut br, mut bfi, mut bfs, mut bfu) = (0, 0, 0, 0, 0);
    let (mut lsb, mut smsb, mut umsb, mut umin_32) = (0, 0, 0, 0);
    let (mut sel_scalar, mut sel_vec2) = (0, 0);
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_BIT_COUNT => bc += 1,
        OP_BIT_REVERSE => br += 1,
        OP_BIT_FIELD_INSERT if inst.len() == 7 => {
            bfi += 1;
            assert_eq!(tbl.val_kind(inst[5]), Some(TyKind::U32));
            assert_eq!(tbl.val_kind(inst[6]), Some(TyKind::U32));
        }
        OP_BIT_FIELD_S_EXTRACT if inst.len() == 6 => {
            bfs += 1;
            assert!(matches!(tbl.kind_of(inst[1]), Some(TyKind::I32 | TyKind::VecI32(2))));
            assert_eq!(tbl.val_kind(inst[4]), Some(TyKind::U32));
            assert_eq!(tbl.val_kind(inst[5]), Some(TyKind::U32));
        }
        OP_BIT_FIELD_U_EXTRACT if inst.len() == 6 => {
            bfu += 1;
            assert!(matches!(tbl.kind_of(inst[1]), Some(TyKind::U32 | TyKind::VecU32(2))));
            assert_eq!(tbl.val_kind(inst[4]), Some(TyKind::U32));
            assert_eq!(tbl.val_kind(inst[5]), Some(TyKind::U32));
        }
        OP_SELECT if inst.len() == 6 => match tbl.val_kind(inst[3]) {
            Some(TyKind::Bool) => sel_scalar += 1,
            Some(TyKind::VecBool(2)) => sel_vec2 += 1,
            other => panic!("unexpected OpSelect condition type {other:?}"),
        },
        OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 => match inst[4] {
            GLSL_FIND_I_LSB => lsb += 1,
            GLSL_FIND_S_MSB => smsb += 1,
            GLSL_FIND_U_MSB => umsb += 1,
            GLSL_U_MIN if inst.len() == 7 && tbl.const_u32.get(&inst[6]) == Some(&32) => {
                umin_32 += 1;
            }
            _ => {}
        },
        _ => {}
    });
    assert_eq!((bc, br, bfi, bfs, bfu), (4, 4, 4, 2, 3));
    assert_eq!((lsb, smsb, umsb), (8, 2, 6));
    assert_eq!(umin_32, 9, "each extractBits/insertBits call must clamp offset against 32u");
    assert_eq!((sel_scalar, sel_vec2), (4, 4));
    verify_spirv_with_spirv_val("integer_bit_builtins", &spv);

    // Signed countLeadingZeros must lower via FindUMsb (never FindSMsb) so negative i32 gives 0.
    let clz_i = r#"
@group(0) @binding(0) var<storage, read_write> out: vec2<i32>;
@compute @workgroup_size(1)
fn cs_main() {
    let s: i32 = countLeadingZeros(-1i);
    let v: vec2<i32> = countLeadingZeros(vec2<i32>(0i, -2i));
    out = v + vec2<i32>(s, s);
}
"#;
    let clz_spv = compile_to_spv(clz_i, &SpvOptions::default()).expect("signed clz compiles");
    let (mut saw_s, mut saw_u) = (0, 0);
    for_each_spv_inst(&clz_spv, |op, inst| {
        if op == OP_EXT_INST && inst.len() >= 6 && inst[3] == 1 {
            if inst[4] == GLSL_FIND_S_MSB { saw_s += 1; }
            if inst[4] == GLSL_FIND_U_MSB { saw_u += 1; }
        }
    });
    assert_eq!((saw_s, saw_u), (0, 2));
    verify_spirv_with_spirv_val("signed_clz_uses_find_umsb", &clz_spv);
}

#[test]
fn barriers_and_storage_atomics_pass_spirv_val() {
    assert_eq!(OP_CONTROL_BARRIER, 224);
    assert_eq!(OP_ATOMIC_LOAD, 227);
    assert_eq!(OP_ATOMIC_STORE, 228);
    assert_eq!(OP_ATOMIC_EXCHANGE, 229);
    assert_eq!(OP_ATOMIC_I_ADD, 234);
    assert_eq!(OP_ATOMIC_I_SUB, 235);
    assert_eq!(OP_ATOMIC_S_MIN, 236);
    assert_eq!(OP_ATOMIC_U_MIN, 237);
    assert_eq!(OP_ATOMIC_S_MAX, 238);
    assert_eq!(OP_ATOMIC_U_MAX, 239);
    assert_eq!(OP_ATOMIC_AND, 240);
    assert_eq!(OP_ATOMIC_OR, 241);
    assert_eq!(OP_ATOMIC_XOR, 242);
    assert_eq!((SCOPE_DEVICE, SCOPE_WORKGROUP, MEM_SEM_NONE), (1, 2, 0));
    assert_eq!((MEM_SEM_STORAGE, MEM_SEM_WORKGROUP, MEM_SEM_TEXTURE), (0x48, 0x108, 0x808));

    let src = r#"
struct Buf {
    si: atomic<i32>,
    su: atomic<u32>,
    arr: array<atomic<i32>>,
}
@group(0) @binding(0) var<storage, read_write> buf: Buf;
@group(0) @binding(1) var<storage, read_write> bare_u: atomic<u32>;
@group(0) @binding(2) var<storage, read> ro_u: atomic<u32>;

@compute @workgroup_size(1)
fn cs_main() {
    workgroupBarrier();
    storageBarrier();
    textureBarrier();

    atomicStore(&buf.si, -4i);
    let li: i32 = atomicLoad(&buf.si);
    let ai: i32 = atomicAdd(&buf.si, 2i) + atomicSub(&buf.si, 1i)
        + atomicMin(&buf.si, -10i) + atomicMax(&buf.si, 10i)
        + atomicAnd(&buf.si, 7i) + atomicOr(&buf.si, 1i) + atomicXor(&buf.si, 3i)
        + atomicExchange(&buf.si, li);
    atomicStore(&buf.arr[0u], ai);

    atomicStore(&buf.su, 5u);
    let lu: u32 = atomicLoad(&buf.su) + atomicLoad(&ro_u);
    let au: u32 = atomicAdd(&buf.su, 1u) + atomicSub(&buf.su, 1u)
        + atomicMin(&buf.su, 9u) + atomicMax(&buf.su, 2u)
        + atomicAnd(&buf.su, 7u) + atomicOr(&buf.su, 1u) + atomicXor(&buf.su, 3u)
        + atomicExchange(&bare_u, lu);
    atomicStore(&bare_u, au);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("barriers & atomics compile");
    let tbl = TypeTable::from_spv(&spv);
    let mut barriers = Vec::new();
    let mut atomic_ops: HashMap<u16, Vec<Option<TyKind>>> = HashMap::new();
    let mut store_count = 0usize;
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CONTROL_BARRIER if inst.len() == 4 => {
            barriers.push((tbl.const_u32[&inst[1]], tbl.const_u32[&inst[2]], tbl.const_u32[&inst[3]]));
        }
        OP_ATOMIC_LOAD if inst.len() == 6 => {
            assert_eq!((tbl.const_u32[&inst[4]], tbl.const_u32[&inst[5]]), (1, 0));
            atomic_ops.entry(op).or_default().push(tbl.kind_of(inst[1]));
        }
        OP_ATOMIC_STORE if inst.len() == 5 => {
            assert_eq!((tbl.const_u32[&inst[2]], tbl.const_u32[&inst[3]]), (1, 0));
            store_count += 1;
        }
        OP_ATOMIC_EXCHANGE | OP_ATOMIC_I_ADD | OP_ATOMIC_I_SUB | OP_ATOMIC_S_MIN
        | OP_ATOMIC_U_MIN | OP_ATOMIC_S_MAX | OP_ATOMIC_U_MAX | OP_ATOMIC_AND | OP_ATOMIC_OR
        | OP_ATOMIC_XOR
            if inst.len() == 7 =>
        {
            assert_eq!((tbl.const_u32[&inst[4]], tbl.const_u32[&inst[5]]), (1, 0));
            atomic_ops.entry(op).or_default().push(tbl.kind_of(inst[1]));
        }
        _ => {}
    });
    assert_eq!(barriers, vec![(2, 2, 0x108), (2, 2, 0x48), (2, 2, 0x808)]);
    assert_eq!(store_count, 4);
    assert_eq!(atomic_ops[&OP_ATOMIC_S_MIN], vec![Some(TyKind::I32)]);
    assert_eq!(atomic_ops[&OP_ATOMIC_S_MAX], vec![Some(TyKind::I32)]);
    assert_eq!(atomic_ops[&OP_ATOMIC_U_MIN], vec![Some(TyKind::U32)]);
    assert_eq!(atomic_ops[&OP_ATOMIC_U_MAX], vec![Some(TyKind::U32)]);
    for op in [
        OP_ATOMIC_LOAD, OP_ATOMIC_EXCHANGE, OP_ATOMIC_I_ADD, OP_ATOMIC_I_SUB, OP_ATOMIC_AND,
        OP_ATOMIC_OR, OP_ATOMIC_XOR,
    ] {
        assert!(atomic_ops[&op].len() >= 2, "expected i32 and u32 emits for atomic opcode {op}");
    }
    verify_spirv_with_spirv_val("barriers_and_storage_atomics", &spv);

    let ok_bar_helper = "fn sync() { workgroupBarrier(); } @compute @workgroup_size(1) fn cs() { sync(); } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }";
    let ok_bar_spv = compile_to_spv(ok_bar_helper, &SpvOptions::default()).expect("compute-only barrier helper must pass");
    verify_spirv_with_spirv_val("barrier_helper_compute_only", &ok_bar_spv);
    for (label, bad, needle) in [
        ("barrier in frag", "@fragment fn fs() -> @location(0) vec4<f32> { workgroupBarrier(); return vec4<f32>(0.0); }", "only valid in compute shaders"),
        ("barrier in vert", "@vertex fn vs() -> @builtin(position) vec4<f32> { storageBarrier(); return vec4<f32>(0.0); }", "only valid in compute shaders"),
        ("barrier helper in frag", "fn sync() { workgroupBarrier(); } @fragment fn fs() -> @location(0) vec4<f32> { sync(); return vec4<f32>(0.0); }", "only valid in compute shaders"),
        ("barrier transitive helper in frag", "fn leaf() { workgroupBarrier(); } fn mid() { leaf(); } @fragment fn fs() -> @location(0) vec4<f32> { mid(); return vec4<f32>(0.0); }", "only valid in compute shaders"),
        ("barrier helper in vert", "fn sync() { storageBarrier(); } @vertex fn vs() -> @builtin(position) vec4<f32> { sync(); return vec4<f32>(0.0); }", "only valid in compute shaders"),
        ("barrier shared helper in compute+frag", "fn sync() { textureBarrier(); } @compute @workgroup_size(1) fn cs() { sync(); } @fragment fn fs() -> @location(0) vec4<f32> { sync(); return vec4<f32>(0.0); }", "only valid in compute shaders"),
        ("private atomic", "var<private> p: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicLoad(&p); }", ""),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}

#[test]
fn texture_compare_bias_grad_and_num_levels_pass_spirv_val() {
    assert_eq!(OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD, 89);
    assert_eq!(OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD, 90);
    assert_eq!(OP_IMAGE_DREF_GATHER, 97);
    assert_eq!(OP_IMAGE_QUERY_LEVELS, 106);
    assert_eq!((IMG_OP_BIAS, IMG_OP_LOD, IMG_OP_GRAD, IMG_OP_CONST_OFFSET), (0x01, 0x02, 0x04, 0x08));

    let frag_src = r#"
@group(0) @binding(0) var t2: texture_2d<f32>;
@group(0) @binding(1) var ta: texture_2d_array<f32>;
@group(0) @binding(2) var t2u: texture_2d<u32>;
@group(0) @binding(3) var d2: texture_depth_2d;
@group(0) @binding(4) var da: texture_depth_2d_array;
@group(0) @binding(5) var smp: sampler;
@group(0) @binding(6) var cmp: sampler_comparison;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.25, 0.75);
    let dx = vec2<f32>(0.01, 0.0);
    let dy = vec2<f32>(0.0, 0.01);
    let c0: f32 = textureSampleCompare(d2, cmp, uv, 0.5);
    let c1: f32 = textureSampleCompare(d2, cmp, uv, 0.5, vec2<i32>(1, -1));
    let c2: f32 = textureSampleCompare(da, cmp, uv, 0, 0.5);
    let c3: f32 = textureSampleCompare(da, cmp, uv, 1u, 0.5, vec2<i32>(-1, 1));
    let cl0: f32 = textureSampleCompareLevel(d2, cmp, uv, 0.5);
    let cl1: f32 = textureSampleCompareLevel(da, cmp, uv, 0, 0.5, vec2<i32>(1, 0));
    let g0: vec4<f32> = textureGatherCompare(d2, cmp, uv, 0.5);
    let g1: vec4<f32> = textureGatherCompare(da, cmp, uv, 0, 0.5, vec2<i32>(0, 1));
    let b0: vec4<f32> = textureSampleBias(t2, smp, uv, 1.0);
    let b1: vec4<f32> = textureSampleBias(ta, smp, uv, 0, -0.5, vec2<i32>(1, 1));
    let gr0: vec4<f32> = textureSampleGrad(t2, smp, uv, dx, dy);
    let gr1: vec4<f32> = textureSampleGrad(ta, smp, uv, 1, dx, dy, vec2<i32>(-1, 0));
    let lv: u32 = textureNumLevels(t2) + textureNumLevels(ta) + textureNumLevels(t2u)
        + textureNumLevels(d2) + textureNumLevels(da);
    return g0 + g1 + b0 + b1 + gr0 + gr1 + vec4<f32>(c0 + c1, c2 + c3, cl0 + cl1, f32(lv));
}
"#;
    let spv = compile_to_spv(frag_src, &SpvOptions::default()).expect("frag tex builtins compile");
    let tbl = TypeTable::from_spv(&spv);
    let mut img_depth_arr: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut si_img: HashMap<u32, u32> = HashMap::new();
    let mut load_ty: HashMap<u32, u32> = HashMap::new();
    let mut has_image_query = false;
    let mut dref_imp = 0usize;
    let mut dref_exp_masks = Vec::new();
    let mut dref_gather = 0usize;
    let mut bias_masks = Vec::new();
    let mut grad_masks = Vec::new();
    let mut levels = 0usize;
    let mut depth_si = 0usize;
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 && inst[1] == 50 => has_image_query = true,
        OP_TYPE_IMAGE if inst.len() >= 9 => {
            img_depth_arr.insert(inst[1], (inst[4], inst[5]));
        }
        OP_TYPE_SAMPLED_IMAGE if inst.len() >= 3 => {
            si_img.insert(inst[1], inst[2]);
        }
        OP_LOAD if inst.len() >= 4 => {
            load_ty.insert(inst[2], inst[1]);
        }
        OP_SAMPLED_IMAGE if inst.len() >= 5 => {
            let img_ty = si_img[&inst[1]];
            assert_eq!(img_ty, load_ty[&inst[3]], "OpSampledImage image type mismatch");
            if img_depth_arr[&img_ty].0 == 1 {
                depth_si += 1;
            }
        }
        OP_IMAGE_SAMPLE_DREF_IMPLICIT_LOD => {
            dref_imp += 1;
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::F32));
        }
        OP_IMAGE_SAMPLE_DREF_EXPLICIT_LOD if inst.len() >= 8 => {
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::F32));
            assert_eq!(tbl.const_u32.get(&inst[7]), Some(&0.0f32.to_bits()));
            dref_exp_masks.push(inst[6]);
        }
        OP_IMAGE_DREF_GATHER => {
            dref_gather += 1;
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::VecF32(4)));
        }
        OP_IMAGE_SAMPLE_IMPLICIT_LOD if inst.len() >= 7 => bias_masks.push(inst[5]),
        OP_IMAGE_SAMPLE_EXPLICIT_LOD if inst.len() >= 8 => grad_masks.push(inst[5]),
        OP_IMAGE_QUERY_LEVELS if inst.len() == 4 => {
            levels += 1;
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::U32));
        }
        _ => {}
    });
    assert!(has_image_query);
    assert_eq!(depth_si, 8);
    assert_eq!(dref_imp, 4);
    assert_eq!(dref_exp_masks, vec![IMG_OP_LOD, IMG_OP_LOD | IMG_OP_CONST_OFFSET]);
    assert_eq!(dref_gather, 2);
    assert_eq!(bias_masks, vec![IMG_OP_BIAS, IMG_OP_BIAS | IMG_OP_CONST_OFFSET]);
    assert_eq!(grad_masks, vec![IMG_OP_GRAD, IMG_OP_GRAD | IMG_OP_CONST_OFFSET]);
    assert_eq!(levels, 5);
    verify_spirv_with_spirv_val("texture_compare_bias_grad_and_num_levels_frag", &spv);

    let comp_src = r#"
@group(0) @binding(0) var t2: texture_2d<f32>;
@group(0) @binding(1) var d2: texture_depth_2d;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var cmp: sampler_comparison;
@group(0) @binding(4) var<storage, read_write> out: vec4<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let uv = vec2<f32>(0.5, 0.5);
    let cl = textureSampleCompareLevel(d2, cmp, uv, 0.25);
    let g = textureGatherCompare(d2, cmp, uv, 0.25);
    let gr = textureSampleGrad(t2, smp, uv, vec2<f32>(0.1, 0.0), vec2<f32>(0.0, 0.1));
    out = g + gr + vec4<f32>(cl, f32(textureNumLevels(t2)), 0.0, 0.0);
}
"#;
    let comp_spv = compile_to_spv(comp_src, &SpvOptions::default()).expect("compute tex compiles");
    verify_spirv_with_spirv_val("texture_compare_level_grad_levels_compute", &comp_spv);

    let ok_tex_helper = "@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var d: texture_depth_2d; @group(0) @binding(2) var s: sampler; @group(0) @binding(3) var c: sampler_comparison; fn h(uv: vec2<f32>) -> vec4<f32> { return textureSampleBias(t, s, uv, 0.5) * textureSampleCompare(d, c, uv, 0.5); } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); } @fragment fn fs() -> @location(0) vec4<f32> { return h(vec2<f32>(0.5)); }";
    let ok_tex_spv = compile_to_spv(ok_tex_helper, &SpvOptions::default()).expect("fragment-only implicit-LOD helper must pass");
    verify_spirv_with_spirv_val("implicit_lod_helper_fragment_only", &ok_tex_spv);
    for (label, bad, needle) in [
        ("levels ms", "@group(0) @binding(0) var t: texture_multisampled_2d<f32>; @compute @workgroup_size(1) fn f() { _ = textureNumLevels(t); }", ""),
        ("levels depth ms", "@group(0) @binding(0) var t: texture_depth_multisampled_2d; @compute @workgroup_size(1) fn f() { _ = textureNumLevels(t); }", ""),
        ("levels storage", "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { _ = textureNumLevels(t); }", ""),
        ("cmp in compute", "@group(0) @binding(0) var t: texture_depth_2d; @group(0) @binding(1) var s: sampler_comparison; @compute @workgroup_size(1) fn f() { _ = textureSampleCompare(t, s, vec2<f32>(0.5), 0.5); }", "only valid in fragment shaders"),
        ("bias in compute", "@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var s: sampler; @compute @workgroup_size(1) fn f() { _ = textureSampleBias(t, s, vec2<f32>(0.5), 1.0); }", "only valid in fragment shaders"),
        ("cmp helper in vert", "@group(0) @binding(0) var t: texture_depth_2d; @group(0) @binding(1) var s: sampler_comparison; fn h(uv: vec2<f32>) -> f32 { return textureSampleCompare(t, s, uv, 0.5); } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(h(vec2<f32>(0.5))); }", "only valid in fragment shaders"),
        ("cmp transitive helper in vert", "@group(0) @binding(0) var t: texture_depth_2d; @group(0) @binding(1) var s: sampler_comparison; fn leaf(uv: vec2<f32>) -> f32 { return textureSampleCompare(t, s, uv, 0.5); } fn mid(uv: vec2<f32>) -> f32 { return leaf(uv); } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(mid(vec2<f32>(0.5))); }", "only valid in fragment shaders"),
        ("bias helper in vert", "@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var s: sampler; fn h(uv: vec2<f32>) -> vec4<f32> { return textureSampleBias(t, s, uv, 1.0); } @vertex fn vs() -> @builtin(position) vec4<f32> { return h(vec2<f32>(0.5)); }", "only valid in fragment shaders"),
        ("bias helper in compute", "@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var s: sampler; fn h(uv: vec2<f32>) -> vec4<f32> { return textureSampleBias(t, s, uv, 1.0); } @compute @workgroup_size(1) fn cs() { _ = h(vec2<f32>(0.5)); }", "only valid in fragment shaders"),
        ("cmp shared helper in frag+vert", "@group(0) @binding(0) var t: texture_depth_2d; @group(0) @binding(1) var s: sampler_comparison; fn h(uv: vec2<f32>) -> f32 { return textureSampleCompare(t, s, uv, 0.5); } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(h(vec2<f32>(0.5))); } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(h(vec2<f32>(0.5))); }", "only valid in fragment shaders"),
        ("cmp wrong sampler", "@group(0) @binding(0) var t: texture_depth_2d; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return vec4<f32>(textureSampleCompare(t, s, vec2<f32>(0.5), 0.5)); }", ""),
        ("bias wrong sampler", "@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var s: sampler_comparison; @fragment fn f() -> @location(0) vec4<f32> { return textureSampleBias(t, s, vec2<f32>(0.5), 1.0); }", ""),
        ("bias u32 tex", "@group(0) @binding(0) var t: texture_2d<u32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { _ = textureSampleBias(t, s, vec2<f32>(0.5), 1.0); return vec4<f32>(0.0); }", ""),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}

#[test]
fn texture_3d_sample_load_dims_and_levels_pass_spirv_val() {
    let frag_src = r#"
alias VolF = texture_3d<f32>;
const MOD_OFF: vec3<i32> = vec3<i32>(1, -1, 2);

@group(0) @binding(0) var t3f: VolF;
@group(0) @binding(1) var t3i: texture_3d<i32>;
@group(0) @binding(2) var t3u: texture_3d<u32>;
@group(0) @binding(3) var smp: sampler;

fn helper_levels(t: texture_3d<u32>) -> u32 {
    return textureNumLevels(t);
}

fn helper_sample(t: texture_3d<f32>, s: sampler, uvw: vec3<f32>) -> vec4<f32> {
    return textureSampleLevel(t, s, uvw, 0.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    const LOC_OFF = vec3i(-1, 0, 1);
    let d0: vec3<u32> = textureDimensions(t3f);
    let d1: vec3<u32> = textureDimensions(t3i, 1);
    let d2: vec3<u32> = textureDimensions(t3u, 0u);
    let dims = vec3<f32>(max(d0, vec3<u32>(1u)));
    let uvw = (vec3<f32>(0.5) * (dims - vec3<f32>(1.0)) + vec3<f32>(0.5)) / dims;
    let dx = vec3<f32>(0.01, 0.0, 0.0);
    let dy = vec3<f32>(0.0, 0.01, 0.02);

    let s0: vec4<f32> = textureSample(t3f, smp, uvw);
    let s1: vec4<f32> = textureSample(t3f, smp, uvw, MOD_OFF);
    let l0: vec4<f32> = helper_sample(t3f, smp, uvw);
    let l1: vec4<f32> = textureSampleLevel(t3f, smp, uvw, 1.5, LOC_OFF);
    let b0: vec4<f32> = textureSampleBias(t3f, smp, uvw, 0.5);
    let b1: vec4<f32> = textureSampleBias(t3f, smp, uvw, -0.25, vec3<i32>(1));
    let g0: vec4<f32> = textureSampleGrad(t3f, smp, uvw, dx, dy);
    let g1: vec4<f32> = textureSampleGrad(t3f, smp, uvw, dx, dy, vec3<i32>(0, -2, 3));

    let lf: vec4<f32> = textureLoad(t3f, vec3<i32>(0, 1, 2), 0);
    let li: vec4<i32> = textureLoad(t3i, vec3<i32>(1, 0, 0), 1);
    let lu: vec4<u32> = textureLoad(t3u, vec3<u32>(2u, 1u, 0u), 0u);
    let lv: u32 = textureNumLevels(t3f) + textureNumLevels(t3i) + helper_levels(t3u);

    let extra = vec4<f32>(f32(d1.z + d2.x + lv), f32(li.x), f32(lu.y), 1.0);
    return s0 + s1 + l0 + l1 + b0 + b1 + g0 + g1 + lf + extra;
}
"#;
    let spv = compile_to_spv(frag_src, &SpvOptions::default()).expect("texture_3d frag compiles");
    let tbl = TypeTable::from_spv(&spv);
    let mut has_image_query = false;
    let mut img_3d_elems = Vec::new();
    let mut const_comp_ty: HashMap<u32, u32> = HashMap::new();
    let mut imp_masks = Vec::new();
    let mut exp_masks = Vec::new();
    let mut fetch_ret = Vec::new();
    let mut query_size_lod = 0usize;
    let mut query_levels = 0usize;
    let mut shuffles = 0usize;
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 && inst[1] == 50 => has_image_query = true,
        OP_TYPE_IMAGE if matches!(inst.get(3..9), Some([2, 0, 0, 0, 1, 0])) => {
            img_3d_elems.push(tbl.kind_of(inst[2]));
        }
        OP_CONSTANT_COMPOSITE if inst.len() >= 3 => {
            const_comp_ty.insert(inst[2], inst[1]);
        }
        OP_IMAGE_SAMPLE_IMPLICIT_LOD if inst.len() >= 5 => {
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::VecF32(4)));
            let mask = inst.get(5).copied().unwrap_or(0);
            if mask & IMG_OP_CONST_OFFSET != 0 {
                let off_id = *inst.last().expect("const offset operand");
                assert_eq!(tbl.kind_of(const_comp_ty[&off_id]), Some(TyKind::VecI32(3)));
            }
            imp_masks.push(mask);
        }
        OP_IMAGE_SAMPLE_EXPLICIT_LOD if inst.len() >= 7 => {
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::VecF32(4)));
            let mask = inst[5];
            if mask & IMG_OP_CONST_OFFSET != 0 {
                let off_id = *inst.last().expect("const offset operand");
                assert_eq!(tbl.kind_of(const_comp_ty[&off_id]), Some(TyKind::VecI32(3)));
            }
            exp_masks.push(mask);
        }
        OP_IMAGE_FETCH if inst.len() == 7 => {
            assert_eq!(inst[5], IMG_OP_LOD);
            fetch_ret.push(tbl.kind_of(inst[1]));
        }
        OP_IMAGE_QUERY_SIZE_LOD if inst.len() == 5 => {
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::VecU32(3)));
            query_size_lod += 1;
        }
        OP_IMAGE_QUERY_LEVELS if inst.len() == 4 => {
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::U32));
            query_levels += 1;
        }
        OP_VECTOR_SHUFFLE => shuffles += 1,
        _ => {}
    });
    assert!(has_image_query, "expected Capability ImageQuery (50)");
    assert_eq!(img_3d_elems.len(), 3);
    assert!(img_3d_elems.contains(&Some(TyKind::F32)));
    assert!(img_3d_elems.contains(&Some(TyKind::I32)));
    assert!(img_3d_elems.contains(&Some(TyKind::U32)));
    assert_eq!(
        imp_masks,
        vec![0, IMG_OP_CONST_OFFSET, IMG_OP_BIAS, IMG_OP_BIAS | IMG_OP_CONST_OFFSET]
    );
    assert_eq!(
        exp_masks,
        vec![IMG_OP_LOD, IMG_OP_LOD | IMG_OP_CONST_OFFSET, IMG_OP_GRAD, IMG_OP_GRAD | IMG_OP_CONST_OFFSET]
    );
    assert_eq!(
        fetch_ret,
        vec![Some(TyKind::VecF32(4)), Some(TyKind::VecI32(4)), Some(TyKind::VecU32(4))]
    );
    assert_eq!(query_size_lod, 3);
    assert_eq!(query_levels, 3);
    assert_eq!(shuffles, 0, "textureDimensions on texture_3d should return vec3<u32> directly");
    verify_spirv_with_spirv_val("texture_3d_builtins_frag", &spv);

    let comp_src = r#"
@group(0) @binding(0) var t3: texture_3d<f32>;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let d = textureDimensions(t3);
    let uvw = vec3<f32>(0.5, 0.5, 0.5);
    let a = textureSampleLevel(t3, smp, uvw, 0.0);
    let b = textureSampleGrad(t3, smp, uvw, vec3<f32>(0.1, 0.0, 0.0), vec3<f32>(0.0, 0.1, 0.0));
    let c = textureLoad(t3, vec3<i32>(0, 0, 0), 0);
    out = a + b + c + vec4<f32>(f32(d.x + d.y + d.z), f32(textureNumLevels(t3)), 0.0, 0.0);
}
"#;
    let comp_spv =
        compile_to_spv(comp_src, &SpvOptions::default()).expect("texture_3d compute compiles");
    verify_spirv_with_spirv_val("texture_3d_builtins_compute", &comp_spv);

    for (label, bad, needle) in [
        ("bias in compute", "@group(0) @binding(0) var t: texture_3d<f32>; @group(0) @binding(1) var s: sampler; @compute @workgroup_size(1) fn f() { _ = textureSampleBias(t, s, vec3<f32>(0.5), 0.0); }", "only valid in fragment shaders"),
        ("bias u32", "@group(0) @binding(0) var t: texture_3d<u32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { _ = textureSampleBias(t, s, vec3<f32>(0.5), 0.0); return vec4<f32>(0.0); }", "texture_3d<f32>"),
        ("grad vec2", "@group(0) @binding(0) var t: texture_3d<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSampleGrad(t, s, vec3<f32>(0.5), vec2<f32>(0.1), vec2<f32>(0.1)); }", "vec3 numeric"),
        ("sample vec2 coord", "@group(0) @binding(0) var t: texture_3d<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSample(t, s, vec2<f32>(0.5)); }", "vec3 numeric"),
        ("sample vec2 offset", "@group(0) @binding(0) var t: texture_3d<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSample(t, s, vec3<f32>(0.5), vec2<i32>(1, 0)); }", "constant vec3<i32>"),
        ("sample non-const offset", "@group(0) @binding(0) var t: texture_3d<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { let o = vec3<i32>(1, 0, 0); return textureSample(t, s, vec3<f32>(0.5), o); }", "constant vec3<i32>"),
        ("load vec2 coord", "@group(0) @binding(0) var t: texture_3d<f32>; @fragment fn f() -> @location(0) vec4<f32> { return textureLoad(t, vec2<i32>(0, 0), 0); }", "vec3<i32> or vec3<u32>"),
        ("gather 3d", "@group(0) @binding(0) var t: texture_3d<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(0, t, s, vec3<f32>(0.5)); }", "textureGather only supports"),
        ("num layers 3d", "@group(0) @binding(0) var t: texture_3d<f32>; @compute @workgroup_size(1) fn f() { _ = textureNumLayers(t); }", "textureNumLayers only supports"),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}

#[test]
fn texture_gather_depth_2d_and_array_pass_spirv_val() {
    let frag_src = r#"
alias DepthArr = texture_depth_2d_array;
@group(0) @binding(0) var d2: texture_depth_2d;
@group(0) @binding(1) var d2a: DepthArr;
@group(0) @binding(2) var t2f: texture_2d<f32>;
@group(0) @binding(3) var smp: sampler;

fn gather_helper(d: texture_depth_2d, da: DepthArr, s: sampler, uv: vec2<f32>) -> vec4<f32> {
    let a = textureGather(d, s, uv);
    let b = textureGather(da, s, uv, 0, vec2<i32>(2, -2));
    return a + b;
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let g0: vec4<f32> = textureGather(d2, smp, uv);
    let g1: vec4<f32> = textureGather(d2, smp, uv, vec2<i32>(1, -1));
    let g2: vec4<f32> = textureGather(d2a, smp, uv, 0);
    let g3: vec4<f32> = textureGather(d2a, smp, uv, 1u, vec2<i32>(-1, 2));
    let gh = gather_helper(d2, d2a, smp, uv);
    var shadowed = vec4<f32>(0.0);
    {
        const d2 = 1;
        shadowed = textureGather(d2, t2f, smp, uv);
    }
    return g0 + g1 + g2 + g3 + gh + shadowed;
}
"#;
    let spv =
        compile_to_spv(frag_src, &SpvOptions::default()).expect("depth textureGather compiles");
    let tbl = TypeTable::from_spv(&spv);
    let mut img_info: HashMap<u32, (u32, u32, u32, u32)> = HashMap::new();
    let mut si_ty_img: HashMap<u32, u32> = HashMap::new();
    let mut si_val_img: HashMap<u32, u32> = HashMap::new();
    let mut const_v2: HashMap<u32, [i32; 2]> = HashMap::new();
    let mut gathers: Vec<(u32, u32, i32, Option<[i32; 2]>)> = Vec::new();
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_IMAGE if inst.len() >= 9 => {
            // (dim, depth, arrayed, ms)
            img_info.insert(inst[1], (inst[3], inst[4], inst[5], inst[6]));
        }
        OP_TYPE_SAMPLED_IMAGE if inst.len() >= 3 => {
            si_ty_img.insert(inst[1], inst[2]);
        }
        OP_SAMPLED_IMAGE if inst.len() >= 5 => {
            si_val_img.insert(inst[2], si_ty_img[&inst[1]]);
        }
        OP_CONSTANT_COMPOSITE if inst.len() >= 5 => {
            if let (Some(&x), Some(&y)) =
                (tbl.const_u32.get(&inst[3]), tbl.const_u32.get(&inst[4]))
            {
                const_v2.insert(inst[2], [x as i32, y as i32]);
            }
        }
        OP_IMAGE_GATHER if inst.len() >= 6 => {
            assert_eq!(tbl.kind_of(inst[1]), Some(TyKind::VecF32(4)));
            let img_ty = si_val_img[&inst[3]];
            let (dim, depth, arrayed, ms) = img_info[&img_ty];
            assert_eq!((dim, ms), (1, 0), "gather image must be non-MS 2D");
            if let Some(coord_kind) = tbl.val_kind(inst[4]) {
                let want_coord = if arrayed == 1 { TyKind::VecF32(3) } else { TyKind::VecF32(2) };
                assert_eq!(coord_kind, want_coord, "gather coordinate width mismatch");
            }
            let comp = tbl.const_u32[&inst[5]] as i32;
            let off = if inst.get(6) == Some(&IMG_OP_CONST_OFFSET) && inst.len() >= 8 {
                Some(*const_v2.get(&inst[7]).expect("gather offset must be OpConstantComposite"))
            } else {
                None
            };
            gathers.push((depth, arrayed, comp, off));
        }
        _ => {}
    });
    assert_eq!(
        gathers,
        vec![
            (1, 0, 0, None),
            (1, 1, 0, Some([2, -2])),
            (1, 0, 0, None),
            (1, 0, 0, Some([1, -1])),
            (1, 1, 0, None),
            (1, 1, 0, Some([-1, 2])),
            (0, 0, 1, None),
        ]
    );
    verify_spirv_with_spirv_val("texture_gather_depth_frag", &spv);

    let comp_src = r#"
@group(0) @binding(0) var d2: texture_depth_2d;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var<storage, read_write> out: vec4<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    out = textureGather(d2, smp, vec2<f32>(0.5, 0.5))
        + textureGather(d2, smp, vec2<f32>(0.5, 0.5), vec2<i32>(1, 0));
}
"#;
    let comp_spv = compile_to_spv(comp_src, &SpvOptions::default())
        .expect("compute depth textureGather compiles");
    verify_spirv_with_spirv_val("texture_gather_depth_compute", &comp_spv);

    for (label, body, needle) in [
        ("depth_with_comp", "return textureGather(0, d2, smp, uv);", "does not take a component"),
        ("depth_arr_with_comp", "return textureGather(0, d2a, smp, uv, 0);", "does not take a component"),
        ("depth_ms", "return textureGather(dms, smp, uv);", "multisampled"),
        ("depth_arr_missing_layer", "return textureGather(d2a, smp, uv);", "requires array index"),
        ("depth_extra_arg", "return textureGather(d2, smp, uv, 0, vec2<i32>(1, 0));", "takes 3 or 4 arguments"),
        ("depth_arr_extra_arg", "return textureGather(d2a, smp, uv, 0, vec2<i32>(1, 0), 0);", "takes 4 or 5 arguments"),
        ("depth_cmp_sampler", "return textureGather(d2, cmp, uv);", "requires a sampler"),
        ("depth_non_const_off", "let o = vec2<i32>(1, 0); return textureGather(d2, smp, uv, o);", "constant vec2<i32>"),
        ("color_missing_comp", "return textureGather(t2f, smp, uv);", "component"),
    ] {
        let bad = format!(
            "@group(0) @binding(0) var d2: texture_depth_2d;\n\
             @group(0) @binding(1) var d2a: texture_depth_2d_array;\n\
             @group(0) @binding(2) var dms: texture_depth_multisampled_2d;\n\
             @group(0) @binding(3) var t2f: texture_2d<f32>;\n\
             @group(0) @binding(4) var smp: sampler;\n\
             @group(0) @binding(5) var cmp: sampler_comparison;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {{ {body} }}\n"
        );
        let err = compile_to_spv(&bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: unexpected error: {err}");
    }
}
