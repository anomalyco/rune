//! Unit tests for coalesced `LineChange` spans across CRLF batches, binary-searched `PlainDoc`
//! byte lookup, and compaction replacement gating.

use std::ops::Range;

use crate::Lang;

use super::auto_doc::AutoDoc;
use super::edit::{PlainDoc, push_coalesced_line_change};
use super::{
    EditError, EditReport, Engine, HighlightSession, LineBytePos, LineChange, LineEnding,
    SessionEdit, Utf16Pos, can_replace_compacted_live, init_engine,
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
