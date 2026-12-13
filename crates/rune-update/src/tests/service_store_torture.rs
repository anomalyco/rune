//! Tests for `UpdaterService` quit-consent handoff (`Plan::AwaitingQuit` -> `Effect::AskQuit`),
//! distinct `handoff_quit()` vs `installs_on_quit()`, and `revision()` vs `progress_revision()`.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::hooks::{HandoffKind, UpdateHooks};
use crate::machine::{Target, View};
use crate::platform::{Platform, Report, StageStep};
use crate::service::{Answer, QuitDecision, UpdaterService};
use crate::store::{MemoryUpdateStore, UpdateStore};

struct StubPlatform {
    installed_on_quit: Arc<AtomicBool>,
    relaunch_called: Arc<AtomicBool>,
}

impl Platform for StubPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }
    fn check(&self) -> Result<Option<Target>, String> {
        Ok(Some(Target::Restart("2.0.0".to_owned())))
    }
    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        report(StageStep::Downloading { delta: false }, 50, 100);
        report(StageStep::Downloading { delta: false }, 100, 100);
        Ok(())
    }
    fn install(&self) -> Result<(), String> {
        self.relaunch_called.store(true, Ordering::Release);
        Ok(())
    }
    fn supports_install_on_quit(&self) -> bool {
        true
    }
    fn installs_on_quit(&self) -> bool {
        true
    }
    fn install_on_quit(&self) {
        self.installed_on_quit.store(true, Ordering::Release);
    }
}

struct RecordingHooks {
    kinds: Arc<Mutex<Vec<HandoffKind>>>,
}

impl UpdateHooks for RecordingHooks {
    fn on_before_handoff(&self, kind: HandoffKind) {
        self.kinds.lock().unwrap().push(kind);
    }
}

fn poll_until(svc: &mut UpdaterService, pred: impl Fn(&UpdaterService) -> bool) {
    for _ in 0..200 {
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
fn updater_service_ask_quit_consent_handoff_vs_install_on_quit() {
    let installed_on_quit = Arc::new(AtomicBool::new(false));
    let relaunch_called = Arc::new(AtomicBool::new(false));
    let handoff_kinds = Arc::new(Mutex::new(Vec::new()));
    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.install_on_quit = true;

    let plat = Arc::new(StubPlatform {
        installed_on_quit: installed_on_quit.clone(),
        relaunch_called: relaunch_called.clone(),
    });
    let hooks = Arc::new(RecordingHooks {
        kinds: handoff_kinds.clone(),
    });
    let store = Arc::new(MemoryUpdateStore::default());

    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store.clone()),
        Some(hooks),
        None,
        None,
    );

    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let check_ticket = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(
        svc.take_answer(check_ticket),
        Some(Answer::Checked(View::Ready("2.0.0".to_owned())))
    );
    // Persistence is queued asynchronously on the worker thread (never blocking poll()).
    let mut persisted = None;
    for _ in 0..200 {
        persisted = store.read_ready();
        if persisted.as_deref() == Some("2.0.0") {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(persisted.as_deref(), Some("2.0.0"));
    assert!(svc.installs_on_quit());
    assert!(!svc.handoff_quit());

    // 1. InstallRequested -> Plan::AwaitingQuit -> QuitCancelled returns cleanly to Ready.
    let t_cancel = svc.install();
    let attempt1 = svc.pending_quit_consent().expect("AskQuit attempt");
    svc.cancel_quit(attempt1);
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert!(matches!(
        svc.take_answer(t_cancel),
        Some(Answer::Installed(Err(_)))
    ));
    assert!(!relaunch_called.load(Ordering::Acquire));

    // 2. InstallRequested -> QuitDeferred also returns cleanly to Ready.
    let t_defer = svc.install();
    let attempt2 = svc.pending_quit_consent().expect("AskQuit attempt 2");
    svc.defer_quit(attempt2);
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert!(matches!(
        svc.take_answer(t_defer),
        Some(Answer::Installed(Err(_)))
    ));

    // 3. InstallRequested -> QuitApproved -> Restart -> handoff_quit() == true, installs_on_quit() == false!
    let t_ok = svc.install();
    let attempt3 = svc.pending_quit_consent().expect("AskQuit attempt 3");
    svc.approve_quit(attempt3);
    poll_until(&mut svc, |s| s.handoff_quit());
    assert_eq!(svc.take_answer(t_ok), Some(Answer::Installed(Ok(()))));
    assert!(relaunch_called.load(Ordering::Acquire));
    assert!(!svc.installs_on_quit());
    assert_eq!(*handoff_kinds.lock().unwrap(), vec![HandoffKind::Relaunch]);
    assert!(svc.take_handoff_quit());
    // Calling quitting() during an active relaunch handoff MUST NOT start install_on_quit!
    assert!(!svc.quitting());
    assert!(!installed_on_quit.load(Ordering::Acquire));

    // 4. Separate service with QuitRequester callback approving automatically.
    let installed_ioq = Arc::new(AtomicBool::new(false));
    let relaunch_ioq = Arc::new(AtomicBool::new(false));
    let plat2 = Arc::new(StubPlatform {
        installed_on_quit: installed_ioq.clone(),
        relaunch_called: relaunch_ioq.clone(),
    });
    let hooks2_kinds = Arc::new(Mutex::new(Vec::new()));
    let hooks2 = Arc::new(RecordingHooks {
        kinds: hooks2_kinds.clone(),
    });
    let mut svc2 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat2)),
        None,
        Some(hooks2),
        Some(Arc::new(|_a, cb| cb(QuitDecision::Approved))),
        None,
    );
    poll_until(&mut svc2, |s| s.snapshot().state == View::Idle);
    let _ = svc2.check();
    poll_until(&mut svc2, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert!(svc2.quitting());
    assert!(installed_ioq.load(Ordering::Acquire));
    assert_eq!(
        *hooks2_kinds.lock().unwrap(),
        vec![HandoffKind::InstallOnQuit]
    );
}

#[test]
fn auto_install_on_ready_prompts_quit_consent_at_most_once_per_version() {
    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.auto_install_on_ready = true;

    let plat = Arc::new(StubPlatform {
        installed_on_quit: Arc::new(AtomicBool::new(false)),
        relaunch_called: Arc::new(AtomicBool::new(false)),
    });
    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);

    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    // Auto-install triggers AskQuit once when Ready("2.0.0") lands.
    poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
    let attempt = svc.pending_quit_consent().expect("first AskQuit attempt");

    // User cancels -> returns to Ready("2.0.0") and subsequent polls MUST NOT re-prompt.
    svc.cancel_quit(attempt);
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert_eq!(svc.pending_quit_consent(), None);
    for _ in 0..10 {
        svc.poll();
        assert_eq!(
            svc.pending_quit_consent(),
            None,
            "auto_install_on_ready must not re-prompt after user cancels"
        );
    }
}

#[test]
fn queued_persist_ready_drains_on_shutdown() {
    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;

    let store = Arc::new(MemoryUpdateStore::default());
    let plat = Arc::new(StubPlatform {
        installed_on_quit: Arc::new(AtomicBool::new(false)),
        relaunch_called: Arc::new(AtomicBool::new(false)),
    });
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(store.clone()),
        None,
        None,
        None,
    );

    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    // Immediately mark stopped via quitting() and drop service while PersistReady may still be in flight.
    let _ = svc.quitting();
    drop(svc);

    let mut persisted = None;
    for _ in 0..200 {
        persisted = store.read_ready();
        if persisted.as_deref() == Some("2.0.0") {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        persisted.as_deref(),
        Some("2.0.0"),
        "queued PersistReady must drain cleanly on shutdown"
    );
}
