use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::args::{Command, PreviewArgs, help_text, parse};

use super::*;

static CLI_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = CLI_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-preview-{tag}-{}-{id}",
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

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn parses_preview_story_flags_and_rejects_invalid_inputs() {
    let cmd = parse(&svec(&[
        "rune",
        "preview",
        "--story",
        "transcript/expand-tool",
        "--baseline",
        "base-dir",
        "--head",
        "head-dir",
        "--width",
        "360",
        "--width=768,1280",
        "--height",
        "640",
        "--scale",
        "1.5",
        "--theme",
        "light",
        "--out",
        "out-preview",
        "--interactive",
        "wasm-dir",
        "--requires-jspi",
        "--webgl2",
        "--font-pack",
        "inter-4",
        "--fixture",
        "fixture-a",
        "--seed",
        "99",
        "--clock",
        "2026-06-01T00:00:00Z",
        "--script",
        "actions.json",
        "--base-rev",
        "aaaaaaa",
        "--head-rev",
        "bbbbbbb",
        "--handoff-displacement",
        "1.25",
        "--no-git",
        "--force",
        "--json",
    ]))
    .unwrap();

    match cmd {
        Command::Preview(p) => {
            assert_eq!(p.story.as_deref(), Some("transcript/expand-tool"));
            assert_eq!(p.baseline, Some(PathBuf::from("base-dir")));
            assert_eq!(p.head, Some(PathBuf::from("head-dir")));
            assert_eq!(p.widths, vec![360, 768, 1280]);
            assert_eq!(p.height, Some(640));
            assert_eq!(p.scale.as_deref(), Some("1.5"));
            assert_eq!(p.theme.as_deref(), Some("light"));
            assert_eq!(p.out, Some(PathBuf::from("out-preview")));
            assert_eq!(p.interactive, Some(PathBuf::from("wasm-dir")));
            assert!(p.requires_jspi);
            assert!(p.webgl2);
            assert_eq!(p.font_pack.as_deref(), Some("inter-4"));
            assert_eq!(p.fixture.as_deref(), Some("fixture-a"));
            assert_eq!(p.seed, 99);
            assert_eq!(p.clock.as_deref(), Some("2026-06-01T00:00:00Z"));
            assert_eq!(p.script, Some(PathBuf::from("actions.json")));
            assert_eq!(p.base_rev.as_deref(), Some("aaaaaaa"));
            assert_eq!(p.head_rev.as_deref(), Some("bbbbbbb"));
            assert_eq!(p.handoff_displacement.as_deref(), Some("1.25"));
            assert!(p.no_git);
            assert!(p.force);
            assert!(p.json);
        }
        other => panic!("expected Preview, got {other:?}"),
    }

    assert_eq!(
        parse(&svec(&["rune", "preview", "--help"])).unwrap(),
        Command::Help(Some("preview".to_owned()))
    );
    assert!(help_text(Some("preview")).contains("--story <name>"));
    assert!(help_text(None).contains("preview"));

    let verify = parse(&svec(&["rune", "preview", "--verify", "dist/preview"])).unwrap();
    assert_eq!(
        verify,
        Command::Preview(PreviewArgs {
            verify: Some(PathBuf::from("dist/preview")),
            ..PreviewArgs::default()
        })
    );
    assert!(parse(&svec(&["rune", "preview"])).is_err());
    assert!(parse(&svec(&["rune", "preview", "--story", "   "])).is_err());
    assert!(parse(&svec(&["rune", "preview", "--story", "s", "--width", "0"])).is_err());
    assert!(
        parse(&svec(&[
            "rune", "preview", "--story", "s", "--width", "abc"
        ]))
        .is_err()
    );
    assert!(parse(&svec(&["rune", "preview", "--story", "s", "--height", "0"])).is_err());
    assert!(parse(&svec(&["rune", "preview", "--story", "s", "--scale", "0"])).is_err());
    assert!(
        parse(&svec(&[
            "rune", "preview", "--story", "s", "--scale", "NaN"
        ]))
        .is_err()
    );
    assert!(
        parse(&svec(&[
            "rune", "preview", "--story", "s", "--theme", "sepia"
        ]))
        .is_err()
    );
    assert!(parse(&svec(&["rune", "preview", "--story", "s", "--seed", "-1"])).is_err());
    assert!(
        parse(&svec(&[
            "rune",
            "preview",
            "--story",
            "s",
            "--handoff-displacement",
            "-0.5"
        ]))
        .is_err()
    );
    assert!(parse(&svec(&["rune", "preview", "--verify", "d", "--story", "s"])).is_err());
    assert!(parse(&svec(&["rune", "preview", "--story", "s", "--bogus"])).is_err());
}

#[test]
fn pipeline_state_machine_skips_absent_optional_stages() {
    let minimal = PipelinePlan {
        has_baseline: false,
        has_script: false,
        has_interactive: false,
    };
    let mut stage = PipelineStage::ValidatingInput;
    assert_eq!(
        step_pipeline(&mut stage, minimal, PipelineEvent::InputValidated),
        Some(PipelineEffect::AcquireHead)
    );
    assert_eq!(
        step_pipeline(&mut stage, minimal, PipelineEvent::HeadAcquired),
        Some(PipelineEffect::BuildBundle)
    );
    assert_eq!(
        step_pipeline(
            &mut stage,
            minimal,
            PipelineEvent::BundleBuilt {
                out_dir: PathBuf::from("out"),
            }
        ),
        Some(PipelineEffect::WriteBundle(PathBuf::from("out")))
    );
    assert_eq!(
        step_pipeline(&mut stage, minimal, PipelineEvent::BundleWritten),
        Some(PipelineEffect::EmitSummary(PathBuf::from("out")))
    );
    assert_eq!(
        stage,
        PipelineStage::Complete {
            out_dir: PathBuf::from("out"),
        }
    );

    let full = PipelinePlan {
        has_baseline: true,
        has_script: true,
        has_interactive: true,
    };
    let mut full_stage = PipelineStage::ValidatingInput;
    assert_eq!(
        step_pipeline(&mut full_stage, full, PipelineEvent::InputValidated),
        Some(PipelineEffect::AcquireHead)
    );
    assert_eq!(
        step_pipeline(&mut full_stage, full, PipelineEvent::HeadAcquired),
        Some(PipelineEffect::AcquireBaseline)
    );
    assert_eq!(
        step_pipeline(&mut full_stage, full, PipelineEvent::BaselineAcquired),
        Some(PipelineEffect::LoadActions)
    );
    assert_eq!(
        step_pipeline(&mut full_stage, full, PipelineEvent::ActionsLoaded),
        Some(PipelineEffect::LoadInteractive)
    );
    assert_eq!(
        step_pipeline(&mut full_stage, full, PipelineEvent::InteractiveLoaded),
        Some(PipelineEffect::BuildBundle)
    );
    assert_eq!(
        step_pipeline(
            &mut full_stage,
            full,
            PipelineEvent::Fail("boom".to_owned())
        ),
        Some(PipelineEffect::Abort("boom".to_owned()))
    );
    assert_eq!(
        full_stage,
        PipelineStage::Failed {
            message: "boom".to_owned(),
        }
    );
}

#[test]
fn cli_chains_baseline_preserves_snippets_and_rejects_disjoint_widths() {
    let tmp = TempDir::new("e2e");
    let base_cap = tmp.path().join("base-cap");
    let head_cap = tmp.path().join("head-cap");
    let wasm_dir = tmp.path().join("wasm");
    let snippet_dir = wasm_dir
        .join("snippets")
        .join("rune-deadbeef")
        .join("src")
        .join("platform")
        .join("web");
    let base_bundle = tmp.path().join("base-bundle");
    let pr_bundle = tmp.path().join("pr-bundle");
    let script_path = tmp.path().join("script.json");

    fs::create_dir_all(&base_cap).unwrap();
    fs::create_dir_all(&head_cap).unwrap();
    fs::create_dir_all(&snippet_dir).unwrap();

    fs::write(
        base_cap.join("w360.html"),
        "<!doctype html><html><head><style data-rune-static>.a0{color:#111}</style></head><body><div data-rune-static><p>Collapsed</p></div></body></html>",
    )
    .unwrap();
    fs::write(
        base_cap.join("w1024.html"),
        "<!doctype html><html><head><style data-rune-static>.a0{color:#111}</style></head><body><div data-rune-static><p>Desktop unchanged</p></div></body></html>",
    )
    .unwrap();

    run(&PreviewArgs {
        story: Some("transcript/tool-card".to_owned()),
        head: Some(base_cap),
        out: Some(base_bundle.clone()),
        head_rev: Some("111111111111".to_owned()),
        head_ref: Some("dev".to_owned()),
        no_git: true,
        ..PreviewArgs::default()
    })
    .unwrap();

    fs::write(
        head_cap.join("w360.html"),
        "<!doctype html><html><head><style data-rune-static>.a0{color:#222}</style></head><body><div data-rune-static><p>Expanded</p><scr<script></script>ipt>alert(1)</script></div></body></html>",
    )
    .unwrap();
    fs::write(
        head_cap.join("w1024.html"),
        "<!doctype html><html><head><style data-rune-static>.a0{color:#111}</style></head><body><div data-rune-static><p>Desktop unchanged</p></div></body></html>",
    )
    .unwrap();
    fs::write(&script_path, r#"[{"t": 0.1, "key": "expand-btn"}]"#).unwrap();
    fs::write(wasm_dir.join("story_bg.wasm"), b"\0asm\x01\0\0\0").unwrap();
    fs::write(
        wasm_dir.join("story.js"),
        b"import { run } from './snippets/rune-deadbeef/src/platform/web/bridge.js';\nexport default async function init() { return run(); }\n",
    )
    .unwrap();
    fs::write(
        snippet_dir.join("bridge.js"),
        b"export function run() { return 1; }\n",
    )
    .unwrap();

    run(&PreviewArgs {
        story: Some("transcript/tool-card".to_owned()),
        head: Some(head_cap.clone()),
        baseline: Some(base_bundle.clone()),
        out: Some(pr_bundle.clone()),
        interactive: Some(wasm_dir),
        requires_jspi: true,
        webgl2: true,
        script: Some(script_path),
        seed: 7,
        clock: Some("2026-06-02T09:30:00Z".to_owned()),
        head_rev: Some("222222222222".to_owned()),
        head_ref: Some("pr/42".to_owned()),
        no_git: true,
        ..PreviewArgs::default()
    })
    .unwrap();

    let pr_manifest = load_manifest(&pr_bundle).unwrap();
    verify_bundle_assets(&pr_bundle, &pr_manifest).unwrap();
    assert!(pr_manifest.diff.has_baseline);
    assert_eq!(pr_manifest.diff.changed_viewports, 1);
    assert_eq!(pr_manifest.diff.identical_viewports, 1);
    assert_eq!(pr_manifest.actions[0].kind, "tap");
    assert_eq!(pr_manifest.actions[0].target.as_deref(), Some("expand-btn"));

    // Verify nested `snippets/.../bridge.js` was preserved intact on disk beside `story.js`.
    let inter = pr_manifest.interactive.as_ref().unwrap();
    let tree_dir = inter.entry_js.strip_suffix("/story.js").unwrap();
    let snippet_rel = format!("{tree_dir}/snippets/rune-deadbeef/src/platform/web/bridge.js");
    assert!(
        pr_manifest.assets.iter().any(|a| a.path == snippet_rel),
        "missing snippet asset {snippet_rel}"
    );
    let on_disk = fs_safe::check_no_symlink_within(&pr_bundle, &snippet_rel).unwrap();
    assert!(on_disk.is_file());

    // Disjoint baseline widths must return an explicit error instead of silent head-only fallback.
    let disjoint_head = tmp.path().join("disjoint-head");
    fs::create_dir_all(&disjoint_head).unwrap();
    fs::write(disjoint_head.join("w800.html"), "<div>800px only</div>").unwrap();
    let err = run(&PreviewArgs {
        story: Some("transcript/tool-card".to_owned()),
        head: Some(disjoint_head),
        baseline: Some(base_bundle),
        out: Some(tmp.path().join("disjoint-out")),
        no_git: true,
        ..PreviewArgs::default()
    })
    .unwrap_err();
    assert!(
        err.message.contains("no matching viewport widths"),
        "unexpected error: {}",
        err.message
    );

    // Non-empty unrelated output directory refuses overwrite without `--force`.
    let occupied = tmp.path().join("occupied");
    fs::create_dir_all(&occupied).unwrap();
    fs::write(occupied.join("keep.txt"), "important").unwrap();
    let occ_err = run(&PreviewArgs {
        story: Some("s".to_owned()),
        head: Some(head_cap),
        out: Some(occupied),
        no_git: true,
        ..PreviewArgs::default()
    })
    .unwrap_err();
    assert!(
        occ_err.message.contains("--force"),
        "unexpected error: {}",
        occ_err.message
    );
}

#[test]
fn html_export_flags_target_scene_per_width() {
    let flags = build_html_export_flags(
        "MyScene",
        Path::new("out/w640.html"),
        640,
        480,
        2.0,
        PreviewTheme::Light,
    );
    assert_eq!(
        flags,
        svec(&[
            "--scene",
            "MyScene",
            "--html",
            "out/w640.html",
            "--size",
            "640x480",
            "--scale",
            "2",
            "--theme",
            "light",
        ])
    );
}
