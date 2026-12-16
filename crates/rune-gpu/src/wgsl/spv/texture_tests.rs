//! Regression tests for SPIR-V `round` float promotion / `f16` widening and scoped iterative
//! constant-offset resolution in `textureSample*`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::builtins_tests::for_each_spv_inst;
use super::calls::GLSL_ROUND_EVEN;
use super::matrix::OP_CONSTANT_NULL;
use super::texture::OP_IMAGE_GATHER;
use super::{
    CAP_STORAGE_IMAGE_EXTENDED_FORMATS, CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT,
    CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT, DEC_BINDING, DEC_BLOCK, DEC_INDEX, DEC_LOCATION,
    DEC_NON_READABLE, DEC_NON_WRITABLE, OP_CAPABILITY, OP_CONSTANT, OP_CONSTANT_COMPOSITE,
    OP_CONSTANT_TRUE, OP_DECORATE, OP_EXT_INST, OP_F_ADD, OP_F_ORD_EQUAL, OP_IMAGE_READ,
    OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_IMAGE_WRITE, OP_I_ADD, OP_I_EQUAL, OP_MEMBER_DECORATE,
    OP_TYPE_FLOAT, OP_TYPE_IMAGE, OP_TYPE_INT, OP_TYPE_POINTER, OP_TYPE_RUNTIME_ARRAY,
    OP_TYPE_STRUCT, OP_TYPE_VECTOR, OP_VARIABLE, SC_OUTPUT, SC_PRIVATE, SC_STORAGE_BUFFER,
    SC_UNIFORM_CONSTANT, SpvOptions,
};
use crate::wgsl::compile_to_spv;
use crate::wgsl::tests::verify_spirv_with_spirv_val;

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

#[test]
fn runtime_array_storage_structs_ro_and_rw_pass_spirv_val() {
    let src = r#"
struct Stream {
    count: u32,
    items: array<f32>,
}
struct Fixed {
    a: u32,
    b: f32,
}
@group(0) @binding(0) var<storage, read> src: Stream;
@group(0) @binding(1) var<storage, read_write> dst: Stream;
@group(0) @binding(2) var<storage> ro_default: Stream;
@group(0) @binding(3) var<storage, read_write> fixed_buf: Fixed;

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let i = gid.x;
    if i < src.count {
        dst.items[i] = src.items[i] + ro_default.items[i] + fixed_buf.b;
    }
    dst.count = src.count + fixed_buf.a;
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("runtime-array structs compile");
    let mut rt_arrays = HashSet::new();
    let mut structs: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut ptr_pointee: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut storage_vars: Vec<(u32, u32)> = Vec::new();
    let mut bindings: HashMap<u32, u32> = HashMap::new();
    let mut blocks = HashSet::new();
    let mut non_writable_vars = HashSet::new();
    let mut non_writable_members = HashSet::new();

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_RUNTIME_ARRAY if inst.len() >= 3 => {
            rt_arrays.insert(inst[1]);
        }
        OP_TYPE_STRUCT if inst.len() >= 2 => {
            structs.insert(inst[1], inst[2..].to_vec());
        }
        OP_TYPE_POINTER if inst.len() >= 4 => {
            ptr_pointee.insert(inst[1], (inst[2], inst[3]));
        }
        OP_VARIABLE if inst.len() >= 4 && inst[3] == SC_STORAGE_BUFFER => {
            storage_vars.push((inst[2], inst[1]));
        }
        OP_DECORATE if inst.len() >= 3 && inst[2] == DEC_BLOCK => {
            blocks.insert(inst[1]);
        }
        OP_DECORATE if inst.len() >= 3 && inst[2] == DEC_NON_WRITABLE => {
            non_writable_vars.insert(inst[1]);
        }
        OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_BINDING => {
            bindings.insert(inst[1], inst[3]);
        }
        OP_MEMBER_DECORATE if inst.len() >= 4 && inst[3] == DEC_NON_WRITABLE => {
            non_writable_members.insert(inst[1]);
        }
        _ => {}
    });

    let rt_structs: Vec<u32> = structs
        .iter()
        .filter(|(_, members)| members.iter().any(|m| rt_arrays.contains(m)))
        .map(|(&id, _)| id)
        .collect();
    assert_eq!(rt_structs.len(), 1, "shared runtime-array struct must emit one OpTypeStruct");
    let stream_id = rt_structs[0];
    assert!(blocks.contains(&stream_id), "runtime-array struct must be decorated Block");
    assert!(
        !non_writable_members.contains(&stream_id),
        "shared runtime-array struct must not carry member NonWritable"
    );
    assert!(
        !structs.values().any(|members| members.contains(&stream_id)),
        "runtime-array struct must not be wrapped inside an outer WrapBlock"
    );

    let mut by_binding: HashMap<u32, (u32, u32)> = HashMap::new();
    for (var_id, ptr_ty) in storage_vars {
        let (sc, pointee) = ptr_pointee[&ptr_ty];
        assert_eq!(sc, SC_STORAGE_BUFFER);
        by_binding.insert(bindings[&var_id], (var_id, pointee));
    }
    assert_eq!(by_binding[&0].1, stream_id);
    assert_eq!(by_binding[&1].1, stream_id);
    assert_eq!(by_binding[&2].1, stream_id);
    assert!(non_writable_vars.contains(&by_binding[&0].0), "read storage var needs NonWritable");
    assert!(!non_writable_vars.contains(&by_binding[&1].0), "read_write var must stay writable");
    assert!(non_writable_vars.contains(&by_binding[&2].0), "default storage var needs NonWritable");

    // Fixed-footprint struct retains its single-member WrapBlock wrapper.
    let fixed_block = by_binding[&3].1;
    assert!(blocks.contains(&fixed_block));
    assert_eq!(structs[&fixed_block].len(), 1);
    assert!(structs.contains_key(&structs[&fixed_block][0]));

    verify_spirv_with_spirv_val("runtime_array_storage_structs", &spv);
}

#[test]
fn typed_storage_textures_read_write_extended_and_helper_params_pass_spirv_val() {
    let core_src = r#"
@group(0) @binding(0) var u_in: texture_storage_2d<r32uint, read>;
@group(0) @binding(1) var u_out: texture_storage_2d<r32uint, write>;
@group(0) @binding(2) var rw_f: texture_storage_2d<rgba8unorm, read_write>;
@group(0) @binding(3) var i_in: texture_storage_2d<r32sint, read>;

fn read_u(t: texture_storage_2d<r32uint, read>, c: vec2<i32>) -> u32 {
    return textureLoad(t, c).x;
}

fn write_u(t: texture_storage_2d<r32uint, write>, c: vec2<i32>, v: vec4<u32>) {
    textureStore(t, c, v);
}

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let c = vec2<i32>(gid.xy);
    let vu = read_u(u_in, c);
    let vi = textureLoad(i_in, c).x;
    write_u(u_out, c, vec4<u32>(vu + u32(vi), 0u, 0u, 1u));
    let cur = textureLoad(rw_f, c);
    textureStore(rw_f, gid.xy, cur + vec4<f32>(0.25));
}
"#;
    let spv = compile_to_spv(core_src, &SpvOptions::default()).expect("core storage tex compile");
    let mut caps = HashSet::new();
    let mut u32_ty = None;
    let mut i32_ty = None;
    let mut f32_ty = None;
    let mut storage_imgs: Vec<(u32, u32, u32)> = Vec::new();
    let mut ptr_pointee: HashMap<u32, u32> = HashMap::new();
    let mut handle_vars: Vec<(u32, u32)> = Vec::new();
    let mut bindings: HashMap<u32, u32> = HashMap::new();
    let mut non_writable = HashSet::new();
    let mut non_readable = HashSet::new();
    let (mut reads, mut writes) = (0usize, 0usize);

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 => {
            caps.insert(inst[1]);
        }
        OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 0 => u32_ty = Some(inst[1]),
        OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 1 => i32_ty = Some(inst[1]),
        OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => f32_ty = Some(inst[1]),
        OP_TYPE_IMAGE if inst.len() >= 9 && inst[7] == 2 => {
            storage_imgs.push((inst[1], inst[2], inst[8]));
        }
        OP_TYPE_POINTER if inst.len() >= 4 && inst[2] == SC_UNIFORM_CONSTANT => {
            ptr_pointee.insert(inst[1], inst[3]);
        }
        OP_VARIABLE if inst.len() >= 4 && inst[3] == SC_UNIFORM_CONSTANT => {
            handle_vars.push((inst[2], inst[1]));
        }
        OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_BINDING => {
            bindings.insert(inst[1], inst[3]);
        }
        OP_DECORATE if inst.len() >= 3 && inst[2] == DEC_NON_WRITABLE => {
            non_writable.insert(inst[1]);
        }
        OP_DECORATE if inst.len() >= 3 && inst[2] == DEC_NON_READABLE => {
            non_readable.insert(inst[1]);
        }
        OP_IMAGE_READ => reads += 1,
        OP_IMAGE_WRITE => writes += 1,
        _ => {}
    });

    assert!(!caps.contains(&CAP_STORAGE_IMAGE_EXTENDED_FORMATS));
    assert!(!caps.contains(&CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT));
    assert!(!caps.contains(&CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT));
    assert_eq!(reads, 3);
    assert_eq!(writes, 2);

    let r32ui_imgs: Vec<_> = storage_imgs
        .iter()
        .filter(|(_, st, fmt)| Some(*st) == u32_ty && *fmt == 33)
        .collect();
    assert_eq!(r32ui_imgs.len(), 1, "r32uint read/write must share one OpTypeImage");
    assert!(storage_imgs.iter().any(|(_, st, fmt)| Some(*st) == f32_ty && *fmt == 4));
    assert!(storage_imgs.iter().any(|(_, st, fmt)| Some(*st) == i32_ty && *fmt == 24));

    let var_by_b: HashMap<u32, (u32, u32)> =
        handle_vars.into_iter().map(|(v, p)| (bindings[&v], (v, ptr_pointee[&p]))).collect();
    assert_eq!(var_by_b[&0].1, var_by_b[&1].1);
    assert!(non_writable.contains(&var_by_b[&0].0) && !non_readable.contains(&var_by_b[&0].0));
    assert!(non_readable.contains(&var_by_b[&1].0) && !non_writable.contains(&var_by_b[&1].0));
    assert!(!non_readable.contains(&var_by_b[&2].0) && !non_writable.contains(&var_by_b[&2].0));
    verify_spirv_with_spirv_val("typed_storage_core", &spv);

    let ext_src = r#"
@group(0) @binding(0) var ext_tex: texture_storage_2d<rg32float, write>;
@compute @workgroup_size(1)
fn cs(@builtin(global_invocation_id) gid: vec3<u32>) {
    textureStore(ext_tex, vec2<i32>(gid.xy), vec4<f32>(1.0, 2.0, 0.0, 1.0));
}
"#;
    let ext_spv = compile_to_spv(ext_src, &SpvOptions::default()).expect("ext storage compile");
    let mut has_ext_cap = false;
    let mut has_rg32f = false;
    for_each_spv_inst(&ext_spv, |op, inst| match op {
        OP_CAPABILITY if inst.get(1) == Some(&CAP_STORAGE_IMAGE_EXTENDED_FORMATS) => {
            has_ext_cap = true;
        }
        OP_TYPE_IMAGE if inst.len() >= 9 && inst[7] == 2 && inst[8] == 6 => has_rg32f = true,
        _ => {}
    });
    assert!(has_ext_cap && has_rg32f);
    verify_spirv_with_spirv_val("typed_storage_extended", &ext_spv);

    for (access, expect_r, expect_w, body) in [
        ("write", false, true, "textureStore(t, vec2<i32>(0, 0), vec4<f32>(1.0));"),
        ("read", true, false, "let v = textureLoad(t, vec2<i32>(0, 0)); out = v;"),
        ("read_write", true, true, "let v = textureLoad(t, vec2<i32>(0, 0)); textureStore(t, vec2<i32>(0, 0), v);"),
    ] {
        let bgra_src = format!(
            "@group(0) @binding(0) var t: texture_storage_2d<bgra8unorm, {access}>;\n\
             @group(0) @binding(1) var<storage, read_write> out: vec4<f32>;\n\
             @compute @workgroup_size(1) fn cs() {{ {body} }}\n"
        );
        let b_spv = compile_to_spv(&bgra_src, &SpvOptions::default()).expect("bgra8unorm compile");
        let mut bcaps = HashSet::new();
        let mut has_unknown_fmt = false;
        for_each_spv_inst(&b_spv, |op, inst| match op {
            OP_CAPABILITY if inst.len() >= 2 => {
                bcaps.insert(inst[1]);
            }
            OP_TYPE_IMAGE if inst.len() >= 9 && inst[7] == 2 && inst[8] == 0 => {
                has_unknown_fmt = true;
            }
            _ => {}
        });
        assert!(has_unknown_fmt, "bgra8unorm ({access}) must emit Unknown format (0)");
        assert_eq!(bcaps.contains(&CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT), expect_r);
        assert_eq!(bcaps.contains(&CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT), expect_w);
        verify_spirv_with_spirv_val(&format!("typed_storage_bgra_{access}"), &b_spv);
    }

    for (label, bad) in [
        (
            "unknown_format",
            "@group(0) @binding(0) var t: texture_storage_2d<bogus_fmt, write>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "load_write_only",
            "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm, write>;\n\
             @group(0) @binding(1) var<storage, read_write> out: vec4<f32>;\n\
             @compute @workgroup_size(1) fn cs() { out = textureLoad(t, vec2<i32>(0, 0)); }",
        ),
        (
            "store_read_only",
            "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm, read>;\n\
             @compute @workgroup_size(1) fn cs() { textureStore(t, vec2<i32>(0, 0), vec4<f32>(0.0)); }",
        ),
    ] {
        assert!(compile_to_spv(bad, &SpvOptions::default()).is_err(), "{label} must fail");
    }
}

#[test]
fn texture_gather_const_expr_2d_array_and_offsets_pass_spirv_val() {
    let src = r#"
const BASE_CH = 1;
const OFF = vec2<i32>(1, -1);
@group(0) @binding(0) var t2f: texture_2d<f32>;
@group(0) @binding(1) var t2u: texture_2d<u32>;
@group(0) @binding(2) var t2a: texture_2d_array<f32>;
@group(0) @binding(3) var smp: sampler;

@fragment
fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    const LOCAL_CH = BASE_CH + 1;
    let g0 = textureGather(0, t2f, smp, uv);
    let g1 = textureGather(BASE_CH, t2f, smp, uv, OFF);
    let g2 = textureGather(LOCAL_CH, t2a, smp, uv, 0);
    let g3 = textureGather(3u, t2a, smp, uv, 1u, vec2<i32>(-2, 3));
    let gu = textureGather(1 + 1, t2u, smp, uv);
    return g0 + g1 + g2 + g3 + vec4<f32>(gu);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("textureGather variants compile");
    let mut const_i: HashMap<u32, i32> = HashMap::new();
    let mut const_v2: HashMap<u32, [i32; 2]> = HashMap::new();
    let mut u32_ty = None;
    let mut v4u32_ty = None;
    let mut comps = Vec::new();
    let mut offsets = Vec::new();
    let mut gather_ret_tys = Vec::new();

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 0 => u32_ty = Some(inst[1]),
        OP_TYPE_VECTOR if inst.len() >= 4 && Some(inst[2]) == u32_ty && inst[3] == 4 => {
            v4u32_ty = Some(inst[1]);
        }
        OP_CONSTANT if inst.len() >= 4 => {
            const_i.insert(inst[2], inst[3] as i32);
        }
        OP_CONSTANT_COMPOSITE if inst.len() >= 5 => {
            if let (Some(&x), Some(&y)) = (const_i.get(&inst[3]), const_i.get(&inst[4])) {
                const_v2.insert(inst[2], [x, y]);
            }
        }
        OP_IMAGE_GATHER if inst.len() >= 6 => {
            gather_ret_tys.push(inst[1]);
            comps.push(*const_i.get(&inst[5]).expect("gather component must be OpConstant"));
            if inst.get(6) == Some(&0x08) && inst.len() >= 8 {
                offsets.push(*const_v2.get(&inst[7]).expect("gather offset must be constant"));
            }
        }
        _ => {}
    });

    assert_eq!(comps, vec![0, 1, 2, 3, 2]);
    assert_eq!(offsets, vec![[1, -1], [-2, 3]]);
    assert_eq!(gather_ret_tys.last().copied(), v4u32_ty);
    verify_spirv_with_spirv_val("texture_gather_variants", &spv);

    for (label, body) in [
        ("non_const_comp", "let c = 1; return textureGather(c, t2f, smp, uv);"),
        ("comp_too_high", "return textureGather(4, t2f, smp, uv);"),
        ("comp_negative", "return textureGather(-1, t2f, smp, uv);"),
        ("multisampled", "return textureGather(0, tms, smp, uv);"),
        ("array_missing_layer", "return textureGather(0, t2a, smp, uv);"),
        ("t2d_extra_arg", "return textureGather(0, t2f, smp, uv, 0, vec2<i32>(1, 0));"),
        ("non_const_offset", "let o = vec2<i32>(1, 0); return textureGather(0, t2f, smp, uv, o);"),
    ] {
        let bad = format!(
            "@group(0) @binding(0) var t2f: texture_2d<f32>;\n\
             @group(0) @binding(1) var t2a: texture_2d_array<f32>;\n\
             @group(0) @binding(2) var tms: texture_multisampled_2d<f32>;\n\
             @group(0) @binding(3) var smp: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {{ {body} }}\n"
        );
        assert!(compile_to_spv(&bad, &SpvOptions::default()).is_err(), "{label} must fail");
    }
}

#[test]
fn dual_source_blend_private_initializers_and_f16_block_guard() {
    let dual_src = r#"
enable dual_source_blending;
struct DualOut {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) blend: vec4<f32>,
}
@fragment
fn fs() -> DualOut {
    return DualOut(vec4<f32>(1.0, 0.0, 0.0, 1.0), vec4<f32>(0.5, 0.5, 0.5, 1.0));
}
"#;
    let dual_spv = compile_to_spv(dual_src, &SpvOptions::default()).expect("dual blend compile");
    let mut out_vars = Vec::new();
    let mut locs: HashMap<u32, u32> = HashMap::new();
    let mut indices: HashMap<u32, u32> = HashMap::new();
    for_each_spv_inst(&dual_spv, |op, inst| match op {
        OP_VARIABLE if inst.len() >= 4 && inst[3] == SC_OUTPUT => out_vars.push(inst[2]),
        OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_LOCATION => {
            locs.insert(inst[1], inst[3]);
        }
        OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_INDEX => {
            indices.insert(inst[1], inst[3]);
        }
        _ => {}
    });
    assert_eq!(out_vars.len(), 2);
    assert!(out_vars.iter().all(|v| locs.get(v) == Some(&0)));
    let mut got_idx: Vec<u32> = out_vars.iter().map(|v| indices[v]).collect();
    got_idx.sort_unstable();
    assert_eq!(got_idx, vec![0, 1]);
    verify_spirv_with_spirv_val("dual_source_blend", &dual_spv);

    let priv_src = r#"
const K_F: f32 = 2.5;
const K_V = vec2<f32>(1.0, -2.0);
struct Pair { a: i32, b: u32 }
var<private> p_f: f32 = K_F + 0.5;
var<private> p_i: i32 = -7;
var<private> p_b: bool = true;
var<private> p_v: vec2<f32> = K_V;
var<private> p_v4: vec4<f32> = vec4<f32>(1.0);
var<private> p_arr: array<u32, 2> = array<u32, 2>(3u, 4u);
var<private> p_pair: Pair = Pair(1, 2u);
var<private> p_zero_pair: Pair = Pair();
var<private> p_zero_arr: array<f32, 2> = array<f32, 2>();
var<private> p_uninit: i32;
@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let bonus = select(0.0, 1.0, p_b);
    out = vec4<f32>(
        p_f + f32(p_i) + bonus + p_v.x + p_v4.w,
        f32(p_arr[0u] + p_arr[1u]),
        f32(p_pair.a) + f32(p_pair.b) + f32(p_zero_pair.a),
        p_zero_arr[0u] + f32(p_uninit),
    );
}
"#;
    let priv_spv = compile_to_spv(priv_src, &SpvOptions::default()).expect("private init compile");
    let mut const_raw: HashMap<u32, u32> = HashMap::new();
    let mut const_true = HashSet::new();
    let mut const_comp = HashSet::new();
    let mut const_null = HashSet::new();
    let mut priv_inits: Vec<Option<u32>> = Vec::new();
    for_each_spv_inst(&priv_spv, |op, inst| match op {
        OP_CONSTANT if inst.len() >= 4 => {
            const_raw.insert(inst[2], inst[3]);
        }
        OP_CONSTANT_TRUE if inst.len() >= 3 => {
            const_true.insert(inst[2]);
        }
        OP_CONSTANT_COMPOSITE if inst.len() >= 3 => {
            const_comp.insert(inst[2]);
        }
        OP_CONSTANT_NULL if inst.len() >= 3 => {
            const_null.insert(inst[2]);
        }
        OP_VARIABLE if inst.len() >= 4 && inst[3] == SC_PRIVATE => {
            priv_inits.push(inst.get(4).copied());
        }
        _ => {}
    });
    assert_eq!(priv_inits.len(), 10);
    assert_eq!(const_raw.get(&priv_inits[0].unwrap()), Some(&3.0f32.to_bits()));
    assert_eq!(const_raw.get(&priv_inits[1].unwrap()), Some(&(-7i32 as u32)));
    assert!(const_true.contains(&priv_inits[2].unwrap()));
    for idx in 3..=6 {
        assert!(const_comp.contains(&priv_inits[idx].unwrap()), "var {idx} needs OpConstantComposite");
    }
    for idx in 7..=8 {
        assert!(const_null.contains(&priv_inits[idx].unwrap()), "var {idx} needs OpConstantNull");
    }
    assert_eq!(priv_inits[9], None);
    verify_spirv_with_spirv_val("private_var_initializers", &priv_spv);

    for bad in [
        "var<private> a: f32 = 1.0; var<private> b: f32 = a; @compute @workgroup_size(1) fn cs() {}",
        "var<private> a: f32 = sin(1.0); @compute @workgroup_size(1) fn cs() {}",
    ] {
        assert!(compile_to_spv(bad, &SpvOptions::default()).is_err());
    }

    for (label, bad_f16) in [
        (
            "uniform_struct_f16",
            "enable f16; struct U { x: f16 } @group(0) @binding(0) var<uniform> u: U;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "storage_vec_f16",
            "enable f16; @group(0) @binding(0) var<storage, read> s: array<vec4<f16>>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "immediate_mat_f16",
            "enable f16; var<immediate> pc: mat2x2<f16>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "uniform_mat3x2_f16",
            "enable f16; struct U2 { m: mat3x2<f16> } @group(0) @binding(0) var<uniform> u: U2;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
    ] {
        let Err(err) = compile_to_spv(bad_f16, &SpvOptions::default()) else {
            panic!("{label} must be rejected");
        };
        assert!(err.to_string().contains("16-bit storage"), "{label}: unexpected error: {err}");
    }
}

#[test]
fn runtime_array_override_precision_and_blend_src_guards() {
    let default_opts = SpvOptions::default();
    for (label, bad_rt) in [
        (
            "non_trailing",
            "struct S { items: array<f32>, count: u32 }\n\
             @group(0) @binding(0) var<storage, read> s: S;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "two_runtime_arrays",
            "struct S { a: array<f32>, b: array<f32> }\n\
             @group(0) @binding(0) var<storage, read> s: S;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "rt_of_rt_in_struct",
            "struct S { count: u32, items: array<array<f32>> }\n\
             @group(0) @binding(0) var<storage, read> s: S;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "rt_of_rt_bare",
            "@group(0) @binding(0) var<storage, read> s: array<array<f32>>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "rt_of_rt_struct_in_struct",
            "struct Inner { x: array<f32> }\n\
             struct Outer { count: u32, items: array<Inner> }\n\
             @group(0) @binding(0) var<storage, read> s: Outer;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "rt_of_rt_struct_bare",
            "struct Inner { x: array<f32> }\n\
             @group(0) @binding(0) var<storage, read> s: array<Inner>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "fixed_arr_of_rt_struct_in_struct",
            "struct Inner { x: array<f32> }\n\
             struct Outer { items: array<Inner, 2> }\n\
             @group(0) @binding(0) var<storage, read> s: Outer;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "fixed_arr_of_rt_bare",
            "@group(0) @binding(0) var<storage, read> s: array<array<f32>, 2>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "fixed_arr_of_rt_struct_bare",
            "struct Inner { x: array<f32> }\n\
             @group(0) @binding(0) var<storage, read> s: array<Inner, 2>;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "nested_struct_trailing",
            "struct Inner { x: array<f32> }\n\
             struct Outer { count: u32, inner: Inner }\n\
             @group(0) @binding(0) var<storage, read> s: Outer;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "nested_struct_non_trailing",
            "struct Inner { x: array<f32> }\n\
             struct Outer { inner: Inner, count: u32 }\n\
             @group(0) @binding(0) var<storage, read> s: Outer;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "uniform_rt_struct",
            "struct S { x: array<f32> }\n\
             @group(0) @binding(0) var<uniform> u: S;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
    ] {
        let Err(err) = compile_to_spv(bad_rt, &default_opts) else {
            panic!("{label} must be rejected");
        };
        assert!(err.to_string().contains("runtime-sized"), "{label}: unexpected error: {err}");
    }

    let mut ovr_opts = SpvOptions::default();
    ovr_opts.overrides.insert("CH".to_owned(), 2.0);
    ovr_opts.overrides.insert("X".to_owned(), 9.0);
    for (label, bad_ovr) in [
        (
            "gather_override_typed",
            "override CH: i32 = 1;\n\
             @group(0) @binding(0) var t: texture_2d<f32>;\n\
             @group(0) @binding(1) var s: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
                 return textureGather(CH, t, s, uv);\n\
             }",
        ),
        (
            "gather_override_untyped",
            "override CH = 1;\n\
             @group(0) @binding(0) var t: texture_2d<f32>;\n\
             @group(0) @binding(1) var s: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
                 return textureGather(CH, t, s, uv);\n\
             }",
        ),
        (
            "gather_override_expr",
            "override CH: i32 = 1;\n\
             @group(0) @binding(0) var t: texture_2d<f32>;\n\
             @group(0) @binding(1) var s: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
                 return textureGather(CH + 1, t, s, uv);\n\
             }",
        ),
        (
            "gather_override_offset",
            "override CH: i32 = 1;\n\
             @group(0) @binding(0) var t: texture_2d<f32>;\n\
             @group(0) @binding(1) var s: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
                 return textureGather(0, t, s, uv, vec2<i32>(CH, 0));\n\
             }",
        ),
        (
            "gather_override_local_const",
            "override CH: i32 = 1;\n\
             @group(0) @binding(0) var t: texture_2d<f32>;\n\
             @group(0) @binding(1) var s: sampler;\n\
             @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
                 const L = CH;\n\
                 return textureGather(L, t, s, uv);\n\
             }",
        ),
        (
            "priv_override_scalar",
            "override X: f32 = 1.0;\n\
             var<private> p: f32 = X;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "priv_override_expr",
            "override X = 1.0;\n\
             var<private> p: f32 = X + 2.0;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "priv_override_vec",
            "override X: f32 = 1.0;\n\
             var<private> p: vec2<f32> = vec2<f32>(X, 2.0);\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "priv_override_vec_splat",
            "override X: f32 = 1.0;\n\
             var<private> p: vec2<f32> = vec2<f32>(X);\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
        (
            "priv_override_const_vec",
            "override X: f32 = 1.0;\n\
             const V = vec2<f32>(X, 2.0);\n\
             var<private> p: vec2<f32> = V;\n\
             @compute @workgroup_size(1) fn cs() {}",
        ),
    ] {
        for opts in [&default_opts, &ovr_opts] {
            let Err(err) = compile_to_spv(bad_ovr, opts) else {
                panic!("{label} must be rejected");
            };
            if label != "gather_override_local_const" {
                assert!(err.to_string().contains("override"), "{label}: unexpected error: {err}");
            }
        }
    }

    let prec_src = r#"
const BIG_A = 16777217.0;
const BIG_B = 16777216.0;
const DELTA = 16777217.0 - 16777216.0;
const CHAINED = BIG_A - BIG_B;
const BIG_F32: f32 = 16777217.0;
const DELTA_F32: f32 = 16777217.0 - 16777216.0;
var<private> p_abs: f32 = 16777217.0 - 16777216.0;
var<private> p_const: f32 = BIG_A - BIG_B;
var<private> p_delta: f32 = DELTA;
var<private> p_chain: f32 = CHAINED;
var<private> p_delta_f32: f32 = DELTA_F32;
var<private> p_int_mix: f32 = 16777217 - 16777216.0;
var<private> p_f32_lit: f32 = 16777217.0f - 16777216.0f;
var<private> p_f32_mix: f32 = 16777216.0f - 16777217.0;
var<private> p_typed_f32: f32 = BIG_F32 - 16777216.0;
var<private> p_vec_delta: vec2<f32> = vec2<f32>(DELTA, BIG_F32 - 16777216.0);
@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    out = vec4<f32>(
        p_abs + p_const + p_delta + p_chain + p_delta_f32,
        p_int_mix + p_vec_delta.x,
        p_f32_lit + p_vec_delta.y,
        p_f32_mix + p_typed_f32,
    );
}
"#;
    let prec_spv = compile_to_spv(prec_src, &default_opts).expect("precision private init compiles");
    let mut const_raw: HashMap<u32, u32> = HashMap::new();
    let mut const_comp: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut priv_inits: Vec<u32> = Vec::new();
    for_each_spv_inst(&prec_spv, |op, inst| match op {
        OP_CONSTANT if inst.len() >= 4 => {
            const_raw.insert(inst[2], inst[3]);
        }
        OP_CONSTANT_COMPOSITE if inst.len() >= 3 => {
            const_comp.insert(inst[2], inst[3..].to_vec());
        }
        OP_VARIABLE if inst.len() >= 5 && inst[3] == SC_PRIVATE => {
            priv_inits.push(inst[4]);
        }
        _ => {}
    });
    assert_eq!(priv_inits.len(), 10);
    for (i, want) in [1.0f32, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0].into_iter().enumerate() {
        assert_eq!(const_raw.get(&priv_inits[i]), Some(&want.to_bits()), "priv_inits[{i}]");
    }
    let vec_elems: Vec<Option<u32>> = const_comp[&priv_inits[9]]
        .iter()
        .map(|id| const_raw.get(id).copied())
        .collect();
    assert_eq!(vec_elems, vec![Some(1.0f32.to_bits()), Some(0.0f32.to_bits())]);
    verify_spirv_with_spirv_val("private_init_abstract_float_precision", &prec_spv);

    for (label, bad_blend) in [
        (
            "blend_src_idx_2",
            "enable dual_source_blending;\n\
             struct Out { @location(0) @blend_src(2) c: vec4<f32> }\n\
             @fragment fn fs() -> Out { return Out(vec4<f32>(0.0)); }",
        ),
        (
            "blend_src_frag_input",
            "enable dual_source_blending;\n\
             struct In { @location(0) @blend_src(0) c: vec4<f32> }\n\
             @fragment fn fs(inp: In) -> @location(0) vec4<f32> { return inp.c; }",
        ),
        (
            "blend_src_vert_output",
            "enable dual_source_blending;\n\
             struct VsOut { @builtin(position) pos: vec4<f32>, @location(0) @blend_src(0) c: vec4<f32> }\n\
             @vertex fn vs() -> VsOut { return VsOut(vec4<f32>(0.0), vec4<f32>(0.0)); }",
        ),
        (
            "blend_src_vert_input",
            "enable dual_source_blending;\n\
             struct VsIn { @location(0) @blend_src(0) c: vec4<f32> }\n\
             @vertex fn vs(inp: VsIn) -> @builtin(position) vec4<f32> { return inp.c; }",
        ),
    ] {
        let Err(err) = compile_to_spv(bad_blend, &default_opts) else {
            panic!("{label} must be rejected");
        };
        assert!(err.to_string().contains("SPIR-V: @blend_src"), "{label}: unexpected error: {err}");
    }
}

#[test]
fn private_init_f16_rounding_and_const_dag_memoization() {
    let mut src = String::from(
        "enable f16;\n\
         alias Half = f16;\n\
         const H: f16 = 2048.25;\n\
         const HA: Half = 2048.25;\n\
         const H_LIT = 2048.25h;\n\
         const H_CAST = f16(2048.25);\n\
         const H_TIE_EVEN: f16 = 2049.0;\n\
         const H_TIE_UP: f16 = 2051.0;\n\
         const C0 = 1.0;\n",
    );
    for i in 1..32 {
        src.push_str(&format!("const C{i} = C{} + C{};\n", i - 1, i - 1));
    }
    src.push_str(
        "var<private> p_h: f16 = H;\n\
         var<private> p_hf: f32 = f32(H);\n\
         var<private> p_ha: f32 = f32(HA);\n\
         var<private> p_hlit: f32 = f32(H_LIT);\n\
         var<private> p_hcast: f32 = f32(H_CAST);\n\
         var<private> p_ht0: f32 = f32(H_TIE_EVEN);\n\
         var<private> p_ht1: f32 = f32(H_TIE_UP);\n\
         var<private> p_habs: f16 = 2048.25;\n\
         var<private> p_dag: f32 = C31;\n\
         var<private> p_dag2: f32 = C31;\n\
         @group(0) @binding(0) var<storage, read_write> out: vec4<f32>;\n\
         @compute @workgroup_size(1)\n\
         fn cs_main() {\n\
             out = vec4<f32>(f32(p_h) + p_hf + p_ha, p_hlit + p_hcast + f32(p_habs), p_ht0 + p_ht1, p_dag + p_dag2);\n\
         }\n",
    );
    let spv = compile_to_spv(&src, &SpvOptions::default()).expect("f16/dag private init compiles");
    let mut const_raw: HashMap<u32, u32> = HashMap::new();
    let mut priv_inits: Vec<u32> = Vec::new();
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CONSTANT if inst.len() >= 4 => { const_raw.insert(inst[2], inst[3]); }
        OP_VARIABLE if inst.len() >= 5 && inst[3] == SC_PRIVATE => priv_inits.push(inst[4]),
        _ => {}
    });
    let dag = 2_147_483_648.0f32;
    let want = [2048.0f32, 2048.0, 2048.0, 2048.0, 2048.0, 2048.0, 2052.0, 2048.0, dag, dag];
    assert_eq!(priv_inits.len(), want.len());
    for (i, expected) in want.into_iter().enumerate() {
        assert_eq!(const_raw.get(&priv_inits[i]), Some(&expected.to_bits()), "priv_inits[{i}]");
    }
    verify_spirv_with_spirv_val("private_init_f16_and_dag", &spv);
}
