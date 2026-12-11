use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::{Route, is_emoji, is_keyboard_symbol, is_math_alphanumeric, is_math_operator, is_math_symbol, routes, routes_into};

/// Naive reference implementation over full `text.grapheme_indices(true)` for differential testing.
fn naive_routes(text: &str) -> Vec<(Range<usize>, Route)> {
    let mut out: Vec<(Range<usize>, Route)> = Vec::new();
    if text.is_ascii() {
        return out;
    }
    let mut push = |range: Range<usize>, route| match out.last_mut() {
        Some((last, r)) if *r == route && last.end == range.start => last.end = range.end,
        _ => out.push((range, route)),
    };
    for (i, g) in text.grapheme_indices(true) {
        if is_emoji(g) {
            push(i..i + g.len(), Route::Emoji);
            continue;
        }
        if g.chars().any(is_keyboard_symbol) {
            push(i..i + g.len(), Route::Keyboard);
            continue;
        }
        for (j, ch) in g.char_indices() {
            if is_math_symbol(ch) {
                push(i + j..i + j + ch.len_utf8(), Route::Math);
            }
        }
    }
    out
}

#[test]
fn ascii_codepoints_never_trigger_routes() {
    let mut all_ascii = String::with_capacity(128);
    for b in 0u8..=0x7F {
        let ch = char::from(b);
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        assert!(!is_emoji(s), "ASCII byte 0x{b:02X} must not match is_emoji");
        assert!(
            !is_keyboard_symbol(ch),
            "ASCII byte 0x{b:02X} must not match is_keyboard_symbol"
        );
        assert!(
            !is_math_alphanumeric(ch) && !is_math_operator(ch),
            "ASCII byte 0x{b:02X} must not match math predicates"
        );
        assert!(
            routes(s).is_empty(),
            "ASCII byte 0x{b:02X} must produce no routes"
        );
        all_ascii.push(ch);
    }
    assert!(routes(&all_ascii).is_empty());
}

#[test]
fn routes_into_matches_naive_across_prose_keycaps_zwj_flags_and_selectors() {
    let cases: &[&str] = &[
        "",
        "a",
        "1234567",
        "12345678",
        "123456789",
        "The quick brown fox jumps over the lazy dog 0123456789 #*!",
        "Here\u{2019}s a long English paragraph with smart quotes \u{201C}like this\u{201D} \u{2014} and an em-dash \u{2022} bullet \u{2192} arrow.",
        "\u{2014} leading em-dash followed by a very long ASCII tail of plain English words.",
        "A very long ASCII prefix of plain English words ending with a smart quote\u{2019}",
        // Keycaps: with FE0F, without FE0F, with FE0E, adjacent, and surrounded by ASCII.
        "1\u{FE0F}\u{20E3}",
        "#\u{FE0F}\u{20E3}",
        "*\u{FE0F}\u{20E3}",
        "0\u{FE0F}\u{20E3}9\u{FE0F}\u{20E3}",
        "1\u{20E3}#\u{20E3}*\u{20E3}",
        "1\u{FE0E}\u{20E3}",
        "Step 1\u{FE0F}\u{20E3}: press #\u{FE0F}\u{20E3} or *\u{FE0F}\u{20E3} to continue.",
        "1\u{FE0F}\u{20E3}#\u{FE0F}\u{20E3}*\u{FE0F}\u{20E3}",
        "abcdefgh1\u{FE0F}\u{20E3}ijklmnop",
        // ASCII + combining marks / variation selectors.
        "a\u{FE0F}",
        "a\u{FE0E}",
        "a\u{0301}",
        "a\u{0301}\u{FE0F}",
        "a\u{0301}\u{FE0E}",
        "prefix a\u{FE0F} middle b\u{FE0E} suffix",
        // CRLF interactions with emoji, keycaps, variation selectors, Prepend, combining marks, and keyboard glyphs.
        "\u{1F525}\r\n\u{1F525}",
        "\u{1F525}\r\n1\u{FE0F}\u{20E3}",
        "hello\r\n\u{FE0F}world",
        "hello\r\u{FE0F}world",
        "\r\n\u{2318}\r\n",
        "1\u{FE0F}\u{20E3}\r\n#\u{FE0F}\u{20E3}",
        "\u{0600}\r\n",
        "\u{0600}\r\n1\u{FE0F}\u{20E3}",
        "\u{00E9}\r\n\u{0301}",
        "\u{00E9}\r\n\u{FE0F}",
        "a\r\u{0301}",
        // ZWJ emoji clusters, skin tones, and tag sequences.
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
        "Family: \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466} and dev \u{1F469}\u{200D}\u{1F4BB}!",
        "\u{1F3F3}\u{FE0F}\u{200D}\u{1F308} \u{1F469}\u{1F3FD}\u{200D}\u{1F91D}\u{200D}\u{1F468}\u{1F3FF}",
        "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
        "\u{1F525}\u{FE0F}\u{200D}1\u{FE0F}\u{20E3}",
        // Regional indicators (even, odd, single-ASCII separated, multi-ASCII separated).
        "\u{1F1FA}\u{1F1F8}",
        "\u{1F1FA}\u{1F1F8}\u{1F1EB}\u{1F1F7}\u{1F1EF}\u{1F1F5}",
        "a\u{1F1FA}\u{1F1F8}b\u{1F1EB}\u{1F1F7}c",
        "\u{1F1FA}\u{1F1F8}  \u{1F1EB}\u{1F1F7}",
        "\u{1F1E6}\u{1F1E7}\u{1F1E8}  \u{1F1E9}",
        "\u{1F1E6}\u{1F1E7}\u{1F1E8}d\u{1F1E9}",
        // Variation selectors FE0E / FE0F on text-default symbols and keyboard glyphs.
        "\u{2764}\u{FE0F} vs \u{2764}\u{FE0E} and \u{2600}\u{FE0F} vs \u{2600}\u{FE0E} and \u{2714}\u{FE0F} vs \u{2713}\u{FE0E}",
        "Press \u{2318}\u{21E7}K, \u{21A9}\u{FE0E}, \u{23CF}\u{FE0E}, not \u{21A9}\u{FE0F} or \u{23CF}\u{FE0F}, then \u{238B} \u{21E5} A \u{2192} B",
        "\u{2318}\u{FE0E}\u{2318}\u{FE0F}\u{2318}",
        // Math alphanumerics and Letterlike Symbols holes.
        "\u{211D}",
        "\u{210E}\u{212C}",
        "For all \u{1D465} \u{2208} \u{211D} \u{2014} let \u{1D453}: \u{211D} \u{2192} \u{211D}, \u{1D453}(\u{1D465}) = \u{1D44E}\u{1D465}\u{00B2} + \u{1D44F}",
        // UAX #29 GB9b Prepend followed by ASCII and Extend.
        "\u{0600}a",
        "\u{0600}a\u{FE0F}",
        "\u{0600}1\u{FE0F}\u{20E3}",
        "long ascii prefix \u{0600}a\u{FE0F} long ascii suffix",
        "\u{1F525}\u{0600}a\u{FE0F}\u{2318}",
        // Single-byte and two-byte ASCII bridges between routed runs.
        "\u{2318}\u{21E7}\u{1F525}\u{211D}",
        "\u{2318}a\u{1F525}b\u{211D}",
        "\u{2318}  \u{1F525}  \u{211D}",
        "\u{1F525}a1\u{FE0F}\u{20E3}",
        "\u{1F525}aa1\u{FE0F}\u{20E3}",
    ];

    let mut scratch = Vec::new();
    for &case in cases {
        let expected = naive_routes(case);
        assert_eq!(routes(case), expected, "routes mismatch for {case:?}");
        routes_into(case, &mut scratch);
        assert_eq!(scratch, expected, "routes_into mismatch for {case:?}");
    }
}

#[test]
fn routes_into_alignment_sweep_matches_naive() {
    let tokens = [
        "\u{2019}",
        "\u{2014}",
        "1\u{FE0F}\u{20E3}",
        "#\u{20E3}",
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
        "\u{1F1FA}\u{1F1F8}",
        "\u{2318}\u{FE0E}",
        "\u{21A9}\u{FE0F}",
        "\u{211D}",
        "\u{0600}a\u{FE0F}",
    ];
    let mut text = String::new();
    let mut scratch = Vec::new();
    for (ti, &tok_a) in tokens.iter().enumerate() {
        let tok_b = tokens[(ti + 3) % tokens.len()];
        for lead in 0..=18 {
            for gap in [0, 1, 2, 3, 7, 8, 9, 16] {
                let trail = (lead + gap) % 17;
                text.clear();
                for _ in 0..lead {
                    text.push('x');
                }
                text.push_str(tok_a);
                for _ in 0..gap {
                    text.push(' ');
                }
                text.push_str(tok_b);
                for _ in 0..trail {
                    text.push('z');
                }
                let expected = naive_routes(&text);
                routes_into(&text, &mut scratch);
                assert_eq!(
                    scratch, expected,
                    "alignment sweep mismatch (lead={lead}, gap={gap}, trail={trail}): {text:?}"
                );
            }
        }
    }
}

#[test]
fn routes_into_reuses_buffer_and_clears_previous_results() {
    let mut buf = Vec::new();
    let rich =
        "Launch \u{1F680} with \u{2318}\u{21E7}P for \u{211D} and 1\u{FE0F}\u{20E3} plus \u{1F525}";
    routes_into(rich, &mut buf);
    assert_eq!(buf.len(), 5);
    let cap = buf.capacity();
    assert!(cap >= 5);

    // Pure ASCII clears the buffer without dropping capacity.
    routes_into("plain ascii sentence without any routes", &mut buf);
    assert!(buf.is_empty());
    assert!(buf.capacity() >= cap);

    // Non-routed Unicode punctuation also clears cleanly and keeps capacity.
    routes_into(
        "Smart quotes \u{201C}hello\u{201D} \u{2014} no routes here.",
        &mut buf,
    );
    assert!(buf.is_empty());
    assert!(buf.capacity() >= cap);

    // Subsequent routed text reuses the same allocation.
    let ptr_before = buf.as_ptr();
    routes_into("One \u{1F525} and \u{2318}", &mut buf);
    assert_eq!(buf.len(), 2);
    assert_eq!(buf.as_ptr(), ptr_before);
}
#[test]
fn formal_math_operators_route_to_math_without_hijacking_prose_comparisons() {
    for op in ['∀', '∃', '∈', '∉', '∩', '∪', '⊂', '⊆', '⊕', '⊗', '∇', '≡', '∝', '⊥', '∥', '⌈', '⌉', '⌊', '⌋', '⟨', '⟩'] {
        let s = op.to_string();
        assert_eq!(routes(&s), vec![(0..s.len(), Route::Math)], "expected Route::Math for {op:?}");
    }
    // Common prose comparisons and arrows stay unrouted so primary UI fonts handle them directly.
    assert!(routes("Item · next… threshold ≥ 95% and a ≤ b ≠ c → d").is_empty());
}
