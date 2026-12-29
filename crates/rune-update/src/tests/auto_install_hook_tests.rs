//! Tests for `UpdateHooks::may_auto_install`, `UpdaterService::reconsider_auto_install`, and
//! `InstallOrigin` quit-consent reporting (#13487).

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rune_core::time::now;

use crate::config::UpdaterConfig;
use crate::hooks::UpdateHooks;
use crate::machine::{Target, View};
use crate::platform::{Platform, Report, StageStep};
use crate::service::{InstallOrigin, QuitDecision, UpdaterService};

struct AutoPlatform {
    next_version: Mutex<String>,
    installed_on_quit: Arc<AtomicBool>,
    relaunch_called: Arc<AtomicBool>,
}

impl AutoPlatform {
    fn new(next_version: &str) -> Self {
        Self {
            next_version: Mutex::new(next_version.to_owned()),
            installed_on_quit: Arc::new(AtomicBool::new(false)),
            relaunch_called: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Platform for AutoPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }

    fn check(&self) -> Result<Option<Target>, String> {
        Ok(Some(Target::Restart(
            self.next_version.lock().unwrap().clone(),
        )))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        report(StageStep::Downloading { delta: false }, 100, 100);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.relaunch_called.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn supports_install_on_quit(&self) -> bool {
        true
    }

    fn install_on_quit(&self) {
        self.installed_on_quit.store(true, Ordering::SeqCst);
    }
}

struct GateHooks {
    allow: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
}

impl UpdateHooks for GateHooks {
    fn may_auto_install(&self) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.allow.load(Ordering::SeqCst)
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
fn may_auto_install_false_keeps_ready_without_consuming_attempt_and_retries_on_tick_or_reconsider() {
    let allow = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let hooks = Arc::new(GateHooks {
        allow: Arc::clone(&allow),
        calls: Arc::clone(&calls),
    });
    let plat = Arc::new(AutoPlatform::new("2.0.0"));

    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.auto_install_on_ready = true;
    cfg.initial_delay = Duration::from_secs(600);
    cfg.check_interval = Duration::from_secs(600);

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        None,
        Some(hooks),
        None,
        None,
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    // Asked once on entering Ready; repeated polls do not spam the hook or start install.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(svc.pending_quit_consent(), None);
    assert_eq!(svc.pending_quit_consent_origin(), None);
    for _ in 0..5 {
        svc.poll();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(svc.pending_quit_consent(), None);

    // Next scheduled tick asks again (still false -> stays Ready).
    svc.tick_at_for_test(now() + Duration::from_secs(60), false);
    svc.poll();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(svc.pending_quit_consent(), None);

    // Once allowed, reconsider_auto_install immediately starts the automatic install.
    allow.store(true, Ordering::SeqCst);
    svc.reconsider_auto_install();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let attempt = svc.pending_quit_consent().expect("auto-install AskQuit");
    assert_eq!(
        svc.pending_quit_consent_origin(),
        Some(InstallOrigin::Automatic)
    );

    // Deferring an automatic install at quit consent does not spin on poll(), but
    // reconsider_auto_install() lets the app retry once idle again.
    svc.defer_quit(attempt);
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert_eq!(svc.pending_quit_consent(), None);
    assert_eq!(svc.pending_quit_consent_origin(), None);
    for _ in 0..5 {
        svc.poll();
    }
    assert_eq!(svc.pending_quit_consent(), None);

    svc.reconsider_auto_install();
    let attempt2 = svc
        .pending_quit_consent()
        .expect("retried auto-install after defer");
    assert_eq!(
        svc.pending_quit_consent_origin(),
        Some(InstallOrigin::Automatic)
    );

    // Explicit cancellation is respected even across reconsider_auto_install().
    svc.cancel_quit(attempt2);
    svc.reconsider_auto_install();
    assert_eq!(svc.pending_quit_consent(), None);
}

#[test]
fn manual_install_and_install_on_quit_bypass_may_auto_install_and_report_manual_origin() {
    let allow = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let hooks = Arc::new(GateHooks {
        allow: Arc::clone(&allow),
        calls: Arc::clone(&calls),
    });
    let plat = Arc::new(AutoPlatform::new("2.0.0"));
    let ioq_flag = Arc::clone(&plat.installed_on_quit);

    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.auto_install_on_ready = false;
    cfg.install_on_quit = true;
    cfg.initial_delay = Duration::from_secs(600);

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        None,
        Some(hooks),
        None,
        None,
    );
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Manual install does not consult may_auto_install and reports InstallOrigin::Manual.
    let _ = svc.install();
    let attempt = svc.pending_quit_consent().expect("manual AskQuit");
    assert_eq!(
        svc.pending_quit_consent_origin(),
        Some(InstallOrigin::Manual)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Cancel and quit: install-on-quit also bypasses may_auto_install.
    svc.cancel_quit(attempt);
    assert!(svc.quitting());
    svc.finish_quit();
    assert!(ioq_flag.load(Ordering::SeqCst));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn quit_requester_with_origin_distinguishes_automatic_from_manual() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let plat = Arc::new(AutoPlatform::new("2.0.0"));
    let relaunched = Arc::clone(&plat.relaunch_called);

    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.auto_install_on_ready = true;
    cfg.initial_delay = Duration::from_secs(600);

    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);
    svc.set_quit_requester_with_origin(Some(Arc::new(move |_attempt, origin, reply| {
        seen_cb.lock().unwrap().push(origin);
        match origin {
            InstallOrigin::Automatic => reply(QuitDecision::Deferred),
            InstallOrigin::Manual => reply(QuitDecision::Approved),
        }
    })));

    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    // Wait for automatic AskQuit to be invoked and deferred back to Ready.
    poll_until(&mut svc, |s| {
        !seen.lock().unwrap().is_empty()
            && s.snapshot().state == View::Ready("2.0.0".to_owned())
            && s.pending_quit_consent().is_none()
    });
    assert_eq!(*seen.lock().unwrap(), vec![InstallOrigin::Automatic]);
    assert!(!relaunched.load(Ordering::SeqCst));

    // User presses Restart -> callback receives Manual and approves.
    let _ = svc.install();
    poll_until(&mut svc, |s| s.handoff_quit());
    assert_eq!(
        *seen.lock().unwrap(),
        vec![InstallOrigin::Automatic, InstallOrigin::Manual]
    );
    assert!(relaunched.load(Ordering::SeqCst));
}
