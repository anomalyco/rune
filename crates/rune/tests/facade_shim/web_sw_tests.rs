// Extracted from `crates/rune/src/platform/web_math/service_worker.rs` so it runs
// alongside `platform::web_math` in `platform_web_math` (sharing `rune::web::service_worker`).

use std::sync::Arc;

use super::*;
use crate::{App, AppSpec, Env, Runtime, el};

#[test]
fn native_apply_defaults_false_and_captures_when_enabled() {
    enable_memory_apply(false);
    assert!(!apply_update());
    assert!(!apply_update_with_message("ACTIVATE"));
    assert!(take_applied_updates().is_empty());

    enable_memory_apply(true);
    assert!(apply_update());
    assert!(apply_update_with_message(r#"{"action":"skip"}"#));
    assert!(apply_update_with_message(""));
    assert_eq!(
        take_applied_updates(),
        vec![
            DEFAULT_SKIP_WAITING_MESSAGE.to_owned(),
            r#"{"action":"skip"}"#.to_owned(),
            DEFAULT_SKIP_WAITING_MESSAGE.to_owned(),
        ]
    );
    assert!(take_applied_updates().is_empty());
    enable_memory_apply(false);
}

#[test]
fn app_on_service_worker_update_delivers_and_recovers_from_panic_in_headless_runtime() {
    let _labels = crate::labels::test_lock();
    #[derive(Default)]
    struct State {
        updates: usize,
        should_panic: bool,
    }
    let app = App::new(AppSpec::new(
        "sw",
        (200.0, 200.0),
        State::default,
        |_, _| el(),
    ))
    .recover_panics(true)
    .on_service_worker_update(|s, tx| {
        if s.should_panic {
            tx.copy("discard-me");
            panic!("sw boom");
        }
        s.updates += 1;
    });
    let (mut rt, _, _, _, _) = crate::platform::web_math::start_web_runtime(
        app,
        (200.0, 200.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    assert!(rt.notify_service_worker_update());
    assert_eq!(rt.state.updates, 1);
    rt.state.should_panic = true;
    assert!(rt.notify_service_worker_update());
    assert!(rt.take_copy_request().is_none());

    let mut plain = Runtime::new(
        State::default(),
        |_, _| el(),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    assert!(!plain.notify_service_worker_update());
}
