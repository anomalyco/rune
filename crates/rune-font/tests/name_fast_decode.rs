//! Integration tests for zero-throwaway `Name::get`, SWAR ASCII UTF-16BE decoding,
//! and lazy `LocalizedString` language lookup.

use core::fmt::Debug;

use rune_font::{LocalizedString, Name, name_id};

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn utf16be(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

fn build_name(
    version: u16,
    records: &[(u16, u16, u16, u16, &[u8])],
    lang_tags: &[&[u8]],
) -> Vec<u8> {
    let mut storage = Vec::new();
    let mut raw_records = Vec::with_capacity(records.len());
    for &(platform, encoding, language, id, bytes) in records {
        let offset = u16::try_from(storage.len()).expect("storage offset fits u16");
        let length = u16::try_from(bytes.len()).expect("record length fits u16");
        storage.extend_from_slice(bytes);
        raw_records.push((platform, encoding, language, id, length, offset));
    }
    let mut raw_tags = Vec::with_capacity(lang_tags.len());
    for &tag in lang_tags {
        let offset = u16::try_from(storage.len()).expect("tag offset fits u16");
        let length = u16::try_from(tag.len()).expect("tag length fits u16");
        storage.extend_from_slice(tag);
        raw_tags.push((length, offset));
    }
    build_raw_name(version, &raw_records, &raw_tags, &storage)
}

fn build_raw_name(
    version: u16,
    records: &[(u16, u16, u16, u16, u16, u16)],
    lang_tags: &[(u16, u16)],
    storage: &[u8],
) -> Vec<u8> {
    let extra = if version == 1 {
        2 + lang_tags.len() * 4
    } else {
        0
    };
    let storage_offset = u16::try_from(6 + records.len() * 12 + extra).expect("header fits u16");
    let mut out = Vec::with_capacity(usize::from(storage_offset) + storage.len());
    put_u16(&mut out, version);
    put_u16(&mut out, u16::try_from(records.len()).expect("count fits u16"));
    put_u16(&mut out, storage_offset);
    for &(platform, encoding, language, id, length, offset) in records {
        for field in [platform, encoding, language, id, length, offset] {
            put_u16(&mut out, field);
        }
    }
    if version == 1 {
        put_u16(&mut out, u16::try_from(lang_tags.len()).expect("tag count fits u16"));
        for &(length, offset) in lang_tags {
            put_u16(&mut out, length);
            put_u16(&mut out, offset);
        }
    }
    out.extend_from_slice(storage);
    out
}

fn assert_localized_traits<T: Clone + Copy + Debug>(_: &T) {}

#[test]
fn name_get_precedence_ties_and_early_exit() {
    let fam = name_id::FAMILY;
    let ladder = [
        (3u16, 0u16, 0x040Cu16, "win0-fr", utf16be("win0-fr")),
        (1, 0, 1, "mac-fr", b"mac-fr".to_vec()),
        (3, 0, 0x0409, "win0-us", utf16be("win0-us")),
        (3, 1, 0x040C, "win1-fr", utf16be("win1-fr")),
        (3, 1, 0x0809, "win1-gb", utf16be("win1-gb")),
        (1, 0, 0, "mac-en", b"mac-en".to_vec()),
        (0, 3, 1, "uni-lang1", utf16be("uni-lang1")),
        (0, 3, 0, "uni-lang0", utf16be("uni-lang0")),
        (3, 1, 0x0409, "win1-us", utf16be("win1-us")),
        (3, 10, 0x0409, "win10-us", utf16be("win10-us")),
    ];
    for count in 1..=ladder.len() {
        let recs: Vec<_> = ladder[..count]
            .iter()
            .map(|(p, e, l, _, b)| (*p, *e, *l, fam, b.as_slice()))
            .collect();
        let buf = build_name(0, &recs, &[]);
        let name = Name::parse(&buf).unwrap();
        assert_eq!(name.get(fam).as_deref(), Some(ladder[count - 1].3));
    }

    // Equal-rank ties keep the first decodable record; unsupported encodings are skipped.
    let (a, b, c) = (utf16be("First10"), utf16be("Second10"), utf16be("Win1"));
    let tie_buf = build_name(
        0,
        &[
            (3, 2, 0x0409, fam, b"unsupported"),
            (1, 1, 0, fam, b"unsupported"),
            (3, 1, 0x0409, fam, &c),
            (3, 10, 0x0409, fam, &a),
            (3, 10, 0x0409, fam, &b),
        ],
        &[],
    );
    assert_eq!(Name::parse(&tie_buf).unwrap().get(fam).as_deref(), Some("First10"));

    // A valid empty higher-ranked record still wins over lower-ranked records.
    let empty_win = build_name(0, &[(1, 0, 0, fam, b"Mac"), (3, 1, 0x0409, fam, &[])], &[]);
    assert_eq!(Name::parse(&empty_win).unwrap().get(fam).as_deref(), Some(""));
}

#[test]
fn name_get_falls_back_past_odd_and_oob_higher_rank_records() {
    let fam = name_id::FAMILY;
    let good = b"MacFallback";
    let mut storage = Vec::new();
    storage.extend_from_slice(&[0x00, b'O', 0x00]); // offset 0, odd len 3
    let win1_off = u16::try_from(storage.len()).unwrap();
    storage.extend_from_slice(&[0x00, b'A', 0x00, b'B']); // offset 3, len 4
    let mac_off = u16::try_from(storage.len()).unwrap();
    storage.extend_from_slice(good);
    // Even-length slice extending strictly past storage.len() (3 + 16 = 19 > 18).
    let oob_even_len = u16::try_from((storage.len() - usize::from(win1_off)) + 1).unwrap();
    assert!(usize::from(oob_even_len).is_multiple_of(2));
    assert!(usize::from(win1_off) + usize::from(oob_even_len) > storage.len());

    let buf = build_raw_name(
        0,
        &[
            (3, 10, 0x0409, fam, 3, 0),            // rank 100: odd length
            (3, 1, 0x0409, fam, oob_even_len, win1_off), // rank 95: OOB even
            (0, 3, 0, fam, 2, u16::MAX),           // rank 85: offset + length OOB
            (3, 10, 0x0409, fam, 4, u16::MAX),     // rank 100: OOB must not early-break
            (1, 0, 0, fam, u16::try_from(good.len()).unwrap(), mac_off),
            (3, 1, 0x0409, fam, 4, win1_off),      // rank 95: valid, beats rank 70 Mac
        ],
        &[],
        &storage,
    );
    assert_eq!(Name::parse(&buf).unwrap().get(fam).as_deref(), Some("AB"));

    // All higher-ranked UTF-16BE records invalid -> falls back to MacRoman.
    let mac_only = build_raw_name(
        0,
        &[
            (3, 10, 0x0409, fam, 3, 0),
            (3, 1, 0x0409, fam, oob_even_len, win1_off),
            (0, 3, 0, fam, 3, 0),
            (1, 0, 0, fam, u16::try_from(good.len()).unwrap(), mac_off),
        ],
        &[],
        &storage,
    );
    assert_eq!(Name::parse(&mac_only).unwrap().get(fam).as_deref(), Some("MacFallback"));

    // Only odd-length UTF-16BE records -> None.
    for odd_len in [1usize, 3, 7, 9] {
        let odd = vec![0u8; odd_len];
        let odd_buf = build_name(0, &[(3, 1, 0x0409, fam, &odd)], &[]);
        let parsed = Name::parse(&odd_buf).unwrap();
        let rec = parsed.records().next().unwrap();
        assert_eq!(parsed.decode_record(&rec), None);
        assert_eq!(parsed.get(fam), None);
    }
}

#[test]
fn utf16be_swar_ascii_lengths_and_non_ascii_handoff() {
    let fam = name_id::FAMILY;
    for len in 0..=33usize {
        let expected: String = (0..len)
            .map(|i| match i {
                0 if len == 1 => '\0',
                1 if len == 2 => '\x7F',
                _ => char::from(b'A' + (i % 26) as u8),
            })
            .collect();
        let raw = utf16be(&expected);
        let buf = build_name(0, &[(3, 10, 0x0409, fam, &raw)], &[]);
        assert_eq!(Name::parse(&buf).unwrap().get(fam).as_deref(), Some(expected.as_str()));
    }

    // Non-ASCII at every SWAR lane (0..=3) and tail slot (0..=2), for 0x0080 and 0x0100.
    for boundary in ['\u{0080}', '\u{0100}', 'é', '中'] {
        for pos in 0..11usize {
            let expected = format!("{}{boundary}{}", "a".repeat(pos), "z".repeat(10 - pos));
            let raw = utf16be(&expected);
            let buf = build_name(0, &[(3, 1, 0x0409, fam, &raw)], &[]);
            assert_eq!(Name::parse(&buf).unwrap().get(fam).as_deref(), Some(expected.as_str()));
        }
    }

    // Surrogate pairs (including straddling an 8-byte SWAR boundary) and unpaired surrogates.
    let cases: &[(&[u16], &str)] = &[
        (
            &[0x0000, 0x0041, 0x007F, 0x005A, 0x0030, 0x0000, 0x007F, 0x0021],
            "\0A\x7FZ0\0\x7F!",
        ),
        (&[b'a' as u16, b'b' as u16, b'c' as u16, 0xD83D, 0xDE00, b'd' as u16], "abc😀d"),
        (&[0xD800], "\u{FFFD}"),
        (&[0xDC00, b'X' as u16], "\u{FFFD}X"),
        (
            &[b'a' as u16, b'b' as u16, b'c' as u16, b'd' as u16, 0xD800, 0xD83D, 0xDE00],
            "abcd\u{FFFD}😀",
        ),
        (&[0x0000, 0x007F, 0xD83D, 0xDE00, 0xDFFF, 0x20AC], "\0\x7F😀\u{FFFD}€"),
    ];
    for &(units, expected) in cases {
        let raw: Vec<u8> = units.iter().flat_map(|u| u.to_be_bytes()).collect();
        let buf = build_name(0, &[(0, 4, 0, fam, &raw)], &[]);
        assert_eq!(Name::parse(&buf).unwrap().get(fam).as_deref(), Some(expected));
    }
}

#[test]
fn mac_roman_full_high_range_matches_localized_chars() {
    let high: Vec<u8> = (0x80u8..=0xFF).collect();
    let buf = build_name(0, &[(1, 0, 0, name_id::FULL_NAME, &high)], &[]);
    let name = Name::parse(&buf).unwrap();
    let decoded = name.get(name_id::FULL_NAME).unwrap();
    let streamed: String = name
        .localized_strings(name_id::FULL_NAME)
        .next()
        .unwrap()
        .chars()
        .collect();
    assert_eq!(decoded, streamed);
    let chars: Vec<char> = decoded.chars().collect();
    assert_eq!(chars.len(), 128);
    assert_eq!(chars[0x00], '\u{00C4}');
    assert_eq!(chars[0x0E], '\u{00E9}');
    assert_eq!(chars[0x29], '\u{00A9}');
    assert_eq!(chars[0x5B], '\u{20AC}');
    assert_eq!(chars[0x7F], '\u{02C7}');
}

#[test]
fn lazy_localized_string_languages_v0_and_v1() {
    let fam = name_id::FAMILY;
    let payload = utf16be("Rune");
    let v0 = build_name(
        0,
        &[
            (3, 1, 0x0409, fam, &payload),
            (3, 1, 0x040C, fam, &payload),
            (3, 1, 0x040A, fam, &payload),
            (3, 1, 0x540A, fam, &payload),
            (3, 1, 0x0000, fam, &payload),
            (3, 1, 0x8000, fam, &payload),
            (3, 2, 0x0409, fam, b"skip"),
            (1, 0, 0, fam, b"Rune"),
            (1, 0, 1, fam, b"Rune"),
            (1, 0, 19, fam, b"Rune"),
            (1, 0, 151, fam, b"Rune"),
            (1, 0, 152, fam, b"Rune"),
            (0, 3, 0, fam, &payload),
            (0, 3, 0x0409, fam, &payload),
        ],
        &[],
    );
    let parsed_v0 = Name::parse(&v0).unwrap();
    let expected_v0 = [
        Some("en-US"),
        Some("fr-FR"),
        Some("es-ES_tradnl"),
        Some("es-US"),
        None,
        None,
        Some("en-US"),
        Some("en"),
        Some("fr"),
        Some("zh-Hant"),
        Some("nn"),
        None,
        None,
        None,
    ];
    let items_v0: Vec<LocalizedString<'_>> = parsed_v0.localized_strings(fam).collect();
    assert_eq!(items_v0.len(), expected_v0.len());
    for (item, want) in items_v0.iter().zip(expected_v0) {
        assert_localized_traits(item);
        let copied = *item;
        assert_eq!(copied.language(), want);
    }
    assert_eq!(items_v0[0].chars().collect::<String>(), "Rune");
    assert_eq!(items_v0[6].to_string(), "");
    assert_eq!(
        parsed_v0
            .localized_strings(fam)
            .english_or_first()
            .unwrap()
            .language(),
        Some("en-US")
    );

    let t_ja = utf16be("ja-JP");
    let t_30_str = "a".repeat(30);
    let t_30 = utf16be(&t_30_str);
    let t_31 = utf16be(&"b".repeat(31));
    let t_non_ascii = utf16be("en-é");
    let tag_slices: &[&[u8]] = &[
        &t_ja,
        &t_30,
        &[],
        &t_31,
        &t_non_ascii,
        &[0x00, b'e', 0x00],
    ];
    let plen = u16::try_from(payload.len()).unwrap();
    let mut storage = payload;
    let mut tags = Vec::new();
    for &raw in tag_slices {
        let off = u16::try_from(storage.len()).unwrap();
        let len = u16::try_from(raw.len()).unwrap();
        storage.extend_from_slice(raw);
        tags.push((len, off));
    }
    tags.push((4, u16::MAX)); // 0x8006: OOB langTagRecord
    let v1 = build_raw_name(
        1,
        &[
            (3, 1, 0x8000, fam, plen, 0),
            (0, 3, 0x8001, fam, plen, 0),
            (3, 1, 0x8002, fam, plen, 0),
            (3, 1, 0x8003, fam, plen, 0),
            (3, 1, 0x8004, fam, plen, 0),
            (3, 1, 0x8005, fam, plen, 0),
            (3, 1, 0x8006, fam, plen, 0),
            (3, 1, 0x80FF, fam, plen, 0),
            (3, 1, 0x0409, fam, plen, 0),
            (1, 0, 0, fam, plen, 0),
        ],
        &tags,
        &storage,
    );
    let parsed_v1 = Name::parse(&v1).unwrap();
    let items_v1: Vec<LocalizedString<'_>> = parsed_v1.localized_strings(fam).collect();
    let got_v1: Vec<Option<&str>> = items_v1.iter().map(LocalizedString::language).collect();
    assert_eq!(
        got_v1,
        [
            Some("ja-JP"),
            Some(t_30_str.as_str()),
            Some(""),
            None,
            None,
            None,
            None,
            None,
            Some("en-US"),
            Some("en"),
        ]
    );
}
