//! Tests for `UpdaterConfig::ready_refresh_interval` (`with_ready_refresh_interval`).

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::machine::{Target, View};
use crate::model::BuildChannel;
use crate::platform::{Platform, Report, StageStep};
use crate::schedule::{
    ACTIVE_GRACE, AutoCheckEffect, AutoCheckEvent, AutoCheckState, FocusWindow, READY_REFRESH_DEV,
    READY_REFRESH_RELEASE,
};
use crate::service::{Answer, UpdaterService};
use crate::store::MemoryUpdateStore;

fn poll_until(svc: &mut UpdaterService, timeout: Duration, pred: impl Fn(&UpdaterService) -> bool) {
    let deadline = rune_core::time::now() + timeout;
    loop {
        svc.poll();
        if pred(svc) {
            return;
        }
        assert!(
            rune_core::time::now() < deadline,
            "timed out waiting for UpdaterService state: {:?}",
            svc.snapshot()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

struct Gate {
    entered_tx: Mutex<Option<mpsc::Sender<()>>>,
    release_rx: Mutex<Option<mpsc::Receiver<()>>>,
}

struct GateHandle {
    entered_rx: mpsc::Receiver<()>,
    release_tx: mpsc::Sender<()>,
}

fn gate() -> (Arc<Gate>, GateHandle) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    (
        Arc::new(Gate {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
        }),
        GateHandle {
            entered_rx,
            release_tx,
        },
    )
}

impl Gate {
    fn wait(&self) {
        if let Some(tx) = self.entered_tx.lock().unwrap().take() {
            tx.send(()).ok();
        }
        if let Some(rx) = self.release_rx.lock().unwrap().take() {
            rx.recv_timeout(Duration::from_secs(5)).ok();
        }
    }
}

struct ScriptedCheck {
    result: Result<Option<Target>, String>,
    gate: Option<Arc<Gate>>,
}

struct ScriptedStage {
    result: Result<(), String>,
    gate: Option<Arc<Gate>>,
}

struct ScriptedPlatform {
    checks: Mutex<VecDeque<ScriptedCheck>>,
    stages: Mutex<VecDeque<ScriptedStage>>,
    default_check: Mutex<Result<Option<Target>, String>>,
    check_count: AtomicUsize,
    stage_count: AtomicUsize,
    installed: AtomicBool,
}

impl ScriptedPlatform {
    fn new(
        checks: Vec<ScriptedCheck>,
        stages: Vec<ScriptedStage>,
        default_check: Result<Option<Target>, String>,
    ) -> Self {
        Self {
            checks: Mutex::new(checks.into()),
            stages: Mutex::new(stages.into()),
            default_check: Mutex::new(default_check),
            check_count: AtomicUsize::new(0),
            stage_count: AtomicUsize::new(0),
            installed: AtomicBool::new(false),
        }
    }
}

impl Platform for ScriptedPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }

    fn check(&self) -> Result<Option<Target>, String> {
        self.check_count.fetch_add(1, Ordering::AcqRel);
        let scripted = self.checks.lock().unwrap().pop_front();
        if let Some(step) = scripted {
            if let Some(g) = step.gate {
                g.wait();
            }
            step.result
        } else {
            self.default_check.lock().unwrap().clone()
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        self.stage_count.fetch_add(1, Ordering::AcqRel);
        report(StageStep::Downloading { delta: false }, 50, 100);
        let scripted = self.stages.lock().unwrap().pop_front();
        if let Some(step) = scripted {
            if let Some(g) = step.gate {
                g.wait();
            }
            if step.result.is_ok() {
                report(StageStep::Downloading { delta: false }, 100, 100);
            }
            step.result
        } else {
            report(StageStep::Downloading { delta: false }, 100, 100);
            Ok(())
        }
    }

    fn install(&self) -> Result<(), String> {
        self.installed.store(true, Ordering::Release);
        Ok(())
    }

    fn supports_install_on_quit(&self) -> bool {
        true
    }

    fn installs_on_quit(&self) -> bool {
        true
    }
}

#[test]
fn ready_refresh_interval_config_defaults_and_validation() {
    let def = UpdaterConfig::new("Demo", "1.0.0");
    assert_eq!(def.ready_refresh_interval, None);
    assert_eq!(
        def.effective_ready_refresh_interval(),
        READY_REFRESH_RELEASE
    );
    assert!(def.validate().is_ok());

    let dev = UpdaterConfig::new("Demo", "1.0.0").with_channels(BuildChannel::Dev, "dev");
    assert_eq!(dev.ready_refresh_interval, None);
    assert_eq!(dev.effective_ready_refresh_interval(), READY_REFRESH_DEV);

    for ch in [
        BuildChannel::Beta,
        BuildChannel::Stable,
        BuildChannel::Local,
        BuildChannel::Other,
    ] {
        let cfg = UpdaterConfig::new("Demo", "1.0.0").with_channels(ch, ch.as_str());
        assert_eq!(
            cfg.effective_ready_refresh_interval(),
            READY_REFRESH_RELEASE
        );
    }

    let zero = UpdaterConfig::new("Demo", "1.0.0").with_ready_refresh_interval(Duration::ZERO);
    assert!(zero.validate().is_err());
    assert_eq!(
        zero.effective_ready_refresh_interval(),
        READY_REFRESH_RELEASE
    );

    let zero_dev = UpdaterConfig::new("Demo", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_ready_refresh_interval(Duration::ZERO);
    assert!(zero_dev.validate().is_err());
    assert_eq!(
        zero_dev.effective_ready_refresh_interval(),
        READY_REFRESH_DEV
    );

    let custom_stable =
        UpdaterConfig::new("Demo", "1.0.0").with_ready_refresh_interval(Duration::from_secs(300));
    assert_eq!(
        custom_stable.ready_refresh_interval,
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        custom_stable.effective_ready_refresh_interval(),
        Duration::from_secs(300)
    );
    assert!(custom_stable.validate().is_ok());

    let custom_dev = UpdaterConfig::new("Demo", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_ready_refresh_interval(Duration::from_secs(300));
    assert_eq!(
        custom_dev.effective_ready_refresh_interval(),
        Duration::from_secs(300)
    );
    assert!(custom_dev.validate().is_ok());
}

#[test]
fn ready_refresh_rechecks_while_staged_keeps_manual_false_and_replaces_only_after_stage() {
    let (check2_gate, check2_handle) = gate();
    let (stage2_gate, stage2_handle) = gate();

    let plat = Arc::new(ScriptedPlatform::new(
        vec![
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
                gate: None,
            },
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.1.0".to_owned()))),
                gate: Some(check2_gate),
            },
        ],
        vec![
            ScriptedStage {
                result: Ok(()),
                gate: None,
            },
            ScriptedStage {
                result: Ok(()),
                gate: Some(stage2_gate),
            },
        ],
        Ok(Some(Target::Restart("2.1.0".to_owned()))),
    ));

    // Leave `check_interval` at the 10-minute default while setting a short ready-refresh interval
    // to prove `ready_refresh_interval` fires on time without waiting for `check_interval`.
    let mut cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_ready_refresh_interval(Duration::from_millis(40));
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_check = true;
    cfg.install_on_quit = true;

    let plat_for_worker = Arc::clone(&plat);
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        None,
        None,
    );

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert!(!svc.is_manual_check_active());
    assert!(svc.installs_on_quit());

    // Wait for the scheduled ready-refresh check to enter `platform.check()`.
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    loop {
        svc.poll();
        if check2_handle.entered_rx.try_recv().is_ok() {
            break;
        }
        assert!(
            rune_core::time::now() < deadline,
            "timed out waiting for scheduled ready-refresh check (check_count={})",
            plat.check_count.load(Ordering::Acquire)
        );
        thread::sleep(Duration::from_millis(5));
    }

    // While the scheduled refresh check runs: still scheduled (not manual), still Ready("2.0.0"),
    // and still installable on quit.
    svc.poll();
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert!(!svc.is_manual_check_active());
    assert!(svc.installs_on_quit());

    // Let check 2 finish with 2.1.0 and enter staging for 2.1.0.
    check2_handle.release_tx.send(()).unwrap();
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    loop {
        svc.poll();
        if stage2_handle.entered_rx.try_recv().is_ok() {
            break;
        }
        assert!(
            rune_core::time::now() < deadline,
            "timed out waiting for 2.1.0 staging to begin"
        );
        thread::sleep(Duration::from_millis(5));
    }

    // While 2.1.0 is staging, 2.0.0 stays the ready update and is not replaced yet.
    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().staging.as_deref() == Some("2.1.0")
    });
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert!(!svc.is_manual_check_active());

    // Once 2.1.0 finishes staging, Ready switches to 2.1.0.
    stage2_handle.release_tx.send(()).unwrap();
    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.1.0".to_owned())
    });
    assert!(!svc.is_manual_check_active());
    assert!(svc.installs_on_quit());
}

#[test]
fn ready_refresh_failure_keeps_staged_update_installable() {
    let plat = Arc::new(ScriptedPlatform::new(
        vec![
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
                gate: None,
            },
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.1.0".to_owned()))),
                gate: None,
            },
        ],
        vec![
            ScriptedStage {
                result: Ok(()),
                gate: None,
            },
            ScriptedStage {
                result: Err("transient download error".to_owned()),
                gate: None,
            },
        ],
        Ok(Some(Target::Restart("2.0.0".to_owned()))),
    ));

    let mut cfg =
        UpdaterConfig::new("Demo", "1.0.0").with_ready_refresh_interval(Duration::from_millis(30));
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_check = true;
    cfg.install_on_quit = true;

    let plat_for_worker = Arc::clone(&plat);
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        None,
        None,
    );

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    // Wait for the failed refresh stage of 2.1.0 to settle back to Ready("2.0.0").
    poll_until(&mut svc, Duration::from_secs(2), |s| {
        plat.stage_count.load(Ordering::Acquire) >= 2
            && s.snapshot().state == View::Ready("2.0.0".to_owned())
            && s.snapshot().staging.is_none()
    });
    assert!(svc.installs_on_quit());
    assert!(!svc.is_manual_check_active());

    // The previously staged 2.0.0 update must still install cleanly.
    let t = svc.install();
    let attempt = svc
        .pending_quit_consent()
        .expect("staged 2.0.0 should request quit consent");
    svc.approve_quit(attempt);
    poll_until(&mut svc, Duration::from_secs(2), |s| s.handoff_quit());
    assert_eq!(svc.take_answer(t), Some(Answer::Installed(Ok(()))));
    assert!(plat.installed.load(Ordering::Acquire));
}

#[test]
fn install_succeeds_during_in_flight_ready_refresh_check() {
    let (check2_gate, check2_handle) = gate();

    let plat = Arc::new(ScriptedPlatform::new(
        vec![
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
                gate: None,
            },
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
                gate: Some(check2_gate),
            },
        ],
        vec![ScriptedStage {
            result: Ok(()),
            gate: None,
        }],
        Ok(Some(Target::Restart("2.0.0".to_owned()))),
    ));

    let mut cfg =
        UpdaterConfig::new("Demo", "1.0.0").with_ready_refresh_interval(Duration::from_millis(30));
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_check = true;

    let plat_for_worker = Arc::clone(&plat);
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        None,
        None,
    );

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    // Wait for the scheduled ready-refresh check to be in flight.
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    loop {
        svc.poll();
        if check2_handle.entered_rx.try_recv().is_ok() {
            break;
        }
        assert!(rune_core::time::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }

    // Request install while the refresh check is running.
    let install_ticket = svc.install();
    check2_handle.release_tx.send(()).unwrap();

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.pending_quit_consent().is_some()
    });
    let attempt = svc.pending_quit_consent().unwrap();
    svc.approve_quit(attempt);
    poll_until(&mut svc, Duration::from_secs(2), |s| s.handoff_quit());
    assert_eq!(
        svc.take_answer(install_ticket),
        Some(Answer::Installed(Ok(())))
    );
    assert!(plat.installed.load(Ordering::Acquire));
}

#[test]
fn ready_refresh_none_keeps_default_channel_cooldown() {
    let plat = Arc::new(ScriptedPlatform::new(
        vec![ScriptedCheck {
            result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
            gate: None,
        }],
        vec![ScriptedStage {
            result: Ok(()),
            gate: None,
        }],
        Ok(Some(Target::Restart("2.1.0".to_owned()))),
    ));

    // Default `ready_refresh_interval: None` must keep the 1h/6h cooldown even when
    // `check_interval` ticks frequently.
    let mut cfg = UpdaterConfig::new("Demo", "1.0.0");
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_millis(20);
    cfg.auto_check = true;
    assert_eq!(cfg.ready_refresh_interval, None);

    let plat_for_worker = Arc::clone(&plat);
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        None,
        None,
    );

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    // Let several `check_interval` ticks fire.
    let end = rune_core::time::now() + Duration::from_millis(120);
    while rune_core::time::now() < end {
        svc.poll();
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(plat.check_count.load(Ordering::Acquire), 1);
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
}

#[test]
fn ready_refresh_respects_focus_deferral_and_auto_check_toggle() {
    // 1. Focus deferral and immediate refocus wake with a custom 5-minute ready-refresh interval.
    let base = rune_core::time::now();
    let t = |secs: u64| base + Duration::from_secs(secs);
    let custom = Duration::from_secs(5 * 60);

    let mut st = AutoCheckState::default();
    assert_eq!(
        st.step(AutoCheckEvent::EnteredReady { now: t(100) }),
        AutoCheckEffect::None
    );
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(100 + 299),
            ready_refresh: custom,
        }),
        AutoCheckEffect::None
    );
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(100 + 300),
            ready_refresh: custom,
        }),
        AutoCheckEffect::CheckNow
    );
    // Unfocused for less than ACTIVE_GRACE (30m) still checks on schedule.
    assert_eq!(
        st.step(AutoCheckEvent::FocusChanged {
            focused: false,
            now: t(400),
        }),
        AutoCheckEffect::None
    );
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(700),
            ready_refresh: custom,
        }),
        AutoCheckEffect::CheckNow
    );
    // Once unfocused >= ACTIVE_GRACE, the next due ready-refresh tick defers until focus returns.
    assert_eq!(
        st.step(AutoCheckEvent::Tick {
            now: t(400 + ACTIVE_GRACE.as_secs()),
            ready_refresh: custom,
        }),
        AutoCheckEffect::None
    );
    assert_eq!(st, AutoCheckState::DeferredUntilFocus);
    assert_eq!(
        st.step(AutoCheckEvent::FocusChanged {
            focused: true,
            now: t(400 + ACTIVE_GRACE.as_secs() + 60),
        }),
        AutoCheckEffect::CheckNow
    );
    assert_eq!(
        st,
        AutoCheckState::Active {
            focus: FocusWindow::Focused,
        }
    );

    // 2. Toggling `set_auto_check_enabled(false)` suppresses ready-refresh ticks, and re-enabling
    // resumes them.
    let plat = Arc::new(ScriptedPlatform::new(
        vec![ScriptedCheck {
            result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
            gate: None,
        }],
        vec![ScriptedStage {
            result: Ok(()),
            gate: None,
        }],
        Ok(Some(Target::Restart("2.0.0".to_owned()))),
    ));

    let mut cfg =
        UpdaterConfig::new("Demo", "1.0.0").with_ready_refresh_interval(Duration::from_millis(30));
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_check = false;

    let plat_for_worker = Arc::clone(&plat);
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        None,
        None,
    );

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Idle
    });
    let ticket = svc.check();
    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });
    assert_eq!(
        svc.take_answer(ticket),
        Some(Answer::Checked(View::Ready("2.0.0".to_owned())))
    );
    assert_eq!(plat.check_count.load(Ordering::Acquire), 1);

    // With auto_check disabled, no ready-refresh ticks fire.
    let end = rune_core::time::now() + Duration::from_millis(100);
    while rune_core::time::now() < end {
        svc.poll();
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(plat.check_count.load(Ordering::Acquire), 1);

    // Re-enabling auto_check resumes ready-refresh ticks promptly.
    svc.set_auto_check_enabled(true);
    poll_until(&mut svc, Duration::from_secs(2), |_| {
        plat.check_count.load(Ordering::Acquire) >= 2
    });
    assert!(!svc.is_manual_check_active());
}

#[test]
fn ready_refresh_sub_microsecond_interval_does_not_hang_poll_or_accumulate_waiters() {
    let (check2_gate, check2_handle) = gate();

    let plat = Arc::new(ScriptedPlatform::new(
        vec![
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.0.0".to_owned()))),
                gate: None,
            },
            ScriptedCheck {
                result: Ok(Some(Target::Restart("2.1.0".to_owned()))),
                gate: Some(check2_gate),
            },
        ],
        vec![
            ScriptedStage {
                result: Ok(()),
                gate: None,
            },
            ScriptedStage {
                result: Ok(()),
                gate: None,
            },
        ],
        Ok(Some(Target::Restart("2.1.0".to_owned()))),
    ));

    let mut cfg =
        UpdaterConfig::new("Demo", "1.0.0").with_ready_refresh_interval(Duration::from_nanos(1));
    assert!(cfg.validate().is_ok());
    cfg.initial_delay = Duration::ZERO;
    cfg.check_interval = Duration::from_secs(600);
    cfg.auto_check = true;

    let plat_for_worker = Arc::clone(&plat);
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_worker)),
        Some(Arc::new(MemoryUpdateStore::default())),
        None,
        None,
        None,
    );

    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    // Wait for the scheduled refresh check to enter `platform.check()`.
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    loop {
        svc.poll();
        if check2_handle.entered_rx.try_recv().is_ok() {
            break;
        }
        assert!(
            rune_core::time::now() < deadline,
            "timed out waiting for scheduled ready-refresh check"
        );
        thread::sleep(Duration::from_millis(2));
    }

    // Repeatedly poll while check 2 is held in flight: every `poll()` must return promptly (never
    // spin forever on same-poll timer re-arms) and keep owned/check waiters bounded to O(1).
    for _ in 0..50 {
        let start = rune_core::time::now();
        svc.poll();
        let elapsed = rune_core::time::now().saturating_duration_since(start);
        assert!(
            elapsed < Duration::from_millis(200),
            "poll() took unexpectedly long ({elapsed:?}) under 1ns ready_refresh_interval"
        );
        let (waiters, own) = svc.scheduled_waiter_counts_for_test();
        assert!(
            waiters <= 1 && own <= 1,
            "expected bounded O(1) scheduled waiters while refresh check is in flight, got waiters={waiters}, own={own}"
        );
        assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
        assert!(!svc.is_manual_check_active());
        thread::sleep(Duration::from_millis(1));
    }

    // Release check 2 so 2.1.0 stages and replaces 2.0.0 cleanly.
    check2_handle.release_tx.send(()).unwrap();
    poll_until(&mut svc, Duration::from_secs(2), |s| {
        s.snapshot().state == View::Ready("2.1.0".to_owned())
    });
    assert!(!svc.is_manual_check_active());
    let (waiters, own) = svc.scheduled_waiter_counts_for_test();
    assert!(waiters <= 1 && own <= 1);
}
