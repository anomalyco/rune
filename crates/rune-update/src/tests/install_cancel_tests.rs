//! Cross-platform tests for interactive install cancellation (e.g. dismissed polkit prompt) and
//! `Platform::allows_auto_install` gating.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use crate::config::UpdaterConfig;
use crate::machine::{QUIT_CANCELLED, Target, View};
use crate::platform::{Platform, Report, StageStep};
use crate::service::{Answer, QuitDecision, QuitRequester, UpdaterService};
use crate::store::{MemoryUpdateStore, UpdateStore as _};

struct PromptingPlatform {
    cancel_next: AtomicBool,
    install_calls: AtomicUsize,
}

impl Platform for PromptingPlatform {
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
        self.install_calls.fetch_add(1, Ordering::SeqCst);
        if self.cancel_next.swap(false, Ordering::SeqCst) {
            Err(QUIT_CANCELLED.to_owned())
        } else {
            Ok(())
        }
    }

    fn allows_auto_install(&self) -> bool {
        false
    }

    fn fallback_download_url(&self) -> Option<String> {
        Some("https://example.com/app-2.0.0.deb".to_owned())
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
    panic!("timed out waiting for state: {:?}", svc.snapshot());
}

#[test]
fn cancelled_install_returns_to_ready_without_failure_strike_or_fallback() {
    let mut cfg = UpdaterConfig::new("Acme", "1.0.0");
    cfg.auto_check = false;
    cfg.auto_install_on_ready = true;
    cfg.initial_delay = Duration::from_secs(3600);
    cfg.check_interval = Duration::from_secs(3600);

    let store = Arc::new(MemoryUpdateStore::default());
    let platform = Arc::new(PromptingPlatform {
        cancel_next: AtomicBool::new(true),
        install_calls: AtomicUsize::new(0),
    });
    let plat_for_factory: Arc<dyn Platform> = platform.clone();
    let approve_quit: QuitRequester = Arc::new(|_attempt, reply| reply(QuitDecision::Approved));
    let mut svc = UpdaterService::start(
        &cfg,
        Box::new(move || Some(plat_for_factory)),
        Some(store.clone()),
        None,
        Some(approve_quit),
        None,
    );

    poll_until(&mut svc, |s| s.snapshot().state == View::Idle);
    let _check = svc.check();
    poll_until(&mut svc, |s| {
        s.snapshot().state == View::Ready("2.0.0".to_owned())
    });

    // `allows_auto_install() == false` suppresses automatic install even when configured.
    for _ in 0..10 {
        svc.poll();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(platform.install_calls.load(Ordering::SeqCst), 0);

    // Explicit install dismissed by the user returns to Ready without recording FailedApply or
    // degrading to DownloadRequired.
    let ticket = svc.install();
    let mut answer = None;
    for _ in 0..400 {
        svc.poll();
        if let Some(a) = svc.take_answer(ticket) {
            answer = Some(a);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        answer,
        Some(Answer::Installed(Err(QUIT_CANCELLED.to_owned())))
    );
    assert_eq!(svc.snapshot().state, View::Ready("2.0.0".to_owned()));
    assert!(!svc.handoff_quit());
    assert!(store.load().unwrap().failed_apply.is_none());

    // Retrying after cancellation succeeds and triggers handoff quit.
    let retry = svc.install();
    let mut retry_answer = None;
    for _ in 0..400 {
        svc.poll();
        if let Some(a) = svc.take_answer(retry) {
            retry_answer = Some(a);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(retry_answer, Some(Answer::Installed(Ok(()))));
    assert!(svc.handoff_quit());
}
