use super::*;
use std::path::Path;

#[test]
fn detects_standard_and_case_insensitive_app_bundles() {
    assert_eq!(
        bundle_of(Path::new("/Applications/MyApp.app/Contents/MacOS/my-app")),
        Some(PathBuf::from("/Applications/MyApp.app")),
    );
    assert_eq!(
        bundle_of(Path::new("/Applications/MyApp.App/Contents/MacOS/my-app")),
        Some(PathBuf::from("/Applications/MyApp.App")),
    );
    assert_eq!(
        bundle_of(Path::new("/Applications/MyApp.APP/Contents/MacOS/my-app")),
        Some(PathBuf::from("/Applications/MyApp.APP")),
    );
}

#[test]
fn rejects_bare_executables_and_malformed_bundle_paths() {
    for path in [
        "target/debug/my-app",
        "/tmp/project/target/debug/my-app",
        "/tmp/project/target/release/my-app",
        "/usr/local/bin/my-app",
        "/.app/Contents/MacOS/my-app",
        "/Applications/MyApp.app/Contents/MacOS",
        "/Applications/MyApp.app/Contents/MacOS/nested/my-app",
        "/Applications/MyApp.app/Contents/Resources/my-app",
        "/Applications/MyApp.app/MacOS/my-app",
        "/Applications/MyApp.bundle/Contents/MacOS/my-app",
    ] {
        assert_eq!(bundle_of(Path::new(path)), None, "expected bare/non-bundle for {path}");
    }
}

#[test]
fn detects_non_ascii_and_symlinked_bundle_paths() {
    assert_eq!(
        bundle_of(Path::new("/Applications/日本語アプリ.app/Contents/MacOS/アプリ")),
        Some(PathBuf::from("/Applications/日本語アプリ.app")),
    );
    assert_eq!(
        bundle_of(Path::new("/opt/café.app/Contents/MacOS/café-bin")),
        Some(PathBuf::from("/opt/café.app")),
    );
    // An executable symlink inside `Contents/MacOS/` stays bundled; a symlink in `bin/` is bare.
    assert_eq!(
        bundle_of(Path::new("/tmp/Stage.app/Contents/MacOS/my-app-symlink")),
        Some(PathBuf::from("/tmp/Stage.app")),
    );
    assert_eq!(bundle_of(Path::new("/tmp/bin/my-app-symlink")), None);

    // Real filesystem check (including an actual Unix symlink inside `Contents/MacOS/`):
    // `bundle_of` inspects the given path without dereferencing away the `.app` wrapper.
    let base = std::env::temp_dir().join(format!("rune-launch-policy-test-{}", std::process::id()));
    let bundle = base.join("Demo.app");
    let macos = bundle.join("Contents").join("MacOS");
    let bare = base.join("target").join("debug").join("demo");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    std::fs::write(&bare, b"").unwrap();
    let bundled_exe = macos.join("demo");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&bare, &bundled_exe).unwrap();
    #[cfg(not(unix))]
    std::fs::write(&bundled_exe, b"").unwrap();

    assert_eq!(bundle_of(&bundled_exe), Some(bundle));
    assert_eq!(bundle_of(&bare), None);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn defaults_to_plain_launch_for_both_bundles_and_bare_executables() {
    // Plain main-thread launch is the default even for bundled `.app` apps.
    assert!(!should_parallel_launch(true, false, false));
    assert!(!should_parallel_launch(false, false, false));

    // `RUNE_LAUNCH_PARALLEL` opts bundled `.app` launches back in, never bare executables.
    assert!(should_parallel_launch(true, false, true));
    assert!(!should_parallel_launch(false, false, true));

    // `RUNE_LAUNCH_PLAIN` always wins over `RUNE_LAUNCH_PARALLEL`.
    assert!(!should_parallel_launch(true, true, false));
    assert!(!should_parallel_launch(true, true, true));
    assert!(!should_parallel_launch(false, true, false));
    assert!(!should_parallel_launch(false, true, true));
}

#[test]
fn defaults_to_post_launch_window_creation_for_all_apps() {
    // Standard `applicationDidFinishLaunching:` order is the default for regular and accessory apps.
    assert!(!should_init_before_finish_launching(false, false, false));
    assert!(!should_init_before_finish_launching(true, false, false));

    // `RUNE_WINDOW_BEFORE_LAUNCH` opts non-accessory apps back into early init.
    assert!(should_init_before_finish_launching(false, false, true));
    assert!(!should_init_before_finish_launching(true, false, true));

    // `RUNE_WINDOW_AFTER_LAUNCH` always keeps post-launch order.
    assert!(!should_init_before_finish_launching(false, true, false));
    assert!(!should_init_before_finish_launching(false, true, true));
    assert!(!should_init_before_finish_launching(true, true, false));
    assert!(!should_init_before_finish_launching(true, true, true));
}
