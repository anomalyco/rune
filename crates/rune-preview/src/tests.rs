use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-preview-test-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn sample_scenario() -> ScenarioMetadata {
    ScenarioMetadata {
        story: "transcript/expand-tool-result".to_owned(),
        title: "Expand tool result in seeded transcript".to_owned(),
        variant: Some("long-output".to_owned()),
        fixture_id: "seeded-transcript-v1".to_owned(),
        font_pack_id: "inter-4.0+plex-mono".to_owned(),
        seed: 42,
        virtual_clock: "2026-06-01T12:00:00Z".to_owned(),
        theme: PreviewTheme::Dark,
        scale: 2.0,
        height_px: 720,
        git: GitMetadata {
            baseline_rev: Some("1111111111111111111111111111111111111111".to_owned()),
            head_rev: Some("2222222222222222222222222222222222222222".to_owned()),
            baseline_ref: Some("dev".to_owned()),
            head_ref: Some("feat/expand-tool".to_owned()),
        },
    }
}

fn sample_actions() -> Vec<ActionStep> {
    vec![
        ActionStep {
            index: 0,
            t_secs: 0.0,
            kind: "mark".to_owned(),
            target: None,
            detail: Some("mark: initial".to_owned()),
        },
        ActionStep {
            index: 1,
            t_secs: 0.25,
            kind: "tap".to_owned(),
            target: Some("tool-card-toggle".to_owned()),
            detail: Some("(180, 96)".to_owned()),
        },
    ]
}

fn sample_interactive(requires_jspi: bool, wasm_size: usize) -> InteractiveInput {
    InteractiveInput {
        entry_js: NamedBytes {
            name: "story.js".to_owned(),
            media_type: "text/javascript; charset=utf-8".to_owned(),
            bytes: b"import { boot } from './snippets/rune-0123abcd/src/platform/web/bridge.js';\nexport default async function init(opts) { return boot(opts); }\nexport async function start_story() {}\n".to_vec(),
        },
        wasm: NamedBytes {
            name: "story_bg.wasm".to_owned(),
            media_type: "application/wasm".to_owned(),
            bytes: vec![0x00, 0x61, 0x73, 0x6d]
                .into_iter()
                .chain(std::iter::repeat_n(0x01, wasm_size.saturating_sub(4)))
                .collect(),
        },
        support_files: vec![NamedBytes {
            name: "snippets/rune-0123abcd/src/platform/web/bridge.js".to_owned(),
            media_type: "text/javascript; charset=utf-8".to_owned(),
            bytes: b"export function boot(opts) { return opts; }\n".to_vec(),
        }],
        requires_jspi,
        requires_webgpu: true,
        supports_webgl2: true,
    }
}

fn sample_input(with_baseline: bool, interactive: Option<InteractiveInput>) -> PreviewBuildInput {
    PreviewBuildInput {
        scenario: sample_scenario(),
        viewports: vec![
            ViewportInput {
                width_px: 1024,
                height_px: 720,
                head_html: "<div data-rune-static><p><span style=\"color:#6ea8fe;font-weight:600\">Tool output expanded</span></p><p>42 lines shown</p></div>".to_owned(),
                head_css: ".a0{display:flex;color:#fff}".to_owned(),
                head_nodes: Some(4),
                head_still: None,
                baseline_html: with_baseline
                    .then(|| "<div data-rune-static><p>Tool output collapsed</p></div>".to_owned()),
                baseline_css: with_baseline.then(|| ".a0{display:flex;color:#fff}".to_owned()),
                baseline_nodes: with_baseline.then_some(2),
                baseline_still: None,
                omitted_input_nodes: 1,
                omitted_secure_nodes: 0,
            },
            ViewportInput {
                width_px: 360,
                height_px: 720,
                head_html: "<div data-rune-static><p>Same narrow view</p></div>".to_owned(),
                head_css: ".a0{flex-direction:column}".to_owned(),
                head_nodes: Some(2),
                head_still: None,
                baseline_html: with_baseline
                    .then(|| "<div data-rune-static><p>Same narrow view</p></div>".to_owned()),
                baseline_css: with_baseline.then(|| ".a0{flex-direction:column}".to_owned()),
                baseline_nodes: with_baseline.then_some(2),
                baseline_still: None,
                omitted_input_nodes: 0,
                omitted_secure_nodes: 0,
            },
        ],
        actions: sample_actions(),
        handoff: vec![
            HandoffMeasurement {
                viewport_width_px: 360,
                font_pack_id: "inter-4.0+plex-mono".to_owned(),
                visual_displacement_px: Some(0.5),
                browser_cls: Some(0.0),
                first_present_ms: Some(18.4),
                note: "Measured on desktop Chromium for this viewport and font pack.".to_owned(),
            },
            HandoffMeasurement {
                viewport_width_px: 1024,
                font_pack_id: "inter-4.0+plex-mono".to_owned(),
                visual_displacement_px: None,
                browser_cls: None,
                first_present_ms: None,
                note: "Unmeasured.".to_owned(),
            },
        ],
        extra_assets: Vec::new(),
        interactive,
        notes: vec!["Single-window synthetic fixture; zero network requests.".to_owned()],
    }
}

#[test]
fn manifest_round_trip_hash_determinism_and_snippets_tree() {
    let first = build_bundle(sample_input(true, Some(sample_interactive(true, 128)))).unwrap();
    let second = build_bundle(sample_input(true, Some(sample_interactive(true, 128)))).unwrap();

    assert_eq!(first.manifest_json, second.manifest_json);
    assert_eq!(first.index_html, second.index_html);
    assert_eq!(first.files, second.files);
    assert_eq!(first.manifest.viewport_widths, vec![360, 1024]);
    assert_eq!(first.manifest.format, FORMAT_ID);
    assert_eq!(first.manifest.schema_version, SCHEMA_VERSION);
    assert_eq!(first.manifest.diff.identical_viewports, 1);
    assert_eq!(first.manifest.diff.changed_viewports, 1);
    assert!(first.manifest.diff.reused_asset_count >= 3);
    assert_eq!(
        first.manifest.viewports[0].head_html,
        first.manifest.viewports[0]
            .baseline_html
            .as_deref()
            .unwrap()
    );
    assert_eq!(
        first.manifest.viewports[1].head_css,
        first.manifest.viewports[1].baseline_css.as_deref().unwrap()
    );

    // Interactive tree preserves relative `./snippets/.../bridge.js` import path beneath one
    // content-addressed root.
    let inter = first.manifest.interactive.as_ref().unwrap();
    let tree_dir = inter.entry_js.strip_suffix("/story.js").unwrap();
    assert!(tree_dir.starts_with("assets/") && tree_dir.ends_with("-interactive"));
    assert_eq!(inter.wasm_asset, format!("{tree_dir}/story_bg.wasm"));
    let snippet_path = format!("{tree_dir}/snippets/rune-0123abcd/src/platform/web/bridge.js");
    assert!(
        first.files.contains_key(&snippet_path),
        "missing {snippet_path}"
    );

    let parsed = PreviewManifest::from_json_str(&first.manifest_json).unwrap();
    assert_eq!(parsed, first.manifest);
    for asset in &parsed.assets {
        assert!(
            is_safe_relative_asset_path(&asset.path),
            "unsafe: {}",
            asset.path
        );
        assert!(
            is_valid_blake3_hex(&asset.blake3),
            "bad hash: {}",
            asset.blake3
        );
        let raw = first.files.get(&asset.path).expect("missing file");
        assert_eq!(raw.len() as u64, asset.bytes);
        assert_eq!(content_hash(raw), asset.blake3);
    }
}

#[test]
fn asset_pool_keys_dedup_by_digest_and_extension() {
    let mut input = sample_input(false, None);
    input.viewports[0].head_css = String::new();
    input.extra_assets.push((
        AssetRole::InteractiveSupport,
        NamedBytes {
            name: "empty.js".to_owned(),
            media_type: "text/javascript; charset=utf-8".to_owned(),
            bytes: Vec::new(),
        },
    ));
    let bundle = build_bundle(input).unwrap();
    let css_path = &bundle.manifest.viewports[1].head_css;
    assert!(css_path.ends_with(".css"), "expected .css, got {css_path}");
    assert!(
        bundle
            .manifest
            .assets
            .iter()
            .any(|a| a.path.ends_with(".js") && a.bytes == 0),
        "empty .js must not alias empty .css"
    );
}

#[test]
fn manifest_validation_rejects_unsafe_paths_security_overrides_and_overcaps() {
    let base = build_bundle(sample_input(true, Some(sample_interactive(true, 64)))).unwrap();

    for bad_path in [
        "",
        "index.html",
        "../secret.js",
        "assets/../secret.js",
        "assets/.hidden",
        "assets/trailing.",
        "assets/con.js",
        "assets/NUL.txt",
        "assets/com1",
        "assets/lpt9.wasm",
        "assets/root-interactive/sub/aux.js",
        "assets/root-interactive/bad.",
        "assets\\file.js",
        "https://evil.example/app.js",
        "assets/UPPER.js",
        "assets/has space.js",
        "assets/foo.js?x=1",
        "assets/a/b/c/d/e/f/g/h/i/j/k/l/m.js",
    ] {
        assert!(
            !is_safe_relative_asset_path(bad_path),
            "should reject {bad_path:?}"
        );
    }
    assert!(is_safe_relative_asset_path(
        "assets/0123456789abcdef-interactive/snippets/rune-abc/Bridge.js"
    ));

    let mut wrong_ver = base.manifest.clone();
    wrong_ver.schema_version = 99;
    assert!(wrong_ver.validate().is_err());

    let mut bad_csp = base.manifest.clone();
    bad_csp.security.meta_csp = "default-src * 'unsafe-inline'".to_owned();
    assert!(bad_csp.validate().is_err());

    // Even if `render_index_html` receives an unvalidated tampered manifest, it emits the
    // canonical strict CSP deterministically.
    let rendered_tampered = render_index_html(&bad_csp);
    assert!(!rendered_tampered.contains("default-src *"));
    assert!(rendered_tampered.contains("script-src &#39;self&#39; &#39;wasm-unsafe-eval&#39;"));

    let mut bad_sandbox = base.manifest.clone();
    bad_sandbox.security.iframe_sandbox = "allow-scripts allow-same-origin".to_owned();
    assert!(bad_sandbox.validate().is_err());

    let mut crlf_hdr = base.manifest.clone();
    crlf_hdr
        .security
        .recommended_headers
        .push(("X-Test".to_owned(), "ok\r\nInjected: 1".to_owned()));
    assert!(crlf_hdr.validate().is_err());

    let mut too_many_notes = base.manifest.clone();
    too_many_notes.notes = vec!["n".to_owned(); MAX_NOTES + 1];
    assert!(too_many_notes.validate().is_err());

    let mut mismatch_gpu = base.manifest.clone();
    mismatch_gpu.capabilities.requires_webgpu = false;
    assert!(mismatch_gpu.validate().is_err());

    let mut mismatch_base = base.manifest.clone();
    mismatch_base.diff.has_baseline = false;
    mismatch_base.capabilities.baseline_comparison = false;
    assert!(mismatch_base.validate().is_err());

    let mut net_req = base.manifest.clone();
    net_req.capabilities.requires_network = true;
    assert!(net_req.validate().is_err());

    let mut oversized_asset = base.manifest.clone();
    oversized_asset.assets[0].bytes = MAX_SINGLE_ASSET_BYTES + 1;
    assert!(oversized_asset.validate().is_err());

    let too_big_json = " ".repeat(MAX_MANIFEST_BYTES + 1);
    assert!(PreviewManifest::from_json_str(&too_big_json).is_err());
}

#[test]
fn static_frames_inline_css_with_style_escape_and_no_top_level_html_links() {
    let mut input = sample_input(true, None);
    input.viewports[0].head_css =
        ".a0{content:\"</STYLE><script>evil()</script>\";color:#fff}".to_owned();
    let bundle = build_bundle(input).unwrap();
    let html = &bundle.index_html;

    // Pure HTML/CSS comparison controls for JS-disabled browsing.
    assert!(html.contains("id=\"view-side\" checked"));
    assert!(html.contains("id=\"view-head\""));
    assert!(html.contains("id=\"view-base\""));
    assert!(html.contains("id=\"view-diff\""));
    assert!(html.contains("<noscript>"));
    assert!(html.contains("<iframe sandbox=\"\" referrerpolicy=\"no-referrer\""));

    // Static-only `index.html` page CSP contains no `'unsafe-inline'`, no `'unsafe-eval'`, and
    // no `<script>` tag. Recommended HTTP header allows `frame-ancestors 'self'`.
    let static_policy = build_security_policy(false);
    assert!(!static_policy.meta_csp.contains("'unsafe-inline'"));
    assert!(!static_policy.meta_csp.contains("'unsafe-eval'"));
    assert!(
        static_policy
            .frame_csp
            .starts_with("default-src 'none'; style-src 'unsafe-inline'; img-src data:")
    );
    let page_csp_hdr = static_policy
        .recommended_headers
        .iter()
        .find(|(k, _)| k == "Content-Security-Policy (index.html)")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(page_csp_hdr.contains("style-src 'self'"));
    assert!(page_csp_hdr.contains("frame-ancestors 'none'"));
    let frame_csp_hdr = static_policy
        .recommended_headers
        .iter()
        .find(|(k, _)| k == "Content-Security-Policy (assets/*-frame-*.html)")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(frame_csp_hdr.contains("style-src 'unsafe-inline'"));
    assert!(frame_csp_hdr.contains("frame-ancestors 'self'"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<style"));

    // Raw HTML frames and SVG stills are never exposed as navigable same-origin `<a href>`.
    assert!(!html.contains("Open frame"));
    assert!(!html.contains("<a href=\"assets/"));

    // Snapshot frame inlines escaped `<style data-rune-static>` (works on `file://`) and keeps
    // harmless inline `<span style="color:#6ea8fe;font-weight:600">`.
    let head_frame_path = &bundle.manifest.viewports[1].head_html;
    let frame = std::str::from_utf8(bundle.files.get(head_frame_path).unwrap()).unwrap();
    assert!(frame.contains("<style data-rune-static>"));
    assert!(!frame.contains("<link rel=\"stylesheet\""));
    assert!(!frame.contains("</STYLE><script>"));
    assert!(frame.contains("<\\/STYLE>"));
    assert!(frame.contains("style=\"color:#6ea8fe;font-weight:600\""));
}

#[test]
fn fixed_point_sanitizer_strips_nested_scripts_handlers_and_active_svg() {
    let payload = "<script>alert('xss')</script>\" onclick=\"evil()\" 'onmouseover='x";
    let mut input = sample_input(true, Some(sample_interactive(true, 64)));
    input.scenario.title = payload.to_owned();
    input.viewports[0].head_html = concat!(
        "<div>",
        "<scr<script></script>ipt>nested_xss()</script>",
        "<iframe src=\"https://evil.example\"></iframe>",
        "<object data=\"javascript:alert(1)\"></object>",
        "<embed src=\"evil.swf\">",
        "<meta http-equiv=\"refresh\" content=\"0;url=https://evil.example\">",
        "<base href=\"https://evil.example/\">",
        "<style>body{background:url(https://evil.example)}</style>",
        "<a href=\"java&#x09;script:alert(1)\" onclick=\"steal()\">bad1</a>",
        "<a href=\"&#106avascript:alert(2)\" ONMOUSEOVER=steal()>bad2</a>",
        "<img src=\"data:text/html,<script>alert(3)</script>\" onerror=\"x()\">",
        "<span style=\"color:#4fd18b;background:url(https://evil.example)\">keep-color</span>",
        "</div>",
    )
    .to_owned();

    let bundle = build_bundle(input).unwrap();
    assert!(!bundle.index_html.contains("<script>alert("));
    assert!(!bundle.index_html.contains("\" onclick=\"evil()\""));

    let head_frame_path = &bundle.manifest.viewports[1].head_html;
    let frame = std::str::from_utf8(bundle.files.get(head_frame_path).unwrap()).unwrap();
    let body = frame.split("<body>").nth(1).unwrap();
    let lower = body.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "<iframe",
        "<object",
        "<embed",
        "<meta",
        "<base",
        "<style",
        "onclick",
        "onmouseover",
        "onerror",
        "javascript:",
        "data:text/html",
        "url(",
    ] {
        assert!(
            !lower.contains(forbidden),
            "leaked {forbidden:?} in body: {body}"
        );
    }
    assert!(
        body.contains("style=\"color:#4fd18b\""),
        "lost safe inline style: {body}"
    );
    assert!(body.contains("keep-color"));

    // Unsafe SVG stills are rejected; clean static SVG stills pass.
    assert!(
        validate_svg_still(b"<svg viewBox=\"0 0 10 10\"><rect width=\"10\" height=\"10\"/></svg>")
            .is_ok()
    );
    assert!(validate_svg_still(b"<svg><script>alert(1)</script></svg>").is_err());
    assert!(validate_svg_still(b"<svg onload=\"alert(1)\"></svg>").is_err());
    assert!(
        validate_svg_still(b"<?xml version=\"1.0\"?><svg><rect width=\"1\" height=\"1\"/></svg>")
            .is_ok()
    );
    assert!(
        validate_svg_still(b"<?xml-stylesheet type=\"text/xsl\" href=\"evil.xsl\"?><svg/>")
            .is_err()
    );
    assert!(validate_svg_still(b"<!DOCTYPE svg><svg></svg>").is_err());
    assert!(validate_svg_still(b"<svg><foreignObject><div/></foreignObject></svg>").is_err());
    assert!(validate_svg_still(b"<svg xmlns:svg=\"http://www.w3.org/2000/svg\"><svg:script>alert(1)</svg:script></svg>").is_err());

    // Regression: stray quote in malformed tag must terminate cleanly without hanging.
    let malformed = sanitize_html_fragment("<p a\">b\">");
    assert_eq!(malformed, "<p>b\">");
    assert!(validate_svg_still(b"<svg a\">b\">").is_ok());

    // Regression: truncated tag interrupted by `<` escapes its `<` so attributes stay inert.
    let truncated = sanitize_html_fragment("<img src=x onerror=alert(1) <b>hi</b>");
    assert!(truncated.starts_with("&lt;img "), "got: {truncated}");
    assert!(!truncated.contains("<img"), "got: {truncated}");
    assert!(truncated.contains("<b>hi</b>"), "got: {truncated}");

    // Regression: closing tag with stray quote/junk emits canonical `</p>` and strips following script.
    let bad_close = sanitize_html_fragment("<p>a</p \"><script>alert(1)</script>\">");
    assert!(bad_close.starts_with("<p>a</p>"), "got: {bad_close}");
    assert!(
        !bad_close.to_ascii_lowercase().contains("<script"),
        "got: {bad_close}"
    );
    assert!(!bad_close.contains("alert(1)"), "got: {bad_close}");

    // Regression: XML namespace-prefixed disallowed tags (`<svg:script>`) are stripped.
    let ns_script = sanitize_html_fragment("<div><svg:script>evil()</svg:script><p>safe</p></div>");
    assert!(!ns_script.contains("evil()"), "got: {ns_script}");
    assert!(
        !ns_script.to_ascii_lowercase().contains("script"),
        "got: {ns_script}"
    );
    assert!(ns_script.contains("<p>safe</p>"), "got: {ns_script}");
    let mut bad_svg_input = sample_input(false, None);
    bad_svg_input.viewports[0].head_still = Some(NamedBytes {
        name: "w1024.svg".to_owned(),
        media_type: "image/svg+xml".to_owned(),
        bytes: b"<svg><script>evil()</script></svg>".to_vec(),
    });
    assert!(build_bundle(bad_svg_input).is_err());
}

#[test]
fn interactive_on_demand_gating_loader_lifecycle_and_oversized_warning() {
    let oversized_bytes = (RECOMMENDED_INTERACTIVE_WARN_BYTES as usize) + 64;
    let bundle = build_bundle(sample_input(
        true,
        Some(sample_interactive(true, oversized_bytes)),
    ))
    .unwrap();
    let spec = bundle.manifest.interactive.as_ref().unwrap();
    assert!(spec.requires_jspi);
    assert!(spec.oversized_warning);
    assert!(bundle.manifest.diff.static_transfer_bytes < 64 * 1024);

    // Interactive page CSP keeps `script-src` free of `'unsafe-inline'` and `'unsafe-eval'`, while
    // permitting inline styles needed when `bridge.js` mounts the live canvas.
    let inter_policy = build_security_policy(true);
    assert!(
        inter_policy
            .meta_csp
            .contains("script-src 'self' 'wasm-unsafe-eval';")
    );
    assert!(
        inter_policy
            .meta_csp
            .contains("style-src 'self' 'unsafe-inline';")
    );

    let loader = std::str::from_utf8(bundle.files.get(&spec.loader_js).unwrap()).unwrap();
    assert!(loader.contains("WebAssembly.Suspending"));
    assert!(loader.contains("WebAssembly.promising"));
    assert!(loader.contains("protocol === \"file:\""));
    assert!(loader.contains("removeEventListener(\"runepresent\""));
    assert!(loader.contains("Promise.resolve(mod.start_story("));
    assert!(loader.contains("Promise.resolve(mod.start())"));
    // `active = true` must precede `mod.start()` so sync `runepresent` events are not dropped.
    let active_pos = loader.find("active = true;").unwrap();
    let start_pos = loader.find("mod.start_story(").unwrap();
    assert!(active_pos < start_pos);
    assert!(!loader.contains("innerHTML"));
}

#[test]
fn preview_mode_state_machine_enforces_capability_and_click_gating() {
    let bundle = build_bundle(sample_input(true, Some(sample_interactive(true, 64)))).unwrap();
    let spec = bundle.manifest.interactive.as_ref().unwrap();
    let mut mode = PreviewMode::StaticComparison { has_baseline: true };

    let no_jspi = BrowserCapabilities {
        javascript_enabled: true,
        is_file_origin: false,
        webassembly: true,
        jspi: false,
        webgpu: true,
        webgl2: true,
    };
    let effects = step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::ProbeCapabilities(no_jspi),
    );
    assert_eq!(
        mode,
        PreviewMode::StaticFallback {
            reason: FallbackReason::MissingJspi
        }
    );
    assert!(effects.contains(&PreviewEffect::ShowFallbackBanner(
        FallbackReason::MissingJspi
    )));
    assert!(
        !step_preview_mode(
            &mut mode,
            Some(spec),
            true,
            PreviewEvent::RequestInteractive
        )
        .iter()
        .any(|e| matches!(e, PreviewEffect::FetchInteractiveEntry(_)))
    );

    let capable = BrowserCapabilities {
        jspi: true,
        ..no_jspi
    };
    assert_eq!(
        step_preview_mode(
            &mut mode,
            Some(spec),
            true,
            PreviewEvent::ProbeCapabilities(capable)
        ),
        vec![PreviewEffect::RenderStatic]
    );
    assert_eq!(
        step_preview_mode(
            &mut mode,
            Some(spec),
            true,
            PreviewEvent::RequestInteractive
        ),
        vec![PreviewEffect::FetchInteractiveEntry(spec.entry_js.clone())]
    );
    assert_eq!(
        step_preview_mode(
            &mut mode,
            Some(spec),
            true,
            PreviewEvent::InteractiveLoaded {
                handoff_ms: Some(12)
            }
        ),
        vec![PreviewEffect::MountInteractiveCanvas]
    );
    assert_eq!(
        step_preview_mode(&mut mode, Some(spec), true, PreviewEvent::ReturnToStatic),
        vec![
            PreviewEffect::DisposeInteractiveCanvas,
            PreviewEffect::RenderStatic
        ]
    );
    step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::RequestInteractive,
    );
    step_preview_mode(&mut mode, Some(spec), true, PreviewEvent::InteractiveFailed);
    assert_eq!(
        mode,
        PreviewMode::StaticFallback {
            reason: FallbackReason::LoadFailed
        }
    );
}

#[test]
fn disk_round_trip_tamper_detection_and_byte_budget() {
    let dir = TempDir::new("disk");
    let bundle = build_bundle(sample_input(true, Some(sample_interactive(false, 64)))).unwrap();
    write_bundle(dir.path(), &bundle).unwrap();

    let loaded = load_manifest(dir.path()).unwrap();
    assert_eq!(loaded, bundle.manifest);
    verify_bundle_assets(dir.path(), &loaded).unwrap();

    // ByteBudget rejects reads once the cumulative limit is exhausted.
    let probe_file = dir.path().join("probe.bin");
    fs::write(&probe_file, vec![0xabu8; 100]).unwrap();
    let mut budget = ByteBudget::new(150);
    assert!(fs_safe::read_file_with_budget(&probe_file, 200, &mut budget).is_ok());
    assert_eq!(budget.remaining(), 50);
    assert!(fs_safe::read_file_with_budget(&probe_file, 200, &mut budget).is_err());

    // Mutating one byte inside a nested interactive asset fails verification.
    let target_rel = &loaded.interactive.as_ref().unwrap().wasm_asset;
    let target_path = fs_safe::check_no_symlink_within(dir.path(), target_rel).unwrap();
    let mut bytes = fs::read(&target_path).unwrap();
    bytes[0] ^= 0xff;
    fs::write(&target_path, bytes).unwrap();
    let err = verify_bundle_assets(dir.path(), &loaded).unwrap_err();
    assert!(
        err.contains("blake3 digest mismatch"),
        "unexpected error: {err}"
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_on_verify_and_write() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink");
    let bundle = build_bundle(sample_input(false, None)).unwrap();
    write_bundle(dir.path(), &bundle).unwrap();

    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"secret").unwrap();
    let link_manifest = dir.path().join("bad-out");
    fs::create_dir_all(&link_manifest).unwrap();
    symlink(&outside, link_manifest.join("manifest.json")).unwrap();
    assert!(write_bundle(&link_manifest, &bundle).is_err());
    assert!(load_manifest(&link_manifest).is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"secret");
}

#[test]
fn write_file_no_symlink_overwrites_regular_file_and_refuses_directory() {
    let dir = TempDir::new("write-existing");
    let target = dir.path().join("payload.txt");
    fs_safe::write_file_no_symlink(&target, b"longer-initial-content").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"longer-initial-content");

    // Overwriting an existing regular file must truncate to the new length.
    fs_safe::write_file_no_symlink(&target, b"short").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"short");

    // Existing directories must be refused on the AlreadyExists fallback path.
    let subdir = dir.path().join("subdir");
    fs::create_dir(&subdir).unwrap();
    let err = fs_safe::write_file_no_symlink(&subdir, b"nope").unwrap_err();
    assert!(
        err.contains("refusing to overwrite symlink or non-file"),
        "unexpected error: {err}"
    );
}

#[cfg(windows)]
#[test]
fn write_file_no_symlink_rejects_file_symlink_without_truncating_target() {
    use std::os::windows::fs::symlink_file;

    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

    let dir = TempDir::new("win-symlink");
    let outside = dir.path().join("outside.txt");
    fs::write(&outside, b"secret").unwrap();
    let link = dir.path().join("manifest.json");
    match symlink_file(&outside, &link) {
        Ok(()) => {
            let err = fs_safe::write_file_no_symlink(&link, b"overwritten").unwrap_err();
            assert!(
                err.contains("refusing to overwrite symlink or non-file"),
                "unexpected error: {err}"
            );
            assert_eq!(fs::read(&outside).unwrap(), b"secret");
        }
        Err(err) if err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {}
        Err(err) => panic!("unexpected symlink_file error: {err}"),
    }
}

#[test]
fn parse_action_script_aligns_with_script_rs_tap_and_key_rules() {
    let raw = r#"[
        {"t": 0.0, "mark": "ready"},
        {"t": 0.1, "key": "submit"},
        {"t": 0.2, "type": "key", "name": "Enter"},
        {"t": 0.5, "x": 120, "y": 48}
    ]"#;
    let steps = parse_action_script_json(raw).unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0].kind, "mark");
    assert_eq!(steps[1].kind, "tap");
    assert_eq!(steps[1].target.as_deref(), Some("submit"));
    assert_eq!(steps[2].kind, "key");
    assert_eq!(steps[2].detail.as_deref(), Some("key: Enter"));
    assert_eq!(steps[3].kind, "tap");
    assert_eq!(steps[3].detail.as_deref(), Some("(120, 48)"));

    let obj = r#"{"events": [{"t": 1.25, "text": "hello"}]}"#;
    assert_eq!(parse_action_script_json(obj).unwrap()[0].kind, "text");
    let waits = parse_action_script_json(r#"[
        {"t": 0.5, "key": "later", "wait_s": 5.0},
        {"t": 0.6, "type": "wait", "key": "later", "wait_s": 5.0}
    ]"#).unwrap();
    assert_eq!(waits[0].kind, "tap");
    assert_eq!(waits[0].target.as_deref(), Some("later"));
    assert_eq!(waits[1].kind, "wait");
    assert_eq!(waits[1].target.as_deref(), Some("later"));
    assert!(parse_action_script_json(r#"[{"t": -1.0, "mark": "bad"}]"#).is_err());
    assert!(parse_action_script_json(r#"{"nope": []}"#).is_err());
}

#[test]
fn sanitizer_and_svg_validator_block_aliased_xlink_css_escapes_srcset_and_bogus_comments() {
    // 1. Namespace-aliased XLink `href` (including dotted/non-ASCII XML prefixes) and safe `https:` preserved.
    for (label, svg) in [
        (
            "aliased-x",
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://www.w3.org/1999/xlink"><a x:href="javascript:void(0)"><rect width="10" height="10"/></a></svg>"#,
        ),
        (
            "aliased-dot",
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:a.b="http://www.w3.org/1999/xlink"><a a.b:href="javascript:void(0)"><rect width="10" height="10"/></a></svg>"#,
        ),
        (
            "aliased-non-ascii",
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:ä="http://www.w3.org/1999/xlink"><a ä:href="javascript:void(0)"><rect width="10" height="10"/></a></svg>"#,
        ),
    ] {
        assert!(
            validate_svg_still(svg.as_bytes()).is_err(),
            "{label} bypassed validate_svg_still"
        );
        let out_xlink = sanitize_html_fragment(svg);
        assert!(
            !out_xlink.to_ascii_lowercase().contains("javascript:"),
            "{label} leaked aliased xlink href: {out_xlink}"
        );
    }
    for (label, svg) in [
        (
            "dot-script",
            r#"<svg xmlns:a.b="http://www.w3.org/2000/svg"><a.b:script>void(0)</a.b:script></svg>"#,
        ),
        (
            "leading-non-ascii-script",
            r#"<svg xmlns:ä="http://www.w3.org/2000/svg"><ä:script>void(0)</ä:script></svg>"#,
        ),
        (
            "mid-non-ascii-xä-script",
            r#"<svg xmlns:xä="http://www.w3.org/2000/svg"><xä:script>void(0)</xä:script></svg>"#,
        ),
        (
            "mid-non-ascii-aä-script",
            r#"<svg xmlns:aä="http://www.w3.org/2000/svg"><aä:script>void(0)</aä:script></svg>"#,
        ),
    ] {
        assert!(
            validate_svg_still(svg.as_bytes()).is_err(),
            "{label} bypassed validate_svg_still"
        );
    }
    let svg_xlink_ok = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="http://www.w3.org/1999/xlink"><a x:href="https://example.com"><rect width="10" height="10"/></a></svg>"#;
    assert!(validate_svg_still(svg_xlink_ok.as_bytes()).is_ok());
    assert!(sanitize_html_fragment(svg_xlink_ok).contains(r#"x:href="https://example.com""#));

    // 2. CSS hex escapes, entity-encoded CSS functions/backslashes, and `image-set()`.
    for (label, style) in [
        (
            "hex-escape",
            r"background:\75 rl(https://example.invalid/x)",
        ),
        (
            "entity-bsol",
            "background:&bsol;75 rl(https://example.invalid/x)",
        ),
        (
            "numeric-bsol",
            "background:&#x5c;75 rl(https://example.invalid/x)",
        ),
        (
            "entity-url-semi",
            "background:&#117;rl(https://example.invalid/x)",
        ),
        (
            "entity-lpar",
            "background:url&lpar;https://example.invalid/x&rpar;",
        ),
        (
            "image-set",
            "background:image-set('https://example.invalid/x' 1x)",
        ),
        (
            "webkit-image-set",
            "background:-webkit-image-set('https://example.invalid/x' 1x)",
        ),
    ] {
        let svg =
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="{style}"/></svg>"#);
        assert!(
            validate_svg_still(svg.as_bytes()).is_err(),
            "{label} bypassed validate_svg_still"
        );
        let html = format!(r#"<span style="color:#4fd18b;{style}">ok</span>"#);
        let out = sanitize_html_fragment(&html);
        assert!(
            !out.contains("example.invalid"),
            "{label} bypassed sanitize_html_fragment: {out}"
        );
        assert!(
            out.contains(r#"style="color:#4fd18b""#),
            "{label} dropped safe sibling style: {out}"
        );
    }
    // Deeply nested `&amp;` in inline style must converge without escaping sibling markup,
    // and safe entity-encoded inline styles must not double-decode and must be idempotent.
    let nested_amp = format!(
        r#"<span style="color:red;font-family:&{}lt;">x</span><b>y</b>"#,
        "amp;".repeat(20)
    );
    let nested_out = sanitize_html_fragment(&nested_amp);
    assert!(
        nested_out.contains("<b>y</b>"),
        "deeply nested &amp; style broke sibling markup: {nested_out}"
    );
    assert_eq!(sanitize_html_fragment(&nested_out), nested_out);
    for stable_html in [
        r#"<span style="font-family:&quot;A&amp;B&quot;">x</span>"#,
        r#"<span style="content:'&amp;lt;'">x</span>"#,
    ] {
        let once = sanitize_html_fragment(stable_html);
        assert_eq!(once, stable_html);
        assert_eq!(sanitize_html_fragment(&once), once);
    }

    // 3. `srcset` / `imagesrcset` per-candidate URL validation (safe srcset preserved).
    for (label, srcset) in [
        ("single-js", "javascript:void(0) 1x"),
        (
            "second-candidate-js",
            "https://ok.example/a.png 1x, javascript:void(0) 2x",
        ),
        (
            "data-candidate",
            "https://ok.example/a.png 1x, data:text/html,<script>void(0)</script> 2x",
        ),
        ("vt-obfuscated", "java&#x0b;script:void(0) 1x"),
        (
            "entity-comma",
            "https://ok.example/a.png 1x&#44; javascript:void(0) 2x",
        ),
    ] {
        let html = format!(r#"<img srcset="{srcset}">"#);
        let out = sanitize_html_fragment(&html);
        assert!(
            !out.to_ascii_lowercase().contains("srcset"),
            "{label} survived sanitize_html_fragment: {out}"
        );
        let svg = format!(r#"<svg><image srcset="{srcset}"/></svg>"#);
        assert!(
            validate_svg_still(svg.as_bytes()).is_err(),
            "{label} bypassed validate_svg_still"
        );
    }
    let safe_srcset = r#"<img srcset="https://ok.example/a.png 1x, https://ok.example/b.png 2x">"#;
    assert_eq!(sanitize_html_fragment(safe_srcset), safe_srcset);
    assert!(
        validate_svg_still(
            br#"<svg><image srcset="https://ok.example/a.png 1x, https://ok.example/b.png 2x"/></svg>"#
        )
        .is_ok()
    );

    // 4. HTML5 bogus-comment quote smuggling, abrupt comment closers, and malformed XML decls.
    for (label, svg) in [
        (
            "bogus-comment-quote",
            r#"<svg><!a="><script>void(0)</script>"></svg>"#,
        ),
        (
            "cdata",
            r#"<svg><![CDATA[<script>void(0)</script>]]></svg>"#,
        ),
        (
            "abrupt-comment-1",
            r#"<svg><!--><script>void(0)</script>--></svg>"#,
        ),
        (
            "abrupt-comment-2",
            r#"<svg><!---><script>void(0)</script>--></svg>"#,
        ),
        (
            "bang-comment-close",
            r#"<svg><!-- x --!><script>void(0)</script>--></svg>"#,
        ),
        (
            "xml-decl-gt",
            r#"<?xml version="1.0" a="><script>void(0)</script>"?>"#,
        ),
    ] {
        assert!(
            validate_svg_still(svg.as_bytes()).is_err(),
            "{label} bypassed validate_svg_still"
        );
    }
    assert!(
        validate_svg_still(
            br#"<?xml version="1.0" encoding="UTF-8"?><!-- safe comment --><svg viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#
        )
        .is_ok()
    );
}

#[path = "sanitize_cdata_tests.rs"]
mod sanitize_cdata_tests;
