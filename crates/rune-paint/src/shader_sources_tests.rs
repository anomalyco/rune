#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::shader_consts_tests::sources_tests::{LoadedShaders, SHADER_FILES, canonical_crate_for, load_shaders};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rune-paint-shader-sources-{label}-{}",
            std::process::id()
        ));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir).ok();
        }
        fs::create_dir_all(&dir)
            .unwrap_or_else(|e| panic!("create temp dir {}: {e}", dir.display()));
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = fs::remove_dir_all(&self.0).ok();
        }
    }
}

fn shader_texts(loaded: &LoadedShaders) -> [(&'static str, &str); 6] {
    [
        ("clip.wgsl", &loaded.clip),
        ("shader.wgsl", &loaded.shader),
        ("outline.wgsl", &loaded.outline),
        ("layer_blur.wgsl", &loaded.layer_blur),
        ("backdrop_blur.wgsl", &loaded.backdrop_blur),
        ("backdrop_composite.wgsl", &loaded.backdrop_composite),
    ]
}

fn copy_local_shaders(dst_shaders_dir: &Path) {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::create_dir_all(dst_shaders_dir)
        .unwrap_or_else(|e| panic!("create {}: {e}", dst_shaders_dir.display()));
    for name in SHADER_FILES {
        let src = manifest_dir.join("shaders").join(name);
        let dst = dst_shaders_dir.join(name);
        fs::copy(&src, &dst)
            .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src.display(), dst.display()));
    }
}

fn read_lf(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn crate_local_shaders_load_and_match_rune_render() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let loaded = load_shaders(manifest_dir).expect("crate-local shaders should load");

    for (name, text) in shader_texts(&loaded) {
        assert!(!text.is_empty(), "{name} should not be empty");
        assert!(!text.contains("\r\n"), "{name} should be LF-normalized");
        assert!(
            loaded.rerun_paths.contains(&format!("shaders/{name}")),
            "missing rerun path for shaders/{name}"
        );
    }

    for (name, text) in shader_texts(&loaded) {
        let owner = canonical_crate_for(name);
        let workspace_render = manifest_dir.join(format!("../{owner}/src/shaders"));
        if workspace_render.is_dir() {
            let canonical = read_lf(&workspace_render.join(name));
            assert_eq!(
                text, canonical,
                "crates/rune-paint/shaders/{name} must match crates/{owner}/src/shaders/{name}"
            );
            assert!(
                loaded
                    .rerun_paths
                    .contains(&format!("../{owner}/src/shaders/{name}")),
                "missing workspace rerun path for {name}"
            );
        }
    }
}

#[test]
fn versioned_vendor_layout_builds_without_unversioned_sibling() {
    let tmp = TempDir::new("versioned-vendor");
    let paint_dir = tmp.path().join("rune-paint-0.0.1");
    let render_dir = tmp.path().join("rune-render-core-0.0.1/src/shaders");
    copy_local_shaders(&paint_dir.join("shaders"));
    copy_local_shaders(&render_dir);

    let loaded =
        load_shaders(&paint_dir).expect("versioned vendor layout must load crate-local shaders");
    for (name, text) in shader_texts(&loaded) {
        assert_eq!(text, read_lf(&paint_dir.join("shaders").join(name)));
    }
    let expected_reruns: Vec<String> = SHADER_FILES.iter().map(|n| format!("shaders/{n}")).collect();
    assert_eq!(loaded.rerun_paths, expected_reruns);
}

#[test]
fn standalone_vendored_rune_paint_builds_without_any_rune_render_sibling() {
    let tmp = TempDir::new("standalone");
    let paint_dir = tmp.path().join("rune-paint");
    copy_local_shaders(&paint_dir.join("shaders"));

    let loaded =
        load_shaders(&paint_dir).expect("standalone rune-paint must load crate-local shaders");
    for (name, text) in shader_texts(&loaded) {
        assert_eq!(text, read_lf(&paint_dir.join("shaders").join(name)));
    }
    let expected_reruns: Vec<String> = SHADER_FILES.iter().map(|n| format!("shaders/{n}")).collect();
    assert_eq!(loaded.rerun_paths, expected_reruns);
}

#[test]
fn workspace_drift_is_rejected_with_sync_diagnostic() {
    let tmp = TempDir::new("workspace-drift");
    let paint_dir = tmp.path().join("rune-paint");
    copy_local_shaders(&paint_dir.join("shaders"));
    copy_local_shaders(&tmp.path().join("rune-render-core/src/shaders"));
    copy_local_shaders(&tmp.path().join("rune-render-fx/src/shaders"));

    let drifted = paint_dir.join("shaders/outline.wgsl");
    let mut text = read_lf(&drifted);
    text.push_str("\n// drifted\n");
    fs::write(&drifted, text).expect("write drifted shader");

    let err = load_shaders(&paint_dir).expect_err("workspace shader drift must fail");
    assert!(
        err.contains("crates/rune-paint/shaders/outline.wgsl"),
        "unexpected error: {err}"
    );
    assert!(
        err.contains("crates/rune-render-core/src/shaders/outline.wgsl"),
        "unexpected error: {err}"
    );
    assert!(
        err.contains(
            "copy crates/rune-render-core/src/shaders/outline.wgsl to crates/rune-paint/shaders/outline.wgsl"
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn missing_local_shader_names_expected_file_and_folder() {
    let tmp = TempDir::new("missing-local");
    let paint_dir = tmp.path().join("rune-paint");
    copy_local_shaders(&paint_dir.join("shaders"));
    copy_local_shaders(&tmp.path().join("rune-render-core/src/shaders"));
    copy_local_shaders(&tmp.path().join("rune-render-fx/src/shaders"));
    fs::remove_file(paint_dir.join("shaders/layer_blur.wgsl")).expect("remove local shader");

    let err = load_shaders(&paint_dir)
        .expect_err("missing crate-local shader must fail without falling back to rune-render-core/fx");
    assert!(err.contains("layer_blur.wgsl"), "unexpected error: {err}");
    assert!(err.contains("shaders"), "unexpected error: {err}");

    let empty_paint = tmp.path().join("empty-rune-paint");
    fs::create_dir_all(&empty_paint).expect("create empty crate dir");
    let err = load_shaders(&empty_paint).expect_err("missing shaders folder must fail");
    assert!(err.contains("clip.wgsl"), "unexpected error: {err}");
    assert!(err.contains("shaders"), "unexpected error: {err}");
}

#[test]
fn missing_workspace_sibling_shader_fails_parity() {
    let tmp = TempDir::new("missing-workspace-sibling");
    let paint_dir = tmp.path().join("rune-paint");
    let fx_dir = tmp.path().join("rune-render-fx/src/shaders");
    copy_local_shaders(&paint_dir.join("shaders"));
    copy_local_shaders(&tmp.path().join("rune-render-core/src/shaders"));
    copy_local_shaders(&fx_dir);
    fs::remove_file(fx_dir.join("backdrop_blur.wgsl"))
        .expect("remove workspace sibling shader");

    let err = load_shaders(&paint_dir)
        .expect_err("missing shader in existing ../rune-render-fx/src/shaders must fail parity");
    assert!(err.contains("backdrop_blur.wgsl"), "unexpected error: {err}");
    assert!(err.contains("rune-render-fx"), "unexpected error: {err}");
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn extract_quoted_arg<'a>(line: &'a str, needle: &str) -> Option<&'a str> {
    let idx = line.find(needle)?;
    if idx > 0 {
        let prev = line.as_bytes()[idx - 1];
        if prev == b'"' || prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let after = line[idx + needle.len()..].trim_start();
    let rest = after.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn resolve_relative_within(root: &Path, base_dir: &Path, rel: &str) -> Option<PathBuf> {
    let rel_base = base_dir.strip_prefix(root).ok()?;
    let mut stack: Vec<OsString> = Vec::new();
    for comp in rel_base.components().chain(Path::new(rel).components()) {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => stack.push(seg.to_os_string()),
            Component::ParentDir => {
                stack.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(stack.into_iter().collect())
}

#[test]
fn src_and_build_includes_stay_within_crate_root() {
    const DIRECTIVES: [&str; 4] = ["include_str!(", "include_bytes!(", "include!(", "#[path = "];

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(
        !manifest_dir.join("build.rs").exists(),
        "rune-paint/build.rs was retired in favor of checked-in src/shader_consts.rs"
    );
    assert!(
        !manifest_dir.join("build").exists(),
        "rune-paint/build/ was retired in favor of test-only shader_consts_tests"
    );
    let mut files = Vec::new();
    collect_rs_files(&manifest_dir.join("src"), &mut files);

    for file in files {
        let src = read_lf(&file);
        let base_dir = file.parent().expect("source file has parent dir");
        let is_build_rs = file == manifest_dir.join("build.rs");

        for (idx, raw) in src.lines().enumerate() {
            let line = raw.trim();
            if line.starts_with("//") {
                continue;
            }
            if is_build_rs {
                assert!(
                    !line.contains("../"),
                    "build.rs:{} must not reference parent directories: {line}",
                    idx + 1
                );
            }
            for directive in DIRECTIVES {
                let Some(rel) = extract_quoted_arg(line, directive) else {
                    continue;
                };
                let resolved = resolve_relative_within(manifest_dir, base_dir, rel)
                    .unwrap_or_else(|| {
                        panic!(
                            "{}:{} escapes crate root via `{directive}\"{rel}\"`",
                            file.display(),
                            idx + 1
                        )
                    });
                assert!(
                    manifest_dir.join(&resolved).is_file(),
                    "{}:{} references missing crate-local file `{}`",
                    file.display(),
                    idx + 1,
                    resolved.display()
                );
            }
        }
    }
}
