//! Regression tests for HLSL shader I/O lowering: special-constants vertex built-ins (`#9788`)
//! and canonical inter-stage register ordering (`#11851`).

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
fn inter_stage_orders_locations_before_position_and_builtins() {
    let src = r#"
struct Uniforms {
    second: vec4<f32>,
    first: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;

struct VsIn {
    @builtin(vertex_index) vid: u32,
    @location(1) uv_in: vec2<f32>,
    @location(0) pos_in: vec2<f32>,
}

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(1) col: vec3<f32>,
    @location(0) uv: vec2<f32>,
}

struct FsOut {
    @builtin(frag_depth) depth: f32,
    @location(1) secondary: vec4<f32>,
    @location(0) primary: vec4<f32>,
}

@vertex
fn vs(i: VsIn) -> VsOut {
    return VsOut(
        vec4<f32>(i.pos_in, f32(i.vid), 1.0) + u.first,
        vec3<f32>(i.uv_in, u.second.x),
        i.uv_in,
    );
}

@fragment
fn fs(
    @location(0) uv: vec2<f32>,
    @builtin(front_facing) ff: bool,
    @builtin(position) p: vec4<f32>,
    @location(1) col: vec3<f32>,
) -> FsOut {
    let f = select(0.0, 1.0, ff);
    return FsOut(p.z, vec4<f32>(col, f), vec4<f32>(uv, p.x * 0.001, 1.0));
}
"#;

    // Whole-module emission.
    let whole = compile_to_hlsl(src, &HlslOptions::default()).expect("whole-module HLSL");
    let vs_out_struct = hlsl_block(&whole.source, "struct VsOut {", '}');
    assert_semantic_order(vs_out_struct, &["TEXCOORD0;", "TEXCOORD1;", "SV_Position;"]);
    let fs_sig = hlsl_block(&whole.source, "FsOut fs(", '{');
    assert_semantic_order(fs_sig, &["TEXCOORD0", "TEXCOORD1", "SV_Position", "SV_IsFrontFace"]);

    // Constructor keeps WGSL declaration argument order and assigns by field name.
    assert!(
        whole.source.contains("VsOut _ctor_VsOut(float4 _a0, float3 _a1, float2 _a2)"),
        "HLSL:\n{}",
        whole.source
    );
    assert!(
        whole.source.contains("    _r.clip = _a0;\n    _r.col = _a1;\n    _r.uv = _a2;\n"),
        "HLSL:\n{}",
        whole.source
    );

    // Non-inter-stage structs keep their WGSL declaration order.
    let vs_in_struct = hlsl_block(&whole.source, "struct VsIn {", '}');
    assert_semantic_order(vs_in_struct, &["SV_VertexID;", "LOC1;", "LOC0;"]);
    let fs_out_struct = hlsl_block(&whole.source, "struct FsOut {", '}');
    assert_semantic_order(fs_out_struct, &["SV_Depth;", "SV_Target1;", "SV_Target0;"]);
    let uniform_struct = hlsl_block(&whole.source, "struct Uniforms {", '}');
    assert_semantic_order(uniform_struct, &["second;", "first;"]);
    verify_hlsl_with_fxc("inter_stage_whole_module", &whole.source, &whole.entry_points);

    // Separate per-stage compilation (the DX12 pipeline creation path).
    let vs_only = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("vs".to_owned()), ..Default::default() },
    )
    .expect("vs HLSL");
    assert_semantic_order(
        hlsl_block(&vs_only.source, "struct VsOut {", '}'),
        &["TEXCOORD0;", "TEXCOORD1;", "SV_Position;"],
    );
    verify_hlsl_with_fxc("inter_stage_vs_only", &vs_only.source, &vs_only.entry_points);

    let fs_only = compile_to_hlsl(
        src,
        &HlslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("fs HLSL");
    assert_semantic_order(
        hlsl_block(&fs_only.source, "FsOut fs(", '{'),
        &["TEXCOORD0", "TEXCOORD1", "SV_Position", "SV_IsFrontFace"],
    );
    verify_hlsl_with_fxc("inter_stage_fs_only", &fs_only.source, &fs_only.entry_points);
}

#[test]
fn inter_stage_mixed_and_interleaved_fragment_struct_params() {
    // Re-orderable whole parameters: struct containing only @builtin(position) + bare @location(0).
    let whole_param_src = r#"
struct Pos {
    @builtin(position) clip: vec4<f32>,
}

@fragment
fn fs(p: Pos, @location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, p.clip.x, 1.0);
}
"#;
    let whole_param = compile_to_hlsl(
        whole_param_src,
        &HlslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("whole-param reorder HLSL");
    assert!(
        whole_param.source.contains("float4 fs(float2 uv : TEXCOORD0, Pos p) : SV_Target0 {"),
        "expected whole-parameter reorder without flattening, got:\n{}",
        whole_param.source
    );
    verify_hlsl_with_fxc(
        "inter_stage_whole_param_struct",
        &whole_param.source,
        &whole_param.entry_points,
    );

    // Interleaved struct + bare parameter: struct has position + loc 0 + loc 2 while bare param
    // has loc 1, plus alias, escaped field name, interpolation modifier, and _rune_in_0 collision.
    let interleaved_src = r#"
var<private> _rune_in_0: f32 = 1.0;

struct Partial {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) id: u32,
    @location(2) sample: vec2<f32>,
}

alias PartialAlias = Partial;

@fragment
fn fs(
    p: PartialAlias,
    @location(1) mid: f32,
    @builtin(front_facing) ff: bool,
) -> @location(0) vec4<f32> {
    let f = select(0.0, 1.0, ff);
    return vec4<f32>(p.sample, mid + f32(p.id) + p.pos.x + _rune_in_0, f);
}
"#;
    let interleaved = compile_to_hlsl(
        interleaved_src,
        &HlslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("interleaved mixed HLSL");
    let fs_sig = hlsl_block(&interleaved.source, "float4 fs(", '{');
    assert_semantic_order(
        fs_sig,
        &[
            "nointerpolation uint _rune_in_2 : TEXCOORD0",
            "float mid : TEXCOORD1",
            "float2 _rune_in_3 : TEXCOORD2",
            "precise float4 _rune_in_1 : SV_Position",
            "bool ff : SV_IsFrontFace",
        ],
    );
    assert!(
        !fs_sig.contains("_rune_in_0"),
        "flattened temp must avoid colliding with global _rune_in_0:\n{fs_sig}"
    );
    for expected in [
        "    Partial p = (Partial)0;",
        "    p.pos = _rune_in_1;",
        "    p.id = _rune_in_2;",
        "    p._r_sample = _rune_in_3;",
    ] {
        assert!(
            interleaved.source.contains(expected),
            "missing `{expected}` in HLSL:\n{}",
            interleaved.source
        );
    }
    verify_hlsl_with_fxc(
        "inter_stage_interleaved_mixed",
        &interleaved.source,
        &interleaved.entry_points,
    );

    // Two fragment input structs: one re-orderable pair (`B b, A a`) and one interleaved pair.
    let ordered_pair_src = r#"
struct A {
    @builtin(position) pos: vec4<f32>,
    @location(2) c: f32,
}

struct B {
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
}

@fragment
fn fs(a: A, b: B) -> @location(0) vec4<f32> {
    return vec4<f32>(b.a + b.b, a.c, a.pos.w);
}
"#;
    let ordered_pair = compile_to_hlsl(
        ordered_pair_src,
        &HlslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("ordered two-structs HLSL");
    assert!(
        ordered_pair.source.contains("float4 fs(B b, A a) : SV_Target0 {"),
        "expected whole-parameter reorder for non-overlapping structs:\n{}",
        ordered_pair.source
    );
    assert_semantic_order(
        hlsl_block(&ordered_pair.source, "struct A {", '}'),
        &["TEXCOORD2;", "SV_Position;"],
    );
    verify_hlsl_with_fxc(
        "inter_stage_ordered_two_structs",
        &ordered_pair.source,
        &ordered_pair.entry_points,
    );

    let interleaved_pair_src = r#"
struct A {
    @location(2) c: f32,
    @location(0) a: vec2<f32>,
}

struct B {
    @builtin(position) pos: vec4<f32>,
    @location(1) b: vec2<f32>,
}

@fragment
fn fs(a: A, b: B) -> @location(0) vec4<f32> {
    return vec4<f32>(a.a + b.b, a.c, b.pos.w);
}
"#;
    let interleaved_pair = compile_to_hlsl(
        interleaved_pair_src,
        &HlslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("interleaved two-structs HLSL");
    let pair_sig = hlsl_block(&interleaved_pair.source, "float4 fs(", '{');
    assert_semantic_order(pair_sig, &["TEXCOORD0", "TEXCOORD1", "TEXCOORD2", "SV_Position"]);
    verify_hlsl_with_fxc(
        "inter_stage_interleaved_two_structs",
        &interleaved_pair.source,
        &interleaved_pair.entry_points,
    );
}
