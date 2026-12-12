//! Verifies every WGSL shader shipped by Rune (and `rune-media`'s `video.wgsl`) translates
//! cleanly through Naga's GLSL ES 3.00 WebGL2 backend without constructs WebGL2 rejects.
//!
//! Specifically, Naga 30.0.1 lowers any vector-condition WGSL `select(reject, accept, cond)`
//! to GLSL `mix(reject, accept, cond)`. GLSL ES 3.00 (WebGL2) defines boolean-`mix` only for
//! floating-point vectors (`vec2`/`vec3`/`vec4`); integer and boolean vector `mix` requires
//! GLSL ES 3.10 / `GL_EXT_shader_integer_mix` and fails shader compilation in Chromium WebGL2.

use naga::{
    Expression, Function, Module, ScalarKind, TypeInner,
    back::{glsl, pipeline_constants::process_overrides},
    front::wgsl,
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, FunctionInfo, ModuleInfo, ValidationFlags, Validator},
};

use super::*;

fn check_webgl2_shader(label: &str, source: &str, constants: &[(&str, f64)]) -> Result<Vec<(String, String)>, String> {
    let module = wgsl::parse_str(source)
        .map_err(|e| format!("{label}: WGSL parse failed:\n{}", e.emit_to_string(source)))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .map_err(|e| format!("{label}: WGSL validation failed: {e}"))?;

    let overrides: naga::back::PipelineConstants =
        constants.iter().map(|&(k, v)| (k.to_owned(), v)).collect();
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
        let (ep_module, ep_info) =
            process_overrides(&module, &info, Some((ep.stage, &ep.name)), &overrides)
                .map_err(|e| format!("{label} ({}): process_overrides failed: {e}", ep.name))?;

        check_no_non_float_vector_select(label, &ep.name, &ep_module, &ep_info)?;

        let pipeline_options = glsl::PipelineOptions {
            shader_stage: ep.stage,
            entry_point: ep.name.clone(),
            multiview: None,
        };
        let mut glsl_src = String::new();
        let mut writer = glsl::Writer::new(
            &mut glsl_src,
            &ep_module,
            &ep_info,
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
            return Err(format!("{label} ({}): emitted GLSL extension unsupported in WebGL2: {line}", ep.name));
        }
        for bad in ["mix(uvec", "mix(ivec", "mix(bvec"] {
            if let Some(line) = glsl_src.lines().find(|l| l.contains(bad)) {
                return Err(format!("{label} ({}): emitted invalid GLSL ES 3.00 `{bad}`: {line}", ep.name));
            }
        }
        outputs.push((ep.name.clone(), glsl_src));
    }
    assert!(!outputs.is_empty(), "{label}: shader has no entry points");
    Ok(outputs)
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

#[test]
fn shipped_shaders_translate_to_valid_webgl2_glsl_es_300() {
    let composite = backdrop_blur::composite_wgsl();
    let video = include_str!("../../rune-media/src/native_surface/video.wgsl");

    #[allow(clippy::type_complexity)]
    let mut cases: Vec<(String, String, Vec<(&str, f64)>)> = vec![
        ("uber_wgsl::classic".into(), uber_wgsl::classic().into(), Vec::new()),
        ("uber_wgsl::windfoil".into(), uber_wgsl::windfoil().into(), Vec::new()),
        ("backdrop_blur.wgsl".into(), backdrop_blur::BLUR_WGSL.into(), Vec::new()),
        ("backdrop_composite.wgsl".into(), composite, Vec::new()),
        ("backdrop_composite_filter.wgsl".into(), backdrop_blur::filter_composite_wgsl(), Vec::new()),
        ("surface_alpha.wgsl".into(), surface_alpha::WGSL.into(), Vec::new()),
        ("damaged_blit.wgsl".into(), damaged::BLIT_WGSL.into(), Vec::new()),
        ("backdrop_blit.wgsl".into(), pass::BACKDROP_BLIT_WGSL.into(), Vec::new()),
        ("video.wgsl".into(), video.into(), Vec::new()),
    ];
    for kind in [variant::PINNED[0], variant::PINNED[1], variant::PINNED[2], super::Kind::Image.as_u32(), super::Kind::Layer.as_u32()] {
        let src = variant::pinned_wgsl(kind).expect("pinned_wgsl");
        cases.push((format!("uber_pinned_k{kind}"), src, Vec::new()));
        let csrc = variant::pinned_classic_wgsl(kind).expect("pinned_classic_wgsl");
        cases.push((format!("uber_pinned_classic_k{kind}"), csrc, Vec::new()));
    }
    cases.push(("image_fast.wgsl".into(), variant::image_fast_wgsl().into(), Vec::new()));
    cases.push(("rect_opaque.wgsl".into(), variant::rect_opaque_wgsl().into(), Vec::new()));
    cases.push(("rect_fast.wgsl".into(), variant::rect_fast_wgsl().into(), Vec::new()));
    cases.push(("inline_cutout.wgsl".into(), layers::cutout::source(), Vec::new()));
    cases.push(("glyph_compact.wgsl".into(), uber_wgsl::glyph_compact().into(), Vec::new()));
    for (i, &(mode, additive)) in layer_blur::MODES.iter().enumerate() {
        cases.push((
            format!("layer_blur.wgsl[{i}]"),
            layer_blur::WGSL.into(),
            vec![("MODE", mode), ("ADDITIVE", additive)],
        ));
    }
    let elem_single = format!(
        "{}\n@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {{ return rune_sample(in.uv); }}",
        ELEMENT_SHADER_PRELUDE_WGSL,
    );
    let elem_multi = format!(
        "{}\n@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {{\n    let a = rune_sample(in.uv);\n    let b = rune_tex0(in.uv);\n    let c = rune_from_srgb(rune_tex1_srgb(in.uv));\n    let d = rune_tex2(in.uv) + rune_tex3(in.uv);\n    let s = rune_tex0_size() + rune_tex_size(2u);\n    let t = clamp(s.x * 0.0 + rune_param(0u), 0.0, 1.0);\n    return mix(mix(a, b, t), c + d * 0.0, 0.25);\n}}",
        ELEMENT_SHADER_PRELUDE_WGSL,
    );
    cases.push(("element_shader_single".into(), elem_single, Vec::new()));
    cases.push(("element_shader_multi_tex".into(), elem_multi, Vec::new()));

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
    use super::wgsl_minify::minify;

    // Nested block comments and adjacent identifier separation.
    let nested = "let/* outer /* inner */ outer */x: f32 = 1.0; // trailing\n\n   let   y = x;\n";
    assert_eq!(minify(nested), "let x: f32 = 1.0;\nlet y = x;");

    let clip = minify(uber_wgsl::CLIP);
    let shader = minify(uber_wgsl::SHADER);
    let outline = minify(uber_wgsl::OUTLINE);
    let blur = minify(uber_wgsl::BACKDROP_BLUR);
    let comp = minify(uber_wgsl::BACKDROP_COMPOSITE);
    let lblur = minify(uber_wgsl::LAYER_BLUR);
    let salpha = minify(uber_wgsl::SURFACE_ALPHA);

    let raw_total = uber_wgsl::CLIP.len()
        + uber_wgsl::SHADER.len()
        + uber_wgsl::OUTLINE.len()
        + uber_wgsl::BACKDROP_BLUR.len()
        + uber_wgsl::BACKDROP_COMPOSITE.len()
        + uber_wgsl::LAYER_BLUR.len()
        + uber_wgsl::SURFACE_ALPHA.len();
    let min_total = clip.len() + shader.len() + outline.len() + blur.len() + comp.len() + lblur.len() + salpha.len();
    assert!(
        min_total < raw_total * 65 / 100,
        "minified WGSL ({min_total} B) must be at least 35% smaller than raw ({raw_total} B)"
    );
    for (name, src) in [
        ("clip", &clip),
        ("shader", &shader),
        ("outline", &outline),
        ("backdrop_blur", &blur),
        ("backdrop_composite", &comp),
        ("layer_blur", &lblur),
        ("surface_alpha", &salpha),
    ] {
        assert!(!src.contains("//"), "{name} must have no line comments left after minify");
        assert!(!src.contains("/*"), "{name} must have no block comments left after minify");
    }

    let glyph_anchor = minify(uber_wgsl::GLYPH_BRANCH);
    let outline_branch = minify(uber_wgsl::OUTLINE_BRANCH);
    assert_eq!(shader.matches(&glyph_anchor).count(), 1, "minified shader must preserve GLYPH_BRANCH");

    let classic = format!("{clip}\n{shader}");
    let windfoil = format!("{clip}\n{}\n{outline}", shader.replacen(&glyph_anchor, &outline_branch, 1));
    assert_eq!(windfoil.matches(super::instance::shader_consts::PINNED_KIND_OFF_DECL).count(), 1);
    assert_eq!(windfoil.matches(super::instance::shader_consts::FS_ENTRY_DECL).count(), 1);
    assert_eq!(windfoil.matches(super::instance::shader_consts::OUTLINE_SUBPIXEL_OFF_DECL).count(), 1);

    #[allow(clippy::type_complexity)]
    let mut cases: Vec<(String, String, Vec<(&str, f64)>)> = vec![
        ("minified classic".into(), classic.clone(), Vec::new()),
        ("minified windfoil".into(), windfoil.clone(), Vec::new()),
        ("minified backdrop_blur".into(), blur, Vec::new()),
        ("minified backdrop_composite".into(), format!("{clip}\n{comp}"), Vec::new()),
        ("minified backdrop_composite_filter".into(), format!("{clip}\n{}", minify(backdrop_blur::FILTER_COMPOSITE_WGSL)), Vec::new()),
        ("minified surface_alpha".into(), salpha, Vec::new()),
        ("minified glyph_compact".into(), format!("{clip}\n{}", minify(uber_wgsl::GLYPH_COMPACT)), Vec::new()),
        ("minified rect_opaque".into(), minify(uber_wgsl::RECT_OPAQUE), Vec::new()),
        ("minified rect_fast".into(), minify(uber_wgsl::RECT_FAST), Vec::new()),
    ];
    for &kind in &variant::PINNED {
        let pinned = windfoil.replacen(
            super::instance::shader_consts::PINNED_KIND_OFF_DECL,
            &format!("const PINNED_KIND: f32 = {kind}.0;"),
            1,
        );
        cases.push((format!("minified pinned_k{kind}"), pinned, Vec::new()));
    }
    for (i, &(mode, additive)) in layer_blur::MODES.iter().enumerate() {
        cases.push((
            format!("minified layer_blur[{i}]"),
            lblur.clone(),
            vec![("MODE", mode), ("ADDITIVE", additive)],
        ));
    }
    for (label, source, constants) in &cases {
        check_webgl2_shader(label, source, constants).unwrap_or_else(|err| panic!("{err}"));
    }
}

#[test]
fn outline_rgb_subpixel_translates_to_valid_webgl2_glsl_and_naga() {
    // Structural guard: fused `outline_rgb` must not regress to calling `outline_coverage` 3x.
    let rgb_start = uber_wgsl::OUTLINE
        .find("fn outline_rgb(")
        .expect("outline.wgsl defines outline_rgb");
    let rgb_tail = &uber_wgsl::OUTLINE[rgb_start..];
    let rgb_end = rgb_tail.find("\nfn ").unwrap_or(rgb_tail.len());
    let rgb_body = &rgb_tail[..rgb_end];
    assert!(
        !rgb_body.contains("outline_coverage("),
        "outline_rgb must stay fused in a single curve loop instead of calling outline_coverage",
    );

    // Activate `OUTLINE_SUBPIXEL = true` without `dual_source_blending` so Naga's GLSL ES 3.00
    // WebGL2 backend validates and emits `outline_rgb`, `outline_roots2`, and `outline_integrate_x`.
    let subpixel_live = uber_wgsl::windfoil().replacen(
        super::instance::shader_consts::OUTLINE_SUBPIXEL_OFF_DECL,
        "const OUTLINE_SUBPIXEL: bool = true;",
        1,
    );
    check_webgl2_shader("windfoil_subpixel_outline_rgb", &subpixel_live, &[])
        .unwrap_or_else(|err| panic!("{err}"));

    // Also validate all dual-source subpixel shaders through Naga (raw + minified).
    let clip_min = super::wgsl_minify::minify(uber_wgsl::CLIP);
    let compact_lcd_min = format!(
        "enable dual_source_blending;\n{clip_min}\n{}",
        super::wgsl_minify::minify(uber_wgsl::GLYPH_COMPACT_LCD),
    );
    let lcd_atlas_min = format!(
        "enable dual_source_blending;\n{clip_min}\n{}",
        super::wgsl_minify::minify(uber_wgsl::GLYPH_LCD_ATLAS),
    );
    let dual = variant::dual_wgsl().expect("dual_wgsl");
    for (name, src) in [
        ("dual_wgsl", dual.as_str()),
        ("glyph_compact_lcd", uber_wgsl::glyph_compact_lcd()),
        ("glyph_compact_lcd (minified)", compact_lcd_min.as_str()),
        ("glyph_lcd_atlas", uber_wgsl::glyph_lcd_atlas()),
        ("glyph_lcd_atlas (minified)", lcd_atlas_min.as_str()),
    ] {
        let module = wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("{name} parse failed:\n{}", e.emit_to_string(src)));
        Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .unwrap_or_else(|e| panic!("{name} Naga validation failed: {e}"));
    }
}

#[test]
fn blur_atlas_shaders_translate_to_valid_webgl2_glsl() {
    check_webgl2_shader("blur_atlas_blur", layers::blur_atlas::wgsl::BLUR_WGSL, &[])
        .unwrap_or_else(|err| panic!("{err}"));
    let comp = layers::blur_atlas::wgsl::composite_source();
    check_webgl2_shader("blur_atlas_composite", comp, &[])
        .unwrap_or_else(|err| panic!("{err}"));
}
