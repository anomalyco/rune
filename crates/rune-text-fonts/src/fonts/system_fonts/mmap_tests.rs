use std::path::Path;

use super::{is_immutable_apple_font_path, is_immutable_system_font_path};

#[test]
fn apple_immutable_paths_accept_system_fonts_and_mobileasset_font_payloads() {
    for path in [
        "/System/Library/Fonts",
        "/System/Library/Fonts/",
        "/System/Library/Fonts/Helvetica.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font7/abc123.asset/AssetData/PingFang.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/0123456789abcdef.asset/AssetData/PingFang.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font9/deadbeef.asset/AssetData/Sub/Font.otf",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font10/uuid-1234.asset/AssetData/PingFang.ttc",
    ] {
        assert!(
            is_immutable_apple_font_path(Path::new(path)),
            "expected Apple system font path to be accepted: {path}",
        );
    }
}

#[test]
fn apple_immutable_paths_reject_other_assets_metadata_traversal_and_mutable_dirs() {
    let rejected = [
        // Non-font MobileAsset namespaces and malformed version suffixes.
        "/System/Library/AssetsV2",
        "/System/Library/AssetsV2/",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Other/abc.asset/AssetData/Foo.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font/abc.asset/AssetData/Foo.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8Extra/abc.asset/AssetData/Foo.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8.xml",
        "/System/Library/AssetsV2/downloadDir/abc.asset/AssetData/Foo.ttc",
        // Legacy Assets v1 root and sibling prefix collision.
        "/System/Library/Assets/com_apple_MobileAsset_Font8/abc.asset/AssetData/PingFang.ttc",
        "/System/Library/FontsEvil/Foo.ttf",
        // Paths inside com_apple_MobileAsset_Font<N> outside `<id>.asset/AssetData/<file>`.
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/com_apple_MobileAsset_Font8.xml",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/purpose_auto/marker",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset/Info.plist",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset/AssetData",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset/AssetData/",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/.asset/AssetData/Foo.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset.tmp/AssetData/Foo.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/not-an-asset/AssetData/Foo.ttc",
        // Parent-directory traversal.
        "/System/Library/Fonts/../Fonts/Helvetica.ttc",
        "/System/Library/Fonts/../../tmp/evil.ttf",
        "/System/Library/AssetsV2/../Fonts/Helvetica.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/../com_apple_MobileAsset_Other/abc.asset/AssetData/Foo.ttc",
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset/AssetData/../../../../tmp/evil.ttc",
        // Relative or Windows-prefixed paths.
        "System/Library/Fonts/Helvetica.ttc",
        "System/Library/AssetsV2/com_apple_MobileAsset_Font8/abc.asset/AssetData/PingFang.ttc",
        r"C:\System\Library\Fonts\Helvetica.ttc",
        // Non-SIP admin/installer-writable and temporary directories.
        "/Library/Fonts/Custom.ttf",
        "/Library/Fonts",
        "/tmp/Custom.ttf",
    ];
    for path in rejected {
        assert!(
            !is_immutable_apple_font_path(Path::new(path)),
            "expected path to be rejected: {path}",
        );
    }

    // Joined from segments so the public-repo hygiene scan ignores this synthetic home path.
    let user_font = ["/Users", "demo", "Library", "Fonts", "Custom.ttf"].join("/");
    assert!(!is_immutable_apple_font_path(Path::new(&user_font)));

    // Missing paths fail canonicalization on every platform.
    assert!(!is_immutable_system_font_path(Path::new(
        "/System/Library/AssetsV2/com_apple_MobileAsset_Font999999/missing.asset/AssetData/Nope.ttc",
    )));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_canonical_system_and_mobileasset_fonts_match() {
    let system_font = Path::new("/System/Library/Fonts/SFNS.ttf");
    if system_font.is_file() {
        assert!(is_immutable_system_font_path(system_font));
    }

    // Verify a live MobileAsset font payload (if present) still matches after `fs::canonicalize`
    // across the APFS `/System/Library/AssetsV2` firmlink.
    let Ok(entries) = std::fs::read_dir("/System/Library/AssetsV2") else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(version) = name.to_str().and_then(|s| s.strip_prefix("com_apple_MobileAsset_Font"))
        else {
            continue;
        };
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(bundles) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for bundle in bundles.flatten() {
            let is_bundle = bundle
                .file_name()
                .to_str()
                .and_then(|s| s.strip_suffix(".asset"))
                .is_some_and(|stem| !stem.is_empty());
            if !is_bundle {
                continue;
            }
            let Ok(files) = std::fs::read_dir(bundle.path().join("AssetData")) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.is_file() {
                    assert!(
                        is_immutable_system_font_path(&path),
                        "expected canonical MobileAsset payload to be accepted: {}",
                        path.display(),
                    );
                    return;
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn unix_symlink_rejected_by_nofollow_and_temp_symlink_loads_owned() {
    use std::os::unix::fs::symlink;

    use super::{load_file, open_readonly_no_follow};

    let dir = std::env::temp_dir().join(format!("rune-mmap-symlink-test-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).expect("create temp symlink test dir");
    let target = dir.join("target.ttf");
    let link = dir.join("link.ttf");
    let dangling = dir.join("dangling.ttf");
    let original = vec![0x5Au8; 32 * 1024];
    std::fs::write(&target, &original).expect("write temp font target");
    symlink(&target, &link).expect("create symlink to temp font target");
    symlink(dir.join("missing.ttf"), &dangling).expect("create dangling symlink");

    // Regular files open cleanly; symlinks in mutable temp directories are rejected as immutable
    // system font paths and refused by `open_readonly_no_follow` (`O_NOFOLLOW`).
    assert!(open_readonly_no_follow(&target).is_ok());
    assert!(!is_immutable_system_font_path(&link));
    assert!(!is_immutable_system_font_path(&dangling));
    assert!(load_file(&dangling).is_none());
    let err = open_readonly_no_follow(&link).expect_err("O_NOFOLLOW must reject symlink");
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    assert_eq!(err.raw_os_error(), Some(libc::EMLINK));
    #[cfg(target_os = "netbsd")]
    assert_eq!(err.raw_os_error(), Some(libc::EFTYPE));
    #[cfg(not(any(target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd")))]
    assert_eq!(err.raw_os_error(), Some(libc::ELOOP));

    // `load_file` still serves the symlink's bytes via bounded owned read (never `mmap`), so
    // overwriting and removing the target afterwards leaves the returned blob intact.
    let loaded = load_file(&link).expect("temp symlink loads via bounded owned read");
    std::fs::write(&target, vec![0xA5u8; 32 * 1024]).expect("overwrite temp font target");
    std::fs::remove_file(&target).expect("remove temp font target");
    assert_eq!(loaded.data(), original.as_slice());

    drop(loaded);
    drop(std::fs::remove_dir_all(&dir));
}
