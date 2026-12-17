//! Canonical built-in WGSL shader inventory across `rune-render`, `rune-gpu`, `rune-fx`,
//! `rune-light`, `rune-media-surface`, `rune-media-av`, and `rune` tooling.
//!
//! Mirrors `crates/rune-render/build.rs`, `crates/rune-render-core/src/variant.rs`, and
//! `crates/rune-light/tests/builtin_shaders.rs` so every LF-normalized WGSL string hashes to the
//! exact same BLAKE3 digest at compile time and runtime.

use std::path::Path;

/// Target shader archive bucket owning a built-in shader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bucket {
    Flat,
    Uber,
    Effects,
    Fx,
    Light,
    MediaSurface,
    MediaGrade,
}

impl Bucket {
    pub const ALL: [Bucket; 7] = [
        Bucket::Flat,
        Bucket::Uber,
        Bucket::Effects,
        Bucket::Fx,
        Bucket::Light,
        Bucket::MediaSurface,
        Bucket::MediaGrade,
    ];

    pub const fn archive_rel_path(self) -> &'static str {
        match self {
            Self::Flat => "crates/rune-gpu/src/shaders/builtin_flat_vulkan.spv",
            Self::Uber => "crates/rune-gpu/src/shaders/uber_vulkan.spv",
            Self::Effects => "crates/rune-gpu/src/shaders/effects_vulkan.spv",
            Self::Fx => "crates/rune-fx/src/shaders/fx_vulkan.spv",
            Self::Light => "crates/rune-light/src/shaders/light_vulkan.spv",
            Self::MediaSurface => "crates/rune-media-surface/shaders/vulkan/surface_vulkan.spv",
            Self::MediaGrade => "crates/rune-media-av/shaders/vulkan/grade_vulkan.spv",
        }
    }

    pub const fn dxbc_archive_rel_path(self) -> &'static str {
        match self {
            Self::Flat => "crates/rune-gpu/src/shaders/builtin_flat_dx12.dxbc",
            Self::Uber => "crates/rune-gpu/src/shaders/uber_dx12.dxbc",
            Self::Effects => "crates/rune-gpu/src/shaders/effects_dx12.dxbc",
            Self::Fx => "crates/rune-fx/src/shaders/fx_dx12.dxbc",
            Self::Light => "crates/rune-light/src/shaders/light_dx12.dxbc",
            Self::MediaSurface => "crates/rune-media-surface/shaders/dxbc/surface_dx12.dxbc",
            Self::MediaGrade => "crates/rune-media-av/shaders/dxbc/grade_dx12.dxbc",
        }
    }
}

/// Complete runtime `PipelineLayout` family used when computing deterministic DX12 SM 5.1
/// register assignments (`Dx12PipelineLayout` in `crates/rune-gpu/src/dx12/pipeline/mod.rs`).
///
/// Shaders sharing a multi-binding pipeline layout (such as `image_fast.wgsl` sharing Windfoil
/// group 0 with `atlas` at binding 1 and `outlines` at binding 5) MUST allocate registers against
/// the complete pipeline layout rather than compacting from shader-local declarations alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DxbcLayoutKind {
    /// Shader's own declared bindings match its runtime `PipelineLayout` 1-to-1.
    ShaderDeclared,
    /// Group 0 is `metallib::uber_bind_entries()` (`0:U, 1:T, 2:T, 3:U, 4:S, 6:T`).
    ClassicUber,
    /// Group 0 is `variant::windfoil_bind_entries()` (`0:U, 1:T, 2:T, 3:U, 4:S, 5:T, 6:T`),
    /// combined with any group >= 1 bindings declared in the shader (or extra dynamic UBO).
    WindfoilGroup0,
    /// `backdrop_blur.wgsl` group 0: `0:T, 1:T, 2:S, 3:U(dyn)`.
    BackdropBlur,
    /// `rune-fx` effect shaders sharing `fx0` (`0:U, 1:SR, 2:SR`) + `fx1` (`0:T, 1:T, 2:S, 3:T, 4:U`).
    FxEffect,
}

/// One built-in WGSL shader and any pipeline-override constant combinations it uses.
pub struct ShaderSpec {
    pub bucket: Bucket,
    pub label: &'static str,
    pub wgsl: String,
    /// Complete runtime pipeline layout family for DXBC register allocation.
    pub dxbc_layout: DxbcLayoutKind,
    /// Override constant sets to specialize in addition to the default (empty) compilation.
    pub override_variants: Vec<Vec<(&'static str, f64)>>,
    /// When true, emit only in the DXBC archive (skipped by SPIR-V generation).
    pub dxbc_only: bool,
}

pub(crate) fn read_lf(root: &Path, rel: &str) -> String {
    let full = root.join(rel);
    std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", full.display()))
        .replace("\r\n", "\n")
}

pub(crate) fn extract_raw_wgsl(rs_src: &str, marker: &str) -> String {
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

/// Extracts a standard Rust string literal (supporting `\n`, `\t`, `\\`, `\"`, and `\<newline>`
/// line continuations) immediately following `marker` (which must end at the opening `"`).
pub(crate) fn extract_escaped_wgsl(rs_src: &str, marker: &str) -> String {
    let rest = rs_src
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
                        if next == ' ' || next == '\t' || next == '\n' || next == '\r' {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
                other => panic!("unsupported escape \\{other:?} in WGSL string after {marker:?}"),
            },
            c => out.push(c),
        }
    }
    panic!("unterminated escaped WGSL string after: {marker:?}")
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

pub(crate) fn windfoil_wgsl(clip: &str, shader: &str, outline: &str) -> String {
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

pub(crate) fn pinned_wgsl(base: &str, kind: u32) -> String {
    const PINNED_OFF: &str = "const PINNED_KIND: f32 = -1.0;";
    assert_eq!(
        base.matches(PINNED_OFF).count(),
        1,
        "uber WGSL PINNED_KIND anchor"
    );
    base.replacen(PINNED_OFF, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1)
}

pub(crate) fn dual_wgsl(windfoil: &str, variant_rs: &str) -> String {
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
    with_layout(bucket, label, wgsl, DxbcLayoutKind::ShaderDeclared)
}

fn with_layout(
    bucket: Bucket,
    label: &'static str,
    wgsl: String,
    dxbc_layout: DxbcLayoutKind,
) -> ShaderSpec {
    ShaderSpec {
        bucket,
        label,
        wgsl,
        dxbc_layout,
        override_variants: Vec::new(),
        dxbc_only: false,
    }
}

fn dxbc_only_with_layout(
    bucket: Bucket,
    label: &'static str,
    wgsl: String,
    dxbc_layout: DxbcLayoutKind,
) -> ShaderSpec {
    ShaderSpec {
        dxbc_only: true,
        ..with_layout(bucket, label, wgsl, dxbc_layout)
    }
}

/// Loads every built-in WGSL shader from `root` (67 distinct shaders + 5 `layer_blur` override
/// variants = 72 lookup entries / 71 unique SPIR-V 1.3 modules).
pub fn load_inventory(root: &Path) -> Vec<ShaderSpec> {
    let clip = read_lf(root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let shader = read_lf(root, "crates/rune-render-core/src/shaders/shader.wgsl");
    let outline = read_lf(root, "crates/rune-render-core/src/shaders/outline.wgsl");
    let variant_rs = read_lf(root, "crates/rune-render-core/src/variant.rs");
    let classic = format!("{clip}\n{shader}");
    let windfoil = windfoil_wgsl(&clip, &shader, &outline);
    let dual = dual_wgsl(&windfoil, &variant_rs);

    let fx_common = read_lf(root, "crates/rune-fx/src/shaders/common.wgsl");
    let light_common = read_lf(root, "crates/rune-light/src/shaders/common.wgsl");
    let gi = read_lf(root, "crates/rune-light/src/shaders/gi.wgsl");
    let glass = read_lf(root, "crates/rune-light/src/shaders/glass.wgsl");

    let drop_shadow_rs = read_lf(root, "crates/rune-render-fx/src/layers/drop_shadow/wgsl.rs");
    let scroll_fade_rs = read_lf(root, "crates/rune-render-fx/src/layers/scroll_fade_blur/wgsl.rs");
    let sfb_gauss = extract_raw_wgsl(
        &scroll_fade_rs,
        "const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#\"",
    );
    let sfb_pass1_body = extract_raw_wgsl(&scroll_fade_rs, "const BLUR_PASS_BODY_WGSL: &str = r#\"");
    let sfb_comp_body =
        extract_raw_wgsl(&scroll_fade_rs, "const COMPOSITE_BODY_WGSL: &str = r#\"");

    let dmabuf_rs = read_lf(root, "crates/rune-media-surface/src/native_surface/dmabuf_format.rs");
    let hdr_encode_rs = read_lf(root, "crates/rune-devtools/src/tooling/headless/hdr_encode.rs");
    let vd_composite_rs = read_lf(root, "crates/rune-devtools/src/tooling/virtual_desktop/composite.rs");

    vec![
        // ---- Flat core (always linked in rune-gpu for minimal flat-only binaries) ----
        with_layout(
            Bucket::Flat,
            "rune/glyph_compact_unfaded.wgsl",
            read_lf(root, "crates/rune-render-core/src/shaders/glyph_compact_unfaded.wgsl"),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Flat,
            "rune/rect_fast.wgsl",
            read_lf(root, "crates/rune-render-core/src/shaders/rect_fast.wgsl"),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        // ---- Uber (lazily registered via `register_uber_shader_library`; dead-stripped when unused) ----
        with_layout(Bucket::Uber, "rune/uber (classic)", classic.clone(), DxbcLayoutKind::ClassicUber),
        with_layout(Bucket::Uber, "rune/uber (windfoil)", windfoil.clone(), DxbcLayoutKind::WindfoilGroup0),
        with_layout(Bucket::Uber, "rune/uber (dual)", dual, DxbcLayoutKind::WindfoilGroup0),
        with_layout(
            Bucket::Uber,
            "rune/glyph_compact.wgsl",
            format!("{clip}\n{}", read_lf(root, "crates/rune-render-core/src/shaders/glyph_compact.wgsl")),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/glyph_compact_lcd.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                read_lf(root, "crates/rune-render-core/src/shaders/glyph_compact_lcd.wgsl")
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/glyph_compact_lcd_unfaded.wgsl",
            format!(
                "enable dual_source_blending;\n{}",
                read_lf(root, "crates/rune-render-core/src/shaders/glyph_compact_lcd_unfaded.wgsl")
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/glyph_lcd_atlas.wgsl",
            format!(
                "enable dual_source_blending;\n{clip}\n{}",
                read_lf(root, "crates/rune-render-core/src/shaders/glyph_lcd_atlas.wgsl")
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/image_fast.wgsl",
            read_lf(root, "crates/rune-render-core/src/shaders/image_fast.wgsl"),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/rect_opaque.wgsl",
            read_lf(root, "crates/rune-render-core/src/shaders/rect_opaque.wgsl"),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        // Windows `start_pinned` only runs on `Uber::Windfoil`, so every pinned DXBC fragment
        // shares `WindfoilGroup0` (notably keeping `images_plain` at `t3` for `k7`).
        with_layout(
            Bucket::Uber,
            "rune/pinned_classic (k0 rect)",
            pinned_wgsl(&classic, 0),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/pinned_classic (k1 shadow)",
            pinned_wgsl(&classic, 1),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/pinned_windfoil (k2 glyph)",
            pinned_wgsl(&windfoil, 2),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        dxbc_only_with_layout(
            Bucket::Uber,
            "rune/pinned_windfoil (k6 triangle)",
            pinned_wgsl(&windfoil, 6),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/pinned_classic (k2 glyph_atlas)",
            pinned_wgsl(&classic, 2),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/pinned_classic (k7 image)",
            pinned_wgsl(&classic, 7),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Uber,
            "rune/pinned_classic (k8 layer)",
            pinned_wgsl(&classic, 8),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        plain(
            Bucket::Uber,
            "rune/damage_blit",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render-core/src/damaged.rs"),
                "pub const BLIT_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Uber,
            "rune/backdrop_blit",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render-core/src/pass/blit.rs"),
                "pub const BACKDROP_BLIT_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Uber,
            "rune/damage_clear",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render-core/src/damaged/retained/blit.rs"),
                "const CLEAR_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Uber,
            "rune/csd_corners",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-render-core/src/csd_corners.rs"),
                "Some(\"rounded corners\"),\n                            r#\"",
            ),
        ),
        plain(
            Bucket::Uber,
            "rune/surface_alpha.wgsl",
            read_lf(root, "crates/rune-render-core/src/shaders/surface_alpha.wgsl"),
        ),
        // ---- Effects (lazily registered offscreen layers, backdrop blur, mipmaps, tooling) ----
        with_layout(
            Bucket::Effects,
            "rune/backdrop_blur.wgsl",
            read_lf(root, "crates/rune-render-fx/src/shaders/backdrop_blur.wgsl"),
            DxbcLayoutKind::BackdropBlur,
        ),
        with_layout(
            Bucket::Effects,
            "rune/backdrop_composite.wgsl",
            format!(
                "{clip}\n{}",
                read_lf(root, "crates/rune-render-fx/src/shaders/backdrop_composite.wgsl")
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Effects,
            "rune/backdrop_blur_filter",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render-fx/src/backdrop_blur/filter.rs"),
                    "pub const FILTER_COMPOSITE_WGSL: &str = r#\""
                )
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        ShaderSpec {
            bucket: Bucket::Effects,
            label: "rune/layer_blur.wgsl",
            wgsl: read_lf(root, "crates/rune-render-fx/src/shaders/layer_blur.wgsl"),
            dxbc_layout: DxbcLayoutKind::ShaderDeclared,
            override_variants: vec![
                vec![("MODE", 0.0), ("ADDITIVE", 0.0)],
                vec![("MODE", 0.0), ("ADDITIVE", 1.0)],
                vec![("MODE", 2.0), ("ADDITIVE", 0.0)],
                vec![("MODE", 2.0), ("ADDITIVE", 1.0)],
                vec![("MODE", 3.0), ("ADDITIVE", 0.0)],
            ],
            dxbc_only: false,
        },
        plain(
            Bucket::Effects,
            "rune/blur_atlas.wgsl",
            read_lf(root, "crates/rune-render-fx/src/shaders/blur_atlas.wgsl"),
        ),
        with_layout(
            Bucket::Effects,
            "rune/blur_atlas_composite.wgsl",
            format!(
                "{clip}\n{}",
                read_lf(root, "crates/rune-render-fx/src/shaders/blur_atlas_composite.wgsl")
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        plain(
            Bucket::Effects,
            "rune/drop_shadow_blur",
            extract_raw_wgsl(&drop_shadow_rs, "pub const ALPHA_BLUR_WGSL: &str = r#\""),
        ),
        with_layout(
            Bucket::Effects,
            "rune/drop_shadow_composite",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(&drop_shadow_rs, "pub const COMPOSITE_WGSL: &str = r#\"")
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        plain(
            Bucket::Effects,
            "rune/scroll_fade_blur_pass1",
            format!("{sfb_pass1_body}\n{sfb_gauss}"),
        ),
        with_layout(
            Bucket::Effects,
            "rune/scroll_fade_blur_composite",
            format!("{clip}\n{sfb_comp_body}\n{sfb_gauss}"),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Effects,
            "rune/mask",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render-fx/src/layers/mask.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Effects,
            "rune/affine",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render-fx/src/layers/affine.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Effects,
            "rune/cutout",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render-fx/src/layers/cutout/wgsl.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        with_layout(
            Bucket::Effects,
            "rune/motion_blur",
            format!(
                "{clip}\n{}",
                extract_raw_wgsl(
                    &read_lf(root, "crates/rune-render-fx/src/layers/motion_blur/wgsl.rs"),
                    "pub const WGSL: &str = r#\""
                )
            ),
            DxbcLayoutKind::WindfoilGroup0,
        ),
        plain(
            Bucket::Effects,
            "rune-gpu/mipmap",
            extract_raw_wgsl(
                &read_lf(root, "crates/rune-gpu/src/mipmap.rs"),
                "const DOWNSAMPLE_WGSL: &str = r#\"",
            ),
        ),
        plain(
            Bucket::Effects,
            "rune/hdr_encode",
            extract_raw_wgsl(&hdr_encode_rs, "#[doc(hidden)] pub const WGSL: &str = r#\""),
        ),
        plain(
            Bucket::Effects,
            "rune/virtual_desktop_composite",
            extract_raw_wgsl(&vd_composite_rs, "#[doc(hidden)] pub const SHADER: &str = r#\""),
        ),
        // ---- rune-media (surface) ----
        plain(
            Bucket::MediaSurface,
            "rune-media/video.wgsl",
            read_lf(root, "crates/rune-media-surface/src/native_surface/video.wgsl"),
        ),
        plain(
            Bucket::MediaSurface,
            "rune-media/dmabuf_alpha_fill",
            extract_escaped_wgsl(&dmabuf_rs, "pub(crate) const ALPHA_FILL_WGSL: &str = \""),
        ),
        plain(
            Bucket::MediaSurface,
            "rune-media/dmabuf_swap_rb",
            extract_escaped_wgsl(&dmabuf_rs, "pub(crate) const SWAP_RB_WGSL: &str = \""),
        ),
        // ---- rune-media (grade) ----
        plain(
            Bucket::MediaGrade,
            "rune-media/grade_single.wgsl",
            read_lf(root, "crates/rune-media-av/src/grade/pass_single.wgsl"),
        ),
        plain(
            Bucket::MediaGrade,
            "rune-media/grade_lut.wgsl",
            read_lf(root, "crates/rune-media-av/src/grade/pass_lut.wgsl"),
        ),
        plain(
            Bucket::MediaGrade,
            "rune-media/grade_dual.wgsl",
            read_lf(root, "crates/rune-media-av/src/grade/pass_dual.wgsl"),
        ),
        plain(
            Bucket::MediaGrade,
            "rune-media/grade_external.wgsl",
            read_lf(root, "crates/rune-media-av/src/grade/pass_external.wgsl"),
        ),
        // ---- rune-fx ----
        with_layout(
            Bucket::Fx,
            "rune-fx/glow.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/glow.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/pulse.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/pulse.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/electric.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/electric.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/fire.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/fire.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/distort.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/distort.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/motion.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/motion.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/extras.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/extras.wgsl")),
            DxbcLayoutKind::FxEffect,
        ),
        with_layout(
            Bucket::Fx,
            "rune-fx/fill.wgsl",
            format!("{clip}\n{fx_common}\n{}", read_lf(root, "crates/rune-fx/src/shaders/fill.wgsl")),
            DxbcLayoutKind::FxEffect,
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