//! Regression tests for HLSL special-constants lowering of `@builtin(vertex_index)` and
//! `@builtin(instance_index)` on DX12 (`#9788`).

#![forbid(unsafe_code)]

use super::binding_tests::assert_no_duplicate_registers;
use crate::tests::verify_hlsl_with_fxc;
use crate::{HlslOptions, compile_to_hlsl};

#[test]
fn special_constants_disabled_by_default_and_applied_to_vertex_builtins() {
    let src = r#"
struct V {
    @builtin(position) pos: vec4f,
    @location(0) color: vec3f,
}

@vertex
fn vs(@builtin(vertex_index) id: u32, @builtin(instance_index) inst: u32) -> V {
    let p = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let c = array<vec3f, 3>(vec3f(1.0, 0.0, 0.0), vec3f(0.0, 1.0, 0.0), vec3f(0.0, 0.0, 1.0));
    return V(vec4f(p[id % 3u], 0.0, 1.0), c[(id / 3u + inst) % 3u]);
}

@fragment
fn fs(v: V) -> @location(0) vec4f {
    return vec4f(v.color, 1.0);
}
"#;

    let default_out = compile_to_hlsl(src, &HlslOptions::default()).expect("default HLSL");
    assert!(!default_out.source.contains("_RuneSpecialConstants"), "HLSL:\n{}", default_out.source);
    assert!(!default_out.source.contains("_rune_first_vertex"), "HLSL:\n{}", default_out.source);
    assert!(!default_out.source.contains("_rune_first_instance"), "HLSL:\n{}", default_out.source);

    let vs_opts = HlslOptions {
        entry_point: Some("vs".to_owned()),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    let vs_out = compile_to_hlsl(src, &vs_opts).expect("vs HLSL with special constants");
    assert!(
        vs_out.source.contains(
            "cbuffer _RuneSpecialConstants : register(b0, space0) { uint _rune_first_vertex; uint _rune_first_instance; uint _rune_special_other; };"
        ),
        "HLSL:\n{}",
        vs_out.source
    );
    assert!(vs_out.source.contains("    id += _rune_first_vertex;\n"), "HLSL:\n{}", vs_out.source);
    assert!(
        vs_out.source.contains("    inst += _rune_first_instance;\n"),
        "HLSL:\n{}",
        vs_out.source
    );
    assert_no_duplicate_registers(&vs_out.source);
    verify_hlsl_with_fxc("special_constants_vs_standalone", &vs_out.source, &vs_out.entry_points);

    // Fragment stage must not emit the unused special-constants cbuffer or touch SV_* IDs.
    let fs_opts = HlslOptions {
        entry_point: Some("fs".to_owned()),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    let fs_out = compile_to_hlsl(src, &fs_opts).expect("fs HLSL omits special constants");
    assert!(!fs_out.source.contains("_RuneSpecialConstants"), "HLSL:\n{}", fs_out.source);
    assert!(!fs_out.source.contains("_rune_first_vertex"), "HLSL:\n{}", fs_out.source);
    verify_hlsl_with_fxc("special_constants_fs_omitted", &fs_out.source, &fs_out.entry_points);

    // Whole-module emission emits one cbuffer and adjusts only the vertex entry point.
    let all_opts =
        HlslOptions { special_constants_register: Some((2, 5)), ..Default::default() };
    let all_out = compile_to_hlsl(src, &all_opts).expect("whole-module HLSL");
    assert_eq!(all_out.source.matches("cbuffer _RuneSpecialConstants").count(), 1);
    assert!(all_out.source.contains("register(b5, space2)"), "HLSL:\n{}", all_out.source);
    assert_eq!(all_out.source.matches("_rune_first_vertex;").count(), 2);
    assert_eq!(all_out.source.matches("_rune_first_instance;").count(), 2);
    assert_no_duplicate_registers(&all_out.source);
    verify_hlsl_with_fxc("special_constants_whole_module", &all_out.source, &all_out.entry_points);
}

#[test]
fn special_constants_struct_alias_keyword_and_shadowed_params() {
    let src = r#"
struct RawIn {
    @builtin(vertex_index) sample: u32,
    @location(0) pos: vec2<f32>,
}
alias VsIn = RawIn;

@vertex
fn vs_struct(
    input: VsIn,
    @builtin(instance_index) _rune_first_vertex: u32,
) -> @builtin(position) vec4<f32> {
    return vec4<f32>(input.pos, f32(input.sample), f32(_rune_first_vertex));
}

@vertex
fn vs_plain(@location(0) pos: vec4<f32>) -> @builtin(position) vec4<f32> {
    return pos;
}
"#;

    let opts = HlslOptions {
        entry_point: Some("vs_struct".to_owned()),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    let out = compile_to_hlsl(src, &opts).expect("struct/alias/escaped HLSL");
    assert!(
        out.source.contains(
            "cbuffer _RuneSpecialConstants : register(b0, space0) { uint _rune_first_vertex_1; uint _rune_first_instance; uint _rune_special_other; };"
        ),
        "HLSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("    input._r_sample += _rune_first_vertex_1;\n"),
        "HLSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("    _rune_first_vertex += _rune_first_instance;\n"),
        "HLSL:\n{}",
        out.source
    );
    assert_no_duplicate_registers(&out.source);
    verify_hlsl_with_fxc("special_constants_struct_alias", &out.source, &out.entry_points);

    // Vertex shaders without vertex_index/instance_index omit the cbuffer.
    let plain_opts = HlslOptions {
        entry_point: Some("vs_plain".to_owned()),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    let plain = compile_to_hlsl(src, &plain_opts).expect("plain vertex HLSL");
    assert!(!plain.source.contains("_RuneSpecialConstants"), "HLSL:\n{}", plain.source);
    verify_hlsl_with_fxc("special_constants_vs_plain", &plain.source, &plain.entry_points);
}

#[test]
fn special_constants_register_reservation_and_collision_errors() {
    let src = r#"
var<immediate> imm: vec4<f32>;
@group(0) @binding(0) var<uniform> used_u: vec4<f32>;
@group(0) @binding(1) var<uniform> unused_u: vec4<f32>;

@vertex
fn vs_all(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    return imm + used_u + vec4<f32>(f32(vid), 0.0, 0.0, 1.0);
}

@fragment
fn fs_unmapped() -> @location(0) vec4<f32> {
    return used_u;
}
"#;

    // Coexists cleanly with immediates at (0, 0) and uniform at (1, 1) (Dx12PipelineLayout ABI).
    let mut abi = HlslOptions {
        entry_point: Some("vs_all".to_owned()),
        immediates_register: Some((0, 0)),
        special_constants_register: Some((1, 2)),
        ..Default::default()
    };
    abi.resource_map.insert((0, 0), (1, 1));
    let abi_out = compile_to_hlsl(src, &abi).expect("DX12 ABI layout");
    assert!(abi_out.source.contains("cbuffer _Imm_imm : register(b0, space0)"));
    assert!(abi_out.source.contains("cbuffer _U_used_u : register(b1, space1)"));
    assert!(abi_out.source.contains("cbuffer _RuneSpecialConstants : register(b2, space1)"));
    assert_no_duplicate_registers(&abi_out.source);
    verify_hlsl_with_fxc("special_constants_dx12_abi", &abi_out.source, &abi_out.entry_points);

    // Default immediates_register (None) skips reserved special_constants_register (0, 0).
    let mut skip_imm = HlslOptions {
        entry_point: Some("vs_all".to_owned()),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    skip_imm.resource_map.insert((0, 0), (1, 1));
    let skip_out = compile_to_hlsl(src, &skip_imm).expect("default imm skips special constants");
    assert!(skip_out.source.contains("cbuffer _Imm_imm : register(b1, space0)"));
    assert!(skip_out.source.contains("cbuffer _RuneSpecialConstants : register(b0, space0)"));
    assert_no_duplicate_registers(&skip_out.source);
    verify_hlsl_with_fxc("special_constants_default_imm_skip", &skip_out.source, &skip_out.entry_points);

    // Unmapped uniform on a fragment stage still skips the reserved special-constants slot.
    let fs_skip = HlslOptions {
        entry_point: Some("fs_unmapped".to_owned()),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    let fs_out = compile_to_hlsl(src, &fs_skip).expect("unmapped fs skips reserved slot");
    assert!(!fs_out.source.contains("_RuneSpecialConstants"));
    assert!(fs_out.source.contains("cbuffer _U_used_u : register(b1, space0)"));
    assert_no_duplicate_registers(&fs_out.source);

    // Explicit collision with reachable immediates fails cleanly.
    let mut imm_conflict = HlslOptions {
        entry_point: Some("vs_all".to_owned()),
        immediates_register: Some((0, 0)),
        special_constants_register: Some((0, 0)),
        ..Default::default()
    };
    imm_conflict.resource_map.insert((0, 0), (1, 1));
    let err = compile_to_hlsl(src, &imm_conflict).expect_err("imm collision must fail");
    assert!(err.message.contains("special_constants_register"), "unexpected error: {err}");

    // Explicit collision with reachable uniform fails cleanly; pruned uniform does not.
    let mut u_conflict = HlslOptions {
        entry_point: Some("vs_all".to_owned()),
        immediates_register: Some((0, 0)),
        special_constants_register: Some((1, 1)),
        ..Default::default()
    };
    u_conflict.resource_map.insert((0, 0), (1, 1));
    let err = compile_to_hlsl(src, &u_conflict).expect_err("uniform collision must fail");
    assert!(err.message.contains("special_constants_register"), "unexpected error: {err}");

    let mut pruned_ok = HlslOptions {
        entry_point: Some("vs_all".to_owned()),
        immediates_register: Some((0, 0)),
        special_constants_register: Some((1, 2)),
        ..Default::default()
    };
    pruned_ok.resource_map.insert((0, 0), (1, 1));
    pruned_ok.resource_map.insert((0, 1), (1, 2));
    let ok = compile_to_hlsl(src, &pruned_ok).expect("pruned uniform must not collide");
    assert!(ok.source.contains("cbuffer _RuneSpecialConstants : register(b2, space1)"));
    assert_no_duplicate_registers(&ok.source);
}

#[test]
fn special_constants_avoids_escaped_field_and_entry_point_collisions() {
    let fields_src = r#"
struct Dual {
    @builtin(vertex_index) _rune_first_vertex: u32,
    @location(0) _r__rune_first_vertex: f32,
    @location(1) _rune_first_vertex_1: f32,
    @location(2) _rune_first_instance: f32,
    @location(3) _r__rune_first_instance: f32,
}

@vertex
fn vs(inp: Dual, @builtin(instance_index) inst: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(
        f32(inp._rune_first_vertex) + inp._r__rune_first_vertex,
        inp._rune_first_vertex_1,
        inp._rune_first_instance + inp._r__rune_first_instance,
        f32(inst),
    );
}
"#;
    let opts = HlslOptions { special_constants_register: Some((0, 0)), ..Default::default() };
    let fields_out = compile_to_hlsl(fields_src, &opts).expect("dual field HLSL");
    assert_eq!(fields_out.source.matches("uint _rune_first_vertex : SV_VertexID;").count(), 1);
    assert_eq!(fields_out.source.matches("float _r__rune_first_vertex : LOC0;").count(), 1);
    assert_eq!(fields_out.source.matches("float _rune_first_instance : LOC2;").count(), 1);
    assert_eq!(fields_out.source.matches("float _r__rune_first_instance : LOC3;").count(), 1);
    assert!(
        fields_out.source.contains(
            "cbuffer _RuneSpecialConstants : register(b0, space0) { uint _rune_first_vertex_2; uint _rune_first_instance_1; uint _rune_special_other; };"
        ),
        "HLSL:\n{}",
        fields_out.source
    );
    assert!(
        fields_out.source.contains("    inp._rune_first_vertex += _rune_first_vertex_2;\n"),
        "HLSL:\n{}",
        fields_out.source
    );
    assert!(
        fields_out.source.contains("    inst += _rune_first_instance_1;\n"),
        "HLSL:\n{}",
        fields_out.source
    );
    assert!(!fields_out.source.contains("inp._r__rune_first_vertex +="));
    assert_no_duplicate_registers(&fields_out.source);
    verify_hlsl_with_fxc("special_constants_dual_fields", &fields_out.source, &fields_out.entry_points);

    let ep_src = r#"
@vertex
fn _RuneSpecialConstants(@builtin(vertex_index) id: u32) -> @builtin(position) vec4<f32> {
    let _rune_special_other = 1u;
    return vec4<f32>(f32(id + _rune_special_other), 0.0, 0.0, 1.0);
}

@vertex
fn _rune_first_vertex(@builtin(vertex_index) id: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(id), 0.0, 0.0, 1.0);
}
"#;
    let ep_out = compile_to_hlsl(ep_src, &opts).expect("entry-point collision HLSL");
    assert!(ep_out.source.contains("float4 _RuneSpecialConstants(uint id : SV_VertexID)"));
    assert!(ep_out.source.contains("float4 _rune_first_vertex(uint id : SV_VertexID)"));
    assert!(
        ep_out.source.contains(
            "cbuffer _RuneSpecialConstants_1 : register(b0, space0) { uint _rune_first_vertex_1; uint _rune_first_instance; uint _rune_special_other_1; };"
        ),
        "HLSL:\n{}",
        ep_out.source
    );
    assert_eq!(ep_out.source.matches("    id += _rune_first_vertex_1;\n").count(), 2);
    assert_no_duplicate_registers(&ep_out.source);
    verify_hlsl_with_fxc("special_constants_ep_collision", &ep_out.source, &ep_out.entry_points);
}

fn hlsl_block<'a>(source: &'a str, marker: &str, end: char) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing `{marker}` in HLSL:\n{source}"));
    let rest = &source[start..];
    let stop = rest.find(end).unwrap_or(rest.len());
    &rest[..stop]
}

fn assert_semantic_order(snippet: &str, semantics: &[&str]) {
    let mut prev: Option<(usize, &str)> = None;
    for &sem in semantics {
        let pos = snippet
            .find(sem)
            .unwrap_or_else(|| panic!("missing `{sem}` in HLSL snippet:\n{snippet}"));
        if let Some((prev_pos, prev_sem)) = prev {
            assert!(
                prev_pos < pos,
                "expected `{prev_sem}` before `{sem}` in HLSL snippet:\n{snippet}"
            );
        }
        prev = Some((pos, sem));
    }
}

#[test]
fn inter_stage_canonical_order_links_reordered_position_11851() {
    let repro = r#"
struct V { @builtin(position) clip: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return V(vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0), uv);
}
@fragment fn fs(@location(0) uv: vec2<f32>, @builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, p.x * 0.001, 1.0);
}
"#;
    let standalone = compile_to_hlsl(repro, &HlslOptions::default()).expect("standalone #11851");
    assert_semantic_order(
        hlsl_block(&standalone.source, "struct V {", '}'),
        &["SV_Position;", "TEXCOORD0;"],
    );
    assert!(
        standalone
            .source
            .contains("float4 fs(float4 p : SV_Position, float2 uv : TEXCOORD0) : SV_Target0 {"),
        "HLSL:\n{}",
        standalone.source
    );
    verify_hlsl_with_fxc("issue_11851_standalone", &standalone.source, &standalone.entry_points);

    let module = crate::parse_and_validate(repro).expect("validate #11851");
    let vs_sig = super::vertex_output_signature(&module, "vs").expect("vs output signature");
    let paired = compile_to_hlsl(
        repro,
        &HlslOptions {
            entry_point: Some("fs".to_owned()),
            vertex_outputs: Some(vs_sig),
            ..Default::default()
        },
    )
    .expect("paired #11851");
    assert!(
        paired
            .source
            .contains("float4 fs(float4 p : SV_Position, float2 uv : TEXCOORD0) : SV_Target0 {"),
        "HLSL:\n{}",
        paired.source
    );
    verify_hlsl_with_fxc("issue_11851_paired", &paired.source, &paired.entry_points);

    // Reversed inter-stage struct reorders fields canonically while preserving constructor
    // argument order and leaving uniform, vertex-input, and fragment-output structs untouched.
    let reversed = r#"
struct Uniforms { second: vec4<f32>, first: vec4<f32> }
@group(0) @binding(0) var<uniform> u: Uniforms;
struct VsIn { @builtin(vertex_index) vid: u32, @location(1) uv_in: vec2<f32>, @location(0) pos_in: vec2<f32> }
struct VsOut { @location(1) col: vec3<f32>, @location(0) uv: vec2<f32>, @builtin(position) clip: vec4<f32> }
struct FsOut { @builtin(frag_depth) depth: f32, @location(1) secondary: vec4<f32>, @location(0) primary: vec4<f32> }
@vertex fn vs(i: VsIn) -> VsOut {
    return VsOut(vec3<f32>(i.uv_in, u.second.x), i.uv_in, vec4<f32>(i.pos_in, f32(i.vid), 1.0) + u.first);
}
@fragment fn fs(
    @location(0) uv: vec2<f32>,
    @builtin(front_facing) ff: bool,
    @location(1) col: vec3<f32>,
    @builtin(position) p: vec4<f32>,
) -> FsOut {
    return FsOut(p.z, vec4<f32>(col, select(0.0, 1.0, ff)), vec4<f32>(uv, p.x, 1.0));
}
"#;
    let out = compile_to_hlsl(reversed, &HlslOptions::default()).expect("reversed HLSL");
    assert_semantic_order(
        hlsl_block(&out.source, "struct VsOut {", '}'),
        &["SV_Position;", "TEXCOORD0;", "TEXCOORD1;"],
    );
    assert!(
        out.source.contains("VsOut _ctor_VsOut(float3 _a0, float2 _a1, float4 _a2)"),
        "HLSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("    _r.col = _a0;\n    _r.uv = _a1;\n    _r.clip = _a2;\n"),
        "HLSL:\n{}",
        out.source
    );
    assert_semantic_order(
        hlsl_block(&out.source, "struct VsIn {", '}'),
        &["SV_VertexID;", "LOC1;", "LOC0;"],
    );
    assert_semantic_order(
        hlsl_block(&out.source, "struct FsOut {", '}'),
        &["SV_Depth;", "SV_Target1;", "SV_Target0;"],
    );
    assert_semantic_order(
        hlsl_block(&out.source, "struct Uniforms {", '}'),
        &["second;", "first;"],
    );
    assert_semantic_order(
        hlsl_block(&out.source, "FsOut fs(", '{'),
        &["SV_Position", "TEXCOORD0", "TEXCOORD1", "SV_IsFrontFace"],
    );
    verify_hlsl_with_fxc("issue_11851_reversed", &out.source, &out.entry_points);
}

#[test]
fn paired_vertex_outputs_align_subset_and_sparse_fragment_inputs() {
    let src = r#"
const _rune_in_0: f32 = 1.0;

struct V {
    @location(1) @interpolate(flat) id: u32,
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

struct Partial {
    @location(1) @interpolate(flat) id: u32,
    @builtin(position) pos: vec4<f32>,
}

@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    return V(i, vec4<f32>(0.0, 0.0, 0.0, 1.0), vec2<f32>(0.5, 0.25));
}

@vertex fn vs_bare() -> @builtin(position) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}

@fragment fn fs_pos(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return p;
}

@fragment fn fs_uv(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, 0.0, 1.0);
}

@fragment fn fs_loc1(@location(1) @interpolate(flat) id: u32) -> @location(0) vec4<f32> {
    return vec4<f32>(f32(id), 0.0, 0.0, 1.0);
}

@fragment fn fs_loc1_ff(
    @builtin(front_facing) ff: bool,
    @location(1) @interpolate(flat) id: u32,
) -> @location(0) vec4<f32> {
    return vec4<f32>(f32(id), select(0.0, 1.0, ff), 0.0, 1.0);
}

@fragment fn fs_ff(@builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    return vec4<f32>(select(0.0, 1.0, ff), 0.0, 0.0, 1.0);
}

@fragment fn fs_empty() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0);
}

@fragment fn fs_full(v: V) -> @location(0) vec4<f32> {
    return vec4<f32>(v.uv, f32(v.id), v.pos.w);
}

@fragment fn fs_partial(p: Partial) -> @location(0) vec4<f32> {
    return vec4<f32>(p.pos.xy, f32(p.id), _rune_in_0);
}
"#;
    let module = crate::parse_and_validate(src).expect("validate paired module");
    let vs_sig = super::vertex_output_signature(&module, "vs").expect("vs signature");
    assert_eq!(vs_sig.len(), 3);
    assert_eq!(
        super::vertex_output_signature(&module, "vs_bare").expect("bare vs signature").len(),
        1
    );
    assert!(super::vertex_output_signature(&module, "fs_pos").is_none());
    assert!(super::vertex_output_signature(&module, "missing").is_none());

    let cases = [
        (
            "fs_pos",
            "float4 fs_pos(float4 p : SV_Position, float2 _rune_unused_0 : TEXCOORD0, nointerpolation uint _rune_unused_1 : TEXCOORD1) : SV_Target0 {",
        ),
        (
            "fs_uv",
            "float4 fs_uv(float4 _rune_unused_0 : SV_Position, float2 uv : TEXCOORD0, nointerpolation uint _rune_unused_1 : TEXCOORD1) : SV_Target0 {",
        ),
        (
            "fs_loc1",
            "float4 fs_loc1(float4 _rune_unused_0 : SV_Position, float2 _rune_unused_1 : TEXCOORD0, nointerpolation uint id : TEXCOORD1) : SV_Target0 {",
        ),
        (
            "fs_loc1_ff",
            "float4 fs_loc1_ff(float4 _rune_unused_0 : SV_Position, float2 _rune_unused_1 : TEXCOORD0, nointerpolation uint id : TEXCOORD1, bool ff : SV_IsFrontFace) : SV_Target0 {",
        ),
        (
            "fs_ff",
            "float4 fs_ff(float4 _rune_unused_0 : SV_Position, float2 _rune_unused_1 : TEXCOORD0, nointerpolation uint _rune_unused_2 : TEXCOORD1, bool ff : SV_IsFrontFace) : SV_Target0 {",
        ),
        ("fs_empty", "float4 fs_empty() : SV_Target0 {"),
        ("fs_full", "float4 fs_full(V v) : SV_Target0 {"),
    ];
    for (ep, expected_sig) in cases {
        let out = compile_to_hlsl(
            src,
            &HlslOptions {
                entry_point: Some(ep.to_owned()),
                vertex_outputs: Some(vs_sig.clone()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{ep}: {e}"));
        assert!(out.source.contains(expected_sig), "{ep} missing `{expected_sig}`:\n{}", out.source);
        verify_hlsl_with_fxc(&format!("paired_{ep}"), &out.source, &out.entry_points);
    }

    let partial = compile_to_hlsl(
        src,
        &HlslOptions {
            entry_point: Some("fs_partial".to_owned()),
            vertex_outputs: Some(vs_sig),
            ..Default::default()
        },
    )
    .expect("fs_partial HLSL");
    let sig = hlsl_block(&partial.source, "float4 fs_partial(", '{');
    assert_semantic_order(sig, &["SV_Position", "TEXCOORD0", "TEXCOORD1"]);
    assert!(!sig.contains("_rune_in_0"), "must avoid colliding with const _rune_in_0:\n{sig}");
    for expected in [
        "    Partial p = (Partial)0;",
        "    p.id = _rune_in_1;",
        "    p.pos = _rune_in_2;",
    ] {
        assert!(partial.source.contains(expected), "missing `{expected}`:\n{}", partial.source);
    }
    verify_hlsl_with_fxc("paired_fs_partial", &partial.source, &partial.entry_points);
}

#[test]
fn inter_stage_standalone_flattens_interleaved_struct_params() {
    let src = r#"
struct Partial {
    @location(0) a: vec2<f32>,
    @location(2) c: vec2<f32>,
}

@fragment fn fs(
    p: Partial,
    @location(1) b: f32,
    @builtin(position) pos: vec4<f32>,
) -> @location(0) vec4<f32> {
    return vec4<f32>(p.a + p.c, b, pos.w);
}
"#;
    let out = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("interleaved standalone HLSL");
    assert_semantic_order(
        hlsl_block(&out.source, "float4 fs(", '{'),
        &["SV_Position", "TEXCOORD0", "TEXCOORD1", "TEXCOORD2"],
    );
    assert!(out.source.contains("    pos.w = 1.0 / pos.w;\n"), "HLSL:\n{}", out.source);
    verify_hlsl_with_fxc("standalone_interleaved_fs", &out.source, &out.entry_points);
}

#[test]
fn fragment_position_w_emits_reciprocal_12748() {
    let repro = r#"
@vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let at = vec2<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0);
    return vec4<f32>(at, 0.5, 1.0) * 4.0;
}
@fragment fn shade(@builtin(position) at: vec4<f32>) -> @location(0) f32 {
    return at.w;
}
"#;
    let out = compile_to_hlsl(repro, &HlslOptions::default()).expect("repro #12748");
    let vs_body = hlsl_block(&out.source, "float4 corner(", '}');
    assert!(!vs_body.contains("1.0 /"), "vertex shader must not invert w:\n{vs_body}");
    let fs_body = hlsl_block(&out.source, "float shade(", '}');
    let recip = fs_body.find("    at.w = 1.0 / at.w;\n").expect("missing reciprocal in shade");
    let ret = fs_body.find("    return at.w;\n").expect("missing return in shade");
    assert!(recip < ret, "reciprocal must run before user code:\n{fs_body}");
    verify_hlsl_with_fxc("issue_12748_repro", &out.source, &out.entry_points);

    // Covers struct, aliased struct, helper reuse (no double reciprocal), escaped keyword
    // identifiers, shadowed parameter names, @invariant position, and flattened paired inputs.
    let cases = r#"
const shadowed: f32 = 1.0;

struct FragIn {
    @location(0) uv: vec2<f32>,
    @invariant @builtin(position) point: vec4<f32>,
    @location(1) @interpolate(flat) id: u32,
}
alias FsAlias = FragIn;

struct Partial {
    @location(1) @interpolate(flat) id: u32,
    @builtin(position) pos: vec4<f32>,
}

fn read_w(v: FragIn) -> f32 {
    return v.point.w + shadowed;
}

@vertex fn vs() -> FragIn {
    return FragIn(vec2<f32>(0.0, 0.0), vec4<f32>(0.0, 0.0, 0.5, 4.0), 1u);
}

@fragment fn fs_struct(inp: FsAlias) -> @location(0) f32 {
    return read_w(inp);
}

@fragment fn fs_partial(p: Partial) -> @location(0) f32 {
    return p.pos.w + f32(p.id);
}

@fragment fn fs_kw_shadow(
    @builtin(position) shadowed: vec4<f32>,
    @location(0) uv: vec2<f32>,
) -> @location(0) f32 {
    return shadowed.w + uv.x;
}

@fragment fn fs_keyword(@builtin(position) sample: vec4<f32>) -> @location(0) f32 {
    return sample.w;
}

@fragment fn fs_no_pos(@location(0) uv: vec2<f32>) -> @location(0) f32 {
    return uv.x;
}
"#;
    let whole = compile_to_hlsl(cases, &HlslOptions::default()).expect("cases #12748");
    let helper_body = hlsl_block(&whole.source, "float read_w(", '}');
    assert!(!helper_body.contains("1.0 /"), "helper must not invert w again:\n{helper_body}");
    let fs_struct = hlsl_block(&whole.source, "float fs_struct(", '}');
    assert!(
        fs_struct.contains("    inp._r_point.w = 1.0 / inp._r_point.w;\n"),
        "missing struct/alias/escaped reciprocal:\n{fs_struct}"
    );
    let fs_kw_shadow = hlsl_block(&whole.source, "float fs_kw_shadow(", '}');
    assert!(
        fs_kw_shadow.contains("    _rune_loc_shadowed_0.w = 1.0 / _rune_loc_shadowed_0.w;\n"),
        "missing shadowed param reciprocal:\n{fs_kw_shadow}"
    );
    let fs_keyword = hlsl_block(&whole.source, "float fs_keyword(", '}');
    assert!(
        fs_keyword.contains("    _r_sample.w = 1.0 / _r_sample.w;\n"),
        "missing keyword param reciprocal:\n{fs_keyword}"
    );
    let fs_no_pos = hlsl_block(&whole.source, "float fs_no_pos(", '}');
    assert!(!fs_no_pos.contains("1.0 /"), "no-position fs must not emit reciprocal:\n{fs_no_pos}");
    verify_hlsl_with_fxc("issue_12748_cases", &whole.source, &whole.entry_points);

    // Flattened paired struct input reconstructs `p.pos` before inverting `p.pos.w`, while a
    // paired fragment shader without `@builtin(position)` does not touch `_rune_unused_*`.
    let module = crate::parse_and_validate(cases).expect("validate #12748 cases");
    let vs_sig = super::vertex_output_signature(&module, "vs").expect("vs signature");
    let partial = compile_to_hlsl(
        cases,
        &HlslOptions {
            entry_point: Some("fs_partial".to_owned()),
            vertex_outputs: Some(vs_sig.clone()),
            ..Default::default()
        },
    )
    .expect("paired fs_partial #12748");
    let partial_body = hlsl_block(&partial.source, "float fs_partial(", '}');
    let assign = partial_body.find("    p.pos = _rune_in_").expect("missing flattened p.pos assign");
    let recip =
        partial_body.find("    p.pos.w = 1.0 / p.pos.w;\n").expect("missing flattened reciprocal");
    assert!(assign < recip, "reciprocal must run after struct reconstruction:\n{partial_body}");
    verify_hlsl_with_fxc("issue_12748_paired_partial", &partial.source, &partial.entry_points);

    let no_pos_paired = compile_to_hlsl(
        cases,
        &HlslOptions {
            entry_point: Some("fs_no_pos".to_owned()),
            vertex_outputs: Some(vs_sig),
            ..Default::default()
        },
    )
    .expect("paired fs_no_pos #12748");
    assert!(
        !no_pos_paired.source.contains("1.0 /"),
        "unused SV_Position placeholder must not emit reciprocal:\n{}",
        no_pos_paired.source
    );
    verify_hlsl_with_fxc(
        "issue_12748_paired_no_pos",
        &no_pos_paired.source,
        &no_pos_paired.entry_points,
    );
}
