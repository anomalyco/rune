//! Tests for `UpdaterService` quit-consent handoff (`Plan::AwaitingQuit` -> `Effect::AskQuit`),
//! distinct `handoff_quit()` vs `installs_on_quit()`, and `revision()` vs `progress_revision()`.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::hooks::{ExternalOpen, HandoffKind, UpdateHooks};
use crate::machine::{Target, View};
use crate::platform::{Platform, Report, StageStep, open_external_with_hooks};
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
    assert!(
        svc2.installs_on_quit(),
        "installs_on_quit() must stay true after quitting() transitions to Disposed"
    );
    svc2.finish_quit();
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

#[test]
fn dynamic_install_on_quit_mid_session_spawns_background_ioq_thread() {
    struct DynamicIoqPlatform {
        ioq_thread_name: Arc<Mutex<Option<String>>>,
    }
    impl Platform for DynamicIoqPlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            Ok(Some(Target::Restart("2.0.0".to_owned())))
        }
        fn stage(&self, _report: Report<'_>) -> Result<(), String> {
            Ok(())
        }
        fn install(&self) -> Result<(), String> {
            Ok(())
        }
        fn supports_install_on_quit(&self) -> bool {
            true
        }
        // Simulates startup config.install_on_quit == false baked into Platform.
        fn installs_on_quit(&self) -> bool {
            false
        }
        fn install_on_quit(&self) {
            *self.ioq_thread_name.lock().unwrap() =
                std::thread::current().name().map(str::to_owned);
        }
    }

    let ioq_thread_name = Arc::new(Mutex::new(None));
    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    cfg.install_on_quit = false;

    let plat = Arc::new(DynamicIoqPlatform {
        ioq_thread_name: ioq_thread_name.clone(),
    });
    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert!(!svc.installs_on_quit());
    // Enable install_on_quit mid-session; must take effect immediately!
    svc.set_install_on_quit(true);
    assert!(svc.installs_on_quit());
    assert!(svc.quitting());
    assert!(svc.installs_on_quit(), "must remain true after quitting()");
    svc.finish_quit();
    assert_eq!(
        ioq_thread_name.lock().unwrap().as_deref(),
        Some("rune-update-ioq")
    );
}

#[test]
fn ask_quit_from_staging_bumps_revision_and_effect_log_reaches_hooks() {
    use std::sync::atomic::AtomicUsize;

    struct BarrierStagePlatform {
        checks: AtomicUsize,
        release_second_stage: Arc<AtomicBool>,
        fail_stage: Arc<AtomicBool>,
    }
    impl Platform for BarrierStagePlatform {
        fn version(&self) -> &str {
            "1.0.0"
        }
        fn check(&self) -> Result<Option<Target>, String> {
            let n = self.checks.fetch_add(1, Ordering::AcqRel);
            if n == 0 {
                Ok(Some(Target::Restart("2.0.0".to_owned())))
            } else {
                Ok(Some(Target::Restart("3.0.0".to_owned())))
            }
        }
        fn stage(&self, _report: Report<'_>) -> Result<(), String> {
            if self.checks.load(Ordering::Acquire) > 1 {
                while !self.release_second_stage.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            if self.fail_stage.load(Ordering::Acquire) {
                Err("boom".to_owned())
            } else {
                Ok(())
            }
        }
        fn install(&self) -> Result<(), String> {
            Ok(())
        }
        fn fallback_download_url(&self) -> Option<String> {
            self.fail_stage
                .load(Ordering::Acquire)
                .then(|| "https://example.test/app.dmg".to_owned())
        }
    }

    struct LogHooks {
        logs: Arc<Mutex<Vec<(bool, String)>>>,
    }
    impl UpdateHooks for LogHooks {
        fn on_log(&self, is_error: bool, msg: &str) {
            self.logs.lock().unwrap().push((is_error, msg.to_owned()));
        }
    }

    // 1. Ready("2.0.0") -> refresh check stages "3.0.0" -> install() enters Plan::Staging ->
    //    StageSucceeded settles into Plan::AwaitingQuit via Effect::AskQuit: must bump revision()
    //    and cause poll() to return true.
    let release = Arc::new(AtomicBool::new(false));
    let plat = Arc::new(BarrierStagePlatform {
        checks: AtomicUsize::new(0),
        release_second_stage: release.clone(),
        fail_stage: Arc::new(AtomicBool::new(false)),
    });
    let mut cfg = UpdaterConfig::new("demo", "1.0.0");
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    let mut svc = UpdaterService::start(&cfg, Box::new(move || Some(plat)), None, None, None, None);
    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _ = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    // Start refresh for 3.0.0 and wait until refresh enters Refresh::Staging("3.0.0").
    let _ = svc.check();
    poll_until(&mut svc, |s| s.staging_version_now() == Some("3.0.0"));
    // Request install while refresh is staging -> State::Installing { plan: Plan::Staging }.
    let _ = svc.install();
    assert_eq!(svc.pending_quit_consent(), None);
    let rev_before = svc.revision();
    release.store(true, Ordering::Release);
    let mut woke = false;
    for _ in 0..200 {
        if svc.poll() && svc.pending_quit_consent().is_some() {
            woke = true;
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(woke, "poll() must return true when AskQuit populates");
    assert!(
        svc.revision() > rev_before,
        "Effect::AskQuit must bump revision()"
    );

    // 2. Effect::Log invokes UpdateHooks::on_log.
    let logs = Arc::new(Mutex::new(Vec::new()));
    let plat2 = Arc::new(BarrierStagePlatform {
        checks: AtomicUsize::new(0),
        release_second_stage: Arc::new(AtomicBool::new(true)),
        fail_stage: Arc::new(AtomicBool::new(true)),
    });
    let hooks = Arc::new(LogHooks { logs: logs.clone() });
    let mut svc2 = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat2)),
        None,
        Some(hooks),
        None,
        None,
    );
    poll_until(&mut svc2, |s| s.snapshot().state == View::Idle);
    let _ = svc2.check();
    poll_until(&mut svc2, |s| {
        matches!(s.snapshot().state, View::DownloadRequired(_))
    });
    let captured = logs.lock().unwrap();
    assert!(
        captured
            .iter()
            .any(|(is_err, msg)| *is_err && msg.contains("falling back to download link")),
        "Effect::Log must invoke hooks.on_log: {captured:?}"
    );
}

#[test]
fn open_external_with_hooks_single_preflight_and_fail_closed() {
    use std::sync::atomic::AtomicUsize;

    struct HookStub {
        preflights: AtomicUsize,
        preflight_ok: bool,
        open_res: Result<ExternalOpen, String>,
    }
    impl UpdateHooks for HookStub {
        fn preflight_external_url(&self, _url: &str) -> Result<(), String> {
            self.preflights.fetch_add(1, Ordering::AcqRel);
            if self.preflight_ok {
                Ok(())
            } else {
                Err("blocked".to_owned())
            }
        }
        fn open_external_url(&self, _url: &str) -> Result<ExternalOpen, String> {
            self.open_res.clone()
        }
    }

    // Handled -> preflight once, OS opener NOT called.
    let h1 = HookStub {
        preflights: AtomicUsize::new(0),
        preflight_ok: true,
        open_res: Ok(ExternalOpen::Handled),
    };
    let mut os_called = false;
    open_external_with_hooks("  https://example.test/app.dmg  ", &h1, |_| {
        os_called = true;
        Ok(())
    })
    .unwrap();
    assert_eq!(h1.preflights.load(Ordering::Acquire), 1);
    assert!(!os_called);

    // UseSystemDefault -> preflight once, OS opener receives trimmed URL.
    let h2 = HookStub {
        preflights: AtomicUsize::new(0),
        preflight_ok: true,
        open_res: Ok(ExternalOpen::UseSystemDefault),
    };
    let mut got_url = String::new();
    open_external_with_hooks(" https://example.test/app.dmg ", &h2, |u| {
        got_url = u.to_owned();
        Ok(())
    })
    .unwrap();
    assert_eq!(h2.preflights.load(Ordering::Acquire), 1);
    assert_eq!(got_url, "https://example.test/app.dmg");

    // Hook Err -> fails closed, OS opener MUST NOT run!
    let h3 = HookStub {
        preflights: AtomicUsize::new(0),
        preflight_ok: true,
        open_res: Err("hook refused".to_owned()),
    };
    let mut os_called_3 = false;
    let err = open_external_with_hooks("https://example.test/app.dmg", &h3, |_| {
        os_called_3 = true;
        Ok(())
    })
    .unwrap_err();
    assert_eq!(h3.preflights.load(Ordering::Acquire), 1);
    assert!(!os_called_3);
    assert_eq!(err, "hook refused");

    // Preflight Err -> fails closed before hook open or OS opener.
    let h4 = HookStub {
        preflights: AtomicUsize::new(0),
        preflight_ok: false,
        open_res: Ok(ExternalOpen::UseSystemDefault),
    };
    let mut os_called_4 = false;
    assert!(
        open_external_with_hooks("https://example.test/app.dmg", &h4, |_| {
            os_called_4 = true;
            Ok(())
        })
        .is_err()
    );
    assert_eq!(h4.preflights.load(Ordering::Acquire), 1);
    assert!(!os_called_4);
}
