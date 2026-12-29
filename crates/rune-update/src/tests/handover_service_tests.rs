//! Cross-platform tests for `RestartStyle::Handover` wiring in `UpdaterConfig`, `Platform`, and
//! `UpdaterService` (`on_handover_save` -> `on_before_handoff` -> `install_handover` /
//! `on_handover_abort`).

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::config::{DEFAULT_HANDOVER_TIMEOUT, RestartStyle, UpdaterConfig};
use crate::hooks::{HandoffKind, UpdateHooks};
use crate::machine::{Target, View};
use crate::platform::{Platform, Report, StageStep};
use crate::service::{Answer, UpdaterService};
use crate::store::MemoryUpdateStore;

struct HandoverStubPlatform {
    outcome: Result<(), String>,
    received_handover: Arc<Mutex<Option<Vec<u8>>>>,
    standard_installs: Arc<Mutex<usize>>,
}

impl Platform for HandoverStubPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }
    fn check(&self) -> Result<Option<Target>, String> {
        Ok(Some(Target::Restart("2.0.0".to_owned())))
    }
    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        report(StageStep::Downloading { delta: false }, 10, 10);
        Ok(())
    }
    fn install(&self) -> Result<(), String> {
        *self.standard_installs.lock().unwrap() += 1;
        self.outcome.clone()
    }
    fn install_handover(&self, state: &[u8], _click_epoch_us: Option<u64>) -> Result<(), String> {
        *self.received_handover.lock().unwrap() = Some(state.to_vec());
        self.outcome.clone()
    }
}

struct DefaultFallbackPlatform {
    standard_calls: Arc<Mutex<Vec<Option<u64>>>>,
}

impl Platform for DefaultFallbackPlatform {
    fn version(&self) -> &str {
        "1.0.0"
    }
    fn check(&self) -> Result<Option<Target>, String> {
        Ok(None)
    }
    fn stage(&self, _report: Report<'_>) -> Result<(), String> {
        Ok(())
    }
    fn install(&self) -> Result<(), String> {
        Ok(())
    }
    fn install_with_click_epoch_us(&self, click_epoch_us: Option<u64>) -> Result<(), String> {
        self.standard_calls.lock().unwrap().push(click_epoch_us);
        Ok(())
    }
}

struct TraceHooks {
    payload: Vec<u8>,
    events: Arc<Mutex<Vec<String>>>,
}

impl UpdateHooks for TraceHooks {
    fn on_handover_save(&self) -> Vec<u8> {
        self.events.lock().unwrap().push("save".to_owned());
        self.payload.clone()
    }
    fn on_before_handoff(&self, kind: HandoffKind) {
        self.events
            .lock()
            .unwrap()
            .push(format!("before:{kind:?}"));
    }
    fn on_handover_abort(&self, reason: &str) {
        self.events
            .lock()
            .unwrap()
            .push(format!("abort:{reason}"));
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
    panic!("timed out waiting for UpdaterService: {:?}", svc.snapshot());
}

fn start_and_stage(
    style: RestartStyle,
    outcome: Result<(), String>,
    payload: Vec<u8>,
) -> (
    UpdaterService,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Option<Vec<u8>>>>,
    Arc<Mutex<usize>>,
) {
    let mut cfg = UpdaterConfig::new("demo", "1.0.0").with_restart_style(style);
    cfg.auto_check = false;
    cfg.initial_delay = Duration::ZERO;
    let received = Arc::new(Mutex::new(None));
    let standard = Arc::new(Mutex::new(0));
    let events = Arc::new(Mutex::new(Vec::new()));
    let plat = Arc::new(HandoverStubPlatform {
        outcome,
        received_handover: received.clone(),
        standard_installs: standard.clone(),
    });
    let hooks = Arc::new(TraceHooks {
        payload,
        events: events.clone(),
    });
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat)),
        Some(Arc::new(MemoryUpdateStore::default())),
        Some(hooks),
        None,
        None,
    );
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Idle));
    let _ = svc.check();
    poll_until(&mut svc, |s| matches!(s.snapshot().state, View::Ready(_)));
    (svc, events, received, standard)
}

#[test]
fn restart_style_defaults_to_standard_and_timeout_defaults_to_20s() {
    let cfg = UpdaterConfig::new("demo", "1.0.0");
    assert_eq!(cfg.restart_style, RestartStyle::Standard);
    assert_eq!(cfg.effective_handover_timeout(), DEFAULT_HANDOVER_TIMEOUT);
    let custom = cfg
        .with_restart_style(RestartStyle::Handover)
        .with_handover_timeout(Duration::from_secs(7));
    assert_eq!(custom.restart_style, RestartStyle::Handover);
    assert_eq!(custom.effective_handover_timeout(), Duration::from_secs(7));
}

#[test]
fn default_platform_install_handover_falls_back_to_standard_install() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let plat = DefaultFallbackPlatform {
        standard_calls: calls.clone(),
    };
    plat.install_handover(b"state", Some(12345)).unwrap();
    assert_eq!(*calls.lock().unwrap(), vec![Some(12345)]);
}

#[test]
fn handover_saves_before_handoff_and_does_not_abort_on_success() {
    let (mut svc, events, received, standard) =
        start_and_stage(RestartStyle::Handover, Ok(()), b"v1:page=42".to_vec());
    let ticket = svc.install();
    poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
    let attempt = svc.pending_quit_consent().unwrap();
    svc.approve_quit(attempt);
    let mut answer = None;
    for _ in 0..200 {
        svc.poll();
        if let Some(a) = svc.take_answer(ticket) {
            answer = Some(a);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(answer, Some(Answer::Installed(Ok(()))));
    assert!(svc.handoff_quit());
    assert_eq!(*received.lock().unwrap(), Some(b"v1:page=42".to_vec()));
    assert_eq!(*standard.lock().unwrap(), 0);
    assert_eq!(
        *events.lock().unwrap(),
        vec!["save".to_owned(), "before:Relaunch".to_owned()]
    );
}

#[test]
fn handover_calls_abort_hook_when_replacement_fails() {
    let (mut svc, events, received, _) = start_and_stage(
        RestartStyle::Handover,
        Err("timed out waiting for first frame".to_owned()),
        b"v1:keep".to_vec(),
    );
    let ticket = svc.install();
    poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
    let attempt = svc.pending_quit_consent().unwrap();
    svc.approve_quit(attempt);
    let mut answer = None;
    for _ in 0..200 {
        svc.poll();
        if let Some(a) = svc.take_answer(ticket) {
            answer = Some(a);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        answer,
        Some(Answer::Installed(Err(
            "timed out waiting for first frame".to_owned()
        )))
    );
    assert!(!svc.handoff_quit());
    assert_eq!(*received.lock().unwrap(), Some(b"v1:keep".to_vec()));
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "save".to_owned(),
            "before:Relaunch".to_owned(),
            "abort:timed out waiting for first frame".to_owned(),
        ]
    );
}

#[test]
fn standard_restart_skips_handover_hooks() {
    let (mut svc, events, received, standard) = start_and_stage(
        RestartStyle::Standard,
        Err("boom".to_owned()),
        b"unused".to_vec(),
    );
    let ticket = svc.install();
    poll_until(&mut svc, |s| s.pending_quit_consent().is_some());
    let attempt = svc.pending_quit_consent().unwrap();
    svc.approve_quit(attempt);
    let mut answer = None;
    for _ in 0..200 {
        svc.poll();
        if let Some(a) = svc.take_answer(ticket) {
            answer = Some(a);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(answer, Some(Answer::Installed(Err("boom".to_owned()))));
    assert_eq!(*received.lock().unwrap(), None);
    assert_eq!(*standard.lock().unwrap(), 1);
    assert_eq!(*events.lock().unwrap(), vec!["before:Relaunch".to_owned()]);
}
