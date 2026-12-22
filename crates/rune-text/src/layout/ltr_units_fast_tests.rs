//! Parity and boundary tests for `ltr_units`'s SWAR ASCII word scanner, UTF-8 lead-byte
//! whitespace skipper, and linear-time bracket peeling.

use super::*;

const ALL_UNICODE_WS: [char; 25] = [
    '\u{0009}', '\u{000A}', '\u{000B}', '\u{000C}', '\u{000D}', '\u{0020}', '\u{0085}',
    '\u{00A0}', '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}',
    '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200A}', '\u{2028}',
    '\u{2029}', '\u{202F}', '\u{205F}', '\u{3000}',
];

const NON_WS_NEIGHBORS: [char; 16] = [
    '\u{0008}', '\u{000E}', '\u{001C}', '\u{001D}', '\u{001E}', '\u{001F}', '\u{00A1}',
    '\u{180E}', '\u{200B}', '\u{200C}', '\u{200D}', '\u{2060}', '\u{FEFF}', '\u{3001}',
    '\u{6F22}', '\u{1F680}',
];

fn ref_unit(word: &str) -> Option<Range<usize>> {
    let (mut a, mut b) = (0, word.len());
    while let Some(c) =
        word[a..b].chars().next().filter(|c| OPEN.contains(c) && !closes_inside(&word[a..b], *c))
    {
        a += c.len_utf8();
    }
    while let Some(c) = word[a..b]
        .chars()
        .next_back()
        .filter(|c| END.contains(c) && !(CLOSE.contains(c) && opens_inside(&word[a..b], *c)))
    {
        b -= c.len_utf8();
    }
    let core = &word[a..b];
    if !core.bytes().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let ok = if core.is_ascii() {
        core.bytes().any(|c| !c.is_ascii_alphanumeric())
    } else {
        (core.starts_with(['/', '~', '.']) && core.contains(['/', '\\']))
            || drive(core)
            || (core.contains(['/', '\\']) && extension(core))
    };
    ok.then_some(a..b)
}

fn ref_ltr_units(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    for word in text.split(char::is_whitespace) {
        let start = at;
        at += word.len() + text[start + word.len()..].chars().next().map_or(0, char::len_utf8);
        if let Some(r) = ref_unit(word) {
            out.push(start + r.start..start + r.end);
        }
    }
    out
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn check_swar_word(lanes: [u8; 8]) {
    let w = u64::from_le_bytes(lanes);
    let mut want_non_alnum = 0_u64;
    let mut want_stop = 0_u64;
    for (idx, &b) in lanes.iter().enumerate() {
        let bit = 0x80_u64 << (idx * 8);
        if !b.is_ascii_alphanumeric() {
            want_non_alnum |= bit;
        }
        if b >= 0x80 || matches!(b, b' ' | 0x09..=0x0D) {
            want_stop |= bit;
        }
    }
    assert_eq!(non_ascii_alnum_mask(w), want_non_alnum, "alnum mask for {lanes:?}");
    assert_eq!(ascii_ws_or_non_ascii_mask(w), want_stop, "stop mask for {lanes:?}");
}

#[test]
fn swar_masks_match_all_256_bytes_and_random_words() {
    let fills = [0x00_u8, 0x08, 0x09, 0x0D, 0x0E, b' ', b'0', b'A', b'a', 0x7F, 0x80, 0xFF];
    for fill in fills {
        for lane in 0_usize..8 {
            for b in 0_u8..=255 {
                let mut lanes = [fill; 8];
                lanes[lane] = b;
                check_swar_word(lanes);
            }
        }
    }
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    for _ in 0..20_000 {
        check_swar_word(next_u64(&mut rng).to_le_bytes());
    }
}

#[test]
fn whitespace_helpers_match_char_is_whitespace_for_all_scalars() {
    let mut total = 0_usize;
    for b in 0_u8..128 {
        let want = char::from(b).is_whitespace();
        assert_eq!(is_ascii_ws(b), want, "ascii ws mismatch for {b:#04x}");
        if want {
            total += 1;
        }
    }
    let mut buf = [0_u8; 4];
    for ch in '\u{0080}'..=char::MAX {
        let enc = ch.encode_utf8(&mut buf).as_bytes();
        let want = if ch.is_whitespace() {
            total += 1;
            enc.len()
        } else {
            0
        };
        assert_eq!(
            non_ascii_ws_len(enc, 0),
            want,
            "non-ascii ws mismatch for U+{:04X}",
            u32::from(ch)
        );
        assert_eq!(
            utf8_lead_len(enc[0]),
            enc.len(),
            "lead len mismatch for U+{:04X}",
            u32::from(ch)
        );
    }
    assert_eq!(total, ALL_UNICODE_WS.len());
    for ch in ALL_UNICODE_WS {
        assert!(ch.is_whitespace());
        if !ch.is_ascii() {
            let enc = ch.encode_utf8(&mut buf).as_bytes();
            assert!(matches!(enc[0], 0xC2 | 0xE1 | 0xE2 | 0xE3));
            for cut in 1..enc.len() {
                assert_eq!(non_ascii_ws_len(&enc[..cut], 0), 0);
            }
            let mut padded = vec![b'x'; 3];
            padded.extend_from_slice(enc);
            padded.push(b'y');
            assert_eq!(non_ascii_ws_len(&padded, 3), enc.len());
        }
    }
    for ch in NON_WS_NEIGHBORS {
        assert!(!ch.is_whitespace(), "unexpected ws U+{:04X}", u32::from(ch));
    }
}

#[test]
fn bracket_bits_match_ascii_masks_and_disjoint_invariants() {
    for b in 0_u8..128 {
        let ob = open_bracket_bit(b);
        let cb = close_bracket_bit(b);
        let paired_open = in_mask(OPEN_ASCII, b) && pair_byte(b) != b;
        assert_eq!(ob != 0, paired_open, "open bit mismatch for {b:#04x}");
        assert_eq!(cb != 0, in_mask(CLOSE_ASCII, b), "close bit mismatch for {b:#04x}");
        if paired_open {
            assert_eq!(ob.count_ones(), 1);
            assert_eq!(ob, close_bracket_bit(pair_byte(b)));
        }
        if cb != 0 {
            assert_eq!(cb.count_ones(), 1);
            assert_eq!(cb, open_bracket_bit(pair_byte(b)));
        }
        assert!(!(in_mask(OPEN_ASCII, b) && in_mask(CLOSE_ASCII, b)));
        assert!(!(in_mask(END_ASCII, b) && paired_open));
    }
    for &c in OPEN {
        assert!(!CLOSE.contains(&c));
        if !c.is_ascii() {
            assert_eq!(pair(c), c);
        }
    }
    for &c in END {
        if !c.is_ascii() {
            assert!(!CLOSE.contains(&c));
            assert_eq!(pair(c), c);
        }
    }
    assert!(CLOSE.iter().all(char::is_ascii));
}

#[test]
fn unicode_whitespace_and_neighbors_parity() {
    for ws in ALL_UNICODE_WS {
        let cases = [
            ws.to_string(),
            format!("{ws}{ws}"),
            format!("a-b{ws}c-d"),
            format!("foo{ws}bar"),
            format!("{ws}{ws}--flag{ws}renderView(){ws}"),
            format!("   {ws}  dir/caf\u{00E9}.rs  {ws}\t"),
        ];
        for s in &cases {
            assert_eq!(ltr_units(s), ref_ltr_units(s), "mismatch for {s:?}");
        }
    }
    let extra_neighbors = ['\u{0645}', '\u{05D0}', '\u{00E9}', '\u{00DF}', '\u{0416}', '\u{2066}'];
    for ch in NON_WS_NEIGHBORS.into_iter().chain(extra_neighbors) {
        let cases = [
            ch.to_string(),
            format!("foo{ch}bar"),
            format!("a-b{ch}c-d"),
            format!("dir/{ch}.rs"),
            format!("({ch}a-b{ch})"),
        ];
        for s in &cases {
            assert_eq!(ltr_units(s), ref_ltr_units(s), "neighbor mismatch for {s:?}");
        }
    }
}

#[test]
fn chunk_and_space_run_boundaries_zero_to_65() {
    for n in 0_usize..=65 {
        let alnum = "a".repeat(n);
        let spaces = " ".repeat(n);
        let dashes = "-".repeat(n);
        let cases = [
            alnum.clone(),
            format!("{alnum}-"),
            format!("-{alnum}"),
            format!("{alnum}."),
            format!("{alnum}-."),
            format!("({alnum})"),
            format!("{alnum} a-b"),
            format!("{alnum}-z x"),
            spaces.clone(),
            format!("{spaces}a-b"),
            format!("a-b{spaces}"),
            format!("a-b{spaces}c-d"),
            format!("plain{spaces}words"),
            format!("{spaces}\t\u{00A0}\u{3000}{spaces}v1.2"),
            dashes,
        ];
        for s in &cases {
            assert_eq!(ltr_units(s), ref_ltr_units(s), "boundary n={n} mismatch for {s:?}");
        }
        assert_eq!(skip_spaces(spaces.as_bytes(), 0), n);
        assert_eq!(skip_ws(spaces.as_bytes(), 0), n);
    }
    for prefix_len in [0_usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 65] {
        let mut alnum_buf = vec![b'a'; prefix_len + 1];
        let mut sym_buf = vec![b'-'; prefix_len + 1];
        for term in 0_u8..=255 {
            alnum_buf[prefix_len] = term;
            let want_alnum =
                if term.is_ascii_alphanumeric() { prefix_len + 1 } else { prefix_len };
            assert_eq!(scan_ascii_alnum(&alnum_buf, 0), want_alnum);

            sym_buf[prefix_len] = term;
            let want_sym =
                if term >= 0x80 || is_ascii_ws(term) { prefix_len } else { prefix_len + 1 };
            assert_eq!(scan_ascii_non_ws(&sym_buf, 0), want_sym);
        }
    }
}

#[test]
fn nested_and_unbalanced_brackets_parity() {
    let fixed = [
        "",
        "()",
        "[]",
        "{}",
        "<>",
        "(((",
        ")))",
        "(a)",
        "[a]",
        "{a}",
        "<a>",
        "(a-b)",
        "((a-b))",
        "((a-b)))",
        "(((a-b))",
        "(a-b]",
        "[a-b)",
        "([a-b)]",
        "([a-b])",
        "((([a-b]",
        "[a-b])))",
        "([{[a-b",
        "a-b]})]",
        ")))a",
        "a(((",
        "\"'([a-b])'\"",
        "\"\"''",
        "\u{201C}(((\u{00AB}a-b\u{00BB})))\u{201D}",
        "\u{201C}(((\u{00AB}a-b\u{00BB}\u{201D}",
        "\u{2018}(dir/caf\u{00E9}.rs)\u{2019}",
        "\u{2018}(((dir/caf\u{00E9}.rs\u{2019}\u{060C}\u{2026}",
    ];
    for s in fixed {
        assert_eq!(ltr_units(s), ref_ltr_units(s), "fixed bracket mismatch for {s:?}");
    }
    let depths = [
        0_usize, 1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 48, 63, 64, 65, 127, 128, 255, 256,
    ];
    for d in depths {
        let open_p = "(".repeat(d);
        let close_p = ")".repeat(d);
        let mixed_o = "([{\"'<".repeat(d / 6 + 1);
        let mixed_c = ")]}\"'>".repeat(d / 6 + 1);
        let cases = [
            format!("{open_p}a-b"),
            format!("{open_p}foo"),
            format!("a-b{close_p}"),
            format!("foo{close_p}"),
            format!("{open_p}a-b{close_p}"),
            format!("{open_p}foo]"),
            format!("{open_p}a-b]"),
            format!("[foo{close_p}"),
            format!("[a-b{close_p}"),
            open_p,
            close_p,
            format!("{mixed_o}a-b"),
            format!("a-b{mixed_c}"),
            format!("{mixed_o}a-b{mixed_c}"),
        ];
        for s in &cases {
            assert_eq!(ltr_units(s), ref_ltr_units(s), "depth={d} mismatch for {s:?}");
        }
    }
    // Deep unbalanced bracket runs run in linear time; assert exact known slice bounds directly.
    let deep = 2_048_usize;
    let lead = format!("{}a-b", "(".repeat(deep));
    assert_eq!(ltr_units(&lead), [deep..deep + 3]);
    let trail = format!("a-b{}", ")".repeat(deep));
    assert_eq!(ltr_units(&trail), [0..3]);
    let lead_uni = format!("{}dir/caf\u{00E9}.rs", "(".repeat(deep));
    assert_eq!(ltr_units(&lead_uni), [deep..lead_uni.len()]);
}

#[test]
fn all_128_ascii_bytes_parity() {
    for b in 0_u8..128 {
        let ch = char::from(b);
        let cases = [
            ch.to_string(),
            format!("a{ch}b"),
            format!("{ch}a-b{ch}"),
            format!("({ch}a-b{ch})"),
            format!("a{ch}\u{00E9}/f.rs"),
        ];
        for s in &cases {
            assert_eq!(ltr_units(s), ref_ltr_units(s), "ascii {b:#04x} mismatch for {s:?}");
        }
    }
}

#[test]
fn randomized_ascii_and_unicode_parity() {
    const ASCII_POOL: &[u8] =
        b"abAZ09 \t\n\x0b\x0c\r\x00\x08\x1c\x1f\x7f([{\"'<)]}>.,;:!?/-_\\:~";
    const UNI_POOL: &[char] = &[
        'a', 'Z', '0', ' ', '\t', '\u{000B}', '\u{0085}', '\u{00A0}', '\u{1680}', '\u{2000}',
        '\u{200A}', '\u{2028}', '\u{202F}', '\u{205F}', '\u{3000}', '\u{00A1}', '\u{180E}',
        '\u{200B}', '\u{FEFF}', '\u{3001}', '(', '[', '{', '<', ')', ']', '}', '>', '"', '\'',
        '.', ',', '/', '\\', ':', '-', '_', '~', '\u{00AB}', '\u{00BB}', '\u{201C}', '\u{201D}',
        '\u{2018}', '\u{2019}', '\u{060C}', '\u{061B}', '\u{061F}', '\u{06D4}', '\u{2026}',
        '\u{00E9}', '\u{0648}', '\u{05D0}', '\u{6F22}', '\u{1F680}',
    ];
    let mut rng = 0xD1B5_4A32_D192_ED03_u64;
    let mut s = String::new();
    for _ in 0..2_000 {
        s.clear();
        let len = (next_u64(&mut rng) % 65) as usize;
        for _ in 0..len {
            let idx = (next_u64(&mut rng) % ASCII_POOL.len() as u64) as usize;
            s.push(char::from(ASCII_POOL[idx]));
        }
        assert_eq!(ltr_units(&s), ref_ltr_units(&s), "rand ascii mismatch for {s:?}");
    }
    for _ in 0..2_000 {
        s.clear();
        let len = (next_u64(&mut rng) % 65) as usize;
        for _ in 0..len {
            let idx = (next_u64(&mut rng) % UNI_POOL.len() as u64) as usize;
            s.push(UNI_POOL[idx]);
        }
        assert_eq!(ltr_units(&s), ref_ltr_units(&s), "rand unicode mismatch for {s:?}");
    }
}
