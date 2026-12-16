//! Unit tests for runtime feed-channel switching (`ChannelSwitch`, `Feed::with_channel`,
//! `UpdaterService::set_feed_channel` / `set_feed_channel_with`, per-channel
//! `StoreData::sequences_by_channel` legacy seeding, and cross-channel staged receipt refusal on
//! macOS, Linux, and Windows).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::ChannelSwitch;
use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::feed::{
    AnomalyFeed, AnomalyProtocol, CheckCtx, Feed, FeedCandidate, FeedOutcome, VersionPolicy,
};
use crate::machine::{Target, View};
use crate::model::{
    BuildChannel, Checksum, DeliveryMode, InstallKind, LinuxPkgKind, Payload, PayloadFormat,
    TargetArch, TargetOs, TargetPlatform, UpdateError, UpdateErrorKind, UpdateOffer,
};
use crate::platform::{Platform, Report};
use crate::service::{Answer, UpdaterService};
use crate::store::{MemoryUpdateStore, StoreData, UpdateStore};
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use crate::trust::{SequenceState, SignatureMode};

struct MapTransport {
    routes: Mutex<HashMap<String, Vec<u8>>>,
    seen_urls: Mutex<Vec<String>>,
    seen_headers: Mutex<Vec<Vec<(String, String)>>>,
}

impl MapTransport {
    fn new() -> Self {
        Self {
            routes: Mutex::new(HashMap::new()),
            seen_urls: Mutex::new(Vec::new()),
            seen_headers: Mutex::new(Vec::new()),
        }
    }

    fn route(&self, url: impl Into<String>, body: impl Into<Vec<u8>>) {
        self.routes.lock().unwrap().insert(url.into(), body.into());
    }

    #[cfg(feature = "electron-yaml")]
    fn seen_urls(&self) -> Vec<String> {
        self.seen_urls.lock().unwrap().clone()
    }

    fn last_headers(&self) -> Vec<(String, String)> {
        self.seen_headers
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

impl Transport for MapTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.seen_urls.lock().unwrap().push(req.url.clone());
        self.seen_headers.lock().unwrap().push(req.headers.clone());
        let body = self.routes.lock().unwrap().get(&req.url).cloned();
        match body {
            Some(bytes) => Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(Cursor::new(bytes)),
            }),
            None => Ok(HttpResponse {
                status: 404,
                headers: Vec::new(),
                body: Box::new(Cursor::new(Vec::new())),
            }),
        }
    }
}

fn linux_plat() -> TargetPlatform {
    TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        install: InstallKind::Linux(LinuxPkgKind::Unknown),
    }
}

fn release_v1_manifest(channel: &str, version: &str, sequence: u64, sha: &str) -> String {
    serde_json::json!({
        "schema": 1,
        "app": "acme",
        "artifact": "desktop",
        "channel": channel,
        "sequence": sequence,
        "release": {
            "version": version,
            "rollout_percent": 100,
            "targets": {
                "linux-x64-zst": {
                    "url": format!("https://releases.example.com/files/{channel}-{version}.tar.zst"),
                    "size": 1024,
                    "sha256": sha
                }
            }
        }
    })
    .to_string()
}

fn unified_manifest(channel: &str, version: &str, sequence: u64, sha: &str) -> String {
    serde_json::json!({
        "channel": channel,
        "name": "desktop",
        "distribution": "acme",
        "version": version,
        "sequence": sequence,
        "metadata": {
            "rollout_percent": 100,
            "targets": {
                "linux-x64-zst": {
                    "url": format!("https://updates.example.com/files/{channel}-{version}.tar.zst"),
                    "size": 1024,
                    "sha256": sha
                }
            }
        }
    })
    .to_string()
}

fn poll_until(svc: &mut UpdaterService, pred: impl Fn(&UpdaterService) -> bool) {
    for _ in 0..300 {
        svc.poll();
        if pred(svc) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "timed out waiting for UpdaterService state: {:?}",
        svc.snapshot()
    );
}

fn wait_until(pred: impl Fn() -> bool) {
    for _ in 0..300 {
        if pred() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for background worker persistence condition");
}

#[test]
fn anomaly_feed_with_channel_release_v1_and_unified_and_version_policy() {
    let tx = MapTransport::new();
    let sha_stable = "11".repeat(32);
    let sha_newer = "22".repeat(32);
    tx.route(
        "https://releases.example.com/release/acme/desktop/stable.json",
        release_v1_manifest("stable", "1.5.0", 10, &sha_stable),
    );
    tx.route(
        "https://releases.example.com/release/acme/desktop/beta.json",
        release_v1_manifest("beta", "2.1.0", 20, &sha_newer),
    );

    let feed = AnomalyFeed::new("https://releases.example.com/release", "acme", "desktop", "dev")
        .with_request_hook(|h| h.push(("X-Test-Hook".to_owned(), "preserved".to_owned())));

    // Invalid channel segments fail closed.
    assert!(feed.with_channel("", VersionPolicy::Different).is_none());
    assert!(feed.with_channel("../etc", VersionPolicy::Different).is_none());
    assert!(feed.with_channel("a/b", VersionPolicy::SemverNewer).is_none());
    assert!(feed.with_channel("beta\n", VersionPolicy::Different).is_none());
    assert!(feed.with_channel("beta\r", VersionPolicy::Different).is_none());
    assert!(feed.with_channel(" beta", VersionPolicy::Different).is_none());
    assert!(feed.with_channel("beta ", VersionPolicy::Different).is_none());

    let ctx_for = |ch: &'static str| CheckCtx {
        transport: &tx,
        platform: linux_plat(),
        current_version: "2.0.0-dev.1",
        installed_sha256: None,
        build_channel: BuildChannel::Dev,
        feed_channel: ch,
        rollout_bucket: 10,
        preferred_targets: &[],
        cache: None,
    };

    // allow_downgrade = true -> VersionPolicy::Different accepts older 1.5.0 on stable.
    let stable_down = feed
        .with_channel("stable", ChannelSwitch { allow_downgrade: true }.version_policy())
        .expect("AnomalyFeed::with_channel(stable, Different)");
    match stable_down.check(&ctx_for("stable")).unwrap() {
        FeedOutcome::Available(cand) => {
            assert_eq!(cand.offer.version, "1.5.0");
            assert_eq!(cand.channel, "stable");
        }
        other => panic!("expected Available(1.5.0), got {other:?}"),
    }
    assert!(
        tx.last_headers()
            .iter()
            .any(|(k, v)| k == "X-Test-Hook" && v == "preserved"),
        "request hook must survive with_channel"
    );

    // allow_downgrade = false -> VersionPolicy::SemverNewer treats older 1.5.0 as UpToDate.
    let stable_strict = feed
        .with_channel("stable", ChannelSwitch { allow_downgrade: false }.version_policy())
        .expect("AnomalyFeed::with_channel(stable, SemverNewer)");
    assert_eq!(
        stable_strict.check(&ctx_for("stable")).unwrap(),
        FeedOutcome::UpToDate
    );

    // Strictly newer 2.1.0 is accepted under SemverNewer.
    let beta_strict = feed
        .with_channel("beta", VersionPolicy::SemverNewer)
        .expect("AnomalyFeed::with_channel(beta, SemverNewer)");
    match beta_strict.check(&ctx_for("beta")).unwrap() {
        FeedOutcome::Available(cand) => assert_eq!(cand.offer.version, "2.1.0"),
        other => panic!("expected Available(2.1.0), got {other:?}"),
    }

    // UnifiedApi protocol is preserved and obeys VersionPolicy too.
    tx.route(
        "https://updates.example.com/update/api/latest/desktop/acme?current=2.0.0-dev.1",
        unified_manifest("latest", "1.5.0", 5, &sha_stable),
    );
    let unified = AnomalyFeed::new("https://updates.example.com/update", "acme", "desktop", "dev")
        .with_protocol(AnomalyProtocol::UnifiedApi);
    let u_strict = unified
        .with_channel("stable", VersionPolicy::SemverNewer)
        .unwrap();
    assert_eq!(
        u_strict.check(&ctx_for("stable")).unwrap(),
        FeedOutcome::UpToDate
    );
    let u_down = unified
        .with_channel("stable", VersionPolicy::Different)
        .unwrap();
    match u_down.check(&ctx_for("stable")).unwrap() {
        FeedOutcome::Available(cand) => {
            assert_eq!(cand.offer.version, "1.5.0");
            assert_eq!(cand.channel, "stable");
        }
        other => panic!("expected unified Available(1.5.0), got {other:?}"),
    }
}

#[cfg(feature = "electron-yaml")]
#[test]
fn electron_yaml_feed_with_channel_maps_stable_and_enforces_version_policy() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use crate::feed::ElectronYamlFeed;

    let sha512 = STANDARD.encode([0x42u8; 64]);
    let yaml_for = |ver: &str| {
        format!(
            "version: {ver}\nfiles:\n  - url: app-{ver}-x64.AppImage\n    sha512: {sha512}\n    size: 4096\n"
        )
    };

    let tx = MapTransport::new();
    tx.route("https://releases.example.com/latest-linux.yml", yaml_for("1.5.0"));
    tx.route("https://releases.example.com/beta-linux.yml", yaml_for("1.5.0"));
    tx.route("https://releases.example.com/nightly-linux.yml", yaml_for("2.2.0"));

    let base_feed =
        ElectronYamlFeed::new("https://releases.example.com").with_channel_prefix("dev");
    assert!(base_feed.with_channel("", VersionPolicy::Different).is_none());
    assert!(base_feed.with_channel("../bad", VersionPolicy::Different).is_none());

    let ctx_for = |ch: &'static str| CheckCtx {
        transport: &tx,
        platform: linux_plat(),
        current_version: "2.0.0",
        installed_sha256: None,
        build_channel: BuildChannel::Dev,
        feed_channel: ch,
        rollout_bucket: 5,
        preferred_targets: &[],
        cache: None,
    };

    // "stable" maps to latest-linux.yml; SemverNewer rejects downgrade 1.5.0 < 2.0.0.
    let stable_strict = base_feed
        .with_channel("stable", VersionPolicy::SemverNewer)
        .expect("ElectronYamlFeed::with_channel(stable)");
    assert_eq!(
        stable_strict.check(&ctx_for("stable")).unwrap(),
        FeedOutcome::UpToDate
    );
    assert!(
        tx.seen_urls()
            .iter()
            .any(|u| u == "https://releases.example.com/latest-linux.yml")
    );

    // "beta" maps to beta-linux.yml; Different allows downgrade 1.5.0 != 2.0.0.
    let beta_down = base_feed
        .with_channel("beta", VersionPolicy::Different)
        .expect("ElectronYamlFeed::with_channel(beta)");
    match beta_down.check(&ctx_for("beta")).unwrap() {
        FeedOutcome::Available(cand) => assert_eq!(cand.offer.version, "1.5.0"),
        other => panic!("expected Available(1.5.0), got {other:?}"),
    }

    // "nightly" with newer 2.2.0 passes SemverNewer.
    let nightly_strict = base_feed
        .with_channel("nightly", VersionPolicy::SemverNewer)
        .expect("ElectronYamlFeed::with_channel(nightly)");
    match nightly_strict.check(&ctx_for("nightly")).unwrap() {
        FeedOutcome::Available(cand) => assert_eq!(cand.offer.version, "2.2.0"),
        other => panic!("expected Available(2.2.0), got {other:?}"),
    }
}

#[test]
fn per_channel_sequences_legacy_seeding_and_dev_to_stable_without_false_downgrade() {
    let tx = Arc::new(MapTransport::new());
    let sha_dev_old = "aa".repeat(32);
    let sha_dev_new = "bb".repeat(32);
    let sha_stable = "cc".repeat(32);
    let sha_stable_low = "dd".repeat(32);

    tx.route(
        "https://releases.example.com/release/acme/desktop/dev.json",
        release_v1_manifest("dev", "2.0.0-dev.99", 99, &sha_dev_old),
    );
    tx.route(
        "https://releases.example.com/release/acme/desktop/stable.json",
        release_v1_manifest("stable", "1.8.0", 12, &sha_stable),
    );

    // Legacy store: only `last_sequence` is set (high-water mark 100 on startup channel `dev`).
    let store = Arc::new(MemoryUpdateStore::new(StoreData {
        rollout_bucket: Some(10),
        last_sequence: Some(SequenceState {
            last_sequence: 100,
            last_digest: format!("sha256:{}", "99".repeat(32)),
        }),
        sequences_by_channel: BTreeMap::new(),
        ..StoreData::default()
    }));

    let mut cfg = UpdaterConfig::new("acme", "2.0.0-dev.100");
    cfg.feed_channel = "dev".to_owned();
    cfg.trust.signature_mode = SignatureMode::Disabled;
    cfg.trust.enforce_monotonic_sequence = true;

    let feed = Arc::new(AnomalyFeed::new(
        "https://releases.example.com/release",
        "acme",
        "desktop",
        "dev",
    ));
    let engine = UpdateEngine::new(cfg, feed, tx.clone(), store.clone());
    // Eagerly seeded on engine initialization before any check/verify!
    assert_eq!(
        store
            .load()
            .unwrap()
            .sequences_by_channel
            .get("dev")
            .map(|s| s.last_sequence),
        Some(100)
    );

    // 1. Legacy anti-rollback still rejects sequence 99 < 100 on startup channel `dev`.
    let err = engine
        .check_feed(linux_plat(), &[])
        .expect_err("legacy last_sequence must protect startup channel dev");
    assert!(
        matches!(
            err.kind(),
            UpdateErrorKind::DowngradeRejected {
                current: 100,
                offered: 99
            }
        ),
        "unexpected error: {err:?}"
    );

    // 2. Switching `dev -> stable` with lower sequence (12 < 100) must NOT false-reject!
    engine
        .set_feed_channel("stable", ChannelSwitch { allow_downgrade: true }, None)
        .expect("switch dev -> stable");
    match engine.check_feed(linux_plat(), &[]).unwrap() {
        FeedOutcome::Available(cand) => {
            assert_eq!(cand.offer.version, "1.8.0");
            assert_eq!(cand.channel, "stable");
        }
        other => panic!("expected stable 1.8.0 available, got {other:?}"),
    }

    // Store seeded `dev => 100` from legacy `last_sequence` and recorded `stable => 12`.
    let saved = store.load().unwrap();
    assert_eq!(
        saved.sequences_by_channel.get("dev").map(|s| s.last_sequence),
        Some(100)
    );
    assert_eq!(
        saved
            .sequences_by_channel
            .get("stable")
            .map(|s| s.last_sequence),
        Some(12)
    );

    // 3. Rollback on `stable` (11 < 12) is rejected.
    tx.route(
        "https://releases.example.com/release/acme/desktop/stable.json",
        release_v1_manifest("stable", "1.7.0", 11, &sha_stable_low),
    );
    let stable_err = engine
        .check_feed(linux_plat(), &[])
        .expect_err("stable sequence rollback must be rejected");
    assert!(matches!(
        stable_err.kind(),
        UpdateErrorKind::DowngradeRejected {
            current: 12,
            offered: 11
        }
    ));

    // 4. Switching back `stable -> dev` still enforces dev's seeded high-water mark (100).
    engine
        .set_feed_channel("dev", ChannelSwitch { allow_downgrade: true }, None)
        .expect("switch stable -> dev");
    let dev_err = engine
        .check_feed(linux_plat(), &[])
        .expect_err("dev high-water mark 100 must remain enforced after round-trip");
    assert!(matches!(
        dev_err.kind(),
        UpdateErrorKind::DowngradeRejected {
            current: 100,
            offered: 99
        }
    ));

    // Newer sequence 101 on `dev` passes and advances `dev`.
    tx.route(
        "https://releases.example.com/release/acme/desktop/dev.json",
        release_v1_manifest("dev", "2.0.0-dev.101", 101, &sha_dev_new),
    );
    assert!(matches!(
        engine.check_feed(linux_plat(), &[]).unwrap(),
        FeedOutcome::Available(_)
    ));
    assert_eq!(
        store
            .load()
            .unwrap()
            .sequences_by_channel
            .get("dev")
            .map(|s| s.last_sequence),
        Some(101)
    );

    // 5. Eager seeding survives switch -> UpToDate -> restart on new channel without inheriting
    //    the old channel's legacy last_sequence.
    let fresh_store = Arc::new(MemoryUpdateStore::new(StoreData {
        rollout_bucket: Some(10),
        last_sequence: Some(SequenceState {
            last_sequence: 100,
            last_digest: format!("sha256:{}", "99".repeat(32)),
        }),
        ..StoreData::default()
    }));
    let mut dev_cfg = UpdaterConfig::new("acme", "2.0.0-dev.100");
    dev_cfg.feed_channel = "dev".to_owned();
    dev_cfg.trust.signature_mode = SignatureMode::Disabled;
    dev_cfg.trust.enforce_monotonic_sequence = true;
    let eng1 = UpdateEngine::new(
        dev_cfg,
        Arc::new(AnomalyFeed::new(
            "https://releases.example.com/release",
            "acme",
            "desktop",
            "dev",
        )),
        tx.clone(),
        fresh_store.clone(),
    );
    eng1.set_feed_channel("stable", ChannelSwitch { allow_downgrade: false }, None)
        .unwrap();
    tx.route(
        "https://releases.example.com/release/acme/desktop/stable.json",
        release_v1_manifest("stable", "1.8.0", 12, &sha_stable),
    );
    assert_eq!(eng1.check_feed(linux_plat(), &[]).unwrap(), FeedOutcome::UpToDate);
    // Restart on `stable` with running version 1.0.0: stable seq 12 must NOT be rejected by dev 100!
    let mut stable_cfg = UpdaterConfig::new("acme", "1.0.0");
    stable_cfg.feed_channel = "stable".to_owned();
    stable_cfg.trust.signature_mode = SignatureMode::Disabled;
    stable_cfg.trust.enforce_monotonic_sequence = true;
    let eng2 = UpdateEngine::new(
        stable_cfg,
        Arc::new(AnomalyFeed::new(
            "https://releases.example.com/release",
            "acme",
            "desktop",
            "stable",
        )),
        tx,
        fresh_store,
    );
    assert!(matches!(
        eng2.check_feed(linux_plat(), &[]).unwrap(),
        FeedOutcome::Available(_)
    ));
}

struct EnginePlatform {
    engine: UpdateEngine,
    version: String,
    staged: Mutex<Option<(String, String)>>,
    pending: Mutex<Option<(String, String)>>,
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    check_started: Option<Arc<AtomicBool>>,
    switch_calls: AtomicUsize,
    cancel_calls: AtomicUsize,
}

impl EnginePlatform {
    fn new(engine: UpdateEngine, version: &str) -> Self {
        Self {
            engine,
            version: version.to_owned(),
            staged: Mutex::new(None),
            pending: Mutex::new(None),
            gate: None,
            check_started: None,
            switch_calls: AtomicUsize::new(0),
            cancel_calls: AtomicUsize::new(0),
        }
    }
}

impl Platform for EnginePlatform {
    fn version(&self) -> &str {
        &self.version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        if let Some(flag) = &self.check_started {
            flag.store(true, Ordering::Release);
        }
        if let Some(gate) = &self.gate {
            let (lock, cv) = &**gate;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
        match self
            .engine
            .check_feed(linux_plat(), &[])
            .map_err(|e| e.to_string())?
        {
            FeedOutcome::Available(cand) => {
                let ver = cand.offer.version.clone();
                let ch = self.engine.feed_channel();
                *self.pending.lock().unwrap() = Some((ver.clone(), ch));
                Ok(Some(Target::Restart(ver)))
            }
            _ => Ok(None),
        }
    }

    fn stage(&self, _report: Report<'_>) -> Result<(), String> {
        let pending = self
            .pending
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "no pending candidate".to_owned())?;
        *self.staged.lock().unwrap() = Some(pending);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        Ok(())
    }

    fn has_staged(&self) -> bool {
        self.staged.lock().unwrap().is_some()
    }

    fn cancel_in_flight(&self) {
        self.cancel_calls.fetch_add(1, Ordering::AcqRel);
        self.engine.cancel_in_flight();
    }

    fn resolve_feed_channel(
        &self,
        channel: &str,
        switch: ChannelSwitch,
        feed: Option<&Arc<dyn Feed>>,
    ) -> Option<Result<Arc<dyn Feed>, String>> {
        Some(
            self.engine
                .resolve_feed_channel(channel, switch, feed)
                .map_err(|e| e.to_string()),
        )
    }

    fn set_feed_channel(
        &self,
        channel: &str,
        switch: ChannelSwitch,
        feed: Option<Arc<dyn Feed>>,
    ) -> Result<(), String> {
        self.switch_calls.fetch_add(1, Ordering::AcqRel);
        let prev = self.engine.feed_channel();
        self.engine
            .set_feed_channel(channel, switch, feed)
            .map_err(|e| e.to_string())?;
        let next = self.engine.feed_channel();
        *self.pending.lock().unwrap() = None;
        if prev != next {
            *self.staged.lock().unwrap() = None;
        }
        Ok(())
    }
}

#[test]
fn service_set_feed_channel_updates_snapshot_discards_stage_cancels_inflight_and_obeys_downgrade() {
    let tx = Arc::new(MapTransport::new());
    tx.route(
        "https://releases.example.com/release/acme/desktop/dev.json",
        release_v1_manifest("dev", "2.1.0", 20, &"11".repeat(32)),
    );
    tx.route(
        "https://releases.example.com/release/acme/desktop/stable.json",
        release_v1_manifest("stable", "1.5.0", 5, &"22".repeat(32)),
    );
    tx.route(
        "https://releases.example.com/release/acme/desktop/beta.json",
        release_v1_manifest("beta", "2.2.0", 30, &"33".repeat(32)),
    );

    let mut cfg = UpdaterConfig::new("acme", "2.0.0");
    cfg.feed_channel = "dev".to_owned();
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.trust.signature_mode = SignatureMode::Disabled;

    let store = Arc::new(MemoryUpdateStore::default());
    let feed = Arc::new(AnomalyFeed::new(
        "https://releases.example.com/release",
        "acme",
        "desktop",
        "dev",
    ));
    let engine = UpdateEngine::new(cfg.clone(), feed, tx.clone(), store.clone());
    let gate = Arc::new((Mutex::new(true), Condvar::new()));
    let check_started = Arc::new(AtomicBool::new(false));
    let mut inner = EnginePlatform::new(engine, "2.0.0");
    inner.gate = Some(gate.clone());
    inner.check_started = Some(check_started.clone());
    let plat = Arc::new(inner);
    let plat_for_worker = plat.clone();

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    assert_eq!(svc.snapshot().channel, "dev");

    // Stage 2.1.0 on `dev`.
    let t0 = svc.check();
    poll_until(&mut svc, |s| s.snapshot().state == View::Ready("2.1.0".into()));
    assert_eq!(svc.take_answer(t0), Some(Answer::Checked(View::Ready("2.1.0".into()))));
    assert!(plat.has_staged());
    wait_until(|| store.read_ready().as_deref() == Some("2.1.0"));

    // 1. Switch to `stable` with allow_downgrade = false: snapshot updates IMMEDIATELY, old stage
    //    is discarded, and 1.5.0 < 2.0.0 settles as UpToDate.
    let t_no_down = svc.set_feed_channel("stable", ChannelSwitch { allow_downgrade: false });
    assert_eq!(svc.snapshot().channel, "stable");
    assert_eq!(svc.snapshot().state, View::Checking);
    poll_until(&mut svc, |s| s.snapshot().state == View::UpToDate);
    assert_eq!(
        svc.take_answer(t_no_down),
        Some(Answer::Checked(View::UpToDate))
    );
    assert!(!plat.has_staged(), "cross-channel stage must be discarded");
    wait_until(|| store.read_ready().is_none());

    // 2. Switch to `stable` with allow_downgrade = true: older 1.5.0 is accepted and staged.
    let t_down = svc.set_feed_channel("stable", ChannelSwitch { allow_downgrade: true });
    poll_until(&mut svc, |s| s.snapshot().state == View::Ready("1.5.0".into()));
    assert_eq!(
        svc.take_answer(t_down),
        Some(Answer::Checked(View::Ready("1.5.0".into())))
    );

    // 3. Cancel an in-progress check atomically when switching to `beta`.
    *gate.0.lock().unwrap() = false;
    check_started.store(false, Ordering::Release);
    let t_stale = svc.check();
    for _ in 0..200 {
        if check_started.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(check_started.load(Ordering::Acquire));

    let t_beta = svc.set_feed_channel("beta", ChannelSwitch { allow_downgrade: false });
    assert_eq!(svc.snapshot().channel, "beta");
    assert!(
        plat.cancel_calls.load(Ordering::Acquire) >= 1,
        "switching channels mid-check must invoke cancel_in_flight"
    );
    // Old waiter was resolved immediately as superseded/Idle.
    assert_eq!(svc.take_answer(t_stale), Some(Answer::Checked(View::Idle)));

    // Unblock worker so stale attempt finishes (and is ignored) and beta switch check completes.
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    poll_until(&mut svc, |s| s.snapshot().state == View::Ready("2.2.0".into()));
    assert_eq!(
        svc.take_answer(t_beta),
        Some(Answer::Checked(View::Ready("2.2.0".into())))
    );
    assert_eq!(svc.snapshot().channel, "beta");
}

struct NoSwitchCustomFeed {
    version: String,
    channel: String,
}

impl Feed for NoSwitchCustomFeed {
    fn id(&self) -> &str {
        "custom-fixed"
    }

    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(FeedOutcome::Available(Box::new(FeedCandidate {
            offer: UpdateOffer {
                version: self.version.clone(),
                channel: BuildChannel::parse(&self.channel),
                sequence: None,
                notes: None,
                delivery: DeliveryMode::InAppRestart,
                payload: Some(Payload {
                    format: PayloadFormat::TarZst,
                    url: "https://releases.example.com/custom.tar.zst".to_owned(),
                    size: 64,
                    checksum: Checksum::Sha256([0x55; 32]),
                    signature: None,
                    deltas: Vec::new(),
                }),
            },
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: self.channel.clone(),
            target_key: "linux-x64-zst".to_owned(),
            fallback: None,
            fallback_target_key: None,
            alternate_sha256s: Vec::new(),
            required: false,
            rollout_percent: 100,
        })))
    }
}

#[test]
fn service_set_feed_channel_with_fails_closed_preserves_ready_and_enforces_policy() {
    let tx = Arc::new(MapTransport::new());
    let store = Arc::new(MemoryUpdateStore::default());
    let mut cfg = UpdaterConfig::new("acme", "2.0.0");
    cfg.feed_channel = "dev".to_owned();
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.trust.signature_mode = SignatureMode::Disabled;

    let custom_dev: Arc<dyn Feed> = Arc::new(NoSwitchCustomFeed {
        version: "2.1.0".to_owned(),
        channel: "dev".to_owned(),
    });
    let engine = UpdateEngine::new(cfg.clone(), custom_dev, tx, store.clone());
    let plat = Arc::new(EnginePlatform::new(engine, "2.0.0"));
    let plat_w = plat.clone();

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_w)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);

    // Stage 2.1.0 on `dev` so we have a working Ready update and persisted readiness.
    let t_init = svc.check();
    poll_until(&mut svc, |s| s.snapshot().state == View::Ready("2.1.0".into()));
    assert_eq!(
        svc.take_answer(t_init),
        Some(Answer::Checked(View::Ready("2.1.0".into())))
    );
    wait_until(|| store.read_ready().as_deref() == Some("2.1.0"));

    // 1. Control chars / whitespace in channel name fail closed without disturbing Ready.
    let t_bad = svc.set_feed_channel("beta\n", ChannelSwitch::default());
    assert!(matches!(
        svc.take_answer(t_bad),
        Some(Answer::Checked(View::Error(_)))
    ));
    assert_eq!(svc.snapshot().state, View::Ready("2.1.0".into()));
    assert_eq!(svc.snapshot().channel, "dev");

    // 2. Without explicit replacement feed, custom feed (with_channel -> None) fails closed
    //    AND leaves existing Ready state + persisted readiness 100% intact!
    let t_fail = svc.set_feed_channel("stable", ChannelSwitch { allow_downgrade: true });
    match svc.take_answer(t_fail) {
        Some(Answer::Checked(View::Error(msg))) => {
            assert!(
                msg.contains("does not support runtime channel switching"),
                "unexpected fail-closed message: {msg}"
            );
        }
        other => panic!("expected immediate Checked(View::Error(_)), got {other:?}"),
    }
    assert_eq!(svc.snapshot().state, View::Ready("2.1.0".into()));
    assert_eq!(svc.snapshot().channel, "dev");
    assert_eq!(plat.engine.feed_channel(), "dev");
    assert!(plat.has_staged(), "failed switch must not discard staged bundle");
    assert_eq!(store.read_ready().as_deref(), Some("2.1.0"));

    // 3. Explicit replacement feed whose candidate channel mismatches active `stable` is rejected.
    let wrong_ch_feed: Arc<dyn Feed> = Arc::new(NoSwitchCustomFeed {
        version: "2.5.0".to_owned(),
        channel: "dev".to_owned(),
    });
    let t_wrong_ch = svc.set_feed_channel_with(
        "stable",
        ChannelSwitch { allow_downgrade: false },
        Some(wrong_ch_feed),
    );
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Error(_)));
    match svc.take_answer(t_wrong_ch) {
        Some(Answer::Checked(View::Error(msg))) => {
            assert!(
                msg.contains("does not match active feed channel"),
                "unexpected channel-mismatch message: {msg}"
            );
        }
        other => panic!("expected channel-mismatch error, got {other:?}"),
    }

    // 3b. Explicit replacement feed with empty channel is rejected after channel switch.
    let empty_ch_feed: Arc<dyn Feed> = Arc::new(NoSwitchCustomFeed {
        version: "2.5.0".to_owned(),
        channel: String::new(),
    });
    let t_empty_ch = svc.set_feed_channel_with(
        "stable",
        ChannelSwitch { allow_downgrade: true },
        Some(empty_ch_feed),
    );
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Error(_)));
    assert!(matches!(
        svc.take_answer(t_empty_ch),
        Some(Answer::Checked(View::Error(_)))
    ));

    // 3c. Explicit replacement feed offering same version (2.0.0 == current) under
    //     allow_downgrade = true (VersionPolicy::Different) settles as UpToDate.
    let same_ver_feed: Arc<dyn Feed> = Arc::new(NoSwitchCustomFeed {
        version: "2.0.0".to_owned(),
        channel: "stable".to_owned(),
    });
    let t_same = svc.set_feed_channel_with(
        "stable",
        ChannelSwitch { allow_downgrade: true },
        Some(same_ver_feed),
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::UpToDate);
    assert_eq!(
        svc.take_answer(t_same),
        Some(Answer::Checked(View::UpToDate))
    );

    // 4. Explicit replacement feed offering older 1.9.0 with allow_downgrade = false is filtered
    //    to UpToDate by the engine's switch_policy!
    let custom_stable: Arc<dyn Feed> = Arc::new(NoSwitchCustomFeed {
        version: "1.9.0".to_owned(),
        channel: "stable".to_owned(),
    });
    let t_strict = svc.set_feed_channel_with(
        "stable",
        ChannelSwitch { allow_downgrade: false },
        Some(custom_stable.clone()),
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::UpToDate);
    assert_eq!(
        svc.take_answer(t_strict),
        Some(Answer::Checked(View::UpToDate))
    );

    // 5. Same explicit replacement feed with allow_downgrade = true succeeds and stages 1.9.0!
    let t_ok = svc.set_feed_channel_with(
        "stable",
        ChannelSwitch { allow_downgrade: true },
        Some(custom_stable),
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Ready("1.9.0".into()));
    assert_eq!(
        svc.take_answer(t_ok),
        Some(Answer::Checked(View::Ready("1.9.0".into())))
    );
    assert_eq!(svc.snapshot().channel, "stable");
    assert_eq!(plat.engine.feed_channel(), "stable");
}
