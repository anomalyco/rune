//! Regression tests for WGSL -> MSL Batch 2:
//! pointer params, aliases, and composite access (#8510), `radians()` / `degrees()` (#8512),
//! bare fragment `@builtin(sample_mask)` returns (#8513), float `%` / `%=` via `metal::fmod`
//! (#8514), param-vs-global disambiguation (#8515), comprehensive MSL/C++ identifier escaping
//! (#8517), and multi-entry-point modules reusing `@group/@binding` (#8518).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};

use super::ptr_ident::{
    MSL_RESERVED_COUNT, is_msl_reserved_ident, msl_fn_name, msl_ident, msl_reserved_ident,
};
use crate::tests::verify_msl_with_xcrun;
use crate::{MslBindTarget, MslOptions, WgslStage, compile_to_msl};

fn fn_signature<'a>(msl: &'a str, marker: &str) -> &'a str {
    let start = msl.find(marker).unwrap_or_else(|| panic!("missing `{marker}` in MSL:\n{msl}"));
    let rest = &msl[start..];
    let end = rest.find(") {").unwrap_or_else(|| panic!("unterminated `{marker}` in MSL:\n{msl}"));
    &rest[..end + 1]
}

fn assert_unique_attr_slots(sig: &str, kind: &str) -> Vec<u8> {
    let needle = format!("[[{kind}(");
    let mut slots = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = sig;
    while let Some(idx) = rest.find(&needle) {
        let after = &rest[idx + needle.len()..];
        let end = after.find(")]]").unwrap_or_else(|| panic!("unterminated {needle} in:\n{sig}"));
        let slot: u8 = after[..end].parse().unwrap_or_else(|e| panic!("bad slot in {sig}: {e}"));
        assert!(seen.insert(slot), "duplicate [[{kind}({slot})]] in signature:\n{sig}");
        slots.push(slot);
        rest = &after[end + 3..];
    }
    slots
}

#[test]
fn issue_8510_pointer_params_aliases_and_composite_access() {
    let src = r#"
struct Pair {
    a: f32,
    b: f32,
}
struct Shared {
    mats: array<mat3x2<f32>, 2>,
    tail: f32,
}
struct Buf {
    count: u32,
    tail: array<f32>,
}

alias FnPairPtr = ptr<function, Pair>;
alias UniformSharedPtr = ptr<uniform, Shared>;
alias RoF32Ptr = ptr<storage, f32>;
alias RwArrPtr = ptr<storage, array<f32>, read_write>;

@group(0) @binding(0) var<uniform> u_shared: Shared;
@group(0) @binding(1) var<storage, read> s_shared: Shared;
@group(0) @binding(2) var<uniform> u_mats: array<mat3x2<f32>, 2>;
@group(0) @binding(3) var<storage, read> ro_val: f32;
@group(0) @binding(4) var<storage, read> ro_arr: array<f32>;
@group(0) @binding(5) var<storage, read_write> rw_arr: array<f32>;
@group(0) @binding(6) var<storage, read> ro_buf: Buf;
@group(0) @binding(7) var<storage, read_write> counter: atomic<u32>;

var<private> priv_v: f32 = 1.0;
var<workgroup> wg_v: u32;

fn fill_pair(p: FnPairPtr, x: f32) {
    p.a = x;
    (*p).b = x + 1.0;
}

fn bump_priv(p: ptr<private, f32>) {
    *p = *p + 2.0;
}

fn bump_wg(p: ptr<workgroup, u32>) {
    *p = *p + 1u;
}

fn bump_fixed(a: ptr<function, array<f32, 4>>) -> f32 {
    a[0u] = a[1u] + 3.0;
    return (*a)[0u];
}

fn read_shared(p: UniformSharedPtr) -> f32 {
    let m = p.mats[1u] * vec3<f32>(1.0, 0.0, 0.0);
    return m.x + p.tail;
}

fn read_u_mats(p: ptr<uniform, array<mat3x2<f32>, 2>>) -> f32 {
    let m = p[0u] * vec3<f32>(0.0, 1.0, 0.0);
    return m.y;
}

fn read_ro(p: RoF32Ptr) -> f32 {
    return *p;
}

fn read_rta(p: ptr<storage, array<f32>, read>) -> f32 {
    return p[0u] + (*p)[1u];
}

fn write_rta(p: RwArrPtr, v: f32) {
    p[0u] = v;
    (*p)[1u] = v * 2.0;
}

fn inc_atomic(p: ptr<storage, atomic<u32>, read_write>) -> u32 {
    return atomicAdd(p, 1u);
}

@compute @workgroup_size(1)
fn cs_ptr() {
    var local_pair: Pair = Pair(0.0, 0.0);
    let lp: ptr<function, Pair> = &local_pair;
    lp.a = 4.0;
    fill_pair(&local_pair, 2.0);
    var local_arr: array<f32, 4> = array<f32, 4>(0.0, 5.0, 0.0, 0.0);
    let la = &local_arr;
    let fa = bump_fixed(la);
    bump_priv(&priv_v);
    bump_wg(&wg_v);
    let us = read_shared(&u_shared);
    let um = read_u_mats(&u_mats);
    let up = &u_shared;
    let up_m = (up.mats[0u] * vec3<f32>(1.0, 0.0, 0.0)).x;
    let rv = read_ro(&ro_val);
    let ra = read_rta(&ro_arr);
    let rt = read_rta(&ro_buf.tail);
    let rta_alias = &rw_arr;
    let prev = rta_alias[0u];
    let c = inc_atomic(&counter);
    let total = local_pair.a + local_pair.b + fa + priv_v + f32(wg_v + c) + us + um + up_m
        + rv + ra + rt + prev + s_shared.tail;
    write_rta(&rw_arr, total);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8510 ptr MSL");
    for expected in [
        "void fill_pair(thread Pair* p, float x",
        "(*p).a = x;",
        "void bump_priv(thread float* p",
        "void bump_wg(threadgroup uint* p",
        "float bump_fixed(thread metal::array<float, 4>* a",
        "(*a)[0u] = ((*a)[1u] + 3.0f);",
        "float read_shared(constant _rune_u_Shared* p",
        "(*p).mats[1u].v",
        "float read_u_mats(constant metal::array<_rune_uarr_mat3x2f, 2>* p",
        "(*p)[0u].v",
        "float read_ro(const device float* p",
        "float read_rta(const device float* p",
        "return (p[0u] + p[1u]);",
        "void write_rta(device float* p, float v",
        "p[0u] = v;",
        "p[1u] = (v * 2.0f);",
        "uint inc_atomic(device atomic_uint* p",
        "thread Pair* const lp = (&local_pair);",
        "(*lp).a = 4.0f;",
        "read_rta(ro_arr)",
        "read_rta(ro_buf.tail)",
        "const auto rta_alias = rw_arr;",
        "write_rta(rw_arr, total)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert!(!out.source.contains("(&ro_arr)"), "must not take address of RTA pointer:\n{}", out.source);
    assert!(!out.source.contains("(&rw_arr)"), "must not take address of RTA pointer:\n{}", out.source);
    assert!(!out.source.contains("(*p)[1u]"), "must not deref RTA pointer before indexing:\n{}", out.source);
    assert!(!out.source.contains("const thread Pair*"), "const must qualify pointer, not pointee:\n{}", out.source);
    verify_msl_with_xcrun("issue_8510_ptrs", &out.source);
}

#[test]
fn issue_8512_radians_and_degrees_f32_and_f16() {
    let src = r#"
enable f16;

@group(0) @binding(0) var<storage, read_write> out: array<f32>;

@compute @workgroup_size(1)
fn cs_angles() {
    let r32 = radians(180.0);
    let d32 = degrees(vec2<f32>(1.0, 2.0));
    let a16: f16 = 90.0h;
    let r16 = radians(a16);
    let d16 = degrees(vec2<f16>(0.5h, 1.0h));
    out[0u] = r32 + d32.x + f32(r16) + f32(d16.y);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8512 MSL");
    for expected in [
        "(180.0f * 0.017453292519943295f)",
        "(float2(1.0f, 2.0f) * 57.29577951308232f)",
        "(a16 * 0.017453292h)",
        "(half2(0.5h, 1.0h) * 57.29578h)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_8512_radians_degrees", &out.source);
}

#[test]
fn issue_8513_bare_fragment_sample_mask_return() {
    let src = r#"
@fragment fn fs_mask(@builtin(sample_mask) in_mask: u32) -> @builtin(sample_mask) u32 {
    return in_mask & 1u;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8513 MSL");
    assert!(
        out.source.contains("struct _RuneFsOut_fs_mask { uint _mask [[sample_mask]]; };"),
        "MSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("fragment _RuneFsOut_fs_mask fs_mask(uint in_mask [[sample_mask]])"),
        "MSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("return _RuneFsOut_fs_mask { (in_mask & 1u) };"),
        "MSL:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_8513_bare_sample_mask", &out.source);
}

#[test]
fn issue_8514_float_mod_and_mod_assign_via_fmod() {
    let src = r#"
enable f16;

@group(0) @binding(0) var<storage, read_write> buf: array<f32>;
@group(0) @binding(1) var<storage, read_write> vbuf: array<vec2<f32>>;
var<private> cursor: u32 = 0u;

fn next_idx() -> u32 {
    let cur = cursor;
    cursor = cursor + 1u;
    return cur;
}

@compute @workgroup_size(1)
fn cs_mod() {
    var sf: f32 = 5.5;
    var vf: vec3<f32> = vec3<f32>(5.5, 4.2, 3.1);
    var sh: f16 = 3.5h;
    var vh: vec2<f16> = vec2<f16>(3.5h, 2.5h);
    var si: i32 = 7;
    var su: u32 = 9u;
    let m0 = sf % 2.0;
    let m1 = vf % 2.0;
    let m2 = 9.0 % vf;
    let m3 = vh % 1.5h;
    let mi = si % 3;
    let mu = su % 4u;
    sf %= 2.0;
    vf %= 2.0;
    sh %= 1.5h;
    vh %= 1.5h;
    si %= 3;
    buf[next_idx()] %= 2.0;
    vbuf[next_idx()] %= 1.5;
    buf[0u] = m0 + m1.x + m2.y + f32(m3.x + sh + vh.y) + f32(mi) + f32(mu) + sf + vf.z;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8514 MSL");
    for expected in [
        "metal::fmod(sf, 2.0f)",
        "metal::fmod(vf, float3(2.0f))",
        "metal::fmod(float3(9.0f), vf)",
        "metal::fmod(vh, half2(1.5h))",
        "(si % 3)",
        "(su % 4u)",
        "sf = metal::fmod(sf, 2.0f);",
        "vf = metal::fmod(vf, float3(2.0f));",
        "sh = metal::fmod(sh, 1.5h);",
        "vh = metal::fmod(vh, half2(1.5h));",
        "si %= 3;",
        "template<typename L, typename R> inline void _rune_fmod_assign(device L& a, R b) { a = metal::fmod(a, L(b)); }",
        "template<typename L, typename R> inline void _rune_fmod_assign(thread L& a, R b) { a = metal::fmod(a, L(b)); }",
        "template<typename L, typename R> inline void _rune_fmod_assign(threadgroup L& a, R b) { a = metal::fmod(a, L(b)); }",
        "_rune_fmod_assign(buf[next_idx(",
        "_rune_fmod_assign(vbuf[next_idx(",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert_eq!(out.source.matches("next_idx(").count(), 3, "MSL:\n{}", out.source);
    verify_msl_with_xcrun("issue_8514_fmod", &out.source);
}

#[test]
fn issue_8515_param_vs_global_disambiguation_and_forwarding() {
    let src = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<uniform> tint: vec4<f32>;
@group(0) @binding(2) var ext: texture_external;

fn read_u() -> vec4<f32> {
    return u + tint;
}

fn relay(u: f32) -> vec4<f32> {
    return read_u() + vec4<f32>(u, 0.0, 0.0, 1.0);
}

@fragment fn fs_main(@location(0) u: f32, @location(1) tint: f32) -> @location(0) vec4<f32> {
    let dims = textureDimensions(ext);
    return relay(u) + vec4<f32>(tint, f32(dims.x), 0.0, 0.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8515 MSL");
    let relay_sig = fn_signature(&out.source, "float4 relay(");
    assert!(relay_sig.contains("float u"), "relay sig:\n{relay_sig}");
    assert!(relay_sig.contains("constant float4& _rune_glob_u_0"), "relay sig:\n{relay_sig}");
    assert!(relay_sig.contains("constant float4& tint"), "relay sig:\n{relay_sig}");
    assert!(!relay_sig.contains("ext"), "relay must not take unused ext:\n{relay_sig}");
    assert!(
        out.source.contains("read_u(_rune_glob_u_0, tint)"),
        "relay must forward renamed global u:\n{}",
        out.source
    );
    let fs_sig = fn_signature(&out.source, "fragment float4 fs_main(");
    assert!(fs_sig.contains("constant float4& _rune_glob_u_0 [[buffer(0)]]"), "fs sig:\n{fs_sig}");
    assert!(
        fs_sig.contains("constant float4& _rune_glob_tint_0 [[buffer(1)]]"),
        "fs sig:\n{fs_sig}"
    );
    assert!(
        out.source.contains("relay(u, _rune_glob_u_0, _rune_glob_tint_0)"),
        "fs_main must forward renamed globals:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_8515_param_global_shadow", &out.source);
}

#[test]
fn issue_8517_reserved_table_is_sorted_and_identifiers_escape() {
    let idents: Vec<&str> = (0..MSL_RESERVED_COUNT).map(msl_reserved_ident).collect();
    assert!(idents.windows(2).all(|w| w[0] < w[1]), "reserved table must stay strictly sorted");
    assert!(idents.iter().copied().all(is_msl_reserved_ident));
    assert!(["", "CHAR_BIS", "if_", "xor_er"].into_iter().all(|s| !is_msl_reserved_ident(s)));
    assert_eq!((idents.len(), idents[0], idents[369]), (370, "CHAR_BIT", "xor_eq"));
    assert_eq!(idents.iter().copied().map(str::len).sum::<usize>(), 3_235);
    for kw in [
        "and", "as_type", "assert", "atomic_uint", "auto", "bfloat", "class", "constant",
        "delete", "device", "double", "FLT_MAX", "float4", "float4x4", "fragment", "friend",
        "goto", "half", "INFINITY", "kernel", "M_PI", "metal", "NAN", "namespace", "new",
        "noexcept", "not", "nullptr", "operator", "or", "packed_float3", "private", "protected",
        "public", "sampler", "size_t", "static", "template", "texture2d", "this", "thread",
        "threadgroup", "UINT_MAX", "union", "using", "vertex", "virtual", "volatile", "xor",
    ] {
        assert_eq!(msl_ident(kw), format!("_r_{kw}"), "expected {kw} to escape");
    }
    assert_eq!(msl_fn_name("main", true), "main_");
    assert_eq!(msl_fn_name("main", false), "main_");
    assert_eq!(msl_fn_name("kernel", false), "_r_kernel");

    let src = r#"
const constant: f32 = 1.5;
override threadgroup: u32 = 2u;

struct device {
    vertex: f32,
    kernel: u32,
}

alias DevAlias = device;

@group(0) @binding(0) var<uniform> thread: device;
@group(0) @binding(1) var<storage, read_write> metal: array<f32>;

fn stitchable(double: f32) -> f32 {
    let kernel = 1i;
    let _r_kernel = 2i;
    let INFINITY = 3.0;
    let float4 = 4.0;
    return double + constant + f32(threadgroup + u32(kernel + _r_kernel)) + INFINITY + float4;
}

@compute @workgroup_size(1)
fn main() {
    let a = device(1.0, 2u);
    let b = DevAlias(3.0, 4u);
    let rsqrt = 4.0;
    metal[0u] = stitchable(thread.vertex + a.vertex + b.vertex) + inverseSqrt(rsqrt);
}
"#;
    let opts = MslOptions {
        overrides: BTreeMap::from([("threadgroup".to_owned(), 7.0)]),
        ..Default::default()
    };
    let out = compile_to_msl(src, &opts).expect("compile #8517 MSL");
    assert_eq!(out.entry_points, vec![("main_".to_owned(), WgslStage::Compute, [1, 1, 1])]);
    for expected in [
        "constant float _r_constant = 1.5f;",
        "constant uint _r_threadgroup = 7u;",
        "struct _r_device {",
        "float _r_vertex;",
        "uint _r_kernel;",
        "constant _r_device& _r_thread",
        "device float* _r_metal",
        "float _r_stitchable(float _r_double",
        "const auto _r_kernel = 1;",
        "const auto _rune_loc__r_kernel_0 = 2;",
        "const auto _r_INFINITY = 3.0f;",
        "const auto _r_float4 = 4.0f;",
        "kernel void main_(",
        "_r_device{1.0f, 2u}",
        "_r_device{3.0f, 4u}",
        "const auto _r_rsqrt = 4.0f;",
        "rsqrt(_r_rsqrt)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_8517_keywords", &out.source);
}

#[test]
fn issue_8518_multi_entry_point_shared_group_binding_scopes_cleanly() {
    let src = r#"
@group(0) @binding(0) var<storage, read> buf_a: array<u32>;
@group(0) @binding(0) var<storage, read> buf_b: array<u32>;
@group(0) @binding(1) var<uniform> shared_u: vec4<f32>;
@group(0) @binding(2) var<storage, read_write> out_buf: array<u32>;

var<private> priv_a: u32 = 1u;
var<private> priv_b: u32 = 2u;

fn helper_a() -> u32 {
    priv_a = priv_a + 1u;
    return buf_a[0u] + arrayLength(&buf_a) + priv_a;
}

fn helper_b() -> u32 {
    priv_b = priv_b + 1u;
    return buf_b[0u] + priv_b;
}

fn helper_shared() -> u32 {
    return u32(shared_u.x);
}

@compute @workgroup_size(1)
fn cs_a() {
    out_buf[0u] = helper_a() + helper_shared();
}

@compute @workgroup_size(1)
fn cs_b() {
    out_buf[0u] = helper_b() + helper_shared();
}
"#;
    let opts = MslOptions {
        binding_map: BTreeMap::from([(
            (0, 0),
            MslBindTarget { buffer: Some(0), ..Default::default() },
        )]),
        ..Default::default()
    };
    let out = compile_to_msl(src, &opts).expect("compile #8518 MSL");
    let sig_a = fn_signature(&out.source, "kernel void cs_a(");
    let sig_b = fn_signature(&out.source, "kernel void cs_b(");
    assert!(sig_a.contains("buf_a [[buffer(0)]]"), "cs_a sig:\n{sig_a}");
    assert!(!sig_a.contains("buf_b"), "cs_a leaked buf_b:\n{sig_a}");
    assert!(sig_b.contains("buf_b [[buffer(0)]]"), "cs_b sig:\n{sig_b}");
    assert!(!sig_b.contains("buf_a"), "cs_b leaked buf_a:\n{sig_b}");
    assert_unique_attr_slots(sig_a, "buffer");
    assert_unique_attr_slots(sig_b, "buffer");

    let ha_sig = fn_signature(&out.source, "uint helper_a(");
    assert!(ha_sig.contains("buf_a") && ha_sig.contains("priv_a"), "helper_a:\n{ha_sig}");
    assert!(ha_sig.contains("_buffer_sizes"), "helper_a needs sizes:\n{ha_sig}");
    assert!(!ha_sig.contains("buf_b") && !ha_sig.contains("priv_b"), "helper_a:\n{ha_sig}");

    let hb_sig = fn_signature(&out.source, "uint helper_b(");
    assert!(hb_sig.contains("buf_b") && hb_sig.contains("priv_b"), "helper_b:\n{hb_sig}");
    assert!(!hb_sig.contains("buf_a") && !hb_sig.contains("priv_a"), "helper_b:\n{hb_sig}");
    assert!(!hb_sig.contains("_buffer_sizes"), "helper_b must not take sizes:\n{hb_sig}");

    let hs_sig = fn_signature(&out.source, "uint helper_shared(");
    assert_eq!(hs_sig, "uint helper_shared(constant float4& shared_u)");
    assert!(out.source.contains("helper_a(buf_a, priv_a, _buffer_sizes)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("helper_b(buf_b, priv_b)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("helper_shared(shared_u)"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("issue_8518_shared_bindings", &out.source);
}

#[test]
fn issue_8510_fixed_size_storage_array_pointers_match_global_element_ptr() {
    let src = r#"
struct WithArr {
    arr: array<f32, 4>,
}
@group(0) @binding(0) var<storage, read_write> fixed_g: array<f32, 4>;
@group(0) @binding(1) var<storage, read> fixed_ro: array<f32, 4>;
@group(0) @binding(2) var<storage, read_write> holder: WithArr;
@group(0) @binding(3) var<storage, read> ro_holder: WithArr;
@group(0) @binding(4) var<storage, read_write> out: array<f32>;

fn write_fixed(p: ptr<storage, array<f32, 4>, read_write>, v: f32) {
    p[0u] = v;
    (*p)[1u] = v + 1.0;
}

fn read_fixed(p: ptr<storage, array<f32, 4>, read>) -> f32 {
    return p[0u] + (*p)[1u];
}

@compute @workgroup_size(1)
fn cs_fixed() {
    write_fixed(&fixed_g, 2.0);
    write_fixed(&holder.arr, 3.0);
    let local_p: ptr<storage, array<f32, 4>, read_write> = &holder.arr;
    local_p[2u] = 4.0;
    let g_p = &fixed_ro;
    out[0u] = read_fixed(&fixed_ro) + read_fixed(&ro_holder.arr) + g_p[0u] + local_p[2u];
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile fixed storage array ptr");
    for expected in [
        "void write_fixed(device float* p, float v",
        "p[0u] = v;",
        "p[1u] = (v + 1.0f);",
        "float read_fixed(const device float* p",
        "return (p[0u] + p[1u]);",
        "write_fixed(fixed_g, 2.0f)",
        "write_fixed(holder.arr.data(), 3.0f)",
        "device float* const local_p = holder.arr.data();",
        "local_p[2u] = 4.0f;",
        "const auto g_p = fixed_ro;",
        "read_fixed(fixed_ro)",
        "read_fixed(ro_holder.arr.data())",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert!(!out.source.contains("(&fixed_g)"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("(&fixed_ro)"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("(&holder.arr)"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("(*p)[1u]"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("issue_8510_fixed_storage_arr_ptr", &out.source);
}

#[test]
fn issue_8510_array_length_on_ptr_param_fails_closed() {
    let src = r#"
@group(0) @binding(0) var<storage, read> items: array<u32>;
@group(0) @binding(1) var<storage, read_write> out: array<u32>;

fn len_of(p: ptr<storage, array<u32>, read>) -> u32 {
    return arrayLength(p);
}

@compute @workgroup_size(1)
fn cs() {
    out[0u] = len_of(&items);
}
"#;
    let err = compile_to_msl(src, &MslOptions::default())
        .expect_err("arrayLength on pointer parameter must return WgslError");
    assert!(
        err.message.contains("arrayLength on pointer parameter"),
        "unexpected error: {}",
        err.message
    );
}

#[test]
fn issue_8518_multi_entry_point_forwards_reachable_workgroup_globals() {
    let src = r#"
@group(0) @binding(0) var<storage, read> buf_a: array<u32>;
@group(0) @binding(0) var<storage, read> buf_b: array<u32>;
@group(0) @binding(1) var<storage, read_write> out_buf: array<u32>;

var<workgroup> wg_a: u32;
var<workgroup> wg_arr: array<u32, 4>;

fn wg_leaf(idx: u32) -> u32 {
    wg_a = wg_a + buf_a[0u];
    return wg_arr[idx] + wg_a;
}

fn wg_mid(idx: u32) -> u32 {
    return wg_leaf(idx);
}

fn read_b() -> u32 {
    return buf_b[0u];
}

@compute @workgroup_size(1)
fn cs_wg_a() {
    out_buf[0u] = wg_mid(0u);
}

@compute @workgroup_size(1)
fn cs_b() {
    out_buf[0u] = read_b();
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8518 workgroup MSL");
    let leaf_sig = fn_signature(&out.source, "uint wg_leaf(");
    assert_eq!(
        leaf_sig,
        "uint wg_leaf(uint idx, const device uint* buf_a, threadgroup uint& wg_a, threadgroup metal::array<uint, 4>& wg_arr)"
    );
    let mid_sig = fn_signature(&out.source, "uint wg_mid(");
    assert_eq!(
        mid_sig,
        "uint wg_mid(uint idx, const device uint* buf_a, threadgroup uint& wg_a, threadgroup metal::array<uint, 4>& wg_arr)"
    );
    assert_eq!(fn_signature(&out.source, "uint read_b("), "uint read_b(const device uint* buf_b)");
    assert!(out.source.contains("wg_leaf(idx, buf_a, wg_a, wg_arr)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("wg_mid(0u, buf_a, wg_a, wg_arr)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("read_b(buf_b)"), "MSL:\n{}", out.source);
    let cs_b_sig = fn_signature(&out.source, "kernel void cs_b(");
    assert!(!cs_b_sig.contains("threadgroup"), "cs_b leaked workgroup param:\n{cs_b_sig}");
    verify_msl_with_xcrun("issue_8518_workgroup_forward", &out.source);
}

#[test]
fn issue_8512_module_f16_consts_emit_half_angle_factors() {
    let src = r#"
enable f16;

const H_TYPED: f16 = 90.0h;
const H_LIT = 45.0h;
const H_CAST = f16(180.0);
const H_CHAIN = H_TYPED + 10.0h;
const H_VEC: vec2<f16> = vec2<f16>(30.0h, 60.0h);
override H_OVR: f16 = 15.0h;

@group(0) @binding(0) var<storage, read_write> out: array<f32>;

@compute @workgroup_size(1)
fn cs_f16_consts() {
    let a = radians(H_TYPED);
    let b = degrees(H_LIT);
    let c = radians(H_CAST);
    let d = radians(H_CHAIN);
    let e = radians(H_VEC);
    let f = degrees(H_OVR);
    var sum = f32(a + b + c + d + e.x + f);
    {
        let H_TYPED = 180.0f;
        sum = sum + radians(H_TYPED);
    }
    out[0u] = sum;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8512 f16 consts");
    for expected in [
        "(H_TYPED * 0.017453292h)",
        "(H_LIT * 57.29578h)",
        "(H_CAST * 0.017453292h)",
        "(H_CHAIN * 0.017453292h)",
        "(H_VEC * 0.017453292h)",
        "(H_OVR * 57.29578h)",
        "(H_TYPED * 0.017453292519943295f)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_8512_f16_consts", &out.source);
}

#[test]
fn issue_8517_module_scope_identifier_collisions_disambiguate() {
    let src = r#"
const kernel: f32 = 1.0;
const _r_kernel: f32 = 2.0;

struct device {
    x: f32,
}
struct _r_device {
    x: f32,
}

@group(0) @binding(0) var<uniform> d1: device;
@group(0) @binding(1) var<uniform> d2: _r_device;
@group(0) @binding(2) var<uniform> thread: f32;
@group(0) @binding(3) var<uniform> _r_thread: f32;
@group(0) @binding(4) var<storage, read_write> out: array<f32>;

fn main_() -> f32 {
    return kernel + _r_kernel + d1.x + d2.x + thread + _r_thread;
}

@compute @workgroup_size(1)
fn main() {
    let a = device(1.0);
    let b = _r_device(2.0);
    out[0u] = main_() + a.x + b.x;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #8517 module collisions");
    assert_eq!(out.entry_points, vec![("main__0".to_owned(), WgslStage::Compute, [1, 1, 1])]);
    for expected in [
        "constant float _r_kernel = 1.0f;",
        "constant float _r_kernel_0 = 2.0f;",
        "struct _r_device {",
        "struct _r_device_0 {",
        "constant _r_device& d1",
        "constant _r_device_0& d2",
        "constant float& _r_thread",
        "constant float& _r_thread_0",
        "float main_(",
        "kernel void main__0(",
        "(_r_kernel + _r_kernel_0)",
        "_r_device{1.0f}",
        "_r_device_0{2.0f}",
        "main_(d1, d2, _r_thread, _r_thread_0)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_8517_module_collisions", &out.source);
}

#[test]
fn issue_8518_filtered_entry_point_forwards_workgroup_globals() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_buf: array<u32>;
var<workgroup> wg_val: u32;
var<workgroup> unused_wg: u32;

fn wg_leaf(delta: u32) -> u32 {
    wg_val = wg_val + delta;
    return wg_val;
}

fn wg_mid(delta: u32) -> u32 {
    return wg_leaf(delta);
}

fn wg_shadow(wg_val: u32) -> u32 {
    return wg_leaf(wg_val) + wg_val;
}

fn plain(x: u32) -> u32 {
    return x + 1u;
}

@compute @workgroup_size(1)
fn cs_main() {
    out_buf[0u] = wg_mid(2u) + wg_shadow(3u) + plain(4u);
}

@compute @workgroup_size(1)
fn cs_other() {
    unused_wg = 9u;
    out_buf[0u] = unused_wg;
}
"#;
    let opts = MslOptions { entry_point: Some("cs_main".to_owned()), ..Default::default() };
    let out = compile_to_msl(src, &opts).expect("compile filtered workgroup helper MSL");
    assert_eq!(
        fn_signature(&out.source, "uint wg_leaf("),
        "uint wg_leaf(uint delta, threadgroup uint& wg_val)"
    );
    assert_eq!(
        fn_signature(&out.source, "uint wg_mid("),
        "uint wg_mid(uint delta, threadgroup uint& wg_val)"
    );
    assert_eq!(
        fn_signature(&out.source, "uint wg_shadow("),
        "uint wg_shadow(uint wg_val, threadgroup uint& _rune_wg_wg_val_0)"
    );
    assert_eq!(fn_signature(&out.source, "uint plain("), "uint plain(uint x)");
    assert!(out.source.contains("wg_leaf(delta, wg_val)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("wg_leaf(wg_val, _rune_wg_wg_val_0)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("wg_mid(2u, wg_val)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("wg_shadow(3u, wg_val)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("plain(4u)"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("unused_wg"), "unused workgroup leaked:\n{}", out.source);
    assert!(!out.source.contains("cs_other"), "unused entry point leaked:\n{}", out.source);
    verify_msl_with_xcrun("issue_8518_filtered_wg_forward", &out.source);
}

#[test]
fn issue_9173_helper_params_prune_to_transitive_globals() {
    let src = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<storage, read> buf: array<u32>;
@group(0) @binding(2) var<storage, read> other_buf: array<u32>;
@group(0) @binding(3) var tex: texture_2d<f32>;
@group(0) @binding(4) var smp: sampler;
@group(0) @binding(5) var ext: texture_external;
var<immediate> imm: vec4<f32>;
var<private> acc: f32 = 1.0;

fn pure_add(x: f32) -> f32 {
    return x + 1.0;
}

fn leaf_tex(uv: vec2<f32>) -> vec4<f32> {
    return textureSample(tex, smp, uv);
}

fn leaf_priv(v: f32) -> f32 {
    acc = acc + v + imm.x;
    return acc;
}

fn leaf_ext() -> u32 {
    return textureDimensions(ext).x;
}

fn mid_chain(uv: vec2<f32>) -> vec4<f32> {
    return leaf_tex(uv) + u;
}

fn diamond_left() -> f32 {
    return pure_add(u.x) + f32(buf[0u]);
}

fn diamond_right() -> f32 {
    return pure_add(u.y) + f32(other_buf[0u]);
}

fn diamond_top() -> f32 {
    return diamond_left() + diamond_right();
}

fn len_buf() -> u32 {
    return arrayLength(&buf);
}

fn len_caller() -> u32 {
    return len_buf();
}

@fragment fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = mid_chain(uv);
    let s = pure_add(uv.x) + leaf_priv(uv.y) + f32(leaf_ext() + len_caller()) + diamond_top();
    return c + vec4<f32>(s, 0.0, 0.0, 1.0);
}
"#;
    let opts = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let out = compile_to_msl(src, &opts).expect("compile #9173 pruned helper MSL");
    assert_eq!(fn_signature(&out.source, "float pure_add("), "float pure_add(float x)");
    assert_eq!(
        fn_signature(&out.source, "float4 leaf_tex("),
        "float4 leaf_tex(float2 uv, texture2d<float> tex, sampler smp)"
    );
    assert_eq!(
        fn_signature(&out.source, "float leaf_priv("),
        "float leaf_priv(float v, constant float4& imm, thread float& acc)"
    );
    assert_eq!(
        fn_signature(&out.source, "uint leaf_ext("),
        "uint leaf_ext(texture2d<float> ext_p0, texture2d<float> ext_p1, texture2d<float> ext_p2, constant _RuneExtTexParams& ext_params)"
    );
    assert_eq!(
        fn_signature(&out.source, "float4 mid_chain("),
        "float4 mid_chain(float2 uv, constant float4& u, texture2d<float> tex, sampler smp)"
    );
    assert_eq!(
        fn_signature(&out.source, "float diamond_left("),
        "float diamond_left(constant float4& u, const device uint* buf)"
    );
    assert_eq!(
        fn_signature(&out.source, "float diamond_right("),
        "float diamond_right(constant float4& u, const device uint* other_buf)"
    );
    assert_eq!(
        fn_signature(&out.source, "float diamond_top("),
        "float diamond_top(constant float4& u, const device uint* buf, const device uint* other_buf)"
    );
    assert_eq!(
        fn_signature(&out.source, "uint len_buf("),
        "uint len_buf(const device uint* buf, constant _mslBufferSizes& _buffer_sizes)"
    );
    assert_eq!(
        fn_signature(&out.source, "uint len_caller("),
        "uint len_caller(const device uint* buf, constant _mslBufferSizes& _buffer_sizes)"
    );
    assert!(out.source.contains("pure_add(uv.x)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("leaf_tex(uv, tex, smp)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("mid_chain(uv, u, tex, smp)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("diamond_top(u, buf, other_buf)"), "MSL:\n{}", out.source);
    assert!(out.source.contains("len_caller(buf, _buffer_sizes)"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("issue_9173_prune_helper_globals", &out.source);
}

#[test]
fn issue_9173_helper_shadowing_skips_unused_and_forwards_callee_globals() {
    let src = r#"
@group(0) @binding(0) var<uniform> unused_u: vec4<f32>;
@group(0) @binding(1) var<uniform> used_u: vec4<f32>;
var<private> unused_p: f32 = 1.0;
var<private> used_p: f32 = 2.0;

fn touch_used() -> f32 {
    used_p = used_p + used_u.x;
    return used_p;
}

fn shadow_only_unused(unused_u: f32) -> f32 {
    let unused_p = unused_u + 1.0;
    return unused_p;
}

fn shadow_callee_used(used_u: f32, used_p: f32) -> f32 {
    return touch_used() + used_u + used_p;
}

@fragment fn fs_main(@location(0) x: f32) -> @location(0) vec4<f32> {
    unused_p = unused_p + x;
    let a = shadow_only_unused(x);
    let b = shadow_callee_used(x, x);
    return unused_u + vec4<f32>(a + b + unused_p, 0.0, 0.0, 1.0);
}
"#;
    let opts = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let out = compile_to_msl(src, &opts).expect("compile #9173 shadowing MSL");
    assert_eq!(
        fn_signature(&out.source, "float shadow_only_unused("),
        "float shadow_only_unused(float unused_u)"
    );
    assert!(!out.source.contains("_rune_glob_unused_u"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("_rune_priv_unused_p"), "MSL:\n{}", out.source);
    assert_eq!(
        fn_signature(&out.source, "float shadow_callee_used("),
        "float shadow_callee_used(float used_u, float used_p, constant float4& _rune_glob_used_u_0, thread float& _rune_priv_used_p_0)"
    );
    assert!(
        out.source.contains("touch_used(_rune_glob_used_u_0, _rune_priv_used_p_0)"),
        "MSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("shadow_callee_used(x, x, used_u, used_p)"),
        "MSL:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_9173_shadow_globals", &out.source);
}

#[test]
fn issue_9173_loop_continuing_shadowing_prunes_and_hoists_local() {
    let src = r#"
@group(0) @binding(0) var<uniform> shadow_g: u32;

fn sum_loop() -> u32 {
    var i: u32 = 0u;
    var acc: u32 = 0u;
    loop {
        let shadow_g: u32 = 1u;
        if (i == 2u) { continue; }
        acc += i;
        continuing {
            i += shadow_g;
            break if i >= 4u;
        }
    }
    return acc;
}

@fragment fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(f32(sum_loop() + shadow_g), 0.0, 0.0, 1.0);
}
"#;
    let opts = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let out = compile_to_msl(src, &opts).expect("compile #9173 loop continuing MSL");
    assert_eq!(fn_signature(&out.source, "uint sum_loop("), "uint sum_loop()");
    let do_pos = out.source.find("do {").expect("missing do {");
    let decl_pos = out.source.find("uint shadow_g = {};").expect("missing hoisted shadow_g");
    assert!(decl_pos < do_pos, "shadow_g must hoist above do block:\n{}", out.source);
    assert!(out.source.contains("shadow_g = 1u;"), "MSL:\n{}", out.source);
    assert!(out.source.contains("i += shadow_g;"), "MSL:\n{}", out.source);
    assert!(out.source.contains("(sum_loop() + shadow_g)"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("issue_9173_loop_continuing_shadow", &out.source);
}
