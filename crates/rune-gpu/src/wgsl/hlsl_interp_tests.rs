//! Deterministic unit tests for WGSL `@interpolate`/`@invariant` reflection and HLSL SM 5.1
//! interpolation/invariance modifier emission (including FXC `D3DCompile` on Windows).

#![forbid(unsafe_code)]

use super::tests::verify_hlsl_with_fxc;
use super::{
    HlslOptions, InterpolationSampling, InterpolationType, compile_to_hlsl, parse_and_validate,
    struct_layout,
};

#[test]
fn flat_and_integer_varyings_emit_nointerpolation() {
    let src = r#"
struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) fade: vec4<u32>,
    @location(1) mask: i32,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) fade: vec4<u32>,
    @location(2) @interpolate(flat, first) first_id: u32,
    @location(3) @interpolate(flat, either) either_id: i32,
    @location(4) implicit_u: vec2<u32>,
    @location(5) implicit_i: i32,
};

struct FragOut {
    @location(0) color: vec4<f32>,
    @location(1) tag: u32,
};

@vertex
fn vs(i: In) -> Out {
    var o: Out;
    o.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    o.rect = vec4<f32>(1.0, 2.0, 3.0, 4.0);
    o.fade = i.fade;
    o.first_id = i.vi;
    o.either_id = i.mask;
    o.implicit_u = i.fade.xy;
    o.implicit_i = i.mask;
    return o;
}

@fragment
fn fs(i: Out) -> FragOut {
    var o: FragOut;
    let sum = f32(i.fade.x + i.first_id + i.implicit_u.y) + f32(i.either_id + i.implicit_i);
    o.color = vec4<f32>(i.rect.xy, sum, 1.0);
    o.tag = i.fade.w;
    return o;
}
"#;
    let module = parse_and_validate(src).expect("validate flat/integer varyings");
    let out = struct_layout(&module, "Out").expect("Out layout");
    assert_eq!(out.fields[0].interpolation, None);
    assert!(!out.fields[0].invariant);
    assert_eq!(out.fields[1].interpolation, Some(InterpolationType::Flat));
    assert_eq!(out.fields[1].sampling, None);
    assert_eq!(out.fields[3].interpolation, Some(InterpolationType::Flat));
    assert_eq!(out.fields[3].sampling, Some(InterpolationSampling::First));
    assert_eq!(out.fields[4].interpolation, Some(InterpolationType::Flat));
    assert_eq!(out.fields[4].sampling, Some(InterpolationSampling::Either));
    assert_eq!(out.fields[5].interpolation, None);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile HLSL");
    for expected in [
        "    uint4 fade : LOC0;",
        "    int mask : LOC1;",
        "    float4 pos : SV_Position;",
        "    nointerpolation float4 rect : TEXCOORD0;",
        "    nointerpolation uint4 fade : TEXCOORD1;",
        "    nointerpolation uint first_id : TEXCOORD2;",
        "    nointerpolation int either_id : TEXCOORD3;",
        "    nointerpolation uint2 implicit_u : TEXCOORD4;",
        "    nointerpolation int implicit_i : TEXCOORD5;",
        "    uint tag : SV_Target1;",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in HLSL:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("nointerpolation uint4 fade : LOC0"), "HLSL:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("nointerpolation int mask : LOC1"), "HLSL:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("nointerpolation uint tag : SV_Target1"), "HLSL:\n{}", hlsl.source);

    verify_hlsl_with_fxc("interp_flat_and_integer", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn linear_perspective_sampling_and_invariant_modifiers() {
    let src = r#"
struct Out {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(linear) lin: vec2<f32>,
    @location(1) @interpolate(linear, center) lin_c: vec2<f32>,
    @location(2) @interpolate(linear, centroid) lin_cent: vec2<f32>,
    @location(3) @interpolate(linear, sample) lin_samp: vec2<f32>,
    @location(4) @interpolate(perspective) persp: vec2<f32>,
    @location(5) @interpolate(perspective, center) persp_c: vec2<f32>,
    @location(6) @interpolate(perspective, centroid) persp_cent: vec2<f32>,
    @location(7) @interpolate(perspective, sample) persp_samp: vec2<f32>,
};

@vertex
fn vs() -> Out {
    var o: Out;
    o.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let v = i.lin + i.lin_c + i.lin_cent + i.lin_samp
        + i.persp + i.persp_c + i.persp_cent + i.persp_samp;
    return vec4<f32>(v, 0.0, 1.0);
}
"#;
    let module = parse_and_validate(src).expect("validate linear/perspective/invariant");
    let out = struct_layout(&module, "Out").expect("Out layout");
    assert!(out.fields[0].invariant);
    assert_eq!(out.fields[1].interpolation, Some(InterpolationType::Linear));
    assert_eq!(out.fields[3].sampling, Some(InterpolationSampling::Centroid));
    assert_eq!(out.fields[4].sampling, Some(InterpolationSampling::Sample));
    assert_eq!(out.fields[5].interpolation, Some(InterpolationType::Perspective));
    assert_eq!(out.fields[6].sampling, Some(InterpolationSampling::Center));

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile HLSL");
    for expected in [
        "    precise float4 pos : SV_Position;",
        "    noperspective float2 lin : TEXCOORD0;",
        "    noperspective float2 lin_c : TEXCOORD1;",
        "    noperspective centroid float2 lin_cent : TEXCOORD2;",
        "    noperspective sample float2 lin_samp : TEXCOORD3;",
        "    float2 persp : TEXCOORD4;",
        "    float2 persp_c : TEXCOORD5;",
        "    linear centroid float2 persp_cent : TEXCOORD6;",
        "    linear sample float2 persp_samp : TEXCOORD7;",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in HLSL:\n{}", hlsl.source);
    }

    verify_hlsl_with_fxc("interp_linear_sampling_invariant", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn standalone_entry_point_param_and_return_modifiers() {
    let src = r#"
@vertex
fn vs(@location(0) raw_id: u32) -> @invariant @builtin(position) vec4<f32> {
    return vec4<f32>(f32(raw_id), 0.0, 0.0, 1.0);
}

@vertex
fn vs_id(@location(0) raw_id: u32) -> @location(0) @interpolate(flat) u32 {
    return raw_id;
}

@fragment
fn fs(
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) id: u32,
    @location(1) implicit_i: i32,
    @location(2) @interpolate(linear, centroid) uv: vec2<f32>,
    @location(3) @interpolate(perspective, sample) st: vec2<f32>,
) -> @location(0) u32 {
    return id + u32(implicit_i) + u32(pos.x + uv.x + st.y);
}
"#;
    let module = parse_and_validate(src).expect("validate standalone entry-point I/O");
    let vs = module.entry_point("vs").expect("vs entry point");
    assert!(vs.output.as_ref().expect("vs output").invariant);
    let vs_id = module.entry_point("vs_id").expect("vs_id entry point");
    assert_eq!(vs_id.output.as_ref().expect("vs_id output").interpolation, Some(InterpolationType::Flat));
    let fs = module.entry_point("fs").expect("fs entry point");
    assert_eq!(fs.inputs.len(), 5);
    assert!(fs.inputs[0].invariant);
    assert_eq!(fs.inputs[1].interpolation, Some(InterpolationType::Flat));
    assert_eq!(fs.inputs[3].interpolation, Some(InterpolationType::Linear));
    assert_eq!(fs.inputs[3].sampling, Some(InterpolationSampling::Centroid));
    assert_eq!(fs.inputs[4].interpolation, Some(InterpolationType::Perspective));
    assert_eq!(fs.inputs[4].sampling, Some(InterpolationSampling::Sample));

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile HLSL");
    for expected in [
        "precise float4 vs(uint raw_id : LOC0) : SV_Position {",
        "nointerpolation uint vs_id(uint raw_id : LOC0) : TEXCOORD0 {",
        "uint fs(precise float4 pos : SV_Position, nointerpolation uint id : TEXCOORD0, nointerpolation int implicit_i : TEXCOORD1, noperspective centroid float2 uv : TEXCOORD2, linear sample float2 st : TEXCOORD3) : SV_Target0 {",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in HLSL:\n{}", hlsl.source);
    }

    verify_hlsl_with_fxc("interp_standalone_io", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn rejects_invalid_interpolate_and_invariant_attributes() {
    let invalid = [
        ("empty interpolate", "struct S { @location(0) @interpolate() x: f32, };"),
        ("three args", "struct S { @location(0) @interpolate(flat, first, extra) x: f32, };"),
        ("unknown type", "struct S { @location(0) @interpolate(bogus) x: f32, };"),
        ("unknown sampling", "struct S { @location(0) @interpolate(linear, bogus) x: f32, };"),
        ("flat center", "struct S { @location(0) @interpolate(flat, center) x: u32, };"),
        ("flat centroid", "struct S { @location(0) @interpolate(flat, centroid) x: f32, };"),
        ("flat sample", "struct S { @location(0) @interpolate(flat, sample) x: f32, };"),
        ("linear first", "struct S { @location(0) @interpolate(linear, first) x: f32, };"),
        ("perspective either", "struct S { @location(0) @interpolate(perspective, either) x: f32, };"),
        ("integer linear", "struct S { @location(0) @interpolate(linear) x: u32, };"),
        ("integer vec perspective", "struct S { @location(0) @interpolate(perspective) x: vec4<i32>, };"),
        ("interpolate without location", "struct S { @builtin(vertex_index) @interpolate(flat) x: u32, };"),
        ("duplicate interpolate", "struct S { @location(0) @interpolate(flat) @interpolate(flat) x: f32, };"),
        ("invariant on vertex_index", "struct S { @invariant @builtin(vertex_index) x: u32, };"),
        ("invariant on location", "struct S { @invariant @location(0) x: vec4<f32>, };"),
        ("invariant with arg", "struct S { @invariant(0) @builtin(position) x: vec4<f32>, };"),
        ("duplicate invariant", "struct S { @invariant @invariant @builtin(position) x: vec4<f32>, };"),
        ("invalid param interpolate", "@fragment fn fs(@location(0) @interpolate(linear) id: u32) -> @location(0) vec4<f32> { return vec4<f32>(0.0); }"),
        ("invalid return invariant", "@vertex fn vs() -> @invariant @location(0) vec4<f32> { return vec4<f32>(0.0); }"),
    ];
    for (label, src) in invalid {
        assert!(parse_and_validate(src).is_err(), "{label} should fail validation:\n{src}");
    }
}

#[test]
fn rejects_non_vec4_f32_invariant_position() {
    let invalid = [
        ("scalar f32 field", "struct S { @invariant @builtin(position) pos: f32, };"),
        ("vec3<f32> field", "struct S { @invariant @builtin(position) pos: vec3<f32>, };"),
        ("vec4<i32> field", "struct S { @invariant @builtin(position) pos: vec4<i32>, };"),
        (
            "scalar f32 param",
            "@fragment fn fs(@invariant @builtin(position) pos: f32) -> @location(0) vec4<f32> { return vec4<f32>(0.0); }",
        ),
        (
            "scalar f32 return",
            "@vertex fn vs() -> @invariant @builtin(position) f32 { return 0.0; }",
        ),
    ];
    for (label, src) in invalid {
        let Err(err) = parse_and_validate(src) else {
            panic!("{label} should fail validation:\n{src}");
        };
        assert!(
            err.message.contains("vec4<f32>"),
            "{label} should mention vec4<f32>, got: {}",
            err.message
        );
    }
}

#[test]
fn blur_atlas_and_backdrop_composite_emit_nointerpolation_and_compile_with_fxc() {
    let clip = include_str!("../../../rune-render/src/shaders/clip.wgsl");
    let blur_body = include_str!("../../../rune-render/src/shaders/blur_atlas_composite.wgsl");
    let backdrop_body = include_str!("../../../rune-render/src/shaders/backdrop_composite.wgsl");

    let blur_src = format!("{clip}\n{blur_body}");
    let blur_hlsl = compile_to_hlsl(&blur_src, &HlslOptions::default())
        .expect("blur_atlas_composite HLSL translation");
    assert!(
        blur_hlsl.source.contains("    uint4 fade : LOC7;"),
        "vertex input fade should stay unqualified:\n{}",
        blur_hlsl.source
    );
    assert!(
        blur_hlsl.source.contains("    nointerpolation float4 rect : TEXCOORD0;"),
        "missing flat rect modifier:\n{}",
        blur_hlsl.source
    );
    assert!(
        blur_hlsl.source.contains("    nointerpolation uint4 fade : TEXCOORD7;"),
        "missing flat fade modifier:\n{}",
        blur_hlsl.source
    );
    assert_eq!(blur_hlsl.entry_points.len(), 2);

    let backdrop_src = format!("{clip}\n{backdrop_body}");
    let backdrop_hlsl = compile_to_hlsl(&backdrop_src, &HlslOptions::default())
        .expect("backdrop_composite HLSL translation");
    assert!(
        backdrop_hlsl.source.contains("    uint4 fade : LOC7;"),
        "vertex input fade should stay unqualified:\n{}",
        backdrop_hlsl.source
    );
    assert!(
        backdrop_hlsl.source.contains("    nointerpolation float4 rect : TEXCOORD0;"),
        "missing flat rect modifier:\n{}",
        backdrop_hlsl.source
    );
    assert!(
        backdrop_hlsl.source.contains("    nointerpolation float alpha : TEXCOORD2;"),
        "missing flat alpha modifier:\n{}",
        backdrop_hlsl.source
    );
    assert!(
        backdrop_hlsl.source.contains("    nointerpolation uint4 fade : TEXCOORD4;"),
        "missing flat fade modifier:\n{}",
        backdrop_hlsl.source
    );
    assert_eq!(backdrop_hlsl.entry_points.len(), 2);

    verify_hlsl_with_fxc("blur_atlas_composite", &blur_hlsl.source, &blur_hlsl.entry_points);
    verify_hlsl_with_fxc("backdrop_composite", &backdrop_hlsl.source, &backdrop_hlsl.entry_points);
}

#[cfg(target_os = "windows")]
#[test]
fn compile_to_hlsl_with_bindings_seeds_options() {
    use crate::dx12::shader::RootSignatureBindings;

    let src = r#"
override GAIN: f32 = 1.0;
struct U { v: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@fragment
fn fs() -> @location(0) vec4<f32> {
    return u.v * GAIN;
}
"#;
    let bindings = RootSignatureBindings {
        resource_map: vec![((0, 0), (2, 3))],
        immediates: Some((0, 0, 4)),
        ..Default::default()
    };
    let out = super::compile_to_hlsl_with_bindings(src, Some("fs"), &bindings, &[("GAIN", 2.5)])
        .expect("compile_to_hlsl_with_bindings");
    assert!(out.source.contains("register(b3, space2)"), "HLSL:\n{}", out.source);
    assert!(out.source.contains("static const float GAIN = 2.5;"), "HLSL:\n{}", out.source);
    verify_hlsl_with_fxc("compile_with_bindings", &out.source, &out.entry_points);
}
