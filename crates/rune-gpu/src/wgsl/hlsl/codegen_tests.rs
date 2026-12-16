//! Deterministic HLSL SM 5.1 codegen tests covering const DAG caching, iterative topo sorting,
//! cbuffer array/struct padding, workgroup/private globals, atomics, `arrayLength`, zero-arg
//! constructors, operators, pack/bit/texture builtins, keyword escaping, short-circuiting,
//! `loop`/`continuing` scoping, and exhaustive `switch` returns.

use std::fmt::Write as _;

use super::bindings::{collect_reachability, topo_sorted_reachable_helpers};
use super::helpers::{format_hlsl_f32, hlsl_ident};
use super::matrix::topo_sorted_consts;
use super::{HlslOptions, emit_hlsl};
use crate::wgsl::ast::{ConstDecl, Expr, FnDecl, Literal, Stmt};
use crate::wgsl::lexer::Span;
use crate::wgsl::parser::parse_module;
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

    assert_eq!(format_hlsl_f32(f64::INFINITY), "1.#INF");
    assert_eq!(format_hlsl_f32(f64::NEG_INFINITY), "-1.#INF");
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
    let base_src = "\
        @group(0) @binding(0) var<storage, read_write> out_buf: array<u32>;\n\
        @group(0) @binding(1) var<uniform> shadow_g: u32;\n\
        @compute @workgroup_size(1)\n\
        fn cs_cont() { out_buf[0u] = shadow_g; }\n";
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
    let mut validated = parse_and_validate(base_src).expect("validate base");
    validated.ast = parse_module(cont_src).expect("parse continuing scope");
    let opts = HlslOptions { entry_point: Some("cs_cont".to_owned()), ..Default::default() };
    let cont_hlsl = emit_hlsl(&validated, &opts).expect("emit continuing scope");
    assert!(cont_hlsl.source.contains("uint shadow_g = (uint)0;"), "HLSL:\n{}", cont_hlsl.source);
    assert!(cont_hlsl.source.contains("shadow_g = 1u;"), "HLSL:\n{}", cont_hlsl.source);
    assert!(cont_hlsl.source.contains("i += shadow_g;"), "HLSL:\n{}", cont_hlsl.source);
    assert!(!cont_hlsl.source.contains("_U_shadow_g"), "shadowed global must be pruned:\n{}", cont_hlsl.source);
    verify_hlsl_with_fxc("continuing_body_scope", &cont_hlsl.source, &cont_hlsl.entry_points);
}
