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
fn gates_parallel_launch_to_bundled_apps_unless_plain_env_is_set() {
    // Bundled `.app` launches keep fast parallel launch with or without a custom app icon.
    assert!(should_parallel_launch(true, false, false));
    assert!(should_parallel_launch(true, true, false));

    // `RUNE_LAUNCH_PLAIN` always disables parallel launch.
    assert!(!should_parallel_launch(true, false, true));
    assert!(!should_parallel_launch(true, true, true));

    // Bare executables always take the plain launch path, whether or not `set_app_icon` was
    // already called before `run`.
    assert!(!should_parallel_launch(false, false, false));
    assert!(!should_parallel_launch(false, true, false));
    assert!(!should_parallel_launch(false, false, true));
    assert!(!should_parallel_launch(false, true, true));
}
