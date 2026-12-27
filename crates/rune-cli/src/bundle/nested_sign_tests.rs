use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::bundle::macos::MacSignMode;
use crate::bundle::nested_sign::{
    NestedSignConfig, is_excluded_rel_path, plan_macos_codesign_commands,
};
use crate::bundle::windows::sign::{
    collect_win_dir_sign_targets, collect_win_dir_sign_targets_with_excludes,
};
use crate::fs_safe::PrivateTempDir;

const MACHO_64_LE: &[u8] = &[0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0];

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

#[test]
fn macos_inside_out_signing_applies_per_helper_entitlements_without_deep() {
    let tmp = PrivateTempDir::new("rune-nested-mac").unwrap();
    let app = tmp.path().join("Demo.app");
    write_file(&app.join("Contents/MacOS/demo"), MACHO_64_LE);
    write_file(&app.join("Contents/Frameworks/libfoo.dylib"), b"dylib");
    write_file(
        &app.join("Contents/Frameworks/Demo Helper.app/Contents/MacOS/Demo Helper"),
        MACHO_64_LE,
    );
    write_file(&app.join("Contents/Resources/readme.txt"), b"plain text");

    let mut nested_entitlements = BTreeMap::new();
    nested_entitlements.insert(
        "Contents/Frameworks/Demo Helper.app".to_string(),
        PathBuf::from("helper.plist"),
    );
    let cfg = NestedSignConfig {
        nested_entitlements,
        preserve_nested_signatures: false,
        sign_exclude: Vec::new(),
    };
    let mode = MacSignMode::Identity {
        identity: "Developer ID Application: Acme (TEAM123)".to_string(),
        entitlements: Some(PathBuf::from("app.plist")),
    };

    let cmds = plan_macos_codesign_commands(&app, "demo", &mode, &cfg).unwrap();
    let targets: Vec<&str> = cmds.iter().map(|c| c.args.last().unwrap().as_str()).collect();
    assert_eq!(cmds.len(), 4, "{targets:?}");
    for cmd in &cmds {
        assert!(!cmd.args.iter().any(|a| a == "--deep"), "{:?}", cmd.args);
    }
    // Deepest first: helper executable -> helper .app and libfoo.dylib -> outer Demo.app.
    assert!(targets[0].ends_with("Demo Helper"), "{targets:?}");
    assert!(targets[1].ends_with("Demo Helper.app"), "{targets:?}");
    assert!(targets[2].ends_with("libfoo.dylib"), "{targets:?}");
    assert!(targets[3].ends_with("Demo.app"), "{targets:?}");

    assert!(cmds[1].args.windows(2).any(|w| w == ["--entitlements", "helper.plist"]));
    assert!(!cmds[2].args.iter().any(|a| a == "--entitlements"));
    assert!(cmds[3].args.windows(2).any(|w| w == ["--entitlements", "app.plist"]));
}

#[test]
fn macos_preserve_nested_signatures_skips_unlisted_nested_targets() {
    let tmp = PrivateTempDir::new("rune-preserve-mac").unwrap();
    let app = tmp.path().join("Demo.app");
    write_file(&app.join("Contents/MacOS/demo"), MACHO_64_LE);
    write_file(&app.join("Contents/Frameworks/libkeep.dylib"), b"dylib");
    write_file(
        &app.join("Contents/Frameworks/Helper.app/Contents/MacOS/Helper"),
        MACHO_64_LE,
    );

    let mut nested_entitlements = BTreeMap::new();
    nested_entitlements.insert(
        "Contents/Frameworks/Helper.app".to_string(),
        PathBuf::from("helper.plist"),
    );
    let cfg = NestedSignConfig {
        nested_entitlements,
        preserve_nested_signatures: true,
        sign_exclude: Vec::new(),
    };
    let cmds = plan_macos_codesign_commands(&app, "demo", &MacSignMode::AdHoc, &cfg).unwrap();
    assert_eq!(cmds.len(), 2);
    assert!(cmds[0].args.last().unwrap().ends_with("Helper.app"));
    assert!(cmds[1].args.last().unwrap().ends_with("Demo.app"));
}

#[test]
fn windows_collects_nested_exes_and_respects_excludes() {
    let tmp = PrivateTempDir::new("rune-nested-win").unwrap();
    let dir = tmp.path().join("win");
    write_file(&dir.join("app.exe"), b"MZ");
    write_file(&dir.join("helper.exe"), b"MZ");
    write_file(&dir.join("sub/browser.EXE"), b"MZ");
    write_file(&dir.join("sub/core.dll"), b"MZ");
    write_file(&dir.join("vendor/third_party.exe"), b"MZ");
    write_file(&dir.join("vendor/deep/keep_out.dll"), b"MZ");
    write_file(&dir.join("notes.txt"), b"ok");

    let all = collect_win_dir_sign_targets(&dir, "app.exe").unwrap();
    assert_eq!(all.len(), 6, "{all:?}");
    assert_eq!(all[0], dir.join("app.exe"));

    let excludes = vec!["vendor/**".to_string(), "sub\\browser.exe".to_string()];
    assert!(is_excluded_rel_path("vendor/third_party.exe", &excludes));
    assert!(is_excluded_rel_path("sub/browser.EXE", &excludes));
    assert!(!is_excluded_rel_path("sub/core.dll", &excludes));

    let filtered = collect_win_dir_sign_targets_with_excludes(&dir, "app.exe", &excludes).unwrap();
    assert_eq!(
        filtered,
        vec![dir.join("app.exe"), dir.join("helper.exe"), dir.join("sub/core.dll")]
    );
}
