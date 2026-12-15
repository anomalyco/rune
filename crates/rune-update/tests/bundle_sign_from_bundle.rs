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

use rune_update::feed::{CheckCtx, Feed, StaticJsonFeed};
use rune_update::model::{BuildChannel, InstallKind, TargetArch, TargetOs, TargetPlatform};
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
            final_url: req.url.clone(),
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
    let receipt_json = serde_json::json!({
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
    std::fs::write(&receipt_path, receipt_json.to_string()).unwrap();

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