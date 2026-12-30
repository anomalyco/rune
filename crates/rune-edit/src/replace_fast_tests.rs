use super::*;

fn ref_sanitize_with(single_line: bool, secure: bool, s: &str) -> (bool, String) {
    if single_line {
        if !s.contains(is_line_break) {
            return (false, s.to_owned());
        }
        if secure {
            return (true, s.chars().filter(|&c| !is_line_break(c)).collect());
        }
        let mut out = String::with_capacity(s.len());
        let mut pending_space = false;
        for c in s.chars() {
            if is_line_break(c) {
                if !out.is_empty() {
                    pending_space = true;
                }
                continue;
            }
            if pending_space && !out.ends_with(' ') && c != ' ' {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        }
        return (true, out);
    }
    if !s.contains('\r') {
        return (false, s.to_owned());
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\r', Some('\n')) => {}
            ('\r', _) if secure => out.push('\n'),
            _ => out.push(c),
        }
    }
    (true, out)
}

fn ref_flatten_line(text: &str) -> (String, Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let mut out = String::new();
    let mut spans = Vec::new();
    let mut cumulative = Vec::new();
    let (mut len, mut ends_space, mut run, mut total) = (0usize, false, None::<usize>, 0usize);
    for (i, ch) in text.char_indices() {
        let kept = if !is_line_break(ch) {
            ch
        } else if ch == '\n' && len != 0 && !ends_space {
            ' '
        } else {
            if run.is_none() {
                run = Some(i);
            }
            continue;
        };
        if let Some(start) = run.take() {
            spans.push((start, i));
            total += i - start;
            cumulative.push((i, total));
        }
        out.push(kept);
        len += kept.len_utf8();
        ends_space = kept == ' ';
    }
    if let Some(start) = run {
        spans.push((start, text.len()));
        total += text.len() - start;
        cumulative.push((text.len(), total));
    }
    (out, spans, cumulative)
}

fn assert_sanitize_parity(s: &str) {
    for single_line in [false, true] {
        for secure in [false, true] {
            let (want_owned, want) = ref_sanitize_with(single_line, secure, s);
            match TextEdit::sanitize_with(single_line, secure, s) {
                Sanitized::Borrowed(got) => {
                    assert!(
                        !want_owned,
                        "expected Owned for single_line={single_line} secure={secure} s={s:?}"
                    );
                    assert_eq!(got, want.as_str());
                    assert_eq!(got.as_ptr(), s.as_ptr());
                    assert_eq!(got.len(), s.len());
                }
                Sanitized::Owned(got) => {
                    assert!(
                        want_owned,
                        "expected Borrowed for single_line={single_line} secure={secure} s={s:?}"
                    );
                    assert_eq!(got.as_str(), want.as_str());
                    assert_eq!(
                        got.capacity(),
                        s.len(),
                        "Wiped must stay pre-sized without reallocating"
                    );
                    assert!(got.len() <= s.len());
                }
            }
        }
    }
}

fn assert_flatten_parity(text: &str) {
    let (want_out, want_spans, want_runs) = ref_flatten_line(text);
    let mut got_out = String::new();
    let mut got_spans = Vec::new();
    let got_len = flatten_line(text, Some(&mut got_out), |start, end| got_spans.push((start, end)));
    assert_eq!(got_len, want_out.len(), "len mismatch for {text:?}");
    assert_eq!(got_out, want_out, "out mismatch for {text:?}");
    assert_eq!(got_spans, want_spans, "dropped spans mismatch for {text:?}");
    assert!(got_out.len() <= text.len(), "flatten_line grew output for {text:?}");
    assert_eq!(flat_runs(text, got_spans.len()), want_runs, "flat_runs mismatch for {text:?}");

    let mut none_spans = Vec::new();
    let none_len = flatten_line(text, None, |start, end| none_spans.push((start, end)));
    assert_eq!(none_len, want_out.len(), "None-out len mismatch for {text:?}");
    assert_eq!(none_spans, want_spans, "None-out spans mismatch for {text:?}");
}

#[test]
fn eq_byte_mask_is_carry_free_across_all_lanes() {
    let probes = [
        0x00u8, 0x01, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x7E, 0x7F, 0x80, 0x81, 0xE1, 0xE2,
        0xE3, 0xFE, 0xFF,
    ];
    let fills = [0x00u8, 0x01, 0x7F, 0x80, 0xE1, 0xE2, 0xE3, 0xFF];
    for needle in [b'\n', b'\r', 0xE2u8] {
        for fill in fills {
            for lane in 0usize..8 {
                for val in probes {
                    for adj in probes {
                        let mut buf = [fill; 8];
                        buf[lane] = val;
                        buf[(lane + 1) & 7] = adj;
                        let mut want = 0u64;
                        for (k, &b) in buf.iter().enumerate() {
                            if b == needle {
                                want |= 0x80u64 << (k * 8);
                            }
                        }
                        assert_eq!(
                            eq_byte_mask(u64::from_le_bytes(buf), needle),
                            want,
                            "needle=0x{needle:02X} lane={lane} buf={buf:02X?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn sanitize_with_matches_reference_and_preserves_wiped_capacity() {
    let cases = [
        "",
        "plain ascii text without any breaks at all",
        "no breaks with \t tab \u{00A0} nbsp \x0B vt \x0C ff \u{0085} nel",
        "false-positive 0xE2: — em • bullet … ellipsis € euro —•…€",
        "\n",
        "\r",
        "\r\n",
        "\r\r\n",
        "\r\n\r",
        "\r\r",
        "\u{2028}",
        "\u{2029}",
        "a\r\nb\rc\r\r\nd\r",
        "a\nb\u{2028}c\u{2029}d",
        "lead—\u{2028}mid•\u{2029}end…€\r\ntail\r",
        "——\u{2028}••\r\n……\r",
    ];
    for case in cases {
        assert_sanitize_parity(case);
    }
    let tokens = ["", "—", "•", "…", "\n", "\r", "\r\n", "\r\r\n", "\u{2028}", "\u{2029}"];
    for pad in 0usize..=24 {
        let prefix = "a".repeat(pad);
        for tok in tokens {
            let mut s = String::with_capacity(pad + tok.len() + 10);
            s.push_str(&prefix);
            s.push_str(tok);
            assert_sanitize_parity(&s);
            s.push_str("—tail•x");
            assert_sanitize_parity(&s);
        }
    }
    let pieces = [
        "a", "é", "—", "•", "…", "😀", " ", "\t", "\u{00A0}", "\n", "\r", "\r\n", "\u{2028}",
        "\u{2029}",
    ];
    let mut seed = 0x517c_c1b7_u32;
    for _ in 0..512 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let count = (seed >> 27) as usize;
        let mut s = String::new();
        for _ in 0..count {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            s.push_str(pieces[(seed >> 16) as usize % pieces.len()]);
        }
        assert_sanitize_parity(&s);
    }
    assert_eq!(find_line_break(b"\xe2"), None);
    assert_eq!(find_line_break(b"\xe2\x80"), None);
    assert_eq!(find_line_break(b"abcdefg\xe2"), None);
    assert_eq!(find_line_break(b"abcdef\xe2\x80"), None);
    assert_eq!(find_line_break("—\u{2028}".as_bytes()), Some((3, 3)));
    assert_eq!(find_line_break("•\u{2029}".as_bytes()), Some((3, 3)));
    assert_eq!(find_byte(b"abcdefg\rhijklmno", b'\r'), Some(7));
    assert_eq!(find_byte(b"abcdefgh\rijklmno", b'\r'), Some(8));
    assert_eq!(find_byte(b"abcdefghijklmnop", b'\r'), None);
}

#[test]
fn flatten_line_and_flat_runs_match_reference() {
    let cases = [
        "",
        "plain line",
        "\r\n\n",
        "\r\n\na",
        "a \r\n\n",
        "a \r\n\nb",
        "a\r\n\nb",
        "a\u{00A0}\nb",
        "a\u{00A0}\r\nb",
        "a\t\nb",
        "a\t\r\nb",
        "a\x0B\x0C\u{0085}b",
        "a\u{2028}b\u{2029}c",
        "a—b•c…d€e",
        "a—\nb•\r\nc…\u{2028}d€\u{2029}e",
        "trailing\n",
        "trailing\r\n\n\u{2028}\u{2029}",
        " \n\r\n ",
    ];
    for case in cases {
        assert_flatten_parity(case);
    }
    let tokens = [
        "—", "•", "…", "\n", "\r", "\r\n", "\r\n\n", " \n", "\u{00A0}\n", "\t\n", "\u{2028}",
        "\u{2029}",
    ];
    for pad in 0usize..=24 {
        let prefix = "x".repeat(pad);
        for tok in tokens {
            let mut s = String::with_capacity(pad + tok.len() + 8);
            s.push_str(&prefix);
            s.push_str(tok);
            assert_flatten_parity(&s);
            s.push_str("•end");
            assert_flatten_parity(&s);
        }
    }
    let mut prefilled = String::from("keep");
    let mut spans = Vec::new();
    let written = flatten_line("\na", Some(&mut prefilled), |s, e| spans.push((s, e)));
    assert_eq!(written, 1);
    assert_eq!(prefilled, "keepa");
    assert_eq!(spans, [(0, 1)]);
}

#[test]
fn count_newlines_matches_reference_across_alignments_and_flush_boundaries() {
    let all_lf = vec![b'\n'; 4081];
    let no_lf = vec![b'a'; 4081];
    let alt_lf: Vec<u8> = (0usize..4081).map(|i| if i % 2 == 0 { b'\n' } else { b'\r' }).collect();
    for len in (0usize..=24).chain(2039usize..=2049).chain([4079usize, 4080, 4081]) {
        assert_eq!(count_newlines(&all_lf[..len]), len, "all-lf len={len}");
        assert_eq!(count_newlines(&no_lf[..len]), 0, "no-lf len={len}");
        assert_eq!(count_newlines(&alt_lf[..len]), len.div_ceil(2), "alt len={len}");
    }
    for len in 1usize..=24 {
        for pos in 0..len {
            let mut buf = vec![b'a'; len];
            buf[pos] = b'\n';
            assert_eq!(count_newlines(&buf), 1, "single-lf len={len} pos={pos}");
        }
    }
    let neighbors = [0x00u8, 0x09, 0x0A, 0x0B, 0x0D, 0x7F, 0x80, 0xE2, 0xFF];
    for lane in 0usize..8 {
        for nb in neighbors {
            let mut buf = [nb; 8];
            buf[lane] = b'\n';
            let want = buf.iter().filter(|&&b| b == b'\n').count();
            assert_eq!(count_newlines(&buf), want, "lane={lane} nb=0x{nb:02X}");
        }
    }
}

#[test]
fn single_line_plain_paste_joins_lines_with_space_and_keeps_secure_stripping() {
    let cases = [
        ("12 Harbor Street\nBoston", "12 Harbor Street Boston"),
        ("12 Harbor Street\r\nBoston", "12 Harbor Street Boston"),
        ("12 Harbor Street\rBoston", "12 Harbor Street Boston"),
        ("12 Harbor Street\u{2028}Boston", "12 Harbor Street Boston"),
        ("12 Harbor Street\u{2029}Boston", "12 Harbor Street Boston"),
        ("12 Harbor Street\n\nBoston", "12 Harbor Street Boston"),
        ("12 Harbor Street\r\n\r\nBoston", "12 Harbor Street Boston"),
        ("token123\n", "token123"),
        ("token123\r\n", "token123"),
        ("token123\r", "token123"),
        ("\n\r\nBoston\r\n\n", "Boston"),
        ("\r\n\n", ""),
        ("a \nb", "a b"),
        ("a\n b", "a b"),
        ("a \n b", "a  b"),
        ("a\n \nb", "a b"),
        ("a\t\nb", "a\t b"),
        ("a\u{00A0}\nb", "a\u{00A0} b"),
    ];
    for (input, want) in cases {
        let mut field = TextEdit::new("");
        field.set_single_line(true);
        field.paste(input);
        assert_eq!(field.text, want, "plain paste for {input:?}");
    }

    // Matches formatted rich paste, unformatted HTML fallback, and budgeted HTML fallback.
    let address = "12 Harbor Street\nBoston";
    let mut formatted = TextEdit::new("").rich();
    formatted.set_single_line(true);
    formatted.paste_html("<b>12 Harbor Street</b><br>Boston", address);
    assert_eq!(formatted.text, "12 Harbor Street Boston");

    let mut unformatted = TextEdit::new("").rich();
    unformatted.set_single_line(true);
    unformatted.paste_html("<p>12 Harbor Street</p><p>Boston</p>", address);
    assert_eq!(unformatted.text, "12 Harbor Street Boston");

    let mut budgeted = TextEdit::new("").rich().with_input_budget(InputBudget::chars(20));
    budgeted.set_single_line(true);
    budgeted.paste_html("<b>12 Harbor Street</b><br>Boston", address);
    assert_eq!(budgeted.text, "12 Harbor Street Bos");

    // Single-line secure fields still strip line breaks without inserting spaces.
    for (input, want) in [
        ("12 Harbor Street\nBoston", "12 Harbor StreetBoston"),
        ("pw\r\n", "pw"),
        ("a\rb\u{2028}c\u{2029}d\n", "abcd"),
    ] {
        let mut secure = TextEdit::new("").secure();
        secure.set_single_line(true);
        secure.paste(input);
        assert_eq!(secure.text, want, "secure paste for {input:?}");
    }
}

#[test]
fn plain_field_edits_clear_pristine() {
    let key = |k: Key| KeyEvent { key: k, mods: Mods::default() };

    // Typing and undo/redo.
    let mut typed = TextEdit::new("abc");
    assert!(typed.is_pristine());
    typed.key(&key(Key::Text("x".into())), None);
    assert_eq!(typed.text, "abcx");
    assert!(!typed.is_pristine());
    typed.undo();
    assert_eq!(typed.text, "abc");
    assert!(!typed.is_pristine());
    typed.redo();
    assert_eq!(typed.text, "abcx");
    assert!(!typed.is_pristine());
    typed.replace_text("abc");
    assert!(typed.is_pristine(), "replace_text re-arms pristine");

    // Typing into an initially empty plain field must not make it pristine.
    let mut empty = TextEdit::new("");
    assert!(!empty.is_pristine());
    empty.key(&key(Key::Text("a".into())), None);
    assert_eq!(empty.text, "a");
    assert!(!empty.is_pristine());

    // Paste and insert.
    let mut pasted = TextEdit::new("abc");
    pasted.paste("x");
    assert_eq!(pasted.text, "abcx");
    assert!(!pasted.is_pristine());

    let mut inserted = TextEdit::new("abc");
    inserted.insert("x");
    assert_eq!(inserted.text, "abcx");
    assert!(!inserted.is_pristine());

    // IME preedit leaves pristine intact; commit clears it.
    let mut ime = TextEdit::new("abc");
    ime.ime(&Ime::Preedit("x".into(), None, Vec::new()));
    assert!(ime.is_pristine());
    ime.ime(&Ime::Commit("x".into()));
    assert_eq!(ime.text, "abcx");
    assert!(!ime.is_pristine());

    // Backspace and Delete (no-op at boundaries stays pristine; real delete clears it).
    let mut bs = TextEdit::new("abc");
    bs.set_caret(0);
    bs.key(&key(Key::Backspace), None);
    assert_eq!(bs.text, "abc");
    assert!(bs.is_pristine());
    bs.set_caret(3);
    bs.key(&key(Key::Backspace), None);
    assert_eq!(bs.text, "ab");
    assert!(!bs.is_pristine());

    let mut del = TextEdit::new("abc");
    del.set_caret(3);
    del.key(&key(Key::Delete), None);
    assert_eq!(del.text, "abc");
    assert!(del.is_pristine());
    del.set_caret(0);
    del.key(&key(Key::Delete), None);
    assert_eq!(del.text, "bc");
    assert!(!del.is_pristine());

    // Cut of a selection.
    let mut cut = TextEdit::new("abc");
    cut.set_selection(1, 2);
    let out = cut.key(
        &KeyEvent { key: Key::Text("x".into()), mods: Mods { cmd: true, ..Mods::default() } },
        None,
    );
    assert_eq!(out.copy.as_deref(), Some("b"));
    assert_eq!(cut.text, "ac");
    assert!(!cut.is_pristine());

    // Multi-line Enter and amend_text preservation.
    let mut nl = TextEdit::new("abc").with_return_inserts_newline(true);
    nl.set_single_line(false);
    nl.key(&key(Key::Enter), None);
    assert_eq!(nl.text, "abc\n");
    assert!(!nl.is_pristine());
    nl.amend_text("abc\nd");
    assert!(!nl.is_pristine());

    let mut amended = TextEdit::new("abc");
    amended.amend_text("abcd");
    assert!(amended.is_pristine());
}

#[test]
fn edited_plain_field_becoming_secure_preserves_text() {
    let key = |k: Key| KeyEvent { key: k, mods: Mods::default() };

    // Multi-line plain field edited before becoming secure keeps typed text on insert and delete.
    let mut multi = TextEdit::new("abc");
    multi.set_single_line(false);
    multi.paste("x");
    multi.set_secure(true);
    assert!(multi.is_secure() && multi.is_masked());
    assert!(!multi.has_history());
    assert!(!multi.is_pristine());
    multi.paste("y");
    assert_eq!(multi.text, "abcxy");
    multi.key(&key(Key::Backspace), None);
    assert_eq!(multi.text, "abcx");
    multi.undo();
    assert_eq!(multi.text, "abcx");
    assert!(!multi.has_history());

    // App reset via replace_text re-arms pristine replacement on hidden multi-line secure fields.
    multi.replace_text("saved");
    assert!(multi.is_pristine());
    multi.paste("fresh");
    assert_eq!(multi.text, "fresh");
    assert!(!multi.is_pristine());

    // Initially empty multi-line field typed into before becoming secure also keeps its text.
    let mut from_empty = TextEdit::new("");
    from_empty.set_single_line(false);
    from_empty.key(&key(Key::Text("a".into())), None);
    from_empty.set_secure(true);
    from_empty.key(&key(Key::Text("b".into())), None);
    assert_eq!(from_empty.text, "ab");

    // Unedited multi-line field becoming secure stays pristine and replaces on first edit.
    let mut untouched = TextEdit::new("abc");
    untouched.set_single_line(false);
    untouched.set_secure(true);
    assert!(untouched.is_pristine());
    untouched.paste("y");
    assert_eq!(untouched.text, "y");
    assert!(!untouched.is_pristine());

    // Single-line plain field edited before becoming secure keeps its text and clears history.
    let mut single = TextEdit::new("abc");
    single.set_single_line(true);
    single.key(&key(Key::Text("x".into())), None);
    single.set_secure(true);
    assert!(single.is_secure() && single.is_masked());
    assert!(!single.has_history());
    assert!(!single.is_pristine());
    single.paste("y");
    assert_eq!(single.text, "abcxy");
    single.key(&key(Key::Backspace), None);
    assert_eq!(single.text, "abcx");
}

#[cfg(feature = "json")]
#[test]
fn undo_and_redo_of_restored_history_clear_pristine() {
    let mut src = TextEdit::new("abc");
    src.paste("x");
    let saved_undo = src.history_json(8, 1 << 20).expect("history json");

    let mut reloaded = TextEdit::new("abcx");
    assert!(reloaded.restore_history_json(&saved_undo));
    assert!(reloaded.is_pristine());
    reloaded.undo();
    assert_eq!(reloaded.text, "abc");
    assert!(!reloaded.is_pristine());

    let saved_redo = reloaded.history_json(8, 1 << 20).expect("redo history json");
    let mut reloaded_redo = TextEdit::new("abc");
    assert!(reloaded_redo.restore_history_json(&saved_redo));
    assert!(reloaded_redo.is_pristine());
    reloaded_redo.redo();
    assert_eq!(reloaded_redo.text, "abcx");
    assert!(!reloaded_redo.is_pristine());
}
