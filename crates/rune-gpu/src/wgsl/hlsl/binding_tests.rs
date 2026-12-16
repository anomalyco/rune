//! Regression tests for HLSL entry-point reachability pruning, sampler-heap ordinal preservation,
//! and collision-free fallback register allocation (`#8197`).

#![forbid(unsafe_code)]

use std::collections::HashSet;

use super::bindings::alloc_reg;
use super::emit_hlsl;
use crate::wgsl::ast::{Expr, Stmt};
use crate::wgsl::tests::verify_hlsl_with_fxc;
use crate::wgsl::{HlslOptions, Span, WgslStage, compile_to_hlsl, parse_and_validate};

fn assert_no_duplicate_registers(hlsl: &str) {
    let mut seen: HashSet<(char, u32, u32)> = HashSet::new();
    let has_heap = hlsl.contains("_SamplerHeap[2048] : register(s0, space0);");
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
            if has_heap
                && kind == 's'
                && space == 0
                && !line.contains("_SamplerHeap[2048]")
                && !line.contains("_SamplerCmpHeap[2048]")
            {
                assert!(
                    reg >= 4096,
                    "non-heap sampler register(s{reg}, space0) overlaps _SamplerHeap in:\n{hlsl}"
                );
            }
        }
    }
}

#[test]
fn issue_8197_multi_entry_prunes_unused_global_and_helper() {
    let src = r#"
@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(0) var tex_b: texture_2d<f32>;

fn sample_paged(coord: vec2<i32>) -> vec4<f32> {
    return textureLoad(tex_b, coord, 0);
}

@fragment
fn fs_direct(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex_a, vec2<i32>(pos.xy), 0);
}

@fragment
fn fs_paged(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    return textureLoad(tex_a, coord, 0) * sample_paged(coord);
}
"#;
    let mut direct_opts =
        HlslOptions { entry_point: Some("fs_direct".to_owned()), ..Default::default() };
    direct_opts.resource_map.insert((0, 0), (0, 0));
    let direct = compile_to_hlsl(src, &direct_opts).expect("compile fs_direct");
    assert_eq!(direct.entry_points, vec![("fs_direct".to_owned(), WgslStage::Fragment, "ps_5_1")]);
    assert!(
        direct.source.contains("Texture2D<float4> tex_a : register(t0, space0);"),
        "HLSL:\n{}",
        direct.source
    );
    assert!(!direct.source.contains("tex_b"), "HLSL:\n{}", direct.source);
    assert!(!direct.source.contains("sample_paged"), "HLSL:\n{}", direct.source);
    assert!(!direct.source.contains("fs_paged"), "HLSL:\n{}", direct.source);
    assert_no_duplicate_registers(&direct.source);
    verify_hlsl_with_fxc("issue_8197_fs_direct", &direct.source, &direct.entry_points);

    // Compiling fs_paged with the same group-0-only map keeps sample_paged and allocates tex_b
    // past the already-claimed t0 slot.
    let mut paged_opts =
        HlslOptions { entry_point: Some("fs_paged".to_owned()), ..Default::default() };
    paged_opts.resource_map.insert((0, 0), (0, 0));
    let paged = compile_to_hlsl(src, &paged_opts).expect("compile fs_paged");
    assert!(
        paged.source.contains("Texture2D<float4> tex_a : register(t0, space0);"),
        "HLSL:\n{}",
        paged.source
    );
    assert!(
        paged.source.contains("Texture2D<float4> tex_b : register(t1, space0);"),
        "HLSL:\n{}",
        paged.source
    );
    assert!(paged.source.contains("sample_paged"), "HLSL:\n{}", paged.source);
    assert_no_duplicate_registers(&paged.source);
    verify_hlsl_with_fxc("issue_8197_fs_paged", &paged.source, &paged.entry_points);
}

#[test]
fn partial_resource_map_avoids_collisions_across_all_register_classes() {
    let src = r#"
struct BoxVec { v: vec4<f32> }

@group(0) @binding(0) var<uniform> u_mapped: BoxVec;
@group(0) @binding(1) var tex_mapped: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> ro_mapped: array<f32>;
@group(0) @binding(3) var s_heap: sampler;
@group(0) @binding(4) var<storage, read_write> rw_mapped: array<f32>;

@group(1) @binding(0) var<uniform> u_unmapped: BoxVec;
@group(1) @binding(1) var tex_unmapped: texture_2d<f32>;
@group(1) @binding(2) var<storage, read> ro_unmapped: array<f32>;
@group(1) @binding(3) var<storage, read_write> rw_unmapped: array<f32>;
@group(1) @binding(4) var img_unmapped: texture_storage_2d<rgba8unorm, write>;
@group(1) @binding(5) var s_unmapped: sampler;

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) id: vec3<u32>) {
    let uv = vec2<f32>(0.5, 0.5);
    let a = textureSampleLevel(tex_mapped, s_heap, uv, 0.0);
    let b = textureSampleLevel(tex_unmapped, s_unmapped, uv, 0.0);
    let s = ro_mapped[0u] + ro_unmapped[0u];
    let c = a + b + u_mapped.v + u_unmapped.v + vec4<f32>(s, s, s, s);
    rw_mapped[0u] = c.x;
    rw_unmapped[0u] = c.y;
    textureStore(img_unmapped, vec2<i32>(id.xy), c);
}
"#;
    let mut opts = HlslOptions::default();
    opts.resource_map.insert((0, 0), (0, 0));
    opts.resource_map.insert((0, 1), (0, 0));
    opts.resource_map.insert((0, 2), (0, 2));
    opts.resource_map.insert((0, 4), (0, 0));
    opts.sampler_index_buffers.insert(0, (0, 1));

    let hlsl = compile_to_hlsl(src, &opts).expect("compile partial resource_map");
    for expected in [
        "cbuffer _U_u_mapped : register(b0, space0)",
        "cbuffer _U_u_unmapped : register(b1, space0)",
        "StructuredBuffer<uint> _SamplerIdx_0 : register(t1, space0);",
        "Texture2D<float4> tex_mapped : register(t0, space0);",
        "ByteAddressBuffer ro_mapped : register(t2, space0);",
        "Texture2D<float4> tex_unmapped : register(t3, space0);",
        "ByteAddressBuffer ro_unmapped : register(t4, space0);",
        "RWByteAddressBuffer rw_mapped : register(u0, space0);",
        "RWByteAddressBuffer rw_unmapped : register(u1, space0);",
        "RWTexture2D<float4> img_unmapped : register(u2, space0);",
        "#define s_heap _SamplerHeap[_SamplerIdx_0[0]]",
        "SamplerState s_unmapped : register(s0, space1);",
    ] {
        assert!(hlsl.source.contains(expected), "missing `{expected}` in:\n{}", hlsl.source);
    }
    assert!(!hlsl.source.contains("_SamplerIdx_1"), "HLSL:\n{}", hlsl.source);
    assert_no_duplicate_registers(&hlsl.source);
    verify_hlsl_with_fxc("partial_resource_map_all_classes", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn sampler_ordinal_preserved_and_space0_fallback_skips_heap() {
    let ordinal_src = r#"
@group(0) @binding(0) var s0: sampler;
@group(0) @binding(1) var s1: sampler;
@group(0) @binding(2) var tex: texture_2d<f32>;

@fragment
fn fs_other() -> @location(0) vec4<f32> {
    return textureSample(tex, s0, vec2<f32>(0.5, 0.5));
}

@fragment
fn fs_keep() -> @location(0) vec4<f32> {
    return textureSample(tex, s1, vec2<f32>(0.5, 0.5));
}
"#;
    let mut ord_opts =
        HlslOptions { entry_point: Some("fs_keep".to_owned()), ..Default::default() };
    ord_opts.resource_map.insert((0, 0), (0, 0));
    ord_opts.resource_map.insert((0, 1), (0, 1));
    ord_opts.resource_map.insert((0, 2), (0, 0));
    ord_opts.sampler_index_buffers.insert(0, (0, 1));
    let ord = compile_to_hlsl(ordinal_src, &ord_opts).expect("compile fs_keep");
    assert!(!ord.source.contains("#define s0"), "HLSL:\n{}", ord.source);
    assert!(
        ord.source.contains("#define s1 _SamplerHeap[_SamplerIdx_0[1]]"),
        "HLSL:\n{}",
        ord.source
    );
    assert_no_duplicate_registers(&ord.source);
    verify_hlsl_with_fxc("sampler_ordinal_preserved", &ord.source, &ord.entry_points);

    let heap_skip_src = r#"
@group(0) @binding(0) var s_direct: sampler;
@group(1) @binding(0) var s_heap: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.5, 0.5);
    return textureSample(tex, s_direct, uv) + textureSample(tex, s_heap, uv);
}
"#;
    let mut skip_opts =
        HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    skip_opts.resource_map.insert((0, 1), (0, 0));
    skip_opts.sampler_index_buffers.insert(1, (0, 1));
    let skip = compile_to_hlsl(heap_skip_src, &skip_opts).expect("compile space0 sampler skip");
    assert!(
        skip.source.contains("SamplerState s_direct : register(s4096, space0);"),
        "HLSL:\n{}",
        skip.source
    );
    assert!(!skip.source.contains("_SamplerIdx_0"), "HLSL:\n{}", skip.source);
    assert!(
        skip.source.contains("#define s_heap _SamplerHeap[_SamplerIdx_1[0]]"),
        "HLSL:\n{}",
        skip.source
    );
    assert_no_duplicate_registers(&skip.source);
    verify_hlsl_with_fxc("space0_sampler_skips_heap", &skip.source, &skip.entry_points);

    let cmp_src = r#"
@group(0) @binding(0) var s_cmp: sampler_comparison;
@group(1) @binding(0) var s_heap: sampler;
@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 1.0, 1.0, 1.0); }
"#;
    let mut cmp_opts = HlslOptions::default();
    cmp_opts.sampler_index_buffers.insert(1, (0, 1));
    cmp_opts.resource_map.insert((9, 9), (0, 4096));
    let cmp = compile_to_hlsl(cmp_src, &cmp_opts).expect("compile comparison sampler fallback");
    assert!(
        cmp.source.contains("SamplerComparisonState s_cmp : register(s4097, space0);"),
        "HLSL:\n{}",
        cmp.source
    );
    assert!(!cmp.source.contains("_SamplerIdx_0"), "HLSL:\n{}", cmp.source);
    assert_no_duplicate_registers(&cmp.source);
}

#[test]
fn shadowed_locals_do_not_pull_in_unrelated_globals() {
    let src = r#"
struct BoxVec { v: vec4<f32> }

@group(0) @binding(0) var<uniform> g_used: BoxVec;
@group(1) @binding(0) var<uniform> g_param: BoxVec;
@group(1) @binding(1) var<uniform> g_let: BoxVec;
@group(1) @binding(2) var<uniform> g_for: BoxVec;
@group(1) @binding(3) var<uniform> g_block: BoxVec;

fn use_param(g_param: vec4<f32>) -> vec4<f32> {
    return g_param;
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let g_let = use_param(g_used.v);
    var acc = 0.0;
    for (var g_for = 0u; g_for < 2u; g_for++) {
        acc += f32(g_for);
    }
    {
        let g_block = 2.0;
        acc += g_block;
    }
    return g_let + vec4<f32>(acc, 0.0, 0.0, 0.0);
}
"#;
    let opts = HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let hlsl = compile_to_hlsl(src, &opts).expect("compile shadowed locals");
    assert!(hlsl.source.contains("cbuffer _U_g_used"), "HLSL:\n{}", hlsl.source);
    for omitted in ["cbuffer _U_g_param", "cbuffer _U_g_let", "cbuffer _U_g_for", "cbuffer _U_g_block"]
    {
        assert!(!hlsl.source.contains(omitted), "unexpected `{omitted}` in:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("shadowed_locals", &hlsl.source, &hlsl.entry_points);

    // Initializer runs before inserting the new local, and inner block shadows pop on exit.
    let init_src = r#"
struct BoxVec { v: vec4<f32> }
@group(0) @binding(0) var<uniform> g_init: BoxVec;
@group(0) @binding(1) var<uniform> g_after: BoxVec;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    var acc = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    let g_init = g_init.v;
    {
        let g_after = vec4<f32>(1.0, 1.0, 1.0, 1.0);
        acc += g_after;
    }
    return acc + g_init + g_after.v;
}
"#;
    let init_hlsl = compile_to_hlsl(init_src, &opts).expect("compile shadow init/exit");
    assert!(init_hlsl.source.contains("cbuffer _U_g_init"), "HLSL:\n{}", init_hlsl.source);
    assert!(init_hlsl.source.contains("cbuffer _U_g_after"), "HLSL:\n{}", init_hlsl.source);
    assert!(
        init_hlsl.source.contains("const float4 _rune_loc_g_init_0 = g_init.v;"),
        "HLSL:\n{}",
        init_hlsl.source
    );
    verify_hlsl_with_fxc("shadowed_init_and_exit", &init_hlsl.source, &init_hlsl.entry_points);
}

#[test]
fn immediates_and_unmatched_resource_map_reserve_registers() {
    let imm_src = r#"
struct BoxVec { v: vec4<f32> }
var<immediate> imm: BoxVec;
@group(0) @binding(0) var<uniform> u0: BoxVec;
@group(1) @binding(0) var<uniform> u_extra: BoxVec;

@fragment
fn fs_imm() -> @location(0) vec4<f32> {
    return imm.v + u0.v + u_extra.v;
}

@fragment
fn fs_no_imm() -> @location(0) vec4<f32> {
    return u0.v;
}
"#;
    let mut with_imm =
        HlslOptions { entry_point: Some("fs_imm".to_owned()), ..Default::default() };
    with_imm.resource_map.insert((0, 0), (1, 1));
    let out_imm = compile_to_hlsl(imm_src, &with_imm).expect("compile fs_imm");
    assert!(out_imm.source.contains("cbuffer _Imm_imm : register(b0, space0)"));
    assert!(out_imm.source.contains("cbuffer _U_u0 : register(b1, space1)"));
    assert!(out_imm.source.contains("cbuffer _U_u_extra : register(b2, space1)"));
    assert_no_duplicate_registers(&out_imm.source);
    verify_hlsl_with_fxc("immediates_advance_cbv", &out_imm.source, &out_imm.entry_points);

    let without_imm = HlslOptions {
        entry_point: Some("fs_no_imm".to_owned()),
        immediates_register: Some((0, 0)),
        ..Default::default()
    };
    let out_no_imm = compile_to_hlsl(imm_src, &without_imm).expect("compile fs_no_imm");
    assert!(!out_no_imm.source.contains("_Imm_imm"), "HLSL:\n{}", out_no_imm.source);
    assert!(
        out_no_imm.source.contains("cbuffer _U_u0 : register(b1, space0)"),
        "HLSL:\n{}",
        out_no_imm.source
    );
    verify_hlsl_with_fxc("immediates_pruned_still_reserves", &out_no_imm.source, &out_no_imm.entry_points);

    let unmatched_src = r#"
struct BoxVec { v: vec4<f32> }
@group(0) @binding(0) var<uniform> u0: BoxVec;
@group(0) @binding(1) var t0: texture_2d<f32>;
@group(0) @binding(2) var s0: sampler;
@group(0) @binding(3) var<storage, read_write> rw0: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let c = textureSampleLevel(t0, s0, vec2<f32>(0.5, 0.5), 0.0) + u0.v;
    rw0[0u] = c.x;
}
"#;
    let mut unmatched_opts = HlslOptions::default();
    unmatched_opts.resource_map.insert((7, 7), (0, 0));
    let unmatched = compile_to_hlsl(unmatched_src, &unmatched_opts).expect("compile unmatched");
    for expected in [
        "cbuffer _U_u0 : register(b1, space0)",
        "Texture2D<float4> t0 : register(t1, space0);",
        "SamplerState s0 : register(s1, space0);",
        "RWByteAddressBuffer rw0 : register(u1, space0);",
    ] {
        assert!(unmatched.source.contains(expected), "missing `{expected}` in:\n{}", unmatched.source);
    }
    assert_no_duplicate_registers(&unmatched.source);
    verify_hlsl_with_fxc("unmatched_resource_map", &unmatched.source, &unmatched.entry_points);
}

#[test]
fn unknown_entry_cyclic_ast_and_mat_cx2_preservation() {
    let src = r#"
@group(0) @binding(0) var tex_used: texture_2d<f32>;
@group(1) @binding(0) var tex_dead: texture_2d<f32>;
fn cycle_a() -> vec4<f32> { return textureLoad(tex_used, vec2<i32>(0, 0), 0); }
fn cycle_b() -> vec4<f32> { return cycle_a(); }
fn dead_fn() -> vec4<f32> { return textureLoad(tex_dead, vec2<i32>(0, 0), 0); }
@fragment fn fs_main() -> @location(0) vec4<f32> { return cycle_b(); }
"#;
    for missing in ["does_not_exist", "cycle_a"] {
        let opts = HlslOptions { entry_point: Some(missing.to_owned()), ..Default::default() };
        let out = compile_to_hlsl(src, &opts).expect("unknown entry point should not panic");
        assert!(out.entry_points.is_empty());
        assert!(!out.source.contains("tex_used"));
        assert!(!out.source.contains("cycle_a"));
        assert!(!out.source.contains("fs_main"));
    }

    let mut module = parse_and_validate(src).expect("validate cycle fixture");
    if let Some(decl) = module.ast.functions.iter_mut().find(|f| f.name == "cycle_a") {
        decl.body.insert(
            0,
            Stmt::PhonyAssign {
                rhs: Expr::Call {
                    callee: "cycle_b".to_owned(),
                    template_args: Vec::new(),
                    args: Vec::new(),
                },
                span: Span::default(),
            },
        );
    }
    let mut cyc_opts =
        HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    cyc_opts.resource_map.insert((0, 0), (0, 0));
    let cyc = emit_hlsl(&module, &cyc_opts).expect("emit cyclic AST");
    assert!(cyc.source.contains("Texture2D<float4> tex_used : register(t0, space0);"));
    assert!(!cyc.source.contains("tex_dead"));
    assert!(!cyc.source.contains("dead_fn"));

    let mat_src = r#"
@group(0) @binding(0) var<uniform> u_mapped: vec4<f32>;
@group(1) @binding(0) var<uniform> u_mat: mat3x2<f32>;
@group(1) @binding(1) var<storage, read_write> dead_mats: mat4x4<f32>;
var<private> dead_priv: f32;

@fragment
fn fs_mat() -> @location(0) vec4<f32> {
    let p = u_mat * vec3<f32>(1.0, 2.0, 3.0);
    return vec4<f32>(p, u_mapped.x, 1.0);
}

@compute @workgroup_size(1)
fn cs_dead() {
    dead_priv = 1.0;
    dead_mats[0u] = vec4<f32>(dead_priv, 0.0, 0.0, 0.0);
}
"#;
    let mut mat_opts =
        HlslOptions { entry_point: Some("fs_mat".to_owned()), ..Default::default() };
    mat_opts.resource_map.insert((0, 0), (0, 0));
    let mat = compile_to_hlsl(mat_src, &mat_opts).expect("compile mat3x2 uniform");
    assert!(mat.source.contains("cbuffer _U_u_mapped : register(b0, space0)"));
    assert!(
        mat.source.contains(
            "cbuffer _U_u_mat : register(b1, space0) { float2 _rune_g_u_mat_col0; float2 _rune_g_u_mat_col1; float2 _rune_g_u_mat_col2; };"
        ),
        "HLSL:\n{}",
        mat.source
    );
    assert!(!mat.source.contains("dead_mats"), "HLSL:\n{}", mat.source);
    assert!(!mat.source.contains("dead_priv"), "HLSL:\n{}", mat.source);
    assert!(!mat.source.contains("_rune_store_mat4x4"), "HLSL:\n{}", mat.source);
    assert_no_duplicate_registers(&mat.source);
    verify_hlsl_with_fxc("mat_cx2_and_pruned_storage", &mat.source, &mat.entry_points);
}

#[test]
fn immediate_default_skips_occupied_b0_and_explicit_collision_errors() {
    let src = r#"
struct BoxVec { v: vec4<f32> }
var<immediate> imm: BoxVec;
@group(0) @binding(0) var<uniform> u0: BoxVec;
@group(1) @binding(0) var<uniform> u_extra: BoxVec;

@fragment
fn fs_all() -> @location(0) vec4<f32> {
    return imm.v + u0.v + u_extra.v;
}

@fragment
fn fs_imm_only() -> @location(0) vec4<f32> {
    return imm.v;
}
"#;
    // Default immediates_register skips b0, space0 already claimed by u0 in resource_map.
    let mut default_opts =
        HlslOptions { entry_point: Some("fs_all".to_owned()), ..Default::default() };
    default_opts.resource_map.insert((0, 0), (0, 0));
    let out = compile_to_hlsl(src, &default_opts).expect("compile immediate skipping b0");
    assert!(
        out.source.contains("cbuffer _Imm_imm : register(b1, space0)"),
        "HLSL:\n{}",
        out.source
    );
    assert!(out.source.contains("cbuffer _U_u0 : register(b0, space0)"), "HLSL:\n{}", out.source);
    assert!(
        out.source.contains("cbuffer _U_u_extra : register(b1, space1)"),
        "HLSL:\n{}",
        out.source
    );
    assert_no_duplicate_registers(&out.source);
    verify_hlsl_with_fxc("immediate_skips_occupied_b0", &out.source, &out.entry_points);

    // Explicit immediates_register colliding with a reachable explicit uniform fails cleanly.
    let mut conflict_opts = HlslOptions {
        entry_point: Some("fs_all".to_owned()),
        immediates_register: Some((0, 0)),
        ..Default::default()
    };
    conflict_opts.resource_map.insert((0, 0), (0, 0));
    let err = compile_to_hlsl(src, &conflict_opts)
        .expect_err("explicit immediates collision with reachable uniform must fail");
    assert!(err.message.contains("immediates_register"), "unexpected error: {err}");

    // Same explicit immediates_register succeeds when the colliding uniform is pruned.
    let mut pruned_opts = HlslOptions {
        entry_point: Some("fs_imm_only".to_owned()),
        immediates_register: Some((0, 0)),
        ..Default::default()
    };
    pruned_opts.resource_map.insert((0, 0), (0, 0));
    let pruned = compile_to_hlsl(src, &pruned_opts).expect("pruned uniform does not collide");
    assert!(
        pruned.source.contains("cbuffer _Imm_imm : register(b0, space0)"),
        "HLSL:\n{}",
        pruned.source
    );
    assert!(!pruned.source.contains("_U_u0"), "HLSL:\n{}", pruned.source);
    assert_no_duplicate_registers(&pruned.source);
    verify_hlsl_with_fxc("immediate_explicit_pruned_uniform", &pruned.source, &pruned.entry_points);
}

#[test]
fn explicit_direct_sampler_heap_collision_errors_and_register_exhaustion_fails() {
    let src = r#"
@group(0) @binding(0) var s_direct: sampler;
@group(1) @binding(0) var s_heap: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;

@fragment
fn fs_both() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.5, 0.5);
    return textureSample(tex, s_direct, uv) + textureSample(tex, s_heap, uv);
}

@fragment
fn fs_heap_only() -> @location(0) vec4<f32> {
    return textureSample(tex, s_heap, vec2<f32>(0.5, 0.5));
}
"#;
    for bad_reg in [0u32, 4095u32] {
        let mut opts =
            HlslOptions { entry_point: Some("fs_both".to_owned()), ..Default::default() };
        opts.sampler_index_buffers.insert(1, (0, 1));
        opts.resource_map.insert((0, 1), (0, 0));
        opts.resource_map.insert((0, 0), (0, bad_reg));
        let err = compile_to_hlsl(src, &opts)
            .expect_err("explicit direct sampler inside s0..s4095 must fail when heap is active");
        assert!(err.message.contains("_SamplerHeap"), "unexpected error: {err}");
    }

    for (slot, expected) in [
        ((0, 4096), "SamplerState s_direct : register(s4096, space0);"),
        ((1, 0), "SamplerState s_direct : register(s0, space1);"),
    ] {
        let mut opts =
            HlslOptions { entry_point: Some("fs_both".to_owned()), ..Default::default() };
        opts.sampler_index_buffers.insert(1, (0, 1));
        opts.resource_map.insert((0, 1), (0, 0));
        opts.resource_map.insert((0, 0), slot);
        let ok = compile_to_hlsl(src, &opts).expect("disjoint explicit direct sampler succeeds");
        assert!(ok.source.contains(expected), "missing `{expected}` in:\n{}", ok.source);
        assert_no_duplicate_registers(&ok.source);
        verify_hlsl_with_fxc("explicit_direct_sampler_disjoint", &ok.source, &ok.entry_points);
    }

    let mut pruned_opts =
        HlslOptions { entry_point: Some("fs_heap_only".to_owned()), ..Default::default() };
    pruned_opts.sampler_index_buffers.insert(1, (0, 1));
    pruned_opts.resource_map.insert((0, 1), (0, 0));
    pruned_opts.resource_map.insert((0, 0), (0, 0));
    let pruned = compile_to_hlsl(src, &pruned_opts).expect("pruned direct sampler is ignored");
    assert!(!pruned.source.contains("s_direct"), "HLSL:\n{}", pruned.source);

    // Register space advances via checked_add and returns Err rather than wrapping to (0, 0).
    let mut occ = HashSet::from([(0u32, u32::MAX)]);
    let mut cur = Some((0u32, u32::MAX));
    assert_eq!(alloc_reg(&mut cur, &mut occ, 't').expect("carry into space 1"), (1, 0));

    let mut occ_end = HashSet::new();
    let mut cur_end = Some((u32::MAX, u32::MAX));
    assert_eq!(
        alloc_reg(&mut cur_end, &mut occ_end, 'b').expect("final slot allocated once"),
        (u32::MAX, u32::MAX)
    );
    let err = alloc_reg(&mut cur_end, &mut occ_end, 'b').expect_err("exhausted space must error");
    assert!(err.message.contains("exhausted"), "unexpected error: {err}");
}

#[test]
fn raw_storage_self_init_and_post_if_shadowing_preserve_loads() {
    let self_init_src = r#"
@group(0) @binding(0) var<storage, read> s: array<f32>;
@group(0) @binding(1) var<storage, read_write> out_buf: array<f32>;

@compute @workgroup_size(1)
fn cs_let() {
    let s = s[0u];
    out_buf[0u] = s;
}

@compute @workgroup_size(1)
fn cs_var() {
    var s = s[1u];
    out_buf[0u] = s;
}

@compute @workgroup_size(1)
fn cs_arr() {
    let s = array<f32, 1>(s[0u]);
    out_buf[0u] = s[0u];
}

@compute @workgroup_size(1)
fn cs_reserved() {
    let s = s[0u];
    let _rune_loc_s_0 = 4.0;
    out_buf[0u] = s + _rune_loc_s_0;
}
"#;
    let out = compile_to_hlsl(self_init_src, &HlslOptions::default()).expect("compile self-init");
    assert!(
        out.source.contains("const float _rune_loc_s_0 = asfloat(s.Load(((uint)(0u) * 4u)));"),
        "missing renamed raw-buffer load in `let s = s[0u]`:\n{}",
        out.source
    );
    assert!(
        out.source.contains("float _rune_loc_s_0 = asfloat(s.Load(((uint)(1u) * 4u)));"),
        "missing renamed raw-buffer load in `var s = s[1u]`:\n{}",
        out.source
    );
    assert!(
        out.source
            .contains("const float _rune_loc_s_0[1] = { asfloat(s.Load(((uint)(0u) * 4u))) };"),
        "missing renamed raw-buffer load in array self-init:\n{}",
        out.source
    );
    assert!(
        out.source.contains("out_buf.Store(((uint)(0u) * 4u), asuint(_rune_loc_s_0[0u]));"),
        "local array read after self-init should use renamed local array:\n{}",
        out.source
    );
    assert!(
        out.source.contains("const float _rune_loc_s_1 = asfloat(s.Load(((uint)(0u) * 4u)));"),
        "pre-reserved user local `_rune_loc_s_0` must advance rename counter:\n{}",
        out.source
    );
    assert!(
        out.source
            .contains("out_buf.Store(((uint)(0u) * 4u), asuint((_rune_loc_s_1 + _rune_loc_s_0)));"),
        "HLSL:\n{}",
        out.source
    );
    verify_hlsl_with_fxc("raw_storage_self_init", &out.source, &out.entry_points);

    let scoped_src = r#"
@group(0) @binding(0) var<storage, read> s: array<f32>;
@group(0) @binding(1) var<storage, read_write> out_buf: array<f32>;

@compute @workgroup_size(1)
fn cs_scoped(@builtin(global_invocation_id) id: vec3<u32>) {
    var acc = 0.0;
    if (id.x == 0u) {
        let s = 2.0;
        acc += s;
    } else {
        let s = array<f32, 1>(3.0);
        acc += s[0u];
    }
    for (var s = 0u; s < 1u; s++) {
        acc += f32(s);
    }
    acc += s[0u];
    out_buf[0u] = acc;
}
"#;
    let scoped = compile_to_hlsl(scoped_src, &HlslOptions::default()).expect("compile scoped");
    assert!(
        scoped.source.contains("acc += asfloat(s.Load(((uint)(0u) * 4u)));"),
        "raw-buffer load after shadowing if/else/for must be restored:\n{}",
        scoped.source
    );
    assert!(scoped.source.contains("acc += _rune_loc_s_0;"), "HLSL:\n{}", scoped.source);
    assert!(scoped.source.contains("acc += _rune_loc_s_1[0u];"), "HLSL:\n{}", scoped.source);
    verify_hlsl_with_fxc("raw_storage_post_if_shadowing", &scoped.source, &scoped.entry_points);
}

#[test]
fn disjoint_sampler_aliases_share_heap_ordinal_and_skip_shadowed_slots() {
    let alias_src = r#"
@group(0) @binding(0) var s_a: sampler;
@group(0) @binding(0) var s_b: sampler;
@group(0) @binding(1) var s_extra: sampler;
@group(0) @binding(2) var tex: texture_2d<f32>;

@fragment
fn fs_a() -> @location(0) vec4<f32> {
    return textureSample(tex, s_a, vec2<f32>(0.5, 0.5));
}

@fragment
fn fs_b() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.5, 0.5);
    return textureSample(tex, s_b, uv) + textureSample(tex, s_extra, uv);
}
"#;
    let mut opts_a = HlslOptions { entry_point: Some("fs_a".to_owned()), ..Default::default() };
    opts_a.resource_map.insert((0, 2), (0, 0));
    opts_a.sampler_index_buffers.insert(0, (0, 1));
    let out_a = compile_to_hlsl(alias_src, &opts_a).expect("compile fs_a");
    assert!(
        out_a.source.contains("#define s_a _SamplerHeap[_SamplerIdx_0[0]]"),
        "HLSL:\n{}",
        out_a.source
    );
    assert!(!out_a.source.contains("#define s_b"), "HLSL:\n{}", out_a.source);
    assert!(!out_a.source.contains("#define s_extra"), "HLSL:\n{}", out_a.source);
    assert_no_duplicate_registers(&out_a.source);
    verify_hlsl_with_fxc("disjoint_sampler_alias_fs_a", &out_a.source, &out_a.entry_points);

    let opts_b = HlslOptions { entry_point: Some("fs_b".to_owned()), ..opts_a };
    let out_b = compile_to_hlsl(alias_src, &opts_b).expect("compile fs_b");
    assert!(
        out_b.source.contains("#define s_b _SamplerHeap[_SamplerIdx_0[0]]"),
        "aliased sampler must reuse ordinal 0:\n{}",
        out_b.source
    );
    assert!(
        out_b.source.contains("#define s_extra _SamplerHeap[_SamplerIdx_0[1]]"),
        "following sampler must keep ordinal 1:\n{}",
        out_b.source
    );
    assert!(!out_b.source.contains("#define s_a"), "HLSL:\n{}", out_b.source);
    assert_no_duplicate_registers(&out_b.source);
    verify_hlsl_with_fxc("disjoint_sampler_alias_fs_b", &out_b.source, &out_b.entry_points);

    // An unreachable sampler at (0, 0) shadowed by a reachable non-sampler on the same slot
    // must not shift fs_b's sampler at (0, 1) past its single-slot sampler index buffer.
    let cross_src = r#"
@group(0) @binding(0) var s_a: sampler;
@group(0) @binding(0) var tex_b: texture_2d<f32>;
@group(0) @binding(1) var s_b: sampler;
@group(0) @binding(2) var tex_a: texture_2d<f32>;

@fragment
fn fs_a() -> @location(0) vec4<f32> {
    return textureSample(tex_a, s_a, vec2<f32>(0.5, 0.5));
}

@fragment
fn fs_b() -> @location(0) vec4<f32> {
    return textureSample(tex_b, s_b, vec2<f32>(0.5, 0.5));
}
"#;
    let mut cross_a = HlslOptions { entry_point: Some("fs_a".to_owned()), ..Default::default() };
    cross_a.resource_map.insert((0, 2), (0, 0));
    cross_a.sampler_index_buffers.insert(0, (0, 1));
    let out_ca = compile_to_hlsl(cross_src, &cross_a).expect("compile cross fs_a");
    assert!(
        out_ca.source.contains("#define s_a _SamplerHeap[_SamplerIdx_0[0]]"),
        "HLSL:\n{}",
        out_ca.source
    );
    assert_no_duplicate_registers(&out_ca.source);
    verify_hlsl_with_fxc("disjoint_sampler_cross_fs_a", &out_ca.source, &out_ca.entry_points);

    let mut cross_b = HlslOptions { entry_point: Some("fs_b".to_owned()), ..Default::default() };
    cross_b.resource_map.insert((0, 0), (0, 0));
    cross_b.sampler_index_buffers.insert(0, (0, 1));
    let out_cb = compile_to_hlsl(cross_src, &cross_b).expect("compile cross fs_b");
    assert!(
        out_cb.source.contains("#define s_b _SamplerHeap[_SamplerIdx_0[0]]"),
        "shadowed unreachable sampler must not bump s_b to ordinal 1:\n{}",
        out_cb.source
    );
    assert!(!out_cb.source.contains("#define s_a"), "HLSL:\n{}", out_cb.source);
    assert_no_duplicate_registers(&out_cb.source);
    verify_hlsl_with_fxc("disjoint_sampler_cross_fs_b", &out_cb.source, &out_cb.entry_points);
}

#[test]
fn occupied_registers_ignores_unreachable_aliased_bindings() {
    let src = r#"
struct BoxVec { v: vec4<f32> }

@group(0) @binding(0) var<uniform> u_b: BoxVec;
@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(0) var tex_b: texture_2d<f32>;
@group(1) @binding(1) var<uniform> u_b_extra: BoxVec;
@group(1) @binding(2) var<uniform> u_a_extra: BoxVec;

@fragment
fn fs_a(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex_a, vec2<i32>(pos.xy), 0) + u_a_extra.v;
}

@fragment
fn fs_b(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return u_b.v + u_b_extra.v + textureLoad(tex_b, vec2<i32>(pos.xy), 0);
}

@fragment
fn fs_c(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return u_b_extra.v + textureLoad(tex_b, vec2<i32>(pos.xy), 0);
}
"#;
    // tex_a is declared after u_b on (0, 0); compiling fs_b must reserve b0 (not t0) for (0, 0).
    let mut opts_b = HlslOptions { entry_point: Some("fs_b".to_owned()), ..Default::default() };
    opts_b.resource_map.insert((0, 0), (0, 0));
    let out_b = compile_to_hlsl(src, &opts_b).expect("compile fs_b");
    for expected in [
        "cbuffer _U_u_b : register(b0, space0)",
        "Texture2D<float4> tex_b : register(t0, space0);",
        "cbuffer _U_u_b_extra : register(b1, space0)",
    ] {
        assert!(out_b.source.contains(expected), "missing `{expected}` in:\n{}", out_b.source);
    }
    assert!(!out_b.source.contains("tex_a"), "HLSL:\n{}", out_b.source);
    assert_no_duplicate_registers(&out_b.source);
    verify_hlsl_with_fxc("occupied_regs_alias_fs_b", &out_b.source, &out_b.entry_points);

    // Compiling fs_a reserves t0 (not b0) for (0, 0), leaving b0 free for unmapped u_a_extra.
    let opts_a = HlslOptions { entry_point: Some("fs_a".to_owned()), ..opts_b };
    let out_a = compile_to_hlsl(src, &opts_a).expect("compile fs_a");
    for expected in [
        "Texture2D<float4> tex_a : register(t0, space0);",
        "cbuffer _U_u_a_extra : register(b0, space0)",
    ] {
        assert!(out_a.source.contains(expected), "missing `{expected}` in:\n{}", out_a.source);
    }
    assert!(!out_a.source.contains("_U_u_b"), "HLSL:\n{}", out_a.source);
    assert_no_duplicate_registers(&out_a.source);
    verify_hlsl_with_fxc("occupied_regs_alias_fs_a", &out_a.source, &out_a.entry_points);

    // Compiling fs_c (which does not reach (0, 0)) skips the declared-but-unreachable (0, 0) map
    // entry while still reserving truly undeclared external resource_map entries across classes.
    let opts_c = HlslOptions { entry_point: Some("fs_c".to_owned()), ..opts_a };
    let out_c = compile_to_hlsl(src, &opts_c).expect("compile fs_c");
    assert!(out_c.source.contains("Texture2D<float4> tex_b : register(t0, space0);"));
    assert!(out_c.source.contains("cbuffer _U_u_b_extra : register(b0, space0)"));
    assert_no_duplicate_registers(&out_c.source);
    verify_hlsl_with_fxc("occupied_regs_pruned_fs_c", &out_c.source, &out_c.entry_points);

    let mut opts_ext = opts_c;
    opts_ext.resource_map.insert((7, 7), (0, 0));
    let out_ext = compile_to_hlsl(src, &opts_ext).expect("compile fs_c with external map entry");
    assert!(out_ext.source.contains("Texture2D<float4> tex_b : register(t1, space0);"));
    assert!(out_ext.source.contains("cbuffer _U_u_b_extra : register(b1, space0)"));
    assert_no_duplicate_registers(&out_ext.source);
}

#[test]
fn unreachable_sampler_compacts_fallback_ordinal_and_honors_explicit_layout() {
    let src = r#"
@group(0) @binding(99) var unused_s: sampler;
@group(0) @binding(0) var used_s: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;

@fragment
fn fs_used() -> @location(0) vec4<f32> {
    return textureSample(tex, used_s, vec2<f32>(0.5, 0.5));
}
"#;
    // Fallback numbering skips unreachable samplers even when unshadowed, matching a single-slot
    // DX12 sampler index buffer for fs_used.
    let mut fallback =
        HlslOptions { entry_point: Some("fs_used".to_owned()), ..Default::default() };
    fallback.resource_map.insert((0, 1), (0, 0));
    fallback.sampler_index_buffers.insert(0, (0, 1));
    let out_fb = compile_to_hlsl(src, &fallback).expect("compile fs_used fallback");
    assert!(!out_fb.source.contains("#define unused_s"), "HLSL:\n{}", out_fb.source);
    assert!(
        out_fb.source.contains("#define used_s _SamplerHeap[_SamplerIdx_0[0]]"),
        "unused earlier sampler must not bump used_s to ordinal 1:\n{}",
        out_fb.source
    );
    assert_no_duplicate_registers(&out_fb.source);
    verify_hlsl_with_fxc("unused_sampler_fallback_ord0", &out_fb.source, &out_fb.entry_points);

    // Whole-module compilation preserves declaration order when no explicit ordinals are supplied.
    let whole = HlslOptions { entry_point: None, ..fallback.clone() };
    let out_whole = compile_to_hlsl(src, &whole).expect("compile whole module");
    assert!(out_whole.source.contains("#define unused_s _SamplerHeap[_SamplerIdx_0[0]]"));
    assert!(out_whole.source.contains("#define used_s _SamplerHeap[_SamplerIdx_0[1]]"));

    // Explicit resource_map ordinals honor caller-declared Dx12BindGroupLayout order even when an
    // earlier sampler in the layout is pruned.
    let mut explicit = fallback;
    explicit.resource_map.insert((0, 99), (0, 0));
    explicit.resource_map.insert((0, 0), (0, 2));
    let out_exp = compile_to_hlsl(src, &explicit).expect("compile fs_used explicit");
    assert!(
        out_exp.source.contains("#define used_s _SamplerHeap[_SamplerIdx_0[2]]"),
        "explicit layout ordinal must be preserved:\n{}",
        out_exp.source
    );

    // Reversed explicit layout order and partial maps skip explicitly claimed ordinals.
    let pair_src = r#"
@group(0) @binding(0) var s_first: sampler;
@group(0) @binding(1) var s_second: sampler;
@group(0) @binding(2) var tex: texture_2d<f32>;

@fragment
fn fs_pair() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.5, 0.5);
    return textureSample(tex, s_first, uv) + textureSample(tex, s_second, uv);
}
"#;
    let mut rev = HlslOptions { entry_point: Some("fs_pair".to_owned()), ..Default::default() };
    rev.resource_map.insert((0, 1), (0, 0));
    rev.resource_map.insert((0, 0), (0, 1));
    rev.resource_map.insert((0, 2), (0, 0));
    rev.sampler_index_buffers.insert(0, (0, 1));
    let out_rev = compile_to_hlsl(pair_src, &rev).expect("compile fs_pair reversed");
    assert!(out_rev.source.contains("#define s_first _SamplerHeap[_SamplerIdx_0[1]]"));
    assert!(out_rev.source.contains("#define s_second _SamplerHeap[_SamplerIdx_0[0]]"));
    assert_no_duplicate_registers(&out_rev.source);
    verify_hlsl_with_fxc("sampler_reversed_explicit_ord", &out_rev.source, &out_rev.entry_points);

    rev.resource_map.remove(&(0, 0));
    let out_partial = compile_to_hlsl(pair_src, &rev).expect("compile fs_pair partial");
    assert!(out_partial.source.contains("#define s_second _SamplerHeap[_SamplerIdx_0[0]]"));
    assert!(out_partial.source.contains("#define s_first _SamplerHeap[_SamplerIdx_0[1]]"));
}
