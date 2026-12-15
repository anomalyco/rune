//! Cross-OS unit tests for `<stem>.bundle.json` receipt ingestion, signed `latest.json`
//! generation, and `Feed::external_artifact_url` (`StaticJsonFeed` + `GitHubReleasesFeed`)
//! including `windows-x64-setup` <-> `windows-x86_64-setup` and `windows-arm64-setup` <->
//! `windows-aarch64-setup` architecture alias fallback.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::Cursor;

use crate::feed::{
    CheckCtx, Feed, GitHubReleasesFeed, ManifestCache, StaticJsonFeed,
};
use crate::model::{
    BuildChannel, InstallKind, TargetArch, TargetOs, TargetPlatform,
};
use crate::packaging::bundle_receipt::{
    FromBundleSpec, ingest_bundle_specs, load_bundle_receipt, parse_bundle_receipt_str,
    parse_from_bundle_spec,
};
use crate::packaging::manifest::{
    ManifestBuildInput, build_and_sign_manifest, generate_keypair, sha256_checksum,
};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

struct MapTransport {
    routes: HashMap<String, String>,
}

impl Transport for MapTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let Some(body) = self.routes.get(&req.url) else {
            return Ok(HttpResponse {
                status: 404,
                headers: Vec::new(),
                body: Box::new(Cursor::new(Vec::new())),
            });
        };
        Ok(HttpResponse {
            status: 200,
            headers: vec![("etag".to_owned(), "\"v1\"".to_owned())],
            body: Box::new(Cursor::new(body.as_bytes().to_vec())),
        })
    }
}

fn win_ctx<'a>(transport: &'a dyn Transport, cache: Option<&'a ManifestCache>) -> CheckCtx<'a> {
    CheckCtx {
        transport,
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
        cache,
    }
}

#[test]
fn bundle_receipt_ingests_win_setup_and_resolves_external_artifact_url_with_aliases() {
    let zip_bytes = b"zip-payload-v2";
    let setup_bytes = b"MZ-setup-overlay-v2";
    let zip_sha = sha256_checksum(zip_bytes).to_hex();
    let setup_sha = sha256_checksum(setup_bytes).to_hex();

    let receipt_json = serde_json::json!({
        "schema": 1,
        "app_id": "com.acme.studio",
        "name": "Acme Studio",
        "executable": "acme.exe",
        "version": "2.0.0",
        "build_version": "2.0.0",
        "target": "x86_64-pc-windows-msvc",
        "signed": true,
        "notarized": false,
        "artifacts": [
            {
                "format": "win-dir",
                "path": "dist/acme-2.0.0-windows-x86_64",
                "bytes": 0,
                "sha256": null,
                "blake3": null
            },
            {
                "format": "win-zip",
                "path": "dist/acme-2.0.0-windows-x86_64.zip",
                "bytes": zip_bytes.len(),
                "sha256": zip_sha,
                "blake3": null
            },
            {
                "format": "win-setup",
                "path": "dist/acme-2.0.0-windows-x86_64-setup.exe",
                "bytes": setup_bytes.len(),
                "sha256": setup_sha,
                "blake3": null
            }
        ]
    })
    .to_string();

    let ingested = parse_bundle_receipt_str(&receipt_json, None, None).expect("parse receipt");
    assert_eq!(ingested.targets.len(), 2);
    assert_eq!(ingested.targets[0].target_key, "windows-x86_64");
    assert_eq!(ingested.targets[1].target_key, "windows-x86_64-setup");
    assert_eq!(
        ingested.targets[1].url,
        "acme-2.0.0-windows-x86_64-setup.exe"
    );

    let kp = generate_keypair().expect("keygen");
    let manifest_json = build_and_sign_manifest(
        &ManifestBuildInput {
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "stable".to_owned(),
            sequence: 7,
            version: ingested.receipt.version.clone(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets: ingested.targets,
        },
        Some(kp.secret_key()),
    )
    .expect("sign manifest");

    let manifest_url = "https://releases.acme.test/stable/latest.json";
    let mut routes = HashMap::new();
    routes.insert(manifest_url.to_owned(), manifest_json.clone());
    let transport = MapTransport { routes };
    let cache = ManifestCache::new();
    let ctx = win_ctx(&transport, Some(&cache));
    let feed = StaticJsonFeed::new(manifest_url);

    // Exact target slug and x64 <-> x86_64 alias fallback both resolve cleanly.
    assert_eq!(
        feed.external_artifact_url(&ctx, "windows-x86_64-setup")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-windows-x86_64-setup.exe")
    );
    assert_eq!(
        feed.external_artifact_url(&ctx, "windows-x64-setup")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-windows-x86_64-setup.exe")
    );
    assert!(feed.external_artifact_url(&ctx, "windows-arm64-setup").is_none());
}

#[test]
fn arm64_alias_flat_manifest_and_github_feed_delegation() {
    let flat_manifest = serde_json::json!({
        "version": "3.1.0",
        "platforms": {
            "windows-arm64-setup": {
                "url": "acme-3.1.0-arm64-setup.exe",
                "size": 100,
                "sha256": sha256_checksum(b"arm64").to_hex()
            }
        }
    })
    .to_string();

    let gh_latest_url = "https://github.com/acme/studio/releases/latest/download/latest.json";
    let gh_api_url = "https://api.github.com/repos/acme/studio/releases/latest";
    let gh_api_body = serde_json::json!({
        "tag_name": "v3.1.0",
        "html_url": "https://github.com/acme/studio/releases/tag/v3.1.0",
        "assets": [
            {
                "name": "latest.json",
                "browser_download_url": gh_latest_url
            }
        ]
    })
    .to_string();

    let mut routes = HashMap::new();
    routes.insert(gh_latest_url.to_owned(), flat_manifest);
    routes.insert(gh_api_url.to_owned(), gh_api_body);
    let transport = MapTransport { routes };
    let ctx = win_ctx(&transport, None);

    let gh_cdn = GitHubReleasesFeed::latest_download("acme", "studio");
    assert_eq!(
        gh_cdn
            .external_artifact_url(&ctx, "windows-aarch64-setup")
            .as_deref(),
        Some("https://github.com/acme/studio/releases/latest/download/acme-3.1.0-arm64-setup.exe")
    );

    let gh_rest = GitHubReleasesFeed::rest_api("acme", "studio");
    assert_eq!(
        gh_rest
            .external_artifact_url(&ctx, "windows-arm64-setup")
            .as_deref(),
        Some("https://github.com/acme/studio/releases/latest/download/acme-3.1.0-arm64-setup.exe")
    );
}

#[test]
fn load_bundle_receipt_hashes_from_disk_and_parses_url_base() {
    let sb = std::env::temp_dir().join(format!("rune-bundle-rcpt-test-{}", std::process::id()));
    std::fs::remove_dir_all(&sb).ok();
    std::fs::create_dir_all(&sb).unwrap();

    let setup_file = sb.join("acme-1.5.0-windows-aarch64-setup.exe");
    std::fs::write(&setup_file, b"MZ-arm64-setup-bytes").unwrap();
    let receipt_path = sb.join("acme-1.5.0.bundle.json");
    let receipt_json = serde_json::json!({
        "schema": 1,
        "target": "windows-aarch64",
        "version": "1.5.0",
        "artifacts": [
            {
                "format": "win-setup",
                "path": "acme-1.5.0-windows-aarch64-setup.exe",
                "bytes": 0,
                "sha256": null
            }
        ]
    });
    std::fs::write(&receipt_path, receipt_json.to_string()).unwrap();

    let spec = parse_from_bundle_spec(&format!(
        "{}@https://cdn.acme.test/v1.5.0",
        receipt_path.display()
    ))
    .expect("parse --from-bundle spec");
    assert_eq!(spec.path, receipt_path);
    assert_eq!(spec.url_base.as_deref(), Some("https://cdn.acme.test/v1.5.0"));

    let (targets, ver) = ingest_bundle_specs(&[spec.clone()]).expect("ingest specs");
    assert_eq!(ver.as_deref(), Some("1.5.0"));
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].target_key, "windows-aarch64-setup");
    assert_eq!(
        targets[0].url,
        "https://cdn.acme.test/v1.5.0/acme-1.5.0-windows-aarch64-setup.exe"
    );
    assert_eq!(targets[0].checksum, sha256_checksum(b"MZ-arm64-setup-bytes"));

    // Duplicate target across two receipts fails closed.
    let dup = ingest_bundle_specs(&[
        spec,
        FromBundleSpec {
            path: receipt_path.clone(),
            url_base: None,
        },
    ]);
    assert!(dup.is_err());

    let loaded = load_bundle_receipt(&receipt_path, None).expect("load directly");
    assert_eq!(loaded.targets[0].url, "acme-1.5.0-windows-aarch64-setup.exe");

    std::fs::remove_dir_all(&sb).ok();
}
#[test]
fn ingest_bundle_specs_rejects_conflicting_release_versions() {
    let sb = std::env::temp_dir().join(format!(
        "rune-bundle-rcpt-ver-conflict-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&sb).ok();
    std::fs::create_dir_all(&sb).unwrap();

    let sha_a = sha256_checksum(b"win-a").to_hex();
    let sha_b = sha256_checksum(b"mac-b").to_hex();
    let r1 = sb.join("win.bundle.json");
    let r2 = sb.join("mac.bundle.json");
    std::fs::write(
        &r1,
        serde_json::json!({
            "schema": 1,
            "target": "windows-x86_64",
            "version": "1.5.0",
            "artifacts": [{ "format": "win-setup", "path": "a-setup.exe", "bytes": 5, "sha256": sha_a }]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        &r2,
        serde_json::json!({
            "schema": 1,
            "target": "aarch64-apple-darwin",
            "version": "2.0.0",
            "artifacts": [{ "format": "app-zip", "path": "b.app.zip", "bytes": 5, "sha256": sha_b }]
        })
        .to_string(),
    )
    .unwrap();

    let err = ingest_bundle_specs(&[
        FromBundleSpec { path: r1, url_base: None },
        FromBundleSpec { path: r2, url_base: None },
    ])
    .unwrap_err();
    assert!(
        err.to_string().contains("conflicting release versions"),
        "expected conflicting release versions error, got: {err}"
    );
    std::fs::remove_dir_all(&sb).ok();
}