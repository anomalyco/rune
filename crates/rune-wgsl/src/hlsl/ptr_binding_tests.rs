//! Regression tests for HLSL pointer parameters/aliases (`#8510`), whole-module aliased bindings
//! (`#8518`), aliased/entry-point-filtered I/O structs (`#8513`), parameter shadowing (`#8515`),
//! and expanded HLSL/C++ identifier escaping (`#8517`).

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::helpers::hlsl_ident;
use super::{HlslOptions, HlslWriter};
use crate::ast::{TemplateArg, TypeExpr};
use crate::tests::verify_hlsl_with_fxc;
use crate::{compile_to_hlsl, parse_and_validate};

fn assert_no_duplicate_registers(hlsl: &str) {
    let mut seen: HashSet<(char, u32, u32)> = HashSet::new();
    for line in hlsl.lines() {
        let mut rest = line;
        while let Some(idx) = rest.find("register(") {
            rest = &rest[idx + "register(".len()..];
            let Some(end) = rest.find(')') else { break };
            let spec = &rest[..end];
            rest = &rest[end + 1..];
            let Some((reg_part, space_part)) = spec.split_once(',') else { continue };
            let reg_part = reg_part.trim();
            let space_part = space_part.trim().strip_prefix("space").unwrap_or("");
            let mut chars = reg_part.chars();
            let Some(kind) = chars.next() else { continue };
            let Ok(reg) = chars.as_str().parse::<u32>() else { continue };
            let Ok(space) = space_part.parse::<u32>() else { continue };
            assert!(
                seen.insert((kind, reg, space)),
                "duplicate HLSL register({reg_part}, space{space}) in:\n{hlsl}"
            );
        }
    }
}

#[test]
fn whole_module_same_class_and_cross_class_aliased_bindings_avoid_collisions() {
    let same_class = r#"
@group(0) @binding(0) var<uniform> u_a: vec4<f32>;
@group(0) @binding(0) var<uniform> u_b: vec4<f32>;
@group(0) @binding(1) var<uniform> u_c: vec4<f32>;
@group(0) @binding(2) var t_a: texture_2d<f32>;
@group(0) @binding(2) var t_b: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> rw_a: array<f32>;
@group(0) @binding(3) var<storage, read_write> rw_b: array<f32>;
@group(0) @binding(4) var s_a: sampler;
@group(0) @binding(4) var s_b: sampler;

@compute @workgroup_size(1)
fn cs_a() {
    let c = textureSampleLevel(t_a, s_a, vec2<f32>(0.5, 0.5), 0.0) + u_a;
    rw_a[0u] = c.x;
}

@compute @workgroup_size(1)
fn cs_b() {
    let c = textureSampleLevel(t_b, s_b, vec2<f32>(0.5, 0.5), 0.0) + u_b + u_c;
    rw_b[0u] = c.x;
}
"#;
    let mut opts = HlslOptions::default();
    opts.resource_map.insert((0, 0), (0, 0));
    opts.resource_map.insert((0, 1), (0, 1));
    opts.resource_map.insert((0, 2), (0, 0));
    opts.resource_map.insert((0, 3), (0, 0));
    opts.resource_map.insert((0, 4), (0, 0));
    let out = compile_to_hlsl(same_class, &opts).expect("compile same-class whole-module aliases");
    for expected in [
        "cbuffer _U_u_a : register(b0, space0)",
        "cbuffer _U_u_b : register(b2, space0)",
        "cbuffer _U_u_c : register(b1, space0)",
        "Texture2D<float4> t_a : register(t0, space0);",
        "Texture2D<float4> t_b : register(t1, space0);",
        "RWByteAddressBuffer rw_a : register(u0, space0);",
        "RWByteAddressBuffer rw_b : register(u1, space0);",
        "SamplerState s_a : register(s0, space0);",
        "SamplerState s_b : register(s1, space0);",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in:\n{}", out.source);
    }
    assert_no_duplicate_registers(&out.source);
    verify_hlsl_with_fxc("whole_module_same_class_aliases", &out.source, &out.entry_points);

    let cross_class = r#"
@group(0) @binding(0) var<uniform> u_a: vec4<f32>;
@group(0) @binding(0) var t_b: texture_2d<f32>;
@group(0) @binding(0) var<storage, read_write> rw_c: array<f32>;
@group(0) @binding(0) var s_d: sampler;
@group(0) @binding(1) var<uniform> u_unmapped: vec4<f32>;
@group(0) @binding(2) var t_unmapped: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> rw_unmapped: array<f32>;
@group(0) @binding(4) var s_unmapped: sampler;

@compute @workgroup_size(1)
fn cs_u() {
    let c = textureSampleLevel(t_unmapped, s_unmapped, vec2<f32>(0.5, 0.5), 0.0) + u_a + u_unmapped;
    rw_unmapped[0u] = c.x;
}

@compute @workgroup_size(1)
fn cs_t() {
    let c = textureSampleLevel(t_b, s_unmapped, vec2<f32>(0.5, 0.5), 0.0) + u_unmapped;
    rw_unmapped[0u] = c.x;
}

@compute @workgroup_size(1)
fn cs_rw() {
    rw_c[0u] = u_unmapped.x;
}

@compute @workgroup_size(1)
fn cs_s() {
    let c = textureSampleLevel(t_unmapped, s_d, vec2<f32>(0.5, 0.5), 0.0);
    rw_unmapped[0u] = c.x;
}
"#;
    let mut cross_opts = HlslOptions::default();
    cross_opts.resource_map.insert((0, 0), (0, 0));
    let cross = compile_to_hlsl(cross_class, &cross_opts).expect("compile cross-class aliases");
    for expected in [
        "cbuffer _U_u_a : register(b0, space0)",
        "cbuffer _U_u_unmapped : register(b1, space0)",
        "Texture2D<float4> t_b : register(t0, space0);",
        "Texture2D<float4> t_unmapped : register(t1, space0);",
        "RWByteAddressBuffer rw_c : register(u0, space0);",
        "RWByteAddressBuffer rw_unmapped : register(u1, space0);",
        "SamplerState s_d : register(s0, space0);",
        "SamplerState s_unmapped : register(s1, space0);",
    ] {
        assert!(cross.source.contains(expected), "missing `{expected}` in:\n{}", cross.source);
    }
    assert_no_duplicate_registers(&cross.source);
    verify_hlsl_with_fxc("whole_module_cross_class_aliases", &cross.source, &cross.entry_points);
}

#[test]
fn unreachable_uniform_mat2x2_does_not_leak_split_helpers_or_layout() {
    let src = r#"
struct MatHolder {
    m: mat2x2<f32>,
    arr: array<mat2x2<f32>, 2>,
};

@group(0) @binding(0) var<uniform> dead_u: MatHolder;
@group(0) @binding(1) var<uniform> dead_arr: array<mat2x2<f32>, 2>;
@group(0) @binding(2) var<storage, read_write> out_buf: array<f32>;

@compute @workgroup_size(1)
fn cs_live() {
    var local_h: MatHolder;
    out_buf[0u] = local_h.m[0u].x;
}

@compute @workgroup_size(1)
fn cs_dead() {
    out_buf[0u] = dead_u.m[0u].x + dead_arr[0u][0u].x;
}
"#;
    let live = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("cs_live".to_owned()), ..Default::default() },
    )
    .expect("compile cs_live");
    assert!(live.source.contains("float2x2 m;"), "HLSL:\n{}", live.source);
    assert!(live.source.contains("float2x2 arr[2];"), "HLSL:\n{}", live.source);
    for omitted in ["_rune_mat_elem_2x2", "_rune_mat_MatHolder_m", "m_col0"] {
        assert!(!live.source.contains(omitted), "unexpected `{omitted}` in:\n{}", live.source);
    }
    verify_hlsl_with_fxc("unreachable_mat2x2_live", &live.source, &live.entry_points);

    let dead = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("cs_dead".to_owned()), ..Default::default() },
    )
    .expect("compile cs_dead");
    for expected in ["struct _rune_mat_elem_2x2", "_rune_mat_MatHolder_m", "float2 m_col0;"] {
        assert!(dead.source.contains(expected), "missing `{expected}` in:\n{}", dead.source);
    }
    verify_hlsl_with_fxc("unreachable_mat2x2_dead", &dead.source, &dead.entry_points);
}

#[test]
fn ptr_params_aliases_dynamic_index_caching_and_shadowing_compile_fxc() {
    let src = r#"
struct Pair {
    a: f32,
    b: f32,
};

alias MutF = ptr<function, f32>;
alias ArrPtr = ptr<function, array<f32, 2>>;
alias RoStorageF = ptr<storage, f32>;
alias RwStorageF = ptr<storage, f32, read_write>;

var<private> g_priv: f32 = 1.0;
var<private> g_idx: u32 = 0u;
var<workgroup> g_wg: u32;

@group(0) @binding(0) var<uniform> u_val: f32;
@group(0) @binding(1) var<storage, read> ro_val: f32;
@group(0) @binding(2) var<storage, read_write> out_buf: array<f32>;

fn side_effect() -> u32 {
    let cur = g_idx;
    g_idx += 1u;
    return cur & 3u;
}

fn fill(out: ptr<function, Pair>, vid: u32) {
    (*out).a = f32(vid);
    (*out).b = 2.0;
}

fn bump_priv(p: ptr<private, f32>) {
    *p += 3.0;
}

fn bump_wg(p: ptr<workgroup, u32>) {
    *p += 4u;
}

fn bump_alias(p: MutF) {
    let q = p;
    *q += 5.0;
}

fn bump_arr(a: ArrPtr) {
    (*a)[0u] += 6.0;
}

fn read_uniform(p: ptr<uniform, f32>) -> f32 {
    return *p;
}

fn read_storage(p: RoStorageF) -> f32 {
    return *p;
}

fn write_storage_sig(p: RwStorageF) {
    *p = 7.0;
}

@compute @workgroup_size(1)
fn cs_main(@builtin(local_invocation_index) vid: u32) {
    var v_out: Pair;
    fill(&v_out, vid);
    bump_priv(&g_priv);
    g_wg = 0u;
    bump_wg(&g_wg);
    var acc: f32 = 1.0;
    bump_alias(&acc);
    var pair_arr: array<f32, 2> = array<f32, 2>(1.0, 2.0);
    bump_arr(&pair_arr);

    var arr: array<f32, 4> = array<f32, 4>(0.0, 1.0, 2.0, 3.0);
    let p = &arr[side_effect()];
    *p += 1.0;
    *p += 2.0;

    let alias_p = p;
    *alias_p += 0.5;

    var shadow_sum: f32 = 0.0;
    {
        let p: f32 = 5.0;
        shadow_sum += p;
    }
    *p += shadow_sum;
    {
        let p = &acc;
        *p += 1.5;
    }
    *p += 0.25;

    let ro = read_uniform(&u_val) + read_storage(&ro_val);
    write_storage_sig(&out_buf[0u]);
    out_buf[1u] = v_out.a + v_out.b + g_priv + f32(g_wg) + acc + pair_arr[0u] + arr[0u] + ro;
}
"#;
    let validated = parse_and_validate(src).expect("validate ptr shader");
    let opts = HlslOptions::default();
    let writer = HlslWriter::new(&validated, &opts);
    let storage_ro = TypeExpr::Template {
        name: "ptr".to_owned(),
        args: vec![
            TemplateArg::Type(TypeExpr::Named("storage".to_owned())),
            TemplateArg::Type(TypeExpr::Named("f32".to_owned())),
        ],
    };
    let storage_rw = TypeExpr::Template {
        name: "ptr".to_owned(),
        args: vec![
            TemplateArg::Type(TypeExpr::Named("storage".to_owned())),
            TemplateArg::Type(TypeExpr::Named("f32".to_owned())),
            TemplateArg::Type(TypeExpr::Named("read_write".to_owned())),
        ],
    };
    assert_eq!(
        writer.resolve_hlsl_ptr_param(&storage_ro),
        Some(("", "float".to_owned(), String::new(), None))
    );
    assert_eq!(
        writer.resolve_hlsl_ptr_param(&storage_rw),
        Some(("inout ", "float".to_owned(), String::new(), None))
    );

    let hlsl = compile_to_hlsl(src, &opts).expect("compile ptr shader");
    for expected in [
        "void fill(inout Pair _r_out, uint vid)",
        "void bump_priv(inout float p)",
        "void bump_wg(inout uint p)",
        "void bump_alias(inout float p)",
        "void bump_arr(inout float a[2])",
        "float read_uniform(float p)",
        "float read_storage(float p)",
        "void write_storage_sig(inout float p)",
        "fill(v_out, vid);",
        "bump_priv(g_priv);",
        "bump_wg(g_wg);",
        "const uint _ptr_idx_0 = (uint)(side_effect());",
        "arr[_ptr_idx_0] += 1.0;",
        "arr[_ptr_idx_0] += 2.0;",
        "arr[_ptr_idx_0] += 0.5;",
        "const float _rune_loc_p_0 = 5.0;",
        "shadow_sum += _rune_loc_p_0;",
        "arr[_ptr_idx_0] += shadow_sum;",
        "acc += 1.5;",
        "arr[_ptr_idx_0] += 0.25;",
        "float _inout_1 = asfloat(out_buf.Load(((uint)(0u) * 4u)));",
        "write_storage_sig(_inout_1);",
        "out_buf.Store(((uint)(0u) * 4u), asuint(_inout_1));",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    assert!(
        !hlsl.source.contains("write_storage_sig(asfloat("),
        "raw storage inout arg must use copy-in/copy-out temp:\n{}",
        hlsl.source
    );
    assert!(!hlsl.source.contains("fill((v_out)"), "unexpected parens on inout arg:\n{}", hlsl.source);
    let cs_body = &hlsl.source[hlsl.source.find("void cs_main").expect("cs_main")..];
    assert_eq!(
        cs_body.matches("side_effect(").count(),
        1,
        "dynamic index in `let p = &arr[side_effect()]` must evaluate once:\n{cs_body}"
    );
    verify_hlsl_with_fxc("ptr_params_and_aliases", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn param_shadowing_global_sampler_and_const_renames_cleanly() {
    let src = r#"
const GAIN: f32 = 2.0;

@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var dead_s: sampler;

fn sample_with(samp: sampler, uv: vec2<f32>, GAIN: f32) -> vec4<f32> {
    return textureSample(tex, samp, uv) * GAIN;
}

fn keep_unshadowed(dead_s: sampler, uv: vec2<f32>) -> vec4<f32> {
    return textureSample(tex, dead_s, uv);
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return sample_with(samp, uv, GAIN) + keep_unshadowed(samp, uv);
}
"#;
    let mut opts = HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    opts.sampler_index_buffers.insert(0, (0, 2));
    opts.resource_map.insert((0, 0), (0, 0));
    opts.resource_map.insert((0, 1), (0, 0));
    let hlsl = compile_to_hlsl(src, &opts).expect("compile param shadowing");
    for expected in [
        "#define samp _SamplerHeap[_SamplerIdx_0[0]]",
        "float4 sample_with(SamplerState _rune_loc_samp_0, float2 uv, float _rune_loc_GAIN_1)",
        "tex.Sample(_rune_loc_samp_0, uv)",
        "float4 keep_unshadowed(SamplerState dead_s, float2 uv)",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("SamplerState samp"), "HLSL:\n{}", hlsl.source);
    assert_no_duplicate_registers(&hlsl.source);
    verify_hlsl_with_fxc("param_shadowing_sampler_heap", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn expanded_hlsl_reserved_identifiers_and_struct_ctors_escape() {
    for kw in [
        "float",
        "int",
        "uint",
        "void",
        "bool2",
        "bool3",
        "bool4",
        "int2",
        "int3",
        "int4",
        "uint2",
        "uint3",
        "uint4",
        "float2",
        "float3",
        "float4",
        "half2",
        "half3",
        "half4",
        "float2x2",
        "float3x4",
        "float4x4",
        "half2x3",
        "half4x2",
        "half4x4",
        "signed",
        "short",
        "long",
        "char",
        "auto",
        "enum",
        "union",
        "template",
        "typename",
        "new",
        "delete",
        "this",
        "private",
        "public",
        "protected",
        "virtual",
        "explicit",
        "friend",
        "mutable",
        "try",
        "catch",
        "throw",
        "goto",
        "sizeof",
        "asm",
        "asm_fragment",
        "Buffer",
        "Texture1D",
        "Texture2D",
        "Texture2DMS",
        "Texture2DArray",
        "Texture3D",
        "TextureCube",
        "TextureCubeArray",
        "RWTexture2D",
        "ByteAddressBuffer",
        "RWByteAddressBuffer",
        "StructuredBuffer",
        "RWStructuredBuffer",
        "SamplerState",
        "SamplerComparisonState",
    ] {
        assert_eq!(hlsl_ident(kw), format!("_r_{kw}"));
    }

    let src = r#"
struct Buffer {
    float: f32,
    int: u32,
    Texture2D: vec2<f32>,
};

struct float {
    x: f32,
};

struct SamplerState {
    m: mat2x2<f32>,
};

alias BufAlias = Buffer;

@group(0) @binding(0) var<uniform> u_buf: Buffer;
@group(0) @binding(1) var<storage, read> s_buf: Buffer;
@group(0) @binding(2) var<uniform> u_mat: SamplerState;
@group(0) @binding(3) var<storage, read_write> out_buf: array<f32>;

fn short(long: f32) -> f32 {
    let auto = long + 1.0;
    let this = auto * 2.0;
    return this;
}

@compute @workgroup_size(1)
fn cs_main() {
    let private = Buffer(1.0, 4u, vec2<f32>(2.0, 3.0));
    let template = BufAlias();
    let typename = BufAlias(5.0, 6u, vec2<f32>(7.0, 8.0));
    let loaded = s_buf;
    let q = loaded.int / 2u;
    let f = f32(1);
    let sf = float(2.0);
    let mv = u_mat.m * vec2<f32>(1.0, 0.0);
    out_buf[0u] = short(private.float + template.float + typename.float + u_buf.float)
        + f32(q)
        + f
        + sf.x
        + mv.x;
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile escaped idents");
    for expected in [
        "struct _r_Buffer {",
        "float _r_float;",
        "uint _r_int;",
        "float2 _r_Texture2D;",
        "_r_Buffer _ctor__r_Buffer(float _a0, uint _a1, float2 _a2)",
        "struct _r_float {",
        "struct _r_SamplerState {",
        "float2x2 _rune_mat__r_SamplerState_m(_r_SamplerState _s)",
        "_r_Buffer _rune_load_ro_Buffer(ByteAddressBuffer _b, uint _off)",
        "float _r_short(float _r_long)",
        "const _r_Buffer _r_private = _ctor__r_Buffer(1.0, 4u, float2(2.0, 3.0));",
        "const _r_Buffer _r_template = ((_r_Buffer)0);",
        "const _r_Buffer _r_typename = _ctor__r_Buffer(5.0, 6u, float2(7.0, 8.0));",
        "_rune_div_uint(loaded._r_int, 2u)",
        "const float f = ((float)(1));",
        "const _r_float sf = _ctor__r_float(2.0);",
        "_rune_mat__r_SamplerState_m(u_mat)",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("expanded_hlsl_reserved_idents", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn aliased_and_entry_point_filtered_io_structs_emit_matching_semantics() {
    let src = r#"
struct SharedIo {
    @location(0) color: vec4<f32>,
};

alias VsIn = SharedIo;
alias FragOut = SharedIo;
alias FragOut2 = FragOut;

@vertex
fn vs_in(v: VsIn) -> @builtin(position) vec4<f32> {
    return v.color;
}

@fragment
fn fs_in(i: SharedIo) -> @location(0) vec4<f32> {
    return i.color;
}

@fragment
fn fs_out() -> FragOut2 {
    return FragOut(vec4<f32>(1.0, 0.5, 0.25, 1.0));
}
"#;
    let vs = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("vs_in".to_owned()), ..Default::default() },
    )
    .expect("compile vs_in");
    assert!(vs.source.contains("float4 color : LOC0;"), "HLSL:\n{}", vs.source);
    verify_hlsl_with_fxc("aliased_io_vs_in", &vs.source, &vs.entry_points);

    let fs_in = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("fs_in".to_owned()), ..Default::default() },
    )
    .expect("compile fs_in");
    assert!(fs_in.source.contains("float4 color : TEXCOORD0;"), "HLSL:\n{}", fs_in.source);
    verify_hlsl_with_fxc("aliased_io_fs_in", &fs_in.source, &fs_in.entry_points);

    let fs_out = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("fs_out".to_owned()), ..Default::default() },
    )
    .expect("compile fs_out");
    assert!(fs_out.source.contains("float4 color : SV_Target0;"), "HLSL:\n{}", fs_out.source);
    assert!(fs_out.source.contains("SharedIo fs_out()"), "HLSL:\n{}", fs_out.source);
    verify_hlsl_with_fxc("aliased_io_fs_out", &fs_out.source, &fs_out.entry_points);
}

#[test]
fn storage_ptr_copy_in_out_and_index_value_capture_compile_fxc() {
    let src = r#"
struct Holder {
    a: f32,
    b: f32,
};

var<private> g_idx: u32 = 0u;
@group(0) @binding(0) var<storage, read_write> out_buf: array<f32>;
@group(0) @binding(1) var<storage, read_write> out_holder: Holder;

fn next_idx() -> u32 {
    let cur = g_idx;
    g_idx += 1u;
    return cur & 3u;
}

fn set_val(p: ptr<storage, f32, read_write>) {
    *p = 7.0;
}

fn bump_and_get(p: ptr<storage, f32, read_write>) -> f32 {
    *p += 1.0;
    return *p;
}

@compute @workgroup_size(1)
fn cs_main(@builtin(local_invocation_index) vid: u32) {
    var arr: array<f32, 2> = array<f32, 2>(0.0, 0.0);
    var i: u32 = 0u;
    let p = &arr[i];
    i = 1u;
    *p = 2.0;

    var si: u32 = 0u;
    let sp = &out_buf[si];
    si = 2u;
    set_val(sp);

    set_val(&out_buf[next_idx()]);
    set_val(&out_holder.b);

    let got = bump_and_get(&out_buf[1u]);
    if ((vid == 0u) && (bump_and_get(&out_buf[3u]) > 0.0)) {
        out_holder.a = got + arr[0u] + arr[1u];
    }
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile storage ptr shader");
    for expected in [
        "const uint _ptr_idx_0 = (uint)(i);",
        "arr[_ptr_idx_0] = 2.0;",
        "const uint _ptr_idx_1 = (uint)(si);",
        "float _inout_2 = asfloat(out_buf.Load(((uint)(_ptr_idx_1) * 4u)));",
        "set_val(_inout_2);",
        "out_buf.Store(((uint)(_ptr_idx_1) * 4u), asuint(_inout_2));",
        "const uint _ptr_idx_3 = (uint)(next_idx());",
        "float _inout_4 = asfloat(out_buf.Load(((uint)(_ptr_idx_3) * 4u)));",
        "set_val(_inout_4);",
        "out_buf.Store(((uint)(_ptr_idx_3) * 4u), asuint(_inout_4));",
        "float _inout_5 = asfloat(out_holder.Load(4u));",
        "set_val(_inout_5);",
        "out_holder.Store(4u, asuint(_inout_5));",
        "float _inout_6 = asfloat(out_buf.Load(((uint)(1u) * 4u)));",
        "float _rune_ret_7 = bump_and_get(_inout_6);",
        "out_buf.Store(((uint)(1u) * 4u), asuint(_inout_6));",
        "const float got = _rune_ret_7;",
        "bool _rune_sc_8 = (vid == 0u); if (_rune_sc_8) { float _inout_9 = asfloat(out_buf.Load(((uint)(3u) * 4u))); float _rune_ret_10 = bump_and_get(_inout_9); out_buf.Store(((uint)(3u) * 4u), asuint(_inout_9)); _rune_sc_8 = (_rune_ret_10 > 0.0); }",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("arr[i] = 2.0;"), "HLSL:\n{}", hlsl.source);
    let cs_body = &hlsl.source[hlsl.source.find("void cs_main").expect("cs_main")..];
    assert_eq!(cs_body.matches("next_idx(").count(), 1, "HLSL:\n{cs_body}");
    verify_hlsl_with_fxc("storage_ptr_copy_in_out", &hlsl.source, &hlsl.entry_points);

    let bad_src = r#"
@group(0) @binding(0) var<storage, read_write> out_buf: array<f32>;
fn write_arr(p: ptr<storage, array<f32>, read_write>) { (*p)[0u] = 1.0; }
@compute @workgroup_size(1) fn cs_main() { write_arr(&out_buf); }
"#;
    let err = compile_to_hlsl(bad_src, &HlslOptions::default())
        .expect_err("reject unsized raw storage array inout");
    assert!(err.to_string().contains("raw storage place"), "unexpected error: {err}");
}

#[test]
fn duplicate_sampler_index_srv_registers_fall_back_without_collision() {
    let src = r#"
@group(0) @binding(0) var s0: sampler;
@group(1) @binding(0) var s1: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(tex, s0, uv) + textureSample(tex, s1, uv);
}
"#;
    let mut opts = HlslOptions::default();
    opts.sampler_index_buffers.insert(0, (0, 2));
    opts.sampler_index_buffers.insert(1, (0, 2));
    opts.resource_map.insert((0, 0), (0, 0));
    opts.resource_map.insert((1, 0), (0, 0));
    opts.resource_map.insert((0, 1), (0, 0));
    let hlsl = compile_to_hlsl(src, &opts).expect("compile duplicate sampler index SRVs");
    for expected in [
        "StructuredBuffer<uint> _SamplerIdx_0 : register(t2, space0);",
        "StructuredBuffer<uint> _SamplerIdx_1 : register(t1, space0);",
        "Texture2D<float4> tex : register(t0, space0);",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    assert_no_duplicate_registers(&hlsl.source);
    verify_hlsl_with_fxc("duplicate_sampler_index_srv", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn escaped_global_shadow_renames_colliding_param_and_local() {
    let src = r#"
@group(0) @binding(0) var sample: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> Buffer: f32;

fn use_escaped(_r_sample: sampler, _r_Buffer: f32, uv: vec2<f32>) -> vec4<f32> {
    return textureSample(tex, _r_sample, uv) + vec4<f32>(_r_Buffer + Buffer, 0.0, 0.0, 1.0);
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let _r_Buffer: f32 = 1.0;
    return use_escaped(sample, _r_Buffer, uv);
}
"#;
    let mut opts = HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    opts.sampler_index_buffers.insert(0, (0, 2));
    opts.resource_map.insert((0, 0), (0, 0));
    opts.resource_map.insert((0, 1), (0, 0));
    let hlsl = compile_to_hlsl(src, &opts).expect("compile escaped shadow");
    for expected in [
        "#define _r_sample _SamplerHeap[_SamplerIdx_0[0]]",
        "cbuffer _U__r_Buffer : register(b0, space0) { float _r_Buffer; };",
        "float4 use_escaped(SamplerState _rune_loc__r_sample_0, float _rune_loc__r_Buffer_1, float2 uv)",
        "tex.Sample(_rune_loc__r_sample_0, uv)",
        "(_rune_loc__r_Buffer_1 + _r_Buffer)",
        "const float _rune_loc__r_Buffer_0 = 1.0;",
        "return use_escaped(_r_sample, _rune_loc__r_Buffer_0, uv);",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("SamplerState _r_sample"), "HLSL:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("float _r_Buffer,"), "HLSL:\n{}", hlsl.source);
    assert_no_duplicate_registers(&hlsl.source);
    verify_hlsl_with_fxc("escaped_global_shadow", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn loop_continuing_captured_ptr_index_hoists_above_do_block_fxc() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_buf: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    var arr: array<f32, 2> = array<f32, 2>(0.0, 0.0);
    var i: u32 = 0u;
    loop {
        let p = &arr[i];
        i = 1u;
        continuing {
            *p = 2.0;
            break if true;
        }
    }
    var si: u32 = 0u;
    loop {
        let sp = &out_buf[si];
        si = 1u;
        continuing {
            *sp = arr[0u] + arr[1u];
            break if true;
        }
    }
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default())
        .expect("compile loop continuing captured ptr index");
    let cs_body = &hlsl.source[hlsl.source.find("void cs_main").expect("cs_main")..];
    for expected in [
        "uint _ptr_idx_0 = (uint)0;",
        "_ptr_idx_0 = (uint)(i);",
        "arr[_ptr_idx_0] = 2.0;",
        "uint _ptr_idx_1 = (uint)0;",
        "_ptr_idx_1 = (uint)(si);",
        "out_buf.Store(((uint)(_ptr_idx_1) * 4u), asuint((arr[0u] + arr[1u])));",
    ] {
        assert!(cs_body.contains(expected), "missing `{expected}` in:\n{cs_body}");
    }
    let decl0 = cs_body.find("uint _ptr_idx_0 = (uint)0;").expect("decl _ptr_idx_0");
    let do0 = cs_body.find("do {").expect("first do {");
    let assign0 = cs_body.find("_ptr_idx_0 = (uint)(i);").expect("assign _ptr_idx_0");
    let end0 = cs_body.find("} while (false);").expect("first } while (false);");
    let use0 = cs_body.find("arr[_ptr_idx_0] = 2.0;").expect("use _ptr_idx_0");
    assert!(decl0 < do0 && do0 < assign0 && assign0 < end0 && end0 < use0, "HLSL:\n{cs_body}");
    let rest = &cs_body[use0..];
    let decl1 = rest.find("uint _ptr_idx_1 = (uint)0;").expect("decl _ptr_idx_1");
    let do1 = rest.find("do {").expect("second do {");
    let assign1 = rest.find("_ptr_idx_1 = (uint)(si);").expect("assign _ptr_idx_1");
    let end1 = rest.find("} while (false);").expect("second } while (false);");
    let use1 = rest.find("out_buf.Store(((uint)(_ptr_idx_1) * 4u)").expect("use _ptr_idx_1");
    assert!(decl1 < do1 && do1 < assign1 && assign1 < end1 && end1 < use1, "HLSL:\n{cs_body}");
    assert!(!cs_body.contains("const uint _ptr_idx_"), "HLSL:\n{cs_body}");
    assert!(!cs_body.contains("arr[i] = 2.0;"), "HLSL:\n{cs_body}");
    verify_hlsl_with_fxc("loop_continuing_captured_ptr_index", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn storage_ptr_inout_rejects_atomic_pointees() {
    let cases = [
        (
            "atomic<u32>",
            r#"
@group(0) @binding(0) var<storage, read_write> buf: array<atomic<u32>>;
fn inc_u(p: ptr<storage, atomic<u32>, read_write>) { _ = atomicAdd(p, 1u); }
@compute @workgroup_size(1) fn cs_main() { inc_u(&buf[0u]); }
"#,
        ),
        (
            "atomic<i32> alias",
            r#"
@group(0) @binding(0) var<storage, read_write> buf: array<atomic<i32>>;
fn inc_i(p: ptr<storage, atomic<i32>, read_write>) { _ = atomicAdd(p, 1i); }
@compute @workgroup_size(1) fn cs_main() {
    var idx: u32 = 0u;
    let p = &buf[idx];
    inc_i(p);
}
"#,
        ),
        (
            "struct containing atomic array",
            r#"
struct Inner { counts: array<atomic<u32>, 2>, };
struct Outer { inner: Inner, };
@group(0) @binding(0) var<storage, read_write> buf: Outer;
fn touch(p: ptr<storage, Outer, read_write>) { _ = atomicLoad(&(*p).inner.counts[0u]); }
@compute @workgroup_size(1) fn cs_main() { touch(&buf); }
"#,
        ),
        (
            "array of atomics",
            r#"
@group(0) @binding(0) var<storage, read_write> buf: array<atomic<u32>, 2>;
fn touch_arr(p: ptr<storage, array<atomic<u32>, 2>, read_write>) { _ = atomicLoad(&(*p)[0u]); }
@compute @workgroup_size(1) fn cs_main() { touch_arr(&buf); }
"#,
        ),
    ];
    for (label, src) in cases {
        let Err(err) = compile_to_hlsl(src, &HlslOptions::default()) else {
            panic!("expected atomic rejection for {label}");
        };
        assert!(
            err.to_string().contains("HLSL inout pointer copy-in/copy-out does not support atomic pointees"),
            "{label}: unexpected error: {err}"
        );
    }

    let ok_src = r#"
struct Mixed { plain: f32, count: atomic<u32>, };
@group(0) @binding(0) var<storage, read_write> mixed: Mixed;
fn set_f(p: ptr<storage, f32, read_write>) { *p = 3.0; }
@compute @workgroup_size(1) fn cs_main() {
    set_f(&mixed.plain);
    let ap = &mixed.count;
    _ = atomicAdd(ap, 1u);
}
"#;
    let hlsl = compile_to_hlsl(ok_src, &HlslOptions::default())
        .expect("allow non-atomic sibling field inout and direct atomic let alias");
    verify_hlsl_with_fxc("storage_ptr_mixed_atomic_sibling", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn storage_ptr_inout_struct_dag_memoizes_atomic_and_mat_walks() {
    use std::fmt::Write as _;

    fn dag_shader(leaf_fields: &str, levels: usize) -> String {
        let mut src = format!("struct S0 {{ {leaf_fields} }};\n");
        for i in 1..=levels {
            let prev = i - 1;
            writeln!(src, "struct S{i} {{ a: S{prev}, b: S{prev}, }};").ok();
        }
        writeln!(src, "@group(0) @binding(0) var<storage, read_write> buf: S{levels};").ok();
        writeln!(src, "fn touch(p: ptr<storage, S{levels}, read_write>) {{}}").ok();
        writeln!(src, "@compute @workgroup_size(1) fn cs_main() {{ touch(&buf); touch(&buf); }}").ok();
        src
    }

    // 28-level binary struct DAG (2^28 * 8 B = 2 GiB < u32::MAX, depth 28 <= 64).
    let plain = compile_to_hlsl(&dag_shader("a: u32, b: u32,", 28), &HlslOptions::default())
        .expect("compile non-atomic struct DAG inout call");
    assert!(plain.source.contains("_rune_load_rw_S28(buf, 0u)"), "HLSL:\n{}", plain.source);
    assert!(plain.source.contains("_rune_store_S28(buf, 0u, _inout_0)"), "HLSL:\n{}", plain.source);

    // Same DAG with a leaf atomic must still be rejected without exponential traversal.
    let err = compile_to_hlsl(&dag_shader("a: u32, b: atomic<u32>,", 28), &HlslOptions::default())
        .expect_err("reject atomic leaf in struct DAG inout call");
    assert!(
        err.to_string().contains("HLSL inout pointer copy-in/copy-out does not support atomic pointees"),
        "unexpected error: {err}"
    );

    // 27-level binary struct DAG with a leaf mat2x2 (2^27 * 16 B = 2 GiB < u32::MAX) must still
    // emit the raw-storage matrix store helper without exponential traversal.
    let mat = compile_to_hlsl(&dag_shader("m: mat2x2<f32>,", 27), &HlslOptions::default())
        .expect("compile mat2x2 struct DAG inout call");
    assert!(mat.source.contains("void _rune_store_mat2x2("), "HLSL:\n{}", mat.source);
}
