use super::*;

fn encode_wide(records: &[(u32, u32)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(records.len() * 8);
    for &(end, ty) in records {
        bytes.extend_from_slice(&end.to_le_bytes());
        bytes.extend_from_slice(&ty.to_le_bytes());
    }
    bytes
}

fn encode_compact(records: &[(u32, u8)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(records.len() * 4);
    for &(end, ty) in records {
        assert!(end <= 0x00ff_ffff);
        bytes.extend_from_slice(&((u32::from(ty) << 24) | end).to_le_bytes());
    }
    bytes
}

#[test]
fn push_runs_bytes_clamps_backward_records_and_splits_unmarked_line_ends() {
    let kw = Token(17);
    let comment = Token(4);
    assert_eq!(kw, Token::from_name("keyword").unwrap());

    let ascii = "ab\ncd\r\nef\rgh";
    let ascii_records = encode_wide(&[
        (1, 17),
        (0, 17),
        (8, 4),
        (2, u32::MAX),
        (4, 0),
        (9, 0),
        (10, 200),
        (5, 17),
        (99, 17),
        (3, 17),
    ]);
    let mut out = Vec::new();
    push_runs_bytes(&mut out, ascii, &ascii_records);
    assert_eq!(out, vec![(0..1, kw), (1..2, comment), (3..5, comment), (7..8, comment), (10..12, kw)]);

    out.clear();
    push_runs_bytes(&mut out, "\r\n\nx\n", &encode_wide(&[(5, 17)]));
    assert_eq!(out, vec![(3..4, kw)]);

    out.clear();
    push_runs_bytes(&mut out, "\r\n\r", &encode_wide(&[(3, 17)]));
    assert!(out.is_empty());

    let non_ascii = "é😀\n\r\nz";
    let non_ascii_records = encode_wide(&[
        (1, 17),
        (0, 17),
        (2, 4),
        (2, 17),
        (1, u32::MAX),
        (7, 4),
        (3, 17),
    ]);
    out.clear();
    push_runs_bytes(&mut out, non_ascii, &non_ascii_records);
    assert_eq!(out, vec![(0..2, kw), (2..6, comment), (9..10, comment)]);

    out.clear();
    push_runs_bytes(&mut out, "😀\né", &encode_wide(&[(4, 17)]));
    assert_eq!(out, vec![(0..4, kw), (5..7, kw)]);

    out.clear();
    push_runs_bytes(
        &mut out,
        "é😀z",
        &encode_wide(&[(1, 0), (0, 17), (3, 200), (1, 17), (4, 17)]),
    );
    assert_eq!(out, vec![(6..7, kw)]);
}

#[test]
fn utf16_cursor_handles_repeated_mid_surrogate_offsets_without_rescanning_prefix() {
    let prefix = 8_192usize;
    let mut src = "a".repeat(prefix);
    src.push_str("😀b");

    let mut cursor = Utf16Cursor { src: &src, byte: 0, unit: 0 };
    assert_eq!(cursor.byte_at(0), 0);
    assert_eq!((cursor.byte, cursor.unit), (0, 0));

    assert_eq!(cursor.byte_at(prefix + 1), prefix + 4);
    assert_eq!((cursor.byte, cursor.unit), (prefix + 4, prefix + 2));

    for _ in 0..8_192 {
        assert_eq!(cursor.byte_at(prefix + 1), prefix + 4);
        assert_eq!((cursor.byte, cursor.unit), (prefix + 4, prefix + 2));
    }

    for offset in [0, 1, prefix, prefix + 2] {
        assert_eq!(cursor.byte_at(offset), prefix + 4);
        assert_eq!((cursor.byte, cursor.unit), (prefix + 4, prefix + 2));
    }

    assert_eq!(cursor.byte_at(prefix + 3), prefix + 5);
    assert_eq!((cursor.byte, cursor.unit), (prefix + 5, prefix + 3));
    assert_eq!(cursor.byte_at(prefix + 100), prefix + 5);
    assert_eq!(cursor.byte_at(0), prefix + 5);
    assert_eq!((cursor.byte, cursor.unit), (prefix + 5, prefix + 3));

    let repeated = vec![((prefix + 1) as u32, 17u32); 8_192];
    let mut out = Vec::new();
    push_runs_bytes(&mut out, &src, &encode_wide(&repeated));
    assert_eq!(out, vec![(0..prefix + 4, Token(17))]);
}

#[test]
fn decode_line_tokens_clamps_non_monotonic_wide_and_compact_records() {
    let kw = Token(17);
    let comment = Token(4);

    let ascii = "abcdef";
    let ascii_wide = encode_wide(&[
        (2, 17),
        (1, 4),
        (4, 0),
        (2, 17),
        (5, 200),
        (3, 4),
        (10, 4),
        (0, 17),
    ]);
    let ascii_compact = encode_compact(&[
        (2, 17),
        (1, 4),
        (4, 0),
        (2, 17),
        (5, 200),
        (3, 4),
        (10, 4),
        (0, 17),
    ]);
    let expected_ascii = vec![(0..2, kw), (5..6, comment)];

    let mut out = Vec::new();
    HighlightSession::decode_line_tokens_for_test(&mut out, ascii, ascii.len(), &ascii_wide, true);
    assert_eq!(out, expected_ascii);

    out.clear();
    HighlightSession::decode_line_tokens_for_test(
        &mut out,
        ascii,
        ascii.len(),
        &ascii_compact,
        false,
    );
    assert_eq!(out, expected_ascii);

    let non_ascii = "é😀z";
    let utf16_len = non_ascii.encode_utf16().count();
    assert_eq!(utf16_len, 4);

    let non_ascii_wide = encode_wide(&[
        (1, 17),
        (0, 4),
        (2, 4),
        (2, 17),
        (1, 4),
        (10, 17),
        (0, 4),
    ]);
    let non_ascii_compact = encode_compact(&[
        (1, 17),
        (0, 4),
        (2, 4),
        (2, 17),
        (1, 4),
        (10, 17),
        (0, 4),
    ]);
    let expected_non_ascii = vec![(0..2, kw), (2..6, comment), (6..7, kw)];

    out.clear();
    HighlightSession::decode_line_tokens_for_test(
        &mut out,
        non_ascii,
        utf16_len,
        &non_ascii_wide,
        true,
    );
    assert_eq!(out, expected_non_ascii);

    out.clear();
    HighlightSession::decode_line_tokens_for_test(
        &mut out,
        non_ascii,
        utf16_len,
        &non_ascii_compact,
        false,
    );
    assert_eq!(out, expected_non_ascii);

    let skip_wide = encode_wide(&[(1, 0), (0, 17), (3, 200), (1, 17), (4, 17)]);
    let skip_compact = encode_compact(&[(1, 0), (0, 17), (3, 200), (1, 17), (4, 17)]);

    out.clear();
    HighlightSession::decode_line_tokens_for_test(&mut out, non_ascii, utf16_len, &skip_wide, true);
    assert_eq!(out, vec![(6..7, kw)]);

    out.clear();
    HighlightSession::decode_line_tokens_for_test(
        &mut out,
        non_ascii,
        utf16_len,
        &skip_compact,
        false,
    );
    assert_eq!(out, vec![(6..7, kw)]);
}

#[test]
fn env_char_at_rejects_wrapping_pointer_and_length_pairs() {
    let mut mem = "a\u{200c}".as_bytes().to_vec();
    assert_eq!(env::is_id_start(&mut mem, 0, 1), 1);
    assert_eq!(env::is_id_continue(&mut mem, 0, 1), 1);
    assert_eq!(env::is_id_start(&mut mem, 1, 3), 0);
    assert_eq!(env::is_id_continue(&mut mem, 1, 3), 1);

    for (ptr, len) in [
        (-1, 1),
        (-1, 2),
        (-1, -1),
        (i32::MIN, i32::MIN),
        (i32::MIN, -1),
        (i32::MAX, i32::MAX),
        (1, -1),
        (0, -1),
        (0, 0),
        (0, 5),
        (4, 1),
    ] {
        assert_eq!(env::is_id_start(&mut mem, ptr, len), 0, "ptr={ptr} len={len}");
        assert_eq!(env::is_id_continue(&mut mem, ptr, len), 0, "ptr={ptr} len={len}");
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
fn assert_traps(f: impl FnOnce()) {
    let err = catch_unwind(AssertUnwindSafe(f)).expect_err("expected wasm trap");
    let msg = err
        .downcast_ref::<&'static str>()
        .copied()
        .or_else(|| err.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("");
    assert_eq!(msg, "highlights: wasm trap");
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
#[test]
fn native_rt_traps_on_overflowing_offsets_and_invalid_lang_ids() {
    let mut wasm = Wasm::new_patched();
    let mem_len = wasm.mem.len() as i32;

    assert_traps(|| {
        let _ = wasm.ld8u(1, u64::MAX);
    });
    assert_traps(|| {
        let _ = wasm.ld8u(-1, u64::MAX);
    });
    assert_traps(|| {
        let _ = wasm.ld8u(0, u64::MAX);
    });
    assert_traps(|| {
        let _ = wasm.ld32(0, (usize::MAX - 2) as u64);
    });
    assert_traps(|| {
        let _ = wasm.ld128(0, (usize::MAX - 8) as u64);
    });

    assert_traps(|| {
        wasm.st8(1, u64::MAX, 0xaa);
    });
    assert_traps(|| {
        wasm.st8(0, u64::MAX, 0xaa);
    });
    assert_traps(|| {
        wasm.st64(0, (usize::MAX - 4) as u64, 1);
    });

    wasm.copy(mem_len, 0, 0);
    wasm.fill(mem_len, 0x55, 0);

    assert_traps(|| {
        wasm.copy(-1, 0, 1);
    });
    assert_traps(|| {
        wasm.copy(0, -1, 1);
    });
    assert_traps(|| {
        wasm.copy(-1, -1, 1);
    });
    assert_traps(|| {
        wasm.copy(0, 0, -1);
    });
    assert_traps(|| {
        wasm.copy(mem_len + 1, 0, 0);
    });
    assert_traps(|| {
        wasm.fill(-1, 0x55, 1);
    });
    assert_traps(|| {
        wasm.fill(0, 0x55, -1);
    });
    assert_traps(|| {
        wasm.fill(mem_len + 1, 0x55, 0);
    });

    assert_traps(|| {
        let _ = wasm.highlight_records(Lang::PLAIN, "let x = 1;");
    });
    assert_traps(|| {
        let _ = wasm.highlight_records(Lang::BLOOD, "let x = 1;");
    });
    assert_traps(|| {
        let _ = wasm.highlight_records(Lang::AUTO, "let x = 1;");
    });
    assert_traps(|| {
        let _ = wasm.highlight_records(Lang(langs::NAME_COUNT as u8), "let x = 1;");
    });

    let rust = Lang::from_name("rust").unwrap();
    assert!(!wasm.highlight_records(rust, "fn main() {}").is_empty());
}
