//! Unit tests for scalar-pointer lowering of `workgroup` and `storage` vector component stores.

#![forbid(unsafe_code)]

use crate::tests::verify_msl_with_xcrun;
use crate::{MslOptions, compile_to_msl};

#[test]
fn workgroup_and_storage_vec4_component_stores_use_scalar_pointers() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_f: array<f32>;
@group(0) @binding(1) var<storage, read_write> out_v: array<vec4<f32>>;
var<workgroup> v: array<vec4<f32>, 16>;

@compute @workgroup_size(64)
fn race(@builtin(local_invocation_index) t: u32, @builtin(workgroup_id) wid: vec3<u32>) {
    let g = wid.x * 64u + t;
    v[t / 4u][t % 4u] = f32(g);
    if (t % 4u == 1u) {
        v[t / 4u].y = 1.0;
    }
    if (t % 4u == 2u) {
        v[t / 4u].z = 2.0;
    }
    out_v[g / 4u][g % 4u] = f32(g);
    if (g % 4u == 0u) {
        out_v[g / 4u].r = 3.0;
    }
    if (g % 4u == 1u) {
        out_v[g / 4u].g = 4.0;
    }
    if (g % 4u == 2u) {
        out_v[g / 4u].b = 5.0;
    }
    if (g % 4u == 3u) {
        out_v[g / 4u].a = 6.0;
    }
    workgroupBarrier();
    out_f[g] = v[t / 4u][t % 4u];
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #10046 repro to MSL");
    for expected in [
        "((threadgroup float*)&(v[(t / 4u)]))[(t % 4u)] = float(g);",
        "((threadgroup float*)&(v[(t / 4u)]))[1] = 1.0f;",
        "((threadgroup float*)&(v[(t / 4u)]))[2] = 2.0f;",
        "((device float*)&(out_v[(g / 4u)]))[(g % 4u)] = float(g);",
        "((device float*)&(out_v[(g / 4u)]))[0] = 3.0f;",
        "((device float*)&(out_v[(g / 4u)]))[1] = 4.0f;",
        "((device float*)&(out_v[(g / 4u)]))[2] = 5.0f;",
        "((device float*)&(out_v[(g / 4u)]))[3] = 6.0f;",
        "out_f[g] = v[(t / 4u)][(t % 4u)];",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
    for forbidden in [
        "v[(t / 4u)][(t % 4u)] =",
        "v[(t / 4u)].y =",
        "v[(t / 4u)].z =",
        "out_v[(g / 4u)][(g % 4u)] =",
        "out_v[(g / 4u)].r =",
    ] {
        assert!(
            !out.source.contains(forbidden),
            "unexpected `{forbidden}` in MSL:\n{}",
            out.source
        );
    }
    verify_msl_with_xcrun("issue_10046_vec4_stores", &out.source);
}

#[test]
fn packed_vec3_scalars_matrices_and_compound_ops_use_scalar_pointers() {
    let src = r#"
enable f16;

struct PackedBuf {
    v3: vec3<f32>,
    pad0: f32,
    h3: vec3<f16>,
    pad1: f16,
    i3: vec3<i32>,
    pad2: i32,
    u3: vec3<u32>,
    pad3: u32,
    v2: vec2<f32>,
    pad4: vec2<f32>,
    m43: mat4x3<f32>,
    scalar: f32,
}

@group(0) @binding(0) var<storage, read_write> s: PackedBuf;
@group(0) @binding(1) var<storage, read_write> v3_arr: array<vec3<f32>>;
var<workgroup> wg_v3: array<vec3<f32>, 4>;
var<workgroup> wg_h3: vec3<f16>;
var<workgroup> wg_b: vec4<bool>;
var<workgroup> wg_m: mat4x4<f32>;
var<private> cursor: u32 = 0u;

fn next_idx() -> u32 {
    let cur = cursor % 2u;
    cursor = cursor + 1u;
    return cur;
}

@compute @workgroup_size(1)
fn main_ops(@builtin(local_invocation_index) t: u32) {
    let c2 = t % 2u;
    let c3 = t % 3u;
    let c4 = t % 4u;
    s.v3.y = 1.0;
    s.v3[c3] = 2.0;
    s.h3.z = 1.5h;
    s.i3[c3] = 3i;
    s.i3.x--;
    s.u3.x++;
    s.u3[c3]--;
    s.u3.z <<= 1u;
    s.v2.x += 4.0;
    s.v2.y %= 2.0;
    s.v2[next_idx()] %= 1.5;
    s.m43[c4][c3] = 5.0;
    s.m43[0u] = vec3<f32>(1.0);
    s.scalar = 6.0;
    v3_arr[0u].z = 7.0;
    v3_arr[0u] = vec3<f32>(2.0);
    wg_v3[0u][c3] = 8.0;
    wg_h3.x = 2.5h;
    wg_b[c4] = true;
    wg_m[c4].w = 9.0;
    for (var i = 0u; i < 1u; s.u3.y++) {
        i = 1u;
    }
    for (var j = 0u; j < 1u; s.v2.x += 1.0) {
        j = 1u;
    }
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #10046 types to MSL");
    for expected in [
        "packed_float3 v3;",
        "packed_half3 h3;",
        "((device float*)&(s.v3))[1] = 1.0f;",
        "((device float*)&(s.v3))[c3] = 2.0f;",
        "((device half*)&(s.h3))[2] = 1.5h;",
        "((device int*)&(s.i3))[c3] = 3;",
        "((device int*)&(s.i3))[0]--;",
        "((device uint*)&(s.u3))[0]++;",
        "((device uint*)&(s.u3))[c3]--;",
        "((device uint*)&(s.u3))[2] <<= 1u;",
        "((device float*)&(s.v2))[0] += 4.0f;",
        "((device float*)&(s.v2))[1] = metal::fmod(((device float*)&(s.v2))[1], 2.0f);",
        "_rune_fmod_assign(((device float*)&(s.v2))[next_idx(cursor)], 1.5f);",
        "((device float*)&(s.m43[c4]))[c3] = 5.0f;",
        "s.m43[0u] = float3(1.0f);",
        "s.scalar = 6.0f;",
        "((device float*)&(v3_arr[0u]))[2] = 7.0f;",
        "v3_arr[0u] = float3(2.0f);",
        "((threadgroup float*)&(wg_v3[0u]))[c3] = 8.0f;",
        "((threadgroup half*)&(wg_h3))[0] = 2.5h;",
        "((threadgroup bool*)&(wg_b))[c4] = true;",
        "((threadgroup float*)&(wg_m[c4]))[3] = 9.0f;",
        "; ((device uint*)&(s.u3))[1]++) {",
        "; ((device float*)&(s.v2))[0] += 1.0f) {",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
    assert_eq!(
        out.source.matches("next_idx(").count(),
        2,
        "MSL:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_10046_types_and_ops", &out.source);
}

#[test]
fn pointer_params_aliases_helpers_and_thread_vectors() {
    let src = r#"
struct Holder {
    v3: vec3<f32>,
    pad: f32,
}

@group(0) @binding(0) var<storage, read_write> out_v: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> holder: Holder;
var<workgroup> wg_v: array<vec4<f32>, 16>;
var<workgroup> float: vec4<f32>;
var<private> priv_v: vec4<f32> = vec4<f32>(0.0);

fn write_ptrs(
    sp: ptr<storage, vec4<f32>, read_write>,
    wp: ptr<workgroup, vec4<f32>>,
    sarr: ptr<storage, array<vec4<f32>>, read_write>,
    warr: ptr<workgroup, array<vec4<f32>, 16>>,
    hp: ptr<storage, Holder, read_write>,
    c: u32,
) {
    sp.y = 1.0;
    (*sp).z = 2.0;
    sp[c] = 3.0;
    wp.x = 4.0;
    (*wp)[c] = 5.0;
    sarr[0u][c] = 6.0;
    warr[0u].w = 7.0;
    hp.v3.y = 8.0;
}

fn write_forwarded_wg(c: u32) {
    wg_v[0u][c] = 10.0;
    float.y = 11.0;
}

fn shadow_wg(c: u32) -> f32 {
    var wg_v = vec4<f32>(0.0);
    wg_v.y = 12.0;
    wg_v[c] = 13.0;
    return wg_v.x + wg_v.y;
}

@compute @workgroup_size(1)
fn main_ptrs(@builtin(local_invocation_index) t: u32) {
    let c = t % 4u;
    write_ptrs(&out_v[0u], &wg_v[0u], &out_v, &wg_v, &holder, c);
    let lp_s = &out_v[1u];
    lp_s.r = 9.0;
    let lp_w: ptr<workgroup, vec4<f32>> = &wg_v[1u];
    lp_w[c] = 14.0;
    write_forwarded_wg(c);
    var local_v = vec4<f32>(0.0);
    local_v.y = 15.0;
    local_v[c] = 16.0;
    let fp = &local_v;
    fp.z = 17.0;
    priv_v.x = 18.0;
    priv_v[c] = 19.0;
    out_v[2u] = vec4<f32>(shadow_wg(c) + local_v.x + priv_v.y);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #10046 ptrs to MSL");
    for expected in [
        "((device float*)(sp))[1] = 1.0f;",
        "((device float*)&((*sp)))[2] = 2.0f;",
        "((device float*)(sp))[c] = 3.0f;",
        "((threadgroup float*)(wp))[0] = 4.0f;",
        "((threadgroup float*)&((*wp)))[c] = 5.0f;",
        "((device float*)&(sarr[0u]))[c] = 6.0f;",
        "((threadgroup float*)&((*warr)[0u]))[3] = 7.0f;",
        "((device float*)&((*hp).v3))[1] = 8.0f;",
        "((device float*)(lp_s))[0] = 9.0f;",
        "((threadgroup float*)(lp_w))[c] = 14.0f;",
        "((threadgroup float*)&(wg_v[0u]))[c] = 10.0f;",
        "((threadgroup float*)&(_r_float))[1] = 11.0f;",
        "wg_v.y = 12.0f;",
        "wg_v[c] = 13.0f;",
        "local_v.y = 15.0f;",
        "local_v[c] = 16.0f;",
        "(*fp).z = 17.0f;",
        "priv_v.x = 18.0f;",
        "priv_v[c] = 19.0f;",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
    assert!(
        !out.source.contains("(thread float*)"),
        "must leave thread vectors alone:\n{}",
        out.source
    );
    assert!(
        !out.source.contains("&(sp)"),
        "must not take address of vector pointer:\n{}",
        out.source
    );
    assert!(
        !out.source.contains("&(wp)"),
        "must not take address of vector pointer:\n{}",
        out.source
    );
    assert!(
        !out.source.contains("&(lp_s)"),
        "must not take address of pointer alias:\n{}",
        out.source
    );
    assert!(
        !out.source.contains("&(lp_w)"),
        "must not take address of pointer alias:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_10046_ptrs_and_thread", &out.source);
}

#[test]
fn direct_addr_of_vector_component_stores_use_scalar_pointers() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_vec: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out_v: array<vec4<f32>>;
var<workgroup> wg_vec: vec4<f32>;
var<workgroup> wg_v: array<vec4<f32>, 16>;
var<private> priv_vec: vec4<f32> = vec4<f32>(0.0);

fn write_readdr(
    sp: ptr<storage, vec4<f32>, read_write>,
    wp: ptr<workgroup, vec4<f32>>,
    j: u32,
) {
    (&*sp).y = 5.0;
    (&*wp)[j] = 6.0;
}

@compute @workgroup_size(1)
fn main_addr_of(@builtin(local_invocation_index) t: u32) {
    let i = t / 4u;
    let j = t % 4u;
    let x = f32(t);
    (&out_vec).x = 1.0;
    (&out_v[i])[j] = x;
    (&out_v[i]).z = 2.0;
    (&wg_vec).x = 3.0;
    (&wg_vec).y += 1.0;
    (&wg_v[i])[j] = x;
    (&wg_v[i]).w = 4.0;
    write_readdr(&out_v[1u], &wg_v[1u], j);
    var local_vec = vec4<f32>(0.0);
    (&local_vec).x = 7.0;
    (&local_vec)[j] = 8.0;
    (&priv_vec).y = 9.0;
    out_vec.w = local_vec.x + priv_vec.y;
}
"#;
    let out =
        compile_to_msl(src, &MslOptions::default()).expect("compile #10046 direct addr-of to MSL");
    for expected in [
        "((device float*)(&out_vec))[0] = 1.0f;",
        "((device float*)(&out_v[i]))[j] = x;",
        "((device float*)(&out_v[i]))[2] = 2.0f;",
        "((threadgroup float*)(&wg_vec))[0] = 3.0f;",
        "((threadgroup float*)(&wg_vec))[1] += 1.0f;",
        "((threadgroup float*)(&wg_v[i]))[j] = x;",
        "((threadgroup float*)(&wg_v[i]))[3] = 4.0f;",
        "((device float*)(&(*sp)))[1] = 5.0f;",
        "((threadgroup float*)(&(*wp)))[j] = 6.0f;",
        "(*(&local_vec)).x = 7.0f;",
        "(*(&local_vec))[j] = 8.0f;",
        "(*(&priv_vec)).y = 9.0f;",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
    for forbidden in [
        "(*(&out_vec)).x =",
        "(*(&out_v[i]))[j] =",
        "(*(&out_v[i])).z =",
        "(*(&wg_vec)).x =",
        "(*(&wg_vec)).y +=",
        "(*(&wg_v[i]))[j] =",
        "(*(&wg_v[i])).w =",
        "(*(&(*sp))).y =",
        "(*(&(*wp)))[j] =",
        "&(&",
        "&((&",
        "(thread float*)",
    ] {
        assert!(
            !out.source.contains(forbidden),
            "unexpected `{forbidden}` in MSL:\n{}",
            out.source
        );
    }
    verify_msl_with_xcrun("issue_10046_direct_addr_of", &out.source);
}
