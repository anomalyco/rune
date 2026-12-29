//! Tests for `UpdaterConfig::with_quiet_after_update` (#13488).

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune_core::time::{SystemTime, UNIX_EPOCH, system_now};

use crate::config::UpdaterConfig;
use crate::machine::{Target, View};
use crate::platform::{Platform, Report, StageStep};
use crate::service::UpdaterService;
use crate::store::{
    FileUpdateStore, InstalledRelease, MemoryUpdateStore, QuietState, StoreData, UpdateStore,
};

struct QuietPlatform {
    version: String,
    next_version: Option<String>,
    installed_on_quit: Arc<AtomicBool>,
}

impl QuietPlatform {
    fn new(version: &str, next_version: Option<&str>) -> Self {
        Self {
            version: version.to_owned(),
            next_version: next_version.map(str::to_owned),
            installed_on_quit: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Platform for QuietPlatform {
    fn version(&self) -> &str {
        &self.version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        Ok(self.next_version.clone().map(Target::Restart))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        report(StageStep::Downloading { delta: false }, 100, 100);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        Ok(())
    }

    fn supports_install_on_quit(&self) -> bool {
        true
    }

    fn install_on_quit(&self) {
        self.installed_on_quit.store(true, Ordering::SeqCst);
    }
}

fn poll_until(svc: &mut UpdaterService, pred: impl Fn(&UpdaterService) -> bool) {
    for _ in 0..400 {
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

fn temp_store_path(label: &str) -> std::path::PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir()
        .join(format!("rune-update-quiet-{label}-{}-{n}", std::process::id()))
        .join("updater-store.json")
}

#[test]
fn resolve_quiet_state_covers_first_install_update_rebuild_expiry_and_clamp() {
    use crate::service::quiet::resolve_quiet_state;

    let t0 = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let four_hours = Duration::from_secs(4 * 60 * 60);

    // First install: no prior quiet state, no installed_release -> no quiet period.
    let (s1, u1, d1) = resolve_quiet_state("1.0.0", None, None, four_hours, t0);
    assert!(d1);
    assert_eq!(u1, None);
    assert_eq!(s1.version, "1.0.0");
    assert_eq!(s1.quiet_until_epoch_ms, None);

    // Relaunch on same first-install version -> still no quiet period, not dirty.
    let (s1b, u1b, d1b) =
        resolve_quiet_state("1.0.0", None, Some(&s1), four_hours, t0 + Duration::from_secs(60));
    assert!(!d1b);
    assert_eq!(u1b, None);
    assert_eq!(s1b, s1);

    // Update lands (1.0.0 -> 1.1.0) -> starts quiet period.
    let t1 = t0 + Duration::from_secs(120);
    let ir_11 = InstalledRelease {
        version: "1.1.0".to_owned(),
        sha256: "aaa".to_owned(),
        sequence: Some(2),
    };
    let (s2, u2, d2) = resolve_quiet_state("1.1.0", Some(&ir_11), Some(&s1), four_hours, t1);
    assert!(d2);
    assert_eq!(u2, Some(t1 + four_hours));

    // Relaunch during quiet period -> preserves exact deadline.
    let (s2b, u2b, d2b) = resolve_quiet_state(
        "1.1.0",
        Some(&ir_11),
        Some(&s2),
        four_hours,
        t1 + Duration::from_secs(600),
    );
    assert!(!d2b);
    assert_eq!(u2b, Some(t1 + four_hours));
    assert_eq!(s2b, s2);

    // Shortening quiet_after_update clamps the remaining deadline.
    let one_hour = Duration::from_secs(3600);
    let t_clamp = t1 + Duration::from_secs(600);
    let (_sc, uc, dc) =
        resolve_quiet_state("1.1.0", Some(&ir_11), Some(&s2), one_hour, t_clamp);
    assert!(dc);
    assert_eq!(uc, Some(t_clamp + one_hour));

    // Same-version rebuild with a different digest starts a fresh quiet period.
    let ir_11_rebuild = InstalledRelease {
        version: "1.1.0".to_owned(),
        sha256: "bbb".to_owned(),
        sequence: Some(3),
    };
    let t2 = t1 + Duration::from_secs(1000);
    let (_sr, ur, dr) =
        resolve_quiet_state("1.1.0", Some(&ir_11_rebuild), Some(&s2), four_hours, t2);
    assert!(dr);
    assert_eq!(ur, Some(t2 + four_hours));

    // Expiry clears persisted deadline.
    let (s3, u3, d3) = resolve_quiet_state(
        "1.1.0",
        Some(&ir_11),
        Some(&s2),
        four_hours,
        t1 + four_hours,
    );
    assert!(d3);
    assert_eq!(u3, None);
    assert_eq!(s3.quiet_until_epoch_ms, None);

    // Upgrading from a build without quiet tracking (prev=None, installed_release=Some) starts one.
    let (_su, uu, du) = resolve_quiet_state("1.1.0", Some(&ir_11), None, four_hours, t1);
    assert!(du);
    assert_eq!(uu, Some(t1 + four_hours));
}

#[test]
fn default_config_has_no_quiet_period_and_writes_no_quiet_file() {
    let path = temp_store_path("default");
    let store = Arc::new(FileUpdateStore::new(&path));
    store
        .save(&StoreData {
            installed_release: Some(InstalledRelease {
                version: "1.1.0".to_owned(),
                sha256: "abc".to_owned(),
                sequence: None,
            }),
            ..StoreData::default()
        })
        .unwrap();

    let mut cfg = UpdaterConfig::new("demo", "1.1.0");
    assert_eq!(cfg.quiet_after_update, None);
    cfg.auto_check = false;
    cfg.initial_delay = Duration::from_secs(600);
    let plat = Arc::new(QuietPlatform::new("1.1.0", None));
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store.clone()),
        None,
        None,
        None,
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    assert_eq!(svc.snapshot().quiet_until, None);
    assert_eq!(store.read_quiet_state().unwrap(), None);
    assert!(!path.with_file_name("updater-store.json.quiet.json").exists());

    if let Some(parent) = path.parent() {
        std::fs::remove_dir_all(parent).ok();
    }
}

#[test]
fn quiet_period_survives_relaunch_and_manual_check_ends_it_permanently() {
    let path = temp_store_path("relaunch");
    let store = Arc::new(FileUpdateStore::new(&path));
    let quiet = Duration::from_secs(4 * 60 * 60);

    // 1. First install at 1.0.0: no quiet period.
    {
        let mut cfg = UpdaterConfig::new("demo", "1.0.0").with_quiet_after_update(quiet);
        cfg.auto_check = false;
        cfg.initial_delay = Duration::from_secs(600);
        let plat = Arc::new(QuietPlatform::new("1.0.0", None));
        let mut svc = UpdaterService::start(
            &cfg,
            Box::new(move || Some(plat)),
            Some(store.clone()),
            None,
            None,
            None,
        );
        poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
        assert_eq!(svc.snapshot().quiet_until, None);
    }

    // 2. Update lands at 1.1.0: quiet period begins.
    let first_until: SystemTime;
    {
        let mut cfg = UpdaterConfig::new("demo", "1.1.0").with_quiet_after_update(quiet);
        cfg.auto_check = false;
        cfg.initial_delay = Duration::from_secs(600);
        let plat = Arc::new(QuietPlatform::new("1.1.0", None));
        let mut svc = UpdaterService::start(
            &cfg,
            Box::new(move || Some(plat)),
            Some(store.clone()),
            None,
            None,
            None,
        );
        poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
        first_until = svc.snapshot().quiet_until.expect("quiet period started");
    }

    // 3. Relaunch on 1.1.0: same deadline preserved; manual check ends it.
    {
        let mut cfg = UpdaterConfig::new("demo", "1.1.0").with_quiet_after_update(quiet);
        cfg.auto_check = false;
        cfg.initial_delay = Duration::from_secs(600);
        let plat = Arc::new(QuietPlatform::new("1.1.0", None));
        let mut svc = UpdaterService::start(
            &cfg,
            Box::new(move || Some(plat)),
            Some(store.clone()),
            None,
            None,
            None,
        );
        poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
        assert_eq!(svc.snapshot().quiet_until, Some(first_until));

        let rev_before = svc.revision();
        let _ = svc.check();
        assert_eq!(svc.snapshot().quiet_until, None);
        assert!(svc.revision() > rev_before);
        poll_until(&mut svc, |s| s.snapshot().state == View::UpToDate);
    }

    // Wait briefly for the queued PersistQuiet job (if still draining) and verify 4th launch.
    for _ in 0..100 {
        if store
            .read_quiet_state()
            .ok()
            .flatten()
            .is_some_and(|q| q.quiet_until_epoch_ms.is_none())
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    // 4. Relaunch on 1.1.0 after manual check: quiet period stays cleared.
    {
        let mut cfg = UpdaterConfig::new("demo", "1.1.0").with_quiet_after_update(quiet);
        cfg.auto_check = false;
        cfg.initial_delay = Duration::from_secs(600);
        let plat = Arc::new(QuietPlatform::new("1.1.0", None));
        let mut svc = UpdaterService::start(
            &cfg,
            Box::new(move || Some(plat)),
            Some(store.clone()),
            None,
            None,
            None,
        );
        poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
        assert_eq!(svc.snapshot().quiet_until, None);
    }

    if let Some(parent) = path.parent() {
        std::fs::remove_dir_all(parent).ok();
    }
}

#[test]
fn quiet_period_keeps_downloading_and_install_on_quit_but_holds_auto_install_until_expiry() {
    let store = Arc::new(MemoryUpdateStore::default());
    store
        .write_quiet_state(&QuietState {
            version: "1.0.0".to_owned(),
            sha256: None,
            quiet_until_epoch_ms: None,
        })
        .unwrap();

    let quiet = Duration::from_secs(4 * 60 * 60);
    let mut cfg = UpdaterConfig::new("demo", "1.1.0").with_quiet_after_update(quiet);
    cfg.auto_check = true;
    cfg.auto_install_on_ready = true;
    cfg.install_on_quit = true;
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);

    let plat = Arc::new(QuietPlatform::new("1.1.0", Some("1.2.0")));
    let ioq_flag = Arc::clone(&plat.installed_on_quit);
    let plat_bg = Arc::clone(&plat);

    let clock_val = Arc::new(Mutex::new(system_now()));
    let clock_reader = Arc::clone(&clock_val);

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_bg)),
        Some(store),
        None,
        None,
        None,
    );
    svc.set_quiet_clock_for_test(Arc::new(move || *clock_reader.lock().unwrap()));

    // Scheduled check still runs and stages 1.2.0 while quiet.
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("1.2.0".to_owned())
    });
    let until = svc.snapshot().quiet_until.expect("quiet period active");
    assert_eq!(svc.pending_quit_consent(), None);
    assert!(svc.installs_on_quit());

    // Advance clock past quiet_until: snapshot clears and auto_install_on_ready fires.
    *clock_val.lock().unwrap() = until + Duration::from_secs(1);
    let rev_before = svc.revision();
    assert!(svc.poll());
    assert!(svc.revision() > rev_before);
    assert_eq!(svc.snapshot().quiet_until, None);
    let attempt = svc
        .pending_quit_consent()
        .expect("auto-install triggered once quiet period ended");

    // Cancel quit consent, then confirm install-on-quit works on a separate quiet service too.
    svc.cancel_quit(attempt);
    assert!(svc.quitting());
    svc.finish_quit();
    assert!(ioq_flag.load(Ordering::SeqCst));
}
