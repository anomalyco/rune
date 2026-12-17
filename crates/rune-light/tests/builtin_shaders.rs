//! Every pipeline Rune, rune-fx, rune-light and rune-media-surface ship finds its function in Rune's
//! precompiled Metal libraries under `RUNE_GPU_BACKEND=metal`. A miss means a shader or its
//! layout changed: run `scripts/precompile-metal-shaders.sh` on a Mac, which runs this test with
//! `RUNE_METAL_CAPTURE` set to capture and partition them into core + crate-local `.metallib`s.

#[path = "builtin_shaders/spv_dxbc.rs"]
mod spv_dxbc;
#[path = "support/builtin.rs"]
mod builtin;

fn gi_section(src: &str, name: &str) -> String {
    let mut parts = src.split("// ---- ");
    let header = parts.next().unwrap_or_default();
    let body = parts.find(|p| p.starts_with(name)).unwrap_or_default();
    format!("{header}\n// ---- {body}")
}

fn glass_section(src: &str, name: &str) -> String {
    let (main, pyr) = src.split_once("// ---- pyramid ----").unwrap_or((src, ""));
    if name == "pyramid" {
        pyr.to_string()
    } else {
        main.to_string()
    }
}

/// Extracts the inline `r#"..."#` WGSL literal immediately following `marker` in a Rust source file
/// (normalising `\r\n` to `\n` so CRLF checkouts match LF hashes identically).
fn extract_raw_wgsl(rs_src: &str, marker: &str) -> String {
    let lf = rs_src.replace("\r\n", "\n");
    let rest = lf
        .split_once(marker)
        .unwrap_or_else(|| panic!("missing inline WGSL marker: {marker:?}"))
        .1;
    let body = rest
        .split_once("\"#")
        .unwrap_or_else(|| panic!("unterminated raw WGSL string after: {marker:?}"))
        .0;
    body.to_owned()
}

fn windfoil_wgsl(clip: &str, shader: &str, outline: &str) -> String {
    const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
    const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";
    let shader_lf = shader.replace("\r\n", "\n");
    assert_eq!(
        shader_lf.matches(GLYPH_BRANCH).count(),
        1,
        "shader.wgsl GLYPH_BRANCH anchor"
    );
    format!(
        "{clip}\n{}\n{outline}",
        shader_lf.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1)
    )
}

/// Canonical `(group, label, wgsl)` inventory of all 47 built-in shaders partitioned by owning
/// Metal library: `"core"` (flat-frame shaders), `"uber"` (iOS core only; macOS uses
/// `uber*_native.metallib`), `"effects"` (lazily registered offscreen layer effects,
/// backdrop-blur, and mipmap shaders), `"media"` (`rune-media-surface`), `"fx"` (`rune-fx`), and
/// `"light"` (`rune-light`).
fn builtin_shader_inventory() -> Vec<(&'static str, &'static str, String)> {
    let clip = include_str!("../../rune-render-core/src/shaders/clip.wgsl");
    let shader = include_str!("../../rune-render-core/src/shaders/shader.wgsl");
    let outline = include_str!("../../rune-render-core/src/shaders/outline.wgsl");
    let windfoil = windfoil_wgsl(clip, shader, outline);
    let fx_common = include_str!("../../rune-fx/src/shaders/common.wgsl");
    let light_common = include_str!("../src/shaders/common.wgsl");
    let gi = include_str!("../src/shaders/gi.wgsl");
    let glass = include_str!("../src/shaders/glass.wgsl");
    let drop_shadow_rs = include_str!("../../rune-render-fx/src/layers/drop_shadow/wgsl.rs");
    let scroll_fade_rs = include_str!("../../rune-render-fx/src/layers/scroll_fade_blur/wgsl.rs");
    let sfb_gauss = extract_raw_wgsl(
        scroll_fade_rs,
        "const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#\"",
    );
    let sfb_pass1_body = extract_raw_wgsl(scroll_fade_rs, "const BLUR_PASS_BODY_WGSL: &str = r#\"");
    let sfb_comp_body = extract_raw_wgsl(scroll_fade_rs, "const COMPOSITE_BODY_WGSL: &str = r#\"");

    vec![
        // uber (iOS builtin_native_ios*.metallib only; macOS loads uber*_native.metallib)
        ("uber", "rune/uber (classic)", format!("{clip}\n{shader}")),
        ("uber", "rune/uber (windfoil)", windfoil),
        // core (rune + rune-gpu)
        // Dual-source LCD shaders (`dual_wgsl`, `glyph_compact_lcd*`, `glyph_lcd_atlas`) require
        // `Features::DUAL_SOURCE_BLENDING`, which Rune's native Metal backend does not advertise;
        // native Metal uses `glyph_compact.wgsl::fs_glyph_compact_lcd_gray` (precompiled below).
        (
            "core",
            "rune/glyph_compact.wgsl",
            format!(
                "{clip}\n{}",
                include_str!("../../rune-render-core/src/shaders/glyph_compact.wgsl")
            ),
        ),
        (
            "core",
            "rune/glyph_compact_unfaded.wgsl",
            include_str!("../../rune-render-core/src/shaders/glyph_compact_unfaded.wgsl").to_owned(),
        ),
        (
            "core",
            "rune/rect_fast.wgsl",
            include_str!("../../rune-render-core/src/shaders/rect_fast.wgsl").to_owned(),
        ),
        // effects (lazily registered via rune_gpu::register_effects_metallib)
        (
            "effects",
            "rune/backdrop_blur.wgsl",
            include_str!("../../rune-render-fx/src/shaders/backdrop_blur.wgsl").to_owned(),
        ),
        (
            "effects",
            "rune/backdrop_composite.wgsl",
            format!(
                "{clip}\n{}",
                include_str!("../../rune-render-fx/src/shaders/backdrop_composite.wgsl")
            ),
        ),
        (
            "effects",
            "rune/backdrop_blur_filter",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    include_str!("../../rune-render-fx/src/backdrop_blur/filter.rs"),
                    "pub const FILTER_COMPOSITE_WGSL: &str = r#\""
                )
            ),
        ),
        (
            "effects",
            "rune/layer_blur.wgsl",
            include_str!("../../rune-render-fx/src/shaders/layer_blur.wgsl").to_owned(),
        ),
        (
            "effects",
            "rune/blur_atlas.wgsl",
            include_str!("../../rune-render-fx/src/shaders/blur_atlas.wgsl").to_owned(),
        ),
        (
            "effects",
            "rune/blur_atlas_composite.wgsl",
            format!(
                "{clip}\n{}",
                include_str!("../../rune-render-fx/src/shaders/blur_atlas_composite.wgsl")
            ),
        ),
        (
            "core",
            "rune/damage_blit",
            extract_raw_wgsl(
                include_str!("../../rune-render-core/src/damaged.rs"),
                "pub const BLIT_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/backdrop_blit",
            extract_raw_wgsl(
                include_str!("../../rune-render-core/src/pass/blit.rs"),
                "pub const BACKDROP_BLIT_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/damage_clear",
            extract_raw_wgsl(
                include_str!("../../rune-render-core/src/damaged/retained/blit.rs"),
                "const CLEAR_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/csd_corners",
            extract_raw_wgsl(
                include_str!("../../rune-render-core/src/csd_corners.rs"),
                "Some(\"rounded corners\"),\n                            r#\"",
            ),
        ),
        (
            "effects",
            "rune/drop_shadow_blur",
            extract_raw_wgsl(drop_shadow_rs, "pub const ALPHA_BLUR_WGSL: &str = r#\""),
        ),
        (
            "effects",
            "rune/drop_shadow_composite",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(drop_shadow_rs, "pub const COMPOSITE_WGSL: &str = r#\"")
            ),
        ),
        (
            "effects",
            "rune/scroll_fade_blur_pass1",
            format!("{sfb_pass1_body}\n{sfb_gauss}"),
        ),
        (
            "effects",
            "rune/scroll_fade_blur_composite",
            format!("{clip}\n{sfb_comp_body}\n{sfb_gauss}"),
        ),
        (
            "effects",
            "rune/mask",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    include_str!("../../rune-render-fx/src/layers/mask.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        (
            "effects",
            "rune/affine",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    include_str!("../../rune-render-fx/src/layers/affine.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        (
            "effects",
            "rune/cutout",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    include_str!("../../rune-render-fx/src/layers/cutout/wgsl.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        (
            "effects",
            "rune/motion_blur",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    include_str!("../../rune-render-fx/src/layers/motion_blur/wgsl.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        (
            "effects",
            "rune-gpu/mipmap",
            extract_raw_wgsl(
                include_str!("../../rune-gpu/src/mipmap.rs"),
                "const DOWNSAMPLE_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/surface_alpha.wgsl",
            include_str!("../../rune-render-core/src/shaders/surface_alpha.wgsl").to_owned(),
        ),
        // rune-media-surface
        (
            "media",
            "rune-media/video.wgsl",
            include_str!("../../rune-media-surface/src/native_surface/video.wgsl").to_owned(),
        ),
        // rune-fx
        (
            "fx",
            "rune-fx/glow.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/glow.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/pulse.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/pulse.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/electric.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/electric.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/fire.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/fire.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/distort.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/distort.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/motion.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/motion.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/extras.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/extras.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/fill.wgsl",
            format!(
                "{clip}\n{fx_common}\n{}",
                include_str!("../../rune-fx/src/shaders/fill.wgsl")
            ),
        ),
        (
            "fx",
            "rune-fx/mip.wgsl",
            include_str!("../../rune-fx/src/shaders/mip.wgsl").to_owned(),
        ),
        (
            "fx",
            "rune-fx/blur.wgsl",
            include_str!("../../rune-fx/src/shaders/blur.wgsl").to_owned(),
        ),
        (
            "fx",
            "rune-fx/firesim.wgsl",
            include_str!("../../rune-fx/src/shaders/firesim.wgsl").to_owned(),
        ),
        // rune-light
        (
            "light",
            "rune-light/gbuffer.wgsl",
            format!(
                "{light_common}\n{}",
                include_str!("../src/shaders/gbuffer.wgsl")
            ),
        ),
        (
            "light",
            "rune-light/field.wgsl",
            format!(
                "{light_common}\n{}",
                include_str!("../src/shaders/field.wgsl")
            ),
        ),
        (
            "light",
            "rune-light/shadow.wgsl",
            format!(
                "{light_common}\n{}",
                include_str!("../src/shaders/shadow.wgsl")
            ),
        ),
        (
            "light",
            "rune-light/gi.wgsl (scene)",
            format!("{light_common}\n{}", gi_section(gi, "scene")),
        ),
        (
            "light",
            "rune-light/gi.wgsl (cascades)",
            format!("{light_common}\n{}", gi_section(gi, "cascades")),
        ),
        (
            "light",
            "rune-light/gi.wgsl (fluence)",
            format!("{light_common}\n{}", gi_section(gi, "fluence")),
        ),
        (
            "light",
            "rune-light/composite.wgsl",
            format!(
                "{light_common}\n{}",
                include_str!("../src/shaders/composite.wgsl")
            ),
        ),
        (
            "light",
            "rune-light/noop",
            format!("{light_common}\n@compute @workgroup_size(1) fn noop() {{}}"),
        ),
        (
            "light",
            "rune-light/glass.wgsl (pyramid)",
            glass_section(glass, "pyramid"),
        ),
        (
            "light",
            "rune-light/glass.wgsl (glass)",
            glass_section(glass, "glass"),
        ),
    ]
}

fn parse_string_array<'a>(src: &'a str, marker: &str) -> Vec<&'a str> {
    let block = src
        .split(marker)
        .nth(1)
        .and_then(|s| s.split("];").next())
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    block.split('"').skip(1).step_by(2).collect()
}

fn parse_function_keys<'a>(src: &'a str, marker: &str) -> Vec<&'a str> {
    let block = src
        .split(marker)
        .nth(1)
        .and_then(|s| s.split("];").next())
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    let mut keys = Vec::new();
    for line in block.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("(\"k")
            && let Some((hex, _)) = rest.split_once('"')
            && hex.len() == 32
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            keys.push(&trimmed[2..3 + hex.len()]);
        } else if let Some(rest) = trimmed.strip_prefix("\"k")
            && let Some((hex, _)) = rest.split_once('"')
            && hex.len() == 32
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            keys.push(&trimmed[1..2 + hex.len()]);
        }
    }
    keys
}

#[test]
fn every_builtin_pipeline_is_precompiled() {
    if std::env::var_os("RUNE_METAL_CAPTURE").is_some()
        || rune_core::env::flag("RUNE_DISABLE_METALLIB")
    {
        rune::gpu::register_wgsl_compiler();
    }
    let Some(gpu) = rune::render::Gpu::test_headless() else {
        return;
    };
    builtin::build_every_pipeline(&gpu);
    if let Some(dir) = std::env::var_os("RUNE_METAL_CAPTURE") {
        let mut manifest = String::new();
        for (group, name, wgsl) in builtin_shader_inventory() {
            let hash = rune::render::builtin_wgsl_hash(&wgsl);
            manifest.push_str(&format!("{hash}\t{group}\t{name}\n"));
        }
        std::fs::write(std::path::Path::new(&dir).join("groups.tsv"), manifest)
            .expect("RUNE_METAL_CAPTURE: write groups.tsv");
        return;
    }
    let Some(misses) = rune::render::precompiled_misses(&gpu.device) else {
        return;
    };
    assert_eq!(
        misses, 0,
        "{misses} built-in pipelines compiled at runtime; run scripts/precompile-metal-shaders.sh"
    );
}

/// Cross-platform, GPU-free freshness guard: runs on Windows, Linux and macOS and fails as soon
/// as any built-in WGSL shader in `rune`, `rune-gpu`, `rune-media-surface`, `rune-fx` or `rune-light`
/// drifts from its owning precompiled table (`builtin_table.rs` or crate-local `metal_table.rs`).
#[test]
fn every_builtin_shader_source_matches_precompiled_table() {
    if std::env::var_os("RUNE_METAL_CAPTURE").is_some() {
        return;
    }

    let core_macos =
        include_bytes!("../../rune-gpu/src/shaders/builtin_native.metallib").as_slice();
    for (name, bytes) in [
        (
            "crates/rune-gpu/src/shaders/builtin_native.metallib",
            core_macos,
        ),
        (
            "crates/rune-gpu/src/shaders/builtin_native_ios.metallib",
            include_bytes!("../../rune-gpu/src/shaders/builtin_native_ios.metallib").as_slice(),
        ),
        (
            "crates/rune-gpu/src/shaders/builtin_native_ios_sim.metallib",
            include_bytes!("../../rune-gpu/src/shaders/builtin_native_ios_sim.metallib").as_slice(),
        ),
        (
            "crates/rune-gpu/src/shaders/effects_native.metallib",
            include_bytes!("../../rune-gpu/src/shaders/effects_native.metallib").as_slice(),
        ),
        (
            "crates/rune-gpu/src/shaders/effects_native_ios.metallib",
            include_bytes!("../../rune-gpu/src/shaders/effects_native_ios.metallib").as_slice(),
        ),
        (
            "crates/rune-gpu/src/shaders/effects_native_ios_sim.metallib",
            include_bytes!("../../rune-gpu/src/shaders/effects_native_ios_sim.metallib").as_slice(),
        ),
        (
            "crates/rune-fx/src/shaders/fx_native.metallib",
            include_bytes!("../../rune-fx/src/shaders/fx_native.metallib").as_slice(),
        ),
        (
            "crates/rune-fx/src/shaders/fx_native_ios.metallib",
            include_bytes!("../../rune-fx/src/shaders/fx_native_ios.metallib").as_slice(),
        ),
        (
            "crates/rune-fx/src/shaders/fx_native_ios_sim.metallib",
            include_bytes!("../../rune-fx/src/shaders/fx_native_ios_sim.metallib").as_slice(),
        ),
        (
            "crates/rune-light/src/shaders/light_native.metallib",
            include_bytes!("../src/shaders/light_native.metallib").as_slice(),
        ),
        (
            "crates/rune-light/src/shaders/light_native_ios.metallib",
            include_bytes!("../src/shaders/light_native_ios.metallib").as_slice(),
        ),
        (
            "crates/rune-light/src/shaders/light_native_ios_sim.metallib",
            include_bytes!("../src/shaders/light_native_ios_sim.metallib").as_slice(),
        ),
        (
            "crates/rune-media-surface/shaders/metal/video_native.metallib",
            include_bytes!("../../rune-media-surface/shaders/metal/video_native.metallib").as_slice(),
        ),
        (
            "crates/rune-media-surface/shaders/metal/video_native_ios.metallib",
            include_bytes!("../../rune-media-surface/shaders/metal/video_native_ios.metallib").as_slice(),
        ),
        (
            "crates/rune-media-surface/shaders/metal/video_native_ios_sim.metallib",
            include_bytes!("../../rune-media-surface/shaders/metal/video_native_ios_sim.metallib")
                .as_slice(),
        ),
    ] {
        assert!(
            bytes.starts_with(b"MTLB") && bytes.len() > 1024,
            "{name} must be a valid Metal library binary"
        );
    }

    assert!(
        core_macos.len() < 100 * 1024,
        "core builtin_native.metallib must stay strictly under 100 KB (actual: {} bytes)",
        core_macos.len()
    );

    let core_table = include_str!("../../rune-gpu/src/metal/builtin_table.rs");
    let effects_table = include_str!("../../rune-gpu/src/metal/effects_table.rs");
    let fx_table = include_str!("../../rune-fx/src/metal_table.rs");
    let light_table = include_str!("../src/metal_table.rs");
    let media_table = include_str!("../../rune-media-surface/src/native_surface/metal_table.rs");

    let rec_core_macos = parse_string_array(core_table, "const MACOS_SOURCES:");
    let rec_core_ios = parse_string_array(core_table, "const IOS_SOURCES:");
    let rec_effects = parse_string_array(effects_table, "static SOURCES:");
    let rec_fx = parse_string_array(fx_table, "const SOURCES:");
    let rec_light = parse_string_array(light_table, "const SOURCES:");
    let rec_media = parse_string_array(media_table, "const SOURCES:");

    let mut exp_core_macos = Vec::new();
    let mut exp_core_ios = Vec::new();
    let mut exp_effects = Vec::new();
    let mut exp_fx = Vec::new();
    let mut exp_light = Vec::new();
    let mut exp_media = Vec::new();

    for (group, _name, wgsl) in builtin_shader_inventory() {
        let hash = rune::render::builtin_wgsl_hash(&wgsl);
        match group {
            "core" => {
                exp_core_macos.push(hash.clone());
                exp_core_ios.push(hash);
            }
            "uber" => exp_core_ios.push(hash),
            "effects" => exp_effects.push(hash),
            "fx" => exp_fx.push(hash),
            "light" => exp_light.push(hash),
            "media" => exp_media.push(hash),
            other => panic!("unexpected shader group: {other}"),
        }
    }

    for list in [
        &mut exp_core_macos,
        &mut exp_core_ios,
        &mut exp_effects,
        &mut exp_fx,
        &mut exp_light,
        &mut exp_media,
    ] {
        list.sort();
        list.dedup();
    }

    fn as_strs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }
    assert_eq!(
        rec_core_macos,
        as_strs(&exp_core_macos),
        "core MACOS_SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );
    assert_eq!(
        rec_core_ios,
        as_strs(&exp_core_ios),
        "core IOS_SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );
    assert_eq!(
        rec_effects,
        as_strs(&exp_effects),
        "effects SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );
    assert_eq!(
        rec_fx,
        as_strs(&exp_fx),
        "rune-fx SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );
    assert_eq!(
        rec_light,
        as_strs(&exp_light),
        "rune-light SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );
    assert_eq!(
        rec_media,
        as_strs(&exp_media),
        "rune-media-surface SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );

    // Verify zero overlap across core (iOS), effects, fx, light, and media, and full 47-shader coverage.
    let mut all_sources = Vec::new();
    for part in [&rec_core_ios, &rec_effects, &rec_fx, &rec_light, &rec_media] {
        all_sources.extend_from_slice(part);
    }
    let total_sources = all_sources.len();
    all_sources.sort();
    all_sources.dedup();
    assert_eq!(
        all_sources.len(),
        total_sources,
        "split shader tables must not overlap"
    );
    assert_eq!(
        all_sources.len(),
        47,
        "expected 47 total precompiled built-in shaders across split libraries"
    );

    // Verify all 112 pipeline keys resolve across core (iOS) + effects + fx + light + media with zero overlap.
    let mut all_keys = Vec::new();
    for keys in [
        parse_function_keys(core_table, "const IOS_FUNCTIONS:"),
        parse_function_keys(effects_table, "static FUNCTIONS:"),
        parse_function_keys(fx_table, "const FUNCTIONS:"),
        parse_function_keys(light_table, "const FUNCTIONS:"),
        parse_function_keys(media_table, "const FUNCTIONS:"),
    ] {
        assert!(!keys.is_empty());
        all_keys.extend(keys);
    }
    let total_keys = all_keys.len();
    all_keys.sort();
    all_keys.dedup();
    assert_eq!(
        all_keys.len(),
        total_keys,
        "crate-local pipeline keys must not overlap"
    );
    assert_eq!(
        all_keys.len(),
        112,
        "expected all 112 precompiled pipeline keys across split libraries"
    );
    assert!(
        effects_table.contains("pub(super) static SOURCES:"),
        "effects_table.rs must declare `pub(super) static SOURCES:`"
    );
    assert!(
        effects_table.contains("pub(super) static FUNCTIONS:"),
        "effects_table.rs must declare `pub(super) static FUNCTIONS:`"
    );
    assert!(
        fx_table.contains(", &[(0, 1)], "),
        "rune-fx/src/metal_table.rs must retain `&[(0, 1)]` sized entries"
    );
    assert!(
        fx_table.contains(", &[(0, 1), (0, 2)], "),
        "rune-fx/src/metal_table.rs must retain `&[(0, 1), (0, 2)]` sized entries"
    );
    assert!(
        light_table.contains(", [16, 16, 1], &[1024, 4])"),
        "rune-light/src/metal_table.rs must retain field.wgsl's `&[1024, 4]` workgroup_memory"
    );
}