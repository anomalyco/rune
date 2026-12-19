use super::*;
use crate::machine::Attempt;

fn collect_fx<J: Clone>(
    machine: &mut WorkerMachine<J>,
    event: WorkerEvent<J>,
) -> Vec<WorkerEffect<J>> {
    machine.step(event).into_iter().collect()
}

#[test]
fn wire_request_and_reply_round_trip_and_header_layout() {
    let req = encode_request_frame(7, b"hello", 16).unwrap();
    assert_eq!(req.len(), WIRE_HEADER_BYTES + 5);
    assert_eq!(&req[0..4], b"RW01");
    assert_eq!(req[4], WIRE_VERSION);
    assert_eq!(req[5], WireKind::Request as u8);
    assert_eq!(&req[6..8], &[0, 0]);
    assert_eq!(u32::from_le_bytes([req[8], req[9], req[10], req[11]]), 7);
    assert_eq!(u32::from_le_bytes([req[12], req[13], req[14], req[15]]), 5);
    assert_eq!(&req[16..], b"hello");

    let decoded_req = decode_request_frame(&req, 16).unwrap();
    assert_eq!(
        decoded_req,
        WireFrame { kind: WireKind::Request, request_id: 7, payload: b"hello".to_vec() }
    );
    // Request frame must be rejected by reply decoder.
    assert_eq!(
        decode_reply_frame(&req, 16),
        Err(WireError::InvalidKind(WireKind::Request as u8))
    );

    let ok_reply = encode_reply_frame(42, true, b"world!", 16).unwrap();
    let decoded_ok = decode_reply_frame(&ok_reply, 16).unwrap();
    assert_eq!(
        decoded_ok,
        WireFrame { kind: WireKind::ReplyOk, request_id: 42, payload: b"world!".to_vec() }
    );
    assert_eq!(
        decode_request_frame(&ok_reply, 16),
        Err(WireError::InvalidKind(WireKind::ReplyOk as u8))
    );

    let err_reply = encode_reply_frame(43, false, b"", 16).unwrap();
    let decoded_err = decode_reply_frame(&err_reply, 16).unwrap();
    assert_eq!(
        decoded_err,
        WireFrame { kind: WireKind::ReplyErr, request_id: 43, payload: Vec::new() }
    );
}

#[test]
fn wire_decoder_rejects_malformed_and_oversized_frames() {
    assert_eq!(decode_reply_frame(&[0u8; 15], 64), Err(WireError::TooShort));

    let mut bad_magic = encode_reply_frame(1, true, b"ok", 64).unwrap();
    bad_magic[0] = b'X';
    assert_eq!(decode_reply_frame(&bad_magic, 64), Err(WireError::BadMagic));

    let mut bad_ver = encode_reply_frame(1, true, b"ok", 64).unwrap();
    bad_ver[4] = 9;
    assert_eq!(decode_reply_frame(&bad_ver, 64), Err(WireError::UnsupportedVersion(9)));

    let mut bad_kind = encode_reply_frame(1, true, b"ok", 64).unwrap();
    bad_kind[5] = 99;
    assert_eq!(decode_reply_frame(&bad_kind, 64), Err(WireError::InvalidKind(99)));

    let mut bad_reserved = encode_reply_frame(1, true, b"ok", 64).unwrap();
    bad_reserved[6] = 1;
    assert_eq!(decode_reply_frame(&bad_reserved, 64), Err(WireError::NonZeroReserved(1)));

    let mut zero_id = encode_reply_frame(1, true, b"ok", 64).unwrap();
    zero_id[8..12].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(decode_reply_frame(&zero_id, 64), Err(WireError::ZeroRequestId));
    assert_eq!(encode_request_frame(0, b"x", 64), Err(WireError::ZeroRequestId));
    assert_eq!(encode_reply_frame(0, true, b"x", 64), Err(WireError::ZeroRequestId));

    // Truncated payload and trailing garbage both fail exact-length check.
    let mut truncated = encode_reply_frame(2, true, b"abcd", 64).unwrap();
    truncated.pop();
    assert_eq!(
        decode_reply_frame(&truncated, 64),
        Err(WireError::LengthMismatch { declared: 4, actual: 3 })
    );

    let mut trailing = encode_reply_frame(2, true, b"abcd", 64).unwrap();
    trailing.push(0xff);
    assert_eq!(
        decode_reply_frame(&trailing, 64),
        Err(WireError::LengthMismatch { declared: 4, actual: 5 })
    );

    // Exact cap passes; cap + 1 fails on both encode and decode.
    let exact_in = encode_request_frame(3, b"1234", 4).unwrap();
    assert!(decode_request_frame(&exact_in, 4).is_ok());
    assert_eq!(
        encode_request_frame(3, b"12345", 4),
        Err(WireError::InputTooLarge { len: 5, max: 4 })
    );
    let oversized_in = encode_request_frame(3, b"12345", 8).unwrap();
    assert_eq!(
        decode_request_frame(&oversized_in, 4),
        Err(WireError::InputTooLarge { len: 5, max: 4 })
    );

    let exact_out = encode_reply_frame(4, true, b"1234", 4).unwrap();
    assert!(decode_reply_frame(&exact_out, 4).is_ok());
    assert_eq!(
        encode_reply_frame(4, true, b"12345", 4),
        Err(WireError::OutputTooLarge { len: 5, max: 4 })
    );
    let oversized_out = encode_reply_frame(4, true, b"12345", 8).unwrap();
    assert_eq!(
        decode_reply_frame(&oversized_out, 4),
        Err(WireError::OutputTooLarge { len: 5, max: 4 })
    );

    // Exercise Display formatting for all WireError variants.
    for err in [
        WireError::TooShort,
        WireError::BadMagic,
        WireError::UnsupportedVersion(2),
        WireError::InvalidKind(7),
        WireError::NonZeroReserved(3),
        WireError::ZeroRequestId,
        WireError::LengthMismatch { declared: 4, actual: 2 },
        WireError::InputTooLarge { len: 9, max: 4 },
        WireError::OutputTooLarge { len: 9, max: 4 },
    ] {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn config_exports_wasm_magic_and_url_validation() {
    let cfg = WasmWorkerConfig::default()
        .with_max_wasm_bytes(1024)
        .with_max_input_bytes(256)
        .with_max_output_bytes(512)
        .with_max_queued(8)
        .with_fetch_timeout_ms(5_000)
        .with_init_deadline_ms(1_000)
        .with_request_deadline_ms(100)
        .with_max_backoff_ms(2_000)
        .with_exports(WasmWorkerExports::math_compat());
    assert!(cfg.validate().is_ok());

    assert!(cfg.clone().with_max_wasm_bytes(4).validate().is_err());
    assert!(cfg.clone().with_max_input_bytes(0).validate().is_err());
    assert!(cfg.clone().with_max_output_bytes(0).validate().is_err());
    assert!(cfg.clone().with_max_queued(0).validate().is_err());
    assert!(cfg.clone().with_fetch_timeout_ms(0).validate().is_err());
    assert!(cfg.clone().with_init_deadline_ms(0).validate().is_err());
    assert!(cfg.clone().with_request_deadline_ms(0).validate().is_err());

    // Injection and invalid JS identifiers are rejected.
    for bad in ["", "1abc", "foo;alert(1)", "a-b", "a b", &"a".repeat(129)] {
        let mut exports = WasmWorkerExports::default();
        exports.call = bad.into();
        assert!(exports.validate().is_err(), "expected export {bad:?} to fail");
    }

    // Wasm magic and size validation.
    let minimal_wasm = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    assert!(validate_wasm_bytes(&minimal_wasm, 8).is_ok());
    assert!(validate_wasm_bytes(&minimal_wasm[..7], 64).is_err());
    assert!(validate_wasm_bytes(&minimal_wasm, 7).is_err());
    assert!(validate_wasm_bytes(b"<!doctype html>", 64).is_err());

    // URL validation.
    assert_eq!(validate_module_url("  workers/codec.wasm  ").unwrap(), "workers/codec.wasm");
    assert_eq!(validate_module_url("https://cdn.example/mod.wasm").unwrap(), "https://cdn.example/mod.wasm");
    assert!(validate_module_url("   ").is_err());
    assert!(validate_module_url("javascript:alert(1)").is_err());
    assert!(validate_module_url("DATA:application/wasm,abc").is_err());
    assert!(validate_module_url("vbscript:msgbox").is_err());
    assert!(validate_module_url("mod.wasm\nnewline").is_err());
}

#[test]
fn stale_request_id_and_stale_worker_replies_are_discarded() {
    let cfg = WasmWorkerConfig::default()
        .with_max_input_bytes(64)
        .with_max_output_bytes(64)
        .with_init_deadline_ms(1_000)
        .with_request_deadline_ms(200);
    let mut m = WorkerMachine::<u32>::new_ready(cfg);
    assert_eq!(m.status(), WasmWorkerStatus::Idle);

    // Enqueue job 10 -> spawns worker w1.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 10, input_len: 4, now: 100.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else {
        panic!("expected Spawn, got {fx:?}");
    };
    assert_eq!(m.status(), WasmWorkerStatus::Starting);
    assert_eq!(m.pending_count(), 1);

    // Stale Ready from wrong worker is ignored.
    assert!(collect_fx(&mut m, WorkerEvent::Ready { worker: Attempt(w1.0 + 99), now: 110.0 }).is_empty());
    assert_eq!(m.status(), WasmWorkerStatus::Starting);

    // Matching Ready dispatches job 10 with request_id r1.
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w1, now: 120.0 });
    let WorkerEffect::Post { worker, request_id: r1, job } = fx[0] else {
        panic!("expected Post, got {fx:?}");
    };
    assert_eq!((worker, job), (w1, 10));
    assert_eq!(m.status(), WasmWorkerStatus::Busy);
    assert_eq!(m.pending_count(), 1);

    // Reply with mismatched request_id from current worker is discarded; job 10 stays Busy.
    let stale_req_frame = encode_reply_frame(r1.0 + 5, true, b"stale", 64).unwrap();
    assert!(
        collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w1, frame: stale_req_frame, fatal: false, now: 130.0 })
            .is_empty()
    );
    assert_eq!(m.status(), WasmWorkerStatus::Busy);

    // Reply with matching request_id from WRONG worker is also discarded.
    let wrong_worker_frame = encode_reply_frame(r1.0, true, b"spoof", 64).unwrap();
    assert!(
        collect_fx(
            &mut m,
            WorkerEvent::ReplyFrame { worker: Attempt(w1.0 + 1), frame: wrong_worker_frame, fatal: false, now: 135.0 }
        )
        .is_empty()
    );
    assert_eq!(m.status(), WasmWorkerStatus::Busy);

    // Matching worker + matching request_id completes job 10 and transitions to Ready.
    let good_frame = encode_reply_frame(r1.0, true, b"ok-10", 64).unwrap();
    let fx = collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w1, frame: good_frame, fatal: false, now: 140.0 });
    assert_eq!(fx, vec![WorkerEffect::Complete { job: 10, result: Ok(b"ok-10".to_vec()) }]);
    assert_eq!(m.status(), WasmWorkerStatus::Ready);
    assert_eq!(m.pending_count(), 0);
}

#[test]
fn request_deadline_timeout_terminates_worker_and_respawns_for_next_job() {
    let cfg = WasmWorkerConfig::default()
        .with_max_input_bytes(64)
        .with_max_output_bytes(64)
        .with_init_deadline_ms(1_000)
        .with_request_deadline_ms(250)
        .with_max_backoff_ms(1_000);
    let mut m = WorkerMachine::<u32>::new_ready(cfg);

    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 4, now: 0.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    assert!(collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 4, now: 1.0 }).is_empty());

    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w1, now: 10.0 });
    let WorkerEffect::Post { request_id: r1, .. } = fx[0] else { panic!("expected Post") };
    let WorkerEffect::Timer { attempt: t1, due: d1 } = fx[1] else { panic!("expected Timer") };
    assert_eq!(t1, r1);
    assert_eq!(d1, 260.0);

    // Early wakeup re-arms the timer without terminating.
    let fx = collect_fx(&mut m, WorkerEvent::Due { attempt: r1, now: 200.0 });
    assert_eq!(fx, vec![WorkerEffect::Timer { attempt: r1, due: 260.0 }]);
    assert_eq!(m.status(), WasmWorkerStatus::Busy);

    // Deadline expiry kills w1, fails job 1 with RequestTimedOut, and immediately spawns w2 for job 2.
    let fx = collect_fx(&mut m, WorkerEvent::Due { attempt: r1, now: 260.0 });
    assert_eq!(fx[0], WorkerEffect::Kill { worker: w1 });
    assert_eq!(fx[1], WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::RequestTimedOut) });
    let WorkerEffect::Spawn { worker: w2 } = fx[2] else {
        panic!("expected immediate respawn w2, got {fx:?}");
    };
    assert_ne!(w2, w1);
    assert_eq!(m.status(), WasmWorkerStatus::Starting);

    // Late reply from killed w1 is ignored.
    let late = encode_reply_frame(r1.0, true, b"too-late", 64).unwrap();
    assert!(collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w1, frame: late, fatal: false, now: 270.0 }).is_empty());

    // w2 comes up, runs job 2 with a strictly newer request ID, and succeeds.
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w2, now: 300.0 });
    let WorkerEffect::Post { worker, request_id: r2, job } = fx[0] else { panic!("expected Post") };
    assert_eq!((worker, job), (w2, 2));
    assert!(r2.0 > r1.0);

    let reply2 = encode_reply_frame(r2.0, true, b"ok-2", 64).unwrap();
    let fx = collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w2, frame: reply2, fatal: false, now: 310.0 });
    assert_eq!(fx, vec![WorkerEffect::Complete { job: 2, result: Ok(b"ok-2".to_vec()) }]);
    assert_eq!(m.status(), WasmWorkerStatus::Ready);
}

#[test]
fn init_timeout_and_repeated_crashes_backoff_then_recover() {
    let cfg = WasmWorkerConfig::default()
        .with_init_deadline_ms(500)
        .with_request_deadline_ms(100)
        .with_max_backoff_ms(1_000);
    let mut m = WorkerMachine::<u32>::new_ready(cfg);
    assert_eq!(backoff_ms(0, 1_000), 0.0);
    assert_eq!(backoff_ms(1, 1_000), 0.0);
    assert_eq!(backoff_ms(2, 1_000), 250.0);
    assert_eq!(backoff_ms(3, 1_000), 500.0);
    assert_eq!(backoff_ms(4, 1_000), 1_000.0);
    assert_eq!(backoff_ms(8, 1_000), 1_000.0);

    // First start hangs past init deadline -> Kill + fail queued job with InitTimedOut -> Idle.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 1, now: 0.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Due { attempt: w1, now: 500.0 });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w1 },
            WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::InitTimedOut) },
        ]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Idle);

    // Second failure enters Backoff (250 ms).
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 1, now: 600.0 });
    let WorkerEffect::Spawn { worker: w2 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::InitFailed { worker: w2, now: 610.0 });
    assert_eq!(fx[0], WorkerEffect::Kill { worker: w2 });
    assert_eq!(fx[1], WorkerEffect::Complete { job: 2, result: Err(WasmWorkerError::InitFailed) });
    let WorkerEffect::Timer { attempt: b1, due } = fx[2] else {
        panic!("expected Backoff timer, got {fx:?}");
    };
    assert_eq!(due, 860.0);
    assert_eq!(m.status(), WasmWorkerStatus::Backoff);

    // Enqueue during backoff queues job 3 without spawning yet.
    assert!(collect_fx(&mut m, WorkerEvent::Enqueue { job: 3, input_len: 1, now: 700.0 }).is_empty());

    // Backoff expires -> spawns w3 -> Ready resets failure count.
    let fx = collect_fx(&mut m, WorkerEvent::Due { attempt: b1, now: 860.0 });
    let WorkerEffect::Spawn { worker: w3 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w3, now: 900.0 });
    assert!(matches!(fx[0], WorkerEffect::Post { worker, job: 3, .. } if worker == w3));
    assert_eq!(m.status(), WasmWorkerStatus::Busy);
}

#[test]
fn caps_queue_full_lazy_fetch_guest_error_and_output_cap() {
    let cfg = WasmWorkerConfig::default()
        .with_max_input_bytes(8)
        .with_max_output_bytes(4)
        .with_max_queued(2);
    let mut m = WorkerMachine::<u32>::new_lazy(cfg);
    assert_eq!(m.status(), WasmWorkerStatus::Unloaded);

    // Oversized input rejected immediately without starting fetch.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 99, input_len: 9, now: 0.0 });
    assert_eq!(
        fx,
        vec![WorkerEffect::Complete {
            job: 99,
            result: Err(WasmWorkerError::InputTooLarge { len: 9, max: 8 }),
        }]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Unloaded);

    // Enqueue 2 jobs starts lazy fetch; 3rd hits QueueFull.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 4, now: 0.0 });
    let WorkerEffect::FetchModule { attempt: f1 } = fx[0] else { panic!("expected FetchModule") };
    assert_eq!(m.status(), WasmWorkerStatus::Loading);
    assert!(collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 4, now: 1.0 }).is_empty());
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 3, input_len: 4, now: 2.0 });
    assert_eq!(
        fx,
        vec![WorkerEffect::Complete { job: 3, result: Err(WasmWorkerError::QueueFull { capacity: 2 }) }]
    );

    // Module fetch succeeds -> spawns worker.
    let fx = collect_fx(&mut m, WorkerEvent::ModuleFetched { attempt: f1, result: Ok(()), now: 50.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w1, now: 60.0 });
    let WorkerEffect::Post { request_id: r1, job: 1, .. } = fx[0] else { panic!("expected Post job 1") };

    // Output cap breach fails job 1 cleanly with OutputTooLarge and advances to job 2.
    let big_reply = encode_reply_frame(r1.0, true, b"12345", 16).unwrap();
    let fx = collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w1, frame: big_reply, fatal: false, now: 70.0 });
    assert_eq!(
        fx[0],
        WorkerEffect::Complete {
            job: 1,
            result: Err(WasmWorkerError::OutputTooLarge { len: 5, max: 4 }),
        }
    );
    let WorkerEffect::Post { request_id: r2, job: 2, .. } = fx[1] else { panic!("expected Post job 2") };

    // Guest error reply completes job 2 with GuestFailed and leaves worker Ready.
    let guest_err = encode_reply_frame(r2.0, false, b"", 4).unwrap();
    let fx = collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w1, frame: guest_err, fatal: false, now: 80.0 });
    assert_eq!(fx, vec![WorkerEffect::Complete { job: 2, result: Err(WasmWorkerError::GuestFailed) }]);
    assert_eq!(m.status(), WasmWorkerStatus::Ready);

    // Verify lazy fetch failure fails queued work and future enqueues cleanly.
    let mut m_fail = WorkerMachine::<u32>::new_lazy(WasmWorkerConfig::default());
    let fx = collect_fx(&mut m_fail, WorkerEvent::Enqueue { job: 1, input_len: 2, now: 0.0 });
    let WorkerEffect::FetchModule { attempt: f_fail } = fx[0] else { panic!("expected FetchModule") };
    let fx = collect_fx(
        &mut m_fail,
        WorkerEvent::ModuleFetched { attempt: f_fail, result: Err(WasmWorkerError::FetchFailed), now: 10.0 },
    );
    assert_eq!(fx, vec![WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::FetchFailed) }]);
    assert_eq!(m_fail.status(), WasmWorkerStatus::Failed);
    assert_eq!(
        collect_fx(&mut m_fail, WorkerEvent::Enqueue { job: 2, input_len: 2, now: 20.0 }),
        vec![WorkerEffect::Complete { job: 2, result: Err(WasmWorkerError::FetchFailed) }]
    );
}

#[test]
fn dispose_terminates_live_worker_aborts_fetch_and_fails_pending_jobs() {
    // 1. Dispose while Fetching aborts fetch and fails queued jobs.
    let mut m_fetch = WorkerMachine::<u32>::new_lazy(WasmWorkerConfig::default());
    let fx = collect_fx(&mut m_fetch, WorkerEvent::Enqueue { job: 1, input_len: 2, now: 0.0 });
    let WorkerEffect::FetchModule { attempt: f1 } = fx[0] else { panic!("expected FetchModule") };
    let fx = collect_fx(&mut m_fetch, WorkerEvent::Dispose);
    assert_eq!(
        fx,
        vec![
            WorkerEffect::AbortFetch { attempt: f1 },
            WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::Disposed) },
        ]
    );
    assert_eq!(m_fetch.status(), WasmWorkerStatus::Disposed);
    assert!(matches!(m_fetch.state(), WorkerState::Disposed));

    // 2. Dispose while Busy kills worker and fails both in-flight and queued jobs.
    let mut m_busy = WorkerMachine::<u32>::new_ready(WasmWorkerConfig::default());
    assert_eq!(m_busy.config().max_queued, DEFAULT_MAX_QUEUED);
    let fx = collect_fx(&mut m_busy, WorkerEvent::Enqueue { job: 10, input_len: 2, now: 0.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    assert!(collect_fx(&mut m_busy, WorkerEvent::Enqueue { job: 11, input_len: 2, now: 1.0 }).is_empty());
    assert!(matches!(collect_fx(&mut m_busy, WorkerEvent::Ready { worker: w1, now: 5.0 })[0], WorkerEffect::Post { job: 10, .. }));
    assert_eq!(m_busy.status(), WasmWorkerStatus::Busy);

    let fx = collect_fx(&mut m_busy, WorkerEvent::Dispose);
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w1 },
            WorkerEffect::Complete { job: 10, result: Err(WasmWorkerError::Disposed) },
            WorkerEffect::Complete { job: 11, result: Err(WasmWorkerError::Disposed) },
        ]
    );
    assert_eq!(m_busy.status(), WasmWorkerStatus::Disposed);
    assert_eq!(m_busy.pending_count(), 0);
    assert_eq!(m_busy.check_admit(1), Err(WasmWorkerError::Disposed));

    // Subsequent events after Dispose are completely ignored.
    assert!(collect_fx(&mut m_busy, WorkerEvent::Crashed { worker: w1, now: 10.0 }).is_empty());
    assert!(collect_fx(&mut m_busy, WorkerEvent::Dispose).is_empty());

    // Exercise Display formatting for all WasmWorkerError variants.
    for err in [
        WasmWorkerError::InvalidConfig("x"),
        WasmWorkerError::InvalidModule("y"),
        WasmWorkerError::FetchFailed,
        WasmWorkerError::Integrity,
        WasmWorkerError::InputTooLarge { len: 10, max: 4 },
        WasmWorkerError::OutputTooLarge { len: 10, max: 4 },
        WasmWorkerError::QueueFull { capacity: 2 },
        WasmWorkerError::InitFailed,
        WasmWorkerError::InitTimedOut,
        WasmWorkerError::RequestTimedOut,
        WasmWorkerError::WorkerCrashed,
        WasmWorkerError::GuestFailed,
        WasmWorkerError::Wire(WireError::BadMagic),
        WasmWorkerError::Unsupported,
        WasmWorkerError::Disposed,
    ] {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn corrupt_wire_frame_and_worker_crash_or_post_failed_terminate_and_recover() {
    let cfg = WasmWorkerConfig::default()
        .with_max_input_bytes(32)
        .with_max_output_bytes(32)
        .with_max_backoff_ms(0);
    let mut m = WorkerMachine::<u32>::new_ready(cfg);

    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 2, now: 0.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    assert!(matches!(collect_fx(&mut m, WorkerEvent::Ready { worker: w1, now: 10.0 })[0], WorkerEffect::Post { job: 1, .. }));

    // Corrupt frame kills worker and completes job 1 with Wire error.
    let fx = collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w1, frame: b"BAD".to_vec(), fatal: false, now: 15.0 });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w1 },
            WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::Wire(WireError::TooShort)) },
        ]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Idle);

    // SpawnFailed, PostFailed, and Ready-state Crashed all terminate cleanly.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 2, now: 20.0 });
    let WorkerEffect::Spawn { worker: w2 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::SpawnFailed { worker: w2, now: 21.0 });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w2 },
            WorkerEffect::Complete { job: 2, result: Err(WasmWorkerError::InitFailed) },
        ]
    );

    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 3, input_len: 2, now: 30.0 });
    let WorkerEffect::Spawn { worker: w3 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w3, now: 35.0 });
    let WorkerEffect::Post { request_id: r3, .. } = fx[0] else { panic!("expected Post") };
    let fx = collect_fx(&mut m, WorkerEvent::PostFailed { request_id: r3, now: 36.0 });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w3 },
            WorkerEffect::Complete { job: 3, result: Err(WasmWorkerError::WorkerCrashed) },
        ]
    );

    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 4, input_len: 2, now: 40.0 });
    let WorkerEffect::Spawn { worker: w4 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w4, now: 45.0 });
    let WorkerEffect::Post { request_id: r4, .. } = fx[0] else { panic!("expected Post") };
    let reply = encode_reply_frame(r4.0, true, b"ok", 32).unwrap();
    assert_eq!(collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w4, frame: reply, fatal: false, now: 50.0 }), vec![WorkerEffect::Complete { job: 4, result: Ok(b"ok".to_vec()) }]);
    assert_eq!(m.status(), WasmWorkerStatus::Ready);

    let fx = collect_fx(&mut m, WorkerEvent::Crashed { worker: w4, now: 60.0 });
    assert_eq!(fx, vec![WorkerEffect::Kill { worker: w4 }]);
    assert_eq!(m.status(), WasmWorkerStatus::Idle);

    // Crash during Starting fails queued job with WorkerCrashed and kills worker.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 5, input_len: 2, now: 70.0 });
    let WorkerEffect::Spawn { worker: w5 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Crashed { worker: w5, now: 75.0 });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w5 },
            WorkerEffect::Complete { job: 5, result: Err(WasmWorkerError::WorkerCrashed) },
        ]
    );

    // Wrong-direction Request frame echoed back from active worker fails with Wire(InvalidKind).
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 6, input_len: 2, now: 80.0 });
    let WorkerEffect::Spawn { worker: w6 } = fx[0] else { panic!("expected Spawn") };
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w6, now: 85.0 });
    let WorkerEffect::Post { request_id: r6, .. } = fx[0] else { panic!("expected Post") };
    let echoed_req = encode_request_frame(r6.0, b"hi", 32).unwrap();
    let fx = collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w6, frame: echoed_req, fatal: false, now: 90.0 });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w6 },
            WorkerEffect::Complete {
                job: 6,
                result: Err(WasmWorkerError::Wire(WireError::InvalidKind(WireKind::Request as u8))),
            },
        ]
    );
}

#[test]
fn guest_trap_kills_worker_and_respawns_fresh_instance_for_next_request() {
    let cfg = WasmWorkerConfig::default()
        .with_max_input_bytes(64)
        .with_max_output_bytes(64)
        .with_max_backoff_ms(1_000);
    let mut m = WorkerMachine::<u32>::new_ready(cfg);

    // 1. Fatal guest trap while job 2 is queued kills w1, fails job 1 with GuestFailed,
    //    and immediately respawns a fresh worker w2 for job 2.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 4, now: 0.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    assert!(collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 4, now: 1.0 }).is_empty());
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w1, now: 10.0 });
    let WorkerEffect::Post { request_id: r1, job: 1, .. } = fx[0] else { panic!("expected Post job 1") };

    let trap_reply = encode_reply_frame(r1.0, false, b"", 64).unwrap();
    let fx = collect_fx(
        &mut m,
        WorkerEvent::ReplyFrame { worker: w1, frame: trap_reply, fatal: true, now: 20.0 },
    );
    assert_eq!(fx[0], WorkerEffect::Kill { worker: w1 });
    assert_eq!(fx[1], WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::GuestFailed) });
    let WorkerEffect::Spawn { worker: w2 } = fx[2] else {
        panic!("expected immediate respawn w2 after guest trap, got {fx:?}");
    };
    assert_ne!(w2, w1);
    assert_eq!(m.status(), WasmWorkerStatus::Starting);

    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w2, now: 30.0 });
    let WorkerEffect::Post { worker, request_id: r2, job } = fx[0] else { panic!("expected Post job 2") };
    assert_eq!((worker, job), (w2, 2));
    assert!(r2.0 > r1.0);
    let ok2 = encode_reply_frame(r2.0, true, b"recovered", 64).unwrap();
    let fx = collect_fx(
        &mut m,
        WorkerEvent::ReplyFrame { worker: w2, frame: ok2, fatal: false, now: 40.0 },
    );
    assert_eq!(fx, vec![WorkerEffect::Complete { job: 2, result: Ok(b"recovered".to_vec()) }]);
    assert_eq!(m.status(), WasmWorkerStatus::Ready);

    // 2. Fatal guest trap with an empty queue kills w2 and returns to Idle so the next request
    //    cleanly spawns a fresh worker w3 instead of sticking on the dead instance.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 3, input_len: 4, now: 50.0 });
    let WorkerEffect::Post { request_id: r3, job: 3, .. } = fx[0] else { panic!("expected Post job 3") };
    let trap3 = encode_reply_frame(r3.0, false, b"", 64).unwrap();
    let fx = collect_fx(
        &mut m,
        WorkerEvent::ReplyFrame { worker: w2, frame: trap3, fatal: true, now: 60.0 },
    );
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w2 },
            WorkerEffect::Complete { job: 3, result: Err(WasmWorkerError::GuestFailed) },
        ]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Idle);

    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 4, input_len: 4, now: 70.0 });
    let WorkerEffect::Spawn { worker: w3 } = fx[0] else {
        panic!("expected fresh Spawn w3 on next request after trap, got {fx:?}");
    };
    assert_ne!(w3, w2);
    let fx = collect_fx(&mut m, WorkerEvent::Ready { worker: w3, now: 80.0 });
    let WorkerEffect::Post { request_id: r4, job: 4, .. } = fx[0] else { panic!("expected Post job 4") };
    let ok4 = encode_reply_frame(r4.0, true, b"fresh", 64).unwrap();
    assert_eq!(
        collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w3, frame: ok4, fatal: false, now: 90.0 }),
        vec![WorkerEffect::Complete { job: 4, result: Ok(b"fresh".to_vec()) }]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Ready);

    // 3. Non-fatal ReplyErr keeps the live worker Ready without respawning.
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 5, input_len: 4, now: 100.0 });
    let WorkerEffect::Post { request_id: r5, job: 5, .. } = fx[0] else { panic!("expected Post job 5") };
    let soft_err = encode_reply_frame(r5.0, false, b"", 64).unwrap();
    assert_eq!(
        collect_fx(&mut m, WorkerEvent::ReplyFrame { worker: w3, frame: soft_err, fatal: false, now: 110.0 }),
        vec![WorkerEffect::Complete { job: 5, result: Err(WasmWorkerError::GuestFailed) }]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Ready);
}

#[test]
fn reentrant_dispose_during_timeout_skips_queued_spawn_and_timer() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Harness {
        machine: WorkerMachine<u32>,
        spawns: Vec<Attempt>,
        kills: Vec<Attempt>,
        timers: Vec<Attempt>,
        completions: Vec<(u32, Result<Vec<u8>, WasmWorkerError>)>,
        disposed_hooks: usize,
        dispose_on_job: Option<u32>,
    }

    fn drive_harness(cell: &Rc<RefCell<Harness>>, first: WorkerEvent<u32>) {
        drive_machine(
            first,
            |ev| cell.borrow_mut().machine.step(ev),
            || cell.borrow().machine.is_disposed(),
            || cell.borrow_mut().disposed_hooks += 1,
            |effect, _events| match effect {
                WorkerEffect::Spawn { worker } => cell.borrow_mut().spawns.push(worker),
                WorkerEffect::Kill { worker } => cell.borrow_mut().kills.push(worker),
                WorkerEffect::Timer { attempt, .. } => cell.borrow_mut().timers.push(attempt),
                WorkerEffect::Complete { job, result } => {
                    let should_dispose = {
                        let mut h = cell.borrow_mut();
                        h.completions.push((job, result));
                        h.dispose_on_job == Some(job)
                    };
                    if should_dispose {
                        drive_harness(cell, WorkerEvent::Dispose);
                    }
                }
                WorkerEffect::FetchModule { .. }
                | WorkerEffect::AbortFetch { .. }
                | WorkerEffect::Post { .. } => {}
            },
        );
    }

    // 1. Request timeout emits [Kill(w1), Complete(job 1), Spawn(w2), Timer(w2)].
    //    When job 1's completion callback reentrantly disposes the worker, Spawn(w2) and
    //    Timer(w2) must be skipped so no zombie worker or timer is created.
    let cfg = WasmWorkerConfig::default()
        .with_init_deadline_ms(500)
        .with_request_deadline_ms(250)
        .with_max_backoff_ms(1_000);
    let cell = Rc::new(RefCell::new(Harness {
        machine: WorkerMachine::new_ready(cfg.clone()),
        spawns: Vec::new(),
        kills: Vec::new(),
        timers: Vec::new(),
        completions: Vec::new(),
        disposed_hooks: 0,
        dispose_on_job: None,
    }));

    drive_harness(&cell, WorkerEvent::Enqueue { job: 1, input_len: 4, now: 0.0 });
    drive_harness(&cell, WorkerEvent::Enqueue { job: 2, input_len: 4, now: 1.0 });
    let w1 = cell.borrow().spawns[0];
    drive_harness(&cell, WorkerEvent::Ready { worker: w1, now: 10.0 });
    let r1 = match cell.borrow().machine.state() {
        WorkerState::Busy { request_id, .. } => *request_id,
        other => panic!("expected Busy, got {other:?}"),
    };

    {
        let mut h = cell.borrow_mut();
        h.timers.clear();
        h.dispose_on_job = Some(1);
    }
    drive_harness(&cell, WorkerEvent::Due { attempt: r1, now: 260.0 });

    {
        let h = cell.borrow();
        assert!(h.machine.is_disposed());
        assert_eq!(h.machine.status(), WasmWorkerStatus::Disposed);
        assert_eq!(h.spawns, vec![w1], "disposed worker must never execute queued Spawn");
        assert!(h.timers.is_empty(), "disposed worker must never arm queued Timer");
        assert!(h.kills.contains(&w1));
        assert_eq!(h.disposed_hooks, 1);
        assert_eq!(
            h.completions,
            vec![
                (1, Err(WasmWorkerError::RequestTimedOut)),
                (2, Err(WasmWorkerError::Disposed)),
            ]
        );
    }

    // 2. InitTimedOut drains multiple queued jobs and would arm a backoff timer on the 2nd
    //    failure. Reentrant dispose in job 10's callback must still complete job 11 with
    //    Disposed and skip the backoff Timer.
    let cell2 = Rc::new(RefCell::new(Harness {
        machine: WorkerMachine::new_ready(cfg),
        spawns: Vec::new(),
        kills: Vec::new(),
        timers: Vec::new(),
        completions: Vec::new(),
        disposed_hooks: 0,
        dispose_on_job: None,
    }));
    drive_harness(&cell2, WorkerEvent::Enqueue { job: 9, input_len: 4, now: 0.0 });
    let first_w = cell2.borrow().spawns[0];
    drive_harness(&cell2, WorkerEvent::Due { attempt: first_w, now: 500.0 });

    drive_harness(&cell2, WorkerEvent::Enqueue { job: 10, input_len: 4, now: 600.0 });
    drive_harness(&cell2, WorkerEvent::Enqueue { job: 11, input_len: 4, now: 601.0 });
    let second_w = cell2.borrow().spawns[1];
    {
        let mut h = cell2.borrow_mut();
        h.timers.clear();
        h.completions.clear();
        h.dispose_on_job = Some(10);
    }
    drive_harness(&cell2, WorkerEvent::Due { attempt: second_w, now: 1_100.0 });

    {
        let h = cell2.borrow();
        assert!(h.machine.is_disposed());
        assert_eq!(h.spawns, vec![first_w, second_w]);
        assert!(h.timers.is_empty(), "backoff timer must be skipped after reentrant dispose");
        assert_eq!(
            h.completions,
            vec![
                (10, Err(WasmWorkerError::InitTimedOut)),
                (11, Err(WasmWorkerError::Disposed)),
            ]
        );
    }
}

#[test]
fn blake3_and_expected_size_integrity_verification() {
    let wasm = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00];
    let digest = *rune_core::blake3::hash(&wasm).as_bytes();

    // Omitting both blake3 and expected_size passes through to validate_wasm_bytes unchanged.
    let plain = WasmWorkerConfig::default().with_max_wasm_bytes(16);
    assert_eq!(plain.blake3, None);
    assert_eq!(plain.expected_size, None);
    assert!(verify_wasm_bytes(&wasm, &plain).is_ok());
    assert!(matches!(verify_wasm_bytes(&wasm[..7], &plain), Err(WasmWorkerError::InvalidModule(_))));
    assert!(matches!(verify_wasm_bytes(b"<!doctype html>", &plain), Err(WasmWorkerError::InvalidModule(_))));

    // Matching blake3 alone and combined with exact expected_size pass.
    let by_hash = crate::ModuleConfig::default().with_max_wasm_bytes(16).blake3(digest);
    assert_eq!(by_hash.blake3, Some(digest));
    assert_eq!(by_hash.expected_size, None);
    assert!(by_hash.validate().is_ok());
    assert!(verify_wasm_bytes(&wasm, &by_hash).is_ok());

    let pinned = by_hash.clone().expected_size(wasm.len());
    assert_eq!(pinned.expected_size, Some(wasm.len()));
    assert!(pinned.validate().is_ok());
    assert!(verify_wasm_bytes(&wasm, &pinned).is_ok());

    // A single flipped bit anywhere (magic header or payload) fails with Integrity.
    for (idx, mask) in [(0usize, 0x01u8), (5, 0x80), (wasm.len() - 1, 0x01)] {
        let mut tampered = wasm;
        tampered[idx] ^= mask;
        assert_eq!(verify_wasm_bytes(&tampered, &by_hash), Err(WasmWorkerError::Integrity));
        assert_eq!(verify_wasm_bytes(&tampered, &pinned), Err(WasmWorkerError::Integrity));
    }

    // Wrong byte length (shorter, longer, or shorter than MIN_WASM_BYTES) fails with Integrity.
    let size_only = WasmWorkerConfig::default().with_max_wasm_bytes(16).expected_size(wasm.len());
    let mut longer = wasm.to_vec();
    longer.push(0x00);
    assert_eq!(verify_wasm_bytes(&wasm[..wasm.len() - 1], &size_only), Err(WasmWorkerError::Integrity));
    assert_eq!(verify_wasm_bytes(&longer, &size_only), Err(WasmWorkerError::Integrity));
    assert_eq!(verify_wasm_bytes(&wasm[..4], &size_only), Err(WasmWorkerError::Integrity));
    assert_eq!(verify_wasm_bytes(&wasm[..wasm.len() - 1], &pinned), Err(WasmWorkerError::Integrity));
    assert_eq!(verify_wasm_bytes(&longer, &pinned), Err(WasmWorkerError::Integrity));

    // Exact size without blake3 still rejects non-wasm payloads with InvalidModule.
    let wrong_magic = [0xffu8; 12];
    assert!(matches!(verify_wasm_bytes(&wrong_magic, &size_only), Err(WasmWorkerError::InvalidModule(_))));

    // Payloads above max_wasm_bytes are rejected before hashing.
    let mut over_cap = wasm.to_vec();
    over_cap.resize(17, 0);
    assert!(matches!(verify_wasm_bytes(&over_cap, &pinned), Err(WasmWorkerError::InvalidModule(_))));

    // Config validation rejects expected_size outside MIN_WASM_BYTES..=max_wasm_bytes.
    assert!(plain.clone().expected_size(0).validate().is_err());
    assert!(plain.clone().expected_size(MIN_WASM_BYTES - 1).validate().is_err());
    assert!(plain.clone().expected_size(MIN_WASM_BYTES).validate().is_ok());
    assert!(plain.clone().expected_size(16).validate().is_ok());
    assert!(plain.clone().expected_size(17).validate().is_err());
}

#[test]
fn integrity_failure_is_terminal_and_never_spawns_or_retries() {
    let mut m = WorkerMachine::<u32>::new_lazy(WasmWorkerConfig::default());
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 2, now: 0.0 });
    let WorkerEffect::FetchModule { attempt } = fx[0] else { panic!("expected FetchModule") };
    assert!(collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 2, now: 1.0 }).is_empty());

    let fx = collect_fx(
        &mut m,
        WorkerEvent::ModuleFetched { attempt, result: Err(WasmWorkerError::Integrity), now: 10.0 },
    );
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::Integrity) },
            WorkerEffect::Complete { job: 2, result: Err(WasmWorkerError::Integrity) },
        ]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Failed);
    assert_eq!(m.check_admit(2), Err(WasmWorkerError::Integrity));
    assert_eq!(
        collect_fx(&mut m, WorkerEvent::Enqueue { job: 3, input_len: 2, now: 20.0 }),
        vec![WorkerEffect::Complete { job: 3, result: Err(WasmWorkerError::Integrity) }]
    );
}

#[test]
fn fetched_wasm_classification_for_pinned_and_unpinned_urls() {
    let wasm = [0x00u8, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00];
    let digest = *rune_core::blake3::hash(&wasm).as_bytes();
    let plain = WasmWorkerConfig::default().with_max_wasm_bytes(16);
    let by_hash = plain.clone().blake3(digest);
    let size_only = plain.clone().expected_size(wasm.len());
    let pinned = by_hash.clone().expected_size(wasm.len());

    assert!(!plain.has_integrity_pin());
    assert!(by_hash.has_integrity_pin());
    assert!(size_only.has_integrity_pin());
    assert!(pinned.has_integrity_pin());

    // Short (< MIN_WASM_BYTES) payloads fail with Integrity on every pinned config.
    for short in [b"".as_slice(), &wasm[..4], &wasm[..7]] {
        assert_eq!(classify_fetched_wasm(Some(short), &by_hash), Err(WasmWorkerError::Integrity));
        assert_eq!(classify_fetched_wasm(Some(short), &size_only), Err(WasmWorkerError::Integrity));
        assert_eq!(classify_fetched_wasm(Some(short), &pinned), Err(WasmWorkerError::Integrity));
        assert_eq!(classify_fetched_wasm(Some(short), &plain), Err(WasmWorkerError::FetchFailed));
    }

    // Bad-magic payloads fail with Integrity when blake3 is pinned (or size mismatches),
    // InvalidModule when only expected_size matches, and FetchFailed when unpinned.
    let bad_same_len = b"not a wasm!!".as_slice();
    let bad_diff_len = b"<!doctype html>".as_slice();
    for bad in [bad_same_len, bad_diff_len] {
        assert_eq!(classify_fetched_wasm(Some(bad), &by_hash), Err(WasmWorkerError::Integrity));
        assert_eq!(classify_fetched_wasm(Some(bad), &pinned), Err(WasmWorkerError::Integrity));
        assert_eq!(classify_fetched_wasm(Some(bad), &plain), Err(WasmWorkerError::FetchFailed));
    }
    assert_eq!(classify_fetched_wasm(Some(bad_diff_len), &size_only), Err(WasmWorkerError::Integrity));
    assert!(matches!(
        classify_fetched_wasm(Some(bad_same_len), &size_only),
        Err(WasmWorkerError::InvalidModule(_))
    ));

    // Valid bytes succeed; None (transport/HTTP/HTML/cap failure) stays FetchFailed.
    for cfg in [&plain, &by_hash, &size_only, &pinned] {
        assert_eq!(classify_fetched_wasm(Some(&wasm), cfg), Ok(()));
        assert_eq!(classify_fetched_wasm(None, cfg), Err(WasmWorkerError::FetchFailed));
    }

    // Pinned lazy URL fetches receiving short or bad-magic payloads transition terminally to Failed(Integrity).
    for payload in [&wasm[..4], bad_same_len] {
        let mut m = WorkerMachine::<u32>::new_lazy(pinned.clone());
        let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 1, now: 0.0 });
        let WorkerEffect::FetchModule { attempt } = fx[0] else { panic!("expected FetchModule") };
        let result = classify_fetched_wasm(Some(payload), m.config());
        let fx = collect_fx(&mut m, WorkerEvent::ModuleFetched { attempt, result, now: 5.0 });
        assert_eq!(fx, vec![WorkerEffect::Complete { job: 1, result: Err(WasmWorkerError::Integrity) }]);
        assert_eq!(m.status(), WasmWorkerStatus::Failed);
        assert_eq!(m.check_admit(1), Err(WasmWorkerError::Integrity));
    }
}