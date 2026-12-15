//! Canonical built-in WGSL shader inventory across `rune-render`, `rune-gpu`, `rune-fx`,
//! `rune-light`, and `rune-media`.
//!
//! Mirrors `crates/rune-render/build.rs`, `crates/rune-render/src/variant.rs`, and
//! `crates/rune-light/tests/builtin_shaders.rs` so every LF-normalized WGSL string hashes to the
//! exact same BLAKE3 digest at compile time and runtime.

use std::path::Path;

/// Target `.spv` archive bucket owning a built-in shader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bucket {
    Core,
    Effects,
    Fx,
    Light,
    Media,
}

impl Bucket {
    pub const ALL: [Bucket; 5] = [
        Bucket::Core,
        Bucket::Effects,
        Bucket::Fx,
        Bucket::Light,
        Bucket::Media,
    ];

    pub const fn archive_rel_path(self) -> &'static str {
        match self {
            Self::Core => "crates/rune-gpu/src/shaders/builtin_vulkan.spv",
            Self::Effects => "crates/rune-gpu/src/shaders/effects_vulkan.spv",
            Self::Fx => "crates/rune-fx/src/shaders/fx_vulkan.spv",
            Self::Light => "crates/rune-light/src/shaders/light_vulkan.spv",
            Self::Media => "crates/rune-media/shaders/vulkan/video_vulkan.spv",
        }
    }
}

/// One built-in WGSL shader and any pipeline-override constant combinations it uses.
pub struct ShaderSpec {
    pub bucket: Bucket,
    pub label: &'static str,
    pub wgsl: String,
    /// Override constant sets to specialize in addition to the default (empty) compilation.
    pub override_variants: Vec<Vec<(&'static str, f64)>>,
}

fn read_lf(root: &Path, rel: &str) -> String {
    let full = root.join(rel);
    std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", full.display()))
        .replace("\r\n", "\n")
}

fn extract_raw_wgsl(rs_src: &str, marker: &str) -> String {
    let rest = rs_src
        .split_once(marker)
        .unwrap_or_else(|| panic!("missing inline WGSL marker: {marker:?}"))
        .1;
    let body = rest
        .split_once("\"#")
        .unwrap_or_else(|| panic!("unterminated raw WGSL string after: {marker:?}"))
        .0;
    body.to_owned()
}

fn gi_section(src: &str, name: &str) -> String {
    let mut parts = src.split("// ---- ");
    let header = parts.next().unwrap_or_default();
    let body = parts.find(|p| p.starts_with(name)).unwrap_or_default();
    format!("{header}\n// ---- {body}")
}

fn glass_section(src: &str, name: &str) -> String {
    let (main, pyr) = src.split_once("// ---- pyramid ----").unwrap_or((src, ""));
    if name == "pyramid" {
        pyr.to_owned()
    } else {
        main.to_owned()
    }
}

fn windfoil_wgsl(clip: &str, shader: &str, outline: &str) -> String {
    const GLYPH_BRANCH: &str = "        if i.uv.z > 0.0 || rotated {";
    const OUTLINE_BRANCH: &str = "        if i.radii.w > 0.0 {\n            cov = outline_glyph(i, screen);\n        } else if i.radii.x > 0.5 && !(i.uv.z > 0.0 || rotated) {\n            cov = lcd_mask(i, screen);\n        } else if i.uv.z > 0.0 || rotated {";
    assert_eq!(
        shader.matches(GLYPH_BRANCH).count(),
        1,
        "shader.wgsl GLYPH_BRANCH anchor"
    );
    format!(
        "{clip}\n{}\n{outline}",
        shader.replacen(GLYPH_BRANCH, OUTLINE_BRANCH, 1)
    )
}

fn pinned_wgsl(base: &str, kind: u32) -> String {
    const PINNED_OFF: &str = "const PINNED_KIND: f32 = -1.0;";
    assert_eq!(
        base.matches(PINNED_OFF).count(),
        1,
        "uber WGSL PINNED_KIND anchor"
    );
    base.replacen(PINNED_OFF, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1)
}

fn dual_wgsl(windfoil: &str, variant_rs: &str) -> String {
    const FS_ENTRY: &str = "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {";
    const SUBPIXEL_OFF: &str = "const OUTLINE_SUBPIXEL: bool = false;";
    assert_eq!(windfoil.matches(FS_ENTRY).count(), 1, "windfoil FS_ENTRY anchor");
    assert_eq!(
        windfoil.matches(SUBPIXEL_OFF).count(),
        1,
        "windfoil OUTLINE_SUBPIXEL anchor"
    );
    let dual_entry = extract_raw_wgsl(variant_rs, "pub const DUAL_ENTRY: &str = r#\"");
    let body = windfoil
        .replacen(FS_ENTRY, "fn fs_premul(i: Out) -> vec4<f32> {", 1)
        .replacen(SUBPIXEL_OFF, "const OUTLINE_SUBPIXEL: bool = true;", 1);
    format!("enable dual_source_blending;\n{body}\n{dual_entry}")
}

fn plain(bucket: Bucket, label: &'static str, wgsl: String) -> ShaderSpec {
    ShaderSpec {
        bucket,
        label,
        wgsl,
        override_variants: Vec::new(),
    }
}

/// Loads every built-in WGSL shader from `root`.
pub fn load_inventory(root: &Path) -> Vec<ShaderSpec> {
    let clip = read_lf(root, "crates/rune-render/src/shaders/clip.wgsl");
    let shader = read_lf(root, "crates/rune-render/src/shaders/shader.wgsl");
    let outline = read_lf(root, "crates/rune-render/src/shaders/outline.wgsl");
    let variant_rs = read_lf(root, "crates/rune-render/src/variant.rs");
    let classic = format!("{clip}\n{shader}");
    let windfoil = windfoil_wgsl(&clip, &shader, &outline);
    let dual = dual_wgsl(&windfoil, &variant_rs);

    let fx_common = read_lf(root, "crates/rune-fx/src/shaders/common.wgsl");
    let light_common = read_lf(root, "crates/rune-light/src/shaders/common.wgsl");
    let gi = read_lf(root, "crates/rune-light/src/shaders/gi.wgsl");
    let glass = read_lf(root, "crates/rune-light/src/shaders/glass.wgsl");

    let drop_shadow_rs = read_lf(root, "crates/rune-render/src/layers/drop_shadow/wgsl.rs");
    let scroll_fade_rs = read_lf(root, "crates/rune-render/src/layers/scroll_fade_blur/wgsl.rs");
    let sfb_gauss = extract_raw_wgsl(
        &scroll_fade_rs,
        "const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#\"",
    );
    let sfb_pass1_body = extract_raw_wgsl(&scroll_fade_rs, "const BLUR_PASS_BODY_WGSL: &str = r#\"");
    let sfb_comp_body =
        extract_raw_wgsl(&scroll_fade_rs, "const COMPOSITE_BODY_WGSL: &str = r#\"");

    vec![
        // ---- Core (uber + flat-frame + compact glyphs + fast-path + dual LCD + Vulkan pinned) ----
        plain(Bucket::Core, "rune/uber (classic)", classic.clone()),
        plain(Bucket::Core, "rune/uber (windfoil)", windfoil.clone()),
        plain(Bucket::Core, "rune/uber (dual)", dual),
        plain(
            Bucket::Core,
            "rune/glyph_compact.wgsl",
            format!("{clip}\n{}", read_lf(root, "crates/rune-render/src/shaders/glyph_compact.wgsl")),
        ),
        plain(
            Bucket::Core,
            "rune/glyph_compact_unfaded.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/glyph_compact_unfaded.wgsl"),
        ),
        plain(
            Bucket::Core,
            "rune/glyph_compact_lcd.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                read_lf(root, "crates/rune-render/src/shaders/glyph_compact_lcd.wgsl")
            ),
        ),
        plain(
            Bucket::Core,
            "rune/glyph_compact_lcd_unfaded.wgsl",
            format!(
                "enable dual_source_blending;\n{}",
                read_lf(root, "crates/rune-render/src/shaders/glyph_compact_lcd_unfaded.wgsl")
            ),
        ),
        plain(
            Bucket::Core,
            "rune/glyph_lcd_atlas.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                read_lf(root, "crates/rune-render/src/shaders/glyph_lcd_atlas.wgsl")
            ),
        ),
        plain(
            Bucket::Core,
            "rune/image_fast.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/image_fast.wgsl"),
        ),
        plain(
            Bucket::Core,
            "rune/rect_opaque.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/rect_opaque.wgsl"),
        ),
        plain(
            Bucket::Core,
            "rune/rect_fast.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/rect_fast.wgsl"),
        ),
        plain(
            Bucket::Core,
            "rune/pinned_classic (k0 rect)",
            pinned_wgsl(&classic, 0),
        ),
        plain(
            Bucket::Core,
            "rune/pinned_classic (k1 shadow)",
            pinned_wgsl(&classic, 1),
        ),
        plain(
            Bucket::Core,
            "rune/pinned_windfoil (k2 glyph)",
            pinned_wgsl(&windfoil, 2),
        ),
        plain(
            Bucket::Core,
            "rune/pinned_classic (k2 glyph_atlas)",
            pinned_wgsl(&classic, 2),
        ),
        plain(
            Bucket::Core,
            "rune/pinned_classic (k7 image)",
            pinned_wgsl(&classic, 7),
        ),
        plain(
            Bucket::Core,
            "rune/pinned_classic (k8 layer)",
            pinned_wgsl(&classic, 8),
        ),
        plain(
            Bucket::Core,
            "rune/damage_blit",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render/src/damaged.rs"),
                "pub const BLIT_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Core,
            "rune/backdrop_blit",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render/src/pass/blit.rs"),
                "pub const BACKDROP_BLIT_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Core,
            "rune/damage_clear",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render/src/damaged/retained/blit.rs"),
                "const CLEAR_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Core,
            "rune/csd_corners",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render/src/csd_corners.rs"),
                "Some(\"rounded corners\"),\n                            r#\"",
            ),
        ),
        plain(
            Bucket::Core,
            "rune/surface_alpha.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/surface_alpha.wgsl"),
        ),
        // ---- Effects (lazily registered offscreen layers, backdrop blur, mipmaps) ----
        plain(
            Bucket::Effects,
            "rune/backdrop_blur.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/backdrop_blur.wgsl"),
        ),
        plain(
            Bucket::Effects,
            "rune/backdrop_composite.wgsl",
            format!(
                "{clip}\n{}",
                read_lf(root, "crates/rune-render/src/shaders/backdrop_composite.wgsl")
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/backdrop_blur_filter",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render/src/backdrop_blur/filter.rs"),
                    "pub const FILTER_COMPOSITE_WGSL: &str = r#\""
                )
            ),
        ),
        ShaderSpec {
            bucket: Bucket::Effects,
            label: "rune/layer_blur.wgsl",
            wgsl: read_lf(root, "crates/rune-render/src/shaders/layer_blur.wgsl"),
            override_variants: vec![
                vec![("MODE", 0.0), ("ADDITIVE", 0.0)],
                vec![("MODE", 0.0), ("ADDITIVE", 1.0)],
                vec![("MODE", 2.0), ("ADDITIVE", 0.0)],
                vec![("MODE", 2.0), ("ADDITIVE", 1.0)],
                vec![("MODE", 3.0), ("ADDITIVE", 0.0)],
            ],
        },
        plain(
            Bucket::Effects,
            "rune/blur_atlas.wgsl",
            read_lf(root, "crates/rune-render/src/shaders/blur_atlas.wgsl"),
        ),
        plain(
            Bucket::Effects,
            "rune/blur_atlas_composite.wgsl",
            format!(
                "{clip}\n{}",
                read_lf(root, "crates/rune-render/src/shaders/blur_atlas_composite.wgsl")
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/drop_shadow_blur",
            extract_raw_wgsl(&drop_shadow_rs, "pub const ALPHA_BLUR_WGSL: &str = r#\""),
        ),
        plain(
            Bucket::Effects,
            "rune/drop_shadow_composite",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(&drop_shadow_rs, "pub const COMPOSITE_WGSL: &str = r#\"")
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/scroll_fade_blur_pass1",
            format!("{sfb_pass1_body}\n{sfb_gauss}"),
        ),
        plain(
            Bucket::Effects,
            "rune/scroll_fade_blur_composite",
            format!("{clip}\n{sfb_comp_body}\n{sfb_gauss}"),
        ),
        plain(
            Bucket::Effects,
            "rune/mask",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render/src/layers/mask.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/affine",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render/src/layers/affine.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/cutout",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render/src/layers/cutout/wgsl.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/motion_blur",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render/src/layers/motion_blur/wgsl.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
        ),
        plain(
            Bucket::Effects,
            "rune-gpu/mipmap",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-gpu/src/mipmap.rs"),
                "const DOWNSAMPLE_WGSL: &str = r#\"",
            ),
        ),
        // ---- rune-media ----
        plain(
            Bucket::Media,
            "rune-media/video.wgsl",
            read_lf(root, "crates/rune-media/src/native_surface/video.wgsl"),
        ),
        // ---- rune-fx ----
        plain(
            Bucket::Fx,
            "rune-fx/glow.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/glow.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/pulse.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/pulse.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/electric.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/electric.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/fire.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/fire.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/distort.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/distort.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/motion.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/motion.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/extras.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/extras.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/fill.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/fill.wgsl")),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/mip.wgsl",
            read_lf(root, "crates/rune-fx/src/shaders/mip.wgsl"),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/blur.wgsl",
            read_lf(root, "crates/rune-fx/src/shaders/blur.wgsl"),
        ),
        plain(
            Bucket::Fx,
            "rune-fx/firesim.wgsl",
            read_lf(root, "crates/rune-fx/src/shaders/firesim.wgsl"),
        ),
        // ---- rune-light ----
        plain(
            Bucket::Light,
            "rune-light/gbuffer.wgsl",
            format!("{light_common}\n{}", read_lf(root, "crates/rune-light/src/shaders/gbuffer.wgsl")),
        ),
        plain(
            Bucket::Light,
            "rune-light/field.wgsl",
            format!("{light_common}\n{}", read_lf(root, "crates/rune-light/src/shaders/field.wgsl")),
        ),
        plain(
            Bucket::Light,
            "rune-light/shadow.wgsl",
            format!("{light_common}\n{}", read_lf(root, "crates/rune-light/src/shaders/shadow.wgsl")),
        ),
        plain(
            Bucket::Light,
            "rune-light/gi.wgsl (scene)",
            format!("{light_common}\n{}", gi_section(&gi, "scene")),
        ),
        plain(
            Bucket::Light,
            "rune-light/gi.wgsl (cascades)",
            format!("{light_common}\n{}", gi_section(&gi, "cascades")),
        ),
        plain(
            Bucket::Light,
            "rune-light/gi.wgsl (fluence)",
            format!("{light_common}\n{}", gi_section(&gi, "fluence")),
        ),
        plain(
            Bucket::Light,
            "rune-light/composite.wgsl",
            format!("{light_common}\n{}", read_lf(root, "crates/rune-light/src/shaders/composite.wgsl")),
        ),
        plain(
            Bucket::Light,
            "rune-light/noop",
            format!("{light_common}\n@compute @workgroup_size(1) fn noop() {{}}"),
        ),
        plain(
            Bucket::Light,
            "rune-light/glass.wgsl (pyramid)",
            glass_section(&glass, "pyramid"),
        ),
        plain(
            Bucket::Light,
            "rune-light/glass.wgsl (glass)",
            glass_section(&glass, "glass"),
        ),
    ]
}