use super::*;
use crate::machine::Attempt;

const HEADER: [u8; 8] = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

fn with_sections(sections: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER.len() + sections.len());
    out.extend_from_slice(&HEADER);
    out.extend_from_slice(sections);
    out
}

fn section(id: u8, body: &[u8]) -> Vec<u8> {
    assert!(body.len() < 0x80, "test helper expects < 128-byte section body");
    let mut out = Vec::with_capacity(2 + body.len());
    out.push(id);
    out.push(body.len() as u8);
    out.extend_from_slice(body);
    out
}

fn module_with_rw_abi(type_entry: &[u8], code_body: &[u8]) -> Vec<u8> {
    let mut type_body = vec![0x01];
    type_body.extend_from_slice(type_entry);
    let mut export_body = vec![0x01, RW_ABI_EXPORT.len() as u8];
    export_body.extend_from_slice(RW_ABI_EXPORT.as_bytes());
    export_body.extend_from_slice(&[0x00, 0x00]);
    assert!(code_body.len() < 0x80, "test helper expects < 128-byte function body");
    let mut code_sec = vec![0x01, code_body.len() as u8];
    code_sec.extend_from_slice(code_body);
    let mut sections = Vec::new();
    sections.extend_from_slice(&section(0x01, &type_body));
    sections.extend_from_slice(&section(0x03, &[0x01, 0x00]));
    sections.extend_from_slice(&section(0x07, &export_body));
    sections.extend_from_slice(&section(0x0a, &code_sec));
    with_sections(&sections)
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

    // Invalid rw_abi() signature (e.g. () -> f32 returning 1.0) reports InvalidModule on fetch.
    let mut f32_body = vec![0x00, 0x43];
    f32_body.extend_from_slice(&1.0_f32.to_le_bytes());
    f32_body.push(0x0b);
    let bad_abi = module_with_rw_abi(&[0x60, 0x00, 0x01, 0x7d], &f32_body);
    let bad_abi_digest = *rune_core::blake3::hash(&bad_abi).as_bytes();
    let bad_abi_expected = Err(WasmWorkerError::InvalidModule("invalid rw_abi export"));
    assert_eq!(classify_fetched_wasm(Some(&bad_abi), &plain), bad_abi_expected);
    assert_eq!(classify_fetched_wasm(Some(&bad_abi), &plain.blake3(bad_abi_digest)), bad_abi_expected);
}

#[test]
fn validate_wasm_bytes_validates_rw_abi_signature() {
    let invalid_abi = Err(WasmWorkerError::InvalidModule("invalid rw_abi export"));

    // Valid () -> i32 returning 1, including padded ULEB128 vector lengths.
    let valid_i32 = module_with_rw_abi(&[0x60, 0x00, 0x01, 0x7f], &[0x00, 0x41, 0x01, 0x0b]);
    assert!(validate_wasm_bytes(&valid_i32, 128).is_ok());
    let padded_i32 = module_with_rw_abi(
        &[0x60, 0x80, 0x00, 0x81, 0x00, 0x7f],
        &[0x00, 0x41, 0x01, 0x0b],
    );
    assert!(validate_wasm_bytes(&padded_i32, 128).is_ok());

    // Valid rw_abi after an earlier function type using SIMD/reference value types.
    let mut mixed_sections = Vec::new();
    mixed_sections.extend_from_slice(&section(
        0x01,
        &[
            0x02,
            0x60, 0x03, 0x7b, 0x70, 0x63, 0x00, 0x01, 0x6f, // (v128, funcref, (ref null 0)) -> externref
            0x60, 0x00, 0x01, 0x7f, // () -> i32
        ],
    ));
    mixed_sections.extend_from_slice(&section(0x03, &[0x02, 0x00, 0x01]));
    mixed_sections.extend_from_slice(&section(
        0x07,
        &[0x02, 0x01, b'g', 0x00, 0x00, 0x06, b'r', b'w', b'_', b'a', b'b', b'i', 0x00, 0x01],
    ));
    assert!(validate_wasm_bytes(&with_sections(&mixed_sections), 128).is_ok());

    // Reject () -> f32 (1.0), () -> f64 (1.0), () -> i64 (1), (i32) -> i32, () -> (), multi-value.
    let mut f32_body = vec![0x00, 0x43];
    f32_body.extend_from_slice(&1.0_f32.to_le_bytes());
    f32_body.push(0x0b);
    let mut f64_body = vec![0x00, 0x44];
    f64_body.extend_from_slice(&1.0_f64.to_le_bytes());
    f64_body.push(0x0b);
    let bad_sigs: &[(&str, &[u8], &[u8])] = &[
        ("f32", &[0x60, 0x00, 0x01, 0x7d], &f32_body),
        ("f64", &[0x60, 0x00, 0x01, 0x7c], &f64_body),
        ("i64", &[0x60, 0x00, 0x01, 0x7e], &[0x00, 0x42, 0x01, 0x0b]),
        ("i32->i32", &[0x60, 0x01, 0x7f, 0x01, 0x7f], &[0x00, 0x41, 0x01, 0x0b]),
        ("void", &[0x60, 0x00, 0x00], &[0x00, 0x0b]),
        ("multi", &[0x60, 0x00, 0x02, 0x7f, 0x7f], &[0x00, 0x41, 0x01, 0x41, 0x02, 0x0b]),
    ];
    for (label, sig, body) in bad_sigs {
        let wasm = module_with_rw_abi(sig, body);
        assert_eq!(
            validate_wasm_bytes(&wasm, 128),
            invalid_abi,
            "expected invalid rw_abi export for signature {label}"
        );
    }

    // Reject non-function rw_abi exports, duplicates, missing sections, and out-of-bounds indices.
    let exp_rw_abi = |kind: u8, idx: u8| {
        section(0x07, &[0x01, 0x06, b'r', b'w', b'_', b'a', b'b', b'i', kind, idx])
    };
    let valid_type = section(0x01, &[0x01, 0x60, 0x00, 0x01, 0x7f]);
    let valid_func = section(0x03, &[0x01, 0x00]);
    let invalid_cases: Vec<(&str, Vec<u8>)> = vec![
        ("global export", [&valid_type[..], &valid_func[..], &exp_rw_abi(0x03, 0)[..]].concat()),
        ("memory export", exp_rw_abi(0x02, 0)),
        (
            "duplicate export",
            [
                &valid_type[..],
                &valid_func[..],
                &section(
                    0x07,
                    &[
                        0x02,
                        0x06, b'r', b'w', b'_', b'a', b'b', b'i', 0x00, 0x00,
                        0x06, b'r', b'w', b'_', b'a', b'b', b'i', 0x00, 0x00,
                    ],
                )[..],
            ]
            .concat(),
        ),
        ("missing func section", [&valid_type[..], &exp_rw_abi(0x00, 0)[..]].concat()),
        ("oob func idx", [&valid_type[..], &valid_func[..], &exp_rw_abi(0x00, 1)[..]].concat()),
        ("missing type section", [&valid_func[..], &exp_rw_abi(0x00, 0)[..]].concat()),
        (
            "oob type idx",
            [&valid_type[..], &section(0x03, &[0x01, 0x01])[..], &exp_rw_abi(0x00, 0)[..]].concat(),
        ),
    ];
    for (label, secs) in invalid_cases {
        assert_eq!(
            validate_wasm_bytes(&with_sections(&secs), 128),
            invalid_abi,
            "expected invalid rw_abi export for {label}"
        );
    }

    // Reject duplicate type/func/export sections, unsupported forms, and huge/truncated counts.
    let malformed: Vec<Vec<u8>> = vec![
        [&valid_type[..], &valid_type[..]].concat(),
        [&valid_func[..], &valid_func[..]].concat(),
        [&exp_rw_abi(0x00, 0)[..], &exp_rw_abi(0x00, 0)[..]].concat(),
        [&section(0x01, &[0x01, 0x5f, 0x00])[..], &valid_func[..], &exp_rw_abi(0x00, 0)[..]].concat(),
        [
            &section(0x01, &[0xff, 0xff, 0xff, 0xff, 0x0f])[..],
            &valid_func[..],
            &exp_rw_abi(0x00, 0)[..],
        ]
        .concat(),
        [&valid_type[..], &section(0x03, &[0x01, 0x00, 0x00])[..], &exp_rw_abi(0x00, 0)[..]].concat(),
        section(0x07, &[0x01, 0x10, b'r']),
        section(0x07, &[0x00, 0x00]),
    ];
    for secs in malformed {
        assert!(
            matches!(validate_wasm_bytes(&with_sections(&secs), 128), Err(WasmWorkerError::InvalidModule(_))),
            "expected InvalidModule for {secs:02x?}"
        );
    }

    // Reference heap types accept single-byte abstract codes (0x69..=0x74) or non-negative s33
    // LEB128 type indices (1..=5 bytes, 5th byte < 0x10, final byte bit 6 clear).
    let with_ref_valtype = |vt: &[u8], complete: bool| {
        let mut type_body = vec![0x02, 0x60, 0x00, 0x01, 0x7f, 0x60, 0x01];
        type_body.extend_from_slice(vt);
        if complete {
            type_body.push(0x00);
        }
        let type_sec = section(0x01, &type_body);
        let exp_sec = exp_rw_abi(0x00, 0);
        with_sections(&[&type_sec[..], &valid_func[..], &exp_sec[..]].concat())
    };
    let valid_refs: &[&[u8]] = &[
        &[0x63, 0x70], // (ref null func)
        &[0x64, 0x6e], // (ref any)
        &[0x63, 0x69], // (ref null exn)
        &[0x64, 0x74], // (ref noexn)
        &[0x63, 0x00], // (ref null 0)
        &[0x63, 0x80, 0x00], // padded (ref null 0)
        &[0x63, 0x3f], // max 1-byte non-negative s33 (63)
        &[0x63, 0xff, 0x00], // non-negative s33 (127)
        &[0x63, 0x80, 0x80, 0x80, 0x80, 0x00], // 5-byte padded (ref null 0)
        &[0x63, 0xff, 0xff, 0xff, 0xff, 0x0f], // max non-negative s33 (u32::MAX)
    ];
    for vt in valid_refs {
        assert!(
            validate_wasm_bytes(&with_ref_valtype(vt, true), 128).is_ok(),
            "expected ok for {vt:02x?}"
        );
    }
    let invalid_refs: &[(&[u8], bool)] = &[
        (&[0x63, 0x7f], true), // invalid absheaptype / s33 -1
        (&[0x64, 0x7f], true), // non-null invalid absheaptype / s33 -1
        (&[0x63, 0x40], true), // negative 1-byte s33 (-64)
        (&[0x63, 0x68], true), // below absheaptype range
        (&[0x63, 0x75], true), // above absheaptype range
        (&[0x63, 0xf0, 0x7f], true), // padded negative s33 (-16)
        (&[0x64, 0xff, 0x7f], true), // padded negative s33 (-1)
        (&[0x63, 0x80, 0x80, 0x80, 0x80, 0x10], true), // 5th byte >= 0x10 (overflow)
        (&[0x63, 0x80, 0x80, 0x80, 0x80, 0x70], true), // negative 5-byte s33 (-2^32)
        (&[0x63, 0xff, 0xff, 0xff, 0xff, 0x7f], true), // padded negative 5-byte s33 (-1)
        (&[0x63, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], true), // 6-byte overlong s33
        (&[0x63], false), // truncated after ref null
        (&[0x63, 0x80], false), // truncated continuation
    ];
    for &(vt, complete) in invalid_refs {
        assert!(
            matches!(
                validate_wasm_bytes(&with_ref_valtype(vt, complete), 128),
                Err(WasmWorkerError::InvalidModule(_))
            ),
            "expected InvalidModule for {vt:02x?}"
        );
    }

    // Non-empty import section still takes precedence over an invalid rw_abi export.
    let import_and_bad_abi = with_sections(
        &[
            &section(0x01, &[0x01, 0x60, 0x00, 0x00])[..],
            &section(0x02, &[0x01, 0x01, b'e', 0x01, b'f', 0x00, 0x00])[..],
            &valid_func[..],
            &exp_rw_abi(0x00, 0)[..],
        ]
        .concat(),
    );
    assert_eq!(
        validate_wasm_bytes(&import_and_bad_abi, 128),
        Err(WasmWorkerError::InvalidModule("wasm module must not declare imports"))
    );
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
