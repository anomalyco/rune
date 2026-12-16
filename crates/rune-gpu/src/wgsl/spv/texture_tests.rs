//! Regression tests for SPIR-V `round` float promotion / `f16` widening and scoped iterative
//! constant-offset resolution in `textureSample*`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::builtins_tests::for_each_spv_inst;
use super::calls::GLSL_ROUND_EVEN;
use super::{
    OP_CONSTANT, OP_EXT_INST, OP_F_ADD, OP_F_ORD_EQUAL, OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_I_ADD,
    OP_I_EQUAL, OP_TYPE_FLOAT, OP_TYPE_VECTOR, SpvOptions,
};
use crate::wgsl::tests::verify_spirv_with_spirv_val;
use crate::wgsl::compile_to_spv;

const OP_CONSTANT_COMPOSITE: u16 = 44;

#[test]
fn round_promotes_int_literals_and_returns_f32_for_aliased_f16() {
    let int_src = r#"
@group(0) @binding(0) var<storage, read_write> out: array<f32>;
fn round_lit() -> f32 { return round(1); }
fn round_expr() -> f32 { return round(1 + 2); }
fn round_vec() -> vec4<f32> {
    let v = round(vec4(1, 2, 3, 4));
    return vec4<f32>(v);
}
@compute @workgroup_size(1)
fn cs_main() {
    out[0u] = round_lit() + round_expr() + round_vec().x;
}"#;
    let spv = compile_to_spv(int_src, &SpvOptions::default()).expect("round int literals compile");
    let (mut f32_ty, mut v4f32_ty, mut round_count) = (None, None, 0usize);
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => f32_ty = Some(inst[1]),
        OP_TYPE_VECTOR if inst.len() >= 4 && Some(inst[2]) == f32_ty && inst[3] == 4 => {
            v4f32_ty = Some(inst[1]);
        }
        OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 && inst[4] == GLSL_ROUND_EVEN => {
            assert!(
                Some(inst[1]) == f32_ty || Some(inst[1]) == v4f32_ty,
                "round() must produce float SPIR-V type, got {}",
                inst[1]
            );
            round_count += 1;
        }
        _ => {}
    });
    assert_eq!(round_count, 3);
    verify_spirv_with_spirv_val("round_int_literals", &spv);

    let f16_src = r#"
enable f16;
alias H = f16;
alias V4H = vec4<f16>;
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;
fn round_h(h: H, vh: V4H) -> f32 {
    let a = round(h) + h;
    let b = round(vh) + vh;
    let eq = round(h) == h;
    return f32(a) + f32(b.x) + f32(eq);
}
@compute @workgroup_size(1)
fn cs_main() {
    let r = round_h(f16(u.x), vec4<f16>(u));
    out = vec4<f32>(r, r, r, r);
}"#;
    let spv_h = compile_to_spv(f16_src, &SpvOptions::default()).expect("round aliased f16 compile");
    let (mut f_add, mut f_eq, mut i_add, mut i_eq) = (0usize, 0usize, 0usize, 0usize);
    for_each_spv_inst(&spv_h, |op, _| match op {
        OP_F_ADD => f_add += 1,
        OP_F_ORD_EQUAL => f_eq += 1,
        OP_I_ADD => i_add += 1,
        OP_I_EQUAL => i_eq += 1,
        _ => {}
    });
    assert!(f_add >= 2 && f_eq >= 1, "expected float arithmetic/compare after round(H)");
    assert_eq!((i_add, i_eq), (0, 0), "round(H) must not leave logical F16 that picks int ops");
    verify_spirv_with_spirv_val("round_aliased_f16", &spv_h);
}

#[test]
fn texture_const_offset_respects_local_shadowing_and_depth_limit() {
    let src = r#"
const OFF = vec2<i32>(1, -1);
@group(0) @binding(0) var ta: texture_2d_array<f32>;
@group(0) @binding(1) var smp: sampler;
@fragment
fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    const A = OFF;
    var acc = textureSample(ta, smp, uv, 0, A);
    {
        const X = 3;
        const OFF = vec2<i32>(X, -2);
        acc = acc + textureSample(ta, smp, uv, 0, OFF);
    }
    return acc + textureSample(ta, smp, uv, 0, OFF);
}"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("scoped const offset compile");
    let mut const_i = HashMap::new();
    let mut const_v2 = HashMap::new();
    let mut offsets = Vec::new();
    let mut seen_ids = HashSet::new();
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CONSTANT if inst.len() >= 4 => {
            const_i.insert(inst[2], inst[3] as i32);
        }
        OP_CONSTANT_COMPOSITE if inst.len() >= 5 => {
            if let (Some(&x), Some(&y)) = (const_i.get(&inst[3]), const_i.get(&inst[4])) {
                const_v2.insert(inst[2], [x, y]);
            }
        }
        OP_IMAGE_SAMPLE_IMPLICIT_LOD if inst.get(5) == Some(&0x08) && inst.len() >= 7 => {
            seen_ids.insert(inst[6]);
            offsets.push(*const_v2.get(&inst[6]).expect("offset must be OpConstantComposite"));
        }
        _ => {}
    });
    assert_eq!(offsets, vec![[1, -1], [3, -2], [1, -1]]);
    assert!(!seen_ids.is_empty());
    verify_spirv_with_spirv_val("texture_const_offset_shadowing", &spv);

    for (label, body) in [
        ("let_shadows_vec", "let OFF = vec2<i32>(2, 0); return textureSample(ta, smp, uv, 0, OFF);"),
        ("var_shadows_vec", "var OFF = vec2<i32>(2, 0); return textureSample(ta, smp, uv, 0, OFF);"),
        ("let_shadows_scalar", "let X = 2; return textureSample(ta, smp, uv, 0, vec2<i32>(X, 0));"),
    ] {
        let bad = format!(
            "const X = 1;\nconst OFF = vec2<i32>(1, -1);\n\
             @group(0) @binding(0) var ta: texture_2d_array<f32>;\n\
             @group(0) @binding(1) var smp: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {{ {body} }}"
        );
        assert!(
            compile_to_spv(&bad, &SpvOptions::default()).is_err(),
            "{label}: non-const local shadowing module const must be rejected"
        );
    }

    let mut deep_decls = String::from("const C0 = vec2<i32>(1, 0);\n");
    for i in 1..=64 {
        deep_decls.push_str(&format!("const C{i} = C{};\n", i - 1));
    }
    for body in [
        "return textureSample(ta, smp, uv, 0, C64);",
        "const L = C64; return textureSample(ta, smp, uv, 0, L);",
    ] {
        let deep = format!(
            "{deep_decls}@group(0) @binding(0) var ta: texture_2d_array<f32>;\n\
             @group(0) @binding(1) var smp: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {{ {body} }}\n"
        );
        let err = compile_to_spv(&deep, &SpvOptions::default())
            .expect_err("const offset chain exceeding depth 64 must fail");
        assert!(err.to_string().contains("depth"), "unexpected error: {err}");
    }
}

#[test]
fn deep_module_const_chain_in_non_offset_expr_fails_with_depth_error() {
    let mut f32_decls = String::from("const C0 = vec2<f32>(1.0, 0.0);\n");
    let mut i32_decls = String::from("const C0 = vec2<i32>(1, 0);\n");
    for i in 1..=64 {
        f32_decls.push_str(&format!("const C{i} = C{};\n", i - 1));
        i32_decls.push_str(&format!("const C{i} = C{};\n", i - 1));
    }
    for (label, decls, body) in [
        ("f32_member", &f32_decls, "const L = C64.x; return vec4<f32>(L, 0.0, 0.0, 1.0);"),
        ("f32_index", &f32_decls, "const L = C64[0u]; return vec4<f32>(L, 0.0, 0.0, 1.0);"),
        (
            "f32_binary",
            &f32_decls,
            "const L = C64 + vec2<f32>(1.0, 0.0); return vec4<f32>(L.x, 0.0, 0.0, 1.0);",
        ),
        ("f32_let", &f32_decls, "let L = C64.x; return vec4<f32>(L, 0.0, 0.0, 1.0);"),
        ("i32_member", &i32_decls, "const L = C64.x; return vec4<f32>(f32(L), 0.0, 0.0, 1.0);"),
    ] {
        let src = format!("{decls}@fragment fn fs() -> @location(0) vec4<f32> {{ {body} }}\n");
        let Err(err) = compile_to_spv(&src, &SpvOptions::default()) else {
            panic!("{label}: const chain exceeding depth 64 must fail");
        };
        assert!(err.to_string().contains("depth"), "{label}: unexpected error: {err}");
    }
    let at_limit = format!(
        "{f32_decls}@fragment fn fs() -> @location(0) vec4<f32> {{ \
         const L = C63.x; return vec4<f32>(L, C63.y, 0.0, 1.0); }}\n"
    );
    compile_to_spv(&at_limit, &SpvOptions::default())
        .expect("const chain at depth 64 must succeed and unwind depth between uses");
}
