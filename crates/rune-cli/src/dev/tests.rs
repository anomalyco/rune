use super::*;
use super::hot::{ChangeDecision, classify_change};
use super::mirror::resolve_package_crate_key;
use crate::watch::Snapshot;

fn svec(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

fn snap(entries: &[(&str, &str)]) -> Snapshot {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.as_bytes().to_vec()))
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