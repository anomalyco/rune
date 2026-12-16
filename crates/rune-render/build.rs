//! Joins the uber shader's WGSL once, when Rune builds.
//!
//! Classic is `clip.wgsl` and `shader.wgsl`; Windfoil (render/variant.rs) is Classic with
//! `outline.wgsl`'s glyph branch put before shader.wgsl's atlas branch, then outline.wgsl. Each
//! file's `\r\n` is read as `\n`, so a checkout with CRLF line endings (Git for Windows'
//! `core.autocrlf=true`) builds the same text, and the same hashes, as an LF one. The text and its
//! BLAKE3 go to `$OUT_DIR/uber_wgsl.rs` (render/uber_wgsl.rs includes it). Precompiled DX12,
//! Metal, and Vulkan SPIR-V staleness checks run only for targets and features that actually ship
//! those shaders; when `RUNE_REQUIRE_PRECOMPILED_SHADERS` is enabled, any stale or missing shader
//! or mismatched layout/archive hash for the active target fails the build instead of emitting a
//! `cargo::warning`.
//!
//! Canonical constants and ABI parameters from `src/shaders/*.wgsl` are parsed by
//! `crates/rune-paint/build.rs` into `rune_paint::shader_consts`, so Rust mirrors share one source
//! of truth with WGSL without perturbing the precompiled shader bytes or hashes.

use std::collections::BTreeSet;
use std::path::Path;

#[path = "src/dxbc_freshness.rs"]
mod dxbc_freshness;
#[path = "src/precompiled_check.rs"]
mod precompiled_check;
#[path = "src/wgsl_const.rs"]
mod wgsl_const;
#[path = "src/wgsl_minify.rs"]
mod wgsl_minify;

fn target_checks_spv(target_os: &str) -> bool {
    target_os == "linux" || target_os == "android"
}

fn read_lf_rel(root: &Path, rel: &str, on_path: &mut dyn FnMut(&str)) -> String {
    on_path(rel);
    let full = root.join(rel);
    std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("{}: {e}", full.display()))
        .replace("\r\n", "\n")
}

fn parse_spv_table_keys(table_src: &str, marker: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let lf = table_src.replace("\r\n", "\n");
    let Some(rest) = lf.split(marker).nth(1) else {
        return keys;
    };
    let block = rest.split("];").next().unwrap_or(rest);
    for line in block.lines() {
        if let Some((_, after)) = line.split_once("key: \"")
            && let Some((key, _)) = after.split_once('"')
        {
            keys.insert(key.to_owned());
        }
    }
    keys
}

fn parse_spv_const_str<'a>(table_src: &'a str, const_name: &str) -> Option<&'a str> {
    let needle = format!("const {const_name}: &str = \"");
    let (_, after) = table_src.split_once(&needle)?;
    let (val, _) = after.split_once('"')?;
    Some(val)
}

fn extract_escaped_const(rs_src: &str, marker: &str) -> String {
    let Some((_, rest)) = rs_src.split_once(marker) else {
        return String::new();
    };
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
                _ => {}
            },
            c => out.push(c),
        }
    }
    out
}

fn check_dxbc_keys(
    label: &str,
    table_keys: &BTreeSet<String>,
    expected: &[(&str, String)],
    report: &mut precompiled_check::StaleReport,
) {
    let stale: Vec<&str> = expected
        .iter()
        .filter_map(|(name, key)| (!table_keys.contains(key)).then_some(*name))
        .collect();
    if !stale.is_empty() {
        report.messages.push(format!(
            "The precompiled DX12 {label} DXBC table is stale for {stale:?}: run `scripts/precompile-dxbc-shaders.ps1`"
        ));
    }
}

fn verify_dxbc_archive(
    root: &Path,
    archive_rel: &str,
    table_src: &str,
    hash_const: &str,
    report: &mut precompiled_check::StaleReport,
    on_path: &mut dyn FnMut(&str),
) {
    on_path(archive_rel);
    let bytes = match std::fs::read(root.join(archive_rel)) {
        Ok(b) => b,
        Err(_) => {
            report.messages.push(format!(
                "Missing precompiled DX12 DXBC archive {archive_rel}: run `scripts/precompile-dxbc-shaders.ps1`"
            ));
            return;
        }
    };
    if bytes.len() < 32 || &bytes[..4] != b"DXBC" {
        report.messages.push(format!(
            "Precompiled DX12 DXBC archive {archive_rel} has invalid header: run `scripts/precompile-dxbc-shaders.ps1`"
        ));
        return;
    }
    let needle = format!("const {hash_const}: &str = \"");
    let expected = table_src
        .split_once(&needle)
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(h, _)| h);
    let actual = precompiled_check::blake3_hex(&bytes);
    if expected != Some(actual.as_str()) {
        report.messages.push(format!(
            "Precompiled DX12 DXBC archive {archive_rel} BLAKE3 mismatch: run `scripts/precompile-dxbc-shaders.ps1`"
        ));
    }
}

fn verify_spv_archive(
    root: &Path,
    archive_rel: &str,
    table_src: &str,
    hash_const: &str,
    report: &mut precompiled_check::StaleReport,
    on_path: &mut dyn FnMut(&str),
) {
    const SPIRV_MAGIC_LE: [u8; 4] = [0x03, 0x02, 0x23, 0x07];
    on_path(archive_rel);
    let full = root.join(archive_rel);
    let Ok(bytes) = std::fs::read(&full) else {
        report.messages.push(format!(
            "Precompiled Vulkan SPIR-V archive {archive_rel} is missing: run `scripts/precompile-spv-shaders.sh`"
        ));
        return;
    };
    if bytes.len() < 20 || bytes.len() % 4 != 0 || bytes[..4] != SPIRV_MAGIC_LE {
        report.messages.push(format!(
            "Precompiled Vulkan SPIR-V archive {archive_rel} has invalid header or alignment: run `scripts/precompile-spv-shaders.sh`"
        ));
        return;
    }
    let actual_hash = precompiled_check::blake3_hex(&bytes);
    match parse_spv_const_str(table_src, hash_const) {
        Some(expected) if expected == actual_hash => {}
        Some(expected) => {
            report.messages.push(format!(
                "Precompiled Vulkan SPIR-V archive {archive_rel} payload hash drifted (recorded {expected}, actual {actual_hash}): run `scripts/precompile-spv-shaders.sh`"
            ));
        }
        None => {
            report.messages.push(format!(
                "Precompiled Vulkan SPIR-V table is missing `{hash_const}` for {archive_rel}: run `scripts/precompile-spv-shaders.sh`"
            ));
        }
    }
}

fn gi_section(src: &str, name: &str) -> String {
    let mut parts = src.split("// ---- ");
    let header = parts.next().unwrap_or_default();
    let body = parts.find(|p| p.starts_with(name)).unwrap_or_default();
    format!("{header}\n// ---- {body}")
}

fn glass_section(src: &str, name: &str) -> String {
    let (main, pyr) = src.split_once("// ---- pyramid ----").unwrap_or((src, ""));
    if name == "pyramid" { pyr.to_owned() } else { main.to_owned() }
}

fn build_dual_wgsl(root: &Path, uber: &precompiled_check::UberShaders, on_path: &mut dyn FnMut(&str)) -> String {
    let variant_rs = read_lf_rel(root, "src/variant.rs", on_path);
    let dual_entry = precompiled_check::extract_const(&variant_rs, "DUAL_ENTRY");
    let dual_body = uber
        .windfoil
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
    format!("enable dual_source_blending;\n{dual_body}\n{dual_entry}")
}

fn check_spv_keys(
    label: &str,
    table_keys: &BTreeSet<String>,
    expected: &[(&str, String)],
    report: &mut precompiled_check::StaleReport,
) {
    let stale: Vec<&str> = expected
        .iter()
        .filter_map(|(name, key)| (!table_keys.contains(key)).then_some(*name))
        .collect();
    if !stale.is_empty() {
        report.messages.push(format!(
            "The precompiled Vulkan {label} SPIR-V table is stale for {stale:?}: run `scripts/precompile-spv-shaders.sh`"
        ));
    }
}

fn check_spv(
    root: &Path,
    wgsl: &precompiled_check::ShaderTexts,
    uber: &precompiled_check::UberShaders,
    dual_wgsl: &str,
    pinned_off: &str,
    report: &mut precompiled_check::StaleReport,
    on_path: &mut dyn FnMut(&str),
) {
    let short = |src: &str| precompiled_check::blake3_hex(src.as_bytes())[..32].to_owned();
    let pin = |base: &str, kind: u32| {
        base.replacen(pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1)
    };

    if root.join("../rune-gpu").is_dir() {
        let table_src = read_lf_rel(root, "../rune-gpu/src/spv_table.rs", on_path);
        verify_spv_archive(root, "../rune-gpu/src/shaders/builtin_flat_vulkan.spv", &table_src, "FLAT_ARCHIVE_BLAKE3", report, on_path);
        verify_spv_archive(root, "../rune-gpu/src/shaders/uber_vulkan.spv", &table_src, "UBER_ARCHIVE_BLAKE3", report, on_path);
        verify_spv_archive(root, "../rune-gpu/src/shaders/effects_vulkan.spv", &table_src, "EFFECTS_ARCHIVE_BLAKE3", report, on_path);

        let flat_keys = parse_spv_table_keys(&table_src, "const FLAT_ENTRIES:");
        let uber_keys = parse_spv_table_keys(&table_src, "const UBER_ENTRIES:");
        let effects_keys = parse_spv_table_keys(&table_src, "const EFFECTS_ENTRIES:");

        let damaged_rs = read_lf_rel(root, "src/damaged.rs", on_path);
        let pass_blit_rs = read_lf_rel(root, "src/pass/blit.rs", on_path);
        let retained_blit_rs = read_lf_rel(root, "src/damaged/retained/blit.rs", on_path);
        let csd_rs = read_lf_rel(root, "src/csd_corners.rs", on_path);
        let csd_wgsl = csd_rs
            .split_once("Some(\"rounded corners\"),\n                            r#\"")
            .and_then(|(_, rest)| rest.split_once("\"#"))
            .map_or("", |(body, _)| body);

        let expected_flat = [
            ("glyph_compact_unfaded", short(&wgsl.glyph_compact_unfaded)),
            ("rect_fast", short(&wgsl.rect_fast)),
        ];
        check_spv_keys("flat", &flat_keys, &expected_flat, report);

        let expected_uber = [
            ("uber (classic)", uber.classic_hash[..32].to_owned()),
            ("uber (windfoil)", uber.windfoil_hash[..32].to_owned()),
            ("uber (dual)", short(dual_wgsl)),
            ("glyph_compact", short(&format!("{}\n{}", wgsl.clip, wgsl.glyph_compact))),
            ("glyph_compact_lcd", short(&format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_compact_lcd))),
            ("glyph_compact_lcd_unfaded", short(&format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded))),
            ("glyph_lcd_atlas", short(&format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_lcd_atlas))),
            ("image_fast", short(&wgsl.image_fast)),
            ("rect_opaque", short(&wgsl.rect_opaque)),
            ("pinned_classic (k0)", short(&pin(&uber.classic, 0))),
            ("pinned_classic (k1)", short(&pin(&uber.classic, 1))),
            ("pinned_windfoil (k2)", short(&pin(&uber.windfoil, 2))),
            ("pinned_classic (k2)", short(&pin(&uber.classic, 2))),
            ("pinned_classic (k7)", short(&pin(&uber.classic, 7))),
            ("pinned_classic (k8)", short(&pin(&uber.classic, 8))),
            ("damage_blit", short(precompiled_check::extract_const(&damaged_rs, "BLIT_WGSL"))),
            ("backdrop_blit", short(precompiled_check::extract_const(&pass_blit_rs, "BACKDROP_BLIT_WGSL"))),
            ("damage_clear", short(precompiled_check::extract_const(&retained_blit_rs, "CLEAR_WGSL"))),
            ("csd_corners", short(csd_wgsl)),
            ("surface_alpha", short(&wgsl.surface_alpha)),
        ];
        check_spv_keys("uber", &uber_keys, &expected_uber, report);

        let filter_rs = read_lf_rel(root, "src/backdrop_blur/filter.rs", on_path);
        let affine_rs = read_lf_rel(root, "src/layers/affine.rs", on_path);
        let mask_rs = read_lf_rel(root, "src/layers/mask.rs", on_path);
        let sfb_rs = read_lf_rel(root, "src/layers/scroll_fade_blur/wgsl.rs", on_path);
        let ds_rs = read_lf_rel(root, "src/layers/drop_shadow/wgsl.rs", on_path);
        let cutout_rs = read_lf_rel(root, "src/layers/cutout/wgsl.rs", on_path);
        let mb_rs = read_lf_rel(root, "src/layers/motion_blur/wgsl.rs", on_path);
        let mipmap_rs = read_lf_rel(root, "../rune-gpu/src/mipmap.rs", on_path);
        let sfb_gauss = precompiled_check::extract_const(&sfb_rs, "PROGRESSIVE_GAUSSIAN_WGSL");
        let lb_short = short(&wgsl.layer_blur);

        let mut expected_effects = vec![
            ("backdrop_blur", short(&wgsl.backdrop_blur)),
            ("backdrop_composite", short(&format!("{}\n{}", wgsl.clip, wgsl.backdrop_composite))),
            ("backdrop_blur_filter", short(&format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&filter_rs, "FILTER_COMPOSITE_WGSL")))),
            ("layer_blur", lb_short.clone()),
            ("layer_blur (0,0)", format!("{lb_short}|ADDITIVE=0,MODE=0")),
            ("layer_blur (0,1)", format!("{lb_short}|ADDITIVE=1,MODE=0")),
            ("layer_blur (2,0)", format!("{lb_short}|ADDITIVE=0,MODE=2")),
            ("layer_blur (2,1)", format!("{lb_short}|ADDITIVE=1,MODE=2")),
            ("layer_blur (3,0)", format!("{lb_short}|ADDITIVE=0,MODE=3")),
            ("blur_atlas", short(&wgsl.blur_atlas)),
            ("blur_atlas_composite", short(&format!("{}\n{}", wgsl.clip, wgsl.blur_atlas_composite))),
            ("drop_shadow_blur", short(precompiled_check::extract_const(&ds_rs, "ALPHA_BLUR_WGSL"))),
            ("drop_shadow_composite", short(&format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&ds_rs, "COMPOSITE_WGSL")))),
            ("scroll_fade_blur_pass1", short(&format!("{}\n{sfb_gauss}", precompiled_check::extract_const(&sfb_rs, "BLUR_PASS_BODY_WGSL")))),
            ("scroll_fade_blur_composite", short(&format!("{}\n{}\n{sfb_gauss}", wgsl.clip, precompiled_check::extract_const(&sfb_rs, "COMPOSITE_BODY_WGSL")))),
            ("mask", short(&format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&mask_rs, "WGSL")))),
            ("affine", short(&format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&affine_rs, "WGSL")))),
            ("cutout", short(&format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&cutout_rs, "WGSL")))),
            ("motion_blur", short(&format!("{}\n{}", wgsl.clip, precompiled_check::extract_const(&mb_rs, "WGSL")))),
            ("rune-gpu/mipmap", short(precompiled_check::extract_const(&mipmap_rs, "DOWNSAMPLE_WGSL"))),
        ];
        if root.join("../rune/src/tooling/headless/hdr_encode.rs").is_file() {
            let hdr_rs = read_lf_rel(root, "../rune/src/tooling/headless/hdr_encode.rs", on_path);
            let vd_rs = read_lf_rel(root, "../rune/src/tooling/virtual_desktop/composite.rs", on_path);
            expected_effects.push(("rune/hdr_encode", short(precompiled_check::extract_const(&hdr_rs, "WGSL"))));
            expected_effects.push(("rune/virtual_desktop_composite", short(precompiled_check::extract_const(&vd_rs, "SHADER"))));
        }
        check_spv_keys("effects", &effects_keys, &expected_effects, report);
    }

    if root.join("../rune-fx").is_dir() {
        let fx_table = read_lf_rel(root, "../rune-fx/src/spv_table.rs", on_path);
        verify_spv_archive(root, "../rune-fx/src/shaders/fx_vulkan.spv", &fx_table, "ARCHIVE_BLAKE3", report, on_path);
        let fx_keys = parse_spv_table_keys(&fx_table, "const ENTRIES:");
        let fx_common = read_lf_rel(root, "../rune-fx/src/shaders/common.wgsl", on_path);
        let mut expected_fx = Vec::with_capacity(11);
        for name in ["glow", "pulse", "electric", "fire", "distort", "motion", "extras", "fill"] {
            let body = read_lf_rel(root, &format!("../rune-fx/src/shaders/{name}.wgsl"), on_path);
            expected_fx.push((name, short(&format!("{}\n{fx_common}\n{body}", wgsl.clip))));
        }
        for name in ["mip", "blur", "firesim"] {
            let body = read_lf_rel(root, &format!("../rune-fx/src/shaders/{name}.wgsl"), on_path);
            expected_fx.push((name, short(&body)));
        }
        check_spv_keys("rune-fx", &fx_keys, &expected_fx, report);
    }

    if root.join("../rune-light").is_dir() {
        let light_table = read_lf_rel(root, "../rune-light/src/spv_table.rs", on_path);
        verify_spv_archive(root, "../rune-light/src/shaders/light_vulkan.spv", &light_table, "ARCHIVE_BLAKE3", report, on_path);
        let light_keys = parse_spv_table_keys(&light_table, "const ENTRIES:");
        let light_common = read_lf_rel(root, "../rune-light/src/shaders/common.wgsl", on_path);
        let gi = read_lf_rel(root, "../rune-light/src/shaders/gi.wgsl", on_path);
        let glass = read_lf_rel(root, "../rune-light/src/shaders/glass.wgsl", on_path);
        let expected_light = [
            ("gbuffer", short(&format!("{light_common}\n{}", read_lf_rel(root, "../rune-light/src/shaders/gbuffer.wgsl", on_path)))),
            ("field", short(&format!("{light_common}\n{}", read_lf_rel(root, "../rune-light/src/shaders/field.wgsl", on_path)))),
            ("shadow", short(&format!("{light_common}\n{}", read_lf_rel(root, "../rune-light/src/shaders/shadow.wgsl", on_path)))),
            ("gi (scene)", short(&format!("{light_common}\n{}", gi_section(&gi, "scene")))),
            ("gi (cascades)", short(&format!("{light_common}\n{}", gi_section(&gi, "cascades")))),
            ("gi (fluence)", short(&format!("{light_common}\n{}", gi_section(&gi, "fluence")))),
            ("composite", short(&format!("{light_common}\n{}", read_lf_rel(root, "../rune-light/src/shaders/composite.wgsl", on_path)))),
            ("noop", short(&format!("{light_common}\n@compute @workgroup_size(1) fn noop() {{}}"))),
            ("glass (pyramid)", short(&glass_section(&glass, "pyramid"))),
            ("glass (glass)", short(&glass_section(&glass, "glass"))),
        ];
        check_spv_keys("rune-light", &light_keys, &expected_light, report);
    }

    if root.join("../rune-media").is_dir() {
        let media_table = read_lf_rel(root, "../rune-media/src/native_surface/spv_table.rs", on_path);
        verify_spv_archive(root, "../rune-media/shaders/vulkan/video_vulkan.spv", &media_table, "ARCHIVE_BLAKE3", report, on_path);
        let media_keys = parse_spv_table_keys(&media_table, "const ENTRIES:");
        let video = read_lf_rel(root, "../rune-media/src/native_surface/video.wgsl", on_path);
        let dmabuf_rs = read_lf_rel(root, "../rune-media/src/native_surface/dmabuf_format.rs", on_path);
        let dmabuf_alpha = extract_escaped_const(&dmabuf_rs, "pub(crate) const ALPHA_FILL_WGSL: &str = \"");
        let dmabuf_swap = extract_escaped_const(&dmabuf_rs, "pub(crate) const SWAP_RB_WGSL: &str = \"");
        let pass_single = read_lf_rel(root, "../rune-media/src/grade/pass_single.wgsl", on_path);
        let pass_lut = read_lf_rel(root, "../rune-media/src/grade/pass_lut.wgsl", on_path);
        let pass_dual = read_lf_rel(root, "../rune-media/src/grade/pass_dual.wgsl", on_path);
        let pass_ext = read_lf_rel(root, "../rune-media/src/grade/pass_external.wgsl", on_path);
        check_spv_keys(
            "rune-media",
            &media_keys,
            &[
                ("video.wgsl", short(&video)),
                ("dmabuf_alpha_fill", short(&dmabuf_alpha)),
                ("dmabuf_swap_rb", short(&dmabuf_swap)),
                ("grade/pass_single.wgsl", short(&pass_single)),
                ("grade/pass_lut.wgsl", short(&pass_lut)),
                ("grade/pass_dual.wgsl", short(&pass_dual)),
                ("grade/pass_external.wgsl", short(&pass_ext)),
            ],
            report,
        );
    }
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/dxbc_freshness.rs");
    println!("cargo::rerun-if-changed=src/precompiled_check.rs");
    println!("cargo::rerun-if-changed=src/wgsl_const.rs");
    println!("cargo::rerun-if-changed=src/wgsl_minify.rs");
    println!("cargo::rerun-if-env-changed=RUNE_REQUIRE_PRECOMPILED_SHADERS");
    println!("cargo::rustc-check-cfg=cfg(rune_require_precompiled_shaders)");
    println!("cargo::rustc-check-cfg=cfg(direct_metal)");
    println!("cargo::rustc-check-cfg=cfg(direct_dx12)");
    println!("cargo::rustc-check-cfg=cfg(direct_vulkan)");

    let mut rerun = |path: &str| {
        println!("cargo::rerun-if-changed={path}");
    };
    let root = Path::new(".");
    let wgsl = precompiled_check::ShaderTexts::load(root, &mut rerun);
    let uber = wgsl.assemble_uber();
    let pinned_off = precompiled_check::parse_pinned_kind_decl(&wgsl.shader);
    precompiled_check::validate_pinned_marker(&uber.classic, &uber.windfoil, &pinned_off);
    let dual_wgsl = build_dual_wgsl(root, &uber, &mut rerun);

    let target_os = std::env::var_os("CARGO_CFG_TARGET_OS")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_default();
    let target_vendor = std::env::var_os("CARGO_CFG_TARGET_VENDOR")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_default();
    let has_metal_backend = std::env::var_os("CARGO_FEATURE_METAL_BACKEND").is_some();
        let _has_direct_metal = std::env::var_os("CARGO_FEATURE_DIRECT_METAL").is_some();
    let _has_direct_dx12 = std::env::var_os("CARGO_FEATURE_DIRECT_DX12").is_some();
    let _has_direct_vulkan = std::env::var_os("CARGO_FEATURE_DIRECT_VULKAN").is_some();

    if target_vendor == "apple" && has_metal_backend {
        println!("cargo::rustc-cfg=direct_metal");
    }
    if target_os == "windows" {
        println!("cargo::rustc-cfg=direct_dx12");
    }
    if target_os == "linux" || target_os == "android" {
        println!("cargo::rustc-cfg=direct_vulkan");
    }

    let require_val =
        std::env::var_os("RUNE_REQUIRE_PRECOMPILED_SHADERS").and_then(|v| v.into_string().ok());
    let require_precompiled = precompiled_check::env_flag_enabled(require_val.as_deref());
    if require_precompiled {
        println!("cargo::rustc-cfg=rune_require_precompiled_shaders");
    }

    let mut report = precompiled_check::StaleReport::default();
    let dxbc_decls = if precompiled_check::target_checks_dxbc(&target_os) {
        for (dir, archive, table, hash_const) in [
            ("../rune-gpu", "../rune-gpu/src/shaders/builtin_flat_dx12.dxbc", "../rune-gpu/src/builtin_dxbc/table.rs", "FLAT_ARCHIVE_BLAKE3"),
            ("../rune-gpu", "../rune-gpu/src/shaders/uber_dx12.dxbc", "../rune-gpu/src/builtin_dxbc/table.rs", "UBER_ARCHIVE_BLAKE3"),
            ("../rune-gpu", "../rune-gpu/src/shaders/effects_dx12.dxbc", "../rune-gpu/src/builtin_dxbc/table.rs", "EFFECTS_ARCHIVE_BLAKE3"),
            ("../rune-fx", "../rune-fx/src/shaders/fx_dx12.dxbc", "../rune-fx/src/dxbc_table.rs", "ARCHIVE_BLAKE3"),
            ("../rune-light", "../rune-light/src/shaders/light_dx12.dxbc", "../rune-light/src/dxbc_table.rs", "ARCHIVE_BLAKE3"),
            ("../rune-media", "../rune-media/shaders/dxbc/media_dx12.dxbc", "../rune-media/src/dxbc_table.rs", "ARCHIVE_BLAKE3"),
        ] {
            if root.join(dir).is_dir() {
                let table_src = read_lf_rel(root, table, &mut rerun);
                verify_dxbc_archive(root, archive, &table_src, hash_const, &mut report, &mut rerun);
            }
        }
        dxbc_freshness::check_all_dxbc_keys(root, &wgsl, &uber, &dual_wgsl, &pinned_off, &mut report, &mut rerun);
        precompiled_check::check_dxbc(root, &wgsl, &uber, &pinned_off, &[], &mut report, &mut rerun)
    } else {
        String::new()
    };
    let metallib_decls = if precompiled_check::target_checks_metallib(
        &target_os,
        has_metal_backend,
        false,
    ) {
        precompiled_check::check_metallib(
            root,
            &uber.classic_hash,
            &uber.windfoil_hash,
            has_metal_backend,
            false,
            &[],
            &mut report,
            &mut rerun,
        )
    } else {
        String::new()
    };
    if target_checks_spv(&target_os) {
        check_spv(root, &wgsl, &uber, &dual_wgsl, &pinned_off, &mut report, &mut rerun);
    }

    if !report.messages.is_empty() {
        if require_precompiled {
            let err = precompiled_check::format_require_error(&report.messages);
            eprintln!("{err}");
            panic!("{err}");
        }
        for msg in &report.messages {
            println!("cargo::warning={msg}");
        }
    }

    let is_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").as_deref()
        == Some(std::ffi::OsStr::new("wasm32"));
    let embed = |src: &str| {
        if is_wasm { wgsl_minify::minify(src) } else { src.to_owned() }
    };
    let clip_embed = embed(&wgsl.clip);
    let shader_embed = embed(&wgsl.shader);
    let outline_embed = embed(&wgsl.outline);
    let layer_blur_embed = embed(&wgsl.layer_blur);
    let blur_atlas_embed = embed(&wgsl.blur_atlas);
    let blur_atlas_composite_embed = embed(&wgsl.blur_atlas_composite);
    let backdrop_blur_embed = embed(&wgsl.backdrop_blur);
    let backdrop_composite_embed = embed(&wgsl.backdrop_composite);
    let surface_alpha_embed = embed(&wgsl.surface_alpha);
    let image_fast_embed = embed(&wgsl.image_fast);
    let glyph_compact_embed = embed(&wgsl.glyph_compact);
    let glyph_compact_unfaded_embed = embed(&wgsl.glyph_compact_unfaded);
    let rect_opaque_embed = embed(&wgsl.rect_opaque);
    let rect_fast_embed = embed(&wgsl.rect_fast);
    let glyph_compact_lcd_embed = embed(&wgsl.glyph_compact_lcd);
    let glyph_compact_lcd_unfaded_embed = embed(&wgsl.glyph_compact_lcd_unfaded);
    let glyph_lcd_atlas_embed = embed(&wgsl.glyph_lcd_atlas);

    let glyph_branch = if is_wasm {
        wgsl_minify::minify(precompiled_check::GLYPH_BRANCH)
    } else {
        precompiled_check::GLYPH_BRANCH.to_owned()
    };
    let outline_branch = if is_wasm {
        wgsl_minify::minify(precompiled_check::OUTLINE_BRANCH)
    } else {
        precompiled_check::OUTLINE_BRANCH.to_owned()
    };
    assert!(
        shader_embed.matches(&glyph_branch).count() == 1,
        "embedded shader.wgsl must hold Windfoil's anchor `{glyph_branch}` exactly once"
    );

    let Some(out_os) = std::env::var_os("OUT_DIR") else {
        panic!("cargo sets OUT_DIR");
    };
    let out = Path::new(&out_os).to_owned();
    let write = |name: &str, text: &str| {
        std::fs::write(out.join(name), text).unwrap_or_else(|e| panic!("{name}: {e}"))
    };
    write("clip.wgsl", &clip_embed);
    write("shader.wgsl", &shader_embed);
    write("outline.wgsl", &outline_embed);
    write("layer_blur.wgsl", &layer_blur_embed);
    write("blur_atlas.wgsl", &blur_atlas_embed);
    write("blur_atlas_composite.wgsl", &blur_atlas_composite_embed);
    write("backdrop_blur.wgsl", &backdrop_blur_embed);
    write("backdrop_composite.wgsl", &backdrop_composite_embed);
    write("surface_alpha.wgsl", &surface_alpha_embed);
    write("image_fast.wgsl", &image_fast_embed);
    write("glyph_compact.wgsl", &glyph_compact_embed);
    write("glyph_compact_unfaded.wgsl", &glyph_compact_unfaded_embed);
    write("rect_opaque.wgsl", &rect_opaque_embed);
    write("rect_fast.wgsl", &rect_fast_embed);
    write("glyph_compact_lcd.wgsl", &glyph_compact_lcd_embed);
    write("glyph_compact_lcd_unfaded.wgsl", &glyph_compact_lcd_unfaded_embed);
    write("glyph_lcd_atlas.wgsl", &glyph_lcd_atlas_embed);

    let classic_hash = &uber.classic_hash;
    let windfoil_hash = &uber.windfoil_hash;
    let b3 = |src: &str| format!("b3:{}", precompiled_check::blake3_hex(src.as_bytes()));
    let pin_b3 = |base: &str, kind: u32| {
        b3(&base.replacen(&pinned_off, &format!("const PINNED_KIND: f32 = {kind}.0;"), 1))
    };
    let classic_b3 = format!("b3:{classic_hash}");
    let windfoil_b3 = format!("b3:{windfoil_hash}");
    let dual_b3 = b3(&dual_wgsl);
    let windfoil_short = &windfoil_hash[..32];
    let dual_short = &dual_b3[3..35];
    let pin_c0_b3 = pin_b3(&uber.classic, 0);
    let pin_c1_b3 = pin_b3(&uber.classic, 1);
    let pin_c2_b3 = pin_b3(&uber.classic, 2);
    let pin_c7_b3 = pin_b3(&uber.classic, 7);
    let pin_c8_b3 = pin_b3(&uber.classic, 8);
    let pin_w0_b3 = pin_b3(&uber.windfoil, 0);
    let pin_w1_b3 = pin_b3(&uber.windfoil, 1);
    let pin_w2_b3 = pin_b3(&uber.windfoil, 2);
    let pin_w6_b3 = pin_b3(&uber.windfoil, 6);
    let pin_c0_short = &pin_c0_b3[3..35];
    let pin_c1_short = &pin_c1_b3[3..35];
    let pin_w2_short = &pin_w2_b3[3..35];
    let pin_w6_short = &pin_w6_b3[3..35];
    let pin_c2_short = &pin_c2_b3[3..35];
    let pin_c7_short = &pin_c7_b3[3..35];
    let pin_c8_short = &pin_c8_b3[3..35];
    let layer_blur_b3 = b3(&wgsl.layer_blur);
    let blur_atlas_b3 = b3(&wgsl.blur_atlas);
    let blur_atlas_composite_b3 = b3(&format!("{}\n{}", wgsl.clip, wgsl.blur_atlas_composite));
    let backdrop_blur_b3 = b3(&wgsl.backdrop_blur);
    let surface_alpha_b3 = b3(&wgsl.surface_alpha);
    let image_fast_b3 = b3(&wgsl.image_fast);
    let rect_opaque_b3 = b3(&wgsl.rect_opaque);
    let rect_fast_b3 = b3(&wgsl.rect_fast);
    let glyph_compact_b3 = b3(&format!("{}\n{}", wgsl.clip, wgsl.glyph_compact));
    let glyph_compact_unfaded_b3 = b3(&wgsl.glyph_compact_unfaded);
    let glyph_compact_lcd_b3 =
        b3(&format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_compact_lcd));
    let glyph_compact_lcd_unfaded_b3 =
        b3(&format!("enable dual_source_blending;\n{}", wgsl.glyph_compact_lcd_unfaded));
    let glyph_lcd_atlas_b3 =
        b3(&format!("enable dual_source_blending;\n{}\n{}", wgsl.clip, wgsl.glyph_lcd_atlas));

    // WGSL-compiler-free direct native builds (Apple `direct_metal`, Windows `direct_dx12`, and
    // Linux/Android `direct_vulkan` without runtime WGSL compilation) resolve built-in shaders
    // strictly from precompiled `.metallib`/`.dxbc`/`.spv` archives keyed by BLAKE3, so omit raw
    // WGSL text and emit `"b3:<64-hex>"` sentinels instead.
    const LEAN_NATIVE_CFG: &str = r#"all(any(all(target_vendor = "apple", direct_metal, feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", direct_dx12, not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), direct_vulkan, not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))"#;

    write(
        "uber_wgsl.rs",
        &format!(
            "/// Shared clip helpers (`clip.wgsl`), embedded once.\n\
         pub(crate) const CLIP: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/clip.wgsl\"));\n\
         /// Backdrop composite shader body (`backdrop_composite.wgsl`), embedded once.\n\
         pub(crate) const BACKDROP_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_composite.wgsl\"));\n\
         /// Uber shader body (`shader.wgsl`), embedded once when runtime WGSL compilation is enabled.\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const SHADER: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/shader.wgsl\"));\n\
         /// Windfoil outline glyph shader (`outline.wgsl`), embedded once when runtime WGSL compilation is enabled.\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const OUTLINE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/outline.wgsl\"));\n\
         /// Layer blur shader (`layer_blur.wgsl`), embedded once (or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const LAYER_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/layer_blur.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const LAYER_BLUR: &str = \"{layer_blur_b3}\";\n\
         /// Batched blur atlas pass shader (`blur_atlas.wgsl`), embedded once (or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const BLUR_ATLAS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/blur_atlas.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const BLUR_ATLAS: &str = \"{blur_atlas_b3}\";\n\
         /// Batched blur atlas composite shader (`blur_atlas_composite.wgsl`, or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/blur_atlas_composite.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const BLUR_ATLAS_COMPOSITE: &str = \"{blur_atlas_composite_b3}\";\n\
         /// Backdrop blur shader (`backdrop_blur.wgsl`), embedded once (or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const BACKDROP_BLUR: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/backdrop_blur.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const BACKDROP_BLUR: &str = \"{backdrop_blur_b3}\";\n\
         /// Surface alpha shader (`surface_alpha.wgsl`), embedded once (or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const SURFACE_ALPHA: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/surface_alpha.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const SURFACE_ALPHA: &str = \"{surface_alpha_b3}\";\n\
         /// Specialized fast-path `Kind::Image` shader (`image_fast.wgsl`), embedded on pinned-pipeline and test targets (or sentinel on lean native).\n\
         #[cfg(all(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"), not({LEAN_NATIVE_CFG})))]\n\
         pub(crate) const IMAGE_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/image_fast.wgsl\"));\n\
         #[cfg(all(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\"), {LEAN_NATIVE_CFG}))]\n\
         pub(crate) const IMAGE_FAST: &str = \"{image_fast_b3}\";\n\
         /// Specialized 24 B compact gray-glyph shader (`glyph_compact.wgsl`, or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT: &str = \"{glyph_compact_b3}\";\n\
         /// Standalone SIMD32 unfaded 24 B compact gray-glyph shader (`glyph_compact_unfaded.wgsl`).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_unfaded.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT_UNFADED: &str = \"{glyph_compact_unfaded_b3}\";\n\
         /// Write-only flat opaque `Kind::Rect` shader (`rect_opaque.wgsl`), embedded on pinned-pipeline and test targets (or sentinel on lean native).\n\
         #[cfg(all(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"), not({LEAN_NATIVE_CFG})))]\n\
         pub(crate) const RECT_OPAQUE: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/rect_opaque.wgsl\"));\n\
         #[cfg(all(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\"), {LEAN_NATIVE_CFG}))]\n\
         pub(crate) const RECT_OPAQUE: &str = \"{rect_opaque_b3}\";\n\
         /// Fast solid/circular-rounded `Kind::Rect` shader (`rect_fast.wgsl`), embedded on pinned-pipeline and test targets (or sentinel on lean native).\n\
         #[cfg(all(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\", test, feature = \"test-hooks\"), not({LEAN_NATIVE_CFG})))]\n\
         pub(crate) const RECT_FAST: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/rect_fast.wgsl\"));\n\
         #[cfg(all(any(target_os = \"windows\", target_os = \"android\", target_os = \"linux\"), {LEAN_NATIVE_CFG}))]\n\
         pub(crate) const RECT_FAST: &str = \"{rect_fast_b3}\";\n\
         /// Specialized 24 B compact LCD-glyph shader (`glyph_compact_lcd.wgsl`, or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT_LCD: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_lcd.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT_LCD: &str = \"{glyph_compact_lcd_b3}\";\n\
         /// Standalone SIMD32 unfaded 24 B compact LCD-glyph shader (`glyph_compact_lcd_unfaded.wgsl`, or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_compact_lcd_unfaded.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const GLYPH_COMPACT_LCD_UNFADED: &str = \"{glyph_compact_lcd_unfaded_b3}\";\n\
         /// Specialized outline-free dual-source LCD atlas shader (`glyph_lcd_atlas.wgsl`, or pre-hashed sentinel on lean native).\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const GLYPH_LCD_ATLAS: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/glyph_lcd_atlas.wgsl\"));\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const GLYPH_LCD_ATLAS: &str = \"{glyph_lcd_atlas_b3}\";\n\
         /// Anchor inside [`SHADER`] replaced by [`OUTLINE_BRANCH`] when assembling Windfoil.\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const GLYPH_BRANCH: &str = {glyph_branch:?};\n\
         #[cfg(not({LEAN_NATIVE_CFG}))]\n\
         pub(crate) const OUTLINE_BRANCH: &str = {outline_branch:?};\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const CLASSIC_B3: &str = \"{classic_b3}\";\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const WINDFOIL_B3: &str = \"{windfoil_b3}\";\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const DUAL_B3: &str = \"{dual_b3}\";\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const fn pinned_classic_b3(kind: u32) -> Option<&'static str> {{\n\
             match kind {{\n\
                 0 => Some(\"{pin_c0_b3}\"),\n\
                 1 => Some(\"{pin_c1_b3}\"),\n\
                 2 => Some(\"{pin_c2_b3}\"),\n\
                 7 => Some(\"{pin_c7_b3}\"),\n\
                 8 => Some(\"{pin_c8_b3}\"),\n\
                 _ => None,\n\
             }}\n\
         }}\n\
         #[cfg({LEAN_NATIVE_CFG})]\n\
         pub(crate) const fn pinned_windfoil_b3(kind: u32) -> Option<&'static str> {{\n\
             match kind {{\n\
                 0 => Some(\"{pin_w0_b3}\"),\n\
                 1 => Some(\"{pin_w1_b3}\"),\n\
                 2 => Some(\"{pin_w2_b3}\"),\n\
                 6 => Some(\"{pin_w6_b3}\"),\n\
                 _ => None,\n\
             }}\n\
         }}\n\
         /// BLAKE3 of raw Classic WGSL, which only macOS ships a library for.\n\
         #[doc(hidden)]\n\
         pub const CLASSIC_BLAKE3: &str = \"{classic_hash}\";\n\
         /// BLAKE3 of raw Windfoil WGSL, which Windows and macOS ship bytecode for.\n\
         #[doc(hidden)]\n\
         pub const WINDFOIL_BLAKE3: &str = \"{windfoil_hash}\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const UBER_DXBC_VS_KEY: &str = \"{windfoil_short}:vs\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const UBER_DXBC_FS_KEY: &str = \"{windfoil_short}:fs\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const UBER_DUAL_DXBC_VS_KEY: &str = \"{dual_short}:vs\";\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const UBER_DUAL_DXBC_FS_KEY: &str = \"{dual_short}:fs\";\n\
         /// `rune-gpu` `uber_dx12.dxbc` fragment stage keys in `variant::DXBC_PINNED` order.\n\
         /// `k0` and `k1` resolve to `pinned_classic` entries (identical DXBC bytecode under `PINNED_KIND`).\n\
         #[cfg(target_os = \"windows\")]\n\
         pub(crate) const PINNED_DXBC_FS_KEYS: [&str; 7] = [\n\
             \"{pin_c0_short}:fs\",\n\
             \"{pin_c1_short}:fs\",\n\
             \"{pin_w2_short}:fs\",\n\
             \"{pin_w6_short}:fs\",\n\
             \"{pin_c2_short}:fs\",\n\
             \"{pin_c7_short}:fs\",\n\
             \"{pin_c8_short}:fs\",\n\
         ];\n\
         {metallib_decls}{dxbc_decls}"
        ),
    );
}