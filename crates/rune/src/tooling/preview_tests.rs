use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::tooling::AppSpec;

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
            kind: "click".to_owned(),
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
            bytes: b"export default async function init(opts) { return opts; }\nexport function start_story() {}\n".to_vec(),
        },
        wasm: NamedBytes {
            name: "story_bg.wasm".to_owned(),
            media_type: "application/wasm".to_owned(),
            bytes: vec![0x00, 0x61, 0x73, 0x6d]
                .into_iter()
                .chain(std::iter::repeat_n(0x01, wasm_size.saturating_sub(4)))
                .collect(),
        },
        support_files: Vec::new(),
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
                head_html:
                    "<div data-rune-static><p>Tool output expanded</p><p>42 lines shown</p></div>"
                        .to_owned(),
                head_css: ".a0{display:flex;color:#fff}".to_owned(),
                head_nodes: Some(3),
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
fn manifest_round_trip_and_blake3_hash_determinism() {
    let first = build_bundle(sample_input(true, Some(sample_interactive(true, 128)))).unwrap();
    let second = build_bundle(sample_input(true, Some(sample_interactive(true, 128)))).unwrap();

    assert_eq!(first.manifest_json, second.manifest_json);
    assert_eq!(first.index_html, second.index_html);
    assert_eq!(first.files, second.files);

    // Viewports were supplied out of order (1024, 360) and must be normalized ascending.
    assert_eq!(first.manifest.viewport_widths, vec![360, 1024]);
    assert_eq!(first.manifest.format, FORMAT_ID);
    assert_eq!(first.manifest.schema_version, SCHEMA_VERSION);
    assert!(first.manifest.capabilities.static_no_js);
    assert!(first.manifest.capabilities.baseline_comparison);
    assert!(first.manifest.capabilities.interactive_available);
    assert!(!first.manifest.capabilities.requires_network);
    assert!(!first.manifest.capabilities.requires_credentials);
    assert!(first.manifest.capabilities.requires_jspi);
    assert_eq!(first.manifest.diff.identical_viewports, 1);
    assert_eq!(first.manifest.diff.changed_viewports, 1);

    // Identical 360px HTML+CSS and identical 1024px CSS share the same content-addressed files.
    assert!(first.manifest.diff.reused_asset_count >= 3);
    assert!(first.manifest.diff.reused_asset_bytes > 0);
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

    // Round-trip via JSON matches identically.
    let parsed = PreviewManifest::from_json_str(&first.manifest_json).unwrap();
    assert_eq!(parsed, first.manifest);

    // Every asset has a valid 64-char blake3 hex digest matching its emitted file bytes.
    for asset in &parsed.assets {
        assert!(
            is_safe_relative_asset_path(&asset.path),
            "unsafe path: {}",
            asset.path
        );
        assert!(
            is_valid_blake3_hex(&asset.blake3),
            "bad hash: {}",
            asset.blake3
        );
        let raw = first
            .files
            .get(&asset.path)
            .expect("missing file for asset");
        assert_eq!(raw.len() as u64, asset.bytes);
        assert_eq!(content_hash(raw), asset.blake3);
    }

    // Mutating one byte flips the content hash deterministically.
    let mut modified = sample_input(true, None);
    modified.viewports[0].head_html.push('!');
    let third = build_bundle(modified).unwrap();
    assert_ne!(
        first.manifest.viewports[1].head_html,
        third.manifest.viewports[1].head_html
    );
}

#[test]
fn manifest_validation_rejects_unsafe_paths_and_broken_invariants() {
    let base = build_bundle(sample_input(true, Some(sample_interactive(true, 64)))).unwrap();

    for bad_path in [
        "",
        "index.html",
        "../secret.js",
        "assets/../secret.js",
        "assets/.hidden",
        "assets/sub/file.js",
        "assets\\file.js",
        "https://evil.example/app.js",
        "assets/UPPER.js",
        "assets/has space.js",
        "assets/foo.js?x=1",
    ] {
        assert!(
            !is_safe_relative_asset_path(bad_path),
            "should reject {bad_path:?}"
        );
    }

    let mut wrong_ver = base.manifest.clone();
    wrong_ver.schema_version = 99;
    assert!(wrong_ver.validate().is_err());

    let mut wrong_fmt = base.manifest.clone();
    wrong_fmt.format = "other.bundle".to_owned();
    assert!(wrong_fmt.validate().is_err());

    let mut empty_story = base.manifest.clone();
    empty_story.scenario.story = "   ".to_owned();
    assert!(empty_story.validate().is_err());

    let mut net_req = base.manifest.clone();
    net_req.capabilities.requires_network = true;
    assert!(net_req.validate().is_err());

    let mut cred_req = base.manifest.clone();
    cred_req.capabilities.requires_credentials = true;
    assert!(cred_req.validate().is_err());

    let mut mismatch_inter = base.manifest.clone();
    mismatch_inter.capabilities.interactive_available = false;
    assert!(mismatch_inter.validate().is_err());

    let mut dangling = base.manifest.clone();
    dangling.chrome_css = "assets/0000000000000000-missing.css".to_owned();
    assert!(dangling.validate().is_err());

    let mut bad_hash = base.manifest.clone();
    bad_hash.assets[0].blake3 = "not-a-blake3-hash".to_owned();
    assert!(bad_hash.validate().is_err());

    let mut bad_scale = base.manifest.clone();
    bad_scale.scenario.scale = f32::NAN;
    assert!(bad_scale.validate().is_err());

    let mut neg_disp = base.manifest.clone();
    neg_disp.handoff[0].visual_displacement_px = Some(-1.0);
    assert!(neg_disp.validate().is_err());

    let mut oversized_asset = base.manifest.clone();
    oversized_asset.assets[0].bytes = MAX_SINGLE_ASSET_BYTES + 1;
    assert!(oversized_asset.validate().is_err());

    let too_big_json = " ".repeat(MAX_MANIFEST_BYTES + 1);
    assert!(PreviewManifest::from_json_str(&too_big_json).is_err());
}

#[test]
fn static_first_html_works_without_js_and_omits_script_when_no_interactive_bundle() {
    let bundle = build_bundle(sample_input(true, None)).unwrap();
    let html = &bundle.index_html;

    // Pure HTML/CSS comparison controls for JS-disabled browsing.
    assert!(html.contains("id=\"view-side\" checked"));
    assert!(html.contains("id=\"view-head\""));
    assert!(html.contains("id=\"view-base\""));
    assert!(html.contains("id=\"view-diff\""));
    assert!(html.contains("id=\"vp-all\" checked"));
    assert!(html.contains("id=\"vp-0\""));
    assert!(html.contains("id=\"vp-1\""));
    assert!(html.contains("<details class=\"panel\" open>"));
    assert!(html.contains("<noscript>"));

    // Sandboxed iframes with strict CSP and no inline script/style.
    assert!(html.contains("<iframe sandbox=\"\" referrerpolicy=\"no-referrer\""));
    assert!(html.contains("http-equiv=\"Content-Security-Policy\""));
    assert!(!html.contains("'unsafe-inline'"));
    assert!(!html.contains("'unsafe-eval'"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<style"));
    assert!(!html.contains("data:application/wasm;base64"));

    // Recorded metadata & honest handoff framing present.
    assert!(html.contains("seeded-transcript-v1"));
    assert!(html.contains("inter-4.0+plex-mono"));
    assert!(html.contains("2026-06-01T12:00:00Z"));
    assert!(html.contains("tool-card-toggle"));
    assert!(html.contains("omitted inputs: 1, secure: 0"));
    assert!(html.contains("not universal zero-CLS hydration"));
    assert!(html.contains("0.50 px"));
    assert!(html.contains("unmeasured"));
}

#[test]
fn html_and_attribute_escaping_blocks_xss_and_strips_script_tags() {
    let payload = "<script>alert('xss')</script>\" onclick=\"evil()\" 'onmouseover='x";
    let mut input = sample_input(true, Some(sample_interactive(true, 64)));
    input.scenario.story = format!("story/{payload}");
    input.scenario.title = payload.to_owned();
    input.scenario.variant = Some(payload.to_owned());
    input.scenario.fixture_id = payload.to_owned();
    input.scenario.font_pack_id = payload.to_owned();
    input.scenario.virtual_clock = payload.to_owned();
    input.scenario.git.baseline_ref = Some(payload.to_owned());
    input.scenario.git.head_rev = Some(payload.to_owned());
    input.actions[0].target = Some(payload.to_owned());
    input.actions[0].detail = Some(payload.to_owned());
    input.handoff[0].note = payload.to_owned();
    input.notes = vec![payload.to_owned()];
    input.viewports[0].head_html =
        "<div><p>Safe text</p><SCRIPT type=\"text/javascript\">steal()</SCRIPT><p>After</p></div>"
            .to_owned();
    input.viewports[0].baseline_html =
        Some("<div><p>Base</p><script>unclosed_payload()".to_owned());

    let bundle = build_bundle(input).unwrap();
    let index = &bundle.index_html;

    assert!(
        !index.contains("<script>alert("),
        "raw <script> leaked into index.html"
    );
    assert!(
        !index.contains("\" onclick=\"evil()\""),
        "unescaped attribute quote leaked"
    );
    assert!(
        !index.contains("'onmouseover='x"),
        "unescaped single quote leaked"
    );
    assert!(index.contains("&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;"));

    let head_frame_path = &bundle.manifest.viewports[1].head_html;
    let head_frame = std::str::from_utf8(bundle.files.get(head_frame_path).unwrap()).unwrap();
    assert!(
        !head_frame.contains("steal()"),
        "script content leaked into head frame"
    );
    assert!(!head_frame.to_ascii_lowercase().contains("<script"));
    assert!(head_frame.contains("Safe text"));
    assert!(head_frame.contains("After"));

    let base_frame_path = bundle.manifest.viewports[1]
        .baseline_html
        .as_deref()
        .unwrap();
    let base_frame = std::str::from_utf8(bundle.files.get(base_frame_path).unwrap()).unwrap();
    assert!(
        !base_frame.contains("unclosed_payload"),
        "unclosed <script> leaked into frame"
    );
    assert!(base_frame.contains("Base"));
}

#[test]
fn interactive_on_demand_gating_jspi_fallback_and_oversized_warning() {
    let oversized_bytes = (RECOMMENDED_INTERACTIVE_WARN_BYTES as usize) + 64;
    let bundle = build_bundle(sample_input(
        true,
        Some(sample_interactive(true, oversized_bytes)),
    ))
    .unwrap();
    let spec = bundle
        .manifest
        .interactive
        .as_ref()
        .expect("interactive spec");
    assert!(spec.requires_jspi);
    assert!(spec.oversized_warning);
    assert!(bundle.manifest.diff.interactive_transfer_bytes > RECOMMENDED_INTERACTIVE_WARN_BYTES);
    assert!(
        bundle.manifest.diff.static_transfer_bytes < 64 * 1024,
        "static transfer must exclude on-demand interactive WASM"
    );

    let html = &bundle.index_html;
    assert!(html.contains("id=\"rune-try-interactive\" disabled>Try interactive"));
    assert!(html.contains("data-requires-jspi=\"true\""));
    assert!(html.contains("WebAssembly.Suspending"));
    assert!(html.contains("Chrome/Edge 137+"));
    assert!(html.contains("oversized (&gt; 2 MiB)"));
    assert!(html.contains(&format!(
        "<script defer src=\"{}\"></script>",
        spec.loader_js
    )));
    assert!(html.contains("'wasm-unsafe-eval'"));

    let loader_bytes = bundle.files.get(&spec.loader_js).expect("loader js file");
    let loader = std::str::from_utf8(loader_bytes).unwrap();
    assert!(loader.contains("WebAssembly.Suspending"));
    assert!(loader.contains("WebAssembly.promising"));
    assert!(loader.contains("protocol === \"file:\""));
    assert!(loader.contains("addEventListener(\"click\""));
    assert!(loader.contains("import(entryUrl)"));
    assert!(!loader.contains("innerHTML"));
}

#[test]
fn missing_baseline_and_missing_wasm_degrade_cleanly() {
    let bundle = build_bundle(sample_input(false, None)).unwrap();
    assert!(!bundle.manifest.diff.has_baseline);
    assert!(!bundle.manifest.capabilities.baseline_comparison);
    assert!(!bundle.manifest.capabilities.interactive_available);
    assert!(bundle.manifest.interactive.is_none());
    for vp in &bundle.manifest.viewports {
        assert!(vp.baseline_html.is_none());
        assert!(vp.baseline_css.is_none());
        assert!(vp.baseline_nodes.is_none());
    }
    assert!(bundle.index_html.contains("id=\"view-head\" checked"));
    assert!(!bundle.index_html.contains("id=\"view-side\""));
    assert!(
        !bundle
            .index_html
            .contains("class=\"frame-card frame-baseline\"")
    );
    assert!(bundle.index_html.contains("data-state=\"static-only\""));
    assert!(!bundle.index_html.contains("<script"));
}

#[test]
fn preview_mode_state_machine_enforces_explicit_capability_and_click_gating() {
    let bundle = build_bundle(sample_input(true, Some(sample_interactive(true, 64)))).unwrap();
    let spec = bundle.manifest.interactive.as_ref().unwrap();
    let mut mode = PreviewMode::StaticComparison { has_baseline: true };

    // Older browser missing JSPI stays in StaticFallback even if clicked.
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
    let click_effects = step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::RequestInteractive,
    );
    assert!(
        !click_effects
            .iter()
            .any(|e| matches!(e, PreviewEffect::FetchInteractiveEntry(_)))
    );

    // `file:` origin blocks module/WASM fetches cleanly.
    let file_origin = BrowserCapabilities {
        jspi: true,
        is_file_origin: true,
        ..no_jspi
    };
    step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::ProbeCapabilities(file_origin),
    );
    assert_eq!(
        mode,
        PreviewMode::StaticFallback {
            reason: FallbackReason::FileOriginBlocked
        }
    );

    // Missing graphics backend falls back cleanly.
    let no_gpu = BrowserCapabilities {
        jspi: true,
        webgpu: false,
        webgl2: false,
        ..no_jspi
    };
    step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::ProbeCapabilities(no_gpu),
    );
    assert_eq!(
        mode,
        PreviewMode::StaticFallback {
            reason: FallbackReason::MissingGraphicsBackend
        }
    );

    // Capable browser transitions to InteractiveReady without fetching WASM until requested.
    let capable = BrowserCapabilities {
        jspi: true,
        ..no_jspi
    };
    let ready_effects = step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::ProbeCapabilities(capable),
    );
    assert_eq!(ready_effects, vec![PreviewEffect::RenderStatic]);
    assert!(matches!(
        mode,
        PreviewMode::InteractiveReady {
            requires_jspi: true,
            ..
        }
    ));

    // Stale InteractiveLoaded before click is ignored.
    assert!(
        step_preview_mode(
            &mut mode,
            Some(spec),
            true,
            PreviewEvent::InteractiveLoaded {
                handoff_ms: Some(10)
            }
        )
        .is_empty()
    );

    // Explicit click fetches interactive entry, then completes, then returns to static.
    let fetch_effects = step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::RequestInteractive,
    );
    assert_eq!(
        fetch_effects,
        vec![PreviewEffect::FetchInteractiveEntry(spec.entry_js.clone())]
    );
    assert!(matches!(mode, PreviewMode::InteractiveLoading { .. }));

    let mount_effects = step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::InteractiveLoaded {
            handoff_ms: Some(24),
        },
    );
    assert_eq!(mount_effects, vec![PreviewEffect::MountInteractiveCanvas]);
    assert_eq!(
        mode,
        PreviewMode::InteractiveActive {
            entry_asset: spec.entry_js.clone(),
            handoff_ms: Some(24),
        }
    );

    let back_effects = step_preview_mode(&mut mode, Some(spec), true, PreviewEvent::ReturnToStatic);
    assert_eq!(
        back_effects,
        vec![
            PreviewEffect::DisposeInteractiveCanvas,
            PreviewEffect::RenderStatic
        ]
    );
    assert!(matches!(mode, PreviewMode::InteractiveReady { .. }));

    // Load failure transitions back to StaticFallback(LoadFailed).
    step_preview_mode(
        &mut mode,
        Some(spec),
        true,
        PreviewEvent::RequestInteractive,
    );
    let fail_effects =
        step_preview_mode(&mut mode, Some(spec), true, PreviewEvent::InteractiveFailed);
    assert_eq!(
        mode,
        PreviewMode::StaticFallback {
            reason: FallbackReason::LoadFailed
        }
    );
    assert!(fail_effects.contains(&PreviewEffect::ShowFallbackBanner(
        FallbackReason::LoadFailed
    )));
}

#[test]
fn disk_round_trip_and_tamper_detection() {
    let dir = TempDir::new("disk");
    let bundle = build_bundle(sample_input(true, None)).unwrap();
    write_bundle(dir.path(), &bundle).unwrap();

    assert!(dir.path().join("index.html").is_file());
    assert!(dir.path().join("manifest.json").is_file());

    let loaded = load_manifest(dir.path()).unwrap();
    assert_eq!(loaded, bundle.manifest);
    verify_bundle_assets(dir.path(), &loaded).unwrap();

    // Flipping one byte inside a hashed asset must fail verification.
    let target_rel = &loaded.assets[0].path;
    let target_name = target_rel.strip_prefix("assets/").unwrap();
    let target_path = dir.path().join("assets").join(target_name);
    let mut bytes = fs::read(&target_path).unwrap();
    bytes[0] ^= 0xff;
    fs::write(&target_path, bytes).unwrap();
    let err = verify_bundle_assets(dir.path(), &loaded).unwrap_err();
    assert!(
        err.contains("blake3 digest mismatch"),
        "unexpected error: {err}"
    );
}

#[test]
fn capture_app_preserves_wide_only_nodes_across_more_than_six_widths() {
    fn view(label: &&'static str, cx: &mut crate::Cx<&'static str>) -> crate::El {
        let width = cx.window_size().0;
        let mut root = crate::el()
            .key("root")
            .size(width, 200.0)
            .child(crate::text(*label).key("title"));
        if width >= 900.0 {
            root = root.child(crate::text("desktop-only-sidebar").key("sidebar"));
        }
        root
    }

    let widths = [320, 480, 640, 768, 960, 1120, 1280];
    let spec_base = AppSpec::new("story", (320.0, 200.0), || "before-heading", view);
    let spec_head = AppSpec::new("story", (320.0, 200.0), || "after-heading", view);

    let baseline = capture_app(
        crate::App::new(spec_base),
        None,
        &widths,
        Some(200),
        2.0,
        PreviewTheme::Dark,
    )
    .unwrap();
    let head = capture_app(
        crate::App::new(spec_head),
        None,
        &widths,
        Some(200),
        2.0,
        PreviewTheme::Dark,
    )
    .unwrap();

    assert_eq!(head.viewports.len(), 7);
    assert!(!head.viewports[0].html.contains("desktop-only-sidebar"));
    assert!(head.viewports[6].html.contains("desktop-only-sidebar"));

    let mut opts = CaptureOptions::new("layout/responsive-sidebar");
    opts.widths = widths.to_vec();
    let bundle = build_story_bundle(opts, head, Some(baseline), None).unwrap();
    assert_eq!(bundle.manifest.viewport_widths, widths.to_vec());
    assert_eq!(bundle.manifest.diff.changed_viewports, 7);
}

#[test]
fn parse_action_script_supports_array_and_events_object() {
    let arr = r#"[{"t": 0.0, "mark": "ready"}, {"t": 0.5, "click": true, "target": "expand", "x": 120, "y": 48}]"#;
    let steps = parse_action_script_json(arr).unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].kind, "mark");
    assert_eq!(steps[1].kind, "click");
    assert_eq!(steps[1].target.as_deref(), Some("expand"));
    assert_eq!(steps[1].detail.as_deref(), Some("(120, 48)"));

    let obj = r#"{"events": [{"t": 1.25, "text": "hello"}]}"#;
    let steps_obj = parse_action_script_json(obj).unwrap();
    assert_eq!(steps_obj.len(), 1);
    assert_eq!(steps_obj[0].kind, "text");

    assert!(parse_action_script_json(r#"[{"t": -1.0, "mark": "bad"}]"#).is_err());
    assert!(parse_action_script_json(r#"[{"t": 999999.0, "mark": "bad"}]"#).is_err());
    assert!(parse_action_script_json(r#"{"nope": []}"#).is_err());
}
