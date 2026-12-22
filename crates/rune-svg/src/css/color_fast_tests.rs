use super::*;

#[test]
fn front_coded_stream_round_trips_all_entries_and_block_headers() {
    assert_eq!(NAMED_COLOR_COUNT, 148);
    assert_eq!(NAMED_COLOR_BLOCK_SIZE, 32);
    assert_eq!(NAMED_COLOR_BLOCK_COUNT, 5);
    assert_eq!(NAMED_COLOR_BLOCK_OFFS.len(), NAMED_COLOR_BLOCK_COUNT);
    assert_eq!(NAMED_COLOR_BLOCK_OFFS[0], 0);
    assert_eq!(NAMED_COLOR_HEADERS.len(), NAMED_COLOR_COUNT);
    assert_eq!(NAMED_COLOR_RGB.len(), NAMED_COLOR_COUNT);

    for pair in RAW.windows(2) {
        let prev = pair[0].0;
        let cur = pair[1].0;
        assert_eq!(prev.cmp(cur), std::cmp::Ordering::Less, "{prev} must precede {cur}");
        assert!(bytes_lt(prev.as_bytes(), cur.as_bytes()), "{prev} must precede {cur}");
    }

    let mut pos = 0usize;
    let mut buf = [0u8; MAX_NAMED_COLOR_LEN];
    for block in 0..NAMED_COLOR_BLOCK_COUNT {
        assert_eq!(pos, usize::from(NAMED_COLOR_BLOCK_OFFS[block]), "block {block} offset mismatch");
        let start_idx = block * NAMED_COLOR_BLOCK_SIZE;
        let end_idx = (start_idx + NAMED_COLOR_BLOCK_SIZE).min(NAMED_COLOR_COUNT);
        assert_eq!(block_first_name(block), RAW[start_idx].0.as_bytes(), "block {block} restart key");
        for (offset, &(expected_name, expected_rgb)) in RAW[start_idx..end_idx].iter().enumerate() {
            let idx = start_idx + offset;
            let (shared, suffix_len, suffix_start) =
                decode_suffix_span(NAMED_COLOR_HEADERS[idx], &NAMED_COLOR_SUFFIXES, pos);
            if offset == 0 {
                assert_eq!(shared, 0, "restart entry {idx} must reset shared prefix");
            }
            assert!(shared <= NAMED_COLOR_MAX_SHARED, "entry {idx} shared prefix overflow");
            assert!(suffix_len >= 1, "entry {idx} must carry a non-empty suffix");
            let suffix_end = suffix_start + suffix_len;
            let len = shared + suffix_len;
            assert!(len <= MAX_NAMED_COLOR_LEN, "entry {idx} exceeds max length");
            buf[shared..len].copy_from_slice(&NAMED_COLOR_SUFFIXES[suffix_start..suffix_end]);
            pos = suffix_end;
            assert_eq!(std::str::from_utf8(&buf[..len]), Ok(expected_name), "entry {idx}");
            assert_eq!(NAMED_COLOR_RGB[idx], expected_rgb, "rgb {idx}");
        }
    }
    assert_eq!(pos, NAMED_COLOR_SUFFIXES.len(), "trailing bytes in suffix stream");
}

#[test]
fn shared_prefix_len_clamps_to_four_bits() {
    assert_eq!(shared_prefix_len(b"", b""), 0);
    assert_eq!(shared_prefix_len(b"aqua", b"blue"), 0);
    assert_eq!(shared_prefix_len(b"aqua", b"aquamarine"), 4);
    assert_eq!(shared_prefix_len(b"lightslategray", b"lightslategrey"), 12);
    assert_eq!(
        shared_prefix_len(b"abcdefghijklmnopqr", b"abcdefghijklmnopqs"),
        NAMED_COLOR_MAX_SHARED
    );
    assert_eq!(
        shared_prefix_len(b"lightgoldenrodyellow", b"lightgoldenrodyellow"),
        NAMED_COLOR_MAX_SHARED
    );
}

#[test]
fn pack_and_decode_exercise_escape_byte_and_shared_prefix_clamp() {
    const SYNTH: [(&str, [u8; 3]); 7] = [
        ("abcdefghijklmno", [1, 0, 0]),
        ("bbbbbbbbbbbbbbbb", [2, 0, 0]),
        ("bbbbbbbbbbbbbbbba", [3, 0, 0]),
        ("bzzzzzzzzzzzzzzzz", [4, 0, 0]),
        ("lightgoldenrodyello", [5, 0, 0]),
        ("lightgoldenrodyellow", [6, 0, 0]),
        ("mmmmmmmmmmmmmmmmmmmm", [7, 0, 0]),
    ];
    const SYNTH_LEN: usize = suffix_stream_len(&SYNTH);
    const PACKED_SYNTH: ([u16; 1], [u8; 7], [u8; SYNTH_LEN]) = pack_names(&SYNTH);
    let (block_offs, headers, suffixes) = PACKED_SYNTH;
    assert_eq!(block_offs, [0]);
    assert_eq!(headers, [0x0E, 0x0F, 0xF1, 0x1F, 0x0F, 0xF4, 0x0F]);
    assert_eq!(SYNTH_LEN, 97);

    let mut pos = 0usize;
    let mut buf = [0u8; MAX_NAMED_COLOR_LEN];
    for (idx, &(expected_name, _)) in SYNTH.iter().enumerate() {
        let (shared, suffix_len, suffix_start) = decode_suffix_span(headers[idx], &suffixes, pos);
        assert!(shared <= NAMED_COLOR_MAX_SHARED, "synthetic {idx} shared overflow");
        let suffix_end = suffix_start + suffix_len;
        let len = shared + suffix_len;
        buf[shared..len].copy_from_slice(&suffixes[suffix_start..suffix_end]);
        pos = suffix_end;
        assert_eq!(std::str::from_utf8(&buf[..len]), Ok(expected_name), "synthetic {idx}");
    }
    assert_eq!(pos, suffixes.len());
}

#[test]
fn parse_named_color_matches_every_entry_and_case_variants() {
    for &(name, rgb) in &RAW {
        assert_eq!(parse_named_color(name), Some(rgb), "lowercase {name}");
        let upper = name.to_ascii_uppercase();
        assert_eq!(parse_named_color(&upper), Some(rgb), "uppercase {name}");
        let mixed: String = name
            .bytes()
            .enumerate()
            .map(|(i, b)| if i % 2 == 0 { b.to_ascii_uppercase() as char } else { b as char })
            .collect();
        assert_eq!(parse_named_color(&mixed), Some(rgb), "mixed {name}");
    }
}

#[test]
fn parse_named_color_handles_boundaries_and_near_misses() {
    for idx in [0usize, 1, 31, 32, 33, 63, 64, 65, 95, 96, 97, 127, 128, 129, 146, 147] {
        let (name, rgb) = RAW[idx];
        assert_eq!(parse_named_color(name), Some(rgb), "boundary idx {idx} ({name})");
    }
    assert_eq!(parse_named_color("lightgoldenrodyellow"), Some([250, 250, 210]));
    assert_eq!(parse_named_color("lightslategray"), Some([119, 136, 153]));
    assert_eq!(parse_named_color("lightslategrey"), Some([119, 136, 153]));

    let invalid = [
        "",
        "a",
        "aliceblud",
        "alicebluf",
        "aliceblu",
        "alicebluee",
        "darkrec",
        "darkree",
        "lavenderblusg",
        "lavenderblusi",
        "midnightblud",
        "midnightbluf",
        "sienmz",
        "siennb",
        "z",
        "yellowgreenx",
        "yellowgree",
        "lightgoldenrodyello",
        "lightgoldenrodyellowx",
        "lightslategraz",
        "lightslategrez",
        "mediumspringgree",
        "mediumspringgreenx",
        "transparent",
        "currentcolor",
        "rebeccapurpl",
        "red ",
        " red",
        "red\0",
        "re\u{00e9}",
        "caf\u{00e9}",
        "123456",
        "#ff0000",
        "rgb(0,0,0)",
        "xxxxxxxxxxxxxxxxxxxxx",
    ];
    for bad in invalid {
        assert_eq!(parse_named_color(bad), None, "expected None for {bad:?}");
    }

    for &(name, _) in &RAW {
        let shorter = &name[..name.len() - 1];
        if !RAW.iter().any(|&(other, _)| other == shorter) {
            assert_eq!(parse_named_color(shorter), None, "truncated {shorter:?}");
        }
        let longer = format!("{name}a");
        if !RAW.iter().any(|&(other, _)| other == longer.as_str()) {
            assert_eq!(parse_named_color(&longer), None, "extended {longer:?}");
        }
    }

    assert_eq!(parse_color("  LIGHTGOLDENRODYELLOW  ", [1, 2, 3, 4]), Some([250, 250, 210, 255]));
    assert_eq!(parse_color("aliceblue", [1, 2, 3, 4]), Some([240, 248, 255, 255]));
    assert_eq!(parse_color("yellowgreen", [1, 2, 3, 4]), Some([154, 205, 50, 255]));
    assert_eq!(parse_color("transparent", [1, 2, 3, 4]), Some([0, 0, 0, 0]));
    assert_eq!(parse_color("currentColor", [1, 2, 3, 4]), Some([1, 2, 3, 4]));
}
