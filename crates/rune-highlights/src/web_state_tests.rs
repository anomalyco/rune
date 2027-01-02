use crate::web_state::{
    ALL_EXPORTS_MASK, CacheInsert, DEFAULT_WEB_HIGHLIGHTS_URL, ERR_OVER_MEMORY, ERR_REJECTED,
    ERR_TRAPPED, HighlightsWorkerEffect, HighlightsWorkerEvent, HighlightsWorkerMachine,
    HighlightsWorkerState, MAX_WASM_BYTES, MAX_WORKER_CACHE_BYTES, MAX_WORKER_CACHE_ENTRIES,
    MAX_WORKER_CONSECUTIVE_FAULTS, MAX_WORKER_IN_FLIGHT, MAX_WORKER_REPLY_BYTES, MIN_WASM_BYTES,
    ModuleEffect, ModuleEvent, ModuleMachine, ModuleState, OP_HIGHLIGHT, OP_HIGHLIGHT_LINES,
    WIRE_HEADER_BYTES, WIRE_KIND_REPLY_ERR, WIRE_KIND_REPLY_OK, WIRE_KIND_REQUEST, WIRE_MAGIC,
    WIRE_VERSION, WORKER_JOB_WATCHDOG_MS, WORKER_MAX_MEMORY_BYTES, WORKER_RECYCLE_MEMORY_BYTES,
    WorkerCacheKey, WorkerResultCache, decode_highlight_reply, decode_rw01_reply,
    encode_highlight_lines_payload, encode_highlight_payload, encode_rw01_request,
    is_supported_import, is_valid_wasm_header, required_export_bit,
};
use crate::{
    HighlightSession, LEXER_DIGEST, Lang, Token, set_web_highlights_url, set_web_waker,
    web_ready_generation,
};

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
fn loaded_transitions_to_ready_and_ignores_spurious_events() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert!(matches!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch { attempt: 1, .. })
    ));

    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 42,
        }),
        Some(ModuleEffect::NotifyReady)
    );
    assert_eq!(*m.state(), ModuleState::Ready(42));
    assert_eq!(m.ready_module(), Some(&42));

    // Once ready, repeat requests, duplicate completions, failures, and empty/identical URLs are
    // no-ops.
    assert_eq!(m.step(ModuleEvent::Request), None);
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 99,
        }),
        None
    );
    assert_eq!(m.step(ModuleEvent::LoadFailed { attempt: 1 }), None);
    assert_eq!(m.step(ModuleEvent::SetUrl(String::new())), None);
    assert_eq!(
        m.step(ModuleEvent::SetUrl(DEFAULT_WEB_HIGHLIGHTS_URL.to_owned())),
        None
    );
    assert_eq!(m.ready_module(), Some(&42));
    assert_eq!(m.url(), DEFAULT_WEB_HIGHLIGHTS_URL);
}

#[test]
fn set_url_from_ready_resets_to_unloaded_and_reloads_on_next_request() {
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_HIGHLIGHTS_URL.to_owned(),
        })
    );
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 1,
            module: 42,
        }),
        Some(ModuleEffect::NotifyReady)
    );
    assert_eq!(m.ready_module(), Some(&42));

    // Configuring a different URL drops the ready module, emits ResetForNewUrl so idle instances
    // and the off-thread Worker tear down cleanly, and returns to Unloaded lazily.
    assert_eq!(
        m.step(ModuleEvent::SetUrl(" /v2/highlights.wasm ".to_owned())),
        Some(ModuleEffect::ResetForNewUrl)
    );
    assert_eq!(*m.state(), ModuleState::Unloaded);
    assert_eq!(m.url(), "/v2/highlights.wasm");
    assert_eq!(m.ready_module(), None);

    // Next request fetches from the new URL with a new attempt id and notifies on completion.
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 2,
            url: "/v2/highlights.wasm".to_owned(),
        })
    );
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 2,
            module: 84,
        }),
        Some(ModuleEffect::NotifyReady)
    );
    assert_eq!(m.ready_module(), Some(&84));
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
            module: 11,
        }),
        None
    );
    assert_eq!(*m.state(), ModuleState::Loading { attempt: 2 });
    assert_eq!(m.ready_module(), None);

    // Matching attempt 2 completion promotes to Ready.
    assert_eq!(
        m.step(ModuleEvent::Loaded {
            attempt: 2,
            module: 22,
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
            module: 77,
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
            module: 5,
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
fn module_export_and_import_validation_matches_vendored_abi() {
    let full_exports = [
        ("memory", "memory"),
        ("liveStage", "function"),
        ("liveInitDoc", "function"),
        ("liveApplyEdits", "function"),
        ("liveRun", "function"),
        ("liveLineCount", "function"),
        ("liveLineLen", "function"),
        ("liveLineByteLen", "function"),
        ("liveLineTextPtr", "function"),
        ("liveLineFlags", "function"),
        ("liveLineTokPtr", "function"),
        ("liveLineTokCount", "function"),
        ("liveChangesPtr", "function"),
        ("liveStats", "function"),
        ("highlight", "function"),
        ("highlightStream", "function"),
        ("inputPtr", "global"),
        ("fuel", "global"),
    ];
    let full_mask = full_exports.iter().fold(0u32, |acc, &(name, kind)| {
        acc | required_export_bit(name, kind)
    });
    assert_eq!(full_mask, ALL_EXPORTS_MASK);

    // Dropping any single required export or changing its kind fails validation.
    for omit in 0..full_exports.len() {
        let partial = full_exports
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != omit)
            .fold(0u32, |acc, (_, &(name, kind))| {
                acc | required_export_bit(name, kind)
            });
        assert_ne!(
            partial, ALL_EXPORTS_MASK,
            "missing {:?} must fail",
            full_exports[omit]
        );
    }
    assert_eq!(required_export_bit("memory", "function"), 0);
    assert_eq!(required_export_bit("highlight", "global"), 0);
    assert_eq!(required_export_bit("unrelated", "function"), 0);

    // Only the five `env` helper imports of `@pierre/highlights` 0.7.0 are supported.
    assert!(is_supported_import("env", "is_id_start", "function"));
    assert!(is_supported_import("env", "is_id_continue", "function"));
    assert!(is_supported_import("env", "fence_language", "function"));
    assert!(is_supported_import("env", "fence_lex", "function"));
    assert!(is_supported_import("env", "lex_line", "function"));
    assert!(!is_supported_import("env", "is_id_start", "memory"));
    assert!(!is_supported_import(
        "wasi_snapshot_preview1",
        "fd_write",
        "function"
    ));
    assert!(!is_supported_import("env", "unknown", "function"));
}

#[test]
fn fallback_auto_stamp_differs_from_live_and_explicit_auto_sessions() {
    let rust = Lang::from_name("rust").unwrap();
    let fallback = HighlightSession::with_fallback_auto_for_test(rust, "fn main() {}");
    let explicit_auto = HighlightSession::new(Lang::AUTO, "fn main() {}");
    let blood = HighlightSession::new(Lang::BLOOD, "fn main() {}");
    let plain = HighlightSession::new(Lang::PLAIN, "fn main() {}");

    assert_ne!(fallback.stamp().lexer_digest, LEXER_DIGEST);
    assert_eq!(fallback.stamp().lang, rust);
    assert_eq!(explicit_auto.stamp().lexer_digest, LEXER_DIGEST);
    assert_eq!(blood.stamp().lexer_digest, LEXER_DIGEST);
    assert_eq!(plain.stamp().lexer_digest, LEXER_DIGEST);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let live = HighlightSession::new(rust, "fn main() {}");
        assert_eq!(live.stamp().lexer_digest, LEXER_DIGEST);
        assert_ne!(fallback.stamp(), live.stamp());
    }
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

#[test]
fn worker_machine_lifecycle_pagehide_bfcache_watchdog_and_csp_fallback() {
    assert_eq!(WORKER_RECYCLE_MEMORY_BYTES, 2 * 1024 * 1024);
    assert_eq!(WORKER_MAX_MEMORY_BYTES, 8 * 1024 * 1024);
    assert_eq!(WORKER_JOB_WATCHDOG_MS, 250);

    let mut m = HighlightsWorkerMachine::default();
    assert_eq!(m.state(), HighlightsWorkerState::Idle);
    assert!(!m.is_ready() && !m.is_fallback() && !m.is_disposed());

    // Start spawns worker 1; duplicate Start is ignored while starting.
    assert_eq!(
        m.step(HighlightsWorkerEvent::Start { supports_worker: true }),
        Some(HighlightsWorkerEffect::SpawnWorker { worker_id: 1 })
    );
    assert_eq!(m.state(), HighlightsWorkerState::Starting { worker_id: 1 });
    assert_eq!(m.step(HighlightsWorkerEvent::Start { supports_worker: true }), None);

    // Stale worker_id events are ignored.
    assert_eq!(m.step(HighlightsWorkerEvent::Ready { worker_id: 99 }), None);
    assert_eq!(m.step(HighlightsWorkerEvent::InitFailed { worker_id: 99 }), None);

    // Matching Ready flushes queued requests.
    assert_eq!(
        m.step(HighlightsWorkerEvent::Ready { worker_id: 1 }),
        Some(HighlightsWorkerEffect::FlushQueued { worker_id: 1 })
    );
    assert_eq!(m.state(), HighlightsWorkerState::Ready { worker_id: 1 });
    assert!(m.is_ready());

    // Browser pagehide terminates synchronously and returns to Idle; non-persisted pageshow is a
    // no-op while BFCache persisted pageshow emits WakeAfterPageShow for lazy respawn.
    assert_eq!(
        m.step(HighlightsWorkerEvent::PageHide),
        Some(HighlightsWorkerEffect::TerminateForPageHide { worker_id: 1 })
    );
    assert_eq!(m.state(), HighlightsWorkerState::Idle);
    assert_eq!(m.step(HighlightsWorkerEvent::PageHide), None);
    assert_eq!(m.step(HighlightsWorkerEvent::PageShow { persisted: false }), None);
    assert_eq!(
        m.step(HighlightsWorkerEvent::PageShow { persisted: true }),
        Some(HighlightsWorkerEffect::WakeAfterPageShow)
    );
    assert_eq!(m.state(), HighlightsWorkerState::Idle);

    // Lazy respawn on next request assigns worker_id 2.
    assert_eq!(
        m.step(HighlightsWorkerEvent::Start { supports_worker: true }),
        Some(HighlightsWorkerEffect::SpawnWorker { worker_id: 2 })
    );
    assert_eq!(
        m.step(HighlightsWorkerEvent::Ready { worker_id: 2 }),
        Some(HighlightsWorkerEffect::FlushQueued { worker_id: 2 })
    );

    // Watchdog timeout terminates worker 2 and returns to Idle for lazy restart; a subsequent
    // JobCompleted resets the consecutive fault counter.
    assert_eq!(
        m.step(HighlightsWorkerEvent::TimedOut { worker_id: 2 }),
        Some(HighlightsWorkerEffect::TerminateForRestart { worker_id: 2 })
    );
    assert_eq!(m.state(), HighlightsWorkerState::Idle);
    assert_eq!(
        m.step(HighlightsWorkerEvent::Start { supports_worker: true }),
        Some(HighlightsWorkerEffect::SpawnWorker { worker_id: 3 })
    );
    assert_eq!(
        m.step(HighlightsWorkerEvent::Ready { worker_id: 3 }),
        Some(HighlightsWorkerEffect::FlushQueued { worker_id: 3 })
    );
    assert_eq!(m.step(HighlightsWorkerEvent::JobCompleted { worker_id: 3 }), None);

    // MAX_WORKER_CONSECUTIVE_FAULTS consecutive timeouts/faults escalate cleanly to Fallback.
    for i in 0..MAX_WORKER_CONSECUTIVE_FAULTS {
        let wid = 3 + u64::from(i);
        if i > 0 {
            assert_eq!(
                m.step(HighlightsWorkerEvent::Start { supports_worker: true }),
                Some(HighlightsWorkerEffect::SpawnWorker { worker_id: wid })
            );
            assert_eq!(
                m.step(HighlightsWorkerEvent::Ready { worker_id: wid }),
                Some(HighlightsWorkerEffect::FlushQueued { worker_id: wid })
            );
        }
        let expected = if i + 1 == MAX_WORKER_CONSECUTIVE_FAULTS {
            HighlightsWorkerEffect::TerminateAndFallback { worker_id: wid }
        } else {
            HighlightsWorkerEffect::TerminateForRestart { worker_id: wid }
        };
        assert_eq!(m.step(HighlightsWorkerEvent::Faulted { worker_id: wid }), Some(expected));
    }
    assert!(m.is_fallback());
    assert_eq!(m.step(HighlightsWorkerEvent::Start { supports_worker: true }), None);

    // Reset clears Fallback back to Idle; Dispose blocks further starts until Reset.
    assert_eq!(m.step(HighlightsWorkerEvent::Reset), Some(HighlightsWorkerEffect::RejectPending));
    assert_eq!(m.state(), HighlightsWorkerState::Idle);

    // Unsupported Worker/Blob (or CSP InitFailed) enters Fallback immediately.
    let mut no_worker = HighlightsWorkerMachine::default();
    assert_eq!(no_worker.step(HighlightsWorkerEvent::Start { supports_worker: false }), None);
    assert!(no_worker.is_fallback());

    let mut csp_blocked = HighlightsWorkerMachine::default();
    assert_eq!(
        csp_blocked.step(HighlightsWorkerEvent::Start { supports_worker: true }),
        Some(HighlightsWorkerEffect::SpawnWorker { worker_id: 1 })
    );
    assert_eq!(
        csp_blocked.step(HighlightsWorkerEvent::InitFailed { worker_id: 1 }),
        Some(HighlightsWorkerEffect::TerminateAndFallback { worker_id: 1 })
    );
    assert!(csp_blocked.is_fallback());

    // Dispose terminates live worker and ignores subsequent starts until Reset.
    assert_eq!(
        m.step(HighlightsWorkerEvent::Start { supports_worker: true }),
        Some(HighlightsWorkerEffect::SpawnWorker { worker_id: 6 })
    );
    assert_eq!(
        m.step(HighlightsWorkerEvent::Dispose),
        Some(HighlightsWorkerEffect::TerminateAndDispose { worker_id: 6 })
    );
    assert!(m.is_disposed());
    assert_eq!(m.step(HighlightsWorkerEvent::Start { supports_worker: true }), None);
    assert_eq!(m.step(HighlightsWorkerEvent::Reset), Some(HighlightsWorkerEffect::RejectPending));
    assert_eq!(m.state(), HighlightsWorkerState::Idle);
}

#[test]
fn rw01_framing_and_highlight_payload_codecs_validate_boundaries() {
    assert_eq!(encode_rw01_request(0, b"x"), None);
    let payload = encode_highlight_payload(62, "fn main() {}").unwrap();
    assert_eq!(payload[0], OP_HIGHLIGHT);
    assert_eq!(payload[1], 62);
    assert_eq!(&payload[2..4], &[0, 0]);
    assert_eq!(u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]), 12);
    assert_eq!(&payload[8..], b"fn main() {}");

    // Plain (0), out-of-range, Blood (254), and Auto (255) are rejected from Worker payloads.
    for bad in [0, crate::langs::NAME_COUNT as u8, Lang::BLOOD.0, u8::MAX] {
        assert_eq!(encode_highlight_payload(bad, "x"), None, "lang_id={bad}");
        assert_eq!(encode_highlight_lines_payload(bad, "x"), None, "lang_id={bad}");
    }
    let lines_payload = encode_highlight_lines_payload(62, "let x = 1;\n").unwrap();
    assert_eq!(lines_payload[0], OP_HIGHLIGHT_LINES);

    // Encode RW01 request and verify exact 16-byte little-endian header.
    let req = encode_rw01_request(7, &payload).unwrap();
    assert_eq!(req.len(), WIRE_HEADER_BYTES + payload.len());
    assert_eq!(&req[0..4], &WIRE_MAGIC);
    assert_eq!(req[4], WIRE_VERSION);
    assert_eq!(req[5], WIRE_KIND_REQUEST);
    assert_eq!(&req[6..8], &[0, 0]);
    assert_eq!(u32::from_le_bytes([req[8], req[9], req[10], req[11]]), 7);
    assert_eq!(
        u32::from_le_bytes([req[12], req[13], req[14], req[15]]) as usize,
        payload.len()
    );

    // Decode valid OK and ERR replies.
    let mut ok_frame = Vec::new();
    ok_frame.extend_from_slice(&WIRE_MAGIC);
    ok_frame.push(WIRE_VERSION);
    ok_frame.push(WIRE_KIND_REPLY_OK);
    ok_frame.extend_from_slice(&0u16.to_le_bytes());
    ok_frame.extend_from_slice(&42u32.to_le_bytes());
    ok_frame.extend_from_slice(&8u32.to_le_bytes());
    ok_frame.extend_from_slice(&2u32.to_le_bytes());
    ok_frame.extend_from_slice(&14u32.to_le_bytes());
    let (kind, id, body) = decode_rw01_reply(&ok_frame, MAX_WORKER_REPLY_BYTES).unwrap();
    assert_eq!((kind, id), (WIRE_KIND_REPLY_OK, 42));
    assert_eq!(decode_highlight_reply(body).unwrap().len(), 8);

    // Malformed reply frames fail strictly.
    assert_eq!(decode_rw01_reply(&ok_frame[..15], MAX_WORKER_REPLY_BYTES), None);
    let mut bad = ok_frame.clone();
    bad[0] = b'X';
    assert_eq!(decode_rw01_reply(&bad, MAX_WORKER_REPLY_BYTES), None);
    let mut bad_ver = ok_frame.clone();
    bad_ver[4] = 2;
    assert_eq!(decode_rw01_reply(&bad_ver, MAX_WORKER_REPLY_BYTES), None);
    let mut bad_kind = ok_frame.clone();
    bad_kind[5] = WIRE_KIND_REQUEST;
    assert_eq!(decode_rw01_reply(&bad_kind, MAX_WORKER_REPLY_BYTES), None);
    let mut bad_res = ok_frame.clone();
    bad_res[6] = 1;
    assert_eq!(decode_rw01_reply(&bad_res, MAX_WORKER_REPLY_BYTES), None);
    let mut zero_id = ok_frame.clone();
    zero_id[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(decode_rw01_reply(&zero_id, MAX_WORKER_REPLY_BYTES), None);
    assert_eq!(decode_rw01_reply(&ok_frame, 4), None);

    // Non-8-byte-aligned highlight record payloads are rejected.
    assert_eq!(decode_highlight_reply(&[0u8; 7]), None);
    assert_eq!(decode_highlight_reply(&[]), Some(&[][..]));

    // ERR replies preserve error code byte.
    for code in [ERR_REJECTED, ERR_TRAPPED, ERR_OVER_MEMORY] {
        let mut err_frame = Vec::new();
        err_frame.extend_from_slice(&WIRE_MAGIC);
        err_frame.push(WIRE_VERSION);
        err_frame.push(WIRE_KIND_REPLY_ERR);
        err_frame.extend_from_slice(&0u16.to_le_bytes());
        err_frame.extend_from_slice(&9u32.to_le_bytes());
        err_frame.extend_from_slice(&1u32.to_le_bytes());
        err_frame.push(code);
        let (ek, eid, eb) = decode_rw01_reply(&err_frame, MAX_WORKER_REPLY_BYTES).unwrap();
        assert_eq!((ek, eid, eb), (WIRE_KIND_REPLY_ERR, 9, &[code][..]));
    }
}

#[test]
fn worker_result_cache_enforces_bounds_in_flight_dedup_oversized_fallback_and_epoch_invalidation() {
    let mut cache = WorkerResultCache::default();
    let epoch0 = cache.epoch();
    let src = "fn main() {}";
    let key = WorkerCacheKey::new(62, src);
    let kw = Token::from_name("keyword").unwrap();
    let runs = vec![(0..2, kw)];

    assert!(cache.mark_in_flight(key));
    assert!(cache.is_in_flight(key));
    assert!(!cache.mark_in_flight(key));

    // Stale epoch insert is rejected without clearing current state.
    assert_eq!(
        cache.insert(epoch0 + 1, key, src.into(), runs.clone()),
        CacheInsert::StaleEpoch
    );
    assert!(cache.get(key, src).is_none());

    // Matching epoch shrinks excess Vec capacity, charges retained capacity, and stores result.
    let mut slack_runs = Vec::with_capacity(128);
    slack_runs.push((0..2, kw));
    assert_eq!(
        cache.insert(epoch0, key, src.into(), slack_runs),
        CacheInsert::Stored
    );
    assert!(!cache.is_in_flight(key));
    assert_eq!(cache.get(key, src), Some(runs.as_slice()));
    assert_eq!(
        cache.total_bytes(),
        src.len() + size_of::<(std::ops::Range<usize>, Token)>()
    );
    // Source text verification rejects hash collisions.
    assert_eq!(cache.get(key, "fn other() {}"), None);

    // Oversized (> MAX_WORKER_CACHE_BYTES) successful result marks the key in `failed` for
    // synchronous fallback instead of dropping in-flight state into an infinite retry loop.
    let huge_src = "let big = 1;";
    let huge_key = WorkerCacheKey::new(62, huge_src);
    let huge_count = (MAX_WORKER_CACHE_BYTES / size_of::<(std::ops::Range<usize>, Token)>()) + 1;
    let huge_runs = vec![(0..1, kw); huge_count];
    assert!(cache.mark_in_flight(huge_key));
    assert_eq!(
        cache.insert(epoch0, huge_key, huge_src.into(), huge_runs),
        CacheInsert::TooLargeMarkedFallback
    );
    assert!(!cache.is_in_flight(huge_key));
    assert!(cache.is_failed(huge_key));

    // In-flight cap stops unbounded queueing.
    for i in 0..MAX_WORKER_IN_FLIGHT {
        let s = format!("let v_{i} = {i};");
        assert!(cache.mark_in_flight(WorkerCacheKey::new(62, &s)));
    }
    assert!(!cache.mark_in_flight(WorkerCacheKey::new(62, "overflow")));
    cache.clear_in_flight();

    // Evicts oldest entries beyond MAX_WORKER_CACHE_ENTRIES.
    for i in 0..(MAX_WORKER_CACHE_ENTRIES + 8) {
        let s = format!("let x_{i} = {i};");
        let k = WorkerCacheKey::new(62, &s);
        assert_eq!(
            cache.insert(epoch0, k, s.into_boxed_str(), runs.clone()),
            CacheInsert::Stored
        );
    }
    assert!(cache.len() <= MAX_WORKER_CACHE_ENTRIES);
    assert!(cache.total_bytes() <= MAX_WORKER_CACHE_BYTES);

    // Failed keys are remembered until epoch invalidation.
    let bad_key = WorkerCacheKey::new(62, "timeout_doc");
    cache.mark_failed(epoch0, bad_key);
    assert!(cache.is_failed(bad_key));

    cache.invalidate();
    assert_ne!(cache.epoch(), epoch0);
    assert_eq!(cache.len(), 0);
    assert_eq!(cache.total_bytes(), 0);
    assert!(!cache.is_failed(bad_key));
    assert!(!cache.is_failed(huge_key));
}

#[test]
fn stamped_url_applies_only_while_unloaded_and_explicit_set_url_always_wins() {
    // Stamped default applies before Request when no custom URL was set.
    let mut m: ModuleMachine<u32> = ModuleMachine::new();
    assert!(m.can_apply_stamped_url());
    assert!(!m.apply_stamped_url(None));
    assert!(!m.apply_stamped_url(Some("   ")));
    assert!(m.apply_stamped_url(Some("  highlights.a1b2c3d4.wasm  ")));
    assert_eq!(m.url(), "highlights.a1b2c3d4.wasm");
    assert_eq!(
        m.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "highlights.a1b2c3d4.wasm".to_owned(),
        })
    );
    // Once Loading (or Ready/Failed), apply_stamped_url is a no-op.
    assert!(!m.can_apply_stamped_url());
    assert!(!m.apply_stamped_url(Some("highlights.other.wasm")));
    assert_eq!(m.url(), "highlights.a1b2c3d4.wasm");

    // Explicit SetUrl wins even when setting the original default URL before Request.
    let mut custom: ModuleMachine<u32> = ModuleMachine::new();
    assert_eq!(
        custom.step(ModuleEvent::SetUrl(DEFAULT_WEB_HIGHLIGHTS_URL.to_owned())),
        None
    );
    assert!(!custom.can_apply_stamped_url());
    assert!(!custom.apply_stamped_url(Some("highlights.deadbeef.wasm")));
    assert_eq!(custom.url(), DEFAULT_WEB_HIGHLIGHTS_URL);
    assert_eq!(
        custom.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: DEFAULT_WEB_HIGHLIGHTS_URL.to_owned(),
        })
    );

    // Explicit SetUrl after a stamped URL overrides and supersedes the fetch.
    let mut overridden: ModuleMachine<u32> = ModuleMachine::new();
    assert!(overridden.apply_stamped_url(Some("highlights.deadbeef.wasm")));
    assert_eq!(
        overridden.step(ModuleEvent::SetUrl("/cdn/highlights.wasm".to_owned())),
        None
    );
    assert!(!overridden.can_apply_stamped_url());
    assert!(!overridden.apply_stamped_url(Some("highlights.second.wasm")));
    assert_eq!(
        overridden.step(ModuleEvent::Request),
        Some(ModuleEffect::StartFetch {
            attempt: 1,
            url: "/cdn/highlights.wasm".to_owned(),
        })
    );
}