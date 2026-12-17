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

use super::{
    CompleteOutcome, INIT_DEADLINE_MS, JobKey, LatestCoalescer, MAX_COALESCER_SLOTS,
    MAX_INPUT_BYTES, MAX_OUTPUT_BYTES, MermaidWorkerEffect, MermaidWorkerEvent,
    MermaidWorkerMachine, MermaidWorkerState, ModuleAbi, REQUEST_DEADLINE_MS, SlotState,
    SubmitOutcome, WORKER_EXPORT_BIT, WORKER_EXPORTS_MASK, classify_module_abi,
    web_module_generation,
};
use crate::FenceId;

#[test]
fn module_abi_classification_supports_zero_import_worker_and_legacy_fallback() {
    assert_eq!(
        required_export_bit("handle_request", "function"),
        WORKER_EXPORT_BIT
    );
    assert_eq!(required_export_bit("handle_request", "memory"), 0);

    // Zero-import guest exports WORKER_EXPORTS_MASK (without legacy render_scene/render_svg) so
    // older hosts cannot silently invoke direct rendering without measurement imports.
    assert_eq!(
        classify_module_abi(WORKER_EXPORTS_MASK, 0, true),
        Some(ModuleAbi::ZeroImportWorker)
    );
    assert_eq!(
        classify_module_abi(ALL_EXPORTS_MASK | WORKER_EXPORT_BIT, 0, true),
        Some(ModuleAbi::ZeroImportWorker)
    );
    // Zero-import module missing handle_request -> rejected.
    assert_eq!(classify_module_abi(ALL_EXPORTS_MASK, 0, true), None);

    // Legacy mermaid.wasm declaring env.measure_text / env.measure_lines -> LegacyImports.
    assert_eq!(
        classify_module_abi(ALL_EXPORTS_MASK, 2, true),
        Some(ModuleAbi::LegacyImports)
    );
    // Legacy imports missing render_scene/render_svg -> rejected.
    assert_eq!(classify_module_abi(WORKER_EXPORTS_MASK, 2, true), None);

    // Unexpected import or missing memory export -> rejected.
    assert_eq!(classify_module_abi(ALL_EXPORTS_MASK, 1, false), None);
    assert_eq!(
        classify_module_abi(WORKER_EXPORTS_MASK & !(1 << 6), 0, true),
        None
    );
    // Budget constants match design limits.
    assert_eq!(MAX_WASM_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_INPUT_BYTES, 256 * 1024);
    assert_eq!(MAX_OUTPUT_BYTES, 2 * 1024 * 1024);
    assert_eq!(REQUEST_DEADLINE_MS, 500);
    assert_eq!(INIT_DEADLINE_MS, 5_000);
    assert_eq!(web_module_generation(), 0);
}

#[test]
fn worker_machine_lifecycle_fault_recovery_and_bfcache_pagehide_pageshow() {
    let mut m = MermaidWorkerMachine::default();
    assert_eq!(m.state(), MermaidWorkerState::Idle);
    assert!(!m.is_worker_active());

    // Start with Worker + zero-import module -> Starting -> Ready -> FlushQueued.
    assert_eq!(
        m.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        Some(MermaidWorkerEffect::SpawnWorker { worker_id: 1 })
    );
    assert_eq!(m.state(), MermaidWorkerState::Starting { worker_id: 1 });
    assert!(m.is_worker_active());

    // Duplicate Start and stale Ready/InitFailed/Faulted are ignored.
    assert_eq!(
        m.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        None
    );
    assert_eq!(
        m.step(MermaidWorkerEvent::Ready {
            worker_id: 99,
            instance_gen: 7,
        }),
        None
    );
    assert_eq!(
        m.step(MermaidWorkerEvent::InitFailed { worker_id: 99 }),
        None
    );
    assert_eq!(m.step(MermaidWorkerEvent::Faulted { worker_id: 99 }), None);

    assert_eq!(
        m.step(MermaidWorkerEvent::Ready {
            worker_id: 1,
            instance_gen: 10,
        }),
        Some(MermaidWorkerEffect::FlushQueued {
            worker_id: 1,
            instance_gen: 10,
        })
    );
    assert_eq!(m.ready_gen(), Some(10));

    // Deadline timeout or trap while Ready terminates Worker and returns to Idle for lazy respawn.
    assert_eq!(
        m.step(MermaidWorkerEvent::Faulted { worker_id: 1 }),
        Some(MermaidWorkerEffect::TerminateAndFault {
            worker_id: 1,
            instance_gen: 10,
        })
    );
    assert_eq!(m.state(), MermaidWorkerState::Idle);
    assert_eq!(m.ready_gen(), None);

    // Respawn -> worker_id increments monotonically.
    assert_eq!(
        m.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        Some(MermaidWorkerEffect::SpawnWorker { worker_id: 2 })
    );
    assert_eq!(
        m.step(MermaidWorkerEvent::Ready {
            worker_id: 2,
            instance_gen: 11,
        }),
        Some(MermaidWorkerEffect::FlushQueued {
            worker_id: 2,
            instance_gen: 11,
        })
    );

    // Synchronous pagehide terminates Worker and enters Suspended; Start while hidden is ignored.
    assert_eq!(
        m.step(MermaidWorkerEvent::PageHide),
        Some(MermaidWorkerEffect::TerminateForPageHide { worker_id: 2 })
    );
    assert_eq!(m.state(), MermaidWorkerState::Suspended);
    assert!(m.is_suspended());
    assert_eq!(
        m.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        None
    );

    // BFCache pageshow transitions Suspended -> Idle (lazy respawn on next Start).
    assert_eq!(
        m.step(MermaidWorkerEvent::PageShow),
        Some(MermaidWorkerEffect::NotifyPageShow)
    );
    assert_eq!(m.state(), MermaidWorkerState::Idle);
    assert_eq!(m.step(MermaidWorkerEvent::PageShow), None);
    assert_eq!(
        m.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        Some(MermaidWorkerEffect::SpawnWorker { worker_id: 3 })
    );

    // Dispose blocks Start until Reset.
    assert_eq!(
        m.step(MermaidWorkerEvent::Dispose),
        Some(MermaidWorkerEffect::TerminateAndDispose { worker_id: 3 })
    );
    assert!(m.is_disposed());
    assert_eq!(
        m.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        None
    );
    assert_eq!(
        m.step(MermaidWorkerEvent::Reset),
        Some(MermaidWorkerEffect::ClearPending)
    );
    assert_eq!(m.state(), MermaidWorkerState::Idle);
}

#[test]
fn worker_machine_enters_fallback_when_csp_blocks_worker_or_module_is_legacy() {
    // Missing Worker/Blob support -> immediate Fallback without spawning.
    let mut no_worker = MermaidWorkerMachine::default();
    assert_eq!(
        no_worker.step(MermaidWorkerEvent::Start {
            supports_worker: false,
            zero_import: true,
        }),
        None
    );
    assert!(no_worker.is_fallback());

    // Legacy env.measure_* module -> immediate Fallback without spawning.
    let mut legacy = MermaidWorkerMachine::default();
    assert_eq!(
        legacy.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: false,
        }),
        None
    );
    assert!(legacy.is_fallback());

    // CSP blocks Blob Worker during startup -> InitFailed transitions Starting -> Fallback.
    let mut csp = MermaidWorkerMachine::default();
    assert_eq!(
        csp.step(MermaidWorkerEvent::Start {
            supports_worker: true,
            zero_import: true,
        }),
        Some(MermaidWorkerEffect::SpawnWorker { worker_id: 1 })
    );
    assert_eq!(
        csp.step(MermaidWorkerEvent::InitFailed { worker_id: 1 }),
        Some(MermaidWorkerEffect::TerminateAndFallback { worker_id: 1 })
    );
    assert!(csp.is_fallback());
    assert_eq!(csp.step(MermaidWorkerEvent::PageHide), None);
    assert_eq!(
        csp.step(MermaidWorkerEvent::Reset),
        Some(MermaidWorkerEffect::ClearPending)
    );
    assert_eq!(csp.state(), MermaidWorkerState::Idle);
}

#[test]
fn latest_coalescer_enforces_one_in_flight_plus_one_latest_slot_per_key() {
    let mut c: LatestCoalescer<&'static str> = LatestCoalescer::default();
    let fence = JobKey::Fence(FenceId {
        document: 7,
        index: 1,
        offset: 42,
    });

    // First submit dispatches immediately.
    let req1 = match c.submit(fence, 100, "line1") {
        SubmitOutcome::DispatchNow { req_id } => req_id,
        other => panic!("expected DispatchNow, got {other:?}"),
    };
    assert_eq!(c.len(), 1);
    assert_eq!(c.submit(fence, 100, "line1"), SubmitOutcome::AlreadyPending);

    // Rapid streaming updates overwrite only the single latest slot (lines 2..4 coalesced away).
    assert_eq!(
        c.submit(fence, 200, "line2"),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(c.submit(fence, 200, "line2"), SubmitOutcome::AlreadyPending);
    assert_eq!(
        c.submit(fence, 300, "line3"),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(
        c.submit(fence, 400, "line4"),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(
        c.submit(fence, 500, "line5"),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(c.len(), 1);
    assert_eq!(
        c.slot(fence),
        Some(&SlotState::InFlightWithLatest {
            req_id: req1,
            content_hash: 100,
            payload: "line1",
            next_hash: 500,
            next_payload: "line5",
        })
    );

    // Advancing req_id for REPLY_NEED_MEASURES -> OP_SUPPLY_AND_RENDER invalidates old req_id.
    let req1_r2 = c.advance_req_id(req1).expect("advance active req_id");
    assert_ne!(req1_r2, req1);
    assert!(c.in_flight(req1).is_none());
    assert_eq!(c.in_flight(req1_r2), Some((fence, &"line1")));

    // Completing round 2 finishes line1 and promotes line5 immediately.
    let done1 = c.complete(req1_r2).expect("complete line1");
    let req2 = done1.next_dispatch.expect("promote latest line5");
    assert_eq!(
        done1,
        CompleteOutcome {
            key: fence,
            finished: "line1",
            next_dispatch: Some(req2),
        }
    );
    assert_eq!(c.in_flight(req2), Some((fence, &"line5")));

    // Reverting latest back to currently in-flight hash drops superseded next slot.
    assert_eq!(
        c.submit(fence, 600, "line6"),
        SubmitOutcome::CoalescedLatest
    );
    assert_eq!(c.submit(fence, 500, "line5"), SubmitOutcome::AlreadyPending);
    assert_eq!(
        c.slot(fence),
        Some(&SlotState::InFlight {
            req_id: req2,
            content_hash: 500,
            payload: "line5",
        })
    );

    // Completing line5 clears the slot completely.
    let done2 = c.complete(req2).expect("complete line5");
    assert_eq!(done2.next_dispatch, None);
    assert!(c.is_empty());

    // Forget cancels in-flight key; drain_in_flight_only drops unstarted latest replacements.
    let s1 = JobKey::Scene(11);
    let s2 = JobKey::Scene(22);
    let r_s1 = match c.submit(s1, 1, "a") {
        SubmitOutcome::DispatchNow { req_id } => req_id,
        _ => panic!("dispatch s1"),
    };
    assert!(matches!(
        c.submit(s2, 2, "b"),
        SubmitOutcome::DispatchNow { .. }
    ));
    assert_eq!(c.submit(s2, 3, "b_newer"), SubmitOutcome::CoalescedLatest);
    assert_eq!(c.forget(s1), Some(r_s1));
    assert!(c.complete(r_s1).is_none());

    let s3 = JobKey::Scene(33);
    let r_s3 = match c.submit(s3, 4, "c") {
        SubmitOutcome::DispatchNow { req_id } => req_id,
        _ => panic!("dispatch s3"),
    };
    // Isolating faulting s3 removes only s3 and leaves sibling s2 intact for retry/drain.
    assert_eq!(c.take_by_req_id(r_s3), Some((s3, "c")));
    assert_eq!(c.len(), 1);
    let drained = c.drain_in_flight_only();
    assert_eq!(drained, vec![(s2, "b")]);
    assert!(c.is_empty());

    // Capacity cap MAX_COALESCER_SLOTS rejects slot MAX_COALESCER_SLOTS + 1 cleanly.
    for i in 0..MAX_COALESCER_SLOTS {
        assert!(matches!(
            c.submit(JobKey::Scene(i as u64), i as u64, "x"),
            SubmitOutcome::DispatchNow { .. }
        ));
    }
    assert_eq!(
        c.submit(JobKey::Scene(9999), 9999, "overflow"),
        SubmitOutcome::RejectedFull
    );
}

#[test]
fn stamped_url_applies_only_while_unloaded_and_explicit_set_url_always_wins() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert!(m.can_apply_stamped_url());
    assert!(!m.apply_stamped_url(None));
    assert!(!m.apply_stamped_url(Some("   ")));
    assert!(m.apply_stamped_url(Some("  mermaid.a1b2c3d4.wasm  ")));
    assert_eq!(m.url(), "mermaid.a1b2c3d4.wasm");
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "mermaid.a1b2c3d4.wasm".to_owned(),
        })
    );
    assert!(!m.can_apply_stamped_url());
    assert!(!m.apply_stamped_url(Some("mermaid.other.wasm")));
    assert_eq!(m.url(), "mermaid.a1b2c3d4.wasm");

    // Explicit SetUrl wins even when setting the default URL before Request.
    let mut custom: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        custom.step(ModuleEvent::SetUrl(DEFAULT_WEB_MERMAID_URL.to_owned())),
        None
    );
    assert!(!custom.can_apply_stamped_url());
    assert!(!custom.apply_stamped_url(Some("mermaid.deadbeef.wasm")));
    assert_eq!(custom.url(), DEFAULT_WEB_MERMAID_URL);
    assert_eq!(
        custom.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_MERMAID_URL.to_owned(),
        })
    );

    // Explicit SetUrl after a stamped URL overrides cleanly.
    let mut overridden: ModuleMachine<u32> = ModuleMachine::new();
    assert!(overridden.apply_stamped_url(Some("mermaid.deadbeef.wasm")));
    assert_eq!(
        overridden.step(ModuleEvent::SetUrl("/cdn/mermaid.wasm".to_owned())),
        None
    );
    assert!(!overridden.can_apply_stamped_url());
    assert!(!overridden.apply_stamped_url(Some("mermaid.second.wasm")));
    assert_eq!(
        overridden.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "/cdn/mermaid.wasm".to_owned(),
        })
    );
}
