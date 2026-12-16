//! Unit tests for MSL entry-point global reachability and collision-free binding slot allocation.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashSet};

use crate::wgsl::{MslBindTarget, MslOptions, WgslStage, compile_to_msl};

const ISSUE_8192_SHADER: &str = r#"
@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(0) var tex_b: texture_2d<f32>;

@fragment
fn fs_direct(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex_a, vec2<i32>(pos.xy), 0);
}

@fragment
fn fs_paged(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(tex_a, vec2<i32>(pos.xy), 0) * textureLoad(tex_b, vec2<i32>(pos.xy), 0);
}
"#;

const HELPER_PRUNING_SHADER: &str = r#"
@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(0) var tex_b: texture_2d<f32>;

fn read_direct_leaf(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(tex_a, p, 0);
}

fn read_direct(p: vec2<i32>) -> vec4<f32> {
    return read_direct_leaf(p);
}

fn read_paged(p: vec2<i32>) -> vec4<f32> {
    return textureLoad(tex_b, p, 0);
}

@fragment
fn fs_direct(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return read_direct(vec2<i32>(pos.xy));
}

@fragment
fn fs_paged(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(pos.xy);
    return read_direct(p) * read_paged(p);
}
"#;

const STAGE_VISIBILITY_SHADER: &str = r#"
struct VsUniform { mvp: vec4<f32> }
struct FsUniform { tint: vec4<f32> }
struct VsIn { @location(0) pos: vec2<f32> }
struct VsOut { @builtin(position) pos: vec4<f32> }

@group(0) @binding(0) var<uniform> vs_u: VsUniform;
@group(0) @binding(1) var<uniform> fs_u: FsUniform;

@vertex
fn vs(in: VsIn) -> VsOut {
    return VsOut(vec4<f32>(in.pos, 0.0, 1.0) + vs_u.mvp);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return fs_u.tint * in.pos.w;
}
"#;

const PARTIAL_MAP_SHADER: &str = r#"
@group(0) @binding(0) var<uniform> u_mapped_0: vec4<f32>;
@group(0) @binding(1) var<uniform> u_mapped_2: vec4<f32>;
@group(0) @binding(2) var<uniform> u_mapped_30: vec4<f32>;
@group(0) @binding(3) var<uniform> u_unmapped_a: vec4<f32>;
@group(0) @binding(4) var<uniform> u_unmapped_b: vec4<f32>;

@group(1) @binding(0) var t_mapped_0: texture_2d<f32>;
@group(1) @binding(1) var t_mapped_2: texture_2d<f32>;
@group(1) @binding(2) var t_unmapped_a: texture_2d<f32>;
@group(1) @binding(3) var t_unmapped_b: texture_2d<f32>;

@group(2) @binding(0) var s_mapped_0: sampler;
@group(2) @binding(1) var s_mapped_2: sampler;
@group(2) @binding(2) var s_unmapped_a: sampler;
@group(2) @binding(3) var s_unmapped_b: sampler;

@fragment
fn fs() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.5, 0.5);
    let c0 = textureSample(t_mapped_0, s_mapped_0, uv) + textureSample(t_mapped_2, s_mapped_2, uv);
    let c1 = textureSample(t_unmapped_a, s_unmapped_a, uv) + textureSample(t_unmapped_b, s_unmapped_b, uv);
    return u_mapped_0 + u_mapped_2 + u_mapped_30 + u_unmapped_a + u_unmapped_b + c0 + c1;
}
"#;

const SHADOWED_LOCAL_SHADER: &str = r#"
@group(0) @binding(0) var<uniform> real_u: vec4<f32>;
@group(0) @binding(1) var<uniform> pos: vec4<f32>;
@group(0) @binding(2) var<uniform> s_let: vec4<f32>;
@group(0) @binding(3) var<uniform> s_const: vec4<f32>;
@group(0) @binding(4) var<uniform> s_var: vec4<f32>;
@group(0) @binding(5) var<uniform> s_for: vec4<f32>;
@group(0) @binding(6) var<uniform> s_while: vec4<f32>;
@group(0) @binding(7) var<uniform> s_loop: vec4<f32>;
@group(0) @binding(8) var<uniform> s_switch: vec4<f32>;
@group(0) @binding(9) var<uniform> s_block: vec4<f32>;

@fragment
fn fs_shadow(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let s_let = 1.0;
    const s_const: f32 = 2.0;
    var s_var: f32;
    s_var = s_let + s_const + pos.w;
    if (s_var > 0.0) {
        let s_block = 3.0;
        _ = s_block;
    } else {
        let s_block = 4.0;
        _ = s_block;
    }
    for (var s_for = 0u; s_for < 1u; s_for++) {
        _ = s_for;
    }
    while (false) {
        let s_while = 1.0;
        _ = s_while;
    }
    loop {
        let s_loop = 1.0;
        _ = s_loop;
        break;
        continuing {
            let s_loop = 2.0;
            _ = s_loop;
        }
    }
    switch (0u) {
        case 0u: {
            let s_switch = 1.0;
            _ = s_switch;
        }
        default: {
            let s_switch = 2.0;
            _ = s_switch;
        }
    }
    return real_u * s_var;
}
"#;

const SCOPE_EDGE_SHADER: &str = r#"
@group(0) @binding(0) var<uniform> self_init: vec4<f32>;
@group(0) @binding(1) var<uniform> after_block: vec4<f32>;
@group(0) @binding(2) var<uniform> mut_u: vec4<f32>;
@group(0) @binding(3) var<uniform> loop_u: vec4<f32>;
@fragment
fn fs() -> @location(0) vec4<f32> {
    let self_init = self_init + vec4<f32>(1.0);
    {
        let after_block = vec4<f32>(2.0);
        _ = after_block;
    }
    var mut_u = mut_u;
    mut_u = mut_u + vec4<f32>(3.0);
    for (var loop_u = 0u; loop_u < 1u; loop_u++) {
        _ = loop_u;
    }
    return self_init + after_block + mut_u + loop_u;
}
"#;

const RENAME_COLLISION_SHADER: &str = r#"
const _rune_loc_self_init_1: f32 = 4.0;
@group(0) @binding(0) var<uniform> self_init: vec4<f32>;
@fragment
fn fs() -> @location(0) vec4<f32> {
    let self_init = self_init;
    let _rune_loc_self_init_0 = 1.0;
    let _rune_loc_self_init_2 = 2.0;
    return self_init + vec4<f32>(_rune_loc_self_init_0 + _rune_loc_self_init_1 + _rune_loc_self_init_2);
}
"#;

const IMMEDIATES_SHADER: &str = r#"
var<immediate> imm: vec4<f32>;
@group(0) @binding(0) var<uniform> u: vec4<f32>;

@fragment
fn fs_plain() -> @location(0) vec4<f32> {
    return u;
}

@fragment
fn fs_with_imm() -> @location(0) vec4<f32> {
    return u + imm;
}
"#;

fn tex_target(slot: u8) -> MslBindTarget {
    MslBindTarget { texture: Some(slot), ..Default::default() }
}

fn buf_target(slot: u8) -> MslBindTarget {
    MslBindTarget { buffer: Some(slot), ..Default::default() }
}

fn smp_target(slot: u8) -> MslBindTarget {
    MslBindTarget { sampler: Some(slot), ..Default::default() }
}

fn partial_map_options() -> MslOptions {
    MslOptions {
        binding_map: BTreeMap::from([
            ((0, 0), buf_target(0)),
            ((0, 1), buf_target(2)),
            ((0, 2), buf_target(30)),
            ((1, 0), tex_target(0)),
            ((1, 1), tex_target(2)),
            ((2, 0), smp_target(0)),
            ((2, 1), smp_target(2)),
        ]),
        ..Default::default()
    }
}

fn assert_unique_slots(msl: &str, kind: &str) -> Vec<u8> {
    let needle = format!("[[{kind}(");
    let mut slots = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = msl;
    while let Some(idx) = rest.find(&needle) {
        let after = &rest[idx + needle.len()..];
        let end = after.find(")]]").unwrap_or_else(|| panic!("unterminated {needle} in:\n{msl}"));
        let slot: u8 = after[..end]
            .parse()
            .unwrap_or_else(|e| panic!("invalid {kind} slot {:?}: {e}", &after[..end]));
        assert!(seen.insert(slot), "duplicate [[{kind}({slot})]] in:\n{msl}");
        slots.push(slot);
        rest = &after[end + 3..];
    }
    slots
}

#[test]
fn issue_8192_fs_direct_prunes_unmapped_tex_b_and_fs_paged() {
    let opts = MslOptions {
        binding_map: BTreeMap::from([((0, 0), tex_target(0))]),
        entry_point: Some("fs_direct".to_owned()),
        ..Default::default()
    };
    let out = compile_to_msl(ISSUE_8192_SHADER, &opts).expect("compile fs_direct");
    assert_eq!(out.entry_points, vec![("fs_direct".to_owned(), WgslStage::Fragment, [1, 1, 1])]);
    assert!(out.source.contains("texture2d<float> tex_a [[texture(0)]]"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("tex_b"), "phantom tex_b leaked:\n{}", out.source);
    assert!(!out.source.contains("fs_paged"), "unused fs_paged leaked:\n{}", out.source);
    assert_eq!(assert_unique_slots(&out.source, "texture"), vec![0]);

    let paged_opts = MslOptions {
        binding_map: BTreeMap::from([((0, 0), tex_target(0))]),
        entry_point: Some("fs_paged".to_owned()),
        ..Default::default()
    };
    let paged = compile_to_msl(ISSUE_8192_SHADER, &paged_opts).expect("compile fs_paged");
    assert!(paged.source.contains("texture2d<float> tex_a [[texture(0)]]"), "MSL:\n{}", paged.source);
    assert!(paged.source.contains("texture2d<float> tex_b [[texture(1)]]"), "MSL:\n{}", paged.source);
    assert_eq!(assert_unique_slots(&paged.source, "texture"), vec![0, 1]);
}

#[test]
fn prunes_unreachable_helpers_while_keeping_transitive_callees() {
    let opts = MslOptions {
        binding_map: BTreeMap::from([((0, 0), tex_target(0))]),
        entry_point: Some("fs_direct".to_owned()),
        ..Default::default()
    };
    let out = compile_to_msl(HELPER_PRUNING_SHADER, &opts).expect("compile helper pruning");
    assert!(out.source.contains("read_direct_leaf("), "MSL:\n{}", out.source);
    assert!(out.source.contains("read_direct("), "MSL:\n{}", out.source);
    assert!(out.source.contains("texture2d<float> tex_a [[texture(0)]]"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("read_paged"), "dead helper leaked:\n{}", out.source);
    assert!(!out.source.contains("tex_b"), "dead helper global leaked:\n{}", out.source);
}

#[test]
fn stage_visibility_uniforms_avoid_collision_and_keep_vertex_io_attrs() {
    let fs_opts = MslOptions {
        binding_map: BTreeMap::from([((0, 1), buf_target(0))]),
        entry_point: Some("fs".to_owned()),
        ..Default::default()
    };
    let fs = compile_to_msl(STAGE_VISIBILITY_SHADER, &fs_opts).expect("compile fs");
    assert!(fs.source.contains("constant FsUniform& fs_u [[buffer(0)]]"), "MSL:\n{}", fs.source);
    assert!(!fs.source.contains("vs_u"), "vertex-only uniform leaked into fs:\n{}", fs.source);
    assert!(fs.source.contains("[[attribute(0)]]"), "VsIn lost [[attribute(0)]]:\n{}", fs.source);
    assert_eq!(assert_unique_slots(&fs.source, "buffer"), vec![0]);

    let vs_opts = MslOptions {
        binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
        entry_point: Some("vs".to_owned()),
        ..Default::default()
    };
    let vs = compile_to_msl(STAGE_VISIBILITY_SHADER, &vs_opts).expect("compile vs");
    assert!(vs.source.contains("constant VsUniform& vs_u [[buffer(0)]]"), "MSL:\n{}", vs.source);
    assert!(!vs.source.contains("fs_u"), "fragment-only uniform leaked into vs:\n{}", vs.source);
    assert!(vs.source.contains("[[attribute(0)]]"), "MSL:\n{}", vs.source);
    assert_eq!(assert_unique_slots(&vs.source, "buffer"), vec![0]);
}

#[test]
fn partial_binding_map_fills_sparse_gaps_without_overflowing_slot_30() {
    let out = compile_to_msl(PARTIAL_MAP_SHADER, &partial_map_options()).expect("compile partial");
    assert!(out.source.contains("u_mapped_0 [[buffer(0)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("u_mapped_2 [[buffer(2)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("u_mapped_30 [[buffer(30)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("u_unmapped_a [[buffer(1)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("u_unmapped_b [[buffer(3)]]"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("[[buffer(31)]]"), "overflowed past buffer 30:\n{}", out.source);

    assert!(out.source.contains("t_mapped_0 [[texture(0)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("t_mapped_2 [[texture(2)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("t_unmapped_a [[texture(1)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("t_unmapped_b [[texture(3)]]"), "MSL:\n{}", out.source);

    assert!(out.source.contains("s_mapped_0 [[sampler(0)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("s_mapped_2 [[sampler(2)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("s_unmapped_a [[sampler(1)]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("s_unmapped_b [[sampler(3)]]"), "MSL:\n{}", out.source);

    assert_eq!(assert_unique_slots(&out.source, "buffer"), vec![0, 2, 30, 1, 3]);
    assert_eq!(assert_unique_slots(&out.source, "texture"), vec![0, 2, 1, 3]);
    assert_eq!(assert_unique_slots(&out.source, "sampler"), vec![0, 2, 1, 3]);
}

#[test]
fn shadowed_locals_do_not_pull_in_unused_globals() {
    let opts = MslOptions {
        binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
        entry_point: Some("fs_shadow".to_owned()),
        ..Default::default()
    };
    let out = compile_to_msl(SHADOWED_LOCAL_SHADER, &opts).expect("compile fs_shadow");
    assert!(out.source.contains("real_u [[buffer(0)]]"), "MSL:\n{}", out.source);
    assert_eq!(assert_unique_slots(&out.source, "buffer"), vec![0]);

    let sig_end = out.source.find(") {").expect("entry point signature");
    let sig = &out.source[..sig_end];
    for shadowed in ["s_let", "s_const", "s_var", "s_for", "s_while", "s_loop", "s_switch", "s_block"] {
        assert!(!sig.contains(shadowed), "shadowed global {shadowed} leaked into:\n{sig}");
    }
    assert!(!sig.contains("constant float4& pos"), "shadowed param global pos leaked:\n{sig}");

    // Initializers and post-block references are walked outside the shadowing scope, and locals
    // shadowing emitted global parameters are renamed so MSL does not reject them as redefinitions.
    let edge = compile_to_msl(
        SCOPE_EDGE_SHADER,
        &MslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("compile scope edge");
    assert!(edge.source.contains("self_init [[buffer(0)]]"), "MSL:\n{}", edge.source);
    assert!(edge.source.contains("after_block [[buffer(1)]]"), "MSL:\n{}", edge.source);
    assert!(edge.source.contains("mut_u [[buffer(2)]]"), "MSL:\n{}", edge.source);
    assert!(edge.source.contains("loop_u [[buffer(3)]]"), "MSL:\n{}", edge.source);
    let body_start = edge.source.find(") {").expect("fs body start") + 3;
    let body = &edge.source[body_start..];
    assert!(
        body.contains("const auto _rune_loc_self_init_0 = (self_init + float4(1.0f));"),
        "expected disambiguated self_init reading outer parameter:\n{body}"
    );
    assert!(
        body.contains("const auto _rune_loc_after_block_1 = float4(2.0f);"),
        "expected disambiguated after_block:\n{body}"
    );
    assert!(
        body.contains("auto _rune_loc_mut_u_2 = mut_u;"),
        "expected disambiguated var mut_u:\n{body}"
    );
    assert!(
        body.contains("_rune_loc_mut_u_2 = (_rune_loc_mut_u_2 + float4(3.0f));"),
        "expected assignment lhs/rhs to target renamed mut_u:\n{body}"
    );
    assert!(
        body.contains("for (auto _rune_loc_loop_u_3 = 0u; (_rune_loc_loop_u_3 < 1u); _rune_loc_loop_u_3++)"),
        "expected disambiguated for-loop local loop_u:\n{body}"
    );
    assert!(
        body.contains("return (((_rune_loc_self_init_0 + after_block) + _rune_loc_mut_u_2) + loop_u);"),
        "expected post-scope references to use outer parameters:\n{body}"
    );
    for forbidden in [
        "const auto self_init ",
        "const auto after_block ",
        "auto mut_u ",
        "auto loop_u ",
    ] {
        assert!(!body.contains(forbidden), "local redeclared parameter ({forbidden}):\n{body}");
    }

    // Compute `threadgroup` workgroup globals also trigger disambiguation when shadowed.
    let wg_shadow_src = r#"
var<workgroup> wg: array<u32, 4>;
@compute @workgroup_size(1) fn cs() {
    let wg = wg[0];
    _ = wg;
}
"#;
    let wg_shadow = compile_to_msl(
        wg_shadow_src,
        &MslOptions { entry_point: Some("cs".to_owned()), ..Default::default() },
    )
    .expect("compile workgroup shadow");
    assert!(wg_shadow.source.contains("const auto _rune_loc_wg_0 = wg[0];"), "MSL:\n{}", wg_shadow.source);
    assert!(!wg_shadow.source.contains("const auto wg "), "MSL:\n{}", wg_shadow.source);

    // Synthesized `_rune_loc_*` names skip both user locals (even declared later in the function)
    // and module-level constants/overrides/globals with the same name.
    let col = compile_to_msl(
        RENAME_COLLISION_SHADER,
        &MslOptions { entry_point: Some("fs".to_owned()), ..Default::default() },
    )
    .expect("compile rename collision shader");
    let col_body = &col.source[col.source.find(") {").expect("fs body") + 3..];
    assert!(
        col_body.contains("const auto _rune_loc_self_init_3 = self_init;"),
        "expected rename to skip 0, 1 (const), and 2:\n{col_body}"
    );
    assert_eq!(
        col_body.matches("const auto _rune_loc_self_init_0 =").count(),
        1,
        "user local _rune_loc_self_init_0 must remain uniquely declared:\n{col_body}"
    );
    assert_eq!(
        col_body.matches("const auto _rune_loc_self_init_2 =").count(),
        1,
        "user local _rune_loc_self_init_2 must remain uniquely declared:\n{col_body}"
    );
    assert!(!col_body.contains("const auto self_init "), "MSL:\n{col_body}");
}

#[test]
fn immediates_and_workgroup_globals_respect_reachability_and_reservation() {
    let plain_unreserved = compile_to_msl(
        IMMEDIATES_SHADER,
        &MslOptions { entry_point: Some("fs_plain".to_owned()), ..Default::default() },
    )
    .expect("compile fs_plain unreserved");
    assert!(!plain_unreserved.source.contains("imm"), "MSL:\n{}", plain_unreserved.source);
    assert!(plain_unreserved.source.contains("u [[buffer(0)]]"), "MSL:\n{}", plain_unreserved.source);

    let plain_reserved = compile_to_msl(
        IMMEDIATES_SHADER,
        &MslOptions {
            entry_point: Some("fs_plain".to_owned()),
            immediates_buffer: Some(0),
            ..Default::default()
        },
    )
    .expect("compile fs_plain reserved");
    assert!(!plain_reserved.source.contains("imm"), "MSL:\n{}", plain_reserved.source);
    assert!(plain_reserved.source.contains("u [[buffer(1)]]"), "MSL:\n{}", plain_reserved.source);

    let with_high_imm = compile_to_msl(
        IMMEDIATES_SHADER,
        &MslOptions {
            entry_point: Some("fs_with_imm".to_owned()),
            immediates_buffer: Some(30),
            ..Default::default()
        },
    )
    .expect("compile fs_with_imm high slot");
    assert!(with_high_imm.source.contains("imm [[buffer(30)]]"), "MSL:\n{}", with_high_imm.source);
    assert!(with_high_imm.source.contains("u [[buffer(0)]]"), "MSL:\n{}", with_high_imm.source);
    assert_eq!(assert_unique_slots(&with_high_imm.source, "buffer"), vec![30, 0]);

    let wg_src = r#"
var<workgroup> wg_a: array<u32, 4>;
var<workgroup> wg_b: array<u32, 4>;
@compute @workgroup_size(1) fn cs_a() { wg_a[0] = 1u; }
@compute @workgroup_size(1) fn cs_b() { wg_b[0] = 2u; }
"#;
    let wg = compile_to_msl(
        wg_src,
        &MslOptions { entry_point: Some("cs_a".to_owned()), ..Default::default() },
    )
    .expect("compile cs_a");
    assert!(wg.source.contains("wg_a"), "MSL:\n{}", wg.source);
    assert!(!wg.source.contains("wg_b"), "unused workgroup leaked:\n{}", wg.source);

    // Default immediate slot (`immediates_buffer = None`) skips slots occupied by `binding_map`.
    let default_skips_0 = compile_to_msl(
        IMMEDIATES_SHADER,
        &MslOptions {
            binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
            entry_point: Some("fs_with_imm".to_owned()),
            ..Default::default()
        },
    )
    .expect("compile fs_with_imm skipping mapped buffer 0");
    assert!(default_skips_0.source.contains("u [[buffer(0)]]"), "MSL:\n{}", default_skips_0.source);
    assert!(default_skips_0.source.contains("imm [[buffer(1)]]"), "MSL:\n{}", default_skips_0.source);
    assert_eq!(assert_unique_slots(&default_skips_0.source, "buffer"), vec![1, 0]);

    // Explicit `immediates_buffer` colliding with an emitted reachable global returns an error.
    let collide_err = compile_to_msl(
        IMMEDIATES_SHADER,
        &MslOptions {
            binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
            immediates_buffer: Some(0),
            entry_point: Some("fs_with_imm".to_owned()),
            ..Default::default()
        },
    )
    .expect_err("explicit immediates_buffer colliding with reachable global must error");
    assert!(
        collide_err.message.contains("buffer(0)"),
        "unexpected collision error: {}",
        collide_err.message
    );

    // When `imm` is unreachable (`fs_plain`), `u` binding `buffer(0)` does not collide.
    let plain_no_collide = compile_to_msl(
        IMMEDIATES_SHADER,
        &MslOptions {
            binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
            immediates_buffer: Some(0),
            entry_point: Some("fs_plain".to_owned()),
            ..Default::default()
        },
    )
    .expect("unreachable immediate must not collide with explicit buffer(0)");
    assert!(plain_no_collide.source.contains("u [[buffer(0)]]"), "MSL:\n{}", plain_no_collide.source);
    assert!(!plain_no_collide.source.contains("imm"), "MSL:\n{}", plain_no_collide.source);

    // An explicit `binding_map` slot on an *unreachable* global does not collide with `imm`.
    let staged_imm_src = r#"
var<immediate> imm: vec4<f32>;
@group(0) @binding(0) var<uniform> vs_only: vec4<f32>;
@vertex fn vs() -> @builtin(position) vec4<f32> { return vs_only; }
@fragment fn fs() -> @location(0) vec4<f32> { return imm; }
"#;
    let staged_ok = compile_to_msl(
        staged_imm_src,
        &MslOptions {
            binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
            immediates_buffer: Some(0),
            entry_point: Some("fs".to_owned()),
            ..Default::default()
        },
    )
    .expect("unreachable global mapped to buffer(0) must not collide with fs immediate");
    assert!(staged_ok.source.contains("imm [[buffer(0)]]"), "MSL:\n{}", staged_ok.source);
    assert!(!staged_ok.source.contains("vs_only"), "MSL:\n{}", staged_ok.source);
}

#[test]
fn slot_exhaustion_returns_error_instead_of_reusing_255() {
    for kind in ["buffer", "texture", "sampler"] {
        let mut occupied: HashSet<u8> = (0..u8::MAX).collect();
        let mut cursor = 0u8;
        assert_eq!(super::bindings::alloc_slot(&mut cursor, &mut occupied, kind), Ok(u8::MAX));
        let err = super::bindings::alloc_slot(&mut cursor, &mut occupied, kind)
            .expect_err("257th slot must fail");
        assert!(err.message.contains(kind), "missing kind {kind} in: {}", err.message);

        let mut full: HashSet<u8> = (0..=u8::MAX).collect();
        let mut from_zero = 0u8;
        assert!(super::bindings::alloc_slot(&mut from_zero, &mut full, kind).is_err());
    }

    let full_buf_map: BTreeMap<(u32, u32), MslBindTarget> =
        (0u32..256).map(|i| ((0, i), buf_target(i as u8))).collect();
    let unmapped_src = r#"
@group(1) @binding(0) var<uniform> extra: vec4<f32>;
@fragment fn fs() -> @location(0) vec4<f32> { return extra; }
"#;
    let err = compile_to_msl(
        unmapped_src,
        &MslOptions { binding_map: full_buf_map.clone(), ..Default::default() },
    )
    .expect_err("unmapped uniform with all 256 buffer slots occupied must error");
    assert!(err.message.contains("buffer"), "unexpected error: {}", err.message);

    let imm_src = r#"
var<immediate> imm: vec4<f32>;
@fragment fn fs() -> @location(0) vec4<f32> { return imm; }
"#;
    let imm_err = compile_to_msl(
        imm_src,
        &MslOptions { binding_map: full_buf_map, ..Default::default() },
    )
    .expect_err("default immediate with all 256 buffer slots occupied must error");
    assert!(imm_err.message.contains("buffer"), "unexpected error: {}", imm_err.message);
}

#[test]
fn missing_entry_point_and_cyclic_helpers_do_not_panic_or_loop() {
    let missing = compile_to_msl(
        HELPER_PRUNING_SHADER,
        &MslOptions { entry_point: Some("does_not_exist".to_owned()), ..Default::default() },
    )
    .expect("missing entry point succeeds without panicking");
    assert!(missing.entry_points.is_empty());
    assert!(!missing.source.contains("tex_a"), "MSL:\n{}", missing.source);
    assert!(!missing.source.contains("read_direct"), "MSL:\n{}", missing.source);

    // `wgsl::check` rejects recursive WGSL functions, so validate an acyclic twin for reflected
    // globals and swap in the parsed cyclic AST to exercise MSL reachability's cycle guard.
    let acyclic_src = r#"
@group(0) @binding(0) var<uniform> used: vec4<f32>;
@group(0) @binding(1) var<uniform> unused: vec4<f32>;
fn pong() -> vec4<f32> { return used; }
fn ping() -> vec4<f32> { return pong(); }
@fragment fn fs() -> @location(0) vec4<f32> { return ping(); }
"#;
    let cyclic_src = r#"
@group(0) @binding(0) var<uniform> used: vec4<f32>;
@group(0) @binding(1) var<uniform> unused: vec4<f32>;
fn ping() -> vec4<f32> { return pong(); }
fn pong() -> vec4<f32> { return ping() + used; }
@fragment fn fs() -> @location(0) vec4<f32> { return ping(); }
"#;
    let mut module =
        crate::wgsl::parse_and_validate(acyclic_src).expect("acyclic helper fixture validates");
    module.ast = crate::wgsl::parser::parse_module(cyclic_src).expect("cyclic helper graph parses");
    let opts = MslOptions { entry_point: Some("fs".to_owned()), ..Default::default() };
    let resolved = super::bindings::resolve_globals(&module, &opts)
        .expect("cyclic helper reachability terminates");
    let global_names: Vec<&str> = resolved.globals.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(global_names, ["used"]);
    assert_eq!(
        resolved.reachable_fns,
        Some(HashSet::from(["fs".to_owned(), "ping".to_owned(), "pong".to_owned()])),
    );
    let cyclic = super::emit_msl(&module, &opts).expect("cyclic helper emission terminates");
    assert!(cyclic.source.contains("used [[buffer(0)]]"), "MSL:\n{}", cyclic.source);
    assert!(!cyclic.source.contains("unused"), "MSL:\n{}", cyclic.source);
}

#[cfg(target_os = "macos")]
#[test]
fn msl_binding_slots_compile_with_xcrun() {
    use crate::wgsl::tests::verify_msl_with_xcrun;

    let cases = [
        (
            "issue_8192_fs_direct",
            ISSUE_8192_SHADER,
            MslOptions {
                binding_map: BTreeMap::from([((0, 0), tex_target(0))]),
                entry_point: Some("fs_direct".to_owned()),
                ..Default::default()
            },
        ),
        (
            "issue_8192_fs_paged",
            ISSUE_8192_SHADER,
            MslOptions {
                binding_map: BTreeMap::from([((0, 0), tex_target(0))]),
                entry_point: Some("fs_paged".to_owned()),
                ..Default::default()
            },
        ),
        (
            "stage_visibility_vs",
            STAGE_VISIBILITY_SHADER,
            MslOptions {
                binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
                entry_point: Some("vs".to_owned()),
                ..Default::default()
            },
        ),
        (
            "stage_visibility_fs",
            STAGE_VISIBILITY_SHADER,
            MslOptions {
                binding_map: BTreeMap::from([((0, 1), buf_target(0))]),
                entry_point: Some("fs".to_owned()),
                ..Default::default()
            },
        ),
        ("partial_binding_map_sparse", PARTIAL_MAP_SHADER, partial_map_options()),
        (
            "shadowed_locals",
            SHADOWED_LOCAL_SHADER,
            MslOptions {
                binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
                entry_point: Some("fs_shadow".to_owned()),
                ..Default::default()
            },
        ),
        (
            "immediates_buffer_30",
            IMMEDIATES_SHADER,
            MslOptions {
                entry_point: Some("fs_with_imm".to_owned()),
                immediates_buffer: Some(30),
                ..Default::default()
            },
        ),
        (
            "immediates_default_skips_buf_0",
            IMMEDIATES_SHADER,
            MslOptions {
                binding_map: BTreeMap::from([((0, 0), buf_target(0))]),
                entry_point: Some("fs_with_imm".to_owned()),
                ..Default::default()
            },
        ),
        (
            "self_init_shadowing",
            SCOPE_EDGE_SHADER,
            MslOptions {
                entry_point: Some("fs".to_owned()),
                ..Default::default()
            },
        ),
        (
            "rename_collision_avoidance",
            RENAME_COLLISION_SHADER,
            MslOptions {
                entry_point: Some("fs".to_owned()),
                ..Default::default()
            },
        ),
    ];

    for (label, src, opts) in cases {
        let out = compile_to_msl(src, &opts).unwrap_or_else(|e| panic!("{label}: {e}"));
        verify_msl_with_xcrun(label, &out.source);
    }
}
