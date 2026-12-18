//! Tests for [`crate::platform::make_platform`], [`crate::platform::make_platform_with`], and
//! [`crate::platform::PlatformBuilder`].

#![forbid(unsafe_code)]

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::UpdaterConfig;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use crate::hooks::{ExternalOpen, UpdateHooks};
use crate::model::{Checksum, DeliveryMode, Payload, PayloadFormat, UpdateError, UpdateOffer};
use crate::platform::{PlatformBuilder, make_platform, make_platform_with};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};

struct StubTransport {
    calls: AtomicUsize,
}

impl StubTransport {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl Transport for StubTransport {
    fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: Box::new(Cursor::new(Vec::new())),
        })
    }
}

struct StubFeed {
    version: String,
    ping_transport: bool,
    checks: AtomicUsize,
}

impl StubFeed {
    fn new(version: &str) -> Self {
        Self {
            version: version.to_owned(),
            ping_transport: true,
            checks: AtomicUsize::new(0),
        }
    }
}

impl Feed for StubFeed {
    fn id(&self) -> &str {
        "stub-feed"
    }

    fn check(&self, ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        self.checks.fetch_add(1, Ordering::Relaxed);
        if self.ping_transport {
            let _ = ctx.transport.get(&HttpRequest {
                url: "https://updates.example.com/latest.json".to_owned(),
                headers: Vec::new(),
                timeout: None,
            })?;
        }
        if ctx.current_version == self.version {
            return Ok(FeedOutcome::UpToDate);
        }
        let target_key = ctx
            .preferred_targets
            .first()
            .copied()
            .unwrap_or("default-target")
            .to_owned();
        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version: self.version.clone(),
                channel: ctx.build_channel,
                sequence: None,
                notes: None,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(Payload {
                    url: "https://updates.example.com/app.tar.zst".to_owned(),
                    checksum: Checksum::from_hex_sha256(&"ab".repeat(32)).unwrap(),
                    size: 16,
                    format: PayloadFormat::TarZst,
                    deltas: Vec::new(),
                    signature: None,
                }),
            },
            app: "demo".to_owned(),
            artifact: "demo".to_owned(),
            channel: ctx.feed_channel.to_owned(),
            target_key,
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        })))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
struct RecordingHooks {
    opened_external: AtomicBool,
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl RecordingHooks {
    fn new() -> Self {
        Self {
            opened_external: AtomicBool::new(false),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl UpdateHooks for RecordingHooks {
    fn open_external_url(&self, _url: &str) -> Result<ExternalOpen, String> {
        self.opened_external.store(true, Ordering::Relaxed);
        Ok(ExternalOpen::Handled)
    }
}

#[test]
fn platform_builder_is_send_and_none_without_feed() {
    fn assert_send<T: Send>() {}
    assert_send::<PlatformBuilder>();

    let cfg = UpdaterConfig::new("Demo", "1.0.0");
    assert!(make_platform(Path::new("/nonexistent/demo"), &cfg).is_none());
    assert!(
        PlatformBuilder::new("/nonexistent/demo", cfg.clone())
            .build()
            .is_none()
    );
    // An empty path has no parent/file_name and is rejected on every OS (including Windows, where
    // a missing exe inside a valid directory is treated as a repairable interrupted swap).
    assert!(
        make_platform_with(
            Path::new(""),
            &cfg,
            Arc::new(StubFeed::new("2.0.0")),
            Arc::new(StubTransport::new()),
        )
        .is_none()
    );
    #[cfg(not(windows))]
    assert!(
        make_platform_with(
            Path::new("/nonexistent/demo"),
            &cfg,
            Arc::new(StubFeed::new("2.0.0")),
            Arc::new(StubTransport::new()),
        )
        .is_none()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_make_platform_with_and_builder_wire_feed_transport_store_hooks_and_options() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::linux::LinuxUpdateConfig;
    use crate::linux::unpacked::{INSTALL_SCHEMA, InstallReceipt, write_install_receipt};
    use crate::machine::Target;
    use crate::model::BuildChannel;
    use crate::store::MemoryUpdateStore;
    use crate::trust::{SignatureMode, TrustPolicy};

    let pid = std::process::id();
    let sb = std::env::temp_dir().join(format!("rune-update-platform-builder-linux-{pid}"));
    std::fs::remove_dir_all(&sb).ok();
    let root = sb.join("install");
    let updates = sb.join("updates");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o700)).unwrap();

    let exe = root.join("bin/demo");
    std::fs::write(&exe, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    write_install_receipt(
        &root,
        &InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: "stable".to_owned(),
            installed_at: 1,
            xdg_registered: false,
            installed_icons: Vec::new(),
        },
    )
    .unwrap();

    let mut cfg = UpdaterConfig::new("demo", "1.0.0")
        .with_updates_dir(&updates)
        .with_trust(TrustPolicy {
            signature_mode: SignatureMode::Disabled,
            ..TrustPolicy::default()
        });
    cfg.build_channel = BuildChannel::Stable;
    cfg.feed_channel = "stable".to_owned();

    // Without a feed, both `make_platform`, `linux::platform`, and `PlatformBuilder` return `None`.
    assert!(make_platform(&exe, &cfg).is_none());
    assert!(crate::linux::platform(&exe, &cfg).is_none());
    assert!(PlatformBuilder::new(&exe, cfg.clone()).build().is_none());

    // `make_platform_with` wires the feed + transport and can check for updates immediately.
    let feed = Arc::new(StubFeed::new("2.0.0"));
    let transport = Arc::new(StubTransport::new());
    let plat = make_platform_with(&exe, &cfg, feed.clone(), transport.clone())
        .expect("make_platform_with must construct Linux backend");
    assert_eq!(plat.version(), "1.0.0");
    assert_eq!(
        plat.check().expect("check must succeed"),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    assert_eq!(feed.checks.load(Ordering::Relaxed), 1);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);

    // Default store path (`updates/store.json`) was wired by `make_platform_with`.
    assert!(
        updates.join("store.json").is_file(),
        "default Linux store.json should be persisted by startup_housekeeping"
    );

    // `PlatformBuilder` wires custom store, hooks, and Linux options (e.g. `allow_local_channel`).
    let mut local_cfg = cfg.clone();
    local_cfg.build_channel = BuildChannel::Local;
    assert!(
        make_platform_with(&exe, &local_cfg, feed.clone(), transport.clone()).is_none(),
        "Local build channel must still be rejected by default"
    );

    let hooks = Arc::new(RecordingHooks::new());
    let linux_opts = LinuxUpdateConfig::from_updater(&local_cfg).with_allow_local_channel(true);
    let custom = PlatformBuilder::new(&exe, local_cfg)
        .feed(Arc::new(StubFeed::new("2.0.0")))
        .transport(transport.clone())
        .store(Arc::new(MemoryUpdateStore::default()))
        .hooks(hooks.clone())
        .linux(linux_opts)
        .build()
        .expect("PlatformBuilder with allow_local_channel should construct Linux backend");
    custom
        .external_install("https://updates.example.com/download")
        .expect("custom hooks handle external_install");
    assert!(hooks.opened_external.load(Ordering::Relaxed));

    // Omitting `.transport(...)` uses the default `net` transport when compiled with `feature = "net"`,
    // and fails closed (`None`) when built without `net`.
    let no_transport = PlatformBuilder::new(&exe, cfg)
        .feed(Arc::new(StubFeed::new("1.0.0")))
        .build();
    #[cfg(feature = "net")]
    assert!(no_transport.is_some());
    #[cfg(not(feature = "net"))]
    assert!(no_transport.is_none());

    std::fs::remove_dir_all(&sb).ok();
}

#[cfg(target_os = "macos")]
#[test]
fn macos_make_platform_with_and_builder_wire_feed_transport_store_hooks_and_options() {
    use crate::machine::Target;
    use crate::macos::MacUpdateConfig;
    use crate::store::MemoryUpdateStore;
    use crate::trust::{MacTeamPolicy, SignatureMode, TrustPolicy};

    let pid = std::process::id();
    let sb = std::env::temp_dir().join(format!("rune-update-platform-builder-macos-{pid}"));
    std::fs::remove_dir_all(&sb).ok();
    let app = sb.join("Demo.app");
    let exe = app.join("Contents/MacOS/Demo");
    let updates = sb.join("updates");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.acme.demo</string>
<key>CFBundleShortVersionString</key><string>1.0.0</string>
<key>CFBundleExecutable</key><string>Demo</string>
</dict></plist>"#;
    std::fs::write(app.join("Contents/Info.plist"), plist).unwrap();

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(&updates)
        .with_trust(TrustPolicy {
            signature_mode: SignatureMode::Disabled,
            mac_team: MacTeamPolicy::Disabled,
            ..TrustPolicy::default()
        });
    cfg.bundle_id = "com.acme.demo".to_owned();
    cfg.prewarm = false;

    assert!(make_platform(&exe, &cfg).is_none());
    assert!(crate::macos::platform(&exe, &cfg).is_none());
    assert!(PlatformBuilder::new(&exe, cfg.clone()).build().is_none());

    let feed = Arc::new(StubFeed::new("2.0.0"));
    let transport = Arc::new(StubTransport::new());
    let plat = make_platform_with(&exe, &cfg, feed.clone(), transport.clone())
        .expect("make_platform_with must construct MacPlatform");
    assert_eq!(plat.version(), "1.0.0");
    assert_eq!(
        plat.check().expect("check must succeed"),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    assert_eq!(feed.checks.load(Ordering::Relaxed), 1);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);

    let hooks = Arc::new(RecordingHooks::new());
    let mut wrong_id_cfg = cfg.clone();
    wrong_id_cfg.bundle_id = "com.other.app".to_owned();
    assert!(
        make_platform_with(&exe, &wrong_id_cfg, feed.clone(), transport.clone()).is_none(),
        "mismatched bundle ID must be rejected by default"
    );
    let mac_opts = MacUpdateConfig {
        allow_any_bundle_id: true,
        ..MacUpdateConfig::default()
    };
    let custom = PlatformBuilder::new(&exe, wrong_id_cfg)
        .feed(feed)
        .transport(transport)
        .store(Arc::new(MemoryUpdateStore::default()))
        .hooks(hooks.clone())
        .macos(mac_opts)
        .build()
        .expect("PlatformBuilder with MacUpdateConfig should construct MacPlatform");
    custom
        .external_install("https://updates.example.com/download")
        .expect("custom hooks handle external_install");
    assert!(hooks.opened_external.load(Ordering::Relaxed));

    std::fs::remove_dir_all(&sb).ok();
}

#[cfg(windows)]
#[test]
fn windows_make_platform_with_and_builder_wire_feed_transport_store_hooks_and_options() {
    use crate::machine::Target;
    use crate::store::MemoryUpdateStore;
    use crate::trust::{SignatureMode, TrustPolicy, WindowsPublisherPolicy};
    use crate::windows::WindowsOptions;

    let pid = std::process::id();
    let sb = std::env::temp_dir().join(format!("rune-update-platform-builder-win-{pid}"));
    std::fs::remove_dir_all(&sb).ok();
    let root = sb.join("App");
    let updates = sb.join("updates");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&updates).unwrap();
    let exe = root.join("demo.exe");
    std::fs::write(&exe, b"MZ-v1").unwrap();

    let cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(&updates)
        .with_trust(TrustPolicy {
            signature_mode: SignatureMode::Disabled,
            windows_publisher: WindowsPublisherPolicy::Disabled,
            ..TrustPolicy::default()
        });

    assert!(make_platform(&exe, &cfg).is_none());
    assert!(crate::windows::platform(&exe, &cfg).is_none());
    assert!(PlatformBuilder::new(&exe, cfg.clone()).build().is_none());
    // Rejects invalid `UpdaterConfig` via `WindowsPlatform::build`.
    let invalid_cfg = UpdaterConfig::new("", "1.0.0");
    assert!(
        make_platform_with(
            &exe,
            &invalid_cfg,
            Arc::new(StubFeed::new("2.0.0")),
            Arc::new(StubTransport::new()),
        )
        .is_none()
    );
    // An `updates_dir` inside the install root is redirected outside `root` by
    // `default_updates_dir`, so construction still succeeds without placing store files in `root`.
    let inside_cfg = cfg.clone().with_updates_dir(&root);
    assert!(
        make_platform_with(
            &exe,
            &inside_cfg,
            Arc::new(StubFeed::new("2.0.0")),
            Arc::new(StubTransport::new()),
        )
        .is_some()
    );
    assert!(!root.join("updater-store.json").exists());

    let feed = Arc::new(StubFeed::new("2.0.0"));
    let transport = Arc::new(StubTransport::new());
    let plat = make_platform_with(&exe, &cfg, feed.clone(), transport.clone())
        .expect("make_platform_with must construct WindowsPlatform");
    assert_eq!(plat.version(), "1.0.0");
    assert_eq!(
        plat.check().expect("check must succeed"),
        Some(Target::Restart("2.0.0".to_owned()))
    );
    assert_eq!(feed.checks.load(Ordering::Relaxed), 1);
    assert_eq!(transport.calls.load(Ordering::Relaxed), 1);

    let hooks = Arc::new(RecordingHooks::new());
    let custom = PlatformBuilder::new(&exe, cfg)
        .feed(feed)
        .transport(transport)
        .store(Arc::new(MemoryUpdateStore::default()))
        .hooks(hooks.clone())
        .windows(WindowsOptions {
            force_owned: true,
            ..WindowsOptions::default()
        })
        .build()
        .expect("PlatformBuilder with WindowsOptions should construct WindowsPlatform");
    assert!(custom.supports_install_on_quit());
    custom
        .external_install("https://updates.example.com/download")
        .expect("custom hooks handle external_install");
    assert!(hooks.opened_external.load(Ordering::Relaxed));

    std::fs::remove_dir_all(&sb).ok();
}
