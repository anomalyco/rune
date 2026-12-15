//! Differential parity tests comparing `rune-svg` (`super::native`) against `resvg` (`super::imp`)
//! across DoS/budget/error fixtures, representative OpenCode app/file/provider/tree icons,
//! static Mermaid SVG diagrams, and 512-deep stack safety.

use super::{native, svg_rgba, svg_rgba_cover};
#[cfg(all(feature = "svg-text", feature = "native-svg-text"))]
use super::{SvgRasterOptions, svg_rgba_with_options};
use crate::ImageLimits;

/// Mean absolute per-channel error (MAE) and 99th-percentile channel diff across two RGBA8 buffers.
fn image_diff_metrics(a: &[u8], b: &[u8]) -> (f64, u8, f64) {
    assert_eq!(a.len(), b.len(), "RGBA buffer lengths must match");
    if a.is_empty() {
        return (0.0, 0, 0.0);
    }
    let mut sum = 0u64;
    let mut diffs = Vec::with_capacity(a.len());
    let mut over_16 = 0usize;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let d = x.abs_diff(y);
        sum += u64::from(d);
        diffs.push(d);
        if d > 16 {
            over_16 += 1;
        }
    }
    diffs.sort_unstable();
    let mae = sum as f64 / a.len() as f64;
    let p99 = diffs[(diffs.len() * 99) / 100];
    let pct_over_16 = (over_16 as f64 * 100.0) / a.len() as f64;
    (mae, p99, pct_over_16)
}

fn assert_visual_parity(label: &str, svg: &[u8], px: u32, max_mae: f64) {
    let (rw, rh, r_rgba) = svg_rgba(svg, px).unwrap_or_else(|e| panic!("{label} resvg failed: {e}"));
    let (nw, nh, n_rgba) =
        native::svg_rgba(svg, px).unwrap_or_else(|e| panic!("{label} rune-svg failed: {e}"));
    assert_eq!((nw, nh), (rw, rh), "{label}: output dimensions differ");
    let (mae, p99, pct_over_16) = image_diff_metrics(&n_rgba, &r_rgba);
    eprintln!("[diff-parity] {label}: {nw}x{nh} MAE={mae:.3} p99={p99} >16={pct_over_16:.2}%");
    assert!(
        mae <= max_mae,
        "{label}: MAE {mae:.2} > {max_mae:.2} (p99={p99}, >16={pct_over_16:.2}%)"
    );
}

fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn b64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (if c.len() > 1 { u32::from(c[1]) << 8 } else { 0 })
            | (if c.len() > 2 { u32::from(c[2]) } else { 0 });
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn fake_png_header(w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

#[test]
fn diff_parity_dos_and_budget_error_fixtures() {
    // 1. Exponential <use> fan-out bomb -> both Err.
    let mut exp_use = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><rect id="u0" width="1" height="1"/>"##,
    );
    for lvl in 1..=10 {
        exp_use.push_str(&format!(r##"<g id="u{lvl}">"##));
        for _ in 0..10 {
            exp_use.push_str(&format!(r##"<use href="#u{}"/>"##, lvl - 1));
        }
        exp_use.push_str("</g>");
    }
    exp_use.push_str(r##"</defs><use href="#u10"/></svg>"##);
    assert!(svg_rgba(exp_use.as_bytes(), 8).is_err());
    assert!(native::svg_rgba(exp_use.as_bytes(), 8).is_err());

    // 2. 3-node reference cycle -> neither overflows stack or hangs; rune-svg breaks cycle cleanly.
    let cycle = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <g id="a"><use href="#b"/></g>
            <g id="b"><use href="#c"/></g>
            <g id="c"><use href="#a"/></g>
        </defs>
        <use href="#a"/>
        <rect width="16" height="16" fill="#00ff00"/>
    </svg>"##;
    svg_rgba(cycle, 16).ok();
    let (_, _, n_cycle) = native::svg_rgba(cycle, 16).expect("rune-svg breaks 3-node <use> cycle cleanly");
    assert_eq!(pixel_at(&n_cycle, 16, 8, 8), [0, 255, 0, 255]);

    // 3. Oversized pattern tile -> both Err.
    let huge_pat = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs><pattern id="p" patternUnits="userSpaceOnUse" width="20000" height="20000">
            <rect width="10" height="10" fill="#f00"/>
        </pattern></defs>
        <rect width="16" height="16" fill="url(#p)"/>
    </svg>"##;
    assert!(svg_rgba(huge_pat, 16).is_err());
    assert!(native::svg_rgba(huge_pat, 16).is_err());

    // 4. Oversized embedded PNG header -> both Err (enforced via header check).
    let huge_png = fake_png_header(20_000, 20_000);
    let huge_img_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
            <image width="16" height="16" href="data:image/png;base64,{}"/>
        </svg>"#,
        b64(&huge_png)
    );
    assert!(svg_rgba(huge_img_svg.as_bytes(), 16).is_err());
    assert!(native::svg_rgba(huge_img_svg.as_bytes(), 16).is_err());

    // 5. External URLs & text/plain SVG fall-through -> both Ok with all-zero transparent pixels.
    let tiny = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#ff0000"/></svg>"##;
    let ext_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image width="8" height="8" href="file:///etc/passwd"/>
            <image width="8" height="8" href="https://host.example.ts.net/x.png"/>
            <image width="8" height="8" href="data:text/plain;base64,{}"/>
        </svg>"#,
        b64(tiny)
    );
    let (_, _, r_ext) = svg_rgba(ext_svg.as_bytes(), 8).unwrap();
    let (_, _, n_ext) = native::svg_rgba(ext_svg.as_bytes(), 8).unwrap();
    assert!(r_ext.iter().all(|&v| v == 0));
    assert!(n_ext.iter().all(|&v| v == 0));

    // 6. Extreme i32 layer bounds -> parity on Ok/Err!
    for transform in [
        "translate(-3000000000,0)",
        "translate(0,-3000000000)",
        "translate(3000000000,3000000000)",
    ] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <g opacity="0.5" transform="{transform}"><rect width="4096" height="4096" fill="#f00"/></g>
                <rect width="8" height="8" fill="#0f0"/>
            </svg>"##
        );
        assert_eq!(
            svg_rgba(svg.as_bytes(), 8).is_err(),
            native::svg_rgba(svg.as_bytes(), 8).is_err(),
            "extreme opacity layer parity for {transform}"
        );

        let filtered = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <filter id="f"><feGaussianBlur stdDeviation="1"/></filter>
                <g filter="url(#f)" transform="{transform}"><rect width="4096" height="4096" fill="#f00"/></g>
                <rect width="8" height="8" fill="#0f0"/>
            </svg>"##
        );
        assert_eq!(
            svg_rgba(filtered.as_bytes(), 8).is_err(),
            native::svg_rgba(filtered.as_bytes(), 8).is_err(),
            "extreme filtered layer parity for {transform}"
        );
    }

    // 7. Entity name > 256 bytes and DTD parameter entity bomb -> both Err.
    let long = "e".repeat(300);
    let bomb = format!(
        r#"<!DOCTYPE svg [<!ENTITY {long} "{}">]><svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">&{long};</svg>"#,
        "x".repeat(4096)
    );
    assert!(svg_rgba(bomb.as_bytes(), 8).is_err());
    assert!(native::svg_rgba(bomb.as_bytes(), 8).is_err());

    // 8. Acyclic <mask> DAG fan-out -> both Err.
    let mut mask_dag = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><mask id="m0"><rect width="8" height="8" fill="#fff"/></mask>"##,
    );
    for lvl in 1..=14 {
        mask_dag.push_str(&format!(
            r##"<mask id="m{lvl}"><rect width="8" height="8" fill="#fff" mask="url(#m{})"/><rect width="8" height="8" fill="#fff" mask="url(#m{})"/></mask>"##,
            lvl - 1,
            lvl - 1
        ));
    }
    mask_dag.push_str(r##"</defs><rect width="8" height="8" fill="#f00" mask="url(#m14)"/></svg>"##);
    assert!(svg_rgba(mask_dag.as_bytes(), 8).is_err());
    assert!(native::svg_rgba(mask_dag.as_bytes(), 8).is_err());

    // 9. Strict ImageLimits pixel budget -> both Err.
    let tight = ImageLimits::new().with_max_side(16);
    assert!(super::svg_preflight_dimensions(tiny, tight).is_ok());
    assert!(native::svg_preflight_dimensions(tiny, tight).is_ok());
    let too_tight = ImageLimits::new().with_max_side(8);
    assert!(super::svg_preflight_dimensions(tiny, too_tight).is_err());
    assert!(native::svg_preflight_dimensions(tiny, too_tight).is_err());
}

#[test]
fn diff_parity_opencode_app_file_provider_and_tree_icons() {
    // 1. app-vscode style: `style="mask-type:alpha"` + linear gradient + filter drop-shadow + mix-blend-mode.
    let app_vscode = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
        <defs>
            <mask id="vscode-mask" style="mask-type:alpha" maskUnits="userSpaceOnUse" x="2" y="2" width="28" height="28">
                <path d="M23.5 2.4L30 5.6v20.8l-6.5 3.2L11 18.2 5.4 22.5 2 20.8V11.2L5.4 9.5 11 13.8 23.5 2.4z" fill="#000"/>
            </mask>
            <linearGradient id="vsg" x1="16" y1="2" x2="16" y2="30" gradientUnits="userSpaceOnUse">
                <stop offset="0%" stop-color="#32b5f1"/>
                <stop offset="100%" stop-color="#0065a9"/>
            </linearGradient>
        </defs>
        <g mask="url(#vscode-mask)">
            <rect x="2" y="2" width="28" height="28" fill="url(#vsg)"/>
            <path d="M23.5 2.4L30 5.6v20.8l-6.5 3.2V2.4z" fill="#1f9cf0" opacity="0.85"/>
            <path d="M2 11.2L23.5 29.6V22L5.4 9.5 2 11.2z" fill="#007acc" style="mix-blend-mode:multiply"/>
        </g>
    </svg>"##;
    assert_visual_parity("app-vscode-mask-alpha-blend", app_vscode, 64, 5.0);

    // 2. app-antigravity style: `mask-type="alpha"` + elliptical radialGradient with gradientTransform.
    let app_antigravity = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
        <defs>
            <mask id="agm" mask-type="alpha" maskUnits="userSpaceOnUse" x="0" y="0" width="32" height="32">
                <rect x="3" y="3" width="26" height="26" rx="6" fill="#111"/>
            </mask>
            <radialGradient id="agr" cx="0" cy="0" r="1" gradientUnits="userSpaceOnUse"
                gradientTransform="translate(10 10) rotate(35) scale(24 14)">
                <stop offset="0%" stop-color="#60a5fa"/>
                <stop offset="55%" stop-color="#6366f1"/>
                <stop offset="100%" stop-color="#1e1b4b"/>
            </radialGradient>
        </defs>
        <g mask="url(#agm)">
            <rect width="32" height="32" fill="url(#agr)"/>
            <path d="M9 22L16 8l7 14h-4l-3-6.5L13 22H9z" fill="#ffffff"/>
        </g>
    </svg>"##;
    assert_visual_parity("app-antigravity-elliptical-radial", app_antigravity, 64, 5.0);

    // 3. app-android-studio style: `mask-type:alpha` + Display-P3 gradient + nested SVG mark + filter.
    let inner_mark = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <path d="M8 2L13 13H10.5L8 7.5L5.5 13H3L8 2Z" fill="#ffffff"/>
    </svg>"##;
    let app_android_studio = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
            <defs>
                <mask id="asm" style="mask-type:alpha" maskUnits="userSpaceOnUse" x="2" y="2" width="28" height="28">
                    <circle cx="16" cy="16" r="14" fill="#222"/>
                </mask>
                <linearGradient id="asg" x1="0" y1="0" x2="1" y2="1">
                    <stop offset="0%" stop-color="color(display-p3 0.15 0.72 0.38 / 1)"/>
                    <stop offset="100%" stop-color="color(display-p3 0.08 0.35 0.65 / 1)"/>
                </linearGradient>
                <filter id="glow"><feGaussianBlur stdDeviation="0.6"/></filter>
            </defs>
            <g mask="url(#asm)">
                <rect width="32" height="32" fill="url(#asg)"/>
                <circle cx="16" cy="16" r="9" fill="#ffffff" opacity="0.2" filter="url(#glow)"/>
                <image x="6" y="6" width="20" height="20" href="data:image/svg+xml;base64,{}"/>
            </g>
        </svg>"##,
        b64(inner_mark)
    );
    assert_visual_parity("app-android-studio-p3-subsvg-filter", app_android_studio.as_bytes(), 64, 6.0);

    // 4. File-type & provider icon: `<style>` classes, arcs, `<use>` style cascade, `paint-order`, `crispEdges`.
    let file_provider = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
        <style>
            .bg { fill: #1e293b; }
            .accent { stroke: #38bdf8; stroke-width: 1.75; fill: none; stroke-linecap: round; stroke-linejoin: round; }
            #badge { fill: #f59e0b; }
        </style>
        <defs>
            <circle id="dot" cx="0" cy="0" r="2.2"/>
        </defs>
        <rect class="bg" x="2" y="2" width="20" height="20" rx="4"/>
        <path class="accent" d="M7 15 A5 5 0 0 1 17 15 M7 9 L12 13 L17 9"/>
        <use href="#dot" x="7" y="18" fill="#22c55e"/>
        <rect id="badge" x="15" y="15" width="4" height="4" shape-rendering="crispEdges"/>
    </svg>"##;
    assert_visual_parity("file-provider-css-arcs-use-crisp", file_provider, 48, 4.0);

    // 5. Cover-fit parity (`svg_rgba_cover`).
    let rect_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16">
        <linearGradient id="g"><stop offset="0%" stop-color="#ff3366"/><stop offset="100%" stop-color="#3366ff"/></linearGradient>
        <rect width="32" height="16" fill="url(#g)"/>
    </svg>"##;
    let r_cov = svg_rgba_cover(rect_svg, 32).unwrap();
    let n_cov = native::svg_rgba_cover(rect_svg, 32).unwrap();
    let (mae, p99, pct) = image_diff_metrics(&n_cov, &r_cov);
    eprintln!("[diff-parity] svg_rgba_cover: 32x32 MAE={mae:.3} p99={p99} >16={pct:.2}%");
    assert!(mae <= 3.0, "svg_rgba_cover MAE {mae:.2} > 3.0");

    // 6. ClipPath + Pattern + Marker (`auto-start-reverse`) + Dash + Paint-Order + `<use>` cascade.
    let rich_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <defs>
            <clipPath id="clip-round"><rect x="4" y="4" width="56" height="56" rx="10"/></clipPath>
            <pattern id="checker" width="8" height="8" patternUnits="userSpaceOnUse">
                <rect width="8" height="8" fill="#1e293b"/>
                <rect width="4" height="4" fill="#334155"/>
                <rect x="4" y="4" width="4" height="4" fill="#334155"/>
            </pattern>
            <marker id="arrow" viewBox="0 0 10 10" refX="5" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">
                <path d="M 0 0 L 10 5 L 0 10 z" fill="#f97316"/>
            </marker>
            <g id="u-shape">
                <circle cx="0" cy="0" r="6"/>
                <circle cx="0" cy="0" r="2.5" fill="#ffffff"/>
            </g>
        </defs>
        <g clip-path="url(#clip-round)">
            <rect width="64" height="64" fill="url(#checker)"/>
            <path d="M14 20 L50 20" stroke="#f97316" stroke-width="2" stroke-dasharray="6 3"
                marker-start="url(#arrow)" marker-end="url(#arrow)"/>
            <rect x="12" y="34" width="18" height="16" rx="3" fill="#22c55e" stroke="#0f172a"
                stroke-width="4" paint-order="stroke fill"/>
            <use href="#u-shape" x="46" y="42" fill="#38bdf8"/>
        </g>
    </svg>"##;
    assert_visual_parity("clip-pattern-marker-dash-paintorder-use", rich_svg, 64, 6.0);
}

#[test]
fn diff_parity_512_deep_nested_groups_on_512kib_stack() {
    std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut svg = String::from(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">"##,
            );
            for _ in 0..512 {
                svg.push_str("<g>");
            }
            svg.push_str(r##"<rect width="16" height="16" fill="#2288ff"/>"##);
            for _ in 0..512 {
                svg.push_str("</g>");
            }
            svg.push_str("</svg>");
            let (w, h, rgba) = native::svg_rgba(svg.as_bytes(), 16)
                .expect("native rune-svg must render 512-deep nested <g> on 512 KiB stack");
            assert_eq!((w, h), (16, 16));
            assert_eq!(pixel_at(&rgba, 16, 8, 8), [34, 136, 255, 255]);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(all(feature = "svg-text", feature = "native-svg-text"))]
#[test]
fn diff_parity_mermaid_static_svg_and_isolated_text() {
    let font_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rune-text/assets/Inter-Regular.ttf"
    );
    let Ok(inter_bytes) = std::fs::read(font_path) else {
        return;
    };

    // Representative static SVG matching `rune-mermaid::render_svg` output (framed card,
    // translated/scaled group, filled node rects, stroked edges with round joins, `<text>`/`<tspan>`).
    let mermaid_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="220" height="110" viewBox="0 0 220 110">
  <rect x="0.25" y="0.25" width="219.5" height="109.5" rx="6" ry="6" fill="#18181b" stroke="#3f3f46" stroke-width="0.5"/>
  <text x="110" y="22" font-family="Inter, sans-serif" font-size="13" text-anchor="middle" fill="#f4f4f5"><tspan>Auth Flow</tspan></text>
  <g transform="translate(16 36)">
    <path d="M0 10 L72 10 L72 48 L0 48 Z" fill="#27272a"/>
    <path d="M0 10 L72 10 L72 48 L0 48 Z" fill="none" stroke="#60a5fa" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="M72 29 L116 29" fill="none" stroke="#a1a1aa" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="M110 24 L118 29 L110 34 Z" fill="#a1a1aa"/>
    <path d="M118 10 L188 10 L188 48 L118 48 Z" fill="#27272a"/>
    <path d="M118 10 L188 10 L188 48 L118 48 Z" fill="none" stroke="#34d399" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
    <text x="36" y="33" font-family="Inter, sans-serif" font-size="12" text-anchor="middle" fill="#e4e4e7">Start</text>
    <text x="153" y="33" font-family="Inter, sans-serif" font-size="12" text-anchor="middle" fill="#e4e4e7">Done</text>
  </g>
</svg>"##;

    let opts = SvgRasterOptions::new(220)
        .font_bytes(inter_bytes)
        .fallback_family("Inter");
    let (rw, rh, r_rgba) = svg_rgba_with_options(mermaid_svg, &opts).unwrap();
    let (nw, nh, n_rgba) = native::svg_rgba_with_options(mermaid_svg, &opts).unwrap();
    assert_eq!((nw, nh), (rw, rh));
    let (mae, p99, pct) = image_diff_metrics(&n_rgba, &r_rgba);
    eprintln!("[diff-parity] mermaid-static-svg: {nw}x{nh} MAE={mae:.3} p99={p99} >16={pct:.2}%");
    assert!(
        mae <= 6.0,
        "mermaid static SVG MAE {mae:.2} > 6.0 (p99={p99})"
    );

    // Host font isolation: without font bytes, neither backend leaks host OS fonts.
    let text_only = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32">
        <text x="4" y="24" font-family="Arial, sans-serif" font-size="20" fill="#ff0000">Hello</text>
    </svg>"##;
    let (_, _, r_iso) = svg_rgba_with_options(text_only, &SvgRasterOptions::new(64)).unwrap();
    let (_, _, n_iso) = native::svg_rgba_with_options(text_only, &SvgRasterOptions::new(64)).unwrap();
    assert!(r_iso.iter().all(|&b| b == 0));
    assert!(n_iso.iter().all(|&b| b == 0));

    // Malformed font bytes rejected with "incomplete or malformed" by both.
    let bad_opts = SvgRasterOptions::new(64).font_bytes(&b"not a font"[..]);
    let r_err = svg_rgba_with_options(text_only, &bad_opts).unwrap_err();
    let n_err = native::svg_rgba_with_options(text_only, &bad_opts).unwrap_err();
    assert!(r_err.0.contains("incomplete or malformed"));
    assert!(n_err.0.contains("incomplete or malformed"));
}