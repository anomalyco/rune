//! Unit tests for coalesced `LineChange` spans across CRLF batches, binary-searched `PlainDoc`
//! byte lookup, and compaction replacement gating.

use std::borrow::Cow;
use std::ops::Range;

use crate::Lang;

use super::auto_doc::AutoDoc;
use super::edit::{PlainDoc, ResolvedEdit, merge_resolved_live, push_coalesced_line_change};
use super::{
    COMPACT_MIN_BYTES, CompactFloor, EditError, EditReport, Engine, FreezeState, HighlightSession,
    LineBytePos, LineChange, LineEnding, PendingCursor, SessionEdit, Utf16Pos,
    can_replace_compacted_live, init_engine, should_compact,
};

fn assert_conserving_line_changes(report: &EditReport, ctx: &str) {
    if !report.changed {
        assert!(report.line_changes.is_empty(), "{ctx}: unchanged report had line_changes");
        assert_eq!(report.previous_line_count, report.line_count, "{ctx}: unchanged line_count");
        return;
    }
    assert!(!report.line_changes.is_empty(), "{ctx}: changed report missing line_changes");
    let mut old_sum = 0isize;
    let mut new_sum = 0isize;
    for change in &report.line_changes {
        assert!(
            change.old_lines.start <= change.old_lines.end
                && change.old_lines.end <= report.previous_line_count,
            "{ctx}: invalid old_lines {change:?} (prev={})",
            report.previous_line_count
        );
        assert!(
            change.new_lines.start <= change.new_lines.end
                && change.new_lines.end <= report.line_count,
            "{ctx}: invalid new_lines {change:?} (new={})",
            report.line_count
        );
        old_sum += (change.old_lines.end - change.old_lines.start) as isize;
        new_sum += (change.new_lines.end - change.new_lines.start) as isize;
    }
    for pair in report.line_changes.windows(2) {
        assert!(
            pair[0].old_lines.end < pair[1].old_lines.start,
            "{ctx}: old_lines not strictly separated: {pair:?}"
        );
        assert!(
            pair[0].new_lines.end < pair[1].new_lines.start,
            "{ctx}: new_lines not strictly separated: {pair:?}"
        );
    }
    assert_eq!(
        report.previous_line_count as isize + new_sum - old_sum,
        report.line_count as isize,
        "{ctx}: line count not conserved: {report:?}"
    );
}

#[test]
fn plain_auto_and_live_produce_identical_conserving_line_changes_across_crlf_batches() {
    type RawEdit<'a> = (usize, usize, usize, usize, &'a str);
    let c_lang = Lang::from_name("c").expect("registered C language");

    let cases: &[(&str, &str, &[RawEdit<'_>])] = &[
        ("single_del_between_cr_lf", "a\rX\nb", &[(1, 0, 1, 1, "")]),
        ("single_ins_lf_after_cr", "a\rb", &[(1, 0, 1, 0, "\n")]),
        ("single_replace_with_lf", "a\rX\nb", &[(1, 0, 1, 1, "\n")]),
        ("single_replace_with_lf_text", "a\rX\nb", &[(1, 0, 1, 1, "\na")]),
        ("single_replace_with_cr", "a\rX\nb", &[(1, 0, 1, 1, "\r")]),
        ("single_replace_with_lf_cr", "a\rX\nb", &[(1, 0, 1, 1, "\n\r")]),
        ("forward_cr_before_lf", "a\nb", &[(0, 1, 0, 1, "\r")]),
        ("batch_edit_line0_and_del_middle", "z\rX\nb", &[(0, 0, 0, 1, "a"), (1, 0, 1, 1, "")]),
        ("batch_clear_line0_and_del_middle", "a\rX\nb", &[(0, 0, 0, 1, ""), (1, 0, 1, 1, "")]),
        ("batch_reverse_order", "z\rX\nb", &[(1, 0, 1, 1, ""), (0, 0, 0, 1, "a")]),
        ("batch_grow_line0_and_del_middle", "z\rX\nb", &[(0, 0, 0, 1, "a\nb"), (1, 0, 1, 1, "")]),
        ("batch_grow_line0_and_ins_lf", "z\rb", &[(0, 0, 0, 1, "a\nb"), (1, 0, 1, 0, "\n")]),
        ("batch_edit_line0_and_ins_lf_text", "z\rX\nb", &[(0, 0, 0, 1, "a"), (1, 0, 1, 1, "\ny")]),
        (
            "batch_edit_line0_del_middle_and_tail",
            "z\rX\nb",
            &[(0, 0, 0, 1, "a"), (1, 0, 1, 1, ""), (2, 0, 2, 1, "c")],
        ),
        (
            "batch_multi_crlf_coalesce",
            "a\rX\nb\rY\nc",
            &[(1, 0, 1, 1, ""), (3, 0, 3, 1, "")],
        ),
        (
            "batch_multi_crlf_with_gap_edits",
            "a\rX\nb\rY\nc",
            &[(0, 0, 0, 1, "A"), (1, 0, 1, 1, ""), (2, 0, 2, 1, "B"), (3, 0, 3, 1, "")],
        ),
        (
            "batch_disjoint_crlf_coalesce",
            "a\rX\nb\np\nc\rY\nd",
            &[(1, 0, 1, 1, ""), (5, 0, 5, 1, "")],
        ),
        (
            "batch_disjoint_crlf_reverse",
            "a\rX\nb\np\nc\rY\nd",
            &[(5, 0, 5, 1, ""), (1, 0, 1, 1, "")],
        ),
        ("multiline_span_bridging_cr_lf", "a\rX\nY\nc", &[(1, 0, 2, 1, "")]),
        ("double_cr_adjacent_deletes", "a\rX\rY\nc", &[(1, 0, 1, 1, ""), (2, 0, 2, 1, "")]),
        ("adjacent_non_cr_multiline", "a\nb\nc", &[(0, 0, 0, 1, "A\n1"), (1, 0, 1, 1, "B\n2")]),
        (
            "same_line_merge_then_crlf",
            "z1\rX\nb",
            &[(0, 0, 0, 1, "a"), (0, 1, 0, 2, "2"), (1, 0, 1, 1, "")],
        ),
        ("trailing_cr_ins_lf", "a\r", &[(1, 0, 1, 0, "\n")]),
        ("noop_between_cr_lf", "a\rX\nb", &[(1, 0, 1, 1, "X")]),
        ("utf8_del_between_cr_lf", "é\r🎉\nβ", &[(1, 0, 1, "🎉".len(), "")]),
        (
            "utf8_batch_line0_and_del_middle",
            "é\r🎉\nβ",
            &[(0, 0, 0, "é".len(), "α"), (1, 0, 1, "🎉".len(), "")],
        ),
    ];

    for &(label, initial, raw_edits) in cases {
        let edits: Vec<SessionEdit<'_>> = raw_edits
            .iter()
            .map(|&(sl, sc, el, ec, text)| {
                SessionEdit::from_line_bytes(LineBytePos::new(sl, sc), LineBytePos::new(el, ec), text)
            })
            .collect();

        let mut plain = HighlightSession::new(Lang::PLAIN, initial);
        let mut auto = HighlightSession::new(Lang::AUTO, initial);
        let mut live = HighlightSession::new(c_lang, initial);
        auto.flush();
        live.flush();

        let rep_plain = plain.apply_edits(&edits).expect(label);
        let rep_auto = auto.apply_edits(&edits).expect(label);
        let rep_live = live.apply_edits(&edits).expect(label);

        assert_conserving_line_changes(&rep_plain, &format!("{label}/plain"));
        assert_conserving_line_changes(&rep_auto, &format!("{label}/auto"));
        assert_conserving_line_changes(&rep_live, &format!("{label}/live"));

        assert_eq!(rep_plain.changed, rep_live.changed, "{label}: plain vs live changed");
        assert_eq!(rep_auto.changed, rep_live.changed, "{label}: auto vs live changed");
        assert_eq!(rep_plain.line_count, rep_live.line_count, "{label}: plain vs live line_count");
        assert_eq!(rep_auto.line_count, rep_live.line_count, "{label}: auto vs live line_count");
        assert_eq!(
            rep_plain.line_changes, rep_live.line_changes,
            "{label}: plain vs live line_changes"
        );
        assert_eq!(
            rep_auto.line_changes, rep_live.line_changes,
            "{label}: auto vs live line_changes"
        );

        let want_text = live.text();
        assert_eq!(plain.text(), want_text, "{label}: plain text");
        assert_eq!(auto.text(), want_text, "{label}: auto text");
        assert_eq!(plain.byte_len(), want_text.len(), "{label}: plain byte_len");
        assert_eq!(auto.byte_len(), want_text.len(), "{label}: auto byte_len");

        let mut fresh = HighlightSession::new(c_lang, &want_text);
        fresh.flush();
        auto.flush();
        live.flush();
        assert_eq!(live.line_count(), fresh.line_count(), "{label}: fresh line_count");
        for line in 0..fresh.line_count() {
            let eol = fresh.line_ending(line);
            assert_eq!(plain.line_ending(line), eol, "{label}: plain eol[{line}]");
            assert_eq!(auto.line_ending(line), eol, "{label}: auto eol[{line}]");
            assert_eq!(live.line_ending(line), eol, "{label}: live eol[{line}]");
        }
    }

    // Verify UTF-16 batch coalescing on a non-BMP scalar (2 UTF-16 code units).
    let utf16_edits = [
        SessionEdit::from_utf16(Utf16Pos::new(0, 0), Utf16Pos::new(0, 1), "α"),
        SessionEdit::from_utf16(Utf16Pos::new(1, 0), Utf16Pos::new(1, 2), ""),
    ];
    let mut plain = HighlightSession::new(Lang::PLAIN, "é\r🎉\nβ");
    let mut auto = HighlightSession::new(Lang::AUTO, "é\r🎉\nβ");
    let mut live = HighlightSession::new(c_lang, "é\r🎉\nβ");
    auto.flush();
    live.flush();
    let rp = plain.apply_edits(&utf16_edits).expect("utf16 plain");
    let ra = auto.apply_edits(&utf16_edits).expect("utf16 auto");
    let rl = live.apply_edits(&utf16_edits).expect("utf16 live");
    assert_eq!(rp.line_changes, vec![LineChange { old_lines: 0..2, new_lines: 0..1 }]);
    assert_eq!(ra.line_changes, rl.line_changes);
    assert_eq!(rp.line_changes, rl.line_changes);

    // Direct coalescing helper invariants (disjoint, adjacent, and overlapping widened spans).
    let mut merged = Vec::new();
    push_coalesced_line_change(&mut merged, 0..1, 0..2);
    push_coalesced_line_change(&mut merged, 0..2, 1..2);
    push_coalesced_line_change(&mut merged, 2..3, 2..4);
    push_coalesced_line_change(&mut merged, 5..6, 6..7);
    assert_eq!(
        merged,
        vec![
            LineChange { old_lines: 0..3, new_lines: 0..4 },
            LineChange { old_lines: 5..6, new_lines: 6..7 },
        ]
    );
}

#[test]
fn plain_streaming_byte_edits_preserve_crlf_utf8_bounds_and_logarithmic_lookup() {
    let empty = PlainDoc::new("");
    assert_eq!(empty.line_of_byte(0), 0);
    assert_eq!(empty.line_of_byte(16), 0);

    let mixed = PlainDoc::new("a\r\nb\nc\rd");
    let expected_mixed = [0, 0, 0, 1, 1, 2, 2, 3, 3, 3];
    for (offset, &want_line) in expected_mixed.iter().enumerate() {
        assert_eq!(mixed.line_of_byte(offset), want_line, "mixed offset {offset}");
    }

    let utf8_doc = PlainDoc::new("é\r\n🎉\nz");
    let expected_utf8 = [0, 0, 0, 0, 1, 1, 1, 1, 1, 2, 2];
    for (offset, &want_line) in expected_utf8.iter().enumerate() {
        assert_eq!(utf8_doc.line_of_byte(offset), want_line, "utf8 offset {offset}");
    }

    // Bounds, inverted ranges, and UTF-8 scalar boundary validation leave the session untouched.
    let mut session = HighlightSession::new(Lang::PLAIN, "é\r\n🎉\nz");
    let total = session.byte_len();
    assert_eq!(
        session.apply_byte_edit(0..total + 1, "x"),
        Err(EditError::ByteOutOfBounds { offset: total + 1, len: total })
    );
    assert_eq!(session.apply_byte_edit(Range { start: 3, end: 2 }, "x"), Err(EditError::InvertedRange));
    assert_eq!(
        session.apply_byte_edit(1..2, "x"),
        Err(EditError::InvalidCharBoundary { offset: 1 })
    );
    assert_eq!(
        session.apply_byte_edit(0..1, "x"),
        Err(EditError::InvalidCharBoundary { offset: 1 })
    );
    assert_eq!(
        session.apply_byte_edit(1..5, "x"),
        Err(EditError::InvalidCharBoundary { offset: 1 })
    );
    assert_eq!(
        session.apply_byte_edit(4..6, "x"),
        Err(EditError::InvalidCharBoundary { offset: 6 })
    );
    assert_eq!(session.revision(), 0);
    assert_eq!(session.text(), "é\r\n🎉\nz");

    // Mid-CRLF edits and CR+LF coalescing on "a\r\nb".
    let mid_cases: &[(Range<usize>, &str, &str, &[LineEnding])] = &[
        (2..2, "", "a\r\nb", &[LineEnding::Crlf, LineEnding::None]),
        (2..2, "X", "a\rX\nb", &[LineEnding::Cr, LineEnding::Lf, LineEnding::None]),
        (1..2, "", "a\nb", &[LineEnding::Lf, LineEnding::None]),
        (2..3, "", "a\rb", &[LineEnding::Cr, LineEnding::None]),
        (0..2, "Z", "Z\nb", &[LineEnding::Lf, LineEnding::None]),
        (2..4, "Z", "a\rZ", &[LineEnding::Cr, LineEnding::None]),
        (1..3, "", "ab", &[LineEnding::None]),
    ];
    for (range, repl, want_text, want_endings) in mid_cases {
        let mut s = HighlightSession::new(Lang::PLAIN, "a\r\nb");
        let rep = s.apply_byte_edit(range.clone(), repl).expect("mid-crlf edit");
        assert_conserving_line_changes(&rep, &format!("mid {range:?} -> {repl:?}"));
        assert_eq!(rep.changed, *want_text != "a\r\nb");
        assert_eq!(s.text(), *want_text);
        assert_eq!(s.line_count(), want_endings.len());
        for (i, &eol) in want_endings.iter().enumerate() {
            assert_eq!(s.line_ending(i), Some(eol), "mid {range:?} eol[{i}]");
        }
    }

    // Large multi-line PlainDoc binary-search lookup matches exact byte offsets on every line.
    let line_pairs = 4_096usize;
    let mut big = String::with_capacity(line_pairs * 24);
    for i in 0..line_pairs {
        big.push_str("row-");
        big.push_str(&i.to_string());
        big.push_str(if i % 2 == 0 { "\r\n" } else { "\n" });
    }
    let big_doc = PlainDoc::new(&big);
    assert_eq!(big_doc.lines.len(), line_pairs + 1);
    for (idx, line) in big_doc.lines.iter().enumerate() {
        assert_eq!(big_doc.line_of_byte(line.start), idx);
        assert_eq!(big_doc.line_of_byte(line.end), idx);
        if line.ending == LineEnding::Crlf {
            assert_eq!(big_doc.line_of_byte(line.end + 1), idx);
        }
    }
    assert_eq!(big_doc.line_of_byte(big.len()), line_pairs);
    assert_eq!(big_doc.line_of_byte(usize::MAX), line_pairs);

    // Streaming byte edits at tail and mid-CRLF boundary keep offsets and line counts exact.
    let mut stream = HighlightSession::new(Lang::PLAIN, &big);
    for step in 0..32usize {
        let end = stream.byte_len();
        let chunk = match step % 3 {
            0 => "tail-é\r",
            1 => "\n🎉\r\n",
            _ => "ok\n",
        };
        let rep = stream.apply_byte_edit(end..end, chunk).expect("stream append");
        assert_conserving_line_changes(&rep, &format!("stream append {step}"));
        big.push_str(chunk);
    }
    // Split and immediately rejoin the CRLF terminator of line 0.
    let mid_zero = stream.line_byte_len(0).expect("line 0") + 1;
    let split = stream.apply_byte_edit(mid_zero..mid_zero, "X").expect("split crlf");
    assert_conserving_line_changes(&split, "split crlf");
    assert_eq!(stream.line_ending(0), Some(LineEnding::Cr));
    let join = stream.apply_byte_edit(mid_zero..mid_zero + 1, "").expect("join crlf");
    assert_conserving_line_changes(&join, "join crlf");
    assert_eq!(stream.line_ending(0), Some(LineEnding::Crlf));
    assert_eq!(stream.text(), big);
    assert_eq!(stream.byte_len(), big.len());
    assert_eq!(stream.line_byte_offset(stream.line_count() - 1), Some(big.len()));
}

#[test]
fn compaction_replacement_guard_rejects_faulted_and_non_live_engines() {
    let c_lang = Lang::from_name("c").expect("registered C language");
    let non_live = [
        ("faulted", Engine::Faulted),
        ("evicted", Engine::Evicted),
        ("plain", Engine::Plain(PlainDoc::new("hello\n"))),
        ("auto", Engine::Auto(AutoDoc::new("hello\n"))),
    ];
    for (label, engine) in &non_live {
        for cap in [0usize, 1, 64 * 1024, usize::MAX] {
            assert!(!can_replace_compacted_live(engine, cap), "{label} accepted at cap {cap}");
        }
    }

    let mut frozen = HighlightSession::new(c_lang, "int x = 1;\n");
    frozen.flush();
    let froze = frozen.freeze_if_ready();
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    assert!(froze, "expected small settled live session to freeze");
    if froze {
        assert!(!can_replace_compacted_live(&frozen.engine, usize::MAX));
    }

    let fresh_live = init_engine(c_lang, "int x = 1;\n");
    if let Engine::Live { wasm, .. } = &fresh_live {
        let cap = wasm.memory_bytes();
        assert!(cap > 0, "live engine should report positive linear memory capacity");
        assert!(!can_replace_compacted_live(&fresh_live, 0));
        assert!(!can_replace_compacted_live(&fresh_live, cap - 1));
        assert!(!can_replace_compacted_live(&fresh_live, cap));
        assert!(can_replace_compacted_live(&fresh_live, cap + 1));
        assert!(can_replace_compacted_live(&fresh_live, usize::MAX));
    } else {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        panic!("expected Engine::Live for C on native target");
    }

    // HighlightSession::compact returns false without bumping revision on non-live or minimal live.
    let mut live_session = HighlightSession::new(c_lang, "int x = 1;\n");
    assert!(!live_session.compact());
    assert_eq!(live_session.revision(), 0);
    assert!(!live_session.is_faulted());
    assert_eq!(live_session.text(), "int x = 1;\n");

    let mut plain_session = HighlightSession::new(Lang::PLAIN, "hello\n");
    assert!(!plain_session.compact());
    plain_session.evict();
    assert!(plain_session.is_evicted());
    assert!(!plain_session.compact());

    let mut auto_session = HighlightSession::new(Lang::AUTO, "hello\n");
    assert!(!auto_session.compact());
    auto_session.engine = Engine::Faulted;
    assert!(!auto_session.compact());
}

#[test]
fn edit_compaction_guard_preserves_live_engine_and_rebases_floor_on_rejection() {
    let c_lang = Lang::from_name("c").expect("registered C language");
    let mut session = HighlightSession::new(c_lang, "int x = 1;\n");
    session.flush();
    let sentinel_floor = CompactFloor::Initial { bytes: 999_999 };
    let (orig_ptr, orig_cap) = match &mut session.engine {
        Engine::Live { wasm, compact_floor, .. } => {
            *compact_floor = sentinel_floor;
            (std::ptr::from_ref(wasm.as_ref()), wasm.memory_bytes())
        }
        _ => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            return;
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            panic!("expected Engine::Live for C on native target");
        }
    };
    session.revision = 7;

    let incremental = vec![LineChange { old_lines: 1..2, new_lines: 1..3 }];
    let rejected_non_live = [
        ("faulted", Engine::Faulted),
        ("evicted", Engine::Evicted),
        ("plain", Engine::Plain(PlainDoc::new("int x = 1;\n"))),
        ("auto", Engine::Auto(AutoDoc::new("int x = 1;\n"))),
    ];
    for (label, candidate) in rejected_non_live {
        let rep = session.try_replace_compacted_after_edit(
            candidate,
            orig_cap,
            2,
            3,
            11,
            None,
            incremental.clone(),
        );
        assert_eq!(rep.revision, 7, "{label}: revision");
        assert!(rep.changed, "{label}: changed");
        assert_eq!(rep.previous_line_count, 2, "{label}: previous_line_count");
        assert_eq!(rep.line_count, 3, "{label}: line_count");
        assert!(!rep.pending, "{label}: pending");
        assert_eq!(rep.next_pending_line, None, "{label}: next_pending_line");
        assert_eq!(rep.line_changes, incremental, "{label}: incremental line_changes");
        assert!(!session.is_faulted(), "{label}: must not fault live session");
        match &session.engine {
            Engine::Live { wasm, compact_floor, .. } => {
                assert_eq!(std::ptr::from_ref(wasm.as_ref()), orig_ptr, "{label}: kept live engine");
                assert_eq!(*compact_floor, sentinel_floor, "{label}: floor untouched");
            }
            _ => panic!("{label}: expected live engine to remain installed"),
        }
    }

    // Non-shrinking live candidate (settled): preserve live engine and rebase to Settled floor.
    let same_settled = init_engine(c_lang, "int x = 1;\n");
    let same_cap = match &same_settled {
        Engine::Live { wasm, .. } => wasm.memory_bytes(),
        _ => panic!("expected Engine::Live candidate"),
    };
    let rep = session.try_replace_compacted_after_edit(
        same_settled,
        same_cap,
        2,
        3,
        42,
        None,
        incremental.clone(),
    );
    assert_eq!(rep.line_changes, incremental);
    assert!(!rep.pending);
    assert_eq!(rep.next_pending_line, None);
    let expected_settled =
        CompactFloor::Settled { cap: same_cap, bytes: 42, freeze: FreezeState::Eligible };
    match &session.engine {
        Engine::Live { wasm, compact_floor, .. } => {
            assert_eq!(std::ptr::from_ref(wasm.as_ref()), orig_ptr);
            assert_eq!(*compact_floor, expected_settled);
        }
        _ => panic!("expected live engine after non-shrinking settled candidate"),
    }
    assert!(!should_compact(same_cap, 42, 3, expected_settled, false));

    // Non-shrinking live candidate (pending): preserve live engine and rebase to Initial floor.
    let larger_pending = init_engine(c_lang, "int x = 1;\n");
    let larger_cap = match &larger_pending {
        Engine::Live { wasm, .. } => wasm.memory_bytes(),
        _ => panic!("expected Engine::Live candidate"),
    };
    let cursor = PendingCursor { next_line: 1, mid_line: false, scanned_bytes: 0 };
    let rep = session.try_replace_compacted_after_edit(
        larger_pending,
        larger_cap.saturating_sub(1),
        2,
        3,
        64,
        Some(cursor),
        incremental.clone(),
    );
    assert_eq!(rep.line_changes, incremental);
    assert!(rep.pending);
    assert_eq!(rep.next_pending_line, Some(1));
    match &session.engine {
        Engine::Live { wasm, compact_floor, .. } => {
            assert_eq!(std::ptr::from_ref(wasm.as_ref()), orig_ptr);
            assert_eq!(*compact_floor, CompactFloor::Initial { bytes: 64 });
        }
        _ => panic!("expected live engine after non-shrinking pending candidate"),
    }

    // Strictly-shrinking live candidate: replace engine and emit full-document LineChange span.
    let smaller = init_engine(c_lang, "int y = 2;\nreturn y;\n");
    let (smaller_ptr, smaller_cap, smaller_lc, smaller_pending) = match &smaller {
        Engine::Live { wasm, line_count, pending, .. } => {
            (std::ptr::from_ref(wasm.as_ref()), wasm.memory_bytes(), *line_count, *pending)
        }
        _ => panic!("expected Engine::Live candidate"),
    };
    let rep = session.try_replace_compacted_after_edit(
        smaller,
        smaller_cap + 1,
        5,
        5,
        21,
        None,
        incremental,
    );
    assert_eq!(rep.revision, 7);
    assert!(rep.changed);
    assert_eq!(rep.previous_line_count, 5);
    assert_eq!(rep.line_count, smaller_lc);
    assert_eq!(rep.pending, smaller_pending.is_some());
    assert_eq!(rep.next_pending_line, smaller_pending.map(|c| c.next_line));
    assert_eq!(rep.line_changes, vec![LineChange { old_lines: 0..5, new_lines: 0..smaller_lc }]);
    match &session.engine {
        Engine::Live { wasm, .. } => assert_eq!(std::ptr::from_ref(wasm.as_ref()), smaller_ptr),
        _ => panic!("expected compacted live engine to be installed"),
    }
    assert_eq!(session.text(), "int y = 2;\nreturn y;\n");
}

#[test]
fn paste_then_delete_churn_compacts_via_apply_edit_and_preserves_tokens() {
    let c_lang = Lang::from_name("c").expect("registered C language");
    let kept = "int keep = 1;\nreturn keep;\n";
    let mut session = HighlightSession::new(c_lang, kept);
    session.flush();
    if !matches!(session.engine, Engine::Live { .. }) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        return;
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        panic!("expected Engine::Live for C on native target");
    }

    let paste_lines = 12_288usize;
    let mut row = String::with_capacity(256);
    row.push_str("// ");
    row.push_str(&"a".repeat(252));
    row.push('\n');
    let chunk = row.repeat(paste_lines);
    assert!(chunk.len() > COMPACT_MIN_BYTES);

    let init_rev = session.revision();
    let paste_rep = session
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(1, 0),
            LineBytePos::new(1, 0),
            &chunk,
        ))
        .expect("paste churn");
    assert!(paste_rep.changed);
    assert_eq!(paste_rep.revision, init_rev + 1);
    let peak_mem = session.memory_bytes();
    let peak_lc = session.line_count();
    assert!(
        peak_mem > COMPACT_MIN_BYTES,
        "expected paste to grow past COMPACT_MIN_BYTES ({COMPACT_MIN_BYTES}), got {peak_mem}"
    );
    assert_eq!(peak_lc, 3 + paste_lines);

    let del_rep = session
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(1, 0),
            LineBytePos::new(1 + paste_lines, 0),
            "",
        ))
        .expect("delete churn");
    assert!(del_rep.changed);
    assert_eq!(del_rep.revision, init_rev + 2, "compacting edit must bump revision once");
    assert_eq!(session.revision(), init_rev + 2);
    assert_eq!(del_rep.previous_line_count, peak_lc);
    assert_eq!(del_rep.line_count, 3);
    assert_eq!(del_rep.line_changes, vec![LineChange { old_lines: 0..peak_lc, new_lines: 0..3 }]);
    assert!(
        session.memory_bytes() < peak_mem,
        "expected apply_edit compaction to shrink below {peak_mem}, got {}",
        session.memory_bytes()
    );
    assert!(matches!(session.engine, Engine::Live { .. }));
    assert_eq!(session.text(), kept);

    session.flush();
    let mut fresh = HighlightSession::new(c_lang, kept);
    fresh.flush();
    assert_eq!(session.line_count(), fresh.line_count());
    for line in 0..fresh.line_count() {
        let got = session.line_tokens(line).expect("compacted line tokens");
        let want = fresh.line_tokens(line).expect("fresh line tokens");
        assert_eq!(got.revision, init_rev + 2, "line {line} revision after compaction");
        assert_eq!(want.revision, 0, "fresh line {line} revision");
        assert_eq!(
            (got.status, &got.runs),
            (want.status, &want.runs),
            "line {line} tokens diverged after apply_edit compaction"
        );
    }
}

#[test]
fn live_merge_faults_on_guest_read_failure_instead_of_dropping_gap() {
    let c_lang = Lang::from_name("c").expect("registered C language");
    let make_pair = |prev_ec: usize, next_sc: usize| {
        vec![
            ResolvedEdit {
                sl: 0,
                sc_u16: 0,
                sc_byte: 0,
                el: 0,
                ec_u16: prev_ec,
                ec_byte: prev_ec,
                new_text: Cow::Borrowed("long"),
            },
            ResolvedEdit {
                sl: 0,
                sc_u16: next_sc,
                sc_byte: next_sc,
                el: 0,
                ec_u16: next_sc + 3,
                ec_byte: next_sc + 3,
                new_text: Cow::Borrowed("quux"),
            },
        ]
    };

    // Baseline: valid guest memory merges same-line edits and preserves the untouched gap.
    let mut engine = init_engine(c_lang, "int foo = bar;\n");
    let Engine::Live { wasm, .. } = &mut engine else {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        return;
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        panic!("expected Engine::Live for C on native target");
    };
    let merged = merge_resolved_live(wasm, make_pair(3, 10)).expect("valid gap merge");
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].new_text, "long foo = quux");

    // Out-of-bounds byte slice on the gap must fault rather than silently drop the gap.
    assert_eq!(
        merge_resolved_live(wasm, make_pair(3, 99)).err(),
        Some(EditError::Faulted),
        "out-of-bounds gap slice must fault"
    );

    // Corrupting line 0 in guest memory (invalid UTF-8) must fault instead of dropping the gap.
    let line0_ptr = wasm.live_line_text_ptr(0) as u32 as usize;
    wasm.write_staged(line0_ptr, &[0xFF]);
    assert_eq!(
        merge_resolved_live(wasm, make_pair(3, 10)).err(),
        Some(EditError::Faulted),
        "guest UTF-8 read failure must fault"
    );

    // Mid-char-boundary byte slice on a multi-byte UTF-8 line must also fault.
    let mut utf8_engine = init_engine(c_lang, "int é = bar;\n");
    if let Engine::Live { wasm, .. } = &mut utf8_engine {
        // "int é = bar;" has 'é' spanning bytes 4..6; slicing from byte 5 splits the scalar.
        assert_eq!(
            merge_resolved_live(wasm, make_pair(5, 9)).err(),
            Some(EditError::Faulted),
            "mid-char-boundary gap slice must fault"
        );
    }

    // Corrupting an interior line during a same-length multi-line edit must fault in is_noop_live.
    let mut session = HighlightSession::new(c_lang, "aaa\nbbb\nccc\n");
    session.flush();
    if let Engine::Live { wasm, .. } = &mut session.engine {
        let line1_ptr = wasm.live_line_text_ptr(1) as u32 as usize;
        wasm.write_staged(line1_ptr, &[0xFF]);
    }
    let res = session.apply_edit(SessionEdit::from_line_bytes(
        LineBytePos::new(0, 0),
        LineBytePos::new(2, 3),
        "aaa\nbbb\nccc",
    ));
    assert_eq!(res, Err(EditError::Faulted), "interior line guest read failure must fault");
}
