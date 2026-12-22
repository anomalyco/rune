//! Parity, checkpoint, compaction, and reclamation tests for [`AutoDoc`]'s flat line and run
//! arenas, `O(1)` single-line edit fast path, and 64-line byte-offset checkpoints.

use std::ops::Range;

use crate::auto::{AutoRun, next_line_span};
use crate::{Highlighter, Lang, Token};

use super::AutoDoc;
use super::store::{AutoLine, BLOCK_LINES, LineText, MIN_COMPACT_POOL};
use super::super::edit::ByteLoc;
use super::super::{
    EditError, HighlightSession, LineBytePos, LineChange, LineEnding, LineStatus, SessionEdit,
    SessionPhase, StepBudget, Utf16Pos,
};

fn split_ref(src: &str) -> Vec<(String, LineEnding)> {
    let (bytes, mut out, mut start) = (src.as_bytes(), Vec::new(), 0usize);
    loop {
        let (end, next_start, ending) = next_line_span(bytes, start);
        out.push((src[start..end].to_owned(), ending));
        if ending == LineEnding::None {
            return out;
        }
        start = next_start;
    }
}

fn join_ref(lines: &[(String, LineEnding)]) -> String {
    let mut out = String::new();
    for (text, ending) in lines {
        out.push_str(text);
        out.push_str(ending.as_str());
    }
    out
}

fn ref_line_offset(lines: &[(String, LineEnding)], target: usize) -> usize {
    lines[..target].iter().map(|(t, e)| t.len() + e.len_bytes()).sum()
}

fn ref_locate_byte(
    lines: &[(String, LineEnding)],
    total: usize,
    offset: usize,
) -> Result<(usize, usize, bool), EditError> {
    let mut line_start = 0usize;
    for (idx, (text, ending)) in lines.iter().enumerate() {
        let line_end = line_start + text.len();
        if offset <= line_end {
            let col = offset - line_start;
            return if text.is_char_boundary(col) {
                Ok((idx, col, false))
            } else {
                Err(EditError::InvalidCharBoundary { offset })
            };
        }
        if *ending == LineEnding::Crlf && offset == line_end + 1 {
            return Ok((idx, text.len(), true));
        }
        line_start = line_end + ending.len_bytes();
    }
    Err(EditError::ByteOutOfBounds { offset, len: total })
}

fn loc_key(loc: ByteLoc) -> (usize, usize, bool) {
    match loc {
        ByteLoc::InLine(pos) => (pos.line, pos.byte, false),
        ByteLoc::MidCrlf { line, line_byte_len } => (line, line_byte_len, true),
    }
}

fn apply_ref_batch(
    lines: &[(String, LineEnding)],
    edits: &[(usize, usize, usize, usize, &str)],
) -> Vec<(String, LineEnding)> {
    let mut ranges: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|&(sl, sc, el, ec, repl)| {
            (ref_line_offset(lines, sl) + sc, ref_line_offset(lines, el) + ec, repl)
        })
        .collect();
    ranges.sort_unstable_by_key(|r| std::cmp::Reverse((r.0, r.1)));
    let mut full = join_ref(lines);
    for (a, b, repl) in ranges {
        full.replace_range(a..b, repl);
    }
    split_ref(&full)
}

fn collect_doc_tokens(doc: &AutoDoc) -> Vec<(Range<usize>, Token)> {
    let (mut out, mut line_runs) = (Vec::new(), Vec::new());
    for line in 0..doc.line_count() {
        line_runs.clear();
        assert_eq!(doc.line_tokens_into(line, None, &mut line_runs), Some(LineStatus::Ready));
        let off = doc.line_byte_offset(line).expect("in-bounds line offset");
        out.extend(line_runs.iter().map(|(r, t)| (off + r.start..off + r.end, *t)));
    }
    out
}

fn lb_edit(sl: usize, sc: usize, el: usize, ec: usize, s: &str) -> SessionEdit<'_> {
    SessionEdit::from_line_bytes(LineBytePos::new(sl, sc), LineBytePos::new(el, ec), s)
}

fn flush_all(doc: &mut AutoDoc, rev: u64) {
    let res = doc.flush_through(rev, doc.line_count());
    assert_eq!(res.revision, rev);
    assert!(!res.pending);
}

fn assert_invariants(doc: &AutoDoc, ctx: &str) {
    let (mut base_refs, mut owned, mut runs, mut bytes) = (0usize, 0usize, 0usize, 0usize);
    for (idx, line) in doc.lines.iter().enumerate() {
        match &line.text {
            LineText::Base { off, len } => {
                base_refs += 1;
                assert!(*len > 0 && (*off as usize) + (*len as usize) <= doc.base_text.len(), "{ctx}: base {idx}");
            }
            LineText::Owned(s) => owned += s.len(),
        }
        runs += line.run_len as usize;
        bytes += line.total_bytes();
        if line.run_len > 0 {
            assert!((line.run_off as usize) + (line.run_len as usize) <= doc.run_pool.len(), "{ctx}: run {idx}");
        }
    }
    assert_eq!(doc.base_ref_lines, base_refs, "{ctx}: base_ref_lines");
    assert_eq!(doc.base_ref_lines == 0, doc.base_text.is_empty(), "{ctx}: base_text");
    assert_eq!(doc.owned_text_bytes, owned, "{ctx}: owned_text_bytes");
    assert_eq!(doc.live_runs, runs, "{ctx}: live_runs");
    assert!(doc.run_pool.len() <= doc.live_runs.saturating_mul(2).max(MIN_COMPACT_POOL), "{ctx}: pool bloat");
    assert_eq!(doc.byte_len(), bytes, "{ctx}: byte_len");
    let expected_blocks: Vec<usize> = if bytes == 0 {
        Vec::new()
    } else {
        doc.lines.chunks(BLOCK_LINES).map(|c| c.iter().map(AutoLine::total_bytes).sum::<usize>()).collect()
    };
    assert_eq!(doc.block_bytes, expected_blocks, "{ctx}: block_bytes");
    let mid_bytes = doc.mid_line.as_ref().map_or(0, |m| m.runs.capacity() * size_of::<AutoRun>());
    let expected_mem = doc.lines.capacity() * size_of::<AutoLine>()
        + doc.base_text.len()
        + doc.owned_text_bytes
        + doc.run_pool.capacity() * size_of::<AutoRun>()
        + doc.block_bytes.capacity() * size_of::<usize>()
        + doc.scratch_runs.capacity() * size_of::<AutoRun>()
        + mid_bytes;
    assert_eq!(doc.memory_bytes(), expected_mem, "{ctx}: memory_bytes");
}

fn assert_matches_ref(
    doc: &AutoDoc,
    ref_lines: &[(String, LineEnding)],
    hl: &mut Highlighter,
    check_tokens: bool,
    ctx: &str,
) {
    assert_invariants(doc, ctx);
    let full = join_ref(ref_lines);
    assert_eq!((doc.text(), doc.byte_len(), doc.line_count()), (full.clone(), full.len(), ref_lines.len()), "{ctx}");
    let mut off = 0usize;
    for (idx, (text, ending)) in ref_lines.iter().enumerate() {
        let u16_len: usize = text.chars().map(char::len_utf16).sum();
        assert_eq!(doc.line_str(idx), Some(text.as_str()), "{ctx}: str {idx}");
        assert_eq!(doc.line_ending(idx), Some(*ending), "{ctx}: end {idx}");
        assert_eq!(doc.line_byte_len(idx), Some(text.len()), "{ctx}: len {idx}");
        assert_eq!(doc.line_utf16_len(idx), Some(u16_len), "{ctx}: u16 {idx}");
        assert_eq!(doc.line_byte_offset(idx), Some(off), "{ctx}: off {idx}");
        off += text.len() + ending.len_bytes();
    }
    assert_eq!(doc.line_byte_offset(ref_lines.len()), None, "{ctx}: oob");
    if check_tokens {
        assert_eq!(collect_doc_tokens(doc), hl.highlight(Lang::AUTO, &full), "{ctx}: tokens");
    }
}

fn char_boundaries(s: &str) -> Vec<usize> {
    s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len())).collect()
}

fn next_u64(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn checkpoints_and_locate_byte_pair_cover_block_boundaries_and_utf8() {
    let mut hl = Highlighter::new();
    let endings = ["\n", "\r\n", "\r"];
    for count in [0usize, 1, 63, 64, 65, 128, 1_000] {
        let mut src = String::new();
        for i in 0..count {
            match i % 4 {
                0 => src.push_str(&format!("let v_{i} = {i};")),
                1 => src.push_str(&format!("// é日🎉 line {i}")),
                2 => {}
                _ => src.push_str(&format!("fn f_{i}(x: u32) -> u32 {{ x }}")),
            }
            if i + 1 < count {
                src.push_str(endings[i % endings.len()]);
            }
        }
        let mut doc = AutoDoc::new(&src);
        let ref_lines = split_ref(&src);
        let total = src.len();
        if count <= 128 {
            flush_all(&mut doc, 0);
        }
        assert_matches_ref(&doc, &ref_lines, &mut hl, count <= 128, "boundary");
        let mut probes = vec![0usize, total, total + 1];
        for line in [0usize, 1, 62, 63, 64, 65, 127, 128, count.saturating_sub(1)] {
            if line < ref_lines.len() {
                let s = ref_line_offset(&ref_lines, line);
                let e = s + ref_lines[line].0.len();
                probes.extend([s, s + 1, e.saturating_sub(1), e, e + 1, e + ref_lines[line].1.len_bytes()]);
            }
        }
        for &a in &probes {
            for &b in &probes {
                let got = doc.locate_byte_pair(a, b).map(|(x, y)| (loc_key(x), loc_key(y)));
                let want = ref_locate_byte(&ref_lines, total, a)
                    .and_then(|x| ref_locate_byte(&ref_lines, total, b).map(|y| (x, y)));
                assert_eq!(got, want, "count={count} pair=({a}, {b})");
            }
        }
    }
    let trailing = "ab\r\n".repeat(BLOCK_LINES);
    let doc = AutoDoc::new(&trailing);
    assert_eq!(doc.line_count(), BLOCK_LINES + 1);
    let pair = doc.locate_byte_pair(trailing.len(), trailing.len()).expect("eof");
    assert_eq!((loc_key(pair.0), loc_key(pair.1)), ((BLOCK_LINES, 0, false), (BLOCK_LINES, 0, false)));
    assert_eq!(doc.locate_byte_pair(trailing.len() + 2, 0).err(), Some(EditError::ByteOutOfBounds { offset: trailing.len() + 2, len: trailing.len() }));
}

#[test]
fn single_line_fast_path_multi_edit_same_line_and_crlf_coalescing() {
    let mut hl = Highlighter::new();
    let src = "let a = \"é🎉\";\nlet b = 2;\nlet c = 3;\n";
    let mut doc = AutoDoc::new(src);
    let mut ref_lines = split_ref(src);
    flush_all(&mut doc, 0);

    let orig_ptr = doc.lines.as_ptr();
    let ch = doc.apply_edits(&[lb_edit(0, 4, 0, 5, "alpha"), lb_edit(1, 8, 1, 9, "200")]).expect("batch");
    assert_eq!(doc.lines.as_ptr(), orig_ptr, "fast path must edit lines in place");
    assert_eq!(ch, vec![LineChange { old_lines: 0..2, new_lines: 0..2 }]);
    ref_lines = apply_ref_batch(&ref_lines, &[(0, 4, 0, 5, "alpha"), (1, 8, 1, 9, "200")]);
    flush_all(&mut doc, 1);
    assert_matches_ref(&doc, &ref_lines, &mut hl, true, "adjacent single-line");

    // Two disjoint UTF-16 edits on `let alpha = "é🎉";` (units 4..9 = `alpha`, 14..16 = `🎉`).
    let same_line = [
        SessionEdit::from_utf16(Utf16Pos::new(0, 14), Utf16Pos::new(0, 16), "42"),
        SessionEdit::from_utf16(Utf16Pos::new(0, 4), Utf16Pos::new(0, 9), "x"),
    ];
    let ch = doc.apply_edits(&same_line).expect("same-line utf16");
    assert_eq!(ch, vec![LineChange { old_lines: 0..1, new_lines: 0..1 }]);
    assert_eq!(doc.line_str(0), Some("let x = \"é42\";"));
    flush_all(&mut doc, 2);
    assert_matches_ref(&doc, &split_ref(&doc.text()), &mut hl, true, "same-line utf16");
    assert_eq!(doc.apply_edits(&[lb_edit(0, 1, 0, 1, ""), lb_edit(0, 1, 0, 1, "x")]), Err(EditError::OverlappingEdits));
    assert_eq!(doc.apply_edits(&[lb_edit(0, 0, 0, 3, "let")]), Ok(Vec::new()));

    // Emptying a `Lf` line directly after a `Cr` line coalesces into `Crlf` (single & split edit).
    let batches: &[&[(usize, usize, usize, &str)]] = &[&[(1, 0, 3, "")], &[(1, 0, 1, ""), (1, 1, 3, "")]];
    for &batch in batches {
        let mut cr_doc = AutoDoc::new("a\rfoo\nb");
        flush_all(&mut cr_doc, 0);
        let se: Vec<SessionEdit<'_>> = batch.iter().map(|&(l, a, b, s)| lb_edit(l, a, l, b, s)).collect();
        assert_eq!(cr_doc.apply_edits(&se).expect("cr+lf"), vec![LineChange { old_lines: 0..2, new_lines: 0..1 }]);
        flush_all(&mut cr_doc, 1);
        assert_matches_ref(&cr_doc, &split_ref("a\r\nb"), &mut hl, true, "cr+lf");
    }

    let mut sess = HighlightSession::new(Lang::AUTO, "a\r\nb\nc");
    #[allow(clippy::reversed_empty_ranges)] // intentional inverted range
    let inverted = 3usize..1;
    assert_eq!(sess.apply_byte_edit(inverted, "x"), Err(EditError::InvertedRange));
    let rep = sess.apply_byte_edit(2..2, "Z").expect("mid-crlf");
    assert!(rep.changed && sess.text() == "a\rZ\nb\nc");
}

#[test]
fn reclamation_compaction_delete_all_and_preemption() {
    let mut hl = Highlighter::new();
    let blanks = AutoDoc::new("\n\r\n\r");
    assert_eq!(blanks.base_ref_lines, 0);
    assert!(blanks.base_text.is_empty());
    assert_invariants(&blanks, "all-blanks");

    // Replacing every non-empty line frees `base_text` even when a trailing empty line remains.
    let big = format!("let s = \"{}\";", "a".repeat(32 * 1024));
    let mut doc = AutoDoc::new(&format!("{big}\nlet y = 1;\n"));
    let (init_mem, base_len) = (doc.memory_bytes(), doc.base_text.len());
    assert!(base_len > 32 * 1024 && doc.base_ref_lines == 2);
    assert_eq!(doc.apply_edits(&[lb_edit(0, 0, 0, big.len(), "let s = 0;")]).expect("e0").len(), 1);
    assert_eq!(doc.base_ref_lines, 1);
    assert_eq!(doc.apply_edits(&[lb_edit(1, 0, 1, 10, "let y = 2;")]).expect("e1").len(), 1);
    let owned_after = "let s = 0;".len() + "let y = 2;".len();
    assert!(doc.base_ref_lines == 0 && doc.base_text.is_empty());
    assert_eq!(init_mem - doc.memory_bytes(), base_len - owned_after);
    assert_invariants(&doc, "base reclaimed");

    // Multi-line replacement also frees `base_text`.
    let mut mdoc = AutoDoc::new(&format!("{big}\nlet y = 1;\n"));
    assert_eq!(mdoc.apply_edits(&[lb_edit(0, 0, 1, 10, "let z = 3;")]).expect("ml").len(), 1);
    assert!(mdoc.base_ref_lines == 0 && mdoc.base_text.is_empty());
    assert_invariants(&mdoc, "base reclaimed multiline");

    // Repeated edits compact `run_pool` while shifting untouched lines' run offsets accurately.
    let mut compact_src = String::from("let hot = 0;\n");
    for i in 0..8usize {
        compact_src.push_str(&format!("pub fn keep_{i}(n: u32) -> u32 {{ n + {i} }}\n"));
    }
    let mut cdoc = AutoDoc::new(&compact_src);
    flush_all(&mut cdoc, 0);
    let (mut saw_shrink, mut prev_len) = (false, cdoc.run_pool.len());
    for iter in 1u64..=300 {
        let cur_len = cdoc.line_byte_len(0).expect("line 0");
        assert_eq!(cdoc.apply_edits(&[lb_edit(0, 0, 0, cur_len, &format!("let hot = {iter} + 1;"))]).expect("edit").len(), 1);
        flush_all(&mut cdoc, iter);
        saw_shrink |= cdoc.run_pool.len() < prev_len;
        prev_len = cdoc.run_pool.len();
        assert_invariants(&cdoc, "compaction");
    }
    assert!(saw_shrink, "expected run_pool compaction");
    assert_matches_ref(&cdoc, &split_ref(&cdoc.text()), &mut hl, true, "post-compaction");

    // Delete-all drops all arena buffers to 0 capacity (multi-line & single-line) and supports re-insert.
    for initial in [compact_src.as_str(), "let single = 1 + 2 + 3 + 4;"] {
        let mut d = AutoDoc::new(initial);
        flush_all(&mut d, 0);
        let (before_cap, before_mem) = (d.lines.capacity(), d.memory_bytes());
        let last = d.line_count() - 1;
        let last_len = d.line_byte_len(last).expect("last");
        assert!(!d.apply_edits(&[lb_edit(0, 0, last, last_len, "")]).expect("del").is_empty());
        assert!(d.byte_len() == 0 && d.base_text.is_empty() && d.line_count() == 1);
        assert_eq!((d.run_pool.capacity(), d.scratch_runs.capacity(), d.block_bytes.capacity()), (0, 0, 0));
        assert!(d.lines.capacity() >= 1 && d.lines.capacity() <= before_cap);
        assert_eq!(d.memory_bytes(), d.lines.capacity() * size_of::<AutoLine>());
        assert!(d.memory_bytes() < before_mem);
        assert_eq!(d.apply_edits(&[lb_edit(0, 0, 0, 0, "fn ok() {}")]).expect("ins"), vec![LineChange { old_lines: 0..1, new_lines: 0..1 }]);
        flush_all(&mut d, 1);
        assert_matches_ref(&d, &split_ref("fn ok() {}"), &mut hl, true, "post-reinsert");
    }

    // Sub-line preemption preserves stale tokens below, survives edits below, and clears on edit at/above.
    let mut pdoc = AutoDoc::new("pub fn long_name(alpha: u32, beta: u32) -> u32 { alpha + beta }\nlet tail = 9;\n");
    flush_all(&mut pdoc, 0);
    let mut tail_stale = Vec::new();
    assert_eq!(pdoc.line_tokens_into(1, None, &mut tail_stale), Some(LineStatus::Ready));
    assert_eq!(pdoc.apply_edits(&[lb_edit(0, 7, 0, 16, "wider_name")]).expect("e").len(), 1);
    let s1 = pdoc.step(1, 0..2, StepBudget::new(1, 3));
    assert_eq!(s1.revision, 1);
    assert!(matches!(pdoc.phase(), SessionPhase::Pending { next_line: 0, mid_line: true }));
    let (mut sliced_out, mut kept_out) = (Vec::new(), Vec::new());
    assert_eq!(pdoc.line_tokens_into(0, None, &mut sliced_out), Some(LineStatus::Pending));
    assert_eq!(pdoc.line_tokens_into(1, None, &mut kept_out), Some(LineStatus::Pending));
    assert!(sliced_out.is_empty() && kept_out == tail_stale);
    assert_eq!(pdoc.apply_edits(&[lb_edit(1, 11, 1, 12, "8")]).expect("below").len(), 1);
    assert!(matches!(pdoc.phase(), SessionPhase::Pending { next_line: 0, mid_line: true }));
    let mut rev = 1u64;
    while pdoc.is_pending() {
        rev += 1;
        assert_eq!(pdoc.step(rev, 0..2, StepBudget::new(1, 5)).revision, rev);
        assert_invariants(&pdoc, "mid-line");
    }
    assert_matches_ref(&pdoc, &split_ref(&pdoc.text()), &mut hl, true, "post-preempt");
}

#[test]
fn randomized_multi_edit_sequences_match_reference_and_oneshot() {
    let mut hl = Highlighter::new();
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let init = (0..70).map(|i| format!("let v{i} = {i}; // é{i}")).collect::<Vec<_>>().join("\n");
    let mut doc = AutoDoc::new(&init);
    let mut ref_lines = split_ref(&init);
    let snippets = ["", "x", "let z = 1;", "é🎉", "/* ", " */", "\n", "\r\n", "\r", "a\r\nb"];
    for step_idx in 1u64..=140 {
        let lc = ref_lines.len();
        let sl = (next_u64(&mut rng) as usize) % lc;
        let el = if next_u64(&mut rng) % 3 == 0 {
            (sl + (next_u64(&mut rng) as usize) % 4).min(lc - 1)
        } else {
            sl
        };
        let (sb, eb) = (char_boundaries(&ref_lines[sl].0), char_boundaries(&ref_lines[el].0));
        let (sc, ec_raw) = (sb[(next_u64(&mut rng) as usize) % sb.len()], eb[(next_u64(&mut rng) as usize) % eb.len()]);
        let (sc, ec) = if sl == el && sc > ec_raw { (ec_raw, sc) } else { (sc, ec_raw) };
        let repl = snippets[(next_u64(&mut rng) as usize) % snippets.len()];
        let prev_text = join_ref(&ref_lines);
        let ch = doc.apply_edits(&[lb_edit(sl, sc, el, ec, repl)]).expect("rand edit");
        ref_lines = apply_ref_batch(&ref_lines, &[(sl, sc, el, ec, repl)]);
        assert_eq!(ch.is_empty(), prev_text == join_ref(&ref_lines));
        if step_idx % 4 == 0 {
            flush_all(&mut doc, step_idx);
            assert_matches_ref(&doc, &ref_lines, &mut hl, true, "rand flush");
        } else {
            assert_eq!(doc.step(step_idx, 0..doc.line_count(), StepBudget::new(3, 40)).revision, step_idx);
            assert_matches_ref(&doc, &ref_lines, &mut hl, false, "rand step");
        }
    }
    flush_all(&mut doc, 999);
    assert_matches_ref(&doc, &ref_lines, &mut hl, true, "rand final");
}
