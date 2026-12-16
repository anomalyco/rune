//! Cross-OS unit tests for `<stem>.bundle.json` receipt ingestion, signed `latest.json`
//! generation, and `Feed::external_artifact_url` (`StaticJsonFeed` + `GitHubReleasesFeed`)
//! including `windows-x64-setup` <-> `windows-x86_64-setup` and `windows-arm64-setup` <->
//! `windows-aarch64-setup` architecture alias fallback.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::Cursor;

use crate::feed::{
    CheckCtx, Feed, FeedOutcome, GitHubReleasesFeed, ManifestCache, StaticJsonFeed,
};
use crate::model::{
    BuildChannel, InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform,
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

fn linux_ctx<'a>(
    transport: &'a dyn Transport,
    arch: TargetArch,
    preferred_targets: &'a [&'a str],
    cache: Option<&'a ManifestCache>,
) -> CheckCtx<'a> {
    CheckCtx {
        transport,
        platform: TargetPlatform {
            os: TargetOs::Linux,
            arch,
            install: InstallKind::Linux(LinuxPkgKind::AppImage),
        },
        current_version: "1.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Stable,
        feed_channel: "stable",
        rollout_bucket: 0,
        preferred_targets,
        cache,
    }
}

#[test]
fn linux_bundle_receipts_map_appimage_keys_preserve_overrides_and_resolve_aliases() {
    let x64_app = b"ELF-x64-appimage";
    let x64_deb = b"deb-x64-payload";
    let arm64_app = b"ELF-arm64-appimage";
    let arm64_deb = b"deb-arm64-payload";

    let x64_receipt = serde_json::json!({
        "schema": 1,
        "app_id": "com.acme.studio",
        "name": "Acme Studio",
        "executable": "acme",
        "version": "2.0.0",
        "build_version": "2.0.0",
        "target": "x86_64-unknown-linux-gnu",
        "signed": false,
        "notarized": false,
        "artifacts": [
            {
                "format": "linux-dir",
                "path": "dist/acme-2.0.0-linux-x86_64",
                "bytes": 0,
                "sha256": null,
                "blake3": null
            },
            {
                "format": "appimage",
                "path": "dist/acme-2.0.0-linux-x86_64.AppImage",
                "bytes": x64_app.len(),
                "sha256": sha256_checksum(x64_app).to_hex(),
                "blake3": null
            },
            {
                "format": "deb",
                "path": "dist/acme-2.0.0-linux-amd64.deb",
                "bytes": x64_deb.len(),
                "sha256": sha256_checksum(x64_deb).to_hex(),
                "blake3": null
            }
        ]
    })
    .to_string();

    let arm64_receipt = serde_json::json!({
        "schema": 1,
        "app_id": "com.acme.studio",
        "name": "Acme Studio",
        "executable": "acme",
        "version": "2.0.0",
        "build_version": "2.0.0",
        "target": "aarch64-unknown-linux-gnu",
        "signed": false,
        "notarized": false,
        "artifacts": [
            {
                "format": "linux-dir",
                "path": "dist/acme-2.0.0-linux-aarch64",
                "bytes": 0,
                "sha256": null,
                "blake3": null
            },
            {
                "format": "appimage",
                "path": "dist/acme-2.0.0-linux-aarch64.AppImage",
                "bytes": arm64_app.len(),
                "sha256": sha256_checksum(arm64_app).to_hex(),
                "blake3": null
            },
            {
                "format": "deb",
                "path": "dist/acme-2.0.0-linux-arm64.deb",
                "bytes": arm64_deb.len(),
                "sha256": sha256_checksum(arm64_deb).to_hex(),
                "blake3": null
            }
        ]
    })
    .to_string();

    let mut targets = parse_bundle_receipt_str(&x64_receipt, None, None)
        .expect("parse x64 linux receipt")
        .targets;
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].target_key, "linux-x64-appimage");
    assert_eq!(targets[1].target_key, "linux-x86_64-deb");

    let arm64_targets = parse_bundle_receipt_str(&arm64_receipt, None, None)
        .expect("parse arm64 linux receipt")
        .targets;
    assert_eq!(arm64_targets.len(), 2);
    assert_eq!(arm64_targets[0].target_key, "linux-arm64-appimage");
    assert_eq!(arm64_targets[1].target_key, "linux-aarch64-deb");
    targets.extend(arm64_targets);

    let kp = generate_keypair().expect("keygen");
    let manifest_json = build_and_sign_manifest(
        &ManifestBuildInput {
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "stable".to_owned(),
            sequence: 8,
            version: "2.0.0".to_owned(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets,
        },
        Some(kp.secret_key()),
    )
    .expect("sign linux manifest");

    let manifest_url = "https://releases.acme.test/stable/latest.json";
    let mut routes = HashMap::new();
    routes.insert(manifest_url.to_owned(), manifest_json);
    let transport = MapTransport { routes };
    let cache = ManifestCache::new();
    let feed = StaticJsonFeed::new(manifest_url);

    let x64_ctx = linux_ctx(
        &transport,
        TargetArch::X86_64,
        &["linux-x64-appimage", "linux-x86_64-appimage"],
        Some(&cache),
    );
    let FeedOutcome::Available(x64_cand) = feed.check(&x64_ctx).expect("check x64 feed") else {
        panic!("expected FeedOutcome::Available for linux-x64-appimage");
    };
    assert_eq!(x64_cand.target_key, "linux-x64-appimage");
    assert_eq!(x64_cand.offer.version, "2.0.0");

    let arm64_ctx = linux_ctx(
        &transport,
        TargetArch::Aarch64,
        &["linux-arm64-appimage", "linux-aarch64-appimage"],
        Some(&cache),
    );
    let FeedOutcome::Available(arm64_cand) =
        feed.check(&arm64_ctx).expect("check arm64 feed")
    else {
        panic!("expected FeedOutcome::Available for linux-arm64-appimage");
    };
    assert_eq!(arm64_cand.target_key, "linux-arm64-appimage");

    assert_eq!(
        feed.external_artifact_url(&x64_ctx, "linux-x64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-x86_64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url(&x64_ctx, "linux-x86_64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-x86_64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url(&x64_ctx, "linux-x64-deb")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-amd64.deb")
    );
    assert_eq!(
        feed.external_artifact_url(&x64_ctx, "linux-x86_64-deb")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-amd64.deb")
    );
    assert_eq!(
        feed.external_artifact_url(&arm64_ctx, "linux-arm64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-aarch64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url(&arm64_ctx, "linux-aarch64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-aarch64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url(&arm64_ctx, "linux-arm64-deb")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-arm64.deb")
    );
    assert_eq!(
        feed.external_artifact_url(&arm64_ctx, "linux-aarch64-deb")
            .as_deref(),
        Some("https://releases.acme.test/stable/acme-2.0.0-linux-arm64.deb")
    );

    // Explicit `target_key` overrides stay verbatim and exercise the reverse alias directions.
    let override_x64 = serde_json::json!({
        "schema": 1,
        "target": "x86_64-unknown-linux-gnu",
        "version": "2.0.0",
        "artifacts": [
            {
                "format": "appimage",
                "path": "dist/legacy-x64.AppImage",
                "bytes": x64_app.len(),
                "sha256": sha256_checksum(x64_app).to_hex(),
                "target_key": "linux-x86_64-appimage"
            },
            {
                "format": "deb",
                "path": "dist/short-x64.deb",
                "bytes": x64_deb.len(),
                "sha256": sha256_checksum(x64_deb).to_hex(),
                "target_key": "linux-x64-deb"
            }
        ]
    })
    .to_string();
    let override_arm64 = serde_json::json!({
        "schema": 1,
        "target": "aarch64-unknown-linux-gnu",
        "version": "2.0.0",
        "artifacts": [
            {
                "format": "appimage",
                "path": "dist/legacy-arm64.AppImage",
                "bytes": arm64_app.len(),
                "sha256": sha256_checksum(arm64_app).to_hex(),
                "target_key": "linux-aarch64-appimage"
            },
            {
                "format": "deb",
                "path": "dist/short-arm64.deb",
                "bytes": arm64_deb.len(),
                "sha256": sha256_checksum(arm64_deb).to_hex(),
                "target_key": "linux-arm64-deb"
            }
        ]
    })
    .to_string();

    let mut override_targets = parse_bundle_receipt_str(&override_x64, None, None)
        .expect("parse x64 override receipt")
        .targets;
    override_targets.extend(
        parse_bundle_receipt_str(&override_arm64, None, None)
            .expect("parse arm64 override receipt")
            .targets,
    );
    let override_keys: Vec<&str> = override_targets
        .iter()
        .map(|t| t.target_key.as_str())
        .collect();
    assert_eq!(
        override_keys,
        [
            "linux-x86_64-appimage",
            "linux-x64-deb",
            "linux-aarch64-appimage",
            "linux-arm64-deb",
        ]
    );

    let override_manifest = build_and_sign_manifest(
        &ManifestBuildInput {
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "stable".to_owned(),
            sequence: 9,
            version: "2.0.0".to_owned(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets: override_targets,
        },
        Some(kp.secret_key()),
    )
    .expect("sign override manifest");
    assert_eq!(
        feed.external_artifact_url_from_body(&override_manifest, "linux-x64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/legacy-x64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url_from_body(&override_manifest, "linux-x86_64-deb")
            .as_deref(),
        Some("https://releases.acme.test/stable/short-x64.deb")
    );
    assert_eq!(
        feed.external_artifact_url_from_body(&override_manifest, "linux-arm64-appimage")
            .as_deref(),
        Some("https://releases.acme.test/stable/legacy-arm64.AppImage")
    );
    assert_eq!(
        feed.external_artifact_url_from_body(&override_manifest, "linux-aarch64-deb")
            .as_deref(),
        Some("https://releases.acme.test/stable/short-arm64.deb")
    );
}