//! Unit tests for the explicit browser `mermaid.wasm` loading state machine, header/export/import
//! validation helpers, and native no-op public hooks.

use super::{
    ALL_EXPORTS_MASK, DEFAULT_WEB_MERMAID_URL, MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleEffect,
    ModuleEvent, ModuleMachine, ModuleState, WASM_MAGIC, is_supported_import, is_valid_wasm_header,
    required_export_bit, set_web_mermaid_url, set_web_waker, web_ready_generation,
};

#[test]
fn request_loaded_happy_path_and_idempotency() {
    let mut m: ModuleMachine<&'static str> = ModuleMachine::new();
    assert_eq!(m.state(), &ModuleState::Unloaded);
    assert_eq!(m.url(), DEFAULT_WEB_MERMAID_URL);
    assert!(m.ready_module().is_none());

    // First Request transitions Unloaded -> Loading and schedules fetch.
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_MERMAID_URL.to_owned(),
        })
    );
    assert_eq!(m.state(), &ModuleState::Loading { attempt: 1 });

    // Duplicate Request while Loading does not spawn a second fetch.
    assert_eq!(m.step(ModuleEvent::Request), None);

    // Matching Loaded transitions Loading -> Ready and notifies host.
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: "mod-v1"
        }),
        Some(ModuleEffect::NotifyStateChanged)
    );
    assert_eq!(m.state(), &ModuleState::Ready("mod-v1"));
    assert_eq!(m.ready_module(), Some(&"mod-v1"));
    assert!(!m.is_failed());

    // Subsequent Request / Loaded / LoadFailed while Ready are no-ops.
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: "mod-dup"
        }),
        None
    );
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(m.ready_module(), Some(&"mod-v1"));
}

#[test]
fn stale_attempt_completions_are_ignored() {
    let mut m: ModuleMachine<&'static str> = ModuleMachine::new();
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_MERMAID_URL.to_owned(),
        })
    );
    // Wrong attempt id is ignored.
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 99,
            module: "wrong"
        }),
        None
    );
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 99 }), None);
    assert_eq!(m.state(), &ModuleState::Loading { attempt: 1 });

    // Changing URL while Loading supersedes attempt 1 with attempt 2.
    assert_eq!(
        m.step(ModuleEvent::SetUrl(" /v2/mermaid.wasm ".to_owned())),
        Some(ModuleEffect::StartFetch {
            attempt: 2,
            url: "/v2/mermaid.wasm".to_owned(),
        })
    );
    assert_eq!(m.url(), "/v2/mermaid.wasm");
    assert_eq!(m.state(), &ModuleState::Loading { attempt: 2 });

    // Stale failure or success from attempt 1 must not alter attempt 2.
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: "stale"
        }),
        None
    );
    assert_eq!(m.state(), &ModuleState::Loading { attempt: 2 });

    // Attempt 2 succeeds.
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 2,
            module: "v2"
        }),
        Some(ModuleEffect::NotifyStateChanged)
    );
    assert_eq!(m.ready_module(), Some(&"v2"));
}

#[test]
fn failure_blocks_auto_retry_until_url_changes() {
    let mut m: ModuleMachine<&'static str> = ModuleMachine::new();
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_MERMAID_URL.to_owned(),
        })
    );
    // LoadFailed wakes the host so open streaming fences fall back from blank holder to source.
    assert_eq!(
        m.step(ModuleEvent::LoadFailed { attempt: 1 }),
        Some(ModuleEffect::NotifyStateChanged)
    );
    assert_eq!(m.state(), &ModuleState::Failed);
    assert!(m.is_failed());
    assert!(m.ready_module().is_none());

    // Further Requests while Failed stay quiet (no infinite retry storms).
    assert_eq!(m.step(ModuleEvent::Request), None);

    // Same URL or empty/whitespace URL is ignored.
    assert_eq!(
        m.step(ModuleEvent::SetUrl(DEFAULT_WEB_MERMAID_URL.to_owned())),
        None
    );
    assert_eq!(m.step(ModuleEvent::SetUrl("   \t\n ".to_owned())), None);
    assert_eq!(m.state(), &ModuleState::Failed);

    // New URL resets Failed -> Unloaded and notifies host to refresh stale caches/fallback views.
    assert_eq!(
        m.step(ModuleEvent::SetUrl("/retry/mermaid.wasm".to_owned())),
        Some(ModuleEffect::NotifyStateChanged)
    );
    assert_eq!(m.state(), &ModuleState::Unloaded);
    assert!(!m.is_failed());
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 2,
            url: "/retry/mermaid.wasm".to_owned(),
        })
    );
}

#[test]
fn set_url_from_unloaded_and_ready_behaves_cleanly() {
    let mut m: ModuleMachine<&'static str> = ModuleMachine::new();

    // Reconfigure before first Request: stays Unloaded without spawning fetch early.
    assert_eq!(
        m.step(ModuleEvent::SetUrl("  /assets/mermaid.wasm  ".to_owned())),
        None
    );
    assert_eq!(m.state(), &ModuleState::Unloaded);
    assert_eq!(m.url(), "/assets/mermaid.wasm");

    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "/assets/mermaid.wasm".to_owned(),
        })
    );
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: "m1"
        }),
        Some(ModuleEffect::NotifyStateChanged)
    );
    assert_eq!(m.ready_module(), Some(&"m1"));

    // Setting same URL while Ready is a no-op.
    assert_eq!(
        m.step(ModuleEvent::SetUrl("/assets/mermaid.wasm".to_owned())),
        None
    );
    assert_eq!(m.ready_module(), Some(&"m1"));

    // Setting a different URL while Ready resets Ready -> Unloaded and invalidates cached scenes.
    assert_eq!(
        m.step(ModuleEvent::SetUrl("/cdn/mermaid.wasm".to_owned())),
        Some(ModuleEffect::NotifyStateChanged)
    );
    assert_eq!(m.state(), &ModuleState::Unloaded);
    assert!(m.ready_module().is_none());
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 2,
            url: "/cdn/mermaid.wasm".to_owned(),
        })
    );
}

#[test]
fn wasm_header_validation_enforces_magic_and_size_bounds() {
    assert!(is_valid_wasm_header(&WASM_MAGIC, MIN_WASM_BYTES));
    assert!(is_valid_wasm_header(&WASM_MAGIC, MAX_WASM_BYTES));
    assert!(!is_valid_wasm_header(&WASM_MAGIC, MIN_WASM_BYTES - 1));
    assert!(!is_valid_wasm_header(&WASM_MAGIC, MAX_WASM_BYTES + 1));
    assert!(!is_valid_wasm_header(b"<!DO", 4096));
    assert!(!is_valid_wasm_header(b"\0as", 4096));
    assert!(!is_valid_wasm_header(&[], 4096));
}

#[test]
fn export_bitmask_and_import_allowlist_match_guest_contract() {
    let required = [
        ("alloc", "function"),
        ("dealloc", "function"),
        ("out_ptr", "function"),
        ("render_scene", "function"),
        ("render_svg", "function"),
        ("is_supported", "function"),
        ("memory", "memory"),
    ];
    let mut mask = 0u32;
    for &(name, kind) in &required {
        let bit = required_export_bit(name, kind);
        assert_ne!(bit, 0, "required export ({name}, {kind}) must have a bit");
        assert_eq!(mask & bit, 0, "duplicate bit for ({name}, {kind})");
        mask |= bit;
    }
    assert_eq!(mask, ALL_EXPORTS_MASK);

    // Wrong kinds or unknown names yield 0.
    assert_eq!(required_export_bit("memory", "function"), 0);
    assert_eq!(required_export_bit("render_scene", "memory"), 0);
    assert_eq!(required_export_bit("unknown", "function"), 0);

    // Only env.measure_text and env.measure_lines functions are permitted imports.
    assert!(is_supported_import("env", "measure_text", "function"));
    assert!(is_supported_import("env", "measure_lines", "function"));
    assert!(!is_supported_import("env", "measure_text", "memory"));
    assert!(!is_supported_import("wbg", "measure_text", "function"));
    assert!(!is_supported_import("env", "is_id_start", "function"));
    assert!(!is_supported_import(
        "wasi_snapshot_preview1",
        "fd_write",
        "function"
    ));
}

#[test]
fn native_web_hooks_are_safe_noops() {
    set_web_mermaid_url("/custom/mermaid.wasm");
    set_web_waker(|| {});
    assert_eq!(web_ready_generation(), 0);
}
