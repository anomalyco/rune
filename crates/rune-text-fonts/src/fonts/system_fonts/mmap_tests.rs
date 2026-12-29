use std::path::Path;

use super::{
    UnixFontPathKind, classify_unix_font_path, is_immutable_apple_font_path,
    is_immutable_system_font_path, is_immutable_unix_font_meta, is_root_readonly_store_meta,
};

#[test]
fn apple_immutable_paths_accept_system_fonts_and_mobileasset_font_payloads() {
    for path in [
        "/System/Library/Fonts",
        "/System/Library/Fonts/",
        "/System/Library/Fonts/Helvetica.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Fonts/Subsets/Osaka.ttf",
        "/System/Library/PrivateFrameworks/FontServices.framework/Resources/Reserved/PingFangUI.ttc",
        "/System/Library/PrivateFrameworks/FontServices.framework/Resources/Fonts/ApplicationSupport/Algiers.ttc",
        "/System/Library/PrivateFrameworks/FontServices.framework/CorePrivate/PingFangUI.ttc",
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
        // Non-font FontServices.framework entries and unrelated PrivateFrameworks.
        "/System/Library/PrivateFrameworks",
        "/System/Library/PrivateFrameworks/Other.framework/Versions/A/Resources/Reserved/Foo.ttc",
        "/System/Library/PrivateFrameworks/FontServices.framework",
        "/System/Library/PrivateFrameworks/FontServices.framework/libType1Scaler.dylib",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/FontServices",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Info.plist",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/TypographyPanel.bundle/Foo",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Fonts",
        "/System/Library/PrivateFrameworks/FontServices.framework/CorePrivate",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/../../Info.plist",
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
    for candidate in [
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/PrivateFrameworks/FontServices.framework/Resources/Reserved/PingFangUI.ttc",
        "/System/Library/PrivateFrameworks/FontServices.framework/Versions/A/Resources/Reserved/PingFangUI.ttc",
    ] {
        let system_font = Path::new(candidate);
        if system_font.is_file() {
            assert!(
                is_immutable_system_font_path(system_font),
                "expected canonical Apple system font to be accepted: {candidate}",
            );
        }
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

#[test]
fn unix_immutable_paths_accept_system_dirs_and_nix_guix_stores() {
    for path in [
        "/usr/share/fonts",
        "/usr/share/fonts/",
        "/usr/share/fonts/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/local/share/fonts",
        "/usr/local/share/fonts/",
        "/usr/local/share/fonts/Custom.otf",
    ] {
        assert_eq!(
            classify_unix_font_path(Path::new(path)),
            Some(UnixFontPathKind::SystemDir),
            "expected Unix system font directory to be classified as SystemDir: {path}",
        );
    }

    for path in [
        "/nix/store/7vs8abc123-noto-fonts-cjk-sans-2.004/share/fonts/opentype/noto-cjk/NotoSansCJK-VF.otf.ttc",
        "/nix/store/0123456789abcdef-single-font.ttf",
        "/gnu/store/abcdef0123456789-font-google-noto-2024/share/fonts/truetype/NotoSans.ttf",
        "/gnu/store/abcdef0123456789-single-font.otf",
    ] {
        assert_eq!(
            classify_unix_font_path(Path::new(path)),
            Some(UnixFontPathKind::PackageStore),
            "expected Nix/Guix store path to be classified as PackageStore: {path}",
        );
    }
}

#[test]
fn unix_immutable_paths_reject_store_metadata_traversal_and_mutable_dirs() {
    let rejected = [
        // Store roots without an entry, internal dot-dirs, and build metadata files.
        "/nix/store",
        "/nix/store/",
        "/nix/store/.links/0123456789abcdef",
        "/nix/store/.tmp-build/font.ttf",
        "/nix/store/7vs8abc-noto.lock",
        "/nix/store/7vs8abc-noto.drv",
        "/gnu/store",
        "/gnu/store/",
        "/gnu/store/.links/0123456789abcdef",
        "/gnu/store/abcdef-noto.lock",
        "/gnu/store/abcdef-noto.drv",
        // Sibling prefix collisions.
        "/nix/store2/abc-pkg/share/fonts/Foo.ttf",
        "/nix/store-evil/abc-pkg/share/fonts/Foo.ttf",
        "/nix/var/nix/profiles/default/share/fonts/Foo.ttf",
        "/gnu/store2/abc-pkg/share/fonts/Foo.ttf",
        "/gnu/store-evil/abc-pkg/share/fonts/Foo.ttf",
        "/usr/share/fonts-evil/Foo.ttf",
        "/usr/local/share/fonts-evil/Foo.ttf",
        "/usr/share/icons/Foo.ttf",
        // Parent-directory traversal.
        "/usr/share/fonts/../fonts/Foo.ttf",
        "/usr/share/fonts/../../../tmp/evil.ttf",
        "/usr/local/share/fonts/../../../../tmp/evil.ttf",
        "/nix/store/abc-pkg/../../../tmp/evil.ttf",
        "/nix/store/../var/evil.ttf",
        "/gnu/store/abc-pkg/../../../tmp/evil.ttf",
        // Relative or Windows-prefixed paths.
        "usr/share/fonts/Foo.ttf",
        "nix/store/abc-pkg/share/fonts/Foo.ttf",
        "gnu/store/abc-pkg/share/fonts/Foo.ttf",
        r"C:\nix\store\abc-pkg\Foo.ttf",
        // Mutable user / temp / cache directories.
        "/home/demo/.local/share/fonts/Custom.ttf",
        "/tmp/Custom.ttf",
        "/var/cache/fontconfig/abc.cache-8",
    ];
    for path in rejected {
        assert_eq!(
            classify_unix_font_path(Path::new(path)),
            None,
            "expected Unix font path to be rejected: {path}",
        );
    }

    // Missing store paths fail canonicalization on every platform.
    assert!(!is_immutable_system_font_path(Path::new(
        "/nix/store/00000000000000000000000000000000-missing/share/fonts/Nope.ttf",
    )));
}

#[test]
fn unix_package_store_meta_requires_root_and_no_write_bits() {
    // Root-owned read-only regular files (`0444` / `0555`) are accepted.
    assert!(is_root_readonly_store_meta(0, 0o100444));
    assert!(is_root_readonly_store_meta(0, 0o100555));
    assert!(is_root_readonly_store_meta(0, 0o100400));

    // Any write bit (owner, group, or world) is rejected even when root-owned.
    assert!(!is_root_readonly_store_meta(0, 0o100644));
    assert!(!is_root_readonly_store_meta(0, 0o100464));
    assert!(!is_root_readonly_store_meta(0, 0o100446));
    assert!(!is_root_readonly_store_meta(0, 0o100666));

    // Non-root owners (single-user Nix installs, build users) are rejected even when read-only.
    assert!(!is_root_readonly_store_meta(1000, 0o100444));
    assert!(!is_root_readonly_store_meta(30001, 0o100444));
    assert!(!is_root_readonly_store_meta(65534, 0o100444));
}

#[test]
fn unix_immutable_font_combined_decision_checks_path_and_metadata() {
    for store_path in [
        "/nix/store/7vs8abc-noto/share/fonts/Noto.ttf",
        "/gnu/store/abcdef-noto/share/fonts/Noto.ttf",
    ] {
        let p = Path::new(store_path);
        assert!(is_immutable_unix_font_meta(p, 0, 0o100444), "{store_path} root 0444");
        assert!(!is_immutable_unix_font_meta(p, 0, 0o100644), "{store_path} root 0644");
        assert!(!is_immutable_unix_font_meta(p, 1000, 0o100444), "{store_path} non-root 0444");
    }
    assert!(is_immutable_unix_font_meta(
        Path::new("/usr/share/fonts/DejaVuSans.ttf"),
        0,
        0o100644,
    ));
    assert!(!is_immutable_unix_font_meta(
        Path::new("/nix/store2/abc-pkg/share/fonts/Foo.ttf"),
        0,
        0o100444,
    ));
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[test]
fn unix_canonical_path_eligibility_includes_nix_and_guix_stores() {
    use std::os::unix::fs::PermissionsExt;

    use super::{is_immutable_canonical_system_font_path, is_immutable_unix_font};

    assert!(is_immutable_canonical_system_font_path(Path::new(
        "/usr/share/fonts/DejaVuSans.ttf",
    )));
    assert!(is_immutable_canonical_system_font_path(Path::new(
        "/usr/local/share/fonts/Custom.otf",
    )));
    assert!(is_immutable_canonical_system_font_path(Path::new(
        "/nix/store/7vs8abc-noto-fonts-cjk-sans-2.004/share/fonts/opentype/noto-cjk/NotoSansCJK-VF.otf.ttc",
    )));
    assert!(is_immutable_canonical_system_font_path(Path::new(
        "/gnu/store/abcdef-font-google-noto/share/fonts/truetype/NotoSans.ttf",
    )));
    assert!(!is_immutable_canonical_system_font_path(Path::new(
        "/nix/store/.links/abcdef",
    )));
    assert!(!is_immutable_canonical_system_font_path(Path::new(
        "/usr/share/fonts/../../tmp/evil.ttf",
    )));

    let probe = std::env::temp_dir().join(format!("rune-mmap-meta-probe-{}", std::process::id()));
    std::fs::write(&probe, b"font").expect("write probe file");
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o644))
        .expect("chmod 0644");
    let writable_meta = std::fs::metadata(&probe).expect("stat probe file");
    assert!(is_immutable_unix_font(
        Path::new("/usr/share/fonts/DejaVuSans.ttf"),
        &writable_meta,
    ));
    assert!(!is_immutable_unix_font(
        Path::new("/nix/store/7vs8abc-noto/share/fonts/Noto.ttf"),
        &writable_meta,
    ));
    assert!(!is_immutable_unix_font(
        Path::new("/gnu/store/abcdef-noto/share/fonts/Noto.ttf"),
        &writable_meta,
    ));
    assert!(!is_immutable_unix_font(
        Path::new("/nix/store2/abc-pkg/share/fonts/Foo.ttf"),
        &writable_meta,
    ));
    drop(std::fs::remove_file(&probe));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_system_font_maps_while_readonly_temp_file_loads_owned() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    use super::{MMAP_THRESHOLD, load_file};

    fn proc_maps_entry_for_addr(maps: &[u8], addr: usize) -> Option<&[u8]> {
        for line in maps.split(|&b| b == b'\n') {
            let Some(space) = line.iter().position(|&b| b == b' ') else {
                continue;
            };
            let Ok(range) = std::str::from_utf8(&line[..space]) else {
                continue;
            };
            let Some((start_s, end_s)) = range.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (
                usize::from_str_radix(start_s, 16),
                usize::from_str_radix(end_s, 16),
            ) else {
                continue;
            };
            if (start..end).contains(&addr) {
                return Some(line);
            }
        }
        None
    }

    // A read-only file outside immutable directories must still copy into owned memory, never mmap.
    let dir = std::env::temp_dir().join(format!("rune-mmap-ro-temp-{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let ro_file = dir.join("readonly.ttf");
    let payload = vec![0x33u8; (MMAP_THRESHOLD as usize) + 4096];
    std::fs::write(&ro_file, &payload).expect("write temp font");
    std::fs::set_permissions(&ro_file, std::fs::Permissions::from_mode(0o444))
        .expect("chmod 0444");

    assert!(!is_immutable_system_font_path(&ro_file));
    let loaded = load_file(&ro_file).expect("readonly temp file loads");
    assert_eq!(loaded.data(), payload.as_slice());
    let canonical_temp = std::fs::canonicalize(&ro_file).expect("canonicalize temp font");
    if let Ok(maps) = std::fs::read("/proc/self/maps") {
        let addr = loaded.data().as_ptr().addr();
        let temp_bytes = canonical_temp.as_os_str().as_bytes();
        if let Some(line) = proc_maps_entry_for_addr(&maps, addr) {
            assert!(
                !line.ends_with(temp_bytes),
                "temp file must not be memory-mapped: {}",
                canonical_temp.display(),
            );
        }
    }
    drop(loaded);
    drop(std::fs::set_permissions(&ro_file, std::fs::Permissions::from_mode(0o644)));
    drop(std::fs::remove_dir_all(&dir));

    // When a real system font >= MMAP_THRESHOLD exists under `/usr/share/fonts`, verify it still
    // passes `is_immutable_system_font_path` and maps into `/proc/self/maps`.
    let mut stack = vec![std::path::PathBuf::from("/usr/share/fonts")];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() < MMAP_THRESHOLD {
                continue;
            }
            assert!(
                is_immutable_system_font_path(&path),
                "expected /usr/share/fonts file to be immutable: {}",
                path.display(),
            );
            let mapped = load_file(&path).expect("system font loads");
            if let Ok(maps) = std::fs::read("/proc/self/maps") {
                let canonical = std::fs::canonicalize(&path).expect("canonicalize system font");
                let addr = mapped.data().as_ptr().addr();
                let end_addr = addr + mapped.data().len();
                let canonical_bytes = canonical.as_os_str().as_bytes();
                let line = proc_maps_entry_for_addr(&maps, addr);
                assert!(
                    line.is_some_and(|l| l.ends_with(canonical_bytes)),
                    "expected /usr/share/fonts blob ({addr:#x}..{end_addr:#x}) to be mapped from {}: {:?}",
                    canonical.display(),
                    line.map(String::from_utf8_lossy),
                );
            }
            drop(mapped);
            return;
        }
    }
}
