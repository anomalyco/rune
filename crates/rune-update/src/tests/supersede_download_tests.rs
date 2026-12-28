//! Deterministic tests for superseding an in-flight download when a newer release appears (#13307).

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rune_sha::Sha256;

use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
use crate::machine::{self, Effect, Event, Plan, Refresh, State, Target, View};
use crate::model::{
    BuildChannel, Checksum, DeliveryMode, InstallKind, LinuxPkgKind, Payload, PayloadFormat,
    TargetArch, TargetOs, TargetPlatform, UpdateError, UpdateOffer,
};
use crate::platform::{Platform, Report, StageStep};
use crate::service::{Answer, QuitDecision, UpdaterService};
use crate::store::MemoryUpdateStore;
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use crate::trust::{SignatureMode, TrustPolicy};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-upd-supersede-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn poll_until(svc: &mut UpdaterService, timeout: Duration, mut pred: impl FnMut(&mut UpdaterService) -> bool) {
    let deadline = rune_core::time::now() + timeout;
    loop {
        svc.poll();
        if pred(svc) {
            return;
        }
        assert!(
            rune_core::time::now() < deadline,
            "timed out waiting for service state; current={:?}",
            svc.snapshot()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn config_defaults_and_zero_recheck_validation() {
    let def = UpdaterConfig::new("Demo", "1.0.0");
    assert_eq!(def.download_recheck_interval, None);
    assert!(def.validate().is_ok());

    let zero = UpdaterConfig::new("Demo", "1.0.0").with_download_recheck_interval(Duration::ZERO);
    assert!(zero.validate().is_err());

    let ok = UpdaterConfig::new("Demo", "1.0.0")
        .with_download_recheck_interval(Duration::from_secs(60));
    assert_eq!(ok.download_recheck_interval, Some(Duration::from_secs(60)));
    assert!(ok.validate().is_ok());
}

#[test]
fn machine_stage_superseded_transitions_and_fencing() {
    let (s, _) = machine::transition(
        &machine::init(),
        Event::Started {
            current: "1.0.0".into(),
            persisted: None,
            external: false,
        },
    );
    let (s, _) = machine::transition(&s, Event::CheckRequested(1));
    let (s, _) = machine::transition(&s, Event::CheckRequested(2));
    let a1 = machine::active_attempt(&s).unwrap();
    let (s, _) = machine::transition(
        &s,
        Event::CheckSucceeded(a1, Some(Target::Restart("1.1.0".into()))),
    );
    let a2 = machine::active_attempt(&s).unwrap();

    // Downloading(1.1.0) -> Downloading(1.2.0), carrying waiters [1, 2].
    let (s, fx) = machine::transition(&s, Event::StageSuperseded(a2, "1.2.0".into()));
    let a3 = machine::active_attempt(&s).unwrap();
    assert!(a3 > a2);
    assert_eq!(machine::view(&s), View::Downloading("1.2.0".into()));
    assert_eq!(machine::check_waiters(&s), vec![1, 2]);
    assert_eq!(fx, vec![Effect::Cancel(a2), Effect::Stage(a3)]);

    // Stale events for a2 and same-version supersede for a3 are ignored.
    let (s_stale, fx_stale) = machine::transition(&s, Event::StageFailed(a2, "cancelled".into()));
    assert_eq!(s_stale, s);
    assert!(fx_stale.is_empty());
    let (s_same, fx_same) = machine::transition(&s, Event::StageSuperseded(a3, "1.2.0".into()));
    assert_eq!(s_same, s);
    assert!(fx_same.is_empty());

    // Finish 1.2.0 -> Ready(1.2.0), then start silent refresh for 1.3.0.
    let (ready, _) = machine::transition(&s, Event::StageSucceeded(a3));
    let (s, _) = machine::transition(&ready, Event::CheckRequested(3));
    let a4 = machine::active_attempt(&s).unwrap();
    let (s, _) = machine::transition(
        &s,
        Event::CheckSucceeded(a4, Some(Target::Restart("1.3.0".into()))),
    );
    let a5 = machine::active_attempt(&s).unwrap();

    // Ready(1.2.0, Staging(1.3.0)) -> Ready(1.2.0, Staging(1.4.0)); if 1.4.0 fails, 1.2.0 stays ready.
    let (s, fx) = machine::transition(&s, Event::StageSuperseded(a5, "1.4.0".into()));
    let a6 = machine::active_attempt(&s).unwrap();
    assert_eq!(fx, vec![Effect::Cancel(a5), Effect::Stage(a6)]);
    assert!(matches!(
        &s,
        State::Ready {
            info,
            refresh: Some(Refresh::Staging { next, .. }),
        } if info.version == "1.2.0" && next == "1.4.0"
    ));
    let (s_fail, fx_fail) = machine::transition(&s, Event::StageFailed(a6, "boom".into()));
    assert_eq!(machine::view(&s_fail), View::Ready("1.2.0".into()));
    assert!(fx_fail.contains(&Effect::ResolveChecks(vec![3], View::Ready("1.2.0".into()))));

    // Installing(1.2.0, Plan::Staging(1.3.0)) carries both check and install waiters to 1.4.0.
    let (s, _) = machine::transition(&ready, Event::CheckRequested(4));
    let ac = machine::active_attempt(&s).unwrap();
    let (s, _) = machine::transition(
        &s,
        Event::CheckSucceeded(ac, Some(Target::Restart("1.3.0".into()))),
    );
    let (s, _) = machine::transition(&s, Event::InstallRequested(9));
    let as1 = machine::active_attempt(&s).unwrap();
    let (s_sup, fx) = machine::transition(&s, Event::StageSuperseded(as1, "1.4.0".into()));
    let as2 = machine::active_attempt(&s_sup).unwrap();
    assert_eq!(fx, vec![Effect::Cancel(as1), Effect::Stage(as2)]);
    let (s_ok, fx_ok) = machine::transition(&s_sup, Event::StageSucceeded(as2));
    assert!(matches!(
        &s_ok,
        State::Installing { info, plan: Plan::AwaitingQuit { .. } }
            if info.version == "1.4.0" && info.installs == vec![9]
    ));
    assert!(fx_ok.contains(&Effect::PersistSet("1.4.0".into())));
    assert!(fx_ok.contains(&Effect::ResolveChecks(vec![4], View::Installing("1.4.0".into()))));

    // If 1.4.0 fails during Installing, fall back to asking quit for already-staged 1.2.0.
    let (s_fb, _) = machine::transition(&s_sup, Event::StageFailed(as2, "boom".into()));
    assert!(matches!(
        &s_fb,
        State::Installing { info, plan: Plan::AwaitingQuit { .. } }
            if info.version == "1.2.0" && info.installs == vec![9]
    ));
}

struct ScriptedPlatform {
    checks: Mutex<VecDeque<Result<Option<Target>, String>>>,
    check_count: AtomicUsize,
    found: Mutex<Option<String>>,
    staged: Mutex<Option<String>>,
    installed: Mutex<Option<String>>,
    block_versions: Mutex<Vec<String>>,
    fail_versions: Mutex<Vec<String>>,
    finished_versions: Mutex<Vec<String>>,
    cancel_gen: AtomicU64,
    cancel_cv: (Mutex<()>, Condvar),
    release_all: AtomicBool,
}

impl ScriptedPlatform {
    fn new(checks: Vec<Result<Option<Target>, String>>) -> Arc<Self> {
        Arc::new(Self {
            checks: Mutex::new(checks.into()),
            check_count: AtomicUsize::new(0),
            found: Mutex::new(None),
            staged: Mutex::new(None),
            installed: Mutex::new(None),
            block_versions: Mutex::new(Vec::new()),
            fail_versions: Mutex::new(Vec::new()),
            finished_versions: Mutex::new(Vec::new()),
            cancel_gen: AtomicU64::new(0),
            cancel_cv: (Mutex::new(()), Condvar::new()),
            release_all: AtomicBool::new(false),
        })
    }

    fn release(&self) {
        self.release_all.store(true, Ordering::Release);
        self.cancel_cv.1.notify_all();
    }
}

impl Platform for ScriptedPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }

    fn check(&self) -> Result<Option<Target>, String> {
        self.check_count.fetch_add(1, Ordering::AcqRel);
        let res = self
            .checks
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(None));
        if let Ok(Some(Target::Restart(ref v))) = res {
            *self.found.lock().unwrap() = Some(v.clone());
        }
        res
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let start_gen = self.cancel_gen.load(Ordering::Acquire);
        let ver = self.found.lock().unwrap().clone().ok_or("no candidate")?;
        report(StageStep::Downloading { delta: false }, 10, 100);
        let should_block = self.block_versions.lock().unwrap().contains(&ver);
        if should_block {
            let (lock, cv) = &self.cancel_cv;
            let guard = lock.lock().unwrap();
            let (_g, _) = cv
                .wait_timeout_while(guard, Duration::from_secs(5), |_| {
                    self.cancel_gen.load(Ordering::Acquire) == start_gen
                        && !self.release_all.load(Ordering::Acquire)
                })
                .unwrap();
            if self.cancel_gen.load(Ordering::Acquire) != start_gen {
                return Err("update operation cancelled".into());
            }
        }
        if self.fail_versions.lock().unwrap().contains(&ver) {
            return Err("network down".into());
        }
        self.finished_versions.lock().unwrap().push(ver.clone());
        *self.staged.lock().unwrap() = Some(ver);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        let ver = self.staged.lock().unwrap().clone().ok_or("nothing staged")?;
        *self.installed.lock().unwrap() = Some(ver);
        Ok(())
    }

    fn cancel_in_flight(&self) {
        self.cancel_gen.fetch_add(1, Ordering::AcqRel);
        self.cancel_cv.1.notify_all();
    }
}

#[test]
fn service_supersedes_in_flight_download_and_carries_waiters() {
    let plat = ScriptedPlatform::new(vec![
        Ok(Some(Target::Restart("1.1.0".into()))), // initial check
        Err("transient 503".into()),               // ignored
        Ok(Some(Target::Restart("1.1.0".into()))), // unchanged -> ignored
        Ok(Some(Target::Restart("1.0.5".into()))), // older semver -> ignored
        Ok(Some(Target::Restart("1.2.0".into()))), // newer -> supersedes!
    ]);
    plat.block_versions.lock().unwrap().push("1.1.0".into());

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_download_recheck_interval(Duration::from_millis(25));
    cfg.auto_check = false;
    let p = Arc::clone(&plat);
    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(p)), None, None, None, None);

    let t1 = svc.check();
    poll_until(&mut svc, Duration::from_secs(5), |s| {
        s.snapshot().state == View::Downloading("1.1.0".into())
    });
    let t2 = svc.check();

    poll_until(&mut svc, Duration::from_secs(5), |s| {
        s.snapshot().state == View::Ready("1.2.0".into())
    });
    assert_eq!(svc.take_answer(t1), Some(Answer::Checked(View::Ready("1.2.0".into()))));
    assert_eq!(svc.take_answer(t2), Some(Answer::Checked(View::Ready("1.2.0".into()))));
    assert_eq!(*plat.finished_versions.lock().unwrap(), vec!["1.2.0".to_owned()]);
    assert!(plat.check_count.load(Ordering::Acquire) >= 5);
}

#[test]
fn service_keeps_staged_release_when_superseding_download_fails() {
    let plat = ScriptedPlatform::new(vec![
        Ok(Some(Target::Restart("1.1.0".into()))),
        Ok(Some(Target::Restart("1.2.0".into()))),
        Ok(Some(Target::Restart("1.3.0".into()))),
    ]);
    plat.block_versions.lock().unwrap().push("1.2.0".into());
    plat.fail_versions.lock().unwrap().push("1.3.0".into());

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_download_recheck_interval(Duration::from_millis(25));
    cfg.auto_check = false;
    let p = Arc::clone(&plat);
    let quit_req = Arc::new(|_a, reply: Box<dyn FnOnce(QuitDecision) + Send>| {
        reply(QuitDecision::Approved);
    });
    let mut svc =
        UpdaterService::start(&cfg, Box::new(move || Some(p)), None, None, Some(quit_req), None);

    let t1 = svc.check();
    poll_until(&mut svc, Duration::from_secs(5), |s| {
        s.snapshot().state == View::Ready("1.1.0".into())
    });
    assert_eq!(svc.take_answer(t1), Some(Answer::Checked(View::Ready("1.1.0".into()))));

    let t2 = svc.check();
    let mut ans2 = None;
    poll_until(&mut svc, Duration::from_secs(5), |s| {
        ans2 = s.take_answer(t2);
        ans2.is_some()
    });
    assert_eq!(ans2, Some(Answer::Checked(View::Ready("1.1.0".into()))));
    assert_eq!(svc.snapshot().state, View::Ready("1.1.0".into()));

    // Staged 1.1.0 remains installable.
    let ti = svc.install();
    let mut ansi = None;
    poll_until(&mut svc, Duration::from_secs(5), |s| {
        ansi = s.take_answer(ti);
        ansi.is_some()
    });
    assert_eq!(ansi, Some(Answer::Installed(Ok(()))));
    assert_eq!(*plat.installed.lock().unwrap(), Some("1.1.0".to_owned()));
}

#[test]
fn service_disabled_by_default_does_not_recheck_during_download() {
    let plat = ScriptedPlatform::new(vec![
        Ok(Some(Target::Restart("1.1.0".into()))),
        Ok(Some(Target::Restart("1.2.0".into()))),
    ]);
    plat.block_versions.lock().unwrap().push("1.1.0".into());

    let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
    cfg.auto_check = false;
    let p = Arc::clone(&plat);
    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(p)), None, None, None, None);

    let t1 = svc.check();
    poll_until(&mut svc, Duration::from_secs(5), |s| {
        s.snapshot().state == View::Downloading("1.1.0".into())
    });
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(plat.check_count.load(Ordering::Acquire), 1);

    plat.release();
    poll_until(&mut svc, Duration::from_secs(5), |s| {
        s.snapshot().state == View::Ready("1.1.0".into())
    });
    assert_eq!(svc.take_answer(t1), Some(Answer::Checked(View::Ready("1.1.0".into()))));
}

struct MutableFeed(Mutex<FeedOutcome>);

impl Feed for MutableFeed {
    fn id(&self) -> &str {
        "mutable"
    }

    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct PausingBody {
    first: Option<Vec<u8>>,
    first_sent: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl Read for PausingBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(chunk) = self.first.take() {
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            self.first_sent.store(true, Ordering::Release);
            return Ok(n);
        }
        let (lock, cv) = &*self.wake;
        let guard = lock.lock().unwrap();
        let (_g, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(5), |cancelled| !*cancelled)
            .unwrap();
        Err(io::Error::new(io::ErrorKind::ConnectionAborted, "cancelled"))
    }
}

struct EngineTransport {
    v1_url: String,
    v1_head: Vec<u8>,
    v2_data: Vec<u8>,
    first_sent: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl Transport for EngineTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if req.url == self.v1_url {
            Ok(HttpResponse {
                status: 200,
                headers: vec![("ETag".into(), "\"v1\"".into())],
                body: Box::new(PausingBody {
                    first: Some(self.v1_head.clone()),
                    first_sent: Arc::clone(&self.first_sent),
                    wake: Arc::clone(&self.wake),
                }),
            })
        } else {
            Ok(HttpResponse {
                status: 200,
                headers: vec![("ETag".into(), "\"v2\"".into())],
                body: Box::new(Cursor::new(self.v2_data.clone())),
            })
        }
    }
}

struct EnginePlatform {
    engine: Arc<UpdateEngine>,
    dest: PathBuf,
    found: Mutex<Option<FeedCandidate>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
}

impl Platform for EnginePlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }

    fn check(&self) -> Result<Option<Target>, String> {
        let plat = TargetPlatform {
            os: TargetOs::Linux,
            arch: TargetArch::X86_64,
            install: InstallKind::Linux(LinuxPkgKind::Unpacked),
        };
        match self.engine.check_feed(plat, &[]).map_err(|e| e.to_string())? {
            FeedOutcome::Available(c) => {
                let v = c.offer.version.clone();
                *self.found.lock().unwrap() = Some(*c);
                Ok(Some(Target::Restart(v)))
            }
            _ => Ok(None),
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let cand = self.found.lock().unwrap().clone().ok_or("no cand")?;
        self.engine
            .stage_candidate(&cand, None, None, |payload, _| {
                self.engine.download_verified_payload(
                    payload,
                    &self.dest,
                    &format!("{}.bin", cand.offer.version),
                    |_| report(StageStep::Downloading { delta: false }, 1, 2),
                )
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn install(&self) -> Result<(), String> {
        Ok(())
    }

    fn cancel_in_flight(&self) {
        self.engine.cancel_in_flight();
        *self.wake.0.lock().unwrap() = true;
        self.wake.1.notify_all();
    }
}

fn make_cand(version: &str, url: &str, data: &[u8]) -> FeedCandidate {
    FeedCandidate {
        offer: UpdateOffer {
            version: version.into(),
            channel: BuildChannel::Stable,
            sequence: Some(1),
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(Payload {
                format: PayloadFormat::RawBinary,
                url: url.into(),
                size: data.len() as u64,
                checksum: Checksum::Sha256(Sha256::digest(data)),
                signature: None,
                deltas: Vec::new(),
            }),
        },
        app: "demo".into(),
        artifact: "desktop".into(),
        channel: "stable".into(),
        target_key: "linux-x64".into(),
        fallback: None,
        fallback_target_key: None,
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    }
}

#[test]
fn service_supersede_removes_old_resumable_part_file() {
    let tmp = TempDir::new("part-prune");
    let updates = tmp.path().join("updates");
    let dest = tmp.path().join("dest");
    let v1_data = vec![0x11u8; 4096];
    let v2_data = vec![0x22u8; 2048];
    let v1_url = "https://example.com/1.1.0.bin";
    let v2_url = "https://example.com/1.2.0.bin";

    let feed = Arc::new(MutableFeed(Mutex::new(FeedOutcome::Available(Box::new(
        make_cand("1.1.0", v1_url, &v1_data),
    )))));
    let first_sent = Arc::new(AtomicBool::new(false));
    let wake = Arc::new((Mutex::new(false), Condvar::new()));
    let transport = Arc::new(EngineTransport {
        v1_url: v1_url.into(),
        v1_head: v1_data[..512].to_vec(),
        v2_data: v2_data.clone(),
        first_sent: Arc::clone(&first_sent),
        wake: Arc::clone(&wake),
    });
    let trust = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        enforce_monotonic_sequence: false,
        ..TrustPolicy::default()
    };
    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(&updates)
        .with_resume_downloads(true)
        .with_download_recheck_interval(Duration::from_millis(25))
        .with_trust(trust);
    cfg.auto_check = false;

    let engine = Arc::new(UpdateEngine::new(
        cfg.clone(),
        feed.clone(),
        transport,
        Arc::new(MemoryUpdateStore::default()),
    ));
    let plat = Arc::new(EnginePlatform {
        engine,
        dest: dest.clone(),
        found: Mutex::new(None),
        wake,
    });
    let mut svc =
        UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);
    let t = svc.check();

    // Wait until 1.1.0 has written its first chunk to `.part`, then publish 1.2.0.
    poll_until(&mut svc, Duration::from_secs(5), |_| {
        first_sent.load(Ordering::Acquire)
    });
    *feed.0.lock().unwrap() = FeedOutcome::Available(Box::new(make_cand("1.2.0", v2_url, &v2_data)));

    poll_until(&mut svc, Duration::from_secs(5), |s| {
        s.snapshot().state == View::Ready("1.2.0".into())
    });
    assert_eq!(svc.take_answer(t), Some(Answer::Checked(View::Ready("1.2.0".into()))));
    assert_eq!(fs::read(dest.join("1.2.0.bin")).unwrap(), v2_data);
    assert!(!dest.join("1.1.0.bin").exists());

    let leftovers: Vec<String> = fs::read_dir(&updates)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".part") || n.ends_with(".part.meta"))
        .collect();
    assert!(leftovers.is_empty(), "expected no leftover .part files, got {leftovers:?}");
}
