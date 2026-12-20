use super::{Clause, IME_TEXT_CONTEXT_BYTES, IME_WINDOW_BYTES, Ime, ImeText, splits_crlf};
use crate::TextEdit;

#[test]
fn empty_secure_and_composing_states() {
    let mut edit = TextEdit::new("");
    let w = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
    assert_eq!(w.text, "");
    assert_eq!(w.start, 0);
    assert_eq!(w.selection, 0..0);

    edit.set_secure(true);
    edit.replace_text("secret\nline");
    assert_eq!(edit.ime_text_window(None, IME_WINDOW_BYTES), None);

    edit.set_secure(false);
    edit.replace_text("dagk\nhell");
    edit.set_caret(4);
    let _ = edit.ime(&Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
    assert_eq!(edit.ime_text_window(None, IME_WINDOW_BYTES), None);
}

#[test]
fn small_multiline_fits_whole_while_ime_text_stays_single_paragraph() {
    let mut edit = TextEdit::new("dagk\nhell");
    edit.set_caret(4);
    let w = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
    assert_eq!(w.text, "dagk\nhell");
    assert_eq!(w.start, 0);
    assert_eq!(w.selection, 4..4);

    // Existing single-paragraph contract for desktop/iOS reconversion is untouched.
    let p = edit.ime_text().unwrap();
    assert_eq!(p.text, "dagk");
    assert_eq!(p.start, 0);
    assert_eq!(p.selection, 4..4);
}

#[test]
fn origin_holds_inside_budget_and_re_centers_without_ping_pong() {
    let doc = "line123456\n".repeat(1200); // 13,200 bytes
    let mut edit = TextEdit::new(&doc);
    edit.set_caret(0);

    let w0 = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
    assert_eq!(w0.start, 0);
    assert_eq!(w0.text.len(), IME_WINDOW_BYTES);

    // Caret moving across hundreds of lines up to (4096 - 512) keeps origin at 0.
    let edge = IME_WINDOW_BYTES - (IME_WINDOW_BYTES / 8);
    for pos in [11, 110, 1100, 2200, edge] {
        edit.set_caret(pos);
        let w = edit.ime_text_window(Some(w0.start), IME_WINDOW_BYTES).unwrap();
        assert_eq!(w.start, 0, "origin should hold at pos={pos}");
        assert_eq!(w.selection, pos..pos);
    }

    // Stepping one byte past the margin re-centers with generous slack on both sides.
    edit.set_caret(edge + 1);
    let w1 = edit.ime_text_window(Some(w0.start), IME_WINDOW_BYTES).unwrap();
    assert!(w1.start > 0);
    assert!(w1.text.len() <= IME_WINDOW_BYTES);
    assert_eq!(w1.start + w1.selection.start, edge + 1);

    // Stepping back immediately must NOT ping-pong back to 0.
    edit.set_caret(edge);
    let w2 = edit.ime_text_window(Some(w1.start), IME_WINDOW_BYTES).unwrap();
    assert_eq!(w2.start, w1.start);
    assert_eq!(w2.start + w2.selection.start, edge);
}

#[test]
fn eof_typing_above_budget_keeps_origin_steady() {
    let mut edit = TextEdit::new(&"a".repeat(5000));
    edit.set_caret(5000);
    let first = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
    let origin = first.start;
    assert!(origin > 0);
    assert_eq!(first.start + first.text.len(), 5000);

    // Appending 1,500 bytes at EOF must keep the exact same origin (no per-keystroke shift).
    for _ in 0..1500 {
        edit.insert("x");
        let w = edit.ime_text_window(Some(origin), IME_WINDOW_BYTES).unwrap();
        assert_eq!(w.start, origin);
        assert!(w.text.len() <= IME_WINDOW_BYTES);
        assert_eq!(w.start + w.selection.end, edit.text.len());
    }
}

#[test]
fn huge_doc_and_multibyte_emoji_and_crlf_stay_bounded_and_valid() {
    // 64+ KiB document of 4-byte emoji + CRLF pairs so raw slices frequently land mid-scalar
    // or between '\r' and '\n'.
    let unit = "😀aé日\r\n"; // 4 + 1 + 2 + 3 + 2 = 12 bytes
    let doc = unit.repeat(6000); // 72,000 bytes
    let mut edit = TextEdit::new(&doc);

    let mut prev = None;
    for step in (0..doc.len()).step_by(337) {
        let pos = doc.floor_char_boundary(step);
        edit.set_caret(pos);
        let w = edit.ime_text_window(prev, IME_WINDOW_BYTES).unwrap();
        assert!(w.text.len() <= IME_WINDOW_BYTES);
        assert!(doc.is_char_boundary(w.start));
        assert!(doc.is_char_boundary(w.start + w.text.len()));
        assert!(!splits_crlf(&doc, w.start));
        assert!(!splits_crlf(&doc, w.start + w.text.len()));
        assert_eq!(&doc[w.start..w.start + w.text.len()], w.text);
        assert_eq!(w.start + w.selection.start, pos);
        assert_eq!(w.selection.start, w.selection.end);
        // Valid Rust &str never starts/ends with an unpaired UTF-16 surrogate.
        assert!(char::decode_utf16(w.text.encode_utf16()).all(|r| r.is_ok()));
        prev = Some(w.start);
    }

    // Single-line text larger than budget is strictly bounded too.
    let single = "😀".repeat(2000); // 8,000 bytes
    let mut s_edit = TextEdit::new(&single);
    s_edit.set_caret(4000);
    let sw = s_edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
    assert!(sw.text.len() <= IME_WINDOW_BYTES);
    assert_eq!(sw.start + sw.selection.start, 4000);

    // Oversized selection (e.g. Select All on 72 KiB) returns None instead of cloning.
    edit.set_selection(0, doc.len());
    assert_eq!(edit.ime_text_window(prev, IME_WINDOW_BYTES), None);

    // Invalid mid-char prev_start after external mutation safely re-centers.
    let emoji_doc = "😀".repeat(2000);
    let mut e2 = TextEdit::new(&emoji_doc);
    e2.set_caret(4000);
    let w = e2.ime_text_window(Some(2001), IME_WINDOW_BYTES).unwrap();
    assert!(emoji_doc.is_char_boundary(w.start));
    assert_eq!(w.start + w.selection.start, 4000);
}

#[test]
fn exact_budget_crlf_boundary_and_shrink_no_ping_pong() {
    // Caret right between '\r' and '\n' with full-budget selection stays within max_bytes.
    let mut edit = TextEdit::new("ab\r\ncd");
    edit.anchor = 3; // between '\r' and '\n'
    edit.focus = 5;
    let w = edit.ime_text_window(None, 2).unwrap();
    assert_eq!(w.text.len(), 2);
    assert_eq!(w.start, 3);
    assert_eq!(w.selection, 0..2);

    // Crossing 4096 -> 4097 re-centers; deleting back to 4096 holds the new origin.
    let mut grow = TextEdit::new(&"z".repeat(IME_WINDOW_BYTES));
    grow.set_caret(IME_WINDOW_BYTES);
    let at_cap = grow.ime_text_window(Some(0), IME_WINDOW_BYTES).unwrap();
    assert_eq!(at_cap.start, 0);

    grow.insert("z");
    let over = grow.ime_text_window(Some(0), IME_WINDOW_BYTES).unwrap();
    assert!(over.start > 0);

    grow.set_selection(IME_WINDOW_BYTES, IME_WINDOW_BYTES + 1);
    grow.insert("");
    let back = grow.ime_text_window(Some(over.start), IME_WINDOW_BYTES).unwrap();
    assert_eq!(back.start, over.start);
}

#[test]
fn preedit_cursor_is_clamped_to_char_boundaries_and_ordered() {
    let mut edit = TextEdit::new("");

    // Non-char-boundary offsets inside 3-byte Japanese scalars floor to char boundaries (0, 3).
    let _ = edit.ime(&Ime::Preedit("日本語".into(), Some((1, 4)), Vec::new()));
    assert_eq!(edit.preedit(), Some(("日本語", Some((0, 3)))));
    assert_eq!(edit.preedit_target(), Some((0, 3)));
    let clauses = edit.preedit_clauses();
    assert_eq!(clauses, vec![Clause::new(0..3).target(), Clause::new(3..9)]);
    for c in &clauses {
        assert!("日本語".is_char_boundary(c.range().start));
        assert!("日本語".is_char_boundary(c.range().end));
    }

    // Reversed mid-char range is clamped and ordered into (lo, hi).
    let _ = edit.ime(&Ime::Preedit("日本語".into(), Some((5, 1)), Vec::new()));
    assert_eq!(edit.preedit(), Some(("日本語", Some((0, 3)))));
    assert_eq!(edit.preedit_target(), Some((0, 3)));

    // Both offsets inside the same scalar collapse to an empty cursor with no target clause.
    let _ = edit.ime(&Ime::Preedit("日本語".into(), Some((1, 2)), Vec::new()));
    assert_eq!(edit.preedit(), Some(("日本語", Some((0, 0)))));
    assert_eq!(edit.preedit_target(), None);
    assert_eq!(edit.preedit_clauses(), vec![Clause::new(0..9)]);

    // Out-of-bounds offsets clamp to text.len() without panicking.
    let _ = edit.ime(&Ime::Preedit("日本語".into(), Some((50, 99)), Vec::new()));
    assert_eq!(edit.preedit(), Some(("日本語", Some((9, 9)))));
    assert_eq!(edit.preedit_target(), None);
    assert_eq!(edit.preedit_clauses(), vec![Clause::new(0..9)]);

    // Invalid platform clauses are dropped and fallback still uses the sanitized cursor.
    let _ = edit.ime(&Ime::Preedit(
        "日本語".into(),
        Some((1, 4)),
        vec![Clause::new(1..4).target()],
    ));
    assert_eq!(edit.preedit_target(), Some((0, 3)));
    assert_eq!(edit.preedit_clauses(), vec![Clause::new(0..3).target(), Clause::new(3..9)]);
}

#[test]
fn certified_preedit_display_matches_full_fx_hash_and_exact_box_capacity_across_alignments_and_selections() {
    // 1. Returns None when no preedit, when secure (hidden or revealed), or when display transforms are active.
    let mut plain = TextEdit::new("hello world\nsecond line");
    assert_eq!(plain.certified_preedit_display(), None);

    let mut sec = TextEdit::new("secret text").secure();
    assert_eq!(sec.certified_preedit_display(), None);
    sec.set_revealed(true);
    assert_eq!(sec.certified_preedit_display(), None);

    let mut concealed = TextEdit::new("0123456789abcdef");
    concealed.set_concealed([0..2]);
    concealed.set_caret(6);
    let _ = concealed.ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    assert_eq!(concealed.certified_preedit_display(), None);

    let mut replaced = TextEdit::new("0123456789abcdef");
    replaced.set_replacements([(0..2, "XX")]);
    replaced.set_caret(6);
    let _ = replaced.ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    assert_eq!(replaced.certified_preedit_display(), None);

    // 2. Sweep all 8-byte alignment remainders across empty, shrinking, and growing selections
    //    (including multi-byte UTF-8 and CRLF), verifying exact FxHash parity and exact Box/String capacity.
    let base = "0123456789abcdef😀é日\r\nsecond line 0123456789";
    let boundaries: Vec<usize> = base.char_indices().map(|(i, _)| i).chain([base.len()]).collect();
    for &a in &boundaries {
        for &b in &[a, *boundaries.iter().find(|&&x| x > a).unwrap_or(&a), base.len()] {
            for pre in ["n", "に", "日本語変換"] {
                let mut edit = TextEdit::new(base);
                edit.set_selection(a, b);
                let _ = edit.ime(&Ime::Preedit(pre.into(), Some((0, pre.len())), Vec::new()));
                let (disp_str, disp_range) = edit.display();
                assert_eq!(
                    disp_str.len(),
                    disp_str.capacity(),
                    "display() preedit String must be exact-capacity at {a}..{b} pre={pre:?}"
                );
                assert_eq!(disp_range, Some((a, a + pre.len())));

                let cert = edit
                    .certified_preedit_display()
                    .expect("non-secure untransformed active preedit must certify");
                assert_eq!(cert.text.as_ref(), disp_str.as_str());
                assert_eq!(cert.base_hash, TextEdit::hash_bytes(edit.text.as_bytes()));
                assert_eq!(cert.display_hash, TextEdit::hash_bytes(cert.text.as_bytes()));
                assert_eq!(edit.certified_text_hash(), Some(cert.base_hash));
                assert_eq!(
                    (cert.at, cert.removed, cert.inserted),
                    (a as u32, (b - a) as u32, pre.len() as u32)
                );
            }
        }
    }
}

#[test]
fn fx_hash_pair_from_prefix_matches_independent_full_hashes() {
    use crate::secure::{fx_hash_aligned_prefix, fx_hash_bytes, fx_hash_pair_from_prefix};

    for prefix_len in [0usize, 8, 16, 64] {
        let prefix: Vec<u8> = (0..prefix_len)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xfe) as u8 | 1)
            .collect();
        let prefix_hash = fx_hash_aligned_prefix(&prefix);

        for tail_a_len in 0..=41usize {
            let mut full_a = Vec::with_capacity(prefix_len + tail_a_len);
            full_a.extend_from_slice(&prefix);
            full_a.extend(
                (0..tail_a_len)
                    .map(|i| ((i.wrapping_mul(53).wrapping_add(7)) & 0xfe) as u8 | 1),
            );
            let expected_a = fx_hash_bytes(&full_a);

            for tail_b_len in 0..=41usize {
                let mut full_b = Vec::with_capacity(prefix_len + tail_b_len);
                full_b.extend_from_slice(&prefix);
                full_b.extend(
                    (0..tail_b_len)
                        .map(|i| ((i.wrapping_mul(97).wrapping_add(13)) & 0xfe) as u8 | 1),
                );
                let expected_b = fx_hash_bytes(&full_b);

                let (got_a, got_b) = fx_hash_pair_from_prefix(
                    prefix_hash,
                    &full_a[prefix_len..],
                    full_a.len(),
                    &full_b[prefix_len..],
                    full_b.len(),
                );
                assert_eq!(
                    (got_a, got_b),
                    (expected_a, expected_b),
                    "mismatch for prefix_len={prefix_len}, tail_a_len={tail_a_len}, tail_b_len={tail_b_len}"
                );
            }
        }
    }
}

#[test]
fn certified_preedit_display_interleaved_matches_full_hashes_across_transitions() {
    let check_transitions = |base: &str, a: usize, b: usize| {
        let mut edit = TextEdit::new(base);
        edit.set_selection(a, b);
        for pre in ["n", "に", "日本語"] {
            let _ = edit.ime(&Ime::Preedit(pre.into(), Some((0, pre.len())), Vec::new()));
            let cert = edit
                .certified_preedit_display()
                .expect("active preedit on plain field must certify");
            let expected_text = format!("{}{}{}", &base[..a], pre, &base[b..]);
            assert_eq!(cert.text.as_ref(), expected_text.as_str());
            assert_eq!(cert.base_hash, TextEdit::hash_bytes(base.as_bytes()));
            assert_eq!(cert.display_hash, TextEdit::hash_bytes(expected_text.as_bytes()));
            assert_eq!(edit.certified_text_hash(), Some(cert.base_hash));
            assert_eq!(
                (cert.at, cert.removed, cert.inserted),
                (a as u32, (b - a) as u32, pre.len() as u32)
            );
        }
    };

    check_transitions("", 0, 0);

    let ascii = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for offset in 0..=17 {
        check_transitions(ascii, offset, offset);
    }
    let mid = ascii.len() / 2;
    check_transitions(ascii, mid, mid);
    check_transitions(ascii, ascii.len(), ascii.len());
    check_transitions(ascii, 5, 19);
    check_transitions(ascii, 0, ascii.len());

    let rich = "head😀\r\n日本語line\r\ntailé!";
    let crlf_pos = rich.find("\r\n").unwrap();
    let jp_pos = rich.find('日').unwrap();
    check_transitions(rich, 0, 0);
    check_transitions(rich, crlf_pos, crlf_pos);
    check_transitions(rich, jp_pos, jp_pos);
    check_transitions(rich, crlf_pos, jp_pos + '日'.len_utf8());
    check_transitions(rich, rich.len(), rich.len());
}

#[test]
fn ime_text_bounded_search_matches_full_scan_and_handles_edge_cases() {
    const CTX: usize = IME_TEXT_CONTEXT_BYTES;

    fn reference_ime_text(edit: &TextEdit) -> Option<ImeText> {
        if edit.is_secure() || edit.is_composing() {
            return None;
        }
        let (a, b) = edit.range();
        let t = &edit.text;
        let mut start = t[..a]
            .rfind('\n')
            .map_or(0, |i| i + 1)
            .max(a.saturating_sub(CTX));
        while !t.is_char_boundary(start) {
            start += 1;
        }
        let mut end = t[b..]
            .find('\n')
            .map_or(t.len(), |i| b + i)
            .min(b.saturating_add(CTX));
        while !t.is_char_boundary(end) {
            end -= 1;
        }
        Some(ImeText {
            text: t[start..end].to_owned(),
            start,
            selection: a - start..b - start,
        })
    }

    let check_eq = |s: &str, a: usize, b: usize| {
        let mut edit = TextEdit::new(s);
        edit.set_selection(a, b);
        assert_eq!(
            edit.ime_text(),
            reference_ime_text(&edit),
            "mismatch at {a}..{b} (len={})",
            s.len()
        );
    };

    // Empty, short, multi-line, and CRLF inputs (including caret between \r and \n).
    check_eq("", 0, 0);
    for sample in ["hello", "a\nb\nc", "a\r\nb\r\nc", "\r\n", "\n\n"] {
        for pos in sample.char_indices().map(|(i, _)| i).chain([sample.len()]) {
            check_eq(sample, pos, pos);
            check_eq(sample, 0, pos);
            check_eq(sample, pos, sample.len());
        }
    }

    // LF placed around exact CTX - 1, CTX, CTX + 1 offsets on both sides of the selection.
    for delta in [CTX - 2, CTX - 1, CTX, CTX + 1, CTX + 2] {
        let left = format!("HEAD\n{}A", "x".repeat(delta));
        let a = left.len();
        let right = format!("B{}\nTAIL", "y".repeat(delta));
        let doc = format!("{left}{right}");
        check_eq(&doc, a, a);
        check_eq(&doc, a - 1, a + 1);
        check_eq(&doc, a + 1, a - 1);
    }

    // Multi-byte UTF-8 (2-, 3-, 4-byte) straddling exact a - CTX and b + CTX boundaries.
    for ch in ['é', '日', '😀'] {
        let w = ch.len_utf8();
        for pad in 0..=w {
            let lead = format!(
                "{}\n{}{}",
                "q".repeat(16),
                ch.to_string().repeat(600),
                "p".repeat(pad)
            );
            let a = lead.len();
            let tail = format!(
                "{}{}\n{}",
                "s".repeat(pad),
                ch.to_string().repeat(600),
                "z".repeat(16)
            );
            let doc = format!("{lead}{tail}");
            check_eq(&doc, a, a);
            check_eq(&doc, a, a + pad);
        }
        // Newline directly before/after a multi-byte scalar near the boundary.
        for pad in [CTX - w - 1, CTX - w, CTX - 1, CTX, CTX + 1] {
            let doc = format!("X\n{ch}{}|{}{ch}\nY", "a".repeat(pad), "b".repeat(pad));
            let mid = doc.find('|').unwrap();
            check_eq(&doc, mid, mid);
            check_eq(&doc, mid, mid + 1);
        }
    }

    // Non-collapsed selection spanning > 2 KiB with embedded newlines keeps full selection + CTX.
    let big_sel = format!(
        "prefix\n{}{}\n{}suffix",
        "L".repeat(CTX + 50),
        "M".repeat(CTX * 3),
        "R".repeat(CTX + 50),
    );
    let sel_a = "prefix\n".len() + CTX + 50;
    let sel_b = sel_a + CTX * 3 + 1;
    check_eq(&big_sel, sel_a, sel_b);
    let mut big_edit = TextEdit::new(&big_sel);
    big_edit.set_selection(sel_a, sel_b);
    let got_big = big_edit.ime_text().unwrap();
    assert_eq!(got_big.text.len(), CTX + (sel_b - sel_a) + CTX);

    // Secure and active-preedit states still return None.
    let mut sec = TextEdit::new("secret text").secure();
    assert_eq!(sec.ime_text(), None);
    sec.set_secure(false);
    sec.set_caret(3);
    let _outcome = sec.ime(&Ime::Preedit("に".into(), Some((0, 3)), Vec::new()));
    assert!(sec.is_composing());
    assert_eq!(sec.ime_text(), None);

    // Long single-line paragraph stays bounded to at most 2 * CTX around a collapsed caret.
    let n = 256 * 1024;
    let long = "x".repeat(n);
    let mut edit = TextEdit::new(&long);
    for at in [0, 1, CTX - 1, CTX, n / 2, n - CTX, n - 1, n] {
        edit.set_caret(at);
        let ctx = edit.ime_text().unwrap();
        assert!(ctx.text.len() <= 2 * CTX);
        assert_eq!(ctx.start + ctx.selection.start, at);
        assert_eq!(ctx.selection.start, ctx.selection.end);
        assert_eq!(&long[ctx.start..ctx.start + ctx.text.len()], ctx.text);
        assert_eq!(ctx.start, at.saturating_sub(CTX));
        assert_eq!(ctx.start + ctx.text.len(), (at + CTX).min(n));
    }
}

#[test]
fn ime_select_while_composing_updates_replacement_range_and_invalidates_display_map() {
    let mut edit = TextEdit::new("可是新的化的位置跟我原本有問題啊");
    edit.set_caret(12); // between "的" and "化"
    let _ = edit.ime(&Ime::Preedit("話".into(), Some((0, 0)), Vec::new()));

    // Warm PreeditMapCache at 12..12 and verify same-range Ime::Select still invalidates it.
    assert!(matches!(edit.display_map_cow(), std::borrow::Cow::Borrowed(_)));
    assert_eq!(edit.composition.preedit_map_cache().unwrap().get().unwrap().sel, (12, 12));
    let _ = edit.ime(&Ime::Select(12..12));
    assert!(edit.is_composing());
    assert!(edit.composition.preedit_map_cache().unwrap().get().is_none());

    // Warm again, then retarget the underlying replacement selection onto "化" (12..15).
    assert!(matches!(edit.display_map_cow(), std::borrow::Cow::Borrowed(_)));
    assert!(edit.composition.preedit_map_cache().unwrap().get().is_some());
    let _ = edit.ime(&Ime::Select(12..15));
    assert!(edit.is_composing());
    assert_eq!(edit.preedit(), Some(("話", Some((0, 0)))));
    assert_eq!(edit.range(), (12, 15));
    assert!(edit.composition.preedit_map_cache().unwrap().get().is_none());

    // Rebuilding the display map caches the new selection, and Commit replaces the confirmed span.
    assert!(matches!(edit.display_map_cow(), std::borrow::Cow::Borrowed(_)));
    assert_eq!(edit.composition.preedit_map_cache().unwrap().get().unwrap().sel, (12, 15));
    let _ = edit.ime(&Ime::Commit("話".into()));
    assert!(!edit.is_composing());
    assert_eq!(edit.text, "可是新的話的位置跟我原本有問題啊");
    assert_eq!(edit.range(), (15, 15));
}
