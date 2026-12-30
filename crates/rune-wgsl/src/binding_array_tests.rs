use super::{
    HlslOptions, MslBindTarget, MslOptions, Scalar, SpvOptions, Type, compile_to_hlsl,
    compile_to_msl, compile_to_spv, parse_and_validate,
};

const REPRO: &str = r#"
@group(0) @binding(0) var mats: binding_array<texture_2d<f32>, 16>;
@group(0) @binding(1) var samp: sampler;

@fragment
fn fs_main(@location(0) uv: vec2<f32>, @location(1) @interpolate(flat) mat_id: u32) -> @location(0) vec4<f32> {
    return textureSample(mats[mat_id], samp, uv);
}
"#;

fn spv_insts(words: &[u32]) -> Vec<(u16, &[u32])> {
    let mut out = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xffff) as u16;
        assert!(wc >= 1 && i + wc <= words.len(), "malformed SPIR-V word count at {i}");
        out.push((op, &words[i + 1..i + wc]));
        i += wc;
    }
    out
}

fn spv_str(words: &[u32]) -> String {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for w in words {
        for b in w.to_le_bytes() {
            if b == 0 {
                return String::from_utf8(bytes).expect("valid utf8");
            }
            bytes.push(b);
        }
    }
    String::from_utf8(bytes).expect("valid utf8")
}

#[test]
fn binding_array_parses_and_validates_const_lengths() {
    let m = parse_and_validate(REPRO).expect("repro should validate");
    let g = m.globals().iter().find(|g| g.name == "mats").expect("mats global");
    assert_eq!(g.ty, Type::BindingArray { elem: Box::new(Type::Texture2d(Scalar::F32)), len: 16 });

    let const_src = r#"
const N: u32 = 4u;
@group(0) @binding(0) var a: binding_array<texture_2d<f32>, N>;
@group(0) @binding(1) var b: binding_array<texture_cube<f32>, N + 2u>;
@group(0) @binding(2) var c: binding_array<texture_depth_2d, 2>;
@group(0) @binding(3) var d: binding_array<texture_2d<u32>, 3>;
@group(0) @binding(4) var s: sampler;
@fragment
fn fs(@location(0) uv: vec2<f32>, @location(1) @interpolate(flat) i: u32) -> @location(0) vec4<f32> {
    let x = textureSample(a[i], s, uv);
    let y = textureLoad(d[i], vec2<i32>(0, 0), 0);
    return x + vec4<f32>(f32(y.x), 0.0, 0.0, 0.0);
}
"#;
    let m2 = parse_and_validate(const_src).expect("const-expr lengths should validate");
    assert_eq!(
        m2.globals().iter().find(|g| g.name == "b").unwrap().ty,
        Type::BindingArray { elem: Box::new(Type::TextureCube(Scalar::F32)), len: 6 },
    );
}

#[test]
fn binding_array_rejects_invalid_forms() {
    let cases = [
        "@group(0) @binding(0) var a: binding_array<texture_2d<f32>>;",
        "@group(0) @binding(0) var a: binding_array<texture_2d<f32>, 0>;",
        "@group(0) @binding(0) var a: binding_array<sampler, 4>;",
        "@group(0) @binding(0) var a: binding_array<f32, 4>;",
        "@group(0) @binding(0) var a: binding_array<texture_external, 4>;",
        "@group(0) @binding(0) var a: binding_array<texture_multisampled_2d<f32>, 4>;",
        "@group(0) @binding(0) var a: binding_array<texture_storage_2d<rgba8unorm, write>, 4>;",
        "var<private> a: binding_array<texture_2d<f32>, 4>;",
    ];
    for src in cases {
        assert!(parse_and_validate(src).is_err(), "expected error for: {src}");
    }
}

#[test]
fn binding_array_lowers_to_msl_argument_buffer_and_direct_texture() {
    let mut opts = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    opts.binding_map.insert((0, 0), MslBindTarget { buffer: Some(0), ..Default::default() });
    opts.binding_map.insert((0, 1), MslBindTarget { sampler: Some(0), ..Default::default() });
    let out = compile_to_msl(REPRO, &opts).expect("msl arg buffer");
    assert!(out.source.contains("struct _rune_binding_array"), "{}", out.source);
    assert!(out.source.contains("constant _rune_binding_array<texture2d<float>, 16>& mats [[buffer(0)]]"), "{}", out.source);
    assert!(out.source.contains("mats["), "{}", out.source);
    assert!(out.source.contains(".sample(samp,"), "{}", out.source);

    let mut direct = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    direct.binding_map.insert((0, 0), MslBindTarget { texture: Some(2), ..Default::default() });
    direct.binding_map.insert((0, 1), MslBindTarget { sampler: Some(0), ..Default::default() });
    let out_d = compile_to_msl(REPRO, &direct).expect("msl direct");
    assert!(out_d.source.contains("metal::array<texture2d<float>, 16> mats [[texture(2)]]"), "{}", out_d.source);
}

#[test]
fn binding_array_lowers_to_hlsl_with_non_uniform_index_and_contiguous_srv_range() {
    let src = r#"
@group(0) @binding(0) var mats: binding_array<texture_2d<f32>, 16>;
@group(0) @binding(1) var extra: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

@fragment
fn fs_main(@location(0) uv: vec2<f32>, @location(1) @interpolate(flat) mat_id: u32) -> @location(0) vec4<f32> {
    return textureSample(mats[mat_id], samp, uv) + textureSample(mats[0u], samp, uv) + textureSample(extra, samp, uv);
}
"#;
    let out = compile_to_hlsl(src, &HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() })
        .expect("hlsl");
    assert!(out.source.contains("Texture2D<float4> mats[16] : register(t0, space0);"), "{}", out.source);
    assert!(out.source.contains("Texture2D<float4> extra : register(t16, space0);"), "{}", out.source);
    assert!(out.source.contains("mats[NonUniformResourceIndex("), "{}", out.source);
    assert!(out.source.contains("mats[0u]"), "{}", out.source);
}

#[test]
fn binding_array_lowers_to_spirv_with_descriptor_indexing_only_when_dynamic() {
    let words = compile_to_spv(REPRO, &SpvOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() })
        .expect("spv dynamic");
    let insts = spv_insts(&words);
    let caps: Vec<u32> = insts.iter().filter(|(op, _)| *op == 17).map(|(_, a)| a[0]).collect();
    assert!(caps.contains(&5301), "missing ShaderNonUniform: {caps:?}");
    assert!(caps.contains(&5307), "missing SampledImageArrayNonUniformIndexing: {caps:?}");

    let last_cap = insts.iter().rposition(|(op, _)| *op == 17).unwrap();
    let ext_pos = insts.iter().position(|(op, _)| *op == 10).expect("missing OpExtension");
    let imp_pos = insts.iter().position(|(op, _)| *op == 11).expect("missing OpExtInstImport");
    assert!(last_cap < ext_pos && ext_pos < imp_pos, "OpExtension out of order");
    assert_eq!(spv_str(insts[ext_pos].1), "SPV_EXT_descriptor_indexing");

    // OpTypeArray (28) of OpTypeImage (25) must not carry ArrayStride (6).
    let img_ids: Vec<u32> = insts.iter().filter(|(op, _)| *op == 25).map(|(_, a)| a[0]).collect();
    let arr_id = insts
        .iter()
        .find(|(op, a)| *op == 28 && img_ids.contains(&a[1]))
        .map(|(_, a)| a[0])
        .expect("missing OpTypeArray of OpTypeImage");
    assert!(!insts.iter().any(|(op, a)| *op == 71 && a[0] == arr_id && a[1] == 6));

    // NonUniform (5300) decorates OpAccessChain, OpLoad, and OpSampledImage results.
    let non_uniform: Vec<u32> = insts
        .iter()
        .filter(|(op, a)| *op == 71 && a.len() >= 2 && a[1] == 5300)
        .map(|(_, a)| a[0])
        .collect();
    assert_eq!(non_uniform.len(), 3, "expected NonUniform on ac, load, sampled_image: {non_uniform:?}");

    // Constant literal index must not pull in SPV_EXT_descriptor_indexing.
    let lit_src = r#"
@group(0) @binding(0) var mats: binding_array<texture_2d<f32>, 4>;
@group(0) @binding(1) var samp: sampler;
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(mats[0u], samp, uv);
}
"#;
    let lit_words = compile_to_spv(lit_src, &SpvOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() })
        .expect("spv literal");
    let lit_insts = spv_insts(&lit_words);
    assert!(!lit_insts.iter().any(|(op, _)| *op == 10), "unexpected OpExtension for literal index");
    assert!(!lit_insts.iter().any(|(op, a)| *op == 17 && (a[0] == 5301 || a[0] == 5307)));
}
