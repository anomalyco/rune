//! Windows IMM32/TSF `WM_IME_COMPOSITION` preedit update gating, clause parsing, and UTF-16
//! caret offset tests (#5049).

use crate::edit::Clause;

use super::{
    WINDOWS_GCS_COMPATTR, WINDOWS_GCS_COMPCLAUSE, WINDOWS_GCS_COMPSTR, WINDOWS_GCS_CURSORPOS,
    parse_windows_clauses, utf16_to_utf8_ceil, utf16_to_utf8_floor,
    windows_composition_has_preedit_update,
};

fn utf16le_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn u32le_bytes(vals: &[u32]) -> Vec<u8> {
    vals.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn wm_ime_composition_preedit_gate_accepts_cursor_attr_clause_and_compstr_only_updates() {
    const GCS_RESULTSTR: u32 = 0x0800;

    assert!(!windows_composition_has_preedit_update(0));
    assert!(!windows_composition_has_preedit_update(GCS_RESULTSTR as isize));

    // Each preedit-affecting flag triggers clause/preedit re-reading even without GCS_COMPSTR.
    assert!(windows_composition_has_preedit_update(WINDOWS_GCS_COMPSTR as isize));
    assert!(windows_composition_has_preedit_update(WINDOWS_GCS_CURSORPOS as isize));
    assert!(windows_composition_has_preedit_update(WINDOWS_GCS_COMPATTR as isize));
    assert!(windows_composition_has_preedit_update(WINDOWS_GCS_COMPCLAUSE as isize));

    // Combined flags (including partial commits alongside GCS_RESULTSTR) also trigger.
    assert!(windows_composition_has_preedit_update(
        (GCS_RESULTSTR | WINDOWS_GCS_CURSORPOS) as isize
    ));
    assert!(windows_composition_has_preedit_update(
        (WINDOWS_GCS_COMPATTR | WINDOWS_GCS_COMPCLAUSE) as isize
    ));
    assert!(windows_composition_has_preedit_update(
        (WINDOWS_GCS_COMPSTR | WINDOWS_GCS_CURSORPOS | WINDOWS_GCS_COMPATTR | WINDOWS_GCS_COMPCLAUSE)
            as isize
    ));
}

#[test]
fn windows_utf16_caret_offsets_handle_surrogate_pairs_cjk_ext_b_and_oob_clamping() {
    // Empty text clamps every offset to 0.
    assert_eq!(utf16_to_utf8_floor("", 0), 0);
    assert_eq!(utf16_to_utf8_floor("", 1), 0);
    assert_eq!(utf16_to_utf8_floor("", usize::MAX), 0);

    // Mixed ASCII + emoji (U+1F600) + BMP CJK + CJK Extension B (U+20000, U+20BB7) + emoji + ASCII
    // UTF-8 byte starts:
    //   'a'@0(1), '😀'@1(4), '漢'@5(3), '𠀀'@8(4), '𠮷'@12(4), '🎉'@16(4), 'b'@20(1), end=21
    // UTF-16 code-unit starts:
    //   'a'@0(1), '😀'@1(2), '漢'@3(1), '𠀀'@4(2), '𠮷'@6(2), '🎉'@8(2), 'b'@10(1), end=11
    let text = "a😀漢𠀀𠮷🎉b";
    let expected_floor = [0, 1, 1, 5, 8, 8, 12, 12, 16, 16, 20, 21, 21];
    let expected_ceil = [0, 1, 5, 5, 8, 12, 12, 16, 16, 20, 20, 21, 21];
    for (u16_off, (&want_floor, &want_ceil)) in
        expected_floor.iter().zip(expected_ceil.iter()).enumerate()
    {
        let floor = utf16_to_utf8_floor(text, u16_off);
        let ceil = utf16_to_utf8_ceil(text, u16_off);
        assert_eq!(floor, want_floor, "floor({u16_off})");
        assert_eq!(ceil, want_ceil, "ceil({u16_off})");
        assert!(text.is_char_boundary(floor));
        assert!(text.is_char_boundary(ceil));
    }
    assert_eq!(utf16_to_utf8_floor(text, usize::MAX), text.len());
    assert_eq!(utf16_to_utf8_ceil(text, usize::MAX), text.len());
}

#[test]
fn windows_cjk_composition_clauses_update_target_and_boundaries_across_surrogate_pairs() {
    const ATTR_CONVERTED: u8 = 2;
    const ATTR_TARGET_CONVERTED: u8 = 1;
    const ATTR_TARGET_NOTCONVERTED: u8 = 3;
    let is_target = |a: u8| a == ATTR_TARGET_CONVERTED || a == ATTR_TARGET_NOTCONVERTED;

    // 1. Multi-clause Japanese composition ("今日は天気", 5 BMP chars = 5 UTF-16 units, 15 UTF-8 bytes)
    // simulating GCS_COMPATTR-only target clause navigation (Left/Right arrow).
    let jp = "今日は天気";
    let jp_comp = utf16le_bytes(jp);
    let jp_clauses = u32le_bytes(&[0, 2, 3, 5]); // "今日" | "は" | "天気"

    let attr_clause_0 = [
        ATTR_TARGET_CONVERTED,
        ATTR_TARGET_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
    ];
    let attr_clause_1 = [
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_TARGET_NOTCONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
    ];
    let attr_clause_2 = [
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_TARGET_CONVERTED,
        ATTR_TARGET_CONVERTED,
    ];

    assert_eq!(
        parse_windows_clauses(&jp_comp, &jp_clauses, &attr_clause_0, is_target),
        Some((
            jp.to_owned(),
            vec![
                Clause::new(0..6).target(),
                Clause::new(6..9),
                Clause::new(9..15),
            ],
        )),
    );
    assert_eq!(
        parse_windows_clauses(&jp_comp, &jp_clauses, &attr_clause_1, is_target),
        Some((
            jp.to_owned(),
            vec![
                Clause::new(0..6),
                Clause::new(6..9).target(),
                Clause::new(9..15),
            ],
        )),
    );
    assert_eq!(
        parse_windows_clauses(&jp_comp, &jp_clauses, &attr_clause_2, is_target),
        Some((
            jp.to_owned(),
            vec![
                Clause::new(0..6),
                Clause::new(6..9),
                Clause::new(9..15).target(),
            ],
        )),
    );

    // 2. Clause-boundary resize (GCS_COMPCLAUSE-only update): "今日は" | "天気".
    let resized_clauses = u32le_bytes(&[0, 3, 5]);
    assert_eq!(
        parse_windows_clauses(&jp_comp, &resized_clauses, &attr_clause_0, is_target),
        Some((
            jp.to_owned(),
            vec![Clause::new(0..9).target(), Clause::new(9..15)],
        )),
    );

    // 3. Surrogate pairs (emoji + CJK Extension B) in clauses + out-of-bounds clause filtering.
    // "a😀漢字𠮷b": UTF-16 units [0..3]="a😀" (0..5), [3..5]="漢字" (5..11), [5..8]="𠮷b" (11..16)
    let astral = "a😀漢字𠮷b";
    let astral_comp = utf16le_bytes(astral);
    let astral_bounds = u32le_bytes(&[0, 3, 5, 8, 99]); // trailing 99 is out of bounds -> dropped
    let astral_attr = [
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_TARGET_CONVERTED,
        ATTR_TARGET_CONVERTED,
        ATTR_TARGET_CONVERTED,
    ];
    assert_eq!(
        parse_windows_clauses(&astral_comp, &astral_bounds, &astral_attr, is_target),
        Some((
            astral.to_owned(),
            vec![
                Clause::new(0..5),
                Clause::new(5..11),
                Clause::new(11..16).target(),
            ],
        )),
    );
}
