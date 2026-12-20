//! Regression tests ensuring `SpvOptions::entry_point` emits a single `OpEntryPoint`, strips all
//! unreachable globals (and their storage-image capabilities) and foreign I/O variables, honors
//! local lexical shadowing, propagates overrides, and rejects missing or non-entry-point names.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::builtins_tests::for_each_spv_inst;
use super::{
    BI_POSITION, BI_VERTEX_INDEX, CAP_STORAGE_IMAGE_EXTENDED_FORMATS,
    CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT, DEC_BUILTIN, DEC_DESCRIPTOR_SET, DEC_LOCATION,
    OP_CAPABILITY, OP_DECORATE, OP_ENTRY_POINT, OP_VARIABLE, SC_INPUT, SC_OUTPUT, SC_PRIVATE,
    SC_PUSH_CONSTANT, SC_STORAGE_BUFFER, SC_UNIFORM, SC_UNIFORM_CONSTANT, SC_WORKGROUP, SpvOptions,
};
use crate::compile_to_spv;
use crate::tests::verify_spirv_with_spirv_val;

const MULTI_ENTRY_WGSL: &str = r#"
override GAIN: f32;

struct Uniforms { color: vec4<f32> }

@group(0) @binding(0) var<uniform> u_a: Uniforms;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;
@group(1) @binding(2) var<storage, read> buf_b: array<vec4<f32>>;
@group(2) @binding(0) var out_r8: texture_storage_2d<r8unorm, write>;
@group(2) @binding(1) var out_bgra: texture_storage_2d<bgra8unorm, write>;
@group(3) @binding(0) var<storage, read_write> buf_c: array<u32>;

var<immediate> imm_b: vec4<f32>;
var<private> priv_b: f32 = 2.0;
var<workgroup> wg_c: array<u32, 4>;

fn helper_fn(x: f32) -> f32 {
    return x * GAIN;
}

fn helper_b(uv: vec2<f32>) -> vec4<f32> {
    priv_b = imm_b.x;
    return textureSample(tex, samp, uv) + buf_b[0] * priv_b;
}

struct VsOutA {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) tag: u32,
}

@vertex
fn vs_a(@builtin(vertex_index) vid: u32, @location(3) a: u32) -> VsOutA {
    // Shadows `@group(1)` `tex`; must not pull set 1 into `vs_a`.
    let tex = 1.0;
    let s = helper_fn(tex);
    return VsOutA(vec4<f32>(f32(vid) * 0.5, f32(a), u_a.color.x * s, 1.0), a + vid);
}

@fragment
fn fs_a(@location(0) @interpolate(flat) tag: u32) -> @location(0) vec4<f32> {
    return vec4<f32>(u_a.color.rgb, f32(tag));
}

struct VsOutB {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(linear, centroid) uv: vec2<f32>,
}

@vertex
fn vs_b(@builtin(vertex_index) vid: u32, @location(3) b: vec2<u32>) -> VsOutB {
    return VsOutB(vec4<f32>(f32(vid), f32(b.x), f32(b.y), 1.0), vec2<f32>(f32(b.x), f32(b.y)));
}

@fragment
fn fs_b(@location(0) @interpolate(linear, centroid) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = helper_b(uv);
    textureStore(out_r8, vec2<i32>(0, 0), c);
    textureStore(out_bgra, vec2<i32>(0, 0), c);
    return c;
}

@compute @workgroup_size(4)
fn cs_c(@builtin(local_invocation_index) li: u32) {
    wg_c[li] = li + 1u;
    workgroupBarrier();
    buf_c[li] = wg_c[li];
}
"#;

#[derive(Default)]
struct ModuleSummary {
    caps: HashSet<u32>,
    entry_points: Vec<String>,
    vars: Vec<(u32, u32)>,
    descriptor_sets: HashMap<u32, u32>,
    locations: HashMap<u32, u32>,
    builtins: HashMap<u32, u32>,
}

fn decode_name(words: &[u32]) -> String {
    let mut bytes = Vec::new();
    for &w in words {
        let le = w.to_le_bytes();
        if let Some(nul) = le.iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&le[..nul]);
            break;
        }
        bytes.extend_from_slice(&le);
    }
    String::from_utf8(bytes).expect("valid UTF-8 SPIR-V literal")
}

fn summarize(words: &[u32]) -> ModuleSummary {
    let mut out = ModuleSummary::default();
    for_each_spv_inst(words, |op, inst| match op {
        OP_CAPABILITY if inst.len() == 2 => {
            out.caps.insert(inst[1]);
        }
        OP_ENTRY_POINT if inst.len() >= 4 => {
            out.entry_points.push(decode_name(&inst[3..]));
        }
        OP_VARIABLE if inst.len() >= 4 => {
            out.vars.push((inst[2], inst[3]));
        }
        OP_DECORATE if inst.len() >= 4 => match inst[2] {
            DEC_DESCRIPTOR_SET => {
                out.descriptor_sets.insert(inst[1], inst[3]);
            }
            DEC_LOCATION => {
                out.locations.insert(inst[1], inst[3]);
            }
            DEC_BUILTIN => {
                out.builtins.insert(inst[1], inst[3]);
            }
            _ => {}
        },
        _ => {}
    });
    out
}

impl ModuleSummary {
    fn sets(&self) -> HashSet<u32> {
        self.descriptor_sets.values().copied().collect()
    }

    fn count_sc(&self, sc: u32) -> usize {
        self.vars.iter().filter(|&&(_, c)| c == sc).count()
    }
}

fn compile_ep(ep: &str, gain: f64) -> Vec<u32> {
    let mut overrides = BTreeMap::new();
    overrides.insert("GAIN".to_owned(), gain);
    let words = compile_to_spv(
        MULTI_ENTRY_WGSL,
        &SpvOptions { overrides, entry_point: Some(ep.to_owned()), shader_f16: false },
    )
    .unwrap_or_else(|e| panic!("entry point '{ep}' failed to compile: {e}"));
    verify_spirv_with_spirv_val(&format!("entry_point_{ep}"), &words);
    words
}

#[test]
fn single_entry_point_strips_unreachable_globals_and_caps() {
    let vs_a_words = compile_ep("vs_a", 1.0);
    let vs_a = summarize(&vs_a_words);
    assert_eq!(vs_a.entry_points, vec!["vs_a"]);
    assert_eq!(vs_a.sets(), HashSet::from([0]), "shadowed `tex` and sets 1..3 must be absent");
    assert_eq!(vs_a.count_sc(SC_UNIFORM), 1);
    for forbidden in [SC_UNIFORM_CONSTANT, SC_STORAGE_BUFFER, SC_PUSH_CONSTANT, SC_PRIVATE, SC_WORKGROUP] {
        assert_eq!(vs_a.count_sc(forbidden), 0, "vs_a must drop storage class {forbidden}");
    }
    assert!(!vs_a.caps.contains(&CAP_STORAGE_IMAGE_EXTENDED_FORMATS));
    assert!(!vs_a.caps.contains(&CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT));
    assert_eq!(vs_a.count_sc(SC_INPUT), 2);
    assert_eq!(vs_a.count_sc(SC_OUTPUT), 2);
    assert!(vs_a.vars.iter().any(|&(id, sc)| sc == SC_INPUT && vs_a.builtins.get(&id) == Some(&BI_VERTEX_INDEX)));
    assert!(vs_a.vars.iter().any(|&(id, sc)| sc == SC_INPUT && vs_a.locations.get(&id) == Some(&3)));
    assert!(vs_a.vars.iter().any(|&(id, sc)| sc == SC_OUTPUT && vs_a.builtins.get(&id) == Some(&BI_POSITION)));
    assert!(vs_a.vars.iter().any(|&(id, sc)| sc == SC_OUTPUT && vs_a.locations.get(&id) == Some(&0)));

    let fs_a = summarize(&compile_ep("fs_a", 1.0));
    assert_eq!(fs_a.entry_points, vec!["fs_a"]);
    assert_eq!(fs_a.sets(), HashSet::from([0]));
    for forbidden in [SC_UNIFORM_CONSTANT, SC_STORAGE_BUFFER, SC_PUSH_CONSTANT, SC_PRIVATE, SC_WORKGROUP] {
        assert_eq!(fs_a.count_sc(forbidden), 0, "fs_a must drop storage class {forbidden}");
    }
    assert!(!fs_a.caps.contains(&CAP_STORAGE_IMAGE_EXTENDED_FORMATS));
    assert!(!fs_a.caps.contains(&CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT));
    assert_eq!((fs_a.count_sc(SC_INPUT), fs_a.count_sc(SC_OUTPUT)), (1, 1));

    let vs_b = summarize(&compile_ep("vs_b", 1.0));
    assert_eq!(vs_b.entry_points, vec!["vs_b"]);
    assert!(vs_b.sets().is_empty(), "vs_b uses no resource sets");
    assert_eq!((vs_b.count_sc(SC_INPUT), vs_b.count_sc(SC_OUTPUT)), (2, 2));

    let fs_b = summarize(&compile_ep("fs_b", 1.0));
    assert_eq!(fs_b.entry_points, vec!["fs_b"]);
    assert_eq!(fs_b.sets(), HashSet::from([1, 2]));
    assert_eq!(fs_b.count_sc(SC_UNIFORM), 0);
    assert_eq!(fs_b.count_sc(SC_WORKGROUP), 0);
    assert_eq!(fs_b.count_sc(SC_PUSH_CONSTANT), 1);
    assert_eq!(fs_b.count_sc(SC_PRIVATE), 1);
    assert!(fs_b.caps.contains(&CAP_STORAGE_IMAGE_EXTENDED_FORMATS));
    assert!(fs_b.caps.contains(&CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT));

    let cs_c = summarize(&compile_ep("cs_c", 1.0));
    assert_eq!(cs_c.entry_points, vec!["cs_c"]);
    assert_eq!(cs_c.sets(), HashSet::from([3]));
    assert_eq!(cs_c.count_sc(SC_WORKGROUP), 1);
    assert_eq!(cs_c.count_sc(SC_STORAGE_BUFFER), 1);
    assert_eq!(cs_c.count_sc(SC_UNIFORM), 0);
    assert_eq!(cs_c.count_sc(SC_UNIFORM_CONSTANT), 0);

    let vs_a_other_gain = compile_ep("vs_a", 2.5);
    assert_ne!(vs_a_words, vs_a_other_gain, "distinct override values must emit distinct SPIR-V");
}

#[test]
fn missing_or_non_entry_point_is_rejected() {
    for bad in ["missing", "helper_fn"] {
        let err = compile_to_spv(
            MULTI_ENTRY_WGSL,
            &SpvOptions { entry_point: Some(bad.to_owned()), ..Default::default() },
        )
        .expect_err(&format!("'{bad}' must be rejected"));
        assert!(err.to_string().contains("not found"), "unexpected error for '{bad}': {err}");
    }
}
