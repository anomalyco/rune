//! Windows IMM32/TSF `WM_IME_COMPOSITION` preedit update gating, clause parsing, and UTF-16
//! caret offset tests (#5049).

use crate::edit::{Clause, Ime, ImeText};
use crate::TextEdit;

use super::{
    WINDOWS_GCS_COMPATTR, WINDOWS_GCS_COMPCLAUSE, WINDOWS_GCS_COMPSTR, WINDOWS_GCS_CURSORPOS,
    WINDOWS_LANG_KOREAN, apply_windows_commit, apply_windows_confirm_reconvert,
    apply_windows_sync, clear_windows_composition, confirm_reconvert_range,
    decode_windows_utf16le, document_feed_spliced, parse_windows_clauses, reconvert_utf16_range,
    take_windows_composition, utf16_to_utf8_ceil, utf16_to_utf8_floor,
    windows_composition_has_preedit_update, windows_cursor_byte, windows_preedit_cursor,
    windows_should_query_cursor,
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

#[test]
fn reconvert_utf16_range_keeps_collapsed_caret_and_preserves_selection_round_trip() {
    let sentence = "可是新的化的位置跟我原本有問題啊";
    assert_eq!(&sentence[12..15], "化");
    let collapsed = ImeText { text: sentence.into(), start: 0, selection: 12..12 };
    assert_eq!(reconvert_utf16_range(&collapsed, false), (4, 0));
    assert_eq!(reconvert_utf16_range(&collapsed, true), (4, 0));

    // Collapsed caret inside an ASCII word stays collapsed instead of expanding via `word_at`.
    let ascii = ImeText { text: "hello world".into(), start: 0, selection: 2..2 };
    assert_eq!(ascii.word_at(2), 0..5);
    assert_eq!(reconvert_utf16_range(&ascii, false), (2, 0));

    // Non-empty selection and emoji surrogate pair round-trip remain intact.
    let mixed = ImeText { text: "a😀漢字🎉b".into(), start: 4, selection: 5..11 };
    let (start_u16, len_u16) = reconvert_utf16_range(&mixed, false);
    assert_eq!((start_u16, len_u16), (3, 2));
    assert_eq!(
        confirm_reconvert_range(&mixed.text, mixed.start, start_u16 * 2, len_u16),
        Some(9..15),
    );
    assert_eq!(reconvert_utf16_range(&mixed, true), (5, 0));

    let after_emoji = ImeText { text: "a😀漢字🎉b".into(), start: 0, selection: 5..5 };
    assert_eq!(reconvert_utf16_range(&after_emoji, false), (3, 0));
    assert_eq!(reconvert_utf16_range(&after_emoji, true), (3, 0));
}

#[test]
fn document_feed_spliced_inserts_or_replaces_active_preedit_mid_field() {
    let base = ImeText {
        text: "可是新的化的位置跟我原本有問題啊".into(),
        start: 0,
        selection: 12..12,
    };
    let want_insert: Vec<u16> = "可是新的話化的位置跟我原本有問題啊".encode_utf16().collect();
    assert_eq!(document_feed_spliced(&base, Some("話"), None), (want_insert, (4, 1), (4, 1)));

    let replace_base = ImeText { text: base.text.clone(), start: 0, selection: 12..15 };
    let want_replace: Vec<u16> = "可是新的話的位置跟我原本有問題啊".encode_utf16().collect();
    assert_eq!(
        document_feed_spliced(&replace_base, Some("話"), None),
        (want_replace, (4, 1), (4, 1)),
    );

    let mixed = ImeText { text: "a😀漢字🎉b".into(), start: 4, selection: 5..11 };
    let want_mixed: Vec<u16> = "a😀🎉X🎉b".encode_utf16().collect();
    assert_eq!(document_feed_spliced(&mixed, Some("🎉X"), None), (want_mixed, (3, 3), (3, 3)));

    let idle_units: Vec<u16> = mixed.text.encode_utf16().collect();
    assert_eq!(document_feed_spliced(&mixed, None, None), (idle_units.clone(), (5, 0), (5, 0)));
    assert_eq!(document_feed_spliced(&mixed, Some(""), None), (idle_units, (5, 0), (5, 0)));

    let unaligned = ImeText { text: "a😀b".into(), start: 0, selection: 2..99 };
    let want_unaligned: Vec<u16> = "ax".encode_utf16().collect();
    assert_eq!(document_feed_spliced(&unaligned, Some("x"), None), (want_unaligned, (1, 1), (1, 1)));

    // Multi-clause target clause encodes relative to the spliced UTF-16 string; OOB falls back.
    let mid = ImeText { text: "ab".into(), start: 0, selection: 1..1 };
    let want_multi: Vec<u16> = "a可是新的化的位置b".encode_utf16().collect();
    assert_eq!(
        document_feed_spliced(&mid, Some("可是新的化的位置"), Some(12..15)),
        (want_multi.clone(), (1, 8), (5, 1)),
    );
    assert_eq!(
        document_feed_spliced(&mid, Some("可是新的化的位置"), Some(99..100)),
        (want_multi, (1, 8), (1, 8)),
    );
    let astral_mid = ImeText { text: "a😀b".into(), start: 0, selection: 5..5 };
    let want_astral: Vec<u16> = "a😀🎉漢b".encode_utf16().collect();
    assert_eq!(
        document_feed_spliced(&astral_mid, Some("🎉漢"), Some(4..7)),
        (want_astral, (3, 3), (5, 1)),
    );
}

#[test]
fn windows_cursor_pos_overrides_targeted_clause_caret_for_non_korean_only() {
    const ATTR_TARGET_CONVERTED: u8 = 1;
    const ATTR_CONVERTED: u8 = 2;
    const LANG_CHINESE: u16 = 0x04;

    let text = "可是新的化的位置";
    let attr = [
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_TARGET_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
        ATTR_CONVERTED,
    ];
    let (decoded, clauses) = parse_windows_clauses(
        &utf16le_bytes(text),
        &u32le_bytes(&[0, 4, 5, 8]),
        &attr,
        |a| a == ATTR_TARGET_CONVERTED,
    )
    .expect("valid zh-TW composition");
    assert_eq!(decoded, text);
    assert_eq!(
        clauses,
        vec![Clause::new(0..12), Clause::new(12..15).target(), Clause::new(15..24)],
    );

    let cursor_byte = windows_cursor_byte(&decoded, LANG_CHINESE, 4);
    assert_eq!(cursor_byte, Some(12));
    let cur = windows_preedit_cursor(Some((12, 15)), &clauses, cursor_byte);
    assert_eq!(cur, Some((12, 12)));

    let mut edit = TextEdit::new("");
    let _ = edit.ime(&Ime::Preedit(decoded, cur, clauses.clone()));
    assert_eq!(edit.preedit(), Some((text, Some((12, 12)))));
    assert_eq!(edit.preedit_target(), Some((12, 15)));

    // `GCS_CURSORPOS` returns a raw UTF-16 offset (not `lParam` flags): 0x2001/0x4001 clamp to end.
    assert_eq!(windows_cursor_byte(text, LANG_CHINESE, 0x2001), Some(text.len()));
    assert_eq!(windows_cursor_byte(text, LANG_CHINESE, 0x4001), Some(text.len()));
    assert_eq!(windows_cursor_byte(text, LANG_CHINESE, 0x6001), Some(text.len()));
    assert_eq!(windows_cursor_byte(text, LANG_CHINESE, -1), None);
    assert_eq!(windows_cursor_byte(text, LANG_CHINESE, -2), None);

    // Non-Korean IMEs query `GCS_CURSORPOS` on attr-only and clause-only updates; Korean skips.
    for flags in [WINDOWS_GCS_COMPATTR, WINDOWS_GCS_COMPCLAUSE, WINDOWS_GCS_COMPATTR | WINDOWS_GCS_COMPCLAUSE] {
        assert!(windows_should_query_cursor(LANG_CHINESE, flags as isize));
        assert!(!windows_should_query_cursor(WINDOWS_LANG_KOREAN, flags as isize));
    }
    assert!(!windows_should_query_cursor(LANG_CHINESE, 0x0800)); // GCS_RESULTSTR only

    // Korean (`0x12`) returns None so `#10118` behavior stays untouched; empty clauses keep winit's cursor.
    assert_eq!(windows_cursor_byte("한", WINDOWS_LANG_KOREAN, 0), None);
    assert_eq!(windows_preedit_cursor(Some((3, 3)), &clauses, None), Some((3, 3)));
    assert_eq!(windows_preedit_cursor(Some((12, 15)), &[], Some(12)), Some((12, 15)));

    // Astral emoji UTF-16 mid-surrogate floors to the scalar start.
    assert_eq!(windows_cursor_byte("a😀b", LANG_CHINESE, 2), Some(1));
    assert_eq!(windows_cursor_byte("a😀b", LANG_CHINESE, 3), Some(5));
}

#[test]
fn take_windows_composition_preserves_clauses_across_clearing_empty_preedit() {
    let tail_clauses = vec![Clause::new(0..3).target(), Clause::new(3..12)];
    let mut slot = Some(("化的位置".to_owned(), tail_clauses.clone(), Some(0)));

    assert_eq!(take_windows_composition(&mut slot, ""), (Vec::new(), None));
    assert!(slot.is_some());
    assert_eq!(take_windows_composition(&mut slot, "化的位置"), (tail_clauses, Some(0)));
    assert!(slot.is_none());

    let mut stale = Some(("舊".to_owned(), vec![Clause::new(0..3)], Some(3)));
    assert_eq!(take_windows_composition(&mut stale, "新"), (Vec::new(), None));
    assert!(stale.is_none());
}

#[test]
fn confirm_reconvert_and_sync_retention_update_state_and_return_truthful_status() {
    let mut text: Option<ImeText> = None;
    let mut select = None;
    assert!(!apply_windows_confirm_reconvert(&mut text, &mut select, 0, 0));
    assert_eq!(select, None);

    text = Some(ImeText { text: "可是新的化的位置".into(), start: 10, selection: 0..0 });
    assert!(!apply_windows_confirm_reconvert(&mut text, &mut select, 1, 1));
    assert!(!apply_windows_confirm_reconvert(&mut text, &mut select, 16, 1));
    assert_eq!(select, None);
    assert_eq!(text.as_ref().unwrap().selection, 0..0);

    // "化" sits at UTF-16 unit 4 (byte offset 8), length 1 -> local 12..15, document 22..25.
    assert!(apply_windows_confirm_reconvert(&mut text, &mut select, 8, 1));
    assert_eq!(select, Some(22..25));
    assert_eq!(text.as_ref().unwrap().selection, 12..15);
    let want: Vec<u16> = "可是新的話的位置".encode_utf16().collect();
    assert_eq!(document_feed_spliced(text.as_ref().unwrap(), Some("話"), None), (want, (4, 1), (4, 1)));

    let mut composing = Some("話".to_owned());
    assert!(!apply_windows_sync(&mut text, &mut composing, true, None));
    assert!(text.is_some() && composing.is_some());

    assert!(apply_windows_sync(&mut text, &mut composing, false, None));
    assert!(text.is_none() && composing.is_none());

    text = Some(ImeText { text: "abc".into(), start: 0, selection: 1..1 });
    assert!(apply_windows_sync(&mut text, &mut composing, true, None));
    assert!(text.is_none());
}

#[test]
fn partial_commit_advances_retained_base_and_confirm_reconvert_offsets() {
    assert_eq!(decode_windows_utf16le(&utf16le_bytes("X")), Some("X".into()));
    assert_eq!(decode_windows_utf16le(&[0x58]), None);

    let mut text = Some(ImeText { text: "ab".into(), start: 0, selection: 1..1 });
    let mut select = Some(1..1);

    // Partial commit of "X" ahead of trailing "Y" advances base without dropping pending select.
    apply_windows_commit(&mut text, "X");
    assert_eq!(text.as_ref().unwrap().text, "aXb");
    assert_eq!(text.as_ref().unwrap().selection, 2..2);
    assert_eq!(select, Some(1..1));

    let want: Vec<u16> = "aXYb".encode_utf16().collect();
    assert_eq!(
        document_feed_spliced(text.as_ref().unwrap(), Some("Y"), None),
        (want, (2, 1), (2, 1)),
    );

    // Subsequent commit of "Y" and reconversion confirm operate on updated "aXYb" offsets.
    apply_windows_commit(&mut text, "Y");
    assert_eq!(text.as_ref().unwrap().text, "aXYb");
    assert_eq!(text.as_ref().unwrap().selection, 3..3);
    assert!(apply_windows_confirm_reconvert(&mut text, &mut select, 2, 2));
    assert_eq!(select, Some(1..3));
    assert_eq!(text.as_ref().unwrap().selection, 1..3);

    // Windowed slice with surrogate-pair commit preserves `start` and local offsets.
    let mut windowed = Some(ImeText { text: "ab".into(), start: 10, selection: 1..2 });
    apply_windows_commit(&mut windowed, "😀");
    assert_eq!(windowed.as_ref().unwrap().text, "a😀");
    assert_eq!(windowed.as_ref().unwrap().selection, 5..5);
    assert!(apply_windows_confirm_reconvert(&mut windowed, &mut select, 2, 2));
    assert_eq!(select, Some(11..15));
    assert_eq!(windowed.as_ref().unwrap().selection, 1..5);
}

#[test]
fn clear_windows_composition_drops_stale_state_on_cancel_but_keeps_queued_commit_select() {
    let sample_clauses = vec![Clause::new(0..3).target()];

    // Genuine cancel (`lparam == 0` / host cancel): clears everything even if armed.
    let mut composing = Some("話".into());
    let mut clauses = Some(("話".into(), sample_clauses.clone(), Some(0)));
    let mut select = Some(12..15);
    let mut select_for_commit = true;
    clear_windows_composition(&mut composing, &mut clauses, &mut select, &mut select_for_commit, false);
    assert_eq!((composing, clauses, select, select_for_commit), (None, None, None, false));

    // `WM_IME_ENDCOMPOSITION` without a queued commit clears stale `clauses` and `select`.
    let mut composing = Some("話".into());
    let mut clauses = Some(("話".into(), sample_clauses.clone(), Some(0)));
    let mut select = Some(12..15);
    let mut select_for_commit = false;
    clear_windows_composition(&mut composing, &mut clauses, &mut select, &mut select_for_commit, true);
    assert_eq!((composing, clauses, select, select_for_commit), (None, None, None, false));

    // `WM_IME_ENDCOMPOSITION` after a queued non-empty `GCS_RESULTSTR` preserves `select`.
    let mut composing = Some("話".into());
    let mut clauses = Some(("話".into(), sample_clauses, Some(0)));
    let mut select = Some(12..15);
    let mut select_for_commit = true;
    clear_windows_composition(&mut composing, &mut clauses, &mut select, &mut select_for_commit, true);
    assert_eq!(composing, None);
    assert_eq!(clauses, None);
    assert_eq!(select, Some(12..15));
    assert!(select_for_commit);
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[test]
fn secure_ancestor_suppresses_ime_area_and_disables_sync_step() {
    use crate::input::host_events::{ImeSync, ime_area_window, ime_sync_step_with};
    use crate::{Cx, Env, Runtime, TextStyle, col, text_input};

    struct State {
        edit: TextEdit,
        secure: bool,
    }

    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    edit.set_caret(5);
    let mut rt = Runtime::new(
        State { edit, secure: false },
        |s: &State, _: &mut Cx<State>| {
            let wrap = if s.secure {
                col().size(240.0, 80.0).secure()
            } else {
                col().size(240.0, 80.0)
            };
            wrap.child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("nested")
                    .size(200.0, 40.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
        },
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut ime = ImeSync::default();
    let enabled_step = ime_sync_step_with(rt.core_mut(), &mut ime, true, false);
    assert!(enabled_step.cursor_area.is_some());
    assert!(ime.is_enabled());
    assert!(ime_area_window(rt.core()).is_some());

    rt.ime(Ime::Preedit("話".into(), Some((0, 0)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.edit.is_composing());
    rt.state.secure = true;
    rt.invalidate();
    rt.frame(0.0);
    assert!(!rt.state.edit.is_secure());
    assert!(rt.core().focused_ime_is_secure());
    assert_eq!(ime_area_window(rt.core()), None);

    // Even with `keep_warm = true`, a secure ancestor disables IME rather than parking it.
    let secure_step = ime_sync_step_with(rt.core_mut(), &mut ime, true, true);
    assert!(!ime.is_enabled());
    assert!(!ime.is_os_associated());
    assert_eq!(secure_step.cursor_area, None);
    assert_eq!(secure_step.set_allowed, Some(false));
}
