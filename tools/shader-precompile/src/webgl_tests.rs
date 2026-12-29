//! Preserved WebGL2 / GLSL ES 3.00 shader compatibility regression suite (moved from
//! `crates/rune-render-core/src/webgl_shader_tests.rs` so `rune-render` drops its `naga` dev-dep
//! without losing any GLSL ES 3.00 coverage).

use std::path::PathBuf;

use naga::{
    Expression, Function, Module, ScalarKind, TypeInner,
    back::glsl,
    front::wgsl,
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, FunctionInfo, ModuleInfo, ValidationFlags, Validator},
};

use crate::inventory::{dual_wgsl, extract_raw_wgsl, pinned_wgsl, read_lf, windfoil_wgsl};
use crate::specialize_overrides;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn check_no_non_float_vector_select(
    label: &str,
    entry_point: &str,
    module: &Module,
    info: &ModuleInfo,
) -> Result<(), String> {
    let inspect = |fn_name: &str, func: &Function, fn_info: &FunctionInfo| -> Result<(), String> {
        for (_, expr) in func.expressions.iter() {
            let Expression::Select { condition, accept, .. } = *expr else { continue };
            if !matches!(fn_info[condition].ty.inner_with(&module.types), TypeInner::Vector { .. }) {
                continue;
            }
            let accept_ty = fn_info[accept].ty.inner_with(&module.types);
            let is_float_vec = matches!(
                accept_ty,
                TypeInner::Vector { scalar, .. } if scalar.kind == ScalarKind::Float
            );
            if !is_float_vec {
                return Err(format!(
                    "{label} ({entry_point}): `{fn_name}` uses vector-condition `select` on {accept_ty:?}, \
                     which Naga lowers to GLSL `mix(...)` with non-float vectors (rejected in WebGL2 / GLSL ES 3.00)"
                ));
            }
        }
        Ok(())
    };

    for (handle, func) in module.functions.iter() {
        let name = func.name.as_deref().unwrap_or("<anon>");
        inspect(name, func, &info[handle])?;
    }
    for (idx, ep) in module.entry_points.iter().enumerate() {
        inspect(&ep.name, &ep.function, info.get_entry_point(idx))?;
    }
    Ok(())
}

fn check_webgl2_shader(
    label: &str,
    source: &str,
    constants: &[(&str, f64)],
) -> Result<Vec<(String, String)>, String> {
    let specialized = specialize_overrides(source, constants);
    let module = wgsl::parse_str(&specialized)
        .map_err(|e| format!("{label}: WGSL parse failed:\n{}", e.emit_to_string(&specialized)))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .map_err(|e| format!("{label}: WGSL validation failed: {e}"))?;

    let options = glsl::Options {
        version: glsl::Version::Embedded { version: 300, is_webgl: true },
        writer_flags: glsl::WriterFlags::ADJUST_COORDINATE_SPACE | glsl::WriterFlags::FORCE_POINT_SIZE,
        binding_map: Default::default(),
        zero_initialize_workgroup_memory: true,
    };
    let policies = BoundsCheckPolicies {
        index: BoundsCheckPolicy::Unchecked,
        buffer: BoundsCheckPolicy::Unchecked,
        image_load: BoundsCheckPolicy::Unchecked,
        binding_array: BoundsCheckPolicy::Unchecked,
    };

    let mut outputs = Vec::new();
    for ep in &module.entry_points {
        check_no_non_float_vector_select(label, &ep.name, &module, &info)?;
        let pipeline_options = glsl::PipelineOptions {
            shader_stage: ep.stage,
            entry_point: ep.name.clone(),
            multiview: None,
        };
        let mut glsl_src = String::new();
        let mut writer = glsl::Writer::new(
            &mut glsl_src,
            &module,
            &info,
            &options,
            &pipeline_options,
            policies,
        )
        .map_err(|e| format!("{label} ({}): glsl::Writer::new failed: {e}", ep.name))?;
        writer
            .write()
            .map_err(|e| format!("{label} ({}): glsl::Writer::write failed: {e}", ep.name))?;

        if !glsl_src.starts_with("#version 300 es") {
            return Err(format!("{label} ({}): expected #version 300 es header", ep.name));
        }
        if let Some(line) = glsl_src.lines().find(|l| l.trim_start().starts_with("#extension")) {
            return Err(format!("{label} ({}): emitted unsupported GLSL extension: {line}", ep.name));
        }
        for bad in ["mix(uvec", "mix(ivec", "mix(bvec"] {
            if let Some(line) = glsl_src.lines().find(|l| l.contains(bad)) {
                return Err(format!("{label} ({}): invalid GLSL ES 3.00 `{bad}`: {line}", ep.name));
            }
        }
        outputs.push((ep.name.clone(), glsl_src));
    }
    assert!(!outputs.is_empty(), "{label}: shader has no entry points");
    Ok(outputs)
}

#[path = "../../../crates/rune-render-core/src/wgsl_minify.rs"]
mod wgsl_minify;

use wgsl_minify::minify as minify_wgsl;
#[test]
fn shipped_shaders_translate_to_valid_webgl2_glsl_es_300() {
    let root = repo_root();
    let clip = read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let shader = read_lf(&root, "crates/rune-render-core/src/shaders/shader.wgsl");
    let outline = read_lf(&root, "crates/rune-render-core/src/shaders/outline.wgsl");
    let classic = format!("{clip}\n{shader}");
    let windfoil = windfoil_wgsl(&clip, &shader, &outline);
    let el_prelude = extract_raw_wgsl(
        &read_lf(&root, "crates/rune-paint/src/shader_spec.rs"),
        "pub const ELEMENT_SHADER_PRELUDE_WGSL: &str = r#\"",
    );

    let mut cases: Vec<(String, String, Vec<(&str, f64)>)> = vec![
        ("uber_wgsl::classic".into(), classic.clone(), Vec::new()),
        ("uber_wgsl::windfoil".into(), windfoil.clone(), Vec::new()),
        ("backdrop_blur.wgsl".into(), read_lf(&root, "crates/rune-render-fx/src/shaders/backdrop_blur.wgsl"), Vec::new()),
        ("backdrop_composite.wgsl".into(), format!("{clip}\n{}", read_lf(&root, "crates/rune-render-fx/src/shaders/backdrop_composite.wgsl")), Vec::new()),
        ("backdrop_composite_filter.wgsl".into(), format!("{clip}\n{}", extract_raw_wgsl(&read_lf(&root, "crates/rune-render-fx/src/backdrop_blur/filter.rs"), "pub const FILTER_COMPOSITE_WGSL: &str = r#\"")), Vec::new()),
        ("surface_alpha.wgsl".into(), read_lf(&root, "crates/rune-render-core/src/shaders/surface_alpha.wgsl"), Vec::new()),
        ("damaged_blit.wgsl".into(), extract_raw_wgsl(&read_lf(&root, "crates/rune-render-core/src/damaged.rs"), "pub const BLIT_WGSL: &str = r#\""), Vec::new()),
        ("backdrop_blit.wgsl".into(), extract_raw_wgsl(&read_lf(&root, "crates/rune-render-core/src/pass/blit.rs"), "pub const BACKDROP_BLIT_WGSL: &str = r#\""), Vec::new()),
        ("video.wgsl".into(), read_lf(&root, "crates/rune-media-surface/src/native_surface/video.wgsl"), Vec::new()),
        ("image_fast.wgsl".into(), read_lf(&root, "crates/rune-render-core/src/shaders/image_fast.wgsl"), Vec::new()),
        ("rect_opaque.wgsl".into(), read_lf(&root, "crates/rune-render-core/src/shaders/rect_opaque.wgsl"), Vec::new()),
        ("rect_fast.wgsl".into(), read_lf(&root, "crates/rune-render-core/src/shaders/rect_fast.wgsl"), Vec::new()),
        ("inline_cutout.wgsl".into(), format!("{clip}\n{}", extract_raw_wgsl(&read_lf(&root, "crates/rune-render-fx/src/layers/cutout/wgsl.rs"), "pub const WGSL: &str = r#\"")), Vec::new()),
        ("glyph_compact.wgsl".into(), format!("{clip}\n{}", read_lf(&root, "crates/rune-render-core/src/shaders/glyph_compact.wgsl")), Vec::new()),
    ];
    for kind in [0u32, 1, 2, 4, 7, 8] {
        cases.push((format!("uber_pinned_k{kind}"), pinned_wgsl(&windfoil, kind), Vec::new()));
        cases.push((format!("uber_pinned_classic_k{kind}"), pinned_wgsl(&classic, kind), Vec::new()));
    }
    let layer_blur = read_lf(&root, "crates/rune-render-fx/src/shaders/layer_blur.wgsl");
    for (i, &(mode, additive)) in [(0.0, 0.0), (0.0, 1.0), (2.0, 0.0), (2.0, 1.0), (3.0, 0.0)].iter().enumerate() {
        cases.push((format!("layer_blur[{i}]"), layer_blur.clone(), vec![("MODE", mode), ("ADDITIVE", additive)]));
    }
    cases.push((
        "element_shader_single".into(),
        format!("{el_prelude}\n@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {{ return rune_sample(in.uv); }}"),
        Vec::new(),
    ));
    cases.push((
        "element_shader_multi_tex".into(),
        format!("{el_prelude}\n@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {{\n    let a = rune_sample(in.uv);\n    let b = rune_tex0(in.uv);\n    let c = rune_from_srgb(rune_tex1_srgb(in.uv));\n    let d = rune_tex2(in.uv) + rune_tex3(in.uv);\n    let s = rune_tex0_size() + rune_tex_size(2u);\n    let t = clamp(s.x * 0.0 + rune_param(0u), 0.0, 1.0);\n    return mix(mix(a, b, t), c + d * 0.0, 0.25);\n}}"),
        Vec::new(),
    ));

    for (label, source, constants) in &cases {
        check_webgl2_shader(label, source, constants).unwrap_or_else(|err| panic!("{err}"));
    }
}

#[test]
fn webgl2_glsl_check_rejects_integer_vector_select() {
    let bad = r#"
@fragment
fn fs() -> @location(0) vec4<f32> {
    let a = vec2<u32>(1u, 2u);
    let b = vec2<u32>(3u, 4u);
    let c = select(a, b, a == vec2<u32>(1u));
    return vec4<f32>(f32(c.x), f32(c.y), 0.0, 1.0);
}
"#;
    let err = check_webgl2_shader("bad_uvec2_select", bad, &[])
        .expect_err("vector select on uvec2 must be rejected for WebGL2 GLSL ES 3.00");
    assert!(err.contains("vector-condition `select`"), "unexpected error: {err}");
}

#[test]
fn minified_wgsl_preserves_anchors_shrinks_sources_and_validates_for_webgl2() {
    let root = repo_root();
    let nested = "let/* outer /* inner */ outer */x: f32 = 1.0; // trailing\n\n   let   y = x;\n";
    assert_eq!(minify_wgsl(nested), "let x:f32=1.0;let y=x;");

    let clip_raw = read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let shader_raw = read_lf(&root, "crates/rune-render-core/src/shaders/shader.wgsl");
    let outline_raw = read_lf(&root, "crates/rune-render-core/src/shaders/outline.wgsl");
    let blur_raw = read_lf(&root, "crates/rune-render-fx/src/shaders/backdrop_blur.wgsl");
    let comp_raw = read_lf(&root, "crates/rune-render-fx/src/shaders/backdrop_composite.wgsl");
    let lblur_raw = read_lf(&root, "crates/rune-render-fx/src/shaders/layer_blur.wgsl");
    let salpha_raw = read_lf(&root, "crates/rune-render-core/src/shaders/surface_alpha.wgsl");

    let clip = minify_wgsl(&clip_raw);
    let shader = minify_wgsl(&shader_raw);
    let outline = minify_wgsl(&outline_raw);
    let blur = minify_wgsl(&blur_raw);
    let comp = minify_wgsl(&comp_raw);
    let lblur = minify_wgsl(&lblur_raw);
    let salpha = minify_wgsl(&salpha_raw);

    let raw_total = clip_raw.len() + shader_raw.len() + outline_raw.len()
        + blur_raw.len() + comp_raw.len() + lblur_raw.len() + salpha_raw.len();
    let min_total = clip.len() + shader.len() + outline.len()
        + blur.len() + comp.len() + lblur.len() + salpha.len();
    assert!(min_total < raw_total * 65 / 100, "minified WGSL ({min_total} B) must shrink by >= 35%");

    let glyph_anchor = minify_wgsl("        if i.uv.z > 0.0 || rotated {");
    let outline_branch = minify_wgsl(
        "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {",
    );
    for (name, src) in [
        ("clip", &clip), ("shader", &shader), ("outline", &outline),
        ("backdrop_blur", &blur), ("backdrop_composite", &comp),
        ("layer_blur", &lblur), ("surface_alpha", &salpha),
    ] {
        assert!(!src.contains("//"), "{name} must have no line comments left after minify");
        assert!(!src.contains("/*"), "{name} must have no block comments left after minify");
    }
    assert_eq!(shader.matches(&glyph_anchor).count(), 1);
    let classic = format!("{clip}\n{shader}");
    let windfoil = format!("{clip}\n{}\n{outline}", shader.replacen(&glyph_anchor, &outline_branch, 1));
    assert_eq!(windfoil.matches("const PINNED_KIND:f32=-1.0;").count(), 1);
    assert_eq!(windfoil.matches("@fragment fn fs(i:Out)->@location(0)vec4<f32>{").count(), 1);
    assert_eq!(windfoil.matches("const OUTLINE_SUBPIXEL:bool=false;").count(), 1);

    for (label, src, c) in [
        ("minified classic", classic, vec![]),
        ("minified windfoil", windfoil, vec![]),
        ("minified backdrop_blur", blur, vec![]),
        ("minified backdrop_composite", format!("{clip}\n{comp}"), vec![]),
        ("minified surface_alpha", salpha, vec![]),
        ("minified layer_blur[0]", lblur.clone(), vec![("MODE", 0.0), ("ADDITIVE", 0.0)]),
        ("minified layer_blur[2]", lblur, vec![("MODE", 2.0), ("ADDITIVE", 0.0)]),
    ] {
        check_webgl2_shader(label, &src, &c).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn outline_rgb_subpixel_translates_to_valid_webgl2_glsl_and_naga() {
    let root = repo_root();
    let clip = read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let shader = read_lf(&root, "crates/rune-render-core/src/shaders/shader.wgsl");
    let outline = read_lf(&root, "crates/rune-render-core/src/shaders/outline.wgsl");
    let variant_rs = read_lf(&root, "crates/rune-render-core/src/variant.rs");

    let rgb_start = outline.find("fn outline_rgb(").expect("outline_rgb");
    let rgb_tail = &outline[rgb_start..];
    let rgb_body = &rgb_tail[..rgb_tail.find("\nfn ").unwrap_or(rgb_tail.len())];
    assert!(!rgb_body.contains("outline_coverage("));

    let windfoil = windfoil_wgsl(&clip, &shader, &outline);
    let subpixel_live = windfoil.replacen(
        "const OUTLINE_SUBPIXEL: bool = false;",
        "const OUTLINE_SUBPIXEL: bool = true;",
        1,
    );
    check_webgl2_shader("windfoil_subpixel_outline_rgb", &subpixel_live, &[])
        .unwrap_or_else(|e| panic!("{e}"));

    let dual = dual_wgsl(&windfoil, &variant_rs);
    let lcd = format!(
        "enable dual_source_blending;\n{clip}\n{}",
        read_lf(&root, "crates/rune-render-core/src/shaders/glyph_compact_lcd.wgsl")
    );
    let lcd_atlas = format!(
        "enable dual_source_blending;\n{clip}\n{}",
        read_lf(&root, "crates/rune-render-core/src/shaders/glyph_lcd_atlas.wgsl")
    );
    for (name, src) in [("dual_wgsl", dual.as_str()), ("glyph_compact_lcd", &lcd), ("glyph_lcd_atlas", &lcd_atlas)] {
        let m = wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
        Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&m)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn blur_atlas_shaders_translate_to_valid_webgl2_glsl() {
    let root = repo_root();
    let clip = read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let blur = read_lf(&root, "crates/rune-render-fx/src/shaders/blur_atlas.wgsl");
    let comp = format!("{clip}\n{}", read_lf(&root, "crates/rune-render-fx/src/shaders/blur_atlas_composite.wgsl"));
    check_webgl2_shader("blur_atlas_blur", &blur, &[]).unwrap_or_else(|e| panic!("{e}"));
    check_webgl2_shader("blur_atlas_composite", &comp, &[]).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn runtime_wgsl_shaders_validate_in_naga() {
    let root = repo_root();
    let paint_rs = read_lf(&root, "crates/rune-render-fx/src/paint_shader/wgsl.rs");
    let common = extract_raw_wgsl(&paint_rs, "pub(crate) const COMMON_WGSL: &str = r#\"");
    let paint_body = extract_raw_wgsl(&paint_rs, "pub(super) const BODY_WGSL: &str = r#\"");
    let effect_rs = read_lf(&root, "crates/rune-render-fx/src/render_effect/wgsl.rs");
    let effect_body = extract_raw_wgsl(&effect_rs, "pub(super) const BODY_WGSL: &str = r#\"");

    let grade_rs = read_lf(&root, "crates/rune-media-av/src/grade/shader.rs");
    let grade_base = extract_raw_wgsl(&grade_rs, "    out.push_str(\n        r#\"");
    let grade_temporal = extract_raw_wgsl(&grade_rs, "        out.push_str(\n            r#\"");
    let grade_hist1 = crate::inventory::extract_escaped_wgsl(
        &grade_rs,
        "        if depth == 1 {\n            out.push_str(\"",
    );
    let grade_hist2 = crate::inventory::extract_escaped_wgsl(
        &grade_rs,
        "        } else {\n            out.push_str(\"",
    );
    let grade_tail = "fn grade_custom(a: vec4<f32>, b: vec4<f32>, uv: vec2<f32>, p: array<vec4<f32>, 4>) -> vec4<f32> { return a + b * 0.0 + vec4<f32>(uv * 0.0, f32(grade_frame_index() + grade_history_count()) * 0.0, p[0].x * 0.0); }\n@fragment fn fs_custom(in: VsOut) -> @location(0) vec4<f32> { return grade_custom(grade_sample(in.uv), grade_sample_secondary(in.uv), in.uv, array<vec4<f32>, 4>(u.v0, u.v1, u.v2, u.v3)); }\n";

    let cases = [
        ("render_effect", format!("{common}\n{effect_body}")),
        ("paint_shader", format!("{common}\n{paint_body}")),
        ("grade_temporal_d1", format!("{grade_base}{grade_temporal}{grade_hist1}{grade_tail}")),
        ("grade_temporal_d2", format!("{grade_base}{grade_temporal}{grade_hist2}{grade_tail}")),
    ];
    for (name, src) in &cases {
        let m = wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(src)));
        Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&m)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    for (name, src) in &cases[..2] {
        check_webgl2_shader(name, src, &[]).unwrap_or_else(|e| panic!("{e}"));
    }
}