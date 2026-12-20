//! Cross-platform unit tests for canonical pipeline override keys and single-stage SPIR-V hooks.

#![forbid(unsafe_code)]

use crate::shader_hash::{canonicalize_constants, source_hash, variant_key};

#[test]
fn canonicalize_constants_sorts_dedups_and_normalizes_neg_zero() {
    assert!(canonicalize_constants(&[]).is_empty());

    let raw = [("z", 3.0), ("a", -0.0), ("m", 1.0), ("a", 0.0), ("z", 9.0), ("neg", -0.0)];
    let canon = canonicalize_constants(&raw);
    assert_eq!(canon.len(), 4);
    assert_eq!(canon[0].0, "a");
    assert_eq!(canon[0].1.to_bits(), 0.0f64.to_bits());
    assert_eq!(canon[1], ("m", 1.0));
    assert_eq!(canon[2].0, "neg");
    assert_eq!(canon[2].1.to_bits(), 0.0f64.to_bits());
    assert_eq!(canon[3], ("z", 9.0));

    let neg_zero = canonicalize_constants(&[("k", -0.0)]);
    let pos_zero = canonicalize_constants(&[("k", 0.0)]);
    assert_eq!(neg_zero[0].1.to_bits(), pos_zero[0].1.to_bits());

    let hash = source_hash("@compute @workgroup_size(1) fn main() {}");
    assert_eq!(
        variant_key(&hash, &raw),
        variant_key(&hash, &[("a", 0.0), ("m", 1.0), ("neg", 0.0), ("z", 9.0)])
    );
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn parse_spv_and_emit_spv_stage_hooks_resolve_and_validate() {
    use crate::wgsl_hooks::{HookShaderStage, ParsedWgsl, SpvStageEmitRequest};

    const SPIRV_MAGIC: u32 = 0x0723_0203;
    const MULTI_WGSL: &str = r#"
override GAIN: f32 = 1.0;
@vertex fn vs_a() -> @builtin(position) vec4<f32> { return vec4<f32>(GAIN, 0.0, 0.0, 1.0); }
@vertex fn vs_b() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, GAIN, 0.0, 1.0); }
@fragment fn fs_only() -> @location(0) vec4<f32> { return vec4<f32>(GAIN); }
@compute @workgroup_size(1) fn cs_only() {}
"#;
    const F16_WGSL: &str = "enable f16; @group(0) @binding(0) var<storage, read_write> b: array<f16>; @compute @workgroup_size(1) fn main() { b[0] = 1.0h; }";
    const NO_COMPUTE_WGSL: &str = "@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";

    let _installed = crate::wgsl_hooks_tests::install_test_wgsl_hooks();
    let table = crate::wgsl_hooks::get().expect("test wgsl hooks installed");

    let parsed = (table.parse_spv)("multi", MULTI_WGSL, false).expect("parse valid WGSL");
    let bad_labeled = (table.parse_spv)("my_shader", "not valid wgsl", false).err().expect("invalid WGSL");
    assert!(bad_labeled.starts_with("my_shader:"), "expected label prefix: {bad_labeled}");
    let bad_unlabeled = (table.parse_spv)("", "not valid wgsl", false).err().expect("invalid WGSL");
    assert!(!bad_unlabeled.starts_with(':'), "unexpected leading colon: {bad_unlabeled}");

    let f16_err = (table.parse_spv)("f16", F16_WGSL, false).err().expect("f16 rejected");
    assert!(f16_err.contains("SHADER_F16"), "unexpected f16 error: {f16_err}");
    assert!((table.parse_spv)("f16", F16_WGSL, true).is_ok());

    let req = |stage, entry_point, constants: &'static [(&'static str, f64)]| SpvStageEmitRequest {
        stage,
        entry_point,
        constants,
        shader_f16: false,
    };

    let vs_a = (table.emit_spv_stage)(&parsed, &req(HookShaderStage::Vertex, Some("vs_a"), &[]))
        .expect("emit vs_a");
    assert_eq!(vs_a.entry_point, "vs_a");
    assert_eq!(vs_a.words.first().copied(), Some(SPIRV_MAGIC));

    let vs_a_scaled = (table.emit_spv_stage)(
        &parsed,
        &req(HookShaderStage::Vertex, Some("vs_a"), &[("GAIN", 4.0)]),
    )
    .expect("emit vs_a with override");
    assert_ne!(vs_a.words, vs_a_scaled.words);

    assert!(
        (table.emit_spv_stage)(&parsed, &req(HookShaderStage::Fragment, Some("vs_a"), &[])).is_err(),
        "stage mismatch must fail"
    );
    assert!(
        (table.emit_spv_stage)(&parsed, &req(HookShaderStage::Vertex, Some("missing"), &[])).is_err(),
        "missing entry point must fail"
    );

    let fs = (table.emit_spv_stage)(&parsed, &req(HookShaderStage::Fragment, None, &[]))
        .expect("unique fragment entry resolves");
    assert_eq!(fs.entry_point, "fs_only");
    let cs = (table.emit_spv_stage)(&parsed, &req(HookShaderStage::Compute, None, &[]))
        .expect("unique compute entry resolves");
    assert_eq!(cs.entry_point, "cs_only");

    assert!(
        (table.emit_spv_stage)(&parsed, &req(HookShaderStage::Vertex, None, &[])).is_err(),
        "ambiguous vertex stage must fail"
    );
    let no_cs = (table.parse_spv)("no_cs", NO_COMPUTE_WGSL, false).expect("parse no_cs");
    assert!(
        (table.emit_spv_stage)(&no_cs, &req(HookShaderStage::Compute, None, &[])).is_err(),
        "absent compute stage must fail"
    );

    let bogus: ParsedWgsl = Box::new(0u8);
    assert!((table.emit_spv_stage)(&bogus, &req(HookShaderStage::Fragment, None, &[])).is_err());
}
