//! Regression checks ensuring `rune-text`, `rune-text-fonts`, and `rune-text-raster` browser-only `wasm-bindgen` JS
//! snippets and `web-sys` dependencies stay gated behind the default-on `web-browser` feature.

use std::path::{Path, PathBuf};

fn collect_prod_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_prod_rs(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name != "tests.rs" && !name.ends_with("_tests.rs") {
                out.push(path);
            }
        }
    }
}

#[test]
fn web_browser_feature_gates_rune_text_and_rune_manifests() {
    let text_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune-text/Cargo.toml");
    let text_default = text_manifest
        .lines()
        .find(|l| l.trim_start().starts_with("default = ["))
        .expect("rune-text default feature line");
    assert!(
        text_default.contains(r#""web-browser""#),
        "feature `web-browser` must be enabled by default in rune-text: {text_default}"
    );
    assert!(
        text_manifest.lines().any(|l| {
            l.trim_start().starts_with(
                r#"web-browser = ["text-full", "icons", "rune-image/web-browser", "rune-text-fonts/web-browser", "rune-text-raster/web-browser", "rune-text-types/web-browser", "dep:wasm-bindgen"]"#,
            )
        }),
        "feature `web-browser` must gate optional browser deps in crates/rune-text/Cargo.toml"
    );

    let browser_section = text_manifest
        .split(r#"[target.'cfg(all(target_arch = "wasm32", target_os = "unknown"))'.dependencies]"#)
        .nth(1)
        .expect("wasm32-unknown-unknown dependencies section")
        .split("\n[")
        .next()
        .unwrap_or("");
    for dep in ["wasm-bindgen = {"] {
        let line = browser_section
            .lines()
            .find(|l| l.trim_start().starts_with(dep))
            .unwrap_or_else(|| panic!("missing wasm32 dependency `{dep}`"));
        assert!(
            line.contains("optional = true"),
            "wasm32 dependency `{dep}` must be optional: {line}"
        );
    }

    let fonts_manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-text-fonts/Cargo.toml");
    if fonts_manifest_path.is_file() {
        let fonts_manifest =
            std::fs::read_to_string(&fonts_manifest_path).expect("read crates/rune-text-fonts/Cargo.toml");
        let fonts_default = fonts_manifest
            .lines()
            .find(|l| l.trim_start().starts_with("default = ["))
            .expect("rune-text-fonts default feature line");
        assert!(
            fonts_default.contains(r#""web-browser""#),
            "feature `web-browser` must be enabled by default in rune-text-fonts: {fonts_default}"
        );
        assert!(
            fonts_manifest
                .lines()
                .any(|l| l.trim_start().starts_with(r#"web-browser = ["dep:wasm-bindgen"]"#)),
            "feature `web-browser` must gate optional wasm-bindgen in crates/rune-text-fonts/Cargo.toml"
        );
        let fonts_browser = fonts_manifest
            .split(r#"[target.'cfg(all(target_arch = "wasm32", target_os = "unknown"))'.dependencies]"#)
            .nth(1)
            .expect("rune-text-fonts wasm32-unknown-unknown dependencies section")
            .split("\n[")
            .next()
            .unwrap_or("");
        let wb_line = fonts_browser
            .lines()
            .find(|l| l.trim_start().starts_with("wasm-bindgen = {"))
            .expect("missing wasm32 dependency `wasm-bindgen = {` in rune-text-fonts");
        assert!(wb_line.contains("optional = true"), "wasm-bindgen must be optional: {wb_line}");
        assert!(
            !fonts_browser
                .lines()
                .any(|l| l.trim_start().starts_with("rune-brotli = {") && !l.contains("optional = true")),
            "wasm32 must not declare non-optional `rune-brotli` in rune-text-fonts"
        );
        assert!(
            fonts_manifest.lines().any(|l| l.trim_start() == r#"woff2 = ["dep:rune-brotli"]"#),
            "feature `woff2` must gate optional `rune-brotli` in crates/rune-text-fonts/Cargo.toml"
        );
        let brotli_lines: Vec<&str> = fonts_manifest
            .lines()
            .filter(|l| l.trim_start().starts_with("rune-brotli = {"))
            .collect();
        assert!(!brotli_lines.is_empty(), "missing optional `rune-brotli` in rune-text-fonts");
        assert!(
            brotli_lines.iter().all(|l| l.contains("optional = true")),
            "every `rune-brotli` dependency must be optional in rune-text-fonts: {brotli_lines:?}"
        );
    }

    let raster_manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-text-raster/Cargo.toml");
    if raster_manifest_path.is_file() {
        let raster_manifest =
            std::fs::read_to_string(&raster_manifest_path).expect("read crates/rune-text-raster/Cargo.toml");
        let raster_default = raster_manifest
            .lines()
            .find(|l| l.trim_start().starts_with("default = ["))
            .expect("rune-text-raster default feature line");
        assert!(
            raster_default.contains(r#""web-browser""#),
            "feature `web-browser` must be enabled by default in rune-text-raster: {raster_default}"
        );
        let raster_browser = raster_manifest
            .split(r#"[target.'cfg(all(target_arch = "wasm32", target_os = "unknown"))'.dependencies]"#)
            .nth(1)
            .expect("rune-text-raster wasm32-unknown-unknown dependencies section")
            .split("\n[")
            .next()
            .unwrap_or("");
        for dep in ["js-sys = {", "wasm-bindgen = {", "web-sys = {"] {
            let line = raster_browser
                .lines()
                .find(|l| l.trim_start().starts_with(dep))
                .unwrap_or_else(|| panic!("missing wasm32 dependency `{dep}` in rune-text-raster"));
            assert!(
                line.contains("optional = true"),
                "wasm32 dependency `{dep}` must be optional in rune-text-raster: {line}"
            );
        }
    }

    let rune_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune/Cargo.toml"))
            .expect("read crates/rune/Cargo.toml");
    let rune_default = rune_manifest
        .lines()
        .find(|l| l.trim_start().starts_with("default = ["))
        .expect("rune default feature line");
    assert!(
        rune_default.contains(r#""web-browser""#),
        "feature `web-browser` must be enabled by default in rune: {rune_default}"
    );
    assert!(
        rune_manifest
            .lines()
            .any(|l| l.trim_start().starts_with(r#"web-browser = ["text-full", "icons", "uber-shaders", "rune-image/web-browser", "rune-text/web-browser"]"#)),
        "feature `web-browser` must forward to text-full, icons, uber-shaders, rune-image, and rune-text in crates/rune/Cargo.toml"
    );
}

fn assert_crate_wasm_bindgen_gated(src_root: &Path, expected: &[&str], gates: &[(&str, &str)]) {
    let mut files = Vec::new();
    collect_prod_rs(src_root, &mut files);

    let mut module_sites = Vec::new();
    for path in files {
        let src = std::fs::read_to_string(&path).expect("read rs");
        assert!(
            !src.contains("inline_js"),
            "{} must not use wasm-bindgen inline_js",
            path.display()
        );
        if src.contains("wasm_bindgen(module =") {
            let rel = path.strip_prefix(src_root).unwrap().to_string_lossy().replace('\\', "/");
            module_sites.push(rel);
        }
    }
    module_sites.sort();
    assert_eq!(module_sites, expected);

    for (rel, decl) in gates {
        let src = std::fs::read_to_string(src_root.join(rel)).expect("read gating module");
        let lines: Vec<&str> = src.lines().collect();
        let idx = lines
            .iter()
            .position(|l| l.trim() == *decl)
            .unwrap_or_else(|| panic!("missing `{decl}` in {rel}"));
        let window_start = idx.saturating_sub(2);
        let guarded = lines[window_start..idx]
            .iter()
            .any(|l| l.contains(r#"feature = "web-browser""#));
        assert!(
            guarded,
            "{rel}:{} (`{decl}`) must be guarded by `feature = \"web-browser\"`",
            idx + 1
        );
    }
}

#[test]
fn all_wasm_bindgen_js_snippets_are_gated_by_web_browser() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert_crate_wasm_bindgen_gated(
        &src_root,
        &["segmenter/web.rs"],
        &[("segmenter.rs", "mod web;")],
    );
    let fonts_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-text-fonts/src");
    if fonts_src.is_dir() {
        assert_crate_wasm_bindgen_gated(
            &fonts_src,
            &["fonts/collate/web.rs", "fonts/platform_face.rs"],
            &[
                ("fonts/collate.rs", "mod web;"),
                ("fonts.rs", "pub mod platform_face;"),
            ],
        );
    }
    let raster_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune-text-raster/src");
    if raster_src.is_dir() {
        assert_crate_wasm_bindgen_gated(
            &raster_src,
            &["raster/coretext_match.rs"],
            &[("raster/coretext_match.rs", "mod web_platform {")],
        );
    }
}

#[cfg(feature = "text-full")]
#[test]
fn platform_scale_for_divides_out_window_scale_and_keeps_zoom() {
    let mut ts = crate::TextSystem::with_config(crate::FontConfig::new().system_fonts(false));
    // Standalone default: zoom 1.0 returns layout_scale unchanged.
    assert_eq!(ts.platform_scale_for(1.0), 1.0);
    assert_eq!(ts.platform_scale_for(2.0), 2.0);

    // Unzoomed 2x DPR: 12px @ 2x divides by 2.0; lent scale=1.0 measure stays 1.0 (not 2.0).
    let epoch0 = ts.text_epoch();
    ts.set_platform_scale(2.0, 1.0);
    assert_eq!(ts.platform_scale_for(2.0), 2.0);
    assert_eq!(ts.platform_scale_for(1.0), 1.0);
    assert_eq!(ts.text_epoch(), epoch0);

    // Zoomed 1x and 2x (#13958): device-px font size divided by platform_scale keeps zoom in CSS px.
    for ws in [1.0_f32, 2.0] {
        for (size, zoom, expected_css) in [(12.0_f32, 1.125_f32, 13.5_f32), (22.0, 0.875, 19.25)] {
            ts.set_platform_scale(ws, zoom);
            let layout_scale = ws * zoom;
            let ps = ts.platform_scale_for(layout_scale);
            assert_eq!(ps, ws, "ws={ws} zoom={zoom}");
            assert_eq!((size * layout_scale) / ps, expected_css, "ws={ws} zoom={zoom} size={size}");
        }
    }

    // Fractional window_scale * zoom returns exact window_scale without f32 round-trip drift.
    let (ws, zoom) = (1.5_f32, 1.1_f32);
    ts.set_platform_scale(ws, zoom);
    assert_eq!(ts.platform_scale_for(ws * zoom).to_bits(), ws.to_bits());

    // Lent scale=1.0 measurement and oversampled ink probes preserve the zoomed CSS optical size.
    ts.set_platform_scale(2.0, 1.125);
    let meas_ps = ts.platform_scale_for(1.0);
    assert!(((12.0 / meas_ps) - 13.5).abs() < 1e-4);
    let ink_ps = ts.platform_scale_for(4.0);
    assert!((((12.0 * 4.0) / ink_ps) - 13.5).abs() < 1e-4);

    // Invalid window_scale / zoom sanitize safely.
    for bad in [0.0_f32, -1.0, f32::NAN, f32::INFINITY] {
        ts.set_platform_scale(bad, bad);
        assert_eq!(ts.platform_scale_for(2.0), 2.0, "bad={bad:?}");
    }

    // Native targets never drop shaped caches when platform zoom changes.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
    assert_eq!(ts.text_epoch(), epoch0);
}
