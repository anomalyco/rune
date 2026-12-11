use crate::web_state::{
    DEFAULT_WEB_HIGHLIGHTS_URL, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect, ModuleEvent,
    ModuleMachine, ModuleState, is_valid_wasm_header,
};
use crate::{set_web_highlights_url, set_web_waker, web_ready_generation};

#[test]
fn initial_state_is_unloaded_with_default_url() {
    let m: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(*m.state(), ModuleState::Unloaded);
    assert_eq!(m.url(), DEFAULT_WEB_HIGHLIGHTS_URL);
    assert_eq!(m.ready_module(), None);
}

#[test]
fn request_starts_single_fetch_and_deduplicates_concurrent_requests() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_HIGHLIGHTS_URL.to_owned(),
        })
    );
    assert_eq!(*m.state(), ModuleState::Loading { attempt: 1 });

    // Repeat requests while loading never spawn duplicate fetches.
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(*m.state(), ModuleState::Loading { attempt: 1 });
}

#[test]
fn loaded_transitions_to_ready_and_locks_state() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert!(matches!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch { attempt: 1, .. })
    ));

    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 42
        }),
        Some(ModuleEffect::NotifyReady)
    );
    assert_eq!(*m.state(), ModuleState::Ready(42));
    assert_eq!(m.ready_module(), Some(&42));

    // Once ready, further requests, duplicate completions, failures, and URL edits are no-ops.
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 99
        }),
        None
    );
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(
        m.step(ModuleEvent::SetUrl("/other/highlights.wasm".to_owned())),
        None
    );
    assert_eq!(m.ready_module(), Some(&42));
    assert_eq!(m.url(), DEFAULT_WEB_HIGHLIGHTS_URL);
}

#[test]
fn load_failed_prevents_per_frame_retry_storms() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    let _ = m.step(ModuleEvent::Request);
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(*m.state(), ModuleState::Failed);
    assert_eq!(m.ready_module(), None);

    // Subsequent highlight requests stay in Failed (falling back to Lang::AUTO) without retrying.
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(*m.state(), ModuleState::Failed);
}

#[test]
fn set_url_while_loading_supersedes_and_ignores_stale_attempts() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_HIGHLIGHTS_URL.to_owned(),
        })
    );

    assert_eq!(
        m.step(ModuleEvent::SetUrl("  /cdn/highlights.wasm  ".to_owned())),
        Some(ModuleEffect::StartFetch {
            attempt: 2,
            url: "/cdn/highlights.wasm".to_owned(),
        })
    );
    assert_eq!(*m.state(), ModuleState::Loading { attempt: 2 });
    assert_eq!(m.url(), "/cdn/highlights.wasm");

    // Stale attempt 1 failure or completion must be dropped without disturbing attempt 2.
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(*m.state(), ModuleState::Loading { attempt: 2 });
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 11
        }),
        None
    );
    assert_eq!(*m.state(), ModuleState::Loading { attempt: 2 });
    assert_eq!(m.ready_module(), None);

    // Matching attempt 2 completion promotes to Ready.
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 2,
            module: 22
        }),
        Some(ModuleEffect::NotifyReady)
    );
    assert_eq!(m.ready_module(), Some(&22));
}

#[test]
fn set_url_before_request_stays_lazy_and_ignores_empty_or_duplicate_urls() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(m.step(ModuleEvent::SetUrl(String::new())), None);
    assert_eq!(m.step(ModuleEvent::SetUrl("   \t\n ".to_owned())), None);
    assert_eq!(m.url(), DEFAULT_WEB_HIGHLIGHTS_URL);
    assert_eq!(*m.state(), ModuleState::Unloaded);

    assert_eq!(
        m.step(ModuleEvent::SetUrl(" /assets/highlights.wasm ".to_owned())),
        None
    );
    assert_eq!(m.url(), "/assets/highlights.wasm");
    assert_eq!(*m.state(), ModuleState::Unloaded);

    // Identical URL is a no-op.
    assert_eq!(
        m.step(ModuleEvent::SetUrl("/assets/highlights.wasm".to_owned())),
        None
    );
    assert_eq!(*m.state(), ModuleState::Unloaded);

    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "/assets/highlights.wasm".to_owned(),
        })
    );
}

#[test]
fn set_url_after_failure_rearms_lazy_fetch_with_new_attempt() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    let _ = m.step(ModuleEvent::Request);
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(*m.state(), ModuleState::Failed);

    // Same or empty URL does not re-arm a failed load.
    assert_eq!(
        m.step(ModuleEvent::SetUrl(DEFAULT_WEB_HIGHLIGHTS_URL.to_owned())),
        None
    );
    assert_eq!(*m.state(), ModuleState::Failed);
    assert_eq!(m.step(ModuleEvent::SetUrl("   ".to_owned())), None);
    assert_eq!(*m.state(), ModuleState::Failed);

    // A new URL resets to Unloaded so the next request fetches from the new URL.
    assert_eq!(
        m.step(ModuleEvent::SetUrl("/retry/highlights.wasm".to_owned())),
        None
    );
    assert_eq!(*m.state(), ModuleState::Unloaded);
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 2,
            url: "/retry/highlights.wasm".to_owned(),
        })
    );
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 2,
            module: 77
        }),
        Some(ModuleEffect::NotifyReady)
    );
    assert_eq!(m.ready_module(), Some(&77));
}

#[test]
fn unloaded_ignores_spurious_completions() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 5
        }),
        None
    );
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(*m.state(), ModuleState::Unloaded);
}

#[test]
fn wasm_magic_header_and_size_bounds_reject_non_wasm_payloads() {
    assert!(!is_valid_wasm_header(b"", 0));
    assert!(!is_valid_wasm_header(b"\0as", 8));
    assert!(!is_valid_wasm_header(b"\0asm", MIN_WASM_BYTES - 1));
    assert!(!is_valid_wasm_header(
        b"\0asm\x01\0\0\0",
        MAX_WASM_BYTES + 1
    ));
    assert!(!is_valid_wasm_header(b"<!doctype html>", 2048));
    assert!(!is_valid_wasm_header(b"404 Not Found", 13));

    assert!(is_valid_wasm_header(b"\0asm", MIN_WASM_BYTES));
    assert!(is_valid_wasm_header(b"\0asm\x01\0\0\0", 183_180));
    assert!(is_valid_wasm_header(b"\0asm", MAX_WASM_BYTES));
}

#[test]
fn public_web_hooks_are_safe_noops_on_non_browser_targets() {
    set_web_highlights_url("/custom/highlights.wasm");
    set_web_waker(|| {});
    let generation = web_ready_generation();
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert_eq!(generation, 0);
    let _ = generation;
}
