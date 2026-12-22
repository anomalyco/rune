//! Parity and edge-case tests for the 8-byte SWAR paths in [`crate::search`] and (under
//! `feature = "code-editor"`) [`crate::code_editor::match_bracket`].

use std::ops::Range;

#[cfg(feature = "code-editor")]
use crate::code_editor::match_bracket;
use super::{
    Fold, FoldScratch, FoldSearcher, eq_byte, fast_ascii_run_end, is_fast_ascii, match_lane, scan_ascii,
};

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn scalar_scan_ascii(hay: &[u8], needle: &[u8], mut visit: impl FnMut(Range<usize>) -> bool) -> bool {
    if needle.is_empty() {
        return false;
    }
    let Some(end) = hay.len().checked_sub(needle.len()) else {
        return false;
    };
    let mut i = 0;
    while i <= end {
        if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            if visit(i..i + needle.len()) {
                return true;
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    false
}

fn scalar_fast_ascii_run_end(bytes: &[u8], start: usize, turkic: bool) -> usize {
    let mut end = start;
    while end < bytes.len() && is_fast_ascii(bytes[end], turkic) {
        end += 1;
    }
    if end > start && end < bytes.len() && (bytes[end] >= 0x80 || bytes[end] == b'\r') {
        end -= 1;
    }
    end
}

fn collect_scan(hay: &[u8], needle: &[u8], limit: Option<usize>) -> (Vec<Range<usize>>, bool) {
    let mut hits = Vec::new();
    let stopped = scan_ascii(hay, needle, |r| {
        hits.push(r);
        limit.is_some_and(|cap| hits.len() >= cap)
    });
    (hits, stopped)
}

fn collect_scalar(hay: &[u8], needle: &[u8], limit: Option<usize>) -> (Vec<Range<usize>>, bool) {
    let mut hits = Vec::new();
    let stopped = scalar_scan_ascii(hay, needle, |r| {
        hits.push(r);
        limit.is_some_and(|cap| hits.len() >= cap)
    });
    (hits, stopped)
}

#[test]
fn eq_byte_is_carry_free_across_adjacent_lanes() {
    for target in 0u8..=u8::MAX {
        // Pairing `target` with `target ^ 1` and `target ^ 0x80` exposes borrow bugs in naive
        // `(x - 0x01) & !x & 0x80` formulas (where a zero lane borrows from a `0x01` neighbor).
        let lane_bytes = [
            target,
            target ^ 1,
            target,
            target ^ 0x80,
            target.wrapping_add(1),
            target,
            target.wrapping_sub(1),
            0xff ^ target,
        ];
        let mask = eq_byte(u64::from_le_bytes(lane_bytes), target);
        for (lane, &byte) in lane_bytes.iter().enumerate() {
            let expected = if byte == target { 0x80u64 << (lane * 8) } else { 0 };
            let actual = mask & (0xffu64 << (lane * 8));
            assert_eq!(actual, expected, "target={target:#04x} lane={lane} byte={byte:#04x}");
        }
    }
}

#[test]
fn match_lane_alpha_gate_exhaustive() {
    for target in 0u8..=u8::MAX {
        for base in (0u16..256).step_by(8) {
            let chunk = [
                base as u8,
                (base + 1) as u8,
                (base + 2) as u8,
                (base + 3) as u8,
                (base + 4) as u8,
                (base + 5) as u8,
                (base + 6) as u8,
                (base + 7) as u8,
            ];
            let mask = match_lane(u64::from_le_bytes(chunk), target);
            for (lane, &byte) in chunk.iter().enumerate() {
                let expected = if byte.eq_ignore_ascii_case(&target) { 0x80u64 << (lane * 8) } else { 0 };
                let actual = mask & (0xffu64 << (lane * 8));
                assert_eq!(actual, expected, "target={target:#04x} byte={byte:#04x}");
            }
        }
    }
    let non_alpha_pairs = [(b'[', b'{'), (b'@', b'`'), (b'\\', b'|'), (b']', b'}'), (b'^', b'~'), (b'_', 0x7f)];
    for (a, b) in non_alpha_pairs {
        assert_eq!(match_lane(u64::from_le_bytes([b; 8]), a), 0);
        assert_eq!(match_lane(u64::from_le_bytes([a; 8]), b), 0);
    }
}

#[test]
fn scan_ascii_empty_short_and_contains_edges() {
    let fold = Fold::default();
    let mut scratch = FoldScratch::new();
    assert_eq!(collect_scan(b"", b"", None), (Vec::new(), false));
    assert_eq!(collect_scan(b"abcdefghij", b"", None), (Vec::new(), false));
    assert!(fold.contains("", ""));
    assert!(fold.contains("abcdefghij", "   "));
    assert!(!fold.contains("", "a"));
    assert!(fold.find("abcdefghij", "").is_empty());
    assert!(!FoldSearcher::new(fold, "").contains("abcdefghij", &mut scratch));

    for m in 1..=16 {
        let needle = vec![b'x'; m];
        for len in 0..=m + 10 {
            let hay = vec![b'X'; len];
            assert_eq!(collect_scan(&hay, &needle, None), collect_scalar(&hay, &needle, None));
            assert_eq!(collect_scan(&hay, &needle, Some(1)), collect_scalar(&hay, &needle, Some(1)));
        }
    }

    assert!(fold.contains("0123456789HelloWorld", "  hElLo  "));
    assert!(!fold.contains("0123456789[hello]", "{hello}"));
    assert!(!fold.contains("0123456789@hello", "`hello"));
    assert!(!fold.contains("short", "muchlongerneedle"));
    // Turkic folding must remain on the Unicode path even for ASCII inputs.
    assert!(!Fold::for_language("tr").contains("0123456789ISTANBUL", "istanbul"));
    assert!(Fold::for_language("tr").contains("0123456789ISTANBUL", "Istanbul"));
}

#[test]
fn scan_ascii_single_byte_alignments_and_early_stop() {
    for target in [b'a', b'A', b'z', b'[', b'{', b'@', b'`', b'\0', b'0', b' '] {
        let alt = if target.is_ascii_alphabetic() { target ^ 0x20 } else { target };
        for align in 0..=16 {
            let mut hay = vec![b'.'; align];
            hay.push(target);
            hay.push(b'.');
            hay.push(alt);
            hay.extend_from_slice(&[b'.'; 9]);
            hay.push(target);
            for limit in [None, Some(1), Some(2), Some(3)] {
                assert_eq!(
                    collect_scan(&hay, &[target], limit),
                    collect_scalar(&hay, &[target], limit),
                    "target={target:#04x} align={align} limit={limit:?}"
                );
            }
        }
    }
    assert_eq!(collect_scan(b"aAaAaAaA", b"a", Some(3)), (vec![0..1, 1..2, 2..3], true));
    assert_eq!(collect_scan(b"abABcdCD", b"a", None), (vec![0..1, 2..3], false));
}

#[test]
fn scan_ascii_multi_byte_overlap_false_anchors_and_long_needles() {
    assert_eq!(collect_scan(b"aaaaaaaaa", b"aaaa", None), (vec![0..4, 4..8], false));
    assert_eq!(collect_scan(b"aaaaaaaaa", b"aaaa", Some(1)), (vec![0..4], true));
    assert_eq!(collect_scan(b"aAaAaAaAaAaAaAaA", b"AA", None).0.len(), 8);
    assert_eq!(collect_scan(b"ababababa", b"aba", None), (vec![0..3, 4..7], false));
    assert_eq!(
        collect_scan(b"axba----ayba----azba----AbCa----abca", b"ABCA", None),
        (vec![24..28, 32..36], false),
    );
    assert_eq!(collect_scan(b"----{abc}----`abc`----", b"[abc]", None), (Vec::new(), false));
    assert_eq!(collect_scan(b"----{abc}----`abc`----", b"@abc@", None), (Vec::new(), false));

    let long_needle = b"Alpha_Beta_Gamma_Delta_0123456789";
    for align in 0..=16 {
        let mut hay = vec![b'.'; align];
        hay.extend_from_slice(b"alpha_beta_GAMMA_delta_0123456789");
        hay.extend_from_slice(&[b'.'; 9]);
        let got = collect_scan(&hay, long_needle, None);
        assert_eq!(got, (vec![align..align + long_needle.len()], false));
    }
}

#[test]
fn scan_ascii_matches_scalar_reference_pseudorandom() {
    const ALPHABET: &[u8] = b"aAbBcC[{@`_0\0";
    let mut state = 0x51a7_c0de_f00d_1234u64;
    let fold = Fold::default();
    let mut scratch = FoldScratch::new();
    for _ in 0..2_000 {
        let hay_len = (next_u64(&mut state) % 65) as usize;
        let needle_len = 1 + (next_u64(&mut state) % 18) as usize;
        let hay: Vec<u8> =
            (0..hay_len).map(|_| ALPHABET[(next_u64(&mut state) as usize) % ALPHABET.len()]).collect();
        let needle: Vec<u8> =
            (0..needle_len).map(|_| ALPHABET[(next_u64(&mut state) as usize) % ALPHABET.len()]).collect();
        for limit in [None, Some(1), Some(3)] {
            assert_eq!(collect_scan(&hay, &needle, limit), collect_scalar(&hay, &needle, limit));
        }
        let hay_str = std::str::from_utf8(&hay).expect("ASCII alphabet");
        let needle_str = std::str::from_utf8(&needle).expect("ASCII alphabet");
        let expected = collect_scalar(&hay, &needle, None).0;
        let searcher = FoldSearcher::new(fold, needle_str);
        assert_eq!(fold.find(hay_str, needle_str), expected);
        assert_eq!(searcher.find(hay_str, &mut scratch), expected);
        assert_eq!(searcher.contains(hay_str, &mut scratch), !expected.is_empty());
        assert_eq!(fold.contains(hay_str, needle_str), !expected.is_empty());
    }
}

#[test]
fn fast_ascii_run_end_boundaries_and_holdback() {
    assert_eq!(fast_ascii_run_end(b"", 0, false), 0);
    assert_eq!(fast_ascii_run_end(b"abcdefgh", 8, true), 8);
    for turkic in [false, true] {
        for start in 0..=12 {
            for run in 0..=24 {
                let mut pure = vec![b'z'; start + run];
                assert_eq!(fast_ascii_run_end(&pure, start, turkic), start + run);
                for stopper in [0x80u8, 0xc3, 0xff, b'\r', b'I'] {
                    pure.truncate(start + run);
                    pure.push(stopper);
                    pure.extend_from_slice(b"tail");
                    assert_eq!(
                        fast_ascii_run_end(&pure, start, turkic),
                        scalar_fast_ascii_run_end(&pure, start, turkic),
                        "turkic={turkic} start={start} run={run} stopper={stopper:#04x}"
                    );
                }
            }
        }
    }
    let combining = "abcdefghcafe\u{0301}ijklmnop\r\nqrstuvwx";
    assert_eq!(Fold::default().find(combining, "cafe"), vec![8..14]);
    let turkic_text = "abcdefghI\u{0307}stanbul";
    assert_eq!(Fold::for_language("tr").find(turkic_text, "istanbul"), vec![8..18]);
    let turkic_dotless = "abcdefghISTANBUL";
    assert_eq!(Fold::for_language("tr").find(turkic_dotless, "ıstanbul"), vec![8..16]);

    const BYTES: &[u8] = b"abI\r\n\x00\x7f\x80\xc3\xff";
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..1_000 {
        let len = (next_u64(&mut state) % 48) as usize;
        let data: Vec<u8> = (0..len).map(|_| BYTES[(next_u64(&mut state) as usize) % BYTES.len()]).collect();
        let start = if len == 0 { 0 } else { (next_u64(&mut state) as usize) % len };
        for turkic in [false, true] {
            assert_eq!(
                fast_ascii_run_end(&data, start, turkic),
                scalar_fast_ascii_run_end(&data, start, turkic),
            );
        }
    }
}

#[cfg(feature = "code-editor")]
fn ref_is_escaped(bytes: &[u8], pos: usize) -> bool {
    let mut backslashes = 0usize;
    let mut i = pos;
    while i > 0 && bytes[i - 1] == b'\\' {
        backslashes += 1;
        i -= 1;
    }
    backslashes % 2 == 1
}

#[cfg(feature = "code-editor")]
fn ref_match_bracket(text: &str, caret: usize) -> Option<(usize, usize)> {
    const MAX_SCAN: usize = 64 * 1024;
    let bytes = text.as_bytes();
    let caret = caret.min(bytes.len());
    for pos in [Some(caret), caret.checked_sub(1)].into_iter().flatten() {
        let Some(&b) = bytes.get(pos) else { continue };
        let (forward, open, close) = match b {
            b'(' => (true, b'(', b')'),
            b'[' => (true, b'[', b']'),
            b'{' => (true, b'{', b'}'),
            b')' => (false, b'(', b')'),
            b']' => (false, b'[', b']'),
            b'}' => (false, b'{', b'}'),
            _ => continue,
        };
        let mut depth = 1usize;
        let mut in_quote: Option<u8> = None;
        if forward {
            let limit = (pos + MAX_SCAN).min(bytes.len());
            let mut i = pos + 1;
            while i < limit {
                let c = bytes[i];
                if let Some(q) = in_quote {
                    if c == b'\\' {
                        i += 2;
                        continue;
                    }
                    if c == q {
                        in_quote = None;
                    }
                    i += 1;
                    continue;
                }
                match c {
                    b'"' | b'`' => in_quote = Some(c),
                    b'\'' => {
                        if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') {
                            i += 4;
                            continue;
                        }
                        if bytes.get(i + 1).is_some_and(|&x| x != b'\'' && x != b'\n')
                            && bytes.get(i + 2) == Some(&b'\'')
                        {
                            i += 3;
                            continue;
                        }
                    }
                    x if x == open => depth += 1,
                    x if x == close => {
                        depth -= 1;
                        if depth == 0 {
                            return Some((pos, i));
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        } else {
            let floor = pos.saturating_sub(MAX_SCAN);
            let mut i = pos;
            while i > floor {
                i -= 1;
                let c = bytes[i];
                if let Some(q) = in_quote {
                    if c == q && !ref_is_escaped(bytes, i) {
                        in_quote = None;
                    }
                    continue;
                }
                match c {
                    b'"' | b'`' if !ref_is_escaped(bytes, i) => in_quote = Some(c),
                    b'\'' if !ref_is_escaped(bytes, i) => {
                        if i >= 3 && bytes[i - 2] == b'\\' && bytes[i - 3] == b'\'' && !ref_is_escaped(bytes, i - 3) {
                            i -= 3;
                        } else if i >= 2
                            && bytes[i - 1] != b'\''
                            && bytes[i - 1] != b'\n'
                            && bytes[i - 2] == b'\''
                        {
                            i -= 2;
                        }
                    }
                    x if x == close => depth += 1,
                    x if x == open => {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, pos));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    None
}

#[test]
#[cfg(feature = "code-editor")]
fn match_bracket_swar_alignments_quotes_and_utf8() {
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        for pad in 0..=24 {
            let fill = "a".repeat(pad);
            let text = format!("{open}{fill}{close}");
            let end = pad + 1;
            assert_eq!(match_bracket(&text, 0), Some((0, end)));
            assert_eq!(match_bracket(&text, end), Some((0, end)));
            assert_eq!(match_bracket(&text, end + 1), Some((0, end)));
        }
    }
    for pad in 0..=16 {
        let filler = "x".repeat(pad);
        let text = format!(
            "({filler}\"hello \\\") {filler} \\\\{filler}\"`tmpl {filler}) end` 'a ')' '\\'' {filler})",
        );
        let last = text.len() - 1;
        assert_eq!(match_bracket(&text, 0), Some((0, last)), "pad={pad}");
        assert_eq!(match_bracket(&text, last), Some((0, last)), "pad={pad}");
    }
    let utf8 = "{éééééééé\"🦀)€€€€\"   }";
    assert_eq!(match_bracket(utf8, 0), Some((0, utf8.len() - 1)));
    assert_eq!(match_bracket(utf8, utf8.len() - 1), Some((0, utf8.len() - 1)));
    assert_eq!(match_bracket("{\r\n        }", 0), Some((0, 11)));
    assert_eq!(match_bracket("{\r\n        }", 12), Some((0, 11)));
    assert_eq!(match_bracket("(0123456789\"unclosed 0123456789)", 0), None);
}

#[test]
#[cfg(feature = "code-editor")]
fn match_bracket_respects_max_scan_limit() {
    const MAX_SCAN: usize = 64 * 1024;
    let within_body = "a".repeat(MAX_SCAN - 2);
    let within = format!("({within_body})");
    assert_eq!(match_bracket(&within, 0), Some((0, MAX_SCAN - 1)));
    assert_eq!(match_bracket(&within, MAX_SCAN - 1), Some((0, MAX_SCAN - 1)));

    let at_edge_body = "a".repeat(MAX_SCAN - 1);
    let at_edge = format!("({at_edge_body})");
    assert_eq!(match_bracket(&at_edge, 0), None);
    assert_eq!(match_bracket(&at_edge, MAX_SCAN), Some((0, MAX_SCAN)));

    let beyond_body = "a".repeat(MAX_SCAN);
    let beyond = format!("({beyond_body})");
    assert_eq!(match_bracket(&beyond, 0), None);
    assert_eq!(match_bracket(&beyond, MAX_SCAN + 1), None);

    let prefix = "p".repeat(16);
    let pref_body = "q".repeat(MAX_SCAN - 1);
    let prefixed = format!("{prefix}({pref_body})");
    assert_eq!(match_bracket(&prefixed, 16), None);
    assert_eq!(match_bracket(&prefixed, 16 + MAX_SCAN), Some((16, 16 + MAX_SCAN)));

    let quoted_body = "s".repeat(MAX_SCAN);
    let quoted_beyond = format!("(\"{quoted_body}\")");
    assert_eq!(match_bracket(&quoted_beyond, 0), None);
    assert_eq!(match_bracket(&quoted_beyond, quoted_beyond.len() - 1), None);
}

#[test]
#[cfg(feature = "code-editor")]
fn match_bracket_matches_scalar_reference_pseudorandom() {
    const ALPHABET: &[u8] = b"ab ()[]{}\"'`\\\n";
    let mut state = 0xd1b5_4a32_d192_ed03u64;
    for _ in 0..1_000 {
        let len = (next_u64(&mut state) % 72) as usize;
        let bytes: Vec<u8> =
            (0..len).map(|_| ALPHABET[(next_u64(&mut state) as usize) % ALPHABET.len()]).collect();
        let text = std::str::from_utf8(&bytes).expect("ASCII alphabet");
        for caret in [0, len / 2, len] {
            assert_eq!(
                match_bracket(text, caret),
                ref_match_bracket(text, caret),
                "text={text:?} caret={caret}",
            );
        }
        for (idx, &b) in bytes.iter().enumerate() {
            if matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}') {
                assert_eq!(
                    match_bracket(text, idx),
                    ref_match_bracket(text, idx),
                    "text={text:?} caret={idx}",
                );
            }
        }
    }
}
