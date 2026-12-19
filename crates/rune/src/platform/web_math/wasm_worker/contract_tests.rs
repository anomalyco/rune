use super::*;
use crate::machine::Attempt;

const HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

fn with_sections(sections: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER.len() + sections.len());
    out.extend_from_slice(&HEADER);
    out.extend_from_slice(sections);
    out
}

fn collect_fx(machine: &mut WorkerMachine<u32>, event: WorkerEvent<u32>) -> Vec<WorkerEffect<u32>> {
    machine.step(event).into_iter().collect()
}

#[test]
fn validate_wasm_bytes_accepts_zero_import_modules() {
    assert!(validate_wasm_bytes(&HEADER, 8).is_ok());

    // Custom section whose payload contains byte 0x02 must not be mistaken for an import section.
    let custom_with_02 = with_sections(&[0x00, 0x04, 0x01, b'x', 0x02, 0x01]);
    assert!(validate_wasm_bytes(&custom_with_02, 64).is_ok());

    // Explicit empty import section (0 entries) and valid padded ULEB128 zero count.
    let empty_imports = with_sections(&[0x02, 0x01, 0x00]);
    assert!(validate_wasm_bytes(&empty_imports, 64).is_ok());
    let padded_zero_imports = with_sections(&[0x02, 0x02, 0x80, 0x00]);
    assert!(validate_wasm_bytes(&padded_zero_imports, 64).is_ok());

    // Standard multi-section module with type, function, memory, export, and code sections.
    let valid = with_sections(&[
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: () -> ()
        0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
        0x05, 0x03, 0x01, 0x00, 0x01, // memory: min 1 page
        0x07, 0x05, 0x01, 0x01, b'f', 0x00, 0x00, // export "f"
        0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b, // code: noop
    ]);
    assert!(validate_wasm_bytes(&valid, 128).is_ok());
}

#[test]
fn validate_wasm_bytes_rejects_imports_and_malformed_sections() {
    let with_import = with_sections(&[
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type: () -> ()
        0x02, 0x07, 0x01, 0x01, b'e', 0x01, b'f', 0x00, 0x00, // import e.f
    ]);
    assert_eq!(
        validate_wasm_bytes(&with_import, 128),
        Err(WasmWorkerError::InvalidModule("wasm module must not declare imports"))
    );

    // Custom section preceding a non-empty import section is still rejected.
    let custom_then_import = with_sections(&[
        0x00, 0x02, 0x01, b'a', // custom "a"
        0x02, 0x07, 0x01, 0x01, b'e', 0x01, b'f', 0x00, 0x00, // import e.f
    ]);
    assert_eq!(
        validate_wasm_bytes(&custom_then_import, 128),
        Err(WasmWorkerError::InvalidModule("wasm module must not declare imports"))
    );

    let malformed: &[&[u8]] = &[
        &[0x02, 0x01, 0x00, 0x02, 0x01, 0x00], // duplicate import section
        &[0x02, 0x00], // empty import section body
        &[0x02, 0x02, 0x00, 0x00], // trailing byte in empty import section
        &[0x02, 0x01, 0x80, 0x00], // LEB128 continues past import section end
        &[0x00], // truncated section header (missing length)
        &[0x00, 0x10, 0x00], // section length exceeds payload
        &[0x00, 0x80, 0x80, 0x80, 0x80, 0x10], // ULEB128 u32 overflow
    ];
    for body in malformed {
        let bytes = with_sections(body);
        assert!(
            matches!(validate_wasm_bytes(&bytes, 128), Err(WasmWorkerError::InvalidModule(_))),
            "expected InvalidModule for {body:02x?}"
        );
    }

    // Unsupported binary version and component-model version.
    for bad_version in [[0x02, 0x00, 0x00, 0x00], [0x0d, 0x00, 0x01, 0x00]] {
        let mut bytes = HEADER;
        bytes[4..8].copy_from_slice(&bad_version);
        assert_eq!(
            validate_wasm_bytes(&bytes, 16),
            Err(WasmWorkerError::InvalidModule("unsupported wasm binary version"))
        );
    }
}

#[test]
fn validate_abi_version_and_reason_mapping() {
    assert_eq!(RW_ABI_EXPORT, "rw_abi");
    assert_eq!(RW_ABI_VERSION, 1);
    assert!(validate_abi_version(None).is_ok());
    assert!(validate_abi_version(Some(RW_ABI_VERSION)).is_ok());
    for bad in [0, RW_ABI_VERSION + 1, u32::MAX] {
        assert_eq!(
            validate_abi_version(Some(bad)),
            Err(WasmWorkerError::InvalidModule("unsupported rw_abi version"))
        );
    }

    assert_eq!(invalid_module_reason("imports"), "wasm module must not declare imports");
    assert_eq!(invalid_module_reason("missing_exports"), "wasm module missing required exports");
    assert_eq!(invalid_module_reason("abi_mismatch"), "unsupported rw_abi version");
    assert_eq!(invalid_module_reason("abi_invalid"), "invalid rw_abi export");
    assert_eq!(invalid_module_reason("compile"), "wasm module failed compilation");
    assert_eq!(invalid_module_reason("unknown"), "wasm module failed pre-init validation");
}

#[test]
fn classify_fetched_wasm_reports_invalid_module_for_imports() {
    let with_import = with_sections(&[
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x02, 0x07, 0x01, 0x01, b'e', 0x01, b'f', 0x00, 0x00,
    ]);
    let digest = *rune_core::blake3::hash(&with_import).as_bytes();
    let plain = WasmWorkerConfig::default().with_max_wasm_bytes(64);
    let pinned_match = plain.clone().blake3(digest);
    let pinned_wrong = plain.clone().blake3([0xff; 32]);
    let expected = Err(WasmWorkerError::InvalidModule("wasm module must not declare imports"));

    assert_eq!(classify_fetched_wasm(Some(&with_import), &plain), expected);
    assert_eq!(classify_fetched_wasm(Some(&with_import), &pinned_match), expected);
    assert_eq!(classify_fetched_wasm(Some(&with_import), &pinned_wrong), Err(WasmWorkerError::Integrity));

    // Oversized unpinned wasm payloads still classify as FetchFailed.
    let small_cap = WasmWorkerConfig::default().with_max_wasm_bytes(16);
    assert_eq!(classify_fetched_wasm(Some(&with_import), &small_cap), Err(WasmWorkerError::FetchFailed));
}

#[test]
fn invalid_module_event_is_terminal_without_retry() {
    let mut m = WorkerMachine::<u32>::new_ready(WasmWorkerConfig::default());
    let fx = collect_fx(&mut m, WorkerEvent::Enqueue { job: 1, input_len: 2, now: 0.0 });
    let WorkerEffect::Spawn { worker: w1 } = fx[0] else { panic!("expected Spawn") };
    assert!(collect_fx(&mut m, WorkerEvent::Enqueue { job: 2, input_len: 2, now: 1.0 }).is_empty());

    // Stale worker rejection is ignored.
    assert!(collect_fx(
        &mut m,
        WorkerEvent::InvalidModule { worker: Attempt(w1.0 + 1), reason: "stale" },
    )
    .is_empty());
    assert_eq!(m.status(), WasmWorkerStatus::Starting);

    // Active worker rejection kills the worker and fails queued jobs with no retry timer.
    let reason = "unsupported rw_abi version";
    let expected_err = WasmWorkerError::InvalidModule(reason);
    let fx = collect_fx(&mut m, WorkerEvent::InvalidModule { worker: w1, reason });
    assert_eq!(
        fx,
        vec![
            WorkerEffect::Kill { worker: w1 },
            WorkerEffect::Complete { job: 1, result: Err(expected_err) },
            WorkerEffect::Complete { job: 2, result: Err(expected_err) },
        ]
    );
    assert_eq!(m.status(), WasmWorkerStatus::Failed);
    assert_eq!(m.check_admit(1), Err(expected_err));
    assert_eq!(
        collect_fx(&mut m, WorkerEvent::Enqueue { job: 3, input_len: 1, now: 10.0 }),
        vec![WorkerEffect::Complete { job: 3, result: Err(expected_err) }]
    );
    assert!(collect_fx(&mut m, WorkerEvent::Dispose).is_empty());
    assert_eq!(m.status(), WasmWorkerStatus::Disposed);
}
