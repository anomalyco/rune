//! Tests for `UpdaterConfig::with_ready_refresh_interval` (#13489).

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use rune_core::time::now;

use crate::config::UpdaterConfig;
use crate::machine::{Target, View};
use crate::model::BuildChannel;
use crate::platform::{Platform, Report, StageStep};
use crate::schedule::{ACTIVE_GRACE, READY_REFRESH_DEV, READY_REFRESH_RELEASE};
use crate::service::UpdaterService;

struct Gate {
    open: Mutex<bool>,
    cvar: Condvar,
}

impl Gate {
    fn closed() -> Self {
        Self {
            open: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }

    fn wait(&self) {
        let guard = self.open.lock().unwrap();
        let (_guard, timeout) = self
            .cvar
            .wait_timeout_while(guard, Duration::from_secs(5), |open| !*open)
            .unwrap();
        assert!(!timeout.timed_out(), "gate wait timed out");
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cvar.notify_all();
    }
}

struct RefreshPlatform {
    next_version: Mutex<String>,
    check_calls: AtomicUsize,
    stage_calls: AtomicUsize,
    check_gate: Mutex<Option<Arc<Gate>>>,
    stage_gate: Mutex<Option<Arc<Gate>>>,
}

impl RefreshPlatform {
    fn new(next_version: &str) -> Self {
        Self {
            next_version: Mutex::new(next_version.to_owned()),
            check_calls: AtomicUsize::new(0),
            stage_calls: AtomicUsize::new(0),
            check_gate: Mutex::new(None),
            stage_gate: Mutex::new(None),
        }
    }
}

impl Platform for RefreshPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }

    fn check(&self) -> Result<Option<Target>, String> {
        self.check_calls.fetch_add(1, Ordering::SeqCst);
        let gate = self.check_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        let ver = self.next_version.lock().unwrap().clone();
        Ok(Some(Target::Restart(ver)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        self.stage_calls.fetch_add(1, Ordering::SeqCst);
        report(StageStep::Downloading { delta: false }, 50, 100);
        let gate = self.stage_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        report(StageStep::Downloading { delta: false }, 100, 100);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        Ok(())
    }

    fn supports_install_on_quit(&self) -> bool {
        true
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

#[test]
fn ready_refresh_interval_config_defaults_and_validation() {
    let cfg = UpdaterConfig::new("demo", "1.0.0");
    assert_eq!(cfg.ready_refresh_interval, None);
    assert!(cfg.validate().is_ok());

    let custom = UpdaterConfig::new("demo", "1.0.0")
        .with_ready_refresh_interval(Duration::from_secs(5 * 60));
    assert_eq!(
        custom.ready_refresh_interval,
        Some(Duration::from_secs(5 * 60))
    );
    assert!(custom.validate().is_ok());

    let zero = UpdaterConfig::new("demo", "1.0.0").with_ready_refresh_interval(Duration::ZERO);
    assert!(zero.validate().is_err());
}

#[test]
fn ready_refresh_interval_none_keeps_channel_defaults() {
    for (channel, expected) in [
        (BuildChannel::Dev, READY_REFRESH_DEV),
        (BuildChannel::Beta, READY_REFRESH_RELEASE),
        (BuildChannel::Stable, READY_REFRESH_RELEASE),
    ] {
        let mut cfg = UpdaterConfig::new("demo", "1.0.0").with_channels(channel, "stable");
        cfg.auto_check = false;
        cfg.initial_delay = Duration::from_secs(600);
        let plat = Arc::new(RefreshPlatform::new("2.0.0"));
        let svc = UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);
        assert_eq!(svc.effective_ready_refresh_for_test(), expected);
    }

    // Skipping validate() with Duration::ZERO falls back to the channel default instead of spinning.
    let mut zero_cfg = UpdaterConfig::new("demo", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_ready_refresh_interval(Duration::ZERO);
    zero_cfg.auto_check = false;
    zero_cfg.initial_delay = Duration::from_secs(600);
    let plat = Arc::new(RefreshPlatform::new("2.0.0"));
    let svc =
        UpdaterService::start(&zero_cfg, Box::new(move || Some(plat)), None, None, None, None);
    assert_eq!(svc.effective_ready_refresh_for_test(), READY_REFRESH_DEV);
}

#[test]
fn custom_ready_refresh_runs_scheduled_check_and_keeps_staged_update_until_replaced() {
    let plat = Arc::new(RefreshPlatform::new("2.0.0"));

    // Keep check_interval and initial_delay long so only the custom ready_refresh_interval fires.
    let mut cfg = UpdaterConfig::new("demo", "1.0.0")
        .with_ready_refresh_interval(Duration::from_millis(60));
    cfg.auto_check = true;
    cfg.install_on_quit = true;
    cfg.initial_delay = Duration::from_secs(600);
    cfg.check_interval = Duration::from_secs(600);

    let plat_bg = Arc::clone(&plat);
    let mut svc =
        UpdaterService::start(&cfg, Box::new(move || Some(plat_bg)), None, None, None, None);

    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(plat.check_calls.load(Ordering::SeqCst), 1);
    assert_eq!(plat.stage_calls.load(Ordering::SeqCst), 1);

    // Publish 2.0.1 and gate both check and stage so we can inspect in-flight refresh state.
    let check_gate = Arc::new(Gate::closed());
    let stage_gate = Arc::new(Gate::closed());
    *plat.next_version.lock().unwrap() = "2.0.1".to_owned();
    *plat.check_gate.lock().unwrap() = Some(Arc::clone(&check_gate));
    *plat.stage_gate.lock().unwrap() = Some(Arc::clone(&stage_gate));

    // Wait for the scheduled ready-refresh check to start.
    poll_until(&mut svc, |_| plat.check_calls.load(Ordering::SeqCst) >= 2);
    assert!(!svc.is_manual_check_active());
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));

    // Release check; while 2.0.1 stages, 2.0.0 remains Ready and check stays non-manual.
    check_gate.release();
    poll_until(&mut svc, |_| plat.stage_calls.load(Ordering::SeqCst) >= 2);
    svc.poll();
    assert!(!svc.is_manual_check_active());
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert_eq!(svc.snapshot().staging.as_deref(), Some("2.0.1"));

    // Release stage; 2.0.1 replaces 2.0.0 only once staged.
    stage_gate.release();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.1".to_owned())
    });
    assert!(!svc.is_manual_check_active());
}

#[test]
fn custom_ready_refresh_respects_focus_deferral_and_ignores_early_ticks() {
    let plat = Arc::new(RefreshPlatform::new("2.0.0"));
    let interval = Duration::from_secs(5 * 60);
    let mut cfg = UpdaterConfig::new("demo", "1.0.0").with_ready_refresh_interval(interval);
    cfg.auto_check = true;
    cfg.initial_delay = Duration::from_secs(3600);
    cfg.check_interval = Duration::from_secs(3600);

    let plat_bg = Arc::clone(&plat);
    let mut svc =
        UpdaterService::start(&cfg, Box::new(move || Some(plat_bg)), None, None, None, None);
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(plat.check_calls.load(Ordering::SeqCst), 1);

    *plat.next_version.lock().unwrap() = "2.0.1".to_owned();

    let t0 = now();
    // Before the custom interval elapses, no check starts.
    svc.tick_at_for_test(t0 + Duration::from_secs(60), true);
    thread::sleep(Duration::from_millis(20));
    assert_eq!(plat.check_calls.load(Ordering::SeqCst), 1);

    // Lose focus past ACTIVE_GRACE; a due tick defers until focus returns.
    svc.set_focus_at_for_test(false, t0);
    let late = t0 + ACTIVE_GRACE + interval;
    svc.tick_at_for_test(late, true);
    thread::sleep(Duration::from_millis(20));
    assert_eq!(plat.check_calls.load(Ordering::SeqCst), 1);

    // Regaining focus dispatches the deferred check as a scheduled (non-manual) check.
    svc.set_focus_at_for_test(true, late + Duration::from_secs(1));
    assert!(!svc.is_manual_check_active());
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.1".to_owned())
    });
    assert_eq!(plat.check_calls.load(Ordering::SeqCst), 2);
}
