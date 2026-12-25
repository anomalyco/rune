use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::watch::{ArcSnapshot, FileCache, Snapshot, scan_sources_arc};

use super::hot::{ChangeDecision, HotSnapshotState, classify_change, classify_change_arc};
use super::mirror::{
    ProjectLayout, discover_layout, resolve_package_crate_key, resolve_package_crate_key_map,
    scan_layout_changes, sync_generated_lockfile, sync_generated_lockfile_map, sync_mirror,
    sync_mirror_map, touch_bin_entries, touch_bin_entries_map,
};
use super::*;

fn svec(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

static DEV_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct DevTempDir(PathBuf);

impl DevTempDir {
    fn new(tag: &str) -> Self {
        let id = DEV_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-dev-test-{tag}-{}-{id}",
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

impl Drop for DevTempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn snap(entries: &[(&str, &str)]) -> Snapshot {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.as_bytes().to_vec()))
        .collect()
}

fn arc_snap(entries: &[(&str, &str)]) -> ArcSnapshot {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), Arc::<[u8]>::from(v.as_bytes())))
        .collect()
}

fn hot() -> SelectedMode {
    SelectedMode::Hot {
        dx_path: PathBuf::from("dx"),
        windows_opt_in_notice: false,
    }
}

/// What dx 0.7 does with `--args`: splits on whitespace, unquoting nothing.
fn dx_split(arg: &str) -> Vec<String> {
    arg.strip_prefix("--args=")
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

#[test]
fn arguments_dx_can_split_pass_through_hot_mode_as_given() {
    let args = svec(&[
        "--scene",
        "on",
        "--name=it's",
        "\"quoted\"",
        "a'b\"c",
        "--path=dir/x,y",
    ]);
    assert_eq!(hot::dx_unsplittable_arg(&args), None);
    for requested in [DevMode::Auto, DevMode::Hot] {
        assert_eq!(fit_app_args(hot(), requested, &args), Ok(hot()));
    }
    assert_eq!(fit_app_args(hot(), DevMode::Hot, &[]), Ok(hot()));
    let joined = format!("--args={}", args.join(" "));
    assert_eq!(
        dx_split(&joined),
        args,
        "dx hands each one to the app unchanged, quotes and all"
    );
}

#[test]
fn an_argument_with_whitespace_or_none_is_refused_or_restarts() {
    for (args, bad) in [
        (svec(&["--title", "two words"]), "two words"),
        (svec(&["--tab=a\tb"]), "--tab=a\tb"),
        (svec(&["--empty", ""]), ""),
        (svec(&["line\nbreak"]), "line\nbreak"),
    ] {
        assert_eq!(hot::dx_unsplittable_arg(&args), Some(bad));
        let joined = format!("--args={}", args.join(" "));
        assert_ne!(dx_split(&joined), args, "dx would corrupt {bad:?}");
        let err = fit_app_args(hot(), DevMode::Hot, &args).unwrap_err();
        assert!(
            err.message.contains(&format!("{bad:?}")) && err.message.contains("--mode restart"),
            "{}",
            err.message
        );
        match fit_app_args(hot(), DevMode::Auto, &args) {
            Ok(SelectedMode::Restart {
                reason: Some(reason),
            }) => assert!(reason.contains("watch-and-restart"), "{reason}"),
            other => panic!("auto mode with {bad:?}: {other:?}"),
        }
    }
}

#[test]
fn restart_mode_takes_any_argument() {
    let args = svec(&["two words", ""]);
    for reason in [None, Some("no dx".to_string())] {
        let restart = SelectedMode::Restart { reason };
        for requested in [DevMode::Auto, DevMode::Restart] {
            assert_eq!(
                fit_app_args(restart.clone(), requested, &args),
                Ok(restart.clone())
            );
        }
    }
}

#[test]
fn cdylib_mode_requires_explicit_opt_in_and_preserves_dual_target_auto_compat() {
    let ready = DxStatus::Ready {
        path: PathBuf::from("/usr/local/bin/dx"),
        version: "dioxus 0.7.10".to_string(),
    };

    // Merely having `[lib] crate-type = ["cdylib"]` WITHOUT opt-in must NOT hijack DevMode::Auto
    // (preserves dual-target examples like `examples/kit-gallery`).
    assert_eq!(
        select_mode_with_cdylib(DevMode::Auto, false, true, Some("kit_gallery"), false, &ready)
            .unwrap(),
        SelectedMode::Hot {
            dx_path: PathBuf::from("/usr/local/bin/dx"),
            windows_opt_in_notice: false,
        }
    );
    assert!(matches!(
        select_mode_with_cdylib(DevMode::Auto, true, true, Some("kit_gallery"), false, &ready)
            .unwrap(),
        SelectedMode::Restart { reason: Some(_) }
    ));

    // Explicit `[package.metadata.rune] hot = "cdylib"` opt-in selects Cdylib in Auto on Windows,
    // macOS, and Linux even when dx is missing.
    for is_windows in [true, false] {
        for has_hot in [true, false] {
            for dx in [&DxStatus::Missing, &ready] {
                assert_eq!(
                    select_mode_with_cdylib(
                        DevMode::Auto,
                        is_windows,
                        has_hot,
                        Some("my_views"),
                        true,
                        dx,
                    )
                    .unwrap(),
                    SelectedMode::Cdylib {
                        lib_name: "my_views".to_string(),
                    }
                );
            }
        }
    }

    // Explicit --cdylib / --mode cdylib succeeds whenever a cdylib target exists (even without
    // metadata opt-in) and errors clearly when no cdylib target is configured.
    assert_eq!(
        select_mode_with_cdylib(
            DevMode::Cdylib,
            true,
            false,
            Some("my_views"),
            false,
            &DxStatus::Missing,
        )
        .unwrap(),
        SelectedMode::Cdylib {
            lib_name: "my_views".to_string(),
        }
    );
    let err =
        select_mode_with_cdylib(DevMode::Cdylib, false, true, None, true, &ready).unwrap_err();
    assert!(err.message.contains("cdylib"), "{}", err.message);
}

#[test]
fn cdylib_mode_preserves_arbitrary_app_args_and_cli_flags_parse() {
    let cdylib = SelectedMode::Cdylib {
        lib_name: "my_views".to_string(),
    };
    let args = svec(&["--title", "two words", ""]);
    for requested in [DevMode::Auto, DevMode::Cdylib] {
        assert_eq!(
            fit_app_args(cdylib.clone(), requested, &args),
            Ok(cdylib.clone())
        );
    }

    let parsed_flag = crate::args::parse(&svec(&["rune", "dev", "--cdylib"])).unwrap();
    match parsed_flag {
        crate::args::Command::Dev(dev) => assert_eq!(dev.mode, Some(DevMode::Cdylib)),
        other => panic!("expected Dev, got {other:?}"),
    }

    let parsed_mode = crate::args::parse(&svec(&["rune", "dev", "--mode", "cdylib"])).unwrap();
    match parsed_mode {
        crate::args::Command::Dev(dev) => assert_eq!(dev.mode, Some(DevMode::Cdylib)),
        other => panic!("expected Dev, got {other:?}"),
    }

    assert!(crate::args::parse(&svec(&["rune", "dev", "--cdylib=true"])).is_err());
}

#[test]
fn classify_change_ignores_external_path_dep_sources_in_guard() {
    let globs = svec(&["src/**/*.rs"]);
    let theme_before = "pub const ACCENT_HEX: u32 = 0x1264A3; pub const MAX_ITEMS: usize = 8;";
    let before = snap(&[
        ("external/app/Cargo.toml", "[package]\nname = \"app\"\n"),
        ("external/app/src/theme.rs", theme_before),
        (
            "external/app/src/state.rs",
            "pub struct State { pub items: [u8; crate::theme::MAX_ITEMS] }",
        ),
        ("external/rune/Cargo.toml", "[package]\nname = \"rune\"\n"),
        (
            "external/rune/src/lib.rs",
            "pub struct DepPin { pub raw: [u8; ACCENT_HEX] }",
        ),
        ("external/rune/src/broken.rs", "pub fn broken( {"),
        (
            "external/app-shared/Cargo.toml",
            "[package]\nname = \"app-shared\"\n",
        ),
        (
            "external/app-shared/src/lib.rs",
            "pub struct DepPin { pub raw: [u8; ACCENT_HEX] } pub fn unclosed( {",
        ),
        (
            "external/app_extra/src/lib.rs",
            "pub struct DepPin { pub raw: [u8; ACCENT_HEX] }",
        ),
    ]);

    let mut after_accent = before.clone();
    after_accent.insert(
        "external/app/src/theme.rs".to_string(),
        theme_before.replace("0x1264A3", "0xFF5500").into_bytes(),
    );
    assert_eq!(
        classify_change("external/app", &globs, &before, &after_accent),
        Some(ChangeDecision::Patch {
            files: svec(&["external/app/src/theme.rs"]),
        })
    );

    let mut after_pinned = before.clone();
    after_pinned.insert(
        "external/app/src/theme.rs".to_string(),
        theme_before.replace("= 8;", "= 16;").into_bytes(),
    );
    assert!(matches!(
        classify_change("external/app", &globs, &before, &after_pinned),
        Some(ChangeDecision::Restart { .. })
    ));
}

#[test]
fn classify_change_excludes_nested_subcrates_under_root_app_crate() {
    let globs = svec(&["**/*.rs"]);
    let theme_before = "pub const ACCENT_HEX: u32 = 0x1264A3;";
    let before = snap(&[
        ("external/Cargo.toml", "[package]\nname = \"root-app\"\n"),
        ("external/src/theme.rs", theme_before),
        (
            "external/macros/Cargo.toml",
            "[package]\nname = \"macros\"\n",
        ),
        (
            "external/macros/src/lib.rs",
            "pub struct DepPin { pub raw: [u8; ACCENT_HEX] }",
        ),
        (
            "external/macros-extra/helper.rs",
            "pub fn helper() -> u32 { crate::theme::ACCENT_HEX }",
        ),
        (
            "external/vendor/rune/Cargo.toml",
            "[workspace]\nmembers = [\"crates/rune\"]\n",
        ),
        (
            "external/vendor/rune/crates/rune/Cargo.toml",
            "[package]\nname = \"rune\"\n",
        ),
        (
            "external/vendor/rune/crates/rune/src/lib.rs",
            "pub fn broken( {",
        ),
    ]);

    let mut after_theme = before.clone();
    after_theme.insert(
        "external/src/theme.rs".to_string(),
        theme_before.replace("0x1264A3", "0x22AA44").into_bytes(),
    );
    assert_eq!(
        classify_change("external", &globs, &before, &after_theme),
        Some(ChangeDecision::Patch {
            files: svec(&["external/src/theme.rs"]),
        })
    );

    let mut after_sibling = before.clone();
    after_sibling.insert(
        "external/macros-extra/helper.rs".to_string(),
        b"pub fn helper() -> u32 { 1 }".to_vec(),
    );
    assert_eq!(
        classify_change("external", &globs, &before, &after_sibling),
        Some(ChangeDecision::Patch {
            files: svec(&["external/macros-extra/helper.rs"]),
        })
    );

    for nested_key in [
        "external/macros/src/lib.rs",
        "external/vendor/rune/crates/rune/src/lib.rs",
    ] {
        let mut after_nested = before.clone();
        after_nested.insert(
            nested_key.to_string(),
            b"pub fn changed() -> u32 { 2 }".to_vec(),
        );
        assert!(matches!(
            classify_change("external", &globs, &before, &after_nested),
            Some(ChangeDecision::Restart { .. })
        ));
    }

    let root = snap(&[
        ("Cargo.toml", "[package]\nname = \"root-app\"\n"),
        ("src/theme.rs", theme_before),
        ("macros/Cargo.toml", "[package]\nname = \"macros\"\n"),
        (
            "macros/src/lib.rs",
            "pub struct DepPin { pub raw: [u8; ACCENT_HEX] }",
        ),
    ]);
    let mut root_theme = root.clone();
    root_theme.insert(
        "src/theme.rs".to_string(),
        theme_before.replace("0x1264A3", "0x336699").into_bytes(),
    );
    assert_eq!(
        classify_change("", &globs, &root, &root_theme),
        Some(ChangeDecision::Patch {
            files: svec(&["src/theme.rs"]),
        })
    );
    let mut root_macro = root.clone();
    root_macro.insert(
        "macros/src/lib.rs".to_string(),
        b"pub fn changed() -> u32 { 3 }".to_vec(),
    );
    assert!(matches!(
        classify_change("", &globs, &root, &root_macro),
        Some(ChangeDecision::Restart { .. })
    ));
}

#[test]
fn classify_change_restarts_on_path_dep_and_cross_crate_edits() {
    let globs = svec(&["src/**/*.rs"]);
    let before = snap(&[
        ("external/app/Cargo.toml", "[package]\nname = \"app\"\n"),
        ("external/app/src/view.rs", "pub fn view() -> u32 { 1 }"),
        ("external/dep/Cargo.toml", "[package]\nname = \"dep\"\n"),
        ("external/dep/src/lib.rs", "pub fn dep() -> u32 { 1 }"),
    ]);

    let mut dep_only = before.clone();
    dep_only.insert(
        "external/dep/src/lib.rs".to_string(),
        b"pub fn dep() -> u32 { 2 }".to_vec(),
    );
    assert!(matches!(
        classify_change("external/app", &globs, &before, &dep_only),
        Some(ChangeDecision::Restart { .. })
    ));

    let mut both = dep_only.clone();
    both.insert(
        "external/app/src/view.rs".to_string(),
        b"pub fn view() -> u32 { 2 }".to_vec(),
    );
    assert!(matches!(
        classify_change("external/app", &globs, &before, &both),
        Some(ChangeDecision::Restart { .. })
    ));

    let mut added = before.clone();
    added.insert(
        "external/dep/src/extra.rs".to_string(),
        b"pub fn extra() {}".to_vec(),
    );
    assert!(matches!(
        classify_change("external/app", &globs, &before, &added),
        Some(ChangeDecision::Restart { .. })
    ));

    let mut removed = before.clone();
    removed.remove("external/dep/src/lib.rs");
    assert!(matches!(
        classify_change("external/app", &globs, &before, &removed),
        Some(ChangeDecision::Restart { .. })
    ));
}

#[test]
fn resolve_package_crate_key_aligns_workspace_package_override_with_classify_change() {
    let globs = svec(&["src/**/*.rs"]);
    let before = snap(&[
        (
            "external/apps/alpha/Cargo.toml",
            "[package]\nname = \"alpha\"\n",
        ),
        (
            "external/apps/alpha/src/lib.rs",
            "pub struct DepPin { pub raw: [u8; ACCENT_HEX] } pub fn alpha() -> u32 { 1 }",
        ),
        (
            "external/apps/beta/Cargo.toml",
            "[package]\nname = \"beta\"\n",
        ),
        (
            "external/apps/beta/src/theme.rs",
            "pub const ACCENT_HEX: u32 = 0x1264A3;",
        ),
    ]);

    let target_key = resolve_package_crate_key("external/apps/alpha", &before, Some("beta"));
    assert_eq!(target_key, "external/apps/beta");

    let mut after_beta = before.clone();
    after_beta.insert(
        "external/apps/beta/src/theme.rs".to_string(),
        b"pub const ACCENT_HEX: u32 = 0xABCDEF;".to_vec(),
    );
    assert_eq!(
        classify_change(&target_key, &globs, &before, &after_beta),
        Some(ChangeDecision::Patch {
            files: svec(&["external/apps/beta/src/theme.rs"]),
        })
    );

    let mut after_alpha = before.clone();
    after_alpha.insert(
        "external/apps/alpha/src/lib.rs".to_string(),
        b"pub struct DepPin { pub raw: [u8; ACCENT_HEX] } pub fn alpha() -> u32 { 2 }".to_vec(),
    );
    assert!(matches!(
        classify_change(&target_key, &globs, &before, &after_alpha),
        Some(ChangeDecision::Restart { .. })
    ));

    assert_eq!(
        resolve_package_crate_key("external/apps/alpha", &before, None),
        "external/apps/alpha"
    );
}

#[test]
fn hot_snapshot_state_wait_for_syntax_preserves_baseline_until_patch() {
    let tmp = DevTempDir::new("wait-for-syntax");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let main_rs = root.join("src/main.rs");
    let view_rs = root.join("src/view.rs");
    let helper_rs = root.join("src/helper.rs");
    fs::write(&main_rs, "mod helper;\nmod view;\nfn main() {}\n").unwrap();
    fs::write(&view_rs, "pub fn v() -> u32 { 1 }\n").unwrap();
    fs::write(&helper_rs, "pub fn h() -> u32 { 10 }\n").unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    assert_eq!(layout.crate_key, "external");
    let mut cache = FileCache::default();
    let initial = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();
    let mut state = HotSnapshotState::new(initial);
    let globs = svec(&["src/**/*.rs"]);

    let main_arc_v1 = Arc::clone(&state.baseline()["external/src/main.rs"]);
    let view_arc_v1 = Arc::clone(&state.baseline()["external/src/view.rs"]);
    let helper_arc_v1 = Arc::clone(&state.baseline()["external/src/helper.rs"]);

    // Save a valid edit to `helper.rs` alongside a syntax error in `view.rs`.
    fs::write(&helper_rs, "pub fn h() -> u32 { 200 }\n").unwrap();
    fs::write(&view_rs, "pub fn v( {\n").unwrap();
    let bad = state
        .scan_and_classify(
            &layout,
            &mut cache,
            Some(&[helper_rs, view_rs.clone()]),
            &layout.crate_key,
            &globs,
        )
        .unwrap();
    assert!(matches!(
        &bad,
        Some(ChangeDecision::WaitForSyntax { file, .. }) if file == "external/src/view.rs"
    ));
    assert!(state.should_report_syntax("external/src/view.rs: syntax".to_string()));
    assert!(!state.should_report_syntax("external/src/view.rs: syntax".to_string()));

    // `baseline` stays pinned to the last mirrored `ArcSnapshot`; `current` holds pending edits.
    assert!(Arc::ptr_eq(&main_arc_v1, &state.baseline()["external/src/main.rs"]));
    assert!(Arc::ptr_eq(&view_arc_v1, &state.baseline()["external/src/view.rs"]));
    assert!(Arc::ptr_eq(&helper_arc_v1, &state.baseline()["external/src/helper.rs"]));
    assert!(Arc::ptr_eq(&main_arc_v1, &state.current()["external/src/main.rs"]));
    assert_eq!(state.current()["external/src/view.rs"].as_ref(), b"pub fn v( {\n");
    assert_eq!(
        state.current()["external/src/helper.rs"].as_ref(),
        b"pub fn h() -> u32 { 200 }\n"
    );

    // Fix `view.rs` alone: because `baseline` was preserved, the incremental scan patches both
    // `helper.rs` and `view.rs` without re-walking untouched files.
    fs::write(&view_rs, "pub fn v() -> u32 { 42 }\n").unwrap();
    let good = state
        .scan_and_classify(
            &layout,
            &mut cache,
            Some(std::slice::from_ref(&view_rs)),
            &layout.crate_key,
            &globs,
        )
        .unwrap();
    assert_eq!(
        good,
        Some(ChangeDecision::Patch {
            files: svec(&["external/src/helper.rs", "external/src/view.rs"]),
        })
    );

    state.commit_patch();
    assert!(Arc::ptr_eq(
        &main_arc_v1,
        &state.baseline()["external/src/main.rs"]
    ));
    assert!(Arc::ptr_eq(
        &state.baseline()["external/src/view.rs"],
        &state.current()["external/src/view.rs"]
    ));
    assert!(Arc::ptr_eq(
        &state.baseline()["external/src/helper.rs"],
        &state.current()["external/src/helper.rs"]
    ));
    assert_eq!(
        state.baseline()["external/src/view.rs"].as_ref(),
        b"pub fn v() -> u32 { 42 }\n"
    );
    assert_eq!(
        state.baseline()["external/src/helper.rs"].as_ref(),
        b"pub fn h() -> u32 { 200 }\n"
    );
    assert!(state.should_report_syntax("external/src/view.rs: syntax".to_string()));

    // A repeated event with no byte change is a no-op.
    assert_eq!(
        state
            .scan_and_classify(
                &layout,
                &mut cache,
                Some(std::slice::from_ref(&view_rs)),
                &layout.crate_key,
                &globs,
            )
            .unwrap(),
        None
    );
}

#[test]
fn scan_layout_changes_falls_back_on_deleted_directory_prefix() {
    let tmp = DevTempDir::new("deleted-dir-prefix");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let sub = root.join("src/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(sub.join("item.rs"), "pub fn item() {}\n").unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let mut cache = FileCache::default();
    let mut snapshot = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();

    fs::remove_dir_all(&sub).unwrap();
    let diff = scan_layout_changes(&layout, &mut cache, &mut snapshot, Some(&[sub])).unwrap();
    assert_eq!(diff.removed, svec(&["external/src/sub/item.rs"]));
    assert!(!snapshot.contains_key("external/src/sub/item.rs"));
    assert!(snapshot.contains_key("external/src/main.rs"));
}

#[test]
fn scan_layout_changes_falls_back_when_directory_replaced_by_file() {
    let tmp = DevTempDir::new("dir-to-file");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let sub = root.join("src/sub");
    fs::create_dir_all(&sub).unwrap();
    let item = sub.join("item.rs");
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(&item, "pub fn item() {}\n").unwrap();

    let sub2 = root.join("src/sub2");
    fs::create_dir_all(&sub2).unwrap();
    let leaf = sub2.join("leaf.rs");
    fs::write(&leaf, "pub fn leaf() {}\n").unwrap();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let mut cache = FileCache::default();
    let mut snapshot = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();

    // Replace `src/sub` directory with a regular file and deliver both paths in one event batch.
    fs::remove_dir_all(&sub).unwrap();
    fs::write(&sub, "pub fn sub_file() {}\n").unwrap();
    let diff = scan_layout_changes(&layout, &mut cache, &mut snapshot, Some(&[item, sub])).unwrap();
    assert_eq!(diff.removed, svec(&["external/src/sub/item.rs"]));
    assert_eq!(diff.added, svec(&["external/src/sub"]));
    assert!(!snapshot.contains_key("external/src/sub/item.rs"));
    assert_eq!(
        snapshot["external/src/sub"].as_ref(),
        b"pub fn sub_file() {}\n"
    );
    assert!(snapshot.contains_key("external/src/main.rs"));

    // Even if only the former child path is delivered, `scan_incremental_paths` clears it without
    // stalling on `NotADirectory`.
    fs::remove_dir_all(&sub2).unwrap();
    fs::write(&sub2, "pub fn sub2_file() {}\n").unwrap();
    let child_only =
        scan_layout_changes(&layout, &mut cache, &mut snapshot, Some(&[leaf])).unwrap();
    assert_eq!(child_only.removed, svec(&["external/src/sub2/leaf.rs"]));
    assert!(!snapshot.contains_key("external/src/sub2/leaf.rs"));
}

#[cfg(unix)]
#[test]
fn scan_layout_changes_falls_back_when_directory_replaced_by_symlink() {
    use std::os::unix::fs::symlink;

    let tmp = DevTempDir::new("dir-to-symlink");
    let root = tmp.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let sub = root.join("src/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(sub.join("item.rs"), "pub fn item() {}\n").unwrap();
    let outside_tmp = DevTempDir::new("dir-to-symlink-target");
    let outside = outside_tmp.path().to_path_buf();

    let layout = discover_layout(&root.join("Cargo.toml")).unwrap();
    let mut cache = FileCache::default();
    let mut snapshot = scan_sources_arc(&mut cache, &layout.source_entries()).unwrap();

    fs::remove_dir_all(&sub).unwrap();
    symlink(&outside, &sub).unwrap();
    let diff = scan_layout_changes(&layout, &mut cache, &mut snapshot, Some(&[sub])).unwrap();
    assert_eq!(diff.removed, svec(&["external/src/sub/item.rs"]));
    assert!(!snapshot.contains_key("external/src/sub/item.rs"));
    assert!(snapshot.contains_key("external/src/main.rs"));
}

#[test]
fn sync_mirror_and_classify_change_match_between_snapshot_and_arc_snapshot() {
    let base: &[(&str, &str)] = &[
        (
            "external/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"unused\"]\n",
        ),
        (
            "external/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        ),
        ("external/app/src/main.rs", "fn main() {}\n"),
        (
            "external/app/src/view.rs",
            "struct S { x: u32 } pub fn view(s: &S) -> u32 { s.x + 1 }\n",
        ),
    ];
    let before_vec = snap(base);
    let before_arc = arc_snap(base);
    let globs = svec(&["src/**/*.rs"]);

    assert_eq!(
        resolve_package_crate_key("external", &before_vec, Some("app")),
        resolve_package_crate_key_map("external", &before_arc, Some("app"))
    );

    let cases: &[(&str, Option<&str>)] = &[
        (
            "external/app/src/view.rs",
            Some("struct S { x: u32 } pub fn view(s: &S) -> u32 { s.x + 1 }\n"),
        ),
        (
            "external/app/src/view.rs",
            Some("struct S { x: u32 } pub fn view(s: &S) -> u32 { s.x + 2 }\n"),
        ),
        ("external/app/src/view.rs", Some("pub fn view( {\n")),
        (
            "external/app/src/view.rs",
            Some("struct S { x: i64 } pub fn view(s: &S) -> u32 { s.x as u32 + 1 }\n"),
        ),
        (
            "external/app/Cargo.toml",
            Some("[package]\nname = \"app\"\nversion = \"0.2.0\"\n"),
        ),
        ("external/app/src/extra.rs", Some("pub fn extra() {}\n")),
        ("external/app/src/view.rs", None),
    ];
    for (key, replacement) in cases {
        let mut after_vec = before_vec.clone();
        let mut after_arc = before_arc.clone();
        match replacement {
            Some(text) => {
                after_vec.insert((*key).to_string(), text.as_bytes().to_vec());
                after_arc.insert((*key).to_string(), Arc::<[u8]>::from(text.as_bytes()));
            }
            None => {
                after_vec.remove(*key);
                after_arc.remove(*key);
            }
        }
        assert_eq!(
            classify_change("external/app", &globs, &before_vec, &after_vec),
            classify_change_arc("external/app", &globs, &before_arc, &after_arc),
            "decision mismatch for {key}"
        );
    }

    let tmp = DevTempDir::new("mirror-parity");
    let mirror_vec = tmp.path().join("mirror-vec");
    let mirror_arc = tmp.path().join("mirror-arc");
    sync_mirror(&mirror_vec, "external/app", &before_vec).unwrap();
    sync_mirror_map(&mirror_arc, "external/app", &before_arc).unwrap();
    for rel in [
        ".inputs.json",
        "external/Cargo.toml",
        "external/app/Cargo.toml",
        "external/app/src/main.rs",
        "external/app/src/view.rs",
    ] {
        assert_eq!(
            fs::read(mirror_vec.join(rel)).unwrap(),
            fs::read(mirror_arc.join(rel)).unwrap(),
            "mirror mismatch for {rel}"
        );
    }

    let mut with_extra_vec = before_vec.clone();
    let mut with_extra_arc = before_arc.clone();
    with_extra_vec.insert(
        "external/app/src/extra.rs".to_string(),
        b"pub fn x() {}".to_vec(),
    );
    with_extra_arc.insert(
        "external/app/src/extra.rs".to_string(),
        Arc::<[u8]>::from(b"pub fn x() {}".as_slice()),
    );
    sync_mirror(&mirror_vec, "external/app", &with_extra_vec).unwrap();
    sync_mirror_map(&mirror_arc, "external/app", &with_extra_arc).unwrap();
    assert_eq!(
        fs::read(mirror_vec.join("external/app/src/extra.rs")).unwrap(),
        fs::read(mirror_arc.join("external/app/src/extra.rs")).unwrap()
    );

    sync_mirror(&mirror_vec, "external/app", &before_vec).unwrap();
    sync_mirror_map(&mirror_arc, "external/app", &before_arc).unwrap();
    assert!(!mirror_vec.join("external/app/src/extra.rs").exists());
    assert!(!mirror_arc.join("external/app/src/extra.rs").exists());
    assert_eq!(
        fs::read(mirror_vec.join(".inputs.json")).unwrap(),
        fs::read(mirror_arc.join(".inputs.json")).unwrap()
    );

    let touched_vec =
        touch_bin_entries(&mirror_vec, "external", &before_vec, Some("app"), None).unwrap();
    let touched_arc =
        touch_bin_entries_map(&mirror_arc, "external", &before_arc, Some("app"), None).unwrap();
    assert_eq!(touched_vec, vec![mirror_vec.join("external/app/src/main.rs")]);
    assert_eq!(touched_arc, vec![mirror_arc.join("external/app/src/main.rs")]);

    let ws_root = tmp.path().join("ws");
    fs::create_dir_all(&ws_root).unwrap();
    fs::write(mirror_vec.join("external/Cargo.lock"), b"# partial\n").unwrap();
    fs::write(mirror_arc.join("external/Cargo.lock"), b"# partial\n").unwrap();
    let layout = ProjectLayout {
        base: ws_root.clone(),
        crate_key: "external/app".to_string(),
        package_dirs: svec(&["app"]),
        top_files: svec(&["Cargo.toml"]),
    };
    assert_eq!(
        sync_generated_lockfile(&mirror_vec, &layout, &ws_root, &before_vec).unwrap(),
        sync_generated_lockfile_map(&mirror_arc, &layout, &ws_root, &before_arc).unwrap()
    );
    assert!(!ws_root.join("Cargo.lock").exists());

    let solo_entries: &[(&str, &str)] = &[
        (
            "external/Cargo.toml",
            "[package]\nname = \"solo\"\nversion = \"0.1.0\"\n",
        ),
        ("external/src/main.rs", "fn main() {}\n"),
    ];
    let solo_vec = snap(solo_entries);
    let solo_arc = arc_snap(solo_entries);
    let solo_ws_vec = tmp.path().join("solo-ws-vec");
    let solo_ws_arc = tmp.path().join("solo-ws-arc");
    let solo_m_vec = tmp.path().join("solo-m-vec");
    let solo_m_arc = tmp.path().join("solo-m-arc");
    fs::create_dir_all(&solo_ws_vec).unwrap();
    fs::create_dir_all(&solo_ws_arc).unwrap();
    sync_mirror(&solo_m_vec, "external", &solo_vec).unwrap();
    sync_mirror_map(&solo_m_arc, "external", &solo_arc).unwrap();
    fs::write(solo_m_vec.join("external/Cargo.lock"), b"# lock\n").unwrap();
    fs::write(solo_m_arc.join("external/Cargo.lock"), b"# lock\n").unwrap();
    let solo_layout_vec = ProjectLayout {
        base: solo_ws_vec.clone(),
        crate_key: "external".to_string(),
        package_dirs: svec(&[""]),
        top_files: Vec::new(),
    };
    let solo_layout_arc = ProjectLayout {
        base: solo_ws_arc.clone(),
        crate_key: "external".to_string(),
        package_dirs: svec(&[""]),
        top_files: Vec::new(),
    };
    assert!(
        sync_generated_lockfile(&solo_m_vec, &solo_layout_vec, &solo_ws_vec, &solo_vec).unwrap()
    );
    assert!(
        sync_generated_lockfile_map(&solo_m_arc, &solo_layout_arc, &solo_ws_arc, &solo_arc).unwrap()
    );
    assert_eq!(
        fs::read(solo_ws_vec.join("Cargo.lock")).unwrap(),
        fs::read(solo_ws_arc.join("Cargo.lock")).unwrap()
    );
}

#[test]
fn classify_change_restarts_on_deep_delimiter_nesting_but_waits_on_real_syntax_error() {
    let deep = format!(
        "fn view() -> i32 {{ {}1{} }}",
        "(".repeat(200),
        ")".repeat(200)
    );
    let before = snap(&[("src/main.rs", "fn view() -> i32 { 1 }")]);
    let after = snap(&[("src/main.rs", &deep)]);
    match classify_change("", &svec(&["src/**/*.rs"]), &before, &after) {
        Some(ChangeDecision::Restart { reason }) => {
            assert!(reason.contains("src/main.rs"), "{reason}");
            assert!(reason.contains("maximum depth"), "{reason}");
        }
        other => panic!("expected Restart on deep delimiter nesting, got {other:?}"),
    }

    // If a second modified file has a real syntax error, WaitForSyntax still wins.
    let before_two = snap(&[
        ("src/a.rs", "fn a() -> i32 { 1 }"),
        ("src/b.rs", "fn b() -> i32 { 1 }"),
    ]);
    let after_two = snap(&[
        ("src/a.rs", &deep),
        ("src/b.rs", "fn b() { let = ; }"),
    ]);
    assert!(matches!(
        classify_change("", &svec(&["src/**/*.rs"]), &before_two, &after_two),
        Some(ChangeDecision::WaitForSyntax { file, .. }) if file == "src/b.rs"
    ));
}

#[test]
fn classify_change_restarts_instead_of_waiting_on_deep_delimiter_nesting() {
    let deep_a = format!("fn view() -> u32 {{{}}}", "(".repeat(128) + "1" + &")".repeat(128));
    let deep_b = format!("fn view() -> u32 {{{}}}", "(".repeat(128) + "2" + &")".repeat(128));
    let globs = svec(&["src/**/*.rs"]);
    let before = snap(&[
        ("external/src/a_deep.rs", &deep_a),
        ("external/src/z_main.rs", "fn main() {}\n"),
    ]);
    let after = snap(&[
        ("external/src/a_deep.rs", &deep_b),
        ("external/src/z_main.rs", "fn main() {}\n"),
    ]);
    assert!(matches!(
        classify_change("external", &globs, &before, &after),
        Some(ChangeDecision::Restart { .. })
    ));

    // A genuine syntax error in a later-sorted modified file still reports `WaitForSyntax`
    // after the over-depth file is deferred.
    let after_with_syntax = snap(&[
        ("external/src/a_deep.rs", &deep_b),
        ("external/src/z_main.rs", "fn main( {\n"),
    ]);
    assert!(matches!(
        classify_change("external", &globs, &before, &after_with_syntax),
        Some(ChangeDecision::WaitForSyntax { file, .. }) if file == "external/src/z_main.rs"
    ));
}
