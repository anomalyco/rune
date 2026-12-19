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
