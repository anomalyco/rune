//! Cross-OS integration test exercising the real `rune-update-sign manifest --from-bundle` CLI
//! binary through `StaticJsonFeed::external_artifact_url` with `windows-x64-setup` alias fallback.

#![cfg(all(
    feature = "manifest-sign",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use rune_update::feed::{CheckCtx, Feed, FeedOutcome, StaticJsonFeed};
use rune_update::model::{
    BuildChannel, InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform,
};
use rune_update::packaging::manifest::{generate_keypair, sha256_checksum};
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};

fn sign_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_rune-update-sign"))
}

struct StaticTransport(HashMap<String, String>);

impl Transport for StaticTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let body = self
            .0
            .get(&req.url)
            .cloned()
            .unwrap_or_default()
            .into_bytes();
        let status = if self.0.contains_key(&req.url) {
            200
        } else {
            404
        };
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: Box::new(Cursor::new(body)),
        })
    }
}

#[test]
fn rune_update_sign_from_bundle_feeds_external_artifact_url_with_alias() {
    let sb = std::env::temp_dir().join(format!(
        "rune-sign-from-bundle-it-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&sb).ok();
    std::fs::create_dir_all(&sb).unwrap();

    let kp = generate_keypair().expect("keygen");
    let key_file = sb.join("signing.key");
    std::fs::write(&key_file, kp.secret_key_base64().as_str()).unwrap();

    let zip_bytes = b"PK-zip-archive-bytes";
    let setup_bytes = b"MZ-setup-exe-bytes";
    let receipt_path = sb.join("acme-2.1.0-windows-x86_64.bundle.json");
    let receipt_json = rune_json::json!({
        "schema": 1,
        "app_id": "com.acme.studio",
        "name": "Acme Studio",
        "executable": "acme.exe",
        "version": "2.1.0",
        "build_version": "2.1.0",
        "target": "x86_64-pc-windows-msvc",
        "signed": true,
        "notarized": false,
        "artifacts": [
            {
                "format": "win-dir",
                "path": "dist/acme-2.1.0-windows-x86_64",
                "bytes": 0,
                "sha256": null,
                "blake3": null
            },
            {
                "format": "win-zip",
                "path": "dist/acme-2.1.0-windows-x86_64.zip",
                "bytes": zip_bytes.len(),
                "sha256": sha256_checksum(zip_bytes).to_hex(),
                "blake3": null
            },
            {
                "format": "win-setup",
                "path": "dist/acme-2.1.0-windows-x86_64-setup.exe",
                "bytes": setup_bytes.len(),
                "sha256": sha256_checksum(setup_bytes).to_hex(),
                "blake3": null
            }
        ]
    });
    std::fs::write(&receipt_path, rune_json::to_vec(&receipt_json).unwrap()).unwrap();

    let out_manifest = sb.join("latest.json");
    let output = Command::new(sign_bin())
        .args([
            "manifest",
            "--app",
            "acme",
            "--artifact",
            "desktop",
            "--channel",
            "stable",
            "--sequence",
            "42",
            "--from-bundle",
        ])
        .arg(&receipt_path)
        .arg("--key-file")
        .arg(&key_file)
        .arg("--out")
        .arg(&out_manifest)
        .output()
        .expect("run rune-update-sign");
    assert!(
        output.status.success(),
        "rune-update-sign failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let manifest_body = std::fs::read_to_string(&out_manifest).expect("read latest.json");
    let manifest_url = "https://releases.acme.test/stable/latest.json";
    let mut routes = HashMap::new();
    routes.insert(manifest_url.to_owned(), manifest_body);
    let transport = StaticTransport(routes);
    let ctx = CheckCtx {
        transport: &transport,
        platform: TargetPlatform {
            os: TargetOs::Windows,
            arch: TargetArch::X86_64,
            install: InstallKind::WindowsBundle,
        },
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &[],
        cache: None,
    };

    let feed = StaticJsonFeed::new(manifest_url);
    assert_eq!(
        feed.external_artifact_url(&ctx, "windows-x64-setup")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.1.0-windows-x86_64-setup.exe")
    );
    assert_eq!(
        feed.external_artifact_url(&ctx, "windows-x86_64-setup")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.1.0-windows-x86_64-setup.exe")
    );

    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn rune_update_sign_from_bundle_linux_appimage_selects_x64_appimage() {
    let sb = std::env::temp_dir().join(format!(
        "rune-sign-from-bundle-linux-it-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&sb).ok();
    std::fs::create_dir_all(&sb).unwrap();

    let kp = generate_keypair().expect("keygen");
    let key_file = sb.join("signing.key");
    std::fs::write(&key_file, kp.secret_key_base64().as_str()).unwrap();

    let appimage_bytes = b"ELF-linux-appimage-bytes";
    let deb_bytes = b"debian-package-bytes";
    let receipt_path = sb.join("acme-2.2.0-linux-x86_64.bundle.json");
    let receipt_json = rune_json::json!({
        "schema": 1,
        "app_id": "com.acme.studio",
        "name": "Acme Studio",
        "executable": "acme",
        "version": "2.2.0",
        "build_version": "2.2.0",
        "target": "x86_64-unknown-linux-gnu",
        "signed": false,
        "notarized": false,
        "artifacts": [
            {
                "format": "linux-dir",
                "path": "dist/acme-2.2.0-linux-x86_64",
                "bytes": 0,
                "sha256": null,
                "blake3": null
            },
            {
                "format": "appimage",
                "path": "dist/acme-2.2.0-linux-x86_64.AppImage",
                "bytes": appimage_bytes.len(),
                "sha256": sha256_checksum(appimage_bytes).to_hex(),
                "blake3": null
            },
            {
                "format": "deb",
                "path": "dist/acme-2.2.0-linux-amd64.deb",
                "bytes": deb_bytes.len(),
                "sha256": sha256_checksum(deb_bytes).to_hex(),
                "blake3": null
            }
        ]
    });
    std::fs::write(&receipt_path, rune_json::to_vec(&receipt_json).unwrap()).unwrap();

    let out_manifest = sb.join("latest.json");
    let output = Command::new(sign_bin())
        .args([
            "manifest",
            "--app",
            "acme",
            "--artifact",
            "desktop",
            "--channel",
            "stable",
            "--sequence",
            "43",
            "--from-bundle",
        ])
        .arg(&receipt_path)
        .arg("--key-file")
        .arg(&key_file)
        .arg("--out")
        .arg(&out_manifest)
        .output()
        .expect("run rune-update-sign");
    assert!(
        output.status.success(),
        "rune-update-sign failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let manifest_body = std::fs::read_to_string(&out_manifest).expect("read latest.json");
    let manifest_url = "https://releases.acme.test/stable/latest.json";
    let mut routes = HashMap::new();
    routes.insert(manifest_url.to_owned(), manifest_body);
    let transport = StaticTransport(routes);
    let ctx = CheckCtx {
        transport: &transport,
        platform: TargetPlatform {
            os: TargetOs::Linux,
            arch: TargetArch::X86_64,
            install: InstallKind::Linux(LinuxPkgKind::AppImage),
        },
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets: &["linux-x64-appimage", "linux-x86_64-appimage"],
        cache: None,
    };

    let feed = StaticJsonFeed::new(manifest_url);
    let FeedOutcome::Available(candidate) = feed.check(&ctx).expect("check feed") else {
        panic!("expected FeedOutcome::Available for linux-x64-appimage");
    };
    assert_eq!(candidate.target_key, "linux-x64-appimage");
    assert_eq!(candidate.offer.version, "2.2.0");
    assert_eq!(
        feed.external_artifact_url(&ctx, "linux-x64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.2.0-linux-x86_64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url(&ctx, "linux-x86_64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.2.0-linux-x86_64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url(&ctx, "linux-x64-deb").as_deref(),
        Some("https://releases.acme.test/stable/acme-2.2.0-linux-amd64.deb")
    );

    let default_ctx = CheckCtx {
        preferred_targets: &[],
        ..ctx
    };
    let FeedOutcome::Available(default_candidate) = feed
        .check(&default_ctx)
        .expect("check feed with empty preferred_targets")
    else {
        panic!("expected FeedOutcome::Available for default Linux AppImage lookup");
    };
    assert_eq!(default_candidate.target_key, "linux-x64-appimage");

    std::fs::remove_dir_all(&sb).ok();
}