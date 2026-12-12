//! Unit tests for `Utf16Map`, SAPI 5 XML `<pitch>` offset mapping, and Web word-end fallback.

#![forbid(unsafe_code)]

use crate::utf16::{SapiXml, Utf16Map, next_word_range, word_range_from_utf16};

#[test]
fn ascii_and_multibyte_utf16_ranges() {
    let text = "Hello café 世界!";
    let map = Utf16Map::new(text);
    // "Hello" = 0..5 in UTF-16 and UTF-8
    let r = map.range(0, 5);
    assert_eq!(&text[r], "Hello");
    // "café" starts at UTF-16 index 6, length 4 (é is 1 UTF-16 unit, 2 UTF-8 bytes)
    let r = map.range(6, 4);
    assert_eq!(&text[r], "café");
    // "世界" starts at UTF-16 index 11, length 2 (each CJK char is 1 UTF-16 unit, 3 UTF-8 bytes)
    let r = map.range(11, 2);
    assert_eq!(&text[r], "世界");
}

#[test]
fn astral_emoji_and_zwj_never_split_utf8_or_collapse() {
    let text = "a😀b 👨‍👩‍👧 end";
    let map = Utf16Map::new(text);
    // '😀' is at UTF-16 units 1..3 (bytes 1..5).
    assert_eq!(&text[map.range(1, 2)], "😀");
    // High surrogate alone (1, 1) snaps end UP to cover full '😀'.
    assert_eq!(&text[map.range(1, 1)], "😀");
    // Low surrogate alone (2, 1) snaps start DOWN to cover full '😀'.
    assert_eq!(&text[map.range(2, 1)], "😀");
    // 'b' is at UTF-16 unit 3.
    assert_eq!(&text[map.range(3, 1)], "b");

    // Exhaustive fuzz over all (start, len) pairs including ZWJ sequence.
    let total = map.utf16_len();
    for s in 0..=total + 2 {
        for l in 0..=total + 2 {
            let r = map.range(s, l);
            assert!(r.start <= r.end && r.end <= text.len());
            assert!(text.is_char_boundary(r.start), "start not char boundary for ({s}, {l})");
            assert!(text.is_char_boundary(r.end), "end not char boundary for ({s}, {l})");
            let _slice = &text[r];
        }
    }
}

#[test]
fn ns_not_found_and_usize_max_clamped_safely() {
    let text = "hello world";
    let map = Utf16Map::new(text);
    let ns_not_found = isize::MAX as usize;
    assert_eq!(map.checked_range(ns_not_found, 5), None);
    assert_eq!(map.checked_range(usize::MAX, usize::MAX), None);
    assert_eq!(map.range(ns_not_found, 5), text.len()..text.len());
    assert_eq!(map.range(usize::MAX, usize::MAX), text.len()..text.len());
    assert_eq!(map.range(6, usize::MAX), 6..text.len());
    assert_eq!(&text[map.range(6, usize::MAX)], "world");
}

#[test]
fn sapi_xml_pitch_entity_aware_offset_mapping() {
    let text = "A & B < \"C\" 'D' 🚀!";
    let sapi = SapiXml::build(text, 3);
    assert!(sapi.xml.starts_with("<pitch absmiddle=\"3\">"));
    assert!(sapi.xml.ends_with("</pitch>"));
    assert!(sapi.xml.contains("&amp;"));
    assert!(sapi.xml.contains("&lt;"));
    assert!(sapi.xml.contains("&quot;"));
    assert!(sapi.xml.contains("&apos;"));

    // Locate each XML token in UTF-16 units and verify reverse mapping to original UTF-8 text.
    let find_u16 = |needle: &str| -> (usize, usize) {
        let byte_pos = sapi.xml.find(needle).expect("needle in xml");
        let start_u16 = sapi.xml[..byte_pos].encode_utf16().count();
        let len_u16 = needle.encode_utf16().count();
        (start_u16, len_u16)
    };

    let (s, l) = find_u16("&amp;");
    assert_eq!(&text[sapi.map_xml_utf16_range(s, l)], "&");
    // Partial entity slice snaps cleanly to cover '&'.
    assert_eq!(&text[sapi.map_xml_utf16_range(s, 2)], "&");

    let (s, l) = find_u16("&lt;");
    assert_eq!(&text[sapi.map_xml_utf16_range(s, l)], "<");

    let (s, l) = find_u16("🚀");
    assert_eq!(&text[sapi.map_xml_utf16_range(s, l)], "🚀");
    assert_eq!(&text[sapi.map_xml_utf16_range(s, 1)], "🚀");

    let (s, l) = find_u16("!");
    assert_eq!(&text[sapi.map_xml_utf16_range(s, l)], "!");

    // Out-of-bounds clamping never panics.
    assert_eq!(sapi.map_xml_utf16_range(usize::MAX, 10), text.len()..text.len());
}

#[test]
fn web_char_length_zero_word_end_fallback() {
    let text = "Hello, don't café 日本語!";
    let map = Utf16Map::new(text);

    // Explicit charLength > 0 uses exact UTF-16 span.
    assert_eq!(&text[word_range_from_utf16(text, &map, 0, 5)], "Hello");

    // charLength == 0 scans forward to word end.
    assert_eq!(&text[word_range_from_utf16(text, &map, 0, 0)], "Hello");
    assert_eq!(&text[word_range_from_utf16(text, &map, 7, 0)], "don't");
    assert_eq!(&text[word_range_from_utf16(text, &map, 13, 0)], "café");
    assert_eq!(&text[word_range_from_utf16(text, &map, 18, 0)], "日本語");
    // Punctuation at start takes the single punctuation char.
    assert_eq!(&text[word_range_from_utf16(text, &map, 5, 0)], ",");
    // Whitespace at start yields empty range at valid boundary.
    assert_eq!(word_range_from_utf16(text, &map, 6, 0), 6..6);
}

#[test]
fn next_word_range_walks_unicode_words() {
    let text = "  hello, world's café! ";
    let mut cur = 0;
    let mut words = Vec::new();
    while let Some(r) = next_word_range(text, cur) {
        words.push(&text[r.clone()]);
        cur = r.end;
    }
    assert_eq!(words, vec!["hello", ",", "world's", "café", "!"]);
}