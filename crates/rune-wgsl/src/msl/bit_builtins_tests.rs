//! Regression tests for WGSL -> MSL integer bit (#11626) and pack/unpack (#13285) builtin lowering.

use crate::tests::verify_msl_with_xcrun;
use crate::{MslOptions, compile_to_msl};

#[test]
fn issue_11626_count_one_bits_repro_emits_popcount_without_extra_helpers() {
    let src = r#"
@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let n = countOneBits(u32(p.x));
    return vec4<f32>(f32(n) / 32.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile #11626 repro");
    assert!(
        out.source.contains("const auto n = metal::popcount(uint(p.x));"),
        "expected metal::popcount lowering:\n{}",
        out.source
    );
    assert!(!out.source.contains("countOneBits"), "untranslated countOneBits:\n{}", out.source);
    assert!(
        !out.source.contains("_rune_first_") && !out.source.contains("_rune_extract_bits") && !out.source.contains("_rune_insert_bits"),
        "unused bit helpers should not be emitted:\n{}",
        out.source
    );
}

#[test]
fn all_eight_wgsl_bit_builtins_lower_for_scalars_and_vectors() {
    let src = r#"
struct In {
    u: u32,
    i: i32,
    vu2: vec2<u32>,
    vi3: vec3<i32>,
    vu4: vec4<u32>,
    vi4: vec4<i32>,
    off: u32,
    cnt: u32,
}

@group(0) @binding(0) var<uniform> inp: In;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let a = countOneBits(inp.u) + reverseBits(inp.u) + countLeadingZeros(inp.u) + countTrailingZeros(inp.u);
    let b = firstLeadingBit(inp.u) + firstTrailingBit(inp.u);
    let c = extractBits(inp.u, inp.off, inp.cnt) + insertBits(inp.u, a, inp.off, inp.cnt);

    let ai = countOneBits(inp.i) + reverseBits(inp.i) + countLeadingZeros(inp.i) + countTrailingZeros(inp.i);
    let bi = firstLeadingBit(inp.i) + firstTrailingBit(inp.i);
    let ci = extractBits(inp.i, inp.off, inp.cnt) + insertBits(inp.i, ai, inp.off, inp.cnt);

    let v2 = countOneBits(inp.vu2) + reverseBits(inp.vu2) + countLeadingZeros(inp.vu2)
        + countTrailingZeros(inp.vu2) + firstLeadingBit(inp.vu2) + firstTrailingBit(inp.vu2)
        + extractBits(inp.vu2, inp.off, inp.cnt) + insertBits(inp.vu2, vec2<u32>(1u), inp.off, inp.cnt);

    let v3_local = vec3<i32>(inp.vi3);
    let v3 = countOneBits(v3_local) + reverseBits(v3_local) + countLeadingZeros(v3_local)
        + countTrailingZeros(v3_local) + firstLeadingBit(v3_local) + firstTrailingBit(v3_local)
        + extractBits(v3_local, inp.off, inp.cnt) + insertBits(v3_local, vec3<i32>(1i), inp.off, inp.cnt);

    let v4u = firstLeadingBit(inp.vu4) + firstTrailingBit(inp.vu4)
        + extractBits(inp.vu4, inp.off, inp.cnt) + insertBits(inp.vu4, vec4<u32>(2u), inp.off, inp.cnt);
    let v4i = firstLeadingBit(inp.vi4) + firstTrailingBit(inp.vi4)
        + extractBits(inp.vi4, inp.off, inp.cnt) + insertBits(inp.vi4, vec4<i32>(-2i), inp.off, inp.cnt);

    return vec4<f32>(
        f32(a + b + c + v2.x + v4u.x),
        f32(ai + bi + ci + v3.x + v4i.x),
        0.0,
        1.0
    );
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile all bit builtins");
    for forbidden in [
        "countOneBits",
        "reverseBits",
        "countLeadingZeros",
        "countTrailingZeros",
        "firstLeadingBit",
        "firstTrailingBit",
        "extractBits",
        "insertBits",
    ] {
        assert!(
            !out.source.contains(forbidden),
            "untranslated WGSL builtin `{forbidden}` in MSL:\n{}",
            out.source
        );
    }
    for expected in [
        "metal::popcount(inp.u)",
        "metal::reverse_bits(inp.u)",
        "metal::clz(inp.u)",
        "metal::ctz(inp.u)",
        "_rune_first_leading_bit(inp.u)",
        "_rune_first_trailing_bit(inp.u)",
        "_rune_extract_bits(inp.u, inp.off, inp.cnt)",
        "_rune_insert_bits(inp.u, a, inp.off, inp.cnt)",
        "inline uint _rune_first_leading_bit(uint x) { return metal::select(uint(31u) - metal::clz(x), uint(0xffffffffu), x == uint(0u)); }",
        "inline int _rune_first_leading_bit(int x) { int v = metal::select(x, ~x, x < int(0)); return metal::select(int(31) - metal::clz(v), int(-1), v == int(0)); }",
        "inline uint4 _rune_first_leading_bit(uint4 x)",
        "inline int4 _rune_first_leading_bit(int4 x)",
        "inline uint _rune_first_trailing_bit(uint x) { return metal::select(metal::ctz(x), uint(0xffffffffu), x == uint(0u)); }",
        "inline int _rune_first_trailing_bit(int x) { return metal::select(metal::ctz(x), int(-1), x == int(0)); }",
        "inline uint _rune_extract_bits(uint e, uint offset, uint count) { uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? uint(0u) : metal::extract_bits(e, o, c); }",
        "inline int _rune_extract_bits(int e, uint offset, uint count) { uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? int(0) : metal::extract_bits(e, o, c); }",
        "inline uint _rune_insert_bits(uint e, uint n, uint offset, uint count) { uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? e : metal::insert_bits(e, n, o, c); }",
        "inline int _rune_insert_bits(int e, int n, uint offset, uint count) { uint o = metal::min(offset, 32u); uint c = metal::min(count, 32u - o); return (c == 0u) ? e : metal::insert_bits(e, n, o, c); }",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
}

#[test]
fn bit_builtins_type_abstract_ints_untyped_vecs_and_packed_vec3_fields() {
    let src = r#"
struct Buf {
    v3u: vec3<u32>,
    pad0: u32,
    v3i: vec3<i32>,
    pad1: i32,
}

@group(0) @binding(0) var<uniform> buf: Buf;

@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let u = u32(p.x);
    let i = i32(p.y);
    let lz_i: i32 = countLeadingZeros(-2147483648);
    let v_i: vec2<i32> = countOneBits(vec2(1, 2));
    let n = countOneBits(u);
    let inferred = vec2(n, 0);
    let ins_u = insertBits(u, 1, 4, 8);
    let ext_i = extractBits(i, 4, 8);
    let p_u = countOneBits(buf.v3u) + reverseBits(buf.v3u) + countLeadingZeros(buf.v3u) + countTrailingZeros(buf.v3u);
    let p_i = countOneBits(buf.v3i) + firstLeadingBit(buf.v3i);
    return vec4<f32>(
        f32(inferred.x + ins_u + p_u.x),
        f32(lz_i + v_i.x + ext_i + p_i.x),
        0.0,
        1.0
    );
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile abstract/packed bits");
    for expected in [
        "const int lz_i = metal::clz(int((-2147483648)));",
        "const int2 v_i = metal::popcount(int2(1, 2));",
        "const auto inferred = uint2(n, 0);",
        "_rune_insert_bits(u, uint(1), uint(4), uint(8))",
        "_rune_extract_bits(i, uint(4), uint(8))",
        "metal::popcount(uint3(buf.v3u))",
        "metal::reverse_bits(uint3(buf.v3u))",
        "metal::clz(uint3(buf.v3u))",
        "metal::ctz(uint3(buf.v3u))",
        "metal::popcount(int3(buf.v3i))",
        "_rune_first_leading_bit(buf.v3i)",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
}

#[test]
fn bit_helpers_are_on_demand_entry_scoped_and_collision_free() {
    let src = r#"
fn _rune_first_leading_bit(x: u32) -> u32 { return x; }

@fragment
fn fs_ftb(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let popcount = firstTrailingBit(u32(p.x));
    let clz = countOneBits(popcount);
    return vec4<f32>(f32(clz));
}

@fragment
fn fs_flb(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let a = _rune_first_leading_bit(u32(p.x));
    let b = firstLeadingBit(a);
    return vec4<f32>(f32(b));
}
"#;
    let ftb_only = compile_to_msl(
        src,
        &MslOptions { entry_point: Some("fs_ftb".to_owned()), ..Default::default() },
    )
    .expect("compile fs_ftb");
    assert!(ftb_only.source.contains("_rune_first_trailing_bit(uint(p.x))"), "{}", ftb_only.source);
    assert!(ftb_only.source.contains("metal::popcount(popcount)"), "{}", ftb_only.source);
    assert!(
        !ftb_only.source.contains("inline uint _rune_first_leading_bit")
            && !ftb_only.source.contains("_rune_extract_bits")
            && !ftb_only.source.contains("_rune_insert_bits"),
        "entry-filtered MSL should omit unused bit helpers:\n{}",
        ftb_only.source
    );

    let flb_only = compile_to_msl(
        src,
        &MslOptions { entry_point: Some("fs_flb".to_owned()), ..Default::default() },
    )
    .expect("compile fs_flb");
    assert!(
        flb_only.source.contains("inline uint _rune_first_leading_bit_1(uint x)"),
        "helper name must avoid user function collision:\n{}",
        flb_only.source
    );
    assert!(
        flb_only.source.contains("const auto b = _rune_first_leading_bit_1(a);"),
        "call site must use disambiguated helper name:\n{}",
        flb_only.source
    );
    assert!(
        !flb_only.source.contains("_rune_first_trailing_bit"),
        "unused ftb helper should not be emitted:\n{}",
        flb_only.source
    );
}

#[test]
fn user_declarations_shadow_bit_builtins() {
    let src = r#"
fn countOneBits(x: u32) -> u32 { return x; }
fn firstLeadingBit(x: f32) -> f32 { return x; }
struct reverseBits { x: u32 }
alias countLeadingZeros = u32;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let a = countOneBits(7u);
    let b = firstLeadingBit(1.5);
    let s = reverseBits(7u);
    let c = countLeadingZeros(7u);
    let v = vec2(b, 0);
    return vec4<f32>(f32(a + s.x + c), v.x, v.y, 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile shadowed bit builtins");
    for forbidden in ["metal::popcount", "metal::reverse_bits", "metal::clz", "_rune_first_leading_bit"] {
        assert!(
            !out.source.contains(forbidden),
            "shadowed bit builtin must not emit `{forbidden}`:\n{}",
            out.source
        );
    }
    for expected in ["countOneBits(7u)", "firstLeadingBit(1.5", "reverseBits{7u}", "uint(7u)"] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
}

#[test]
fn outer_float_conversion_keeps_bit_builtin_operands_integer() {
    let src = r#"
@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let vf = vec2<f32>(countOneBits(vec2(7, 8)));
    let sf = f32(countOneBits(7));
    let ef = vec2<f32>(extractBits(vec2(7, 8), 0, 2));
    let inf = vec2<f32>(insertBits(vec2(7, 8), vec2(1, 2), 0, 2));
    return vec4<f32>(vf.x + ef.x + inf.x, vf.y + ef.y + inf.y, sf, 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile float-wrapped bit builtins");
    assert!(
        !out.source.contains("metal::popcount(float2"),
        "float expected scalar leaked into popcount operand:\n{}",
        out.source
    );
    for expected in [
        "float2(metal::popcount(int2(7, 8)))",
        "float(metal::popcount(int(7)))",
        "_rune_extract_bits(int2(7, 8), uint(0), uint(2))",
        "_rune_insert_bits(int2(7, 8), int2(1, 2), uint(0), uint(2))",
    ] {
        assert!(
            out.source.contains(expected),
            "missing `{expected}` in MSL:\n{}",
            out.source
        );
    }
}

#[test]
fn deeply_nested_bit_builtins_infer_without_exponential_recursion() {
    let mut expr = "u".to_owned();
    for i in 0..32 {
        let name = if i % 2 == 0 { "countOneBits" } else { "reverseBits" };
        expr = format!("{name}({expr})");
    }
    let src = format!(
        "@fragment\nfn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {{\n    let u = u32(p.x);\n    let r = {expr};\n    let v = vec2(r, 0);\n    return vec4<f32>(f32(v.x + v.y));\n}}\n"
    );
    let out = compile_to_msl(&src, &MslOptions::default()).expect("compile nested bit builtins");
    assert!(out.source.contains("const auto v = uint2(r, 0);"), "{}", out.source);
    assert_eq!(out.source.matches("metal::popcount(").count(), 16, "{}", out.source);
    assert_eq!(out.source.matches("metal::reverse_bits(").count(), 16, "{}", out.source);
}

#[test]
fn pack_and_unpack_builtins_emit_native_msl_intrinsics() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_buf: array<vec4<f32>>;

@compute @workgroup_size(1)
fn main() {
    let v2 = vec2<f32>(0.5, -1.0);
    let v4 = vec4<f32>(0.25, -0.5, 0.75, 1.0);
    let pf = pack2x16float(v2);
    let pu16 = pack2x16unorm(v2);
    let ps16 = pack2x16snorm(v2);
    let pu8 = pack4x8unorm(v4);
    let ps8 = pack4x8snorm(v4);
    let uf = unpack2x16float(pf);
    let uu16 = unpack2x16unorm(pu16);
    let us16 = unpack2x16snorm(ps16);
    let uu8 = unpack4x8unorm(pu8);
    let us8 = unpack4x8snorm(ps8);
    out_buf[0] = vec4<f32>(uf + uu16 + us16, 0.0, 1.0) + uu8 + us8;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile pack/unpack builtins");
    for expected in [
        "as_type<uint>(half2(v2))",
        "metal::pack_float_to_unorm2x16(v2)",
        "metal::pack_float_to_snorm2x16(v2)",
        "metal::pack_float_to_unorm4x8(v4)",
        "metal::pack_float_to_snorm4x8(v4)",
        "float2(as_type<half2>(pf))",
        "metal::unpack_unorm2x16_to_float(pu16)",
        "metal::unpack_snorm2x16_to_float(ps16)",
        "metal::unpack_unorm4x8_to_float(pu8)",
        "metal::unpack_snorm4x8_to_float(ps8)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    for raw in [
        "pack2x16float",
        "pack2x16unorm",
        "pack2x16snorm",
        "pack4x8unorm",
        "pack4x8snorm",
        "unpack2x16float",
        "unpack2x16unorm",
        "unpack2x16snorm",
        "unpack4x8unorm",
        "unpack4x8snorm",
    ] {
        assert!(!out.source.contains(raw), "untranslated `{raw}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_13285_pack_unpack_all", &out.source);
}

#[test]
fn pack_and_unpack_infer_types_and_handle_abstract_args() {
    let src = r#"
struct Buf {
    v3: vec3<f32>,
    pad: f32,
}

@group(0) @binding(0) var<uniform> buf: Buf;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let p_abs = pack2x16unorm(vec2(0, 1));
    let p_abs4 = pack4x8snorm(vec4(0, 1, -1, 0));
    let p_swz_f = pack2x16float(buf.v3.xy);
    let p_swz_u = pack2x16unorm(buf.v3.xy);
    let p_vec = vec2(p_abs, 0);
    let u_zero = unpack2x16float(0);
    let u_hi = unpack2x16float(0x80000000);
    let u_unorm_abs = unpack4x8unorm(0);
    let u2_mod = unpack2x16snorm(p_abs) % 2.0;
    let u4_mod = unpack4x8unorm(p_abs4) % 2.0;
    let u4_arr = array(unpack4x8snorm(p_abs4));
    let u2_eq = unpack2x16float(p_swz_f) == vec2<f32>(0.0);
    let f_wrap = f32(pack2x16float(vec2(1, 0)));
    let u_bit = unpack2x16unorm(countOneBits(7));
    let eq_s = select(0.0, 1.0, u2_eq.x && u2_eq.y);
    return vec4<f32>(
        u_zero.x + u_hi.y + u2_mod.x + u_bit.x,
        f32(p_vec.x + p_swz_u) + f_wrap + eq_s,
        u_unorm_abs.z + u4_mod.w,
        u4_arr[0].w
    );
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile pack/unpack inference");
    for expected in [
        "metal::pack_float_to_unorm2x16(float2(0, 1))",
        "metal::pack_float_to_snorm4x8(float4(",
        "const auto p_vec = uint2(p_abs, 0);",
        "float2(as_type<half2>(uint(0)))",
        "float2(as_type<half2>(uint(2147483648)))",
        "metal::unpack_unorm4x8_to_float(uint(0))",
        "metal::fmod(metal::unpack_snorm2x16_to_float(p_abs), float2(2.0f))",
        "metal::fmod(metal::unpack_unorm4x8_to_float(p_abs4), float4(2.0f))",
        "metal::array<float4, 1>{metal::unpack_snorm4x8_to_float(p_abs4)}",
        "float(as_type<uint>(half2(float2(1, 0))))",
        "metal::unpack_unorm2x16_to_float(uint(metal::popcount(uint(7))))",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_13285_pack_unpack_inference", &out.source);
}

#[test]
fn user_declarations_shadow_pack_and_unpack_builtins() {
    let src = r#"
fn pack2x16float(x: f32) -> f32 { return x; }
fn unpack4x8unorm(x: u32) -> u32 { return x; }

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let a = pack2x16float(1.5);
    let b = unpack4x8unorm(7u);
    let va = vec2(a, 0);
    let vb = vec2(b, 0);
    return vec4<f32>(va.x + va.y, f32(vb.x + vb.y), 0.0, 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile shadowed pack/unpack");
    for forbidden in ["as_type<uint>(half2(", "metal::unpack_unorm4x8_to_float"] {
        assert!(
            !out.source.contains(forbidden),
            "shadowed pack/unpack builtin must not emit `{forbidden}`:\n{}",
            out.source
        );
    }
    for expected in [
        "pack2x16float(1.5",
        "unpack4x8unorm(7u)",
        "const auto va = float2(a, 0);",
        "const auto vb = uint2(b, 0);",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_13285_pack_unpack_shadow", &out.source);
}
