//! Deterministic HLSL SM 5.1 codegen tests covering const DAG caching, iterative topo sorting,
//! cbuffer array/struct padding, workgroup/private globals, atomics, `arrayLength`, zero-arg
//! constructors, operators, pack/bit/texture builtins, keyword escaping, short-circuiting,
//! `loop`/`continuing` scoping, and exhaustive `switch` returns.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::bindings::{collect_reachability, topo_sorted_reachable_helpers};
use super::helpers::{format_hlsl_f32, hlsl_ident};
use super::matrix::topo_sorted_consts;
use super::{HlslOptions, HlslWriter, emit_hlsl};
use crate::wgsl::ast::{ConstDecl, Expr, FnDecl, Literal, Stmt, TemplateArg, TypeExpr};
use crate::wgsl::lexer::Span;
use crate::wgsl::tests::verify_hlsl_with_fxc;
use crate::wgsl::{compile_to_hlsl, parse_and_validate};

#[test]
fn untyped_const_dag_and_deep_chain_compile_in_linear_time_without_overflow() {
    let mut dag_src = String::new();
    for i in (1..48).rev() {
        writeln!(dag_src, "const c{i} = (c{} + c{}) * 0.5;", i - 1, i - 1).unwrap();
    }
    dag_src.push_str(
        "const c0 = 1.0;\n\
         const u_val: u32 = 2u;\n\
         @group(0) @binding(0) var<storage, read_write> out_buf: array<f32>;\n\
         @compute @workgroup_size(1)\n\
         fn main() {\n\
             let x = 1 + u_val;\n\
             out_buf[0u] = c47 + f32(x);\n\
         }\n",
    );
    let hlsl = compile_to_hlsl(&dag_src, &HlslOptions::default()).expect("compile 48-level DAG");
    let p0 = hlsl.source.find("static const float c0 = 1.0;").expect("c0 emitted");
    let p47 = hlsl.source.find("static const float c47 =").expect("c47 emitted");
    assert!(p0 < p47, "c0 must precede c47:\n{}", hlsl.source);
    assert!(
        hlsl.source.contains("const uint x = (1 + u_val);"),
        "abstract int + u32 must infer uint:\n{}",
        hlsl.source
    );
    verify_hlsl_with_fxc("const_dag_48", &hlsl.source, &hlsl.entry_points);

    let mut validated = parse_and_validate(&dag_src).expect("validate DAG");
    validated.ast.consts.reverse();
    let rev_hlsl = emit_hlsl(&validated, &HlslOptions::default()).expect("emit reversed DAG");
    assert!(
        rev_hlsl.source.find("static const float c0 =").expect("rev c0")
            < rev_hlsl.source.find("static const float c47 =").expect("rev c47")
    );

    assert_eq!(format_hlsl_f32(f64::INFINITY), "asfloat(0x7f800000u)");
    assert_eq!(format_hlsl_f32(f64::NEG_INFINITY), "asfloat(0xff800000u)");
    assert_eq!(format_hlsl_f32(f64::NAN), "0.0");

    let mut chain_src = String::new();
    for i in (1..1024).rev() {
        writeln!(chain_src, "const d{i}: f32 = d{} + 1.0;", i - 1).unwrap();
    }
    chain_src.push_str(
        "const d0: f32 = 0.0;\n\
         @compute @workgroup_size(1)\n\
         fn main() { let v = d1023; _ = v; }\n",
    );
    let chain = compile_to_hlsl(&chain_src, &HlslOptions::default()).expect("compile const chain");
    assert!(
        chain.source.find("static const float d0 =").expect("d0")
            < chain.source.find("static const float d1023 =").expect("d1023")
    );

    const DEEP: usize = 12_000;
    let consts: Vec<ConstDecl> = (0..DEEP)
        .rev()
        .map(|i| ConstDecl {
            name: format!("k{i}"),
            ty: None,
            init: if i == 0 {
                Expr::Lit(Literal::Float(1.0, None))
            } else {
                Expr::Ident(format!("k{}", i - 1))
            },
            span: Span::default(),
        })
        .collect();
    let sorted_consts = topo_sorted_consts(&consts);
    assert_eq!(sorted_consts.len(), DEEP);
    assert_eq!(sorted_consts[0].name, "k0");
    assert_eq!(sorted_consts[DEEP - 1].name, format!("k{}", DEEP - 1));

    let fns: Vec<FnDecl> = (0..DEEP)
        .rev()
        .map(|i| FnDecl {
            attrs: Vec::new(),
            name: format!("f{i}"),
            params: Vec::new(),
            return_attrs: Vec::new(),
            return_ty: None,
            body: if i == 0 {
                Vec::new()
            } else {
                vec![Stmt::Expr(Expr::Call {
                    callee: format!("f{}", i - 1),
                    template_args: Vec::new(),
                    args: Vec::new(),
                })]
            },
            span: Span::default(),
        })
        .collect();
    let reach = collect_reachability(&validated, None);
    let sorted_fns = topo_sorted_reachable_helpers(&fns, &reach);
    assert_eq!(sorted_fns.len(), DEEP);
    assert_eq!(sorted_fns[0].name, "f0");
    assert_eq!(sorted_fns[DEEP - 1].name, format!("f{}", DEEP - 1));
}

#[test]
fn cbuffer_arrays_and_nested_structs_match_wgsl_offsets_in_fxc() {
    let src = r#"
struct Inner {
    x: f32,
}
struct UniformLayout {
    arr_f: array<f32, 2>,
    after_f: f32,
    arr_inner: array<Inner, 3>,
    after_inner_arr: f32,
    arr_m32: array<mat3x2<f32>, 2>,
    after_m32: f32,
    @align(16) inner: Inner,
    @align(16) after_inner: f32,
}
struct Vec3Arr {
    v3: array<vec3<f32>, 2>,
    tail: f32,
}
@group(0) @binding(0) var<uniform> u: UniformLayout;
@group(0) @binding(1) var<uniform> v: Vec3Arr;
@group(0) @binding(2) var<storage, read_write> out_buf: array<f32>;

@compute @workgroup_size(1)
fn main() {
    let m = u.arr_m32[1u] * vec3<f32>(1.0, 2.0, 3.0);
    out_buf[0u] = u.arr_f[1u] + u.after_f + u.arr_inner[2u].x
        + u.after_inner_arr + m.x + u.after_m32 + u.inner.x
        + u.after_inner + v.v3[1u].z + v.tail;
}
"#;
    let validated = parse_and_validate(src).expect("validate cbuffer layout");
    let layout = validated.struct_layout("UniformLayout").expect("UniformLayout");
    let off = |name: &str| layout.fields.iter().find(|f| f.name == name).expect(name).offset;
    assert_eq!(off("after_f"), 32);
    assert_eq!(off("after_inner_arr"), 96);
    assert_eq!(off("after_m32"), 176);
    assert_eq!(off("after_inner"), 208);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile cbuffer layout");
    let expected = [
        "    float arr_f[2];\n    uint _pad_0;\n    uint _pad_1;\n    uint _pad_2;\n    float after_f;",
        "    Inner arr_inner[3];\n    float after_inner_arr;",
        "    _rune_mat_elem_3x2 arr_m32[2];\n    float after_m32;",
        "    Inner inner;\n    float after_inner;",
        "    float3 v3[2];\n    uint _pad_0;\n    float tail;",
    ];
    for snippet in expected {
        assert!(hlsl.source.contains(snippet), "missing `{snippet}` in:\n{}", hlsl.source);
    }
    let ul_start = hlsl.source.find("struct UniformLayout {").expect("struct UniformLayout");
    let ul_end = hlsl.source[ul_start..].find("};").expect("end UniformLayout") + ul_start;
    let ul_body = &hlsl.source[ul_start..ul_end];
    assert!(ul_body.contains("uint _pad_14;"), "expected 15 pads:\n{ul_body}");
    assert!(!ul_body.contains("uint _pad_15;"), "unexpected extra pad:\n{ul_body}");

    verify_hlsl_with_fxc("cbuffer_arrays_and_nested_structs", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn workgroup_arrays_atomics_private_inits_array_length_and_zero_ctors_compile_fxc() {
    let src = r#"
struct Pair {
    a: u32,
    b: f32,
}
struct TailBuf {
    head: atomic<u32>,
    shead: atomic<i32>,
    tail: array<u32>,
}
var<workgroup> wg_arr: array<u32, 4>;
var<workgroup> wg_grid: array<array<f32, 2>, 3>;
var<workgroup> wg_cnt: atomic<u32>;
var<workgroup> wg_signed: atomic<i32>;

var<private> p_scalar: f32 = 2.5;
var<private> p_zero: u32;
var<private> p_arr: array<f32, 3> = array<f32, 3>(1.0, 2.0, 3.0);
var<private> p_arr_zero: array<u32, 2>;
var<private> p_struct: Pair = Pair(1u, 2.0);
var<private> p_struct_zero: Pair;

@group(0) @binding(0) var<storage, read> s_scalar: f32;
@group(0) @binding(1) var<storage, read> s_pair: Pair;
@group(0) @binding(2) var<storage, read_write> s_buf: array<u32>;
@group(0) @binding(3) var<storage, read_write> t_buf: TailBuf;
@group(0) @binding(4) var rw_tex: texture_storage_2d<rgba8unorm, write>;

@compute @workgroup_size(1)
fn cs_main(@builtin(local_invocation_index) li: u32) {
    atomicStore(&wg_cnt, 0u);
    atomicStore(&wg_signed, 0i);
    workgroupBarrier();
    let rw_dim = textureDimensions(rw_tex);
    wg_arr[li] = p_zero + arrayLength(&s_buf) + arrayLength(&t_buf.tail) + rw_dim.x;
    wg_grid[0u][1u] = p_scalar + p_arr[2u] + f32(p_arr_zero[0u]);
    let old = atomicAdd(&wg_cnt, 1u);
    _ = atomicSub(&wg_cnt, 1u);
    _ = atomicMin(&wg_cnt, 10u);
    _ = atomicMax(&wg_cnt, 1u);
    _ = atomicAnd(&wg_cnt, 15u);
    _ = atomicOr(&wg_cnt, 2u);
    _ = atomicXor(&wg_cnt, 1u);
    _ = atomicExchange(&wg_cnt, old);
    let loaded = atomicLoad(&wg_cnt);
    _ = atomicAdd(&wg_signed, -1i);
    _ = atomicSub(&wg_signed, 1i);
    _ = atomicMin(&wg_signed, -5i);
    _ = atomicMax(&wg_signed, 5i);
    _ = atomicLoad(&wg_signed);

    atomicStore(&t_buf.head, 1u);
    _ = atomicAdd(&t_buf.head, 2u);
    _ = atomicSub(&t_buf.head, 1u);
    _ = atomicMin(&t_buf.head, 9u);
    _ = atomicMax(&t_buf.head, 0u);
    _ = atomicAnd(&t_buf.head, 7u);
    _ = atomicOr(&t_buf.head, 1u);
    _ = atomicXor(&t_buf.head, 2u);
    _ = atomicExchange(&t_buf.head, 3u);
    let th = atomicLoad(&t_buf.head);
    atomicStore(&t_buf.shead, -2i);
    _ = atomicMin(&t_buf.shead, -3i);
    _ = atomicMax(&t_buf.shead, 4i);

    let ws = s_scalar;
    let wp = s_pair;
    let z_f = f32();
    let z_u = u32();
    let z_v = vec3<f32>();
    let z_p = Pair();
    let z_m = mat2x2<f32>();
    storageBarrier();
    textureBarrier();
    s_buf[0u] = wg_arr[0u] + loaded + th + z_u + wp.a + z_p.a + p_struct.a + p_struct_zero.a
        + u32(ws + z_f + z_v.x + z_m[0u].x + wg_grid[0u][1u]);
    t_buf.tail[0u] = s_buf[0u];
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile workgroup/atomics");
    for snippet in [
        "groupshared uint wg_arr[4];",
        "groupshared float wg_grid[3][2];",
        "groupshared uint wg_cnt;",
        "groupshared int wg_signed;",
        "static float p_scalar = 2.5;",
        "static uint p_zero = (uint)0;",
        "static float p_arr[3] = { 1.0, 2.0, 3.0 };",
        "static uint p_arr_zero[2] = (uint[2])0;",
        "static Pair p_struct = _ctor_Pair(1u, 2.0);",
        "static Pair p_struct_zero = (Pair)0;",
        "_rune_array_len_rw(s_buf, 0u, 4u)",
        "_rune_array_len_rw(t_buf, 8u, 4u)",
        "_rune_rw_atomic_add_u(t_buf, 0u,",
        "_rune_rw_atomic_min_i(t_buf, 4u,",
        "InterlockedAdd(wg_cnt,",
        "InterlockedAdd(wg_signed,",
        "asfloat(s_scalar.Load(0u))",
        "_rune_load_ro_Pair(s_pair, 0u)",
        "((float)0)",
        "((uint)0)",
        "((float3)0)",
        "((Pair)0)",
        "((float2x2)0)",
        "DeviceMemoryBarrierWithGroupSync();",
    ] {
        assert!(hlsl.source.contains(snippet), "missing `{snippet}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("struct TailBuf"), "runtime-sized struct must be skipped");
    verify_hlsl_with_fxc("workgroup_atomics_private_zero_ctors", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn float_fmod_pack_bit_tex_dims_keywords_continuing_scope_and_exhaustive_switch_compile_fxc() {
    for kw in [
        "cbuffer", "tbuffer", "groupshared", "nointerpolation", "noperspective", "precise",
        "shared", "static", "uniform", "volatile", "row_major", "column_major", "packoffset",
        "globallycoherent", "snorm", "unorm", "double", "texture", "triangle", "triangleadj",
        "lineadj", "compile", "export", "extern", "fxgroup", "inline", "namespace", "typedef",
        "unsigned", "class", "operator", "min16int", "min16uint", "min12int", "min10float",
    ] {
        assert_eq!(hlsl_ident(kw), format!("_r_{kw}"));
    }

    let src = r#"
const C_DIV: u32 = 8u / 2u;
const unorm: f32 = 0.5;
override precise: f32 = 1.0;

struct Params {
    d_u: u32,
    d_i: i32,
    pad0: u32,
    pad1: u32,
}

@group(0) @binding(0) var<uniform> cbuffer: Params;
@group(0) @binding(1) var texture: texture_2d<f32>;
@group(0) @binding(2) var t2u: texture_2d<u32>;
@group(0) @binding(3) var t2i: texture_2d<i32>;
@group(0) @binding(4) var t2a: texture_2d_array<f32>;
@group(0) @binding(5) var tc: texture_cube<f32>;
@group(0) @binding(6) var tca: texture_cube_array<f32>;
@group(0) @binding(7) var tms: texture_multisampled_2d<f32>;
@group(0) @binding(8) var td: texture_depth_2d;
@group(0) @binding(9) var t3: texture_3d<f32>;
@group(0) @binding(10) var<storage, read> ro_arr: array<u32>;
@group(0) @binding(11) var tbuffer: sampler;

fn double(v: f32) -> f32 {
    return v * 2.0;
}

fn pick(x: u32) -> f32 {
    switch (x) {
        case 0u: { return 1.0; }
        case 1u: { return 2.0; }
        default: { return 3.0; }
    }
}

fn has_match(n: u32) -> u32 {
    var i: u32 = 0u;
    while (i < n && ro_arr[i] != 0u) {
        i += 1u;
    }
    if (i == 0u || double(f32(i)) > 1.0) {
        return i + 1u;
    }
    return 0u;
}

fn nested_loop(n: u32) -> u32 {
    var total: u32 = 0u;
    var i: u32 = 0u;
    loop {
        var j: u32 = 0u;
        loop {
            if (j == 1u) { continue; }
            total += j;
            continuing {
                j += 1u;
                break if j >= 2u;
            }
        }
        if (i == 0u) { continue; }
        total += i;
        continuing {
            i += 1u;
            break if i >= n;
        }
    }
    return total;
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    var fm = uv.x % 0.5;
    fm %= 0.25;
    var uq = 10u / cbuffer.d_u;
    uq /= 2u;
    uq = uq % cbuffer.d_u;
    uq %= 3u;
    var sq = (-10i) / cbuffer.d_i;
    sq /= (-1i);
    sq = sq % cbuffer.d_i;
    sq %= 3i;
    let vq = vec2<u32>(8u, 9u) / vec2<u32>(2u, cbuffer.d_u);
    var sh = (1u << 35u) >> 1u;
    sh <<= 33u;
    sh >>= 1u;

    let pk = pack2x16float(uv) ^ pack2x16unorm(uv) ^ pack2x16snorm(uv)
        ^ pack4x8unorm(vec4<f32>(uv, 0.0, 1.0)) ^ pack4x8snorm(vec4<f32>(uv, 0.0, 1.0));
    let bu = countLeadingZeros(pk) + countTrailingZeros(pk) + firstLeadingBit(pk)
        + firstTrailingBit(pk) + extractBits(pk, 4u, 8u) + insertBits(pk, 3u, 4u, 2u);
    let bi = countLeadingZeros(sq) + countTrailingZeros(sq) + firstLeadingBit(sq)
        + firstTrailingBit(sq) + extractBits(sq, 4u, 8u) + insertBits(sq, 1i, 4u, 2u);

    let hyp = acosh(1.5 + abs(uv.x)) + asinh(uv.x) + atanh(clamp(uv.y, -0.5, 0.5));
    let fw = fwidthCoarse(uv.x) + fwidthFine(uv.y);

    let d0 = textureDimensions(texture) + textureDimensions(texture, 0u)
        + textureDimensions(t2u) + textureDimensions(t2i);
    let d1 = textureDimensions(t2a) + textureDimensions(t2a, 0u)
        + textureDimensions(tc) + textureDimensions(tca);
    let d2 = textureDimensions(tms) + textureDimensions(td);
    let d3 = textureDimensions(t3) + textureDimensions(t3, 0u);
    let tq = textureNumLayers(t2a) + textureNumLayers(tca)
        + textureNumLevels(texture) + textureNumLevels(t3) + textureNumSamples(tms);

    let sampled = textureSample(texture, tbuffer, uv);
    let acc = f32(C_DIV + uq + vq.x + sh + bu + d0.x + d1.y + d2.x + d3.z + tq
        + has_match(4u) + nested_loop(2u) + arrayLength(&ro_arr))
        + f32(bi) + double(fm) + pick(uq) + hyp + fw + _r_keep_sum(unorm, precise);
    return vec4<f32>(sampled.rgb + vec3<f32>(acc * 0.0), 1.0);
}

fn _r_keep_sum(a: f32, b: f32) -> f32 {
    return a + b;
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile builtins/control");
    for snippet in [
        "static const uint C_DIV = (8u / 2u);",
        "static const float _r_unorm = 0.5;",
        "static const float _r_precise = 1.0;",
        "Texture2D<float4> _r_texture",
        "SamplerState _r_tbuffer",
        "float _r_double(float v)",
        "fmod(uv.x, 0.5)",
        "fm = fmod(fm, 0.25);",
        "_rune_div_uint(",
        "_rune_mod_uint(",
        "_rune_div_int(",
        "_rune_mod_int(",
        "((35u) & 31u)",
        "sh <<= ((33u) & 31u);",
        "_rune_pack2x16float(",
        "_rune_pack4x8snorm(",
        "_rune_clz(",
        "_rune_ctz(",
        "_rune_flb(",
        "_rune_ftb(",
        "_rune_extract_bits(",
        "_rune_insert_bits(",
        "_rune_acosh(",
        "_rune_asinh(",
        "_rune_atanh(",
        "_rune_fwidth_coarse(",
        "_rune_fwidth_fine(",
        "_rune_tex_dims_3d(",
        "_rune_tex_num_layers(",
        "_rune_tex_num_levels(",
        "_rune_tex_num_samples(",
        "const uint3 d3 =",
        "_rune_array_len_ro(ro_arr, 0u, 4u)",
        "while (true) {",
        "bool _rune_cont = false;",
        "bool _rune_cont_1 = false;",
    ] {
        assert!(hlsl.source.contains(snippet), "missing `{snippet}` in:\n{}", hlsl.source);
    }
    let pick_start = hlsl.source.find("float pick(uint x)").expect("fn pick");
    let pick_end = hlsl.source[pick_start..].find("\n}\n").expect("end pick") + pick_start + 3;
    let pick_body = &hlsl.source[pick_start..pick_end];
    assert!(pick_body.contains("    return (float)0;\n"), "missing fallback return:\n{pick_body}");
    assert!(!pick_body.contains("break;"), "redundant break after return:\n{pick_body}");

    verify_hlsl_with_fxc("builtins_keywords_control_flow", &hlsl.source, &hlsl.entry_points);

    // Verify `continuing` visibility of `body`-declared bindings and reachability shadowing.
    let cont_src = "\
        @group(0) @binding(0) var<storage, read_write> out_buf: array<u32>;\n\
        @group(0) @binding(1) var<uniform> shadow_g: u32;\n\
        @compute @workgroup_size(1)\n\
        fn cs_cont() {\n\
            var i: u32 = 0u;\n\
            var acc: u32 = 0u;\n\
            loop {\n\
                let shadow_g: u32 = 1u;\n\
                if (i == 2u) { continue; }\n\
                acc += i;\n\
                continuing {\n\
                    i += shadow_g;\n\
                    break if i >= 4u;\n\
                }\n\
            }\n\
            out_buf[0u] = acc;\n\
        }\n";
    let opts = HlslOptions { entry_point: Some("cs_cont".to_owned()), ..Default::default() };
    let cont_hlsl = compile_to_hlsl(cont_src, &opts).expect("compile continuing scope");
    assert!(cont_hlsl.source.contains("uint shadow_g = (uint)0;"), "HLSL:\n{}", cont_hlsl.source);
    assert!(cont_hlsl.source.contains("shadow_g = 1u;"), "HLSL:\n{}", cont_hlsl.source);
    assert!(cont_hlsl.source.contains("i += shadow_g;"), "HLSL:\n{}", cont_hlsl.source);
    assert!(!cont_hlsl.source.contains("_U_shadow_g"), "shadowed global must be pruned:\n{}", cont_hlsl.source);
    verify_hlsl_with_fxc("continuing_body_scope", &cont_hlsl.source, &cont_hlsl.entry_points);
}

#[test]
fn atomic_compare_exchange_weak_inf_overrides_and_continuing_collisions_compile_fxc() {
    let src = r#"
override pinf: f32 = 0.0;
override ninf: f32 = 0.0;
struct Buf {
    head: atomic<u32>,
    shead: atomic<i32>,
    tail: array<u32>,
}
var<workgroup> wg_cnt: atomic<u32>;
var<workgroup> wg_signed: atomic<i32>;
@group(0) @binding(0) var<storage, read_write> buf: Buf;

fn pick_cmp(x: u32) -> u32 {
    return x & 1u;
}

fn cont_collision_outer() -> u32 {
    let _rune_cont: u32 = 10u;
    var i: u32 = 0u;
    var acc: u32 = 0u;
    loop {
        if (i == 1u) { continue; }
        acc += _rune_cont + i;
        continuing {
            i += 1u;
            break if i >= 3u;
        }
    }
    return acc;
}

fn cont_collision_inner() -> u32 {
    var i: u32 = 0u;
    var acc: u32 = 0u;
    loop {
        let _rune_cont: u32 = 1u;
        let _rune_cont_1: u32 = 2u;
        if (i == 1u) { continue; }
        acc += _rune_cont + _rune_cont_1;
        continuing {
            i += _rune_cont;
            break if i >= 3u;
        }
    }
    return acc;
}

@compute @workgroup_size(1)
fn cs_main(@builtin(local_invocation_index) li: u32) {
    let r_u = atomicCompareExchangeWeak(&wg_cnt, pick_cmp(li), 1u);
    let r_i = atomicCompareExchangeWeak(&wg_signed, 0i, -1i);
    let s_u = atomicCompareExchangeWeak(&buf.head, 1u, 2u);
    let s_i = atomicCompareExchangeWeak(&buf.shead, -2i, 3i);
    _ = atomicCompareExchangeWeak(&wg_cnt, 1u, 2u);
    let old_u = r_u.old_value;
    let old_i = r_i.old_value;
    let ok_u = r_u.exchanged;
    let ok_si = s_i.exchanged;
    buf.tail[0u] = old_u + u32(old_i) + s_u.old_value
        + select(0u, 1u, ok_u)
        + select(0u, 2u, r_i.exchanged)
        + select(0u, 4u, s_u.exchanged)
        + select(0u, 8u, ok_si)
        + select(0u, 16u, pinf != ninf)
        + cont_collision_outer()
        + cont_collision_inner();
}
"#;
    let opts = HlslOptions {
        overrides: BTreeMap::from([
            ("pinf".to_owned(), f64::INFINITY),
            ("ninf".to_owned(), f64::NEG_INFINITY),
        ]),
        ..Default::default()
    };
    let hlsl = compile_to_hlsl(src, &opts).expect("compile cmpxchg/inf/continuing collisions");
    let u32_struct = "struct _rune_atomic_cmp_exch_u32 { uint old_value; bool exchanged; };";
    let i32_struct = "struct _rune_atomic_cmp_exch_i32 { int old_value; bool exchanged; };";
    assert_eq!(hlsl.source.matches(u32_struct).count(), 1, "HLSL:\n{}", hlsl.source);
    assert_eq!(hlsl.source.matches(i32_struct).count(), 1, "HLSL:\n{}", hlsl.source);
    for snippet in [
        "_rune_rw_atomic_cmpxchg_u32(buf, 0u,",
        "_rune_rw_atomic_cmpxchg_i32(buf, 4u,",
        "InterlockedCompareExchange(wg_cnt,",
        "InterlockedCompareExchange(wg_signed,",
        "const _rune_atomic_cmp_exch_u32 r_u =",
        "const _rune_atomic_cmp_exch_i32 r_i =",
        "const uint old_u = r_u.old_value;",
        "const int old_i = r_i.old_value;",
        "const bool ok_u = r_u.exchanged;",
        "const bool ok_si = s_i.exchanged;",
        "static const float pinf = asfloat(0x7f800000u);",
        "static const float ninf = asfloat(0xff800000u);",
        "bool _rune_cont_1 = false;",
        "bool _rune_cont_2 = false;",
    ] {
        assert!(hlsl.source.contains(snippet), "missing `{snippet}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("bool _rune_cont ="), "must avoid colliding with user _rune_cont:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("1.#INF"), "non-portable INF in:\n{}", hlsl.source);
    let cs_body = &hlsl.source[hlsl.source.find("void cs_main").expect("cs_main")..];
    assert_eq!(cs_body.matches("pick_cmp(").count(), 1, "compare arg must evaluate once:\n{cs_body}");
    verify_hlsl_with_fxc("atomic_cmpxchg_inf_cont_collision", &hlsl.source, &hlsl.entry_points);

    let wg_only = "\
        var<workgroup> g: atomic<u32>;\n\
        @compute @workgroup_size(1)\n\
        fn cs_wg() {\n\
            let r = atomicCompareExchangeWeak(&g, 0u, 1u);\n\
            _ = r;\n\
        }\n";
    let wg_hlsl = compile_to_hlsl(wg_only, &HlslOptions::default()).expect("compile wg-only cmpxchg");
    assert_eq!(wg_hlsl.source.matches(u32_struct).count(), 1, "HLSL:\n{}", wg_hlsl.source);
    assert!(!wg_hlsl.source.contains("_rune_rw_atomic_cmpxchg_u32"), "HLSL:\n{}", wg_hlsl.source);
    verify_hlsl_with_fxc("atomic_cmpxchg_wg_only", &wg_hlsl.source, &wg_hlsl.entry_points);
    for bad in [
        "var<workgroup> x: u32; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&x, 0u, 1u); }",
        "var<workgroup> g: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 0i, 1u); }",
        "var<workgroup> g: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 0u, 1i); }",
        "var<workgroup> g: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, -1, 1); }",
        "var<workgroup> g: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 0, 4294967296); }",
        "var<workgroup> g: atomic<i32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 2147483648, 0); }",
        "var<workgroup> g: atomic<i32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 0, -2147483649); }",
        "@group(0) @binding(0) var<storage, read> ro: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&ro, 0u, 1u); }",
    ] {
        assert!(parse_and_validate(bad).is_err(), "expected validation error for: {bad}");
    }
    for ok in [
        "var<workgroup> g: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 0, 1); }",
        "var<workgroup> g: atomic<u32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, 0, 4294967295); }",
        "var<workgroup> g: atomic<i32>; @compute @workgroup_size(1) fn f() { _ = atomicCompareExchangeWeak(&g, -2147483648, 2147483647); }",
    ] {
        assert!(parse_and_validate(ok).is_ok(), "expected validation success for: {ok}");
    }
}

#[test]
fn compound_assignment_caches_indices_and_const_array_spec_is_iterative() {
    let src = r#"
struct Buf {
    head: atomic<u32>,
    pad: u32,
    tail: array<u32>,
}
var<workgroup> wg_cnt: atomic<u32>;
@group(0) @binding(0) var<storage, read_write> buf: Buf;

fn next_idx_a(x: u32) -> u32 { return x & 3u; }
fn next_idx_b(x: u32) -> u32 { return (x + 1u) & 3u; }
fn next_idx_i(x: i32) -> i32 { return x & 3i; }
fn next_idx_c(x: u32) -> u32 { return x & 3u; }
fn next_idx_d(x: u32) -> u32 { return x & 3u; }

@compute @workgroup_size(1)
fn cs_main(@builtin(local_invocation_index) li: u32) {
    let _rune_idx_0: u32 = 0u;
    var local_u: array<u32, 4> = array<u32, 4>(10u, 20u, 30u, 40u);
    var local_f: array<f32, 4> = array<f32, 4>(1.5, 2.5, 3.5, 4.5);
    local_u[next_idx_a(li)] += 1u;
    local_u[next_idx_b(li)] /= 2u;
    local_u[next_idx_i(i32(li))] %= 3u;
    local_f[next_idx_d(li)] %= 0.5;
    local_u[li] += 1u + _rune_idx_0;
    buf.tail[next_idx_c(li)] += 5u;
    buf.tail[atomicAdd(&wg_cnt, 1u)] += 1u;
    buf.tail[0u] = local_u[0u] + local_u[1u] + u32(local_f[0u]);
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile compound index cache");
    let cs_body = &hlsl.source[hlsl.source.find("void cs_main").expect("cs_main")..];
    for callee in ["next_idx_a(", "next_idx_b(", "next_idx_i(", "next_idx_d(", "next_idx_c(", "InterlockedAdd(wg_cnt,"] {
        assert_eq!(cs_body.matches(callee).count(), 1, "`{callee}` evaluated more than once:\n{cs_body}");
    }
    assert!(!cs_body.contains("uint _rune_idx_0 = (uint)("), "must skip reserved _rune_idx_0:\n{cs_body}");
    assert!(cs_body.contains("int _rune_idx_"), "signed index temp should use int:\n{cs_body}");
    assert!(cs_body.contains("local_u[li] += (1u + _rune_idx_0);"), "trivial ident index stays inline:\n{cs_body}");
    verify_hlsl_with_fxc("compound_assign_index_cache", &hlsl.source, &hlsl.entry_points);

    let mut len_src = String::new();
    for i in (1..1024).rev() {
        writeln!(len_src, "const n{i} = n{};", i - 1).unwrap();
    }
    len_src.push_str(
        "const n0 = 4u;\n\
         var<private> sized: array<f32, n1023>;\n\
         @compute @workgroup_size(1)\n\
         fn main() { _ = sized[0u]; }\n",
    );
    let len_hlsl = compile_to_hlsl(&len_src, &HlslOptions::default()).expect("compile const len chain");
    assert!(len_hlsl.source.contains("static float sized[4] = (float[4])0;"), "HLSL:\n{}", len_hlsl.source);

    let mut validated = parse_and_validate("@compute @workgroup_size(1) fn main() {}").expect("validate empty");
    const DEEP: usize = 12_000;
    validated.ast.consts = (0..DEEP)
        .rev()
        .map(|i| ConstDecl {
            name: format!("a{i}"),
            ty: if i == 0 {
                Some(TypeExpr::Template {
                    name: "array".to_owned(),
                    args: vec![
                        TemplateArg::Type(TypeExpr::Named("f32".to_owned())),
                        TemplateArg::Expr(Expr::Lit(Literal::Int(4, None))),
                    ],
                })
            } else {
                None
            },
            init: if i == 0 {
                Expr::Call { callee: "array".to_owned(), template_args: Vec::new(), args: Vec::new() }
            } else {
                Expr::Ident(format!("a{}", i - 1))
            },
            span: Span::default(),
        })
        .collect();
    validated.ast.consts.push(ConstDecl { name: "cyc0".to_owned(), ty: None, init: Expr::Ident("cyc1".to_owned()), span: Span::default() });
    validated.ast.consts.push(ConstDecl { name: "cyc1".to_owned(), ty: None, init: Expr::Ident("cyc0".to_owned()), span: Span::default() });
    let opts = HlslOptions::default();
    let writer = HlslWriter::new(&validated, &opts);
    assert_eq!(writer.const_array_spec(&format!("a{}", DEEP - 1)), Some(("float".to_owned(), 4)));
    assert_eq!(writer.const_array_cache.borrow().len(), DEEP);
    assert_eq!(writer.const_array_spec("a1"), Some(("float".to_owned(), 4)));
    assert_eq!(writer.const_array_spec("cyc0"), None);
    assert!(writer.const_visiting.borrow().is_empty());
}

#[test]
fn phony_assign_fixed_array_params_and_inline_array_args_compile_fxc() {
    let src = r#"
const PARAM_COUNT: u32 = 4u;
alias ParamArray = array<vec4<f32>, 4>;
alias Row2 = array<f32, 2>;
alias Grid3x2 = array<Row2, 3>;

struct PassUniforms {
    v0: vec4<f32>,
    v1: vec4<f32>,
    v2: vec4<f32>,
    v3: vec4<f32>,
}

var<workgroup> wg_counter: atomic<u32>;
var<private> priv_grid: array<array<f32, 2>, 3> = array<array<f32, 2>, 3>(
    array<f32, 2>(1.0, 2.0),
    array<f32, 2>(3.0, 4.0),
    array<f32, 2>(5.0, 6.0),
);

@group(0) @binding(0) var<uniform> u: PassUniforms;
@group(0) @binding(1) var<storage, read_write> out_buf: array<vec4<f32>>;

fn grade_custom(
    primary: vec4<f32>,
    _secondary: vec4<f32>,
    _uv: vec2<f32>,
    params: array<vec4<f32>, 4>,
) -> vec4<f32> {
    return vec4<f32>(primary.rgb * 2.0 + params[0].rgb + params[3].rgb, primary.a);
}

fn sum_aliased(p: ParamArray) -> vec4<f32> {
    return p[1u] + p[2u];
}

fn sum_const_len(p: array<vec4<f32>, PARAM_COUNT>) -> f32 {
    return p[0u].w;
}

fn sum_grid(g: array<array<f32, 2>, 3>) -> f32 {
    return g[0u][1u] + g[2u][0u];
}

fn sum_grid_alias(g: Grid3x2) -> f32 {
    return g[1u][0u];
}

fn sum_nested_alias(g: array<Row2, 3>) -> f32 {
    return g[2u][1u];
}

fn sum_u32_div(vals: array<u32, 2>) -> u32 {
    return vals[0u] / 2u + vals[1u];
}

fn sum_u32_grid_div(grid: array<array<u32, 2>, 2>) -> u32 {
    return grid[0u][1u] / 2u + grid[1u][0u];
}

fn sum_u32_vec_grid_div(grid: array<array<vec2<u32>, 2>, 2>) -> u32 {
    return grid[0u][1u][0u] / 2u;
}

@compute @workgroup_size(1)
fn cs_main() {
    let scalar_var: f32 = 1.5;
    atomicStore(&wg_counter, 0u);
    workgroupBarrier();
    _ = atomicAdd(&wg_counter, 1u);
    _ = scalar_var;
    _ = vec4<f32>(1.0, 2.0, 3.0, 4.0);

    let params = array<vec4<f32>, 4>(u.v0, u.v1, u.v2, u.v3);
    let a = grade_custom(u.v0, u.v1, vec2<f32>(0.5, 0.5), params);
    let b = grade_custom(
        u.v0,
        u.v1,
        vec2<f32>(0.25, 0.75),
        array<vec4<f32>, 4>(u.v0, u.v1, u.v2, u.v3),
    );
    let c = sum_aliased(array<vec4<f32>, 4>());
    let d = sum_aliased(ParamArray(u.v0, u.v1, u.v2, u.v3));
    let e = sum_const_len(params);
    let f = sum_grid(priv_grid)
        + sum_grid(array<array<f32, 2>, 3>(
            array<f32, 2>(1.0, 2.0),
            array<f32, 2>(3.0, 4.0),
            array<f32, 2>(5.0, 6.0),
        ))
        + sum_grid(array<array<f32, 2>, 3>())
        + sum_grid_alias(priv_grid)
        + sum_nested_alias(priv_grid);
    let g = sum_u32_div(array<u32, 2>(8u, 3u));
    let h = sum_u32_div(array(4u, 5u));
    let k = sum_u32_grid_div(array(array(8u, 4u), array(6u, 2u)));
    let m = sum_u32_vec_grid_div(array<array<vec2<u32>, 2>, 2>());
    out_buf[0u] = a + b + c + d + vec4<f32>(e, f, f32(g + h + k + m), 1.0);
}
"#;
    let validated = parse_and_validate(src).expect("validate phony assign and array params");
    let opts = HlslOptions::default();
    let writer = HlslWriter::new(&validated, &opts);
    let f32_ty = || TypeExpr::Named("f32".to_owned());
    let arr_ty = |elem: TypeExpr, len: Option<i64>| TypeExpr::Template {
        name: "array".to_owned(),
        args: match len {
            Some(n) => {
                vec![TemplateArg::Type(elem), TemplateArg::Expr(Expr::Lit(Literal::Int(n, None)))]
            }
            None => vec![TemplateArg::Type(elem)],
        },
    };
    assert_eq!(writer.resolve_hlsl_type_array_dims(&f32_ty()), None);
    assert_eq!(writer.resolve_hlsl_type_array_dims(&arr_ty(f32_ty(), None)), None);
    assert_eq!(writer.resolve_hlsl_type_array_dims(&arr_ty(f32_ty(), Some(0))), None);
    assert_eq!(
        writer.resolve_hlsl_type_array_dims(&arr_ty(arr_ty(f32_ty(), Some(2)), Some(3))),
        Some(("float".to_owned(), "[3][2]".to_owned(), "float[2]".to_owned())),
    );
    assert_eq!(
        writer.resolve_hlsl_type_array_dims(&arr_ty(
            arr_ty(arr_ty(f32_ty(), Some(2)), Some(3)),
            Some(4),
        )),
        Some(("float".to_owned(), "[4][3][2]".to_owned(), "float[3][2]".to_owned())),
    );
    assert_eq!(
        writer.resolve_hlsl_type_array_dims(&TypeExpr::Named("ParamArray".to_owned())),
        Some(("float4".to_owned(), "[4]".to_owned(), "float4".to_owned())),
    );
    assert_eq!(
        writer.resolve_hlsl_type_array_dims(&TypeExpr::Named("Grid3x2".to_owned())),
        Some(("float".to_owned(), "[3][2]".to_owned(), "float[2]".to_owned())),
    );
    assert_eq!(
        writer.resolve_hlsl_type_array_dims(&arr_ty(TypeExpr::Named("Row2".to_owned()), Some(3))),
        Some(("float".to_owned(), "[3][2]".to_owned(), "float[2]".to_owned())),
    );

    let hlsl = emit_hlsl(&validated, &opts).expect("emit phony assign and array params HLSL");
    for snippet in [
        "float4 grade_custom(float4 primary, float4 _secondary, float2 _uv, float4 params[4])",
        "float4 sum_aliased(float4 p[4])",
        "float sum_const_len(float4 p[4])",
        "float sum_grid(float g[3][2])",
        "float sum_grid_alias(float g[3][2])",
        "float sum_nested_alias(float g[3][2])",
        "uint sum_u32_div(uint vals[2])",
        "_rune_div_uint(vals[0u], 2u)",
        "uint sum_u32_grid_div(uint grid[2][2])",
        "_rune_div_uint(grid[0u][1u], 2u)",
        "uint sum_u32_vec_grid_div(uint2 grid[2][2])",
        "_rune_div_uint(grid[0u][1u][0u], 2u)",
        "    _rune_at_1;\n",
        "    scalar_var;\n",
        "    float4(1.0, 2.0, 3.0, 4.0);\n",
        "    const float4 params[4] = { u.v0, u.v1, u.v2, u.v3 };\n",
        "    float4 _rune_arr_2[4] = { u.v0, u.v1, u.v2, u.v3 };\n",
        "    float4 _rune_arr_3[4] = (float4[4])0;\n",
        "    float4 _rune_arr_4[4] = { u.v0, u.v1, u.v2, u.v3 };\n",
        "    float _rune_arr_8[3][2] = { _rune_arr_5, _rune_arr_6, _rune_arr_7 };\n",
        "    float _rune_arr_9[3][2] = (float[3][2])0;\n",
        "    uint _rune_arr_10[2] = { 8u, 3u };\n",
        "    uint _rune_arr_11[2] = { 4u, 5u };\n",
        "    uint _rune_arr_14[2][2] = { _rune_arr_12, _rune_arr_13 };\n",
        "    uint2 _rune_arr_15[2][2] = (uint2[2][2])0;\n",
    ] {
        assert!(hlsl.source.contains(snippet), "missing `{snippet}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("(void)"), "unexpected (void) cast in:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("array "), "unexpected raw array param in:\n{}", hlsl.source);
    verify_hlsl_with_fxc("phony_assign_and_array_params", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn cbuffer_limit_atomic_ptr_local_const_override_nan_and_nested_storage_arrays() {
    let opts = HlslOptions::default();
    let limit_msg = "HLSL: constant buffer exceeds SM 5.1 65536-byte limit";
    for bad in [
        "@group(0) @binding(0) var<uniform> big: array<vec4<f32>, 4097>; @compute @workgroup_size(1) fn cs() { _ = big[0u]; }",
        "@group(0) @binding(0) var<uniform> big_f: array<f32, 4097>; @compute @workgroup_size(1) fn cs() { _ = big_f[0u]; }",
        "struct Big { @size(1000000000) a: vec4<f32>, b: vec4<f32>, } @group(0) @binding(0) var<uniform> u: Big; @compute @workgroup_size(1) fn cs() { _ = u.a; }",
    ] {
        let err = compile_to_hlsl(bad, &opts).expect_err("oversized cbuffer must fail");
        assert!(err.message.contains(limit_msg), "unexpected error: {err}");
    }
    assert!(compile_to_hlsl("@group(0) @binding(0) var<uniform> ok: array<vec4<f32>, 4096>; @compute @workgroup_size(1) fn cs() { _ = ok[0u]; }", &opts).is_ok());
    assert!(compile_to_hlsl("@group(0) @binding(0) var<uniform> ok_f: array<f32, 4096>; @compute @workgroup_size(1) fn cs() { _ = ok_f[0u]; }", &opts).is_ok());
    assert!(compile_to_hlsl("struct Huge { data: array<vec4<f32>, 4097>, } @group(0) @binding(0) var<storage, read> s: Huge; @compute @workgroup_size(1) fn cs() { _ = s.data[0u]; }", &opts).is_ok());

    let wg_src = "var<workgroup> wg_i: atomic<i32>; var<workgroup> wg_u: atomic<u32>; var<workgroup> wg_arr: array<atomic<i32>, 2>;
@group(0) @binding(0) var<storage, read_write> out: vec4<i32>;
@compute @workgroup_size(1) fn cs_main() {
    let pi = &wg_i; let a = atomicAdd(pi, -1); let b = atomicLoad(pi);
    let pa = &wg_arr; let c = atomicMin(&(*pa)[0u], -2);
    let wg_i = &wg_u; let u = atomicLoad(wg_i); out = vec4<i32>(a, b, c, i32(u));
}";
    let wg_val = parse_and_validate(wg_src).expect("validate wg atomic ptrs");
    let mut wg_w = HlslWriter::new(&wg_val, &opts);
    assert!(wg_w.atomic_arg_is_signed(Some(&Expr::Ident("wg_i".to_owned()))));
    wg_w.locals.insert("wg_i".to_owned(), "int".to_owned());
    assert!(!wg_w.atomic_arg_is_signed(Some(&Expr::Ident("wg_i".to_owned()))));
    let wg_hlsl = emit_hlsl(&wg_val, &opts).expect("emit wg atomic ptrs");
    for s in [
        "const int a =", "const int b =", "const int c =", "const uint u =",
        "InterlockedAdd(wg_i, (int)((-1)),", "InterlockedOr(wg_i, 0,",
        "InterlockedMin(wg_arr[0u], (int)((-2)),", "InterlockedOr(wg_u, 0u,",
    ] { assert!(wg_hlsl.source.contains(s), "missing `{s}` in:\n{}", wg_hlsl.source); }
    verify_hlsl_with_fxc("wg_atomic_ptr_signed", &wg_hlsl.source, &wg_hlsl.entry_points);

    let lc_src = "const N: u32 = 4u; const CH: u32 = 0u;
@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var s: sampler;
@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    const CH: u32 = u32((3i - 1i) / 2i); var a: array<f32, N>; var acc = textureGather(CH, t, s, uv);
    { const N: u32 = 2u; const CH = CH + 1u; var b: array<f32, N>; acc += textureGather(CH, t, s, uv) + vec4<f32>(b[0u]); }
    const CH3 = (1u << 1u) | 1u; const CH_F: u32 = u32(2.0); var c: array<f32, N>;
    return acc + textureGather(CH, t, s, uv) + textureGather(CH_F, t, s, uv) + textureGather(CH3, t, s, uv) + vec4<f32>(a[0u] + c[0u]);
}";
    let lc_val = parse_and_validate(lc_src).expect("validate local consts");
    assert_eq!(super::helpers::hlsl_emitted_type_size(&crate::wgsl::check::Type::Array { elem: Box::new(crate::wgsl::check::Type::Scalar(crate::wgsl::check::Scalar::F32)), len: Some(4097), stride: 4 }, &lc_val), 65_540);
    let mut lc_w = HlslWriter::new(&lc_val, &opts);
    assert_eq!(lc_w.eval_const_u32_scoped(&Expr::Ident("N".to_owned())), Some(4));
    lc_w.locals.insert("N".to_owned(), "uint".to_owned());
    assert_eq!(lc_w.eval_const_u32_scoped(&Expr::Ident("N".to_owned())), None);
    let lc_hlsl = emit_hlsl(&lc_val, &opts).expect("emit local consts");
    for s in ["float a[4] =", "float b[2] =", "float c[4] =", "t.GatherGreen(s, uv)", "t.GatherBlue(s, uv)", "t.GatherAlpha(s, uv)"] {
        assert!(lc_hlsl.source.contains(s), "missing `{s}` in:\n{}", lc_hlsl.source);
    }
    assert_eq!((lc_hlsl.source.matches("t.GatherGreen(s, uv)").count(), lc_hlsl.source.matches("t.GatherBlue(s, uv)").count()), (2, 2), "HLSL:\n{}", lc_hlsl.source);
    verify_hlsl_with_fxc("local_const_gather_and_array", &lc_hlsl.source, &lc_hlsl.entry_points);

    assert_eq!((format_hlsl_f32(1e300).as_str(), format_hlsl_f32(-1e300).as_str(), format_hlsl_f32(f64::NAN).as_str()), ("asfloat(0x7f800000u)", "asfloat(0xff800000u)", "0.0"));
    let ov_src = "override ov_inf: f32 = 0.0; override ov_ninf: f32 = 0.0; override ov_nan: f32 = 0.0;
override ov_b: bool = true; override ov_u: u32 = 7u; override ov_i: i32 = -3;
struct Grid { cells: array<array<f32, 2>, 3>, }
@group(0) @binding(0) var<storage, read> src_grid: Grid; @group(0) @binding(1) var<storage, read_write> dst_grid: Grid;
@compute @workgroup_size(1) fn cs_main() { let g = src_grid; dst_grid = g; dst_grid.cells[0u][0u] = ov_inf + ov_ninf + ov_nan + f32(ov_b) + f32(ov_u) + f32(ov_i); }";
    let ov_opts = HlslOptions {
        overrides: BTreeMap::from([
            ("ov_inf".to_owned(), 1e300), ("ov_ninf".to_owned(), -1e300), ("ov_nan".to_owned(), f64::NAN),
            ("ov_b".to_owned(), f64::NAN), ("ov_u".to_owned(), f64::NAN), ("ov_i".to_owned(), f64::NAN),
        ]),
        ..Default::default()
    };
    let ov_hlsl = compile_to_hlsl(ov_src, &ov_opts).expect("emit overrides & nested grid");
    for s in [
        "static const float ov_inf = asfloat(0x7f800000u);", "static const float ov_ninf = asfloat(0xff800000u);",
        "static const float ov_nan = 0.0;", "static const bool ov_b = false;",
        "static const uint ov_u = 0u;", "static const int ov_i = 0;", "float cells[3][2];",
        "for (uint _i0 = 0u; _i0 < 3u; _i0++)", "for (uint _i1 = 0u; _i1 < 2u; _i1++)",
        "_r.cells[_i0][_i1] =", "_v.cells[_i0][_i1]",
    ] { assert!(ov_hlsl.source.contains(s), "missing `{s}` in:\n{}", ov_hlsl.source); }
    verify_hlsl_with_fxc("override_nan_and_nested_storage_grid", &ov_hlsl.source, &ov_hlsl.entry_points);
    let deep_ty = (0..17).fold("f32".to_owned(), |acc, _| format!("array<{acc}, 1>"));
    let deep_src = format!("struct Deep {{ a: {deep_ty}, }} @group(0) @binding(0) var<storage, read> d: Deep; @compute @workgroup_size(1) fn cs() {{ let x = d; _ = x; }}");
    let deep_err = compile_to_hlsl(&deep_src, &opts).expect_err("17-deep nested array must fail");
    assert!(deep_err.message.contains("maximum depth"), "unexpected error: {deep_err}");
    for bad_f16 in [
        "enable f16; struct H { a: array<f16, 2>, } @group(0) @binding(0) var<storage, read> h: H; @compute @workgroup_size(1) fn cs() { let x = h; _ = x; }",
        "enable f16; @group(0) @binding(0) var<storage, read_write> h: array<f16>; @compute @workgroup_size(1) fn cs() { h[0u] = 1.0h; }",
        "enable f16; @group(0) @binding(0) var<storage, read> h: array<array<vec2<f16>, 2>, 2>; @compute @workgroup_size(1) fn cs() { _ = h[0u][1u]; }",
    ] {
        let err = compile_to_hlsl(bad_f16, &opts).expect_err("f16 raw storage must fail in SM 5.1");
        assert!(err.message.contains("f16 in storage buffers"), "unexpected error: {err}");
    }
}
