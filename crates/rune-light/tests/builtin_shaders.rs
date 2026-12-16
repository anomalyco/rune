//! Every pipeline Rune, rune-fx, rune-light and rune-media ship finds its function in Rune's
//! precompiled Metal libraries under `RUNE_GPU_BACKEND=metal`. A miss means a shader or its
//! layout changed: run `scripts/precompile-metal-shaders.sh` on a Mac, which runs this test with
//! `RUNE_METAL_CAPTURE` set to capture and partition them into core + crate-local `.metallib`s.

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

/// Canonical `(group, label, wgsl)` inventory of all 46 built-in shaders partitioned by owning
/// Metal library: `"core"` (flat-frame shaders), `"uber"` (iOS core only; macOS uses
/// `uber*_native.metallib`), `"effects"` (lazily registered offscreen layer effects,
/// backdrop-blur, and mipmap shaders), `"media"` (`rune-media`), `"fx"` (`rune-fx`), and
/// `"light"` (`rune-light`).
fn builtin_shader_inventory() -> Vec<(&'static str, &'static str, String)> {
    let clip = include_str!("../../rune-render/src/shaders/clip.wgsl");
    let shader = include_str!("../../rune-render/src/shaders/shader.wgsl");
    let outline = include_str!("../../rune-render/src/shaders/outline.wgsl");
    let windfoil = windfoil_wgsl(clip, shader, outline);
    let fx_common = include_str!("../../rune-fx/src/shaders/common.wgsl");
    let light_common = include_str!("../src/shaders/common.wgsl");
    let gi = include_str!("../src/shaders/gi.wgsl");
    let glass = include_str!("../src/shaders/glass.wgsl");
    let drop_shadow_rs = include_str!("../../rune-render/src/layers/drop_shadow/wgsl.rs");
    let scroll_fade_rs = include_str!("../../rune-render/src/layers/scroll_fade_blur/wgsl.rs");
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
                include_str!("../../rune-render/src/shaders/glyph_compact.wgsl")
            ),
        ),
        (
            "core",
            "rune/glyph_compact_unfaded.wgsl",
            include_str!("../../rune-render/src/shaders/glyph_compact_unfaded.wgsl").to_owned(),
        ),
        // effects (lazily registered via rune_gpu::register_effects_metallib)
        (
            "effects",
            "rune/backdrop_blur.wgsl",
            include_str!("../../rune-render/src/shaders/backdrop_blur.wgsl").to_owned(),
        ),
        (
            "effects",
            "rune/backdrop_composite.wgsl",
            format!(
                "{clip}\n{}",
                include_str!("../../rune-render/src/shaders/backdrop_composite.wgsl")
            ),
        ),
        (
            "effects",
            "rune/backdrop_blur_filter",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    include_str!("../../rune-render/src/backdrop_blur/filter.rs"),
                    "pub const FILTER_COMPOSITE_WGSL: &str = r#\""
                )
            ),
        ),
        (
            "effects",
            "rune/layer_blur.wgsl",
            include_str!("../../rune-render/src/shaders/layer_blur.wgsl").to_owned(),
        ),
        (
            "effects",
            "rune/blur_atlas.wgsl",
            include_str!("../../rune-render/src/shaders/blur_atlas.wgsl").to_owned(),
        ),
        (
            "effects",
            "rune/blur_atlas_composite.wgsl",
            format!(
                "{clip}\n{}",
                include_str!("../../rune-render/src/shaders/blur_atlas_composite.wgsl")
            ),
        ),
        (
            "core",
            "rune/damage_blit",
            extract_raw_wgsl(
                include_str!("../../rune-render/src/damaged.rs"),
                "pub const BLIT_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/backdrop_blit",
            extract_raw_wgsl(
                include_str!("../../rune-render/src/pass/blit.rs"),
                "pub const BACKDROP_BLIT_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/damage_clear",
            extract_raw_wgsl(
                include_str!("../../rune-render/src/damaged/retained/blit.rs"),
                "const CLEAR_WGSL: &str = r#\"",
            ),
        ),
        (
            "core",
            "rune/csd_corners",
            extract_raw_wgsl(
                include_str!("../../rune-render/src/csd_corners.rs"),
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
                    include_str!("../../rune-render/src/layers/mask.rs"),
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
                    include_str!("../../rune-render/src/layers/affine.rs"),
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
                    include_str!("../../rune-render/src/layers/cutout/wgsl.rs"),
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
                    include_str!("../../rune-render/src/layers/motion_blur/wgsl.rs"),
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
            include_str!("../../rune-render/src/shaders/surface_alpha.wgsl").to_owned(),
        ),
        // rune-media
        (
            "media",
            "rune-media/video.wgsl",
            include_str!("../../rune-media/src/native_surface/video.wgsl").to_owned(),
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
/// as any built-in WGSL shader in `rune`, `rune-gpu`, `rune-media`, `rune-fx` or `rune-light`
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
            "crates/rune-media/shaders/metal/video_native.metallib",
            include_bytes!("../../rune-media/shaders/metal/video_native.metallib").as_slice(),
        ),
        (
            "crates/rune-media/shaders/metal/video_native_ios.metallib",
            include_bytes!("../../rune-media/shaders/metal/video_native_ios.metallib").as_slice(),
        ),
        (
            "crates/rune-media/shaders/metal/video_native_ios_sim.metallib",
            include_bytes!("../../rune-media/shaders/metal/video_native_ios_sim.metallib")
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
    let media_table = include_str!("../../rune-media/src/native_surface/metal_table.rs");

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
        "rune-media SOURCES drifted; run scripts/precompile-metal-shaders.sh"
    );

    // Verify zero overlap across core (iOS), effects, fx, light, and media, and full 46-shader coverage.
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
        46,
        "expected 46 total precompiled built-in shaders across split libraries"
    );

    // Verify all 109 pipeline keys resolve across core (iOS) + effects + fx + light + media with zero overlap.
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
        109,
        "expected all 109 precompiled pipeline keys across split libraries"
    );
}

fn parse_spv_entries(src: &str, marker: &str) -> Vec<rune_gpu::BuiltinSpvEntry> {
    let block = src
        .split(marker)
        .nth(1)
        .and_then(|s| s.split("];").next())
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    let mut entries = Vec::new();
    for line in block.lines() {
        let Some((_, after_key)) = line.split_once("key: \"") else {
            continue;
        };
        let (key, rest) = after_key
            .split_once('"')
            .expect("unterminated BuiltinSpvEntry key");
        let word_offset = rest
            .split_once("word_offset: ")
            .and_then(|(_, s)| s.split(',').next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinSpvEntry word_offset");
        let word_len = rest
            .split_once("word_len: ")
            .and_then(|(_, s)| s.split(|c| c == ',' || c == '}').next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinSpvEntry word_len");
        entries.push(rune_gpu::BuiltinSpvEntry {
            key: Box::leak(key.to_owned().into_boxed_str()),
            word_offset,
            word_len,
        });
    }
    entries
}

fn vulkan_extra_core_shaders() -> Vec<(&'static str, String)> {
    let clip = include_str!("../../rune-render/src/shaders/clip.wgsl").replace("\r\n", "\n");
    let shader = include_str!("../../rune-render/src/shaders/shader.wgsl").replace("\r\n", "\n");
    let outline = include_str!("../../rune-render/src/shaders/outline.wgsl").replace("\r\n", "\n");
    let classic = format!("{clip}\n{shader}");
    let windfoil = windfoil_wgsl(&clip, &shader, &outline);
    let variant_rs = include_str!("../../rune-render/src/variant.rs");
    let dual_entry = extract_raw_wgsl(variant_rs, "pub const DUAL_ENTRY: &str = r#\"");
    let dual_body = windfoil
        .replacen(
            "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {",
            "fn fs_premul(i: Out) -> vec4<f32> {",
            1,
        )
        .replacen(
            "const OUTLINE_SUBPIXEL: bool = false;",
            "const OUTLINE_SUBPIXEL: bool = true;",
            1,
        );
    let dual = format!("enable dual_source_blending;\n{dual_body}\n{dual_entry}");
    let pin = |base: &str, kind: u32| {
        base.replacen(
            "const PINNED_KIND: f32 = -1.0;",
            &format!("const PINNED_KIND: f32 = {kind}.0;"),
            1,
        )
    };

    vec![
        ("rune/uber (dual)", dual),
        (
            "rune/glyph_compact_lcd.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                include_str!("../../rune-render/src/shaders/glyph_compact_lcd.wgsl")
            ),
        ),
        (
            "rune/glyph_compact_lcd_unfaded.wgsl",
            format!(
                "enable dual_source_blending;\n{}",
                include_str!("../../rune-render/src/shaders/glyph_compact_lcd_unfaded.wgsl")
            ),
        ),
        (
            "rune/glyph_lcd_atlas.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                include_str!("../../rune-render/src/shaders/glyph_lcd_atlas.wgsl")
            ),
        ),
        (
            "rune/image_fast.wgsl",
            include_str!("../../rune-render/src/shaders/image_fast.wgsl").to_owned(),
        ),
        (
            "rune/rect_opaque.wgsl",
            include_str!("../../rune-render/src/shaders/rect_opaque.wgsl").to_owned(),
        ),
        (
            "rune/rect_fast.wgsl",
            include_str!("../../rune-render/src/shaders/rect_fast.wgsl").to_owned(),
        ),
        ("rune/pinned_classic (k0 rect)", pin(&classic, 0)),
        ("rune/pinned_classic (k1 shadow)", pin(&classic, 1)),
        ("rune/pinned_windfoil (k2 glyph)", pin(&windfoil, 2)),
        ("rune/pinned_classic (k2 glyph_atlas)", pin(&classic, 2)),
        ("rune/pinned_classic (k7 image)", pin(&classic, 7)),
        ("rune/pinned_classic (k8 layer)", pin(&classic, 8)),
    ]
}

/// Cross-platform, GPU-free SPIR-V precompilation guard: verifies all 5 word-aligned `.spv`
/// archives, registers them with `rune_gpu::register_builtin_spv_library`, and asserts
/// `misses == 0` across every built-in shader (raw WGSL, CRLF WGSL, `"b3:<64-hex>"` sentinels,
/// and all 5 `layer_blur` pipeline-override variants).
#[test]
fn every_builtin_shader_has_precompiled_spv() {
    static FLAT_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../rune-gpu/src/shaders/builtin_flat_vulkan.spv"
    ));
    static UBER_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../rune-gpu/src/shaders/uber_vulkan.spv"
    ));
    static EFFECTS_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../rune-gpu/src/shaders/effects_vulkan.spv"
    ));
    static FX_SPV: &rune_gpu::AlignedSpv<[u8]> =
        &rune_gpu::AlignedSpv(*include_bytes!("../../rune-fx/src/shaders/fx_vulkan.spv"));
    static LIGHT_SPV: &rune_gpu::AlignedSpv<[u8]> =
        &rune_gpu::AlignedSpv(*include_bytes!("../src/shaders/light_vulkan.spv"));
    static VIDEO_SPV: &rune_gpu::AlignedSpv<[u8]> = &rune_gpu::AlignedSpv(*include_bytes!(
        "../../rune-media/shaders/vulkan/video_vulkan.spv"
    ));

    let gpu_table = include_str!("../../rune-gpu/src/spv_table.rs");
    let fx_table = include_str!("../../rune-fx/src/spv_table.rs");
    let light_table = include_str!("../src/spv_table.rs");
    let media_table = include_str!("../../rune-media/src/native_surface/spv_table.rs");

    let extract_hash = |src: &str, name: &str| -> String {
        let needle = format!("const {name}: &str = \"");
        let (_, rest) = src.split_once(&needle).unwrap_or_else(|| panic!("missing {name}"));
        let (val, _) = rest.split_once('"').expect("unterminated archive hash");
        val.to_owned()
    };
    let archives: [(&str, &'static rune_gpu::AlignedSpv<[u8]>, String, Vec<rune_gpu::BuiltinSpvEntry>); 6] = [
        ("builtin_flat_vulkan.spv", FLAT_SPV, extract_hash(gpu_table, "FLAT_ARCHIVE_BLAKE3"), parse_spv_entries(gpu_table, "const FLAT_ENTRIES:")),
        ("uber_vulkan.spv", UBER_SPV, extract_hash(gpu_table, "UBER_ARCHIVE_BLAKE3"), parse_spv_entries(gpu_table, "const UBER_ENTRIES:")),
        ("effects_vulkan.spv", EFFECTS_SPV, extract_hash(gpu_table, "EFFECTS_ARCHIVE_BLAKE3"), parse_spv_entries(gpu_table, "const EFFECTS_ENTRIES:")),
        ("fx_vulkan.spv", FX_SPV, extract_hash(fx_table, "ARCHIVE_BLAKE3"), parse_spv_entries(fx_table, "const ENTRIES:")),
        ("light_vulkan.spv", LIGHT_SPV, extract_hash(light_table, "ARCHIVE_BLAKE3"), parse_spv_entries(light_table, "const ENTRIES:")),
        ("video_vulkan.spv", VIDEO_SPV, extract_hash(media_table, "ARCHIVE_BLAKE3"), parse_spv_entries(media_table, "const ENTRIES:")),
    ];

    let mut all_table_keys = Vec::new();
    for (name, archive, expected_archive_hash, entries) in archives {
        let bytes = archive.as_bytes();
        let actual_archive_hash = rune_core::blake3::hash(bytes).to_hex().to_string();
        assert_eq!(
            actual_archive_hash, expected_archive_hash,
            "{name} payload BLAKE3 does not match recorded table hash"
        );
        assert_eq!((bytes.as_ptr() as usize) % 4, 0, "{name} must be 4-byte aligned");
        assert!(bytes.len() >= 20 && bytes.len() % 4 == 0, "{name} must have valid word length");
        assert_eq!(
            archive.as_words()[0],
            rune_gpu::builtin_spv::SPIRV_MAGIC,
            "{name} must start with SPIR-V magic 0x07230203"
        );
        assert!(!entries.is_empty(), "{name} table must not be empty");
        for pair in entries.windows(2) {
            assert!(pair[0].key < pair[1].key, "{name} entries must be strictly sorted");
        }
        for entry in &entries {
            let words = archive
                .slice_entry(*entry)
                .unwrap_or_else(|| panic!("{name}: invalid slice for key {:?}", entry.key));
            assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
            assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
            all_table_keys.push(entry.key);
        }
        let leaked: &'static [rune_gpu::BuiltinSpvEntry] = Box::leak(entries.into_boxed_slice());
        rune_gpu::register_builtin_spv_library(archive, leaked);
    }

    let total_keys = all_table_keys.len();
    all_table_keys.sort();
    all_table_keys.dedup();
    assert_eq!(
        all_table_keys.len(),
        total_keys,
        "split SPIR-V tables must not have overlapping keys"
    );

    let mut misses = 0usize;
    let mut missing_labels = Vec::new();
    let mut check_lookup = |label: &str, wgsl: &str| {
        let Some(words) = rune_gpu::lookup_builtin_spv(wgsl) else {
            misses += 1;
            missing_labels.push(label.to_owned());
            return;
        };
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC, "{label}: bad SPIR-V magic");
        assert_eq!(
            words[1],
            rune_gpu::builtin_spv::SPIRV_VERSION_1_3,
            "{label}: expected SPIR-V 1.3"
        );
        let sentinel = format!("b3:{}", rune_gpu::builtin_spv::source_hash(wgsl).to_hex());
        assert_eq!(
            rune_gpu::lookup_builtin_spv(&sentinel),
            Some(words),
            "{label}: b3 sentinel must resolve identically to raw WGSL"
        );
    };

    let mut layer_blur_wgsl = None;
    for (_group, label, wgsl) in builtin_shader_inventory() {
        if label == "rune/layer_blur.wgsl" {
            layer_blur_wgsl = Some(wgsl.clone());
        }
        check_lookup(label, &wgsl);
    }
    for (label, wgsl) in vulkan_extra_core_shaders() {
        check_lookup(label, &wgsl);
    }
    for (label, wgsl) in extra_archived_shaders() {
        check_lookup(label, &wgsl);
    }

    let lb = layer_blur_wgsl.expect("layer_blur.wgsl in inventory");
    for (mode, additive) in [(0.0, 0.0), (0.0, 1.0), (2.0, 0.0), (2.0, 1.0), (3.0, 0.0)] {
        let constants = [("MODE", mode), ("ADDITIVE", additive)];
        let Some(words) = rune_gpu::lookup_builtin_spv_with_constants(&lb, &constants) else {
            misses += 1;
            missing_labels.push(format!("rune/layer_blur.wgsl ({constants:?})"));
            continue;
        };
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
        assert_eq!(words[1], rune_gpu::builtin_spv::SPIRV_VERSION_1_3);
    }

    assert_eq!(
        misses, 0,
        "{misses} built-in shaders missing precompiled SPIR-V ({missing_labels:?}); run scripts/precompile-spv-shaders.sh"
    );
    assert_eq!(
        all_table_keys.len(),
        72,
        "expected 67 built-in shaders + 5 layer_blur override variants = 72 SPIR-V entries (71 unique)"
    );
}

fn extract_escaped_wgsl(rs_src: &str, marker: &str) -> String {
    let lf = rs_src.replace("\r\n", "\n");
    let rest = lf
        .split_once(marker)
        .unwrap_or_else(|| panic!("missing escaped WGSL marker: {marker:?}"))
        .1;
    let mut out = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return out,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\n') => {
                    while let Some(&next) = chars.peek() {
                        if matches!(next, ' ' | '\t' | '\n' | '\r') {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
                other => panic!("unsupported escape \\{other:?}"),
            },
            c => out.push(c),
        }
    }
    panic!("unterminated escaped WGSL string")
}

fn extra_archived_shaders() -> Vec<(&'static str, String)> {
    let dmabuf = include_str!("../../rune-media/src/native_surface/dmabuf_format.rs");
    let hdr = include_str!("../../rune/src/tooling/headless/hdr_encode.rs");
    let vd = include_str!("../../rune/src/tooling/virtual_desktop/composite.rs");
    vec![
        ("rune/hdr_encode", extract_raw_wgsl(hdr, "pub(super) const WGSL: &str = r#\"")),
        ("rune/virtual_desktop_composite", extract_raw_wgsl(vd, "pub(super) const SHADER: &str = r#\"")),
        ("rune-media/dmabuf_alpha_fill", extract_escaped_wgsl(dmabuf, "pub(crate) const ALPHA_FILL_WGSL: &str = \"")),
        ("rune-media/dmabuf_swap_rb", extract_escaped_wgsl(dmabuf, "pub(crate) const SWAP_RB_WGSL: &str = \"")),
        ("rune-media/grade_single.wgsl", include_str!("../../rune-media/src/grade/pass_single.wgsl").to_owned()),
        ("rune-media/grade_lut.wgsl", include_str!("../../rune-media/src/grade/pass_lut.wgsl").to_owned()),
        ("rune-media/grade_dual.wgsl", include_str!("../../rune-media/src/grade/pass_dual.wgsl").to_owned()),
        ("rune-media/grade_external.wgsl", include_str!("../../rune-media/src/grade/pass_external.wgsl").to_owned()),
    ]
}

fn parse_dxbc_entries(src: &str, marker: &str) -> Vec<rune_gpu::BuiltinDxbcEntry> {
    let block = src
        .split(marker)
        .nth(1)
        .and_then(|s| s.split("];").next())
        .unwrap_or_else(|| panic!("missing {marker:?}"));
    let mut entries = Vec::new();
    for line in block.lines() {
        let Some((_, after_key)) = line.split_once("key: \"") else {
            continue;
        };
        let (key, rest) = after_key.split_once('"').expect("unterminated DXBC key");
        let byte_offset = rest
            .split_once("byte_offset: ")
            .and_then(|(_, s)| s.split(',').next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinDxbcEntry byte_offset");
        let byte_len = rest
            .split_once("byte_len: ")
            .and_then(|(_, s)| s.split(|c| c == ',' || c == '}').next())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .expect("invalid BuiltinDxbcEntry byte_len");
        entries.push(rune_gpu::BuiltinDxbcEntry {
            key: Box::leak(key.to_owned().into_boxed_str()),
            byte_offset,
            byte_len,
        });
    }
    entries
}

/// Cross-platform, GPU-free DXBC precompilation guard: verifies all 5 `.dxbc` archives,
/// payload BLAKE3 hashes, sorted stage keys, and lookup resolution across all 67 built-in shaders.
#[test]
fn every_builtin_shader_has_precompiled_dxbc() {
    static FLAT_DXBC: &[u8] = include_bytes!("../../rune-gpu/src/shaders/builtin_flat_dx12.dxbc");
    static UBER_DXBC: &[u8] = include_bytes!("../../rune-gpu/src/shaders/uber_dx12.dxbc");
    static EFFECTS_DXBC: &[u8] = include_bytes!("../../rune-gpu/src/shaders/effects_dx12.dxbc");
    static FX_DXBC: &[u8] = include_bytes!("../../rune-fx/src/shaders/fx_dx12.dxbc");
    static LIGHT_DXBC: &[u8] = include_bytes!("../src/shaders/light_dx12.dxbc");
    static MEDIA_DXBC: &[u8] = include_bytes!("../../rune-media/shaders/dxbc/media_dx12.dxbc");

    let gpu_table = include_str!("../../rune-gpu/src/builtin_dxbc/table.rs");
    let fx_table = include_str!("../../rune-fx/src/dxbc_table.rs");
    let light_table = include_str!("../src/dxbc_table.rs");
    let media_table = include_str!("../../rune-media/src/dxbc_table.rs");

    let extract_hash = |src: &str, name: &str| -> String {
        let needle = format!("const {name}: &str = \"");
        let (_, rest) = src.split_once(&needle).unwrap_or_else(|| panic!("missing {name}"));
        let (val, _) = rest.split_once('"').expect("unterminated archive hash");
        val.to_owned()
    };

    let archives = [
        ("builtin_flat_dx12.dxbc", FLAT_DXBC, extract_hash(gpu_table, "FLAT_ARCHIVE_BLAKE3"), parse_dxbc_entries(gpu_table, "const FLAT_ENTRIES:")),
        ("uber_dx12.dxbc", UBER_DXBC, extract_hash(gpu_table, "UBER_ARCHIVE_BLAKE3"), parse_dxbc_entries(gpu_table, "const UBER_ENTRIES:")),
        ("effects_dx12.dxbc", EFFECTS_DXBC, extract_hash(gpu_table, "EFFECTS_ARCHIVE_BLAKE3"), parse_dxbc_entries(gpu_table, "const EFFECTS_ENTRIES:")),
        ("fx_dx12.dxbc", FX_DXBC, extract_hash(fx_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(fx_table, "const ENTRIES:")),
        ("light_dx12.dxbc", LIGHT_DXBC, extract_hash(light_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(light_table, "const ENTRIES:")),
        ("media_dx12.dxbc", MEDIA_DXBC, extract_hash(media_table, "ARCHIVE_BLAKE3"), parse_dxbc_entries(media_table, "const ENTRIES:")),
    ];

    let mut all_keys = Vec::new();
    for (name, bytes, expected_hash, entries) in archives {
        assert_eq!(rune_gpu::builtin_dxbc::archive_blake3_hex(bytes), expected_hash, "{name} BLAKE3 mismatch");
        assert_eq!(&bytes[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC, "{name} missing DXBC magic");
        assert!(!entries.is_empty(), "{name} table empty");
        for pair in entries.windows(2) {
            assert!(pair[0].key < pair[1].key, "{name} entries must be strictly sorted");
        }
        for entry in &entries {
            let blob = entry.slice_from(bytes).unwrap_or_else(|| panic!("{name}: invalid slice {:?}", entry.key));
            assert_eq!(&blob[..4], rune_gpu::builtin_dxbc::DXBC_MAGIC);
            all_keys.push(entry.key);
        }
        let leaked: &'static [rune_gpu::BuiltinDxbcEntry] = Box::leak(entries.into_boxed_slice());
        rune_gpu::register_builtin_dxbc_library(bytes, leaked);
    }

    let total = all_keys.len();
    all_keys.sort();
    all_keys.dedup();
    assert_eq!(all_keys.len(), total, "split DXBC tables must not overlap");
    assert_eq!(all_keys.len(), 161, "expected all 161 precompiled DXBC SM 5.1 stage entries across 68 built-in shaders");
}