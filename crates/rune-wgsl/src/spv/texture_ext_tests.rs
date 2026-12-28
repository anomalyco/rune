//! SPIR-V 1.3 regression tests for `texture_storage_2d_array`, `texture_storage_3d`, depth
//! `textureGather`, and `texture_cube<T>`.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::builtins_tests::for_each_spv_inst;
use super::texture::{
    IMG_OP_BIAS, IMG_OP_CONST_OFFSET, IMG_OP_GRAD, IMG_OP_LOD, OP_IMAGE_GATHER,
    OP_IMAGE_QUERY_LEVELS,
};
use super::{
    CAP_STORAGE_IMAGE_EXTENDED_FORMATS, CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT,
    CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT, OP_CAPABILITY, OP_COMPOSITE_CONSTRUCT,
    OP_COMPOSITE_EXTRACT, OP_CONSTANT, OP_CONSTANT_COMPOSITE, OP_IMAGE_QUERY_SIZE,
    OP_IMAGE_QUERY_SIZE_LOD, OP_IMAGE_READ, OP_IMAGE_SAMPLE_EXPLICIT_LOD,
    OP_IMAGE_SAMPLE_IMPLICIT_LOD, OP_IMAGE_WRITE, OP_LOAD, OP_TYPE_FLOAT, OP_TYPE_IMAGE,
    OP_TYPE_INT, OP_TYPE_VECTOR, OP_VECTOR_SHUFFLE, SpvOptions,
};
use crate::compile_to_spv;
use crate::tests::verify_spirv_with_spirv_val;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TyKind {
    I32,
    U32,
    F32,
    VecI32(u32),
    VecU32(u32),
    VecF32(u32),
}

struct SpvTypes {
    types: HashMap<u32, TyKind>,
    val_ty: HashMap<u32, u32>,
    const_i32: HashMap<u32, i32>,
    const_v2: HashMap<u32, [i32; 2]>,
}

impl SpvTypes {
    fn from_spv(words: &[u32]) -> Self {
        let mut types = HashMap::new();
        let mut val_ty = HashMap::new();
        let mut const_i32 = HashMap::new();
        let mut const_v2 = HashMap::new();
        for_each_spv_inst(words, |op, inst| match op {
            OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 => {
                types.insert(inst[1], if inst[3] == 1 { TyKind::I32 } else { TyKind::U32 });
            }
            OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => {
                types.insert(inst[1], TyKind::F32);
            }
            OP_TYPE_VECTOR if inst.len() >= 4 => {
                let vk = match types.get(&inst[2]) {
                    Some(TyKind::I32) => Some(TyKind::VecI32(inst[3])),
                    Some(TyKind::U32) => Some(TyKind::VecU32(inst[3])),
                    Some(TyKind::F32) => Some(TyKind::VecF32(inst[3])),
                    _ => None,
                };
                if let Some(k) = vk {
                    types.insert(inst[1], k);
                }
            }
            OP_CONSTANT if inst.len() >= 4 => {
                val_ty.insert(inst[2], inst[1]);
                const_i32.insert(inst[2], inst[3] as i32);
            }
            OP_CONSTANT_COMPOSITE if inst.len() >= 5 => {
                val_ty.insert(inst[2], inst[1]);
                if let (Some(&x), Some(&y)) = (const_i32.get(&inst[3]), const_i32.get(&inst[4])) {
                    const_v2.insert(inst[2], [x, y]);
                }
            }
            OP_LOAD | OP_COMPOSITE_CONSTRUCT | OP_COMPOSITE_EXTRACT | OP_VECTOR_SHUFFLE
                if inst.len() >= 3 =>
            {
                val_ty.insert(inst[2], inst[1]);
            }
            _ => {}
        });
        Self { types, val_ty, const_i32, const_v2 }
    }

    fn kind(&self, ty_id: u32) -> Option<TyKind> {
        self.types.get(&ty_id).copied()
    }

    fn val_kind(&self, val_id: u32) -> Option<TyKind> {
        self.val_ty.get(&val_id).and_then(|t| self.types.get(t)).copied()
    }
}

#[test]
fn storage_2d_array_and_3d_load_store_dims_and_layers_pass_spirv_val() {
    let src = r#"
alias ArrWrite = texture_storage_2d_array<rgba16float, write>;
alias VolRw = texture_storage_3d<rgba16float, read_write>;

@group(0) @binding(0) var s_arr_w: ArrWrite;
@group(0) @binding(1) var s_arr_r: texture_storage_2d_array<r32uint, read>;
@group(0) @binding(2) var s_3d_rw: VolRw;
@group(0) @binding(3) var s_3d_i: texture_storage_3d<r32sint, read>;
@group(0) @binding(4) var s_arr_ext: texture_storage_2d_array<rg32float, write>;
@group(0) @binding(5) var s_3d_bgra: texture_storage_3d<bgra8unorm, read_write>;

fn helper_store_arr(t: texture_storage_2d_array<rgba16float, write>, c: vec2<i32>, l: i32, v: vec4<f32>) {
    textureStore(t, c, l, v);
}

fn helper_load_3d(t: texture_storage_3d<r32sint, read>, c: vec3<i32>) -> vec4<i32> {
    return textureLoad(t, c);
}

fn helper_dims_3d(t: VolRw) -> vec3<u32> {
    return textureDimensions(t);
}

@compute @workgroup_size(1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let d2: vec2<u32> = textureDimensions(s_arr_w);
    let layers: u32 = textureNumLayers(s_arr_w);
    let d3: vec3<u32> = helper_dims_3d(s_3d_rw);
    let d3_direct: vec3<u32> = textureDimensions(s_3d_i);

    let ru: vec4<u32> = textureLoad(s_arr_r, vec2<i32>(i32(gid.x), i32(gid.y)), gid.z);
    let ri: vec4<i32> = helper_load_3d(s_3d_i, vec3<i32>(gid));
    let rf: vec4<f32> = textureLoad(s_3d_rw, gid);
    let rb: vec4<f32> = textureLoad(s_3d_bgra, vec3<i32>(0, 0, 0));

    let v = rf + rb + vec4<f32>(
        f32(d2.x + d2.y + layers),
        f32(d3.z + d3_direct.z),
        f32(ru.x),
        f32(ri.x),
    );
    helper_store_arr(s_arr_w, vec2<i32>(0, 1), 2, v);
    textureStore(s_arr_ext, gid.xy, 1u, v);
    textureStore(s_3d_rw, vec3<i32>(gid), v);
    textureStore(s_3d_bgra, gid, v);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("storage 2d_array and 3d shader compiles");
    let tbl = SpvTypes::from_spv(&spv);
    let mut caps = Vec::new();
    let mut storage_imgs = Vec::new();
    let mut img_reads = Vec::new();
    let mut img_writes = Vec::new();
    let mut query_sizes = Vec::new();
    let mut shuffles = 0usize;
    let mut layer_extracts = 0usize;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 => caps.push(inst[1]),
        OP_TYPE_IMAGE if inst.len() >= 9 && inst[7] == 2 => {
            // (elem_kind, dim, depth, arrayed, ms, fmt)
            storage_imgs.push((tbl.kind(inst[2]), inst[3], inst[4], inst[5], inst[6], inst[8]));
        }
        OP_IMAGE_READ if inst.len() >= 5 => {
            img_reads.push((tbl.kind(inst[1]), tbl.val_kind(inst[4])));
        }
        OP_IMAGE_WRITE if inst.len() >= 4 => {
            img_writes.push(tbl.val_kind(inst[2]));
        }
        OP_IMAGE_QUERY_SIZE if inst.len() == 4 => {
            query_sizes.push(tbl.kind(inst[1]));
        }
        OP_VECTOR_SHUFFLE if inst.len() == 7 && tbl.kind(inst[1]) == Some(TyKind::VecU32(2)) => {
            shuffles += 1;
        }
        OP_COMPOSITE_EXTRACT if inst.len() == 5 && inst[4] == 2 && tbl.kind(inst[1]) == Some(TyKind::U32) => {
            layer_extracts += 1;
        }
        _ => {}
    });

    assert!(caps.contains(&50), "expected ImageQuery (50)");
    assert!(caps.contains(&CAP_STORAGE_IMAGE_EXTENDED_FORMATS));
    assert!(caps.contains(&CAP_STORAGE_IMAGE_READ_WITHOUT_FORMAT));
    assert!(caps.contains(&CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT));
    // rgba16float=2, r32uint=33, r32sint=24, rg32float=6, bgra8unorm=0
    assert!(storage_imgs.contains(&(Some(TyKind::F32), 1, 0, 1, 0, 2)));
    assert!(storage_imgs.contains(&(Some(TyKind::U32), 1, 0, 1, 0, 33)));
    assert!(storage_imgs.contains(&(Some(TyKind::F32), 2, 0, 0, 0, 2)));
    assert!(storage_imgs.contains(&(Some(TyKind::I32), 2, 0, 0, 0, 24)));
    assert!(storage_imgs.contains(&(Some(TyKind::F32), 1, 0, 1, 0, 6)));
    assert!(storage_imgs.contains(&(Some(TyKind::F32), 2, 0, 0, 0, 0)));
    assert_eq!(img_reads.len(), 4);
    assert_eq!(img_writes.len(), 4);
    // All 4 OpImageQuerySize calls (s_arr_w dims, s_arr_w layers, s_3d_rw dims, s_3d_i dims) return vec3<u32>.
    assert_eq!(query_sizes, vec![Some(TyKind::VecU32(3)); 4]);
    // At least one vec2<u32> shuffle for textureDimensions(s_arr_w) (plus gid.xy).
    assert!(shuffles >= 1);
    assert!(layer_extracts >= 1);
    verify_spirv_with_spirv_val("storage_2d_array_and_3d", &spv);

    for (label, bad, needle) in [
        ("arr store 3 args", "@group(0) @binding(0) var t: texture_storage_2d_array<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { textureStore(t, vec2<i32>(0), vec4<f32>(1.0)); }", "takes 4 arguments"),
        ("2d store 4 args", "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { textureStore(t, vec2<i32>(0), 0, vec4<f32>(1.0)); }", "takes 3 arguments"),
        ("3d store 4 args", "@group(0) @binding(0) var t: texture_storage_3d<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { textureStore(t, vec3<i32>(0), 0, vec4<f32>(1.0)); }", "takes 3 arguments"),
        ("3d store vec2", "@group(0) @binding(0) var t: texture_storage_3d<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { textureStore(t, vec2<i32>(0), vec4<f32>(1.0)); }", "vec3<i32> or vec3<u32>"),
        ("arr load 2 args", "@group(0) @binding(0) var t: texture_storage_2d_array<rgba8unorm, read>; @compute @workgroup_size(1) fn f() { _ = textureLoad(t, vec2<i32>(0)); }", "takes 3 arguments"),
        ("3d load 3 args", "@group(0) @binding(0) var t: texture_storage_3d<rgba8unorm, read>; @compute @workgroup_size(1) fn f() { _ = textureLoad(t, vec3<i32>(0), 0); }", "takes 2 arguments"),
        ("arr load write-only", "@group(0) @binding(0) var t: texture_storage_2d_array<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { _ = textureLoad(t, vec2<i32>(0), 0); }", "write-only"),
        ("3d store read-only", "@group(0) @binding(0) var t: texture_storage_3d<rgba8unorm, read>; @compute @workgroup_size(1) fn f() { textureStore(t, vec3<i32>(0), vec4<f32>(0.0)); }", "read-only"),
        ("3d num layers", "@group(0) @binding(0) var t: texture_storage_3d<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { _ = textureNumLayers(t); }", "textureNumLayers only supports"),
        ("storage dims level", "@group(0) @binding(0) var t: texture_storage_2d_array<rgba8unorm, write>; @compute @workgroup_size(1) fn f() { _ = textureDimensions(t, 0); }", "does not accept a level"),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}

#[test]
fn texture_gather_depth_2d_and_array_pass_spirv_val() {
    let src = r#"
const OFF = vec2<i32>(1, -1);
@group(0) @binding(0) var d2: texture_depth_2d;
@group(0) @binding(1) var d2a: texture_depth_2d_array;
@group(0) @binding(2) var smp: sampler;

fn helper_gather(t: texture_depth_2d_array, s: sampler, uv: vec2<f32>) -> vec4<f32> {
    return textureGather(t, s, uv, 1u, vec2<i32>(-1, 2));
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let g0: vec4<f32> = textureGather(d2, smp, uv);
    let g1: vec4<f32> = textureGather(d2, smp, uv, OFF);
    let g2: vec4<f32> = textureGather(d2a, smp, uv, 0);
    let g3: vec4<f32> = helper_gather(d2a, smp, uv);
    return g0 + g1 + g2 + g3;
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("depth textureGather compiles");
    let tbl = SpvTypes::from_spv(&spv);
    let mut comps = Vec::new();
    let mut offsets = Vec::new();
    let mut depth_imgs = Vec::new();

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_IMAGE if inst.len() >= 9 && inst[4] == 1 => {
            depth_imgs.push((inst[3], inst[5], inst[6], inst[7]));
        }
        OP_IMAGE_GATHER if inst.len() >= 6 => {
            assert_eq!(tbl.kind(inst[1]), Some(TyKind::VecF32(4)));
            comps.push(tbl.const_i32[&inst[5]]);
            if inst.get(6) == Some(&IMG_OP_CONST_OFFSET) && inst.len() >= 8 {
                offsets.push(tbl.const_v2[&inst[7]]);
            }
        }
        _ => {}
    });

    assert!(depth_imgs.contains(&(1, 0, 0, 1)));
    assert!(depth_imgs.contains(&(1, 1, 0, 1)));
    assert_eq!(comps, vec![0, 0, 0, 0]);
    assert_eq!(offsets.len(), 2);
    assert!(offsets.contains(&[1, -1]));
    assert!(offsets.contains(&[-1, 2]));
    verify_spirv_with_spirv_val("texture_gather_depth", &spv);

    for (label, bad, needle) in [
        ("depth ms", "@group(0) @binding(0) var d: texture_depth_multisampled_2d; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(d, s, vec2<f32>(0.5)); }", "multisampled"),
        ("depth array missing layer", "@group(0) @binding(0) var d: texture_depth_2d_array; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(d, s, vec2<f32>(0.5)); }", "requires array index"),
        ("depth 2d extra arg", "@group(0) @binding(0) var d: texture_depth_2d; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(d, s, vec2<f32>(0.5), 0, vec2<i32>(1, 0)); }", "takes 3 or 4 arguments"),
        ("depth array extra arg", "@group(0) @binding(0) var d: texture_depth_2d_array; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(d, s, vec2<f32>(0.5), 0, vec2<i32>(1, 0), 0); }", "takes 4 or 5 arguments"),
        ("depth with component", "@group(0) @binding(0) var d: texture_depth_2d; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(0, d, s, vec2<f32>(0.5)); }", "textureGather only supports"),
        ("depth comparison sampler", "@group(0) @binding(0) var d: texture_depth_2d; @group(0) @binding(1) var s: sampler_comparison; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(d, s, vec2<f32>(0.5)); }", "requires a sampler"),
        ("depth non-const offset", "@group(0) @binding(0) var d: texture_depth_2d; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { let o = vec2<i32>(1, 0); return textureGather(d, s, vec2<f32>(0.5), o); }", "constant vec2<i32>"),
        ("sampled 3 args", "@group(0) @binding(0) var t: texture_2d<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(t, s, vec2<f32>(0.5)); }", "at least 4 arguments"),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}

#[test]
fn texture_cube_sample_gather_dims_and_levels_pass_spirv_val() {
    let src = r#"
alias EnvCube = texture_cube<f32>;
@group(0) @binding(0) var env_f: EnvCube;
@group(0) @binding(1) var env_i: texture_cube<i32>;
@group(0) @binding(2) var env_u: texture_cube<u32>;
@group(0) @binding(3) var smp: sampler;

fn helper_cube(t: texture_cube<f32>, s: sampler, dir: vec3<f32>) -> vec4<f32> {
    return textureSampleLevel(t, s, dir, 2.0);
}

@fragment
fn fs_main(@location(0) dir: vec3<f32>) -> @location(0) vec4<f32> {
    let d0: vec2<u32> = textureDimensions(env_f);
    let d1: vec2<u32> = textureDimensions(env_i, 1);
    let lv: u32 = textureNumLevels(env_f) + textureNumLevels(env_u);
    let s0 = textureSample(env_f, smp, dir);
    let s1 = helper_cube(env_f, smp, dir);
    let s2 = textureSampleBias(env_f, smp, dir, 0.5);
    let s3 = textureSampleGrad(env_f, smp, dir, vec3<f32>(0.01, 0.0, 0.0), vec3<f32>(0.0, 0.01, 0.0));
    let gf: vec4<f32> = textureGather(0, env_f, smp, dir);
    let gu: vec4<u32> = textureGather(2u, env_u, smp, dir);
    return s0 + s1 + s2 + s3 + gf + vec4<f32>(f32(d0.x + d1.y + lv), f32(gu.x), 0.0, 1.0);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("texture_cube shader compiles");
    let tbl = SpvTypes::from_spv(&spv);
    let mut has_image_query = false;
    let mut cube_elems = Vec::new();
    let mut imp_masks = Vec::new();
    let mut exp_masks = Vec::new();
    let mut gather_rets = Vec::new();
    let mut query_size_lod = 0usize;
    let mut query_levels = 0usize;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 && inst[1] == 50 => has_image_query = true,
        // Dim=Cube(3), Depth=0, Arrayed=0, MS=0, Sampled=1, Format=Unknown(0)
        OP_TYPE_IMAGE if matches!(inst.get(3..9), Some([3, 0, 0, 0, 1, 0])) => {
            cube_elems.push(tbl.kind(inst[2]));
        }
        OP_IMAGE_SAMPLE_IMPLICIT_LOD if inst.len() >= 5 => {
            assert_eq!(tbl.kind(inst[1]), Some(TyKind::VecF32(4)));
            imp_masks.push(inst.get(5).copied().unwrap_or(0));
        }
        OP_IMAGE_SAMPLE_EXPLICIT_LOD if inst.len() >= 7 => {
            assert_eq!(tbl.kind(inst[1]), Some(TyKind::VecF32(4)));
            exp_masks.push(inst[5]);
        }
        OP_IMAGE_GATHER if inst.len() == 6 => {
            gather_rets.push(tbl.kind(inst[1]));
        }
        OP_IMAGE_QUERY_SIZE_LOD if inst.len() == 5 => {
            assert_eq!(tbl.kind(inst[1]), Some(TyKind::VecU32(2)));
            query_size_lod += 1;
        }
        OP_IMAGE_QUERY_LEVELS if inst.len() == 4 => {
            assert_eq!(tbl.kind(inst[1]), Some(TyKind::U32));
            query_levels += 1;
        }
        _ => {}
    });

    assert!(has_image_query, "expected ImageQuery (50)");
    assert_eq!(cube_elems.len(), 3);
    assert!(cube_elems.contains(&Some(TyKind::F32)));
    assert!(cube_elems.contains(&Some(TyKind::I32)));
    assert!(cube_elems.contains(&Some(TyKind::U32)));
    assert_eq!(imp_masks, vec![0, IMG_OP_BIAS]);
    assert_eq!(exp_masks, vec![IMG_OP_LOD, IMG_OP_GRAD]);
    assert_eq!(gather_rets, vec![Some(TyKind::VecF32(4)), Some(TyKind::VecU32(4))]);
    assert_eq!(query_size_lod, 2);
    assert_eq!(query_levels, 2);
    verify_spirv_with_spirv_val("texture_cube_builtins", &spv);

    for (label, bad, needle) in [
        ("cube sample vec2", "@group(0) @binding(0) var t: texture_cube<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSample(t, s, vec2<f32>(0.5)); }", "vec3 numeric"),
        ("cube sample offset", "@group(0) @binding(0) var t: texture_cube<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSample(t, s, vec3<f32>(1.0), vec2<i32>(0, 1)); }", "does not support an offset"),
        ("cube level offset", "@group(0) @binding(0) var t: texture_cube<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSampleLevel(t, s, vec3<f32>(1.0), 0.0, vec2<i32>(0, 1)); }", "does not support an offset"),
        ("cube bias offset", "@group(0) @binding(0) var t: texture_cube<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSampleBias(t, s, vec3<f32>(1.0), 0.0, vec2<i32>(0, 1)); }", "does not support an offset"),
        ("cube grad offset", "@group(0) @binding(0) var t: texture_cube<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureSampleGrad(t, s, vec3<f32>(1.0), vec3<f32>(0.1), vec3<f32>(0.1), vec2<i32>(0, 1)); }", "does not support an offset"),
        ("cube gather offset", "@group(0) @binding(0) var t: texture_cube<f32>; @group(0) @binding(1) var s: sampler; @fragment fn f() -> @location(0) vec4<f32> { return textureGather(0, t, s, vec3<f32>(1.0), vec2<i32>(0, 1)); }", "does not support an offset"),
        ("cube load", "@group(0) @binding(0) var t: texture_cube<f32>; @fragment fn f() -> @location(0) vec4<f32> { return textureLoad(t, vec2<i32>(0), 0); }", "does not support texture_cube"),
        ("cube array rejected", "@group(0) @binding(0) var t: texture_cube_array<f32>; @fragment fn f() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }", "texture_cube_array"),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}
