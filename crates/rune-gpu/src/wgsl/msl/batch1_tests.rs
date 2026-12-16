//! Deterministic MSL lowering and native Metal compiler checks for Batch 1:
//! topo-sorted helpers (#8352), `var<private>` globals (#8355), `[[stage_in]]` packing and
//! param-only builtin hoisting (#8353, #8359), `[[flat]]` / `[[color(N)]]` (#8631),
//! `[[depth(any)]]` and depth-MS spelling (#8354), typed texture lowering (#8358), and matrix
//! unary negation / compound multiply-assign.

#![forbid(unsafe_code)]

use crate::wgsl::ast::TypeExpr;
use crate::wgsl::tests::verify_msl_with_xcrun;
use crate::wgsl::{MslOptions, compile_to_msl, parse_and_validate};

fn assert_before(label: &str, src: &str, earlier: &str, later: &str) {
    let a = src.find(earlier).unwrap_or_else(|| panic!("{label}: missing `{earlier}`:\n{src}"));
    let b = src.find(later).unwrap_or_else(|| panic!("{label}: missing `{later}`:\n{src}"));
    assert!(a < b, "{label}: expected `{earlier}` before `{later}`:\n{src}");
}

#[test]
fn issue_8352_topo_sorted_helpers_emit_callees_before_callers() {
    let src = r#"
fn outer(x: f32) -> f32 {
    return mid_a(x) + mid_b(x);
}
fn mid_a(x: f32) -> f32 {
    return leaf(x) * 2.0;
}
fn mid_b(x: f32) -> f32 {
    return leaf(x) + 1.0;
}
fn leaf(x: f32) -> f32 {
    return x + 0.5;
}
fn dead_helper(x: f32) -> f32 {
    return x * 9.0;
}
@fragment fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(outer(1.0), 0.0, 0.0, 1.0);
}
"#;
    let opts = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let out = compile_to_msl(src, &opts).expect("compile topo helpers");
    assert_before("leaf<mid_a", &out.source, "float leaf(", "float mid_a(");
    assert_before("leaf<mid_b", &out.source, "float leaf(", "float mid_b(");
    assert_before("mid_a<outer", &out.source, "float mid_a(", "float outer(");
    assert_before("mid_b<outer", &out.source, "float mid_b(", "float outer(");
    assert_before("outer<fs", &out.source, "float outer(", "fragment float4 fs_main(");
    assert!(!out.source.contains("dead_helper"), "dead helper leaked:\n{}", out.source);
    verify_msl_with_xcrun("issue_8352_topo_helpers", &out.source);
}

#[test]
fn issue_8355_private_globals_lowering_helpers_and_shadowing() {
    let src = r#"
var<private> acc: f32 = 2.0;
var<private> count: u32;
var<private> lut: array<f32, 2> = array<f32, 2>(1.0, 3.0);
var<private> unused_priv: f32 = 9.0;

fn bump(delta: f32) {
    acc = acc + delta + lut[count];
    count = count + 1u;
}
fn run_pair(x: f32) -> f32 {
    bump(x);
    bump(0.5);
    return acc;
}
@fragment fn fs_used() -> @location(0) vec4<f32> {
    let acc = 10.0;
    let total = run_pair(acc);
    return vec4<f32>(total + f32(count), 0.0, 0.0, 1.0);
}
@fragment fn fs_idle() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
}
"#;
    let used = compile_to_msl(
        src,
        &MslOptions { entry_point: Some("fs_used".to_owned()), ..Default::default() },
    )
    .expect("compile fs_used");
    assert!(used.source.contains("float acc = 2.0f;"), "MSL:\n{}", used.source);
    assert!(used.source.contains("uint count = {};"), "MSL:\n{}", used.source);
    assert!(
        used.source.contains("metal::array<float, 2> lut = metal::array<float, 2>{1.0f, 3.0f};"),
        "MSL:\n{}",
        used.source
    );
    assert!(used.source.contains("thread float& acc"), "MSL:\n{}", used.source);
    assert!(used.source.contains("thread uint& count"), "MSL:\n{}", used.source);
    assert!(used.source.contains("thread metal::array<float, 2>& lut"), "MSL:\n{}", used.source);
    assert!(
        used.source.contains("const auto _rune_loc_acc_0 = 10.0f;"),
        "local shadowing private global must rename:\n{}",
        used.source
    );
    assert!(
        used.source.contains("run_pair(_rune_loc_acc_0, acc, count, lut)"),
        "helper call must still forward private global:\n{}",
        used.source
    );
    assert!(!used.source.contains("unused_priv"), "unused private leaked:\n{}", used.source);
    verify_msl_with_xcrun("issue_8355_private_used", &used.source);

    let idle = compile_to_msl(
        src,
        &MslOptions { entry_point: Some("fs_idle".to_owned()), ..Default::default() },
    )
    .expect("compile fs_idle");
    for name in ["acc", "count", "lut", "unused_priv"] {
        assert!(!idle.source.contains(name), "unreachable private `{name}` leaked:\n{}", idle.source);
    }

    let shadow_src = r#"
var<private> acc: f32 = 2.0;

fn add_one() {
    acc = acc + 1.0;
}
fn read_shadow(acc: f32) -> f32 {
    add_one();
    return acc;
}
@fragment fn fs_shadow(@location(0) acc: f32) -> @location(0) vec4<f32> {
    let p = read_shadow(acc);
    return vec4<f32>(p + acc, 0.0, 0.0, 1.0);
}
"#;
    let shadowed = compile_to_msl(
        shadow_src,
        &MslOptions { entry_point: Some("fs_shadow".to_owned()), ..Default::default() },
    )
    .expect("compile shadowed private");
    assert!(
        shadowed.source.contains("float read_shadow(float acc, thread float& _rune_priv_acc_0)"),
        "helper param collision not disambiguated:\n{}",
        shadowed.source
    );
    assert!(shadowed.source.contains("add_one(_rune_priv_acc_0)"), "MSL:\n{}", shadowed.source);
    assert!(shadowed.source.contains("float _rune_priv_acc_0 = 2.0f;"), "MSL:\n{}", shadowed.source);
    assert!(shadowed.source.contains("const float acc = _rune_in._f0;"), "MSL:\n{}", shadowed.source);
    assert!(
        shadowed.source.contains("read_shadow(acc, _rune_priv_acc_0)"),
        "MSL:\n{}",
        shadowed.source
    );
    verify_msl_with_xcrun("issue_8355_private_shadow", &shadowed.source);
}

#[test]
fn issue_8354_depth_ms_type_spelling_and_frag_depth_and_builtins() {
    // `texture_depth_multisampled_2d` and `texture_depth_cube_array` are wired into `wgsl::check`
    // in the core depth-MS follow-up; verify their MSL type spellings directly here.
    let stub =
        parse_and_validate("@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }")
            .expect("validate stub");
    let opts = MslOptions::default();
    let writer = super::MslWriter::new(&stub, &opts).expect("writer");
    assert_eq!(
        writer.msl_type_expr(&TypeExpr::Named("texture_depth_multisampled_2d".to_owned())),
        "depth2d_ms<float>"
    );
    assert_eq!(
        writer.msl_type_expr(&TypeExpr::Named("texture_depth_cube_array".to_owned())),
        "depthcube_array<float>"
    );

    let depth_src = r#"
@fragment fn fs_depth(
    @builtin(sample_index) sid: u32,
    @builtin(sample_mask) mask: u32,
) -> @builtin(frag_depth) f32 {
    if ((mask & (1u << sid)) == 0u) {
        return 1.0;
    }
    return 0.25;
}
"#;
    let depth = compile_to_msl(depth_src, &MslOptions::default()).expect("compile fs_depth");
    assert!(
        depth.source.contains("struct _RuneFsOut_fs_depth { float _depth [[depth(any)]]; };"),
        "MSL:\n{}",
        depth.source
    );
    assert!(depth.source.contains("uint sid [[sample_id]]"), "MSL:\n{}", depth.source);
    assert!(depth.source.contains("uint mask [[sample_mask]]"), "MSL:\n{}", depth.source);
    assert!(depth.source.contains("return _RuneFsOut_fs_depth { 0.25f };"), "MSL:\n{}", depth.source);
    verify_msl_with_xcrun("issue_8354_bare_frag_depth", &depth.source);

    let struct_out_src = r#"
struct FsOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
    @builtin(sample_mask) mask: u32,
}
@fragment fn fs_out() -> FsOut {
    return FsOut(vec4<f32>(0.5, 0.25, 0.75, 1.0), 0.5, 1u);
}
@group(0) @binding(0) var<storage, read_write> out_buf: array<u32>;
@compute @workgroup_size(1)
fn cs_nwg(@builtin(num_workgroups) nwg: vec3<u32>) {
    out_buf[0u] = nwg.x + nwg.y + nwg.z;
}
"#;
    let sout = compile_to_msl(struct_out_src, &MslOptions::default()).expect("compile FsOut");
    assert!(sout.source.contains("float4 color [[color(0)]];"), "MSL:\n{}", sout.source);
    assert!(sout.source.contains("float depth [[depth(any)]];"), "MSL:\n{}", sout.source);
    assert!(sout.source.contains("uint mask [[sample_mask]];"), "MSL:\n{}", sout.source);
    assert!(sout.source.contains("uint3 nwg [[threadgroups_per_grid]]"), "MSL:\n{}", sout.source);
    verify_msl_with_xcrun("issue_8354_struct_frag_depth_and_nwg", &sout.source);
}

#[test]
fn issue_8353_8359_stage_in_synthesis_builtin_hoisting_and_fast_path() {
    let fast_src = r#"
struct VsIn { @location(0) pos: vec2<f32> }
@vertex fn vs_fast(in: VsIn) -> @builtin(position) vec4<f32> {
    return vec4<f32>(in.pos, 0.0, 1.0);
}
"#;
    let fast = compile_to_msl(fast_src, &MslOptions::default()).expect("compile fast path");
    assert!(fast.source.contains("float2 pos [[attribute(0)]];"), "MSL:\n{}", fast.source);
    assert!(fast.source.contains("VsIn in [[stage_in]]"), "MSL:\n{}", fast.source);
    assert!(!fast.source.contains("_RuneStageIn_"), "fast path synthesized wrapper:\n{}", fast.source);
    verify_msl_with_xcrun("issue_8353_fast_path", &fast.source);

    let mix_src = r#"
struct PosIn { @location(0) pos: vec3<f32> }
struct UvIn { @location(1) uv: vec2<f32> }
@vertex fn vs_multi(a: PosIn, b: UvIn) -> @builtin(position) vec4<f32> {
    return vec4<f32>(a.pos.xy + b.uv, a.pos.z, 1.0);
}
struct VsMix {
    @location(0) pos: vec2<f32>,
    @builtin(vertex_index) vi: u32,
    @builtin(instance_index) ii: u32,
}
@vertex fn vs_mix(in: VsMix) -> @builtin(position) vec4<f32> {
    let s = f32(in.vi + in.ii);
    return vec4<f32>(in.pos * s, 0.0, 1.0);
}
struct FsMix {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @builtin(front_facing) ff: bool,
    @builtin(sample_index) sid: u32,
}
@fragment fn fs_mix(in: FsMix, @location(1) tint: vec4<f32>) -> @location(0) vec4<f32> {
    let k = select(0.5f, 1.0f, in.ff);
    return tint * k + vec4<f32>(in.uv, f32(in.sid), in.pos.w);
}
struct CsMix {
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(num_workgroups) nwg: vec3<u32>,
}
@group(0) @binding(0) var<storage, read_write> dst: array<u32>;
@compute @workgroup_size(1) fn cs_mix(in: CsMix) {
    dst[in.gid.x] = in.nwg.x;
}
"#;
    let mix = compile_to_msl(mix_src, &MslOptions::default()).expect("compile stage_in mix");
    assert!(mix.source.contains("struct _RuneStageIn_vs_multi {"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("const PosIn a = PosIn{ _rune_in._f0 };"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("const UvIn b = UvIn{ _rune_in._f1 };"), "MSL:\n{}", mix.source);
    assert!(
        mix.source.contains("struct VsMix {\n    float2 pos;\n    uint vi;\n    uint ii;\n};"),
        "VsMix must be attribute-free:\n{}",
        mix.source
    );
    assert!(mix.source.contains("struct _RuneStageIn_vs_mix {"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_vi_0 [[vertex_id]]"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_ii_0 [[instance_id]]"), "MSL:\n{}", mix.source);
    assert!(
        mix.source.contains(
            "struct FsMix {\n    float4 pos;\n    float2 uv;\n    bool ff;\n    uint sid;\n};"
        ),
        "FsMix must be attribute-free:\n{}",
        mix.source
    );
    assert!(mix.source.contains("struct _RuneStageIn_fs_mix {"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("float2 _f0 [[user(locn0)]];"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("float4 _f1 [[user(locn1)]];"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_pos_0 [[position]]"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_ff_0 [[front_facing]]"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_sid_0 [[sample_id]]"), "MSL:\n{}", mix.source);
    assert!(
        mix.source.contains("struct CsMix {\n    uint3 gid;\n    uint3 nwg;\n};"),
        "CsMix must be attribute-free:\n{}",
        mix.source
    );
    assert!(!mix.source.contains("_RuneStageIn_cs_mix"), "empty stage_in emitted:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_gid_0 [[thread_position_in_grid]]"), "MSL:\n{}", mix.source);
    assert!(mix.source.contains("_rune_bi_nwg_0 [[threadgroups_per_grid]]"), "MSL:\n{}", mix.source);
    assert_eq!(mix.source.matches("[[stage_in]]").count(), 3, "MSL:\n{}", mix.source);
    verify_msl_with_xcrun("issue_8353_8359_stage_in_mix", &mix.source);
}

#[test]
fn issue_8631_flat_interpolation_and_frag_out_color_attrs() {
    let src = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) id: u32,
    @location(1) @interpolate(flat) signed_id: vec2<i32>,
    @location(2) @interpolate(flat) tag: f32,
    @location(3) uv: vec2<f32>,
    @location(4) raw_u: u32,
}
struct FsOut {
    @location(0) albedo: vec4<f32>,
    @location(1) object_id: u32,
}
@vertex fn vs_main(@location(0) vid: u32) -> VsOut {
    return VsOut(vec4<f32>(0.0, 0.0, 0.0, 1.0), vid, vec2<i32>(1, -1), 2.0, vec2<f32>(0.5, 0.5), vid);
}
@fragment fn fs_struct(in: VsOut) -> FsOut {
    return FsOut(vec4<f32>(in.uv, in.tag, 1.0), in.id + u32(in.signed_id.x) + in.raw_u);
}
@fragment fn fs_bare(
    @location(0) @interpolate(flat) id: u32,
    @location(1) raw_i: i32,
    @location(2) uv: vec2<f32>,
) -> @location(0) vec4<f32> {
    return vec4<f32>(uv, f32(id), f32(raw_i));
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile flat/color");
    assert!(out.source.contains("uint _f0 [[attribute(0)]];"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("[[attribute(0)]] [[flat]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint id [[user(locn0)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("int2 signed_id [[user(locn1)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("float tag [[user(locn2)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("float2 uv [[user(locn3)]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint raw_u [[user(locn4)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("float4 albedo [[color(0)]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint object_id [[color(1)]];"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("[[color(1)]] [[flat]]"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint _f0 [[user(locn0)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("int _f1 [[user(locn1)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("float2 _f2 [[user(locn2)]];"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("_RuneFsOut_"), "non-conflicting FsOut wrapped:\n{}", out.source);
    assert!(
        out.source.contains("fragment FsOut fs_struct(VsOut in [[stage_in]])"),
        "non-conflicting VsOut/FsOut fast path changed:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_8631_flat_and_color", &out.source);
}

#[test]
fn issue_8631_reused_frag_io_struct_synthesizes_wrappers() {
    let fs_src = r#"
struct SharedIo {
    @location(0) color: vec4<f32>,
    @location(1) @interpolate(flat) id: u32,
}
@fragment fn fs_reuse(in: SharedIo) -> SharedIo {
    if (in.id == 0u) {
        return in;
    }
    return SharedIo(in.color * 0.5, in.id + 1u);
}
"#;
    let out = compile_to_msl(fs_src, &MslOptions::default()).expect("compile reused frag IO");
    assert!(
        out.source.contains("struct SharedIo {\n    float4 color;\n    uint id;\n};"),
        "reused IO struct must be attribute-free:\n{}",
        out.source
    );
    assert!(out.source.contains("struct _RuneStageIn_fs_reuse {"), "MSL:\n{}", out.source);
    assert!(out.source.contains("float4 _f0 [[user(locn0)]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint _f1 [[user(locn1)]] [[flat]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("struct _RuneFsOut_fs_reuse {"), "MSL:\n{}", out.source);
    assert!(out.source.contains("float4 color [[color(0)]];"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint id [[color(1)]];"), "MSL:\n{}", out.source);
    assert!(
        out.source.contains(
            "fragment _RuneFsOut_fs_reuse fs_reuse(_RuneStageIn_fs_reuse _rune_in [[stage_in]])"
        ),
        "MSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("const SharedIo in = SharedIo{ _rune_in._f0, _rune_in._f1 };"),
        "MSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("return _RuneFsOut_fs_reuse{ _rune_ret.color, _rune_ret.id };"),
        "MSL:\n{}",
        out.source
    );
    assert!(
        out.source.contains("return _RuneFsOut_fs_reuse{ _rune_ret_0.color, _rune_ret_0.id };"),
        "MSL:\n{}",
        out.source
    );
    verify_msl_with_xcrun("issue_8631_reused_frag_io", &out.source);

    let vs_fs_src = r#"
struct VsAndFsOut {
    @location(0) pos: vec4<f32>,
}
@vertex fn vs_in(in: VsAndFsOut) -> @builtin(position) vec4<f32> {
    return in.pos;
}
@fragment fn fs_out() -> VsAndFsOut {
    return VsAndFsOut(vec4<f32>(1.0, 0.0, 0.0, 1.0));
}
"#;
    let vs_fs = compile_to_msl(vs_fs_src, &MslOptions::default()).expect("compile vs_in/fs_out");
    assert!(
        vs_fs.source.contains("struct VsAndFsOut {\n    float4 pos;\n};"),
        "MSL:\n{}",
        vs_fs.source
    );
    assert!(vs_fs.source.contains("struct _RuneStageIn_vs_in {"), "MSL:\n{}", vs_fs.source);
    assert!(vs_fs.source.contains("float4 _f0 [[attribute(0)]];"), "MSL:\n{}", vs_fs.source);
    assert!(vs_fs.source.contains("struct _RuneFsOut_fs_out {"), "MSL:\n{}", vs_fs.source);
    assert!(vs_fs.source.contains("float4 pos [[color(0)]];"), "MSL:\n{}", vs_fs.source);
    verify_msl_with_xcrun("issue_8631_reused_vs_in_fs_out", &vs_fs.source);
}

#[test]
fn issue_8358_typed_texture_spellings_and_builtin_lowering() {
    let src = r#"
const CH_B: u32 = 2u;
alias MsU32 = texture_multisampled_2d<u32>;
alias DepthArr = texture_depth_2d_array;

@group(0) @binding(0) var t2: texture_2d<f32>;
@group(0) @binding(1) var t2u: texture_2d<u32>;
@group(0) @binding(2) var ta: texture_2d_array<f32>;
@group(0) @binding(3) var tau: texture_2d_array<u32>;
@group(0) @binding(4) var t3: texture_3d<f32>;
@group(0) @binding(5) var tc: texture_cube<f32>;
@group(0) @binding(6) var tca: texture_cube_array<f32>;
@group(0) @binding(7) var tms: MsU32;
@group(0) @binding(8) var d2: texture_depth_2d;
@group(0) @binding(9) var da: DepthArr;
@group(0) @binding(10) var dc: texture_depth_cube;
@group(0) @binding(11) var su: texture_storage_2d<r32uint, read>;
@group(0) @binding(12) var si: texture_storage_2d<r32sint, read>;
@group(0) @binding(13) var smp: sampler;
@group(0) @binding(14) var cmp: sampler_comparison;

fn sample_helper(
    arr: texture_2d_array<u32>,
    ms: MsU32,
    vol: texture_3d<f32>,
    c: vec2<i32>,
) -> u32 {
    let a = textureLoad(arr, c, 1, 0);
    let m = textureLoad(ms, c, 0);
    let vd = textureDimensions(vol, 0);
    let v = textureLoad(vol, vec3<i32>(1, 2, 3), 0);
    return a.x + m.x + vd.z + u32(v.x);
}

@fragment fn fs_tex(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.5, 0.5);
    let dir = vec3<f32>(0.0, 1.0, 0.0);
    let c = vec2<i32>(pos.xy);
    let s0 = textureSample(t2, smp, uv);
    let s1 = textureSample(ta, smp, uv, 1, vec2<i32>(1, -1));
    let s2 = textureSample(tca, smp, dir, 2);
    let sl0 = textureSampleLevel(ta, smp, uv, 1, 0.0, vec2<i32>(-1, 0));
    let sl1 = textureSampleLevel(da, smp, uv, 0, 0);
    let sb = textureSampleBias(ta, smp, uv, 0, 0.25);
    let sg2 = textureSampleGrad(ta, smp, uv, 0, vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0));
    let sg3 = textureSampleGrad(t3, smp, dir, dir, dir);
    let sgc = textureSampleGrad(tc, smp, dir, dir, dir);
    let sc0 = textureSampleCompare(d2, cmp, uv, 0.5);
    let sc1 = textureSampleCompare(da, cmp, uv, 1, 0.5, vec2<i32>(1, 0));
    let sc2 = textureSampleCompare(dc, cmp, dir, 0.5);
    let scl = textureSampleCompareLevel(da, cmp, uv, 0, 0.5);
    let g0 = textureGather(1, t2u, smp, uv);
    let g1 = textureGather(CH_B, ta, smp, uv, 1, vec2<i32>(-1, 0));
    let g2 = textureGather(3, tc, smp, dir);
    let g3 = textureGather(0, tca, smp, dir, 2);
    let gd0 = textureGather(d2, smp, uv);
    let gd1 = textureGather(da, smp, uv, 1);
    let gd2 = textureGather(dc, smp, dir);
    let gc0 = textureGatherCompare(d2, cmp, uv, 0.5, vec2<i32>(1, 0));
    let gc1 = textureGatherCompare(da, cmp, uv, 1, 0.5);
    let gc2 = textureGatherCompare(dc, cmp, dir, 0.5);
    let ld_a = textureLoad(tau, c, 1, 0);
    let ld_da = textureLoad(da, c, 1, 0);
    let ld_su = textureLoad(su, c);
    let ld_si = textureLoad(si, c);
    let d_2 = textureDimensions(t2, 0);
    let d_3 = textureDimensions(t3);
    let nl = textureNumLayers(ta);
    let nm = textureNumLevels(t2);
    let ns = textureNumSamples(tms);
    let h = sample_helper(tau, tms, t3, c);
    let sum = s0.x + s1.x + s2.x + sl0.x + sl1 + sb.x + sg2.x + sg3.x + sgc.x
        + sc0 + sc1 + sc2 + scl + f32(g0.x) + g1.x + g2.x + g3.x
        + gd0.x + gd1.x + gd2.x + gc0.x + gc1.x + gc2.x
        + f32(ld_a.x + ld_su.x + d_2.x + d_3.z + nl + nm + ns + h) + f32(ld_si.x) + ld_da;
    return vec4<f32>(sum, 0.0, 0.0, 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile textures");
    for expected in [
        "texture2d_array<float> ta [[texture(",
        "texture2d_ms<uint> tms [[texture(",
        "texturecube<float> tc [[texture(",
        "texturecube_array<float> tca [[texture(",
        "depth2d_array<float> da [[texture(",
        "depthcube<float> dc [[texture(",
        "texture2d<uint, access::read> su [[texture(",
        "texture2d<int, access::read> si [[texture(",
        "texture2d_ms<uint> ms,",
        "arr.read(uint2(c), uint(1), uint(0))",
        "ms.read(uint2(c), uint(0))",
        "uint3(vol.get_width(0), vol.get_height(0), vol.get_depth(0))",
        "vol.read(uint3(int3(1, 2, 3)), uint(0))",
        "t2.sample(smp, uv)",
        "ta.sample(smp, uv, uint(1), int2(1, (-1)))",
        "tca.sample(smp, dir, uint(2))",
        "ta.sample(smp, uv, uint(1), level(0.0f), int2((-1), 0))",
        "da.sample(smp, uv, uint(0), level(float(0)))",
        "ta.sample(smp, uv, uint(0), bias(0.25f))",
        "gradient2d(float2(1.0f, 0.0f), float2(0.0f, 1.0f))",
        "gradient3d(dir, dir)",
        "gradientcube(dir, dir)",
        "d2.sample_compare(cmp, uv, 0.5f)",
        "da.sample_compare(cmp, uv, uint(1), 0.5f, int2(1, 0))",
        "dc.sample_compare(cmp, dir, 0.5f)",
        "da.sample_compare(cmp, uv, uint(0), 0.5f, level(0))",
        "t2u.gather(smp, uv, int2(0), component::y)",
        "ta.gather(smp, uv, uint(1), int2((-1), 0), component::z)",
        "tc.gather(smp, dir, component::w)",
        "tca.gather(smp, dir, uint(2), component::x)",
        "d2.gather(smp, uv)",
        "da.gather(smp, uv, uint(1))",
        "dc.gather(smp, dir)",
        "d2.gather_compare(cmp, uv, 0.5f, int2(1, 0))",
        "da.gather_compare(cmp, uv, uint(1), 0.5f)",
        "dc.gather_compare(cmp, dir, 0.5f)",
        "tau.read(uint2(c), uint(1), uint(0))",
        "da.read(uint2(c), uint(1), uint(0))",
        "su.read(uint2(c))",
        "uint2(t2.get_width(0), t2.get_height(0))",
        "uint3(t3.get_width(), t3.get_height(), t3.get_depth())",
        "ta.get_array_size()",
        "t2.get_num_mip_levels()",
        "tms.get_num_samples()",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert!(!out.source.contains("_rune_tex_dims"), "unexpected tex dims helper:\n{}", out.source);
    verify_msl_with_xcrun("issue_8358_textures", &out.source);
}

#[test]
fn issue_8358_texture_dimensions_side_effecting_lod() {
    let src = r#"
@group(0) @binding(0) var t2: texture_2d<f32>;
@group(0) @binding(1) var t3: texture_3d<f32>;
var<private> mip_cursor: u32 = 0u;
fn next_level() -> u32 {
    let lvl = mip_cursor;
    mip_cursor = mip_cursor + 1u;
    return lvl;
}
@fragment fn fs_dims() -> @location(0) vec4<f32> {
    let d2 = textureDimensions(t2, next_level());
    let d3 = textureDimensions(t3, next_level());
    let lvl = 0u;
    let id = textureDimensions(t2, lvl);
    let lit = textureDimensions(t2, 0);
    return vec4<f32>(f32(d2.x + d3.z + id.x + lit.x), 0.0, 0.0, 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile tex dims lod");
    assert_eq!(out.source.matches("inline uint2 _rune_tex_dims2(T t, uint l)").count(), 1, "MSL:\n{}", out.source);
    assert_eq!(out.source.matches("inline uint3 _rune_tex_dims3(T t, uint l)").count(), 1, "MSL:\n{}", out.source);
    assert!(out.source.contains("_rune_tex_dims2(t2, uint(next_level("), "MSL:\n{}", out.source);
    assert!(out.source.contains("_rune_tex_dims3(t3, uint(next_level("), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint2(t2.get_width(lvl), t2.get_height(lvl))"), "MSL:\n{}", out.source);
    assert!(out.source.contains("uint2(t2.get_width(0), t2.get_height(0))"), "MSL:\n{}", out.source);
    assert_eq!(out.source.matches("next_level(").count(), 3, "MSL:\n{}", out.source);
    verify_msl_with_xcrun("issue_8358_tex_dims_lod", &out.source);
}

#[test]
fn matrix_negation_and_compound_mul_assign_msl() {
    let src = r#"
enable f16;
struct U {
    m22: mat2x2<f32>,
    m44: mat4x4<f32>,
    m32: mat3x2<f32>,
}
struct Item {
    m: mat4x4<f32>,
}
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read_write> mats: array<mat4x4<f32>>;
@group(0) @binding(2) var<storage, read_write> out: array<f32>;
@group(0) @binding(3) var<storage, read_write> items: array<Item>;
var<private> cursor: u32 = 0u;

fn next_idx() -> u32 {
    let cur = cursor;
    cursor = cursor + 1u;
    return cur;
}

@compute @workgroup_size(1)
fn cs_mat() {
    let m22 = u.m22;
    let neg_f = -m22;
    let m22h = mat2x2h(1.0h, 0.0h, 0.0h, 1.0h);
    let neg_h = -m22h;
    var acc_m = u.m44;
    acc_m *= u.m44;
    var acc_v = vec4<f32>(1.0, 2.0, 3.0, 4.0);
    acc_v *= u.m44;
    for (var i = 0u; i < 1u; acc_v *= u.m44) {
        i += 1u;
    }
    var scaled = u.m32;
    scaled *= 2.0;
    mats[0u] *= u.m44;
    mats[next_idx()] *= u.m44;
    mats[next_idx()] *= u.m44;
    items[next_idx()].m *= u.m44;
    for (var j = 0u; j < 1u; mats[next_idx()] *= u.m44) {
        j += 1u;
    }
    var local_mats: array<mat4x4<f32>, 2>;
    local_mats[next_idx()] *= u.m44;
    let x = 3.0;
    var neg_x = -x;
    if (x > 0.0) {
        let x = u.m22;
        let inner = -x;
        neg_x = neg_x + inner[0u][0u];
    }
    let after = -x;
    out[0u] = neg_f[0u][0u] + f32(neg_h[0u][0u]) + acc_m[0u][0u] + acc_v.x
        + scaled[0u][0u] + local_mats[0u][0u][0u] + neg_x + after;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile matrix MSL");
    assert!(out.source.contains("const auto neg_f = (m22 * -1.0f);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("const auto neg_h = (m22h * -1.0h);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("acc_m = (acc_m * u.m44);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("acc_v = (acc_v * u.m44);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("acc_v = (acc_v * u.m44))"), "MSL:\n{}", out.source);
    assert!(out.source.contains("scaled *= 2.0f;"), "MSL:\n{}", out.source);
    assert!(out.source.contains("mats[0u] = (mats[0u] * u.m44);"), "MSL:\n{}", out.source);
    for space in ["device", "thread", "threadgroup"] {
        let decl = format!(
            "template<typename L, typename R> inline void _rune_mat_mul_assign({space} L& a, R b) {{ a = (a * b); }}"
        );
        assert_eq!(out.source.matches(&decl).count(), 1, "MSL:\n{}", out.source);
    }
    assert!(out.source.contains("_rune_mat_mul_assign(mats[next_idx("), "MSL:\n{}", out.source);
    assert!(out.source.contains("_rune_mat_mul_assign(items[next_idx("), "MSL:\n{}", out.source);
    assert!(out.source.contains(")].m, u.m44);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("; _rune_mat_mul_assign(mats[next_idx("), "MSL:\n{}", out.source);
    assert!(out.source.contains(")], u.m44)) {"), "MSL:\n{}", out.source);
    assert!(out.source.contains("_rune_mat_mul_assign(local_mats[next_idx("), "MSL:\n{}", out.source);
    assert!(!out.source.contains("_rune_idx"), "MSL:\n{}", out.source);
    assert_eq!(out.source.matches("next_idx(").count(), 6, "MSL:\n{}", out.source);
    assert!(out.source.contains("auto neg_x = (-x);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("const auto inner = (x * -1.0f);"), "MSL:\n{}", out.source);
    assert!(out.source.contains("const auto after = (-x);"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("matrix_neg_and_mul_assign", &out.source);
}

#[test]
fn msl_single_eval_helpers_avoid_user_name_collisions() {
    let src = r#"
alias _rune_tex_dims3_1 = u32;
struct U {
    m44: mat4x4<f32>,
}
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read_write> mats: array<mat4x4<f32>>;
@group(0) @binding(2) var tex: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> out: array<f32>;
var<private> cursor: u32 = 0u;

fn next_idx() -> u32 {
    let cur = cursor;
    cursor = cursor + 1u;
    return cur;
}

fn next_level() -> u32 {
    let lvl = cursor;
    cursor = cursor + 1u;
    return lvl;
}

fn _rune_tex_dims3() -> u32 {
    return 1u;
}

@compute @workgroup_size(1)
fn cs_collide() {
    let _rune_mat_mul_assign = 1.0;
    let _rune_tex_dims2 = 2u;
    mats[next_idx()] *= u.m44;
    let dims = textureDimensions(tex, next_level());
    out[0u] = _rune_mat_mul_assign + f32(_rune_tex_dims2 + dims.x + _rune_tex_dims3()) + mats[0u][0u][0u];
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile helper collision MSL");
    for space in ["device", "thread", "threadgroup"] {
        let decl = format!(
            "template<typename L, typename R> inline void _rune_mat_mul_assign_1({space} L& a, R b) {{ a = (a * b); }}"
        );
        assert_eq!(out.source.matches(&decl).count(), 1, "MSL:\n{}", out.source);
    }
    assert_eq!(
        out.source.matches("inline uint2 _rune_tex_dims2_1(T t, uint l)").count(),
        1,
        "MSL:\n{}",
        out.source
    );
    assert_eq!(
        out.source.matches("inline uint3 _rune_tex_dims3_2(T t, uint l)").count(),
        1,
        "MSL:\n{}",
        out.source
    );
    assert!(!out.source.contains("void _rune_mat_mul_assign("), "MSL:\n{}", out.source);
    assert!(!out.source.contains("uint2 _rune_tex_dims2("), "MSL:\n{}", out.source);
    assert!(!out.source.contains("uint3 _rune_tex_dims3("), "MSL:\n{}", out.source);
    assert!(out.source.contains("_rune_mat_mul_assign_1(mats[next_idx("), "MSL:\n{}", out.source);
    assert!(out.source.contains("_rune_tex_dims2_1(tex, uint(next_level("), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("msl_helper_name_collisions", &out.source);
}
