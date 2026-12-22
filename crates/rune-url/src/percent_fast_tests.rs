//! Unit tests covering SWAR byte/set scanners, hex LUT decoding, single-allocation
//! percent/form decoding, and borrow fast paths under `#![no_std]` + `alloc`.

use alloc::borrow::{Cow, ToOwned};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ptr;
use core::str;

use super::{
    APPLICATION_WWW_FORM_URLENCODED, AsciiSet, COMPONENT, CONTROLS, FRAGMENT, NON_ALPHANUMERIC,
    PATH, PATH_SEGMENT, QUERY, SPECIAL_PATH_SEGMENT, SPECIAL_QUERY, UNRESERVED, USERINFO,
    append_percent_encoded, decode_hex_pair, find_byte, find_either, find_form_encoded,
    from_hex_digit, percent_decode, percent_decode_str, percent_encode, percent_encode_byte,
    utf8_percent_encode,
};
use crate::form::{self, Serializer};

const ALL_SETS: &[&AsciiSet] = &[
    &AsciiSet::EMPTY, CONTROLS, FRAGMENT, QUERY, SPECIAL_QUERY, PATH, PATH_SEGMENT,
    SPECIAL_PATH_SEGMENT, USERINFO, COMPONENT, APPLICATION_WWW_FORM_URLENCODED, NON_ALPHANUMERIC,
    UNRESERVED,
];

fn ref_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn ref_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(hi), Some(lo)) = (ref_hex(input[i + 1]), ref_hex(input[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

fn ref_decode_strict(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            let hi = ref_hex(*input.get(i + 1)?)?;
            let lo = ref_hex(*input.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    Some(out)
}

fn ref_form_safe(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_')
}

fn ref_form_encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        if b == b' ' {
            out.push('+');
        } else if ref_form_safe(b) {
            out.push(char::from(b));
        } else {
            out.push_str(percent_encode_byte(b));
        }
    }
    out
}

fn ref_form_parse(input: &[u8]) -> Vec<(String, String)> {
    let dec = |part: &[u8]| -> String {
        let rep: Vec<u8> = part.iter().map(|&b| if b == b'+' { b' ' } else { b }).collect();
        String::from_utf8_lossy(&ref_decode(&rep)).into_owned()
    };
    input
        .split(|&b| b == b'&')
        .filter(|seq| !seq.is_empty())
        .map(|seq| match seq.iter().position(|&b| b == b'=') {
            Some(i) => (dec(&seq[..i]), dec(&seq[i + 1..])),
            None => (dec(seq), String::new()),
        })
        .collect()
}

fn ref_percent_encode(bytes: &[u8], set: &AsciiSet) -> String {
    bytes
        .iter()
        .map(|&b| {
            if set.should_percent_encode(b) {
                percent_encode_byte(b).to_owned()
            } else {
                String::from(char::from(b))
            }
        })
        .collect()
}

#[test]
fn swar_find_byte_and_either_all_lengths_and_positions() {
    for len in 0..=65usize {
        for fill in [b'a', 0x00, 0x01, 0x24, 0x26, 0x7F, 0x80, 0xFF] {
            let mut buf = vec![fill; len];
            assert_eq!(find_byte(&buf, b'%'), None);
            assert_eq!(find_either(&buf, b'%', b'+'), None);
            for pos in 0..len {
                buf[pos] = b'%';
                assert_eq!(find_byte(&buf, b'%'), Some(pos), "len={len} fill={fill} pos={pos}");
                assert_eq!(find_either(&buf, b'%', b'+'), Some(pos));
                assert_eq!(find_either(&buf, b'+', b'%'), Some(pos));
                if pos > 0 {
                    buf[pos - 1] = b'%' ^ 1;
                    assert_eq!(find_byte(&buf, b'%'), Some(pos));
                    buf[pos - 1] = fill;
                }
                buf[pos] = b'+';
                assert_eq!(find_either(&buf, b'%', b'+'), Some(pos));
                assert_eq!(find_either(&buf, b'+', b'%'), Some(pos));
                buf[pos] = fill;
            }
        }
    }
    let mut buf = [b'x'; 24];
    for i in 0..buf.len() {
        for j in 0..buf.len() {
            buf[i] = b'&';
            buf[j] = b'=';
            let expected = Some(i.min(j));
            assert_eq!(find_either(&buf, b'&', b'='), expected);
            assert_eq!(find_either(&buf, b'=', b'&'), expected);
            buf[i] = b'x';
            buf[j] = b'x';
        }
    }
    assert_eq!(find_either(b"01234567%9", b'%', b'%'), Some(8));
    assert_eq!(find_either(b"", b'%', b'+'), None);
}

#[test]
fn hex_val_and_decode_hex_pair_exhaustive() {
    for hi in 0u8..=255 {
        let rh = ref_hex(hi);
        assert_eq!(from_hex_digit(hi), rh, "hi={hi}");
        for lo in 0u8..=255 {
            let expected = match (rh, ref_hex(lo)) {
                (Some(h), Some(l)) => Some((h << 4) | l),
                _ => None,
            };
            assert_eq!(decode_hex_pair(hi, lo), expected, "hi={hi} lo={lo}");
        }
    }
}

#[test]
fn all_256_bytes_encode_and_decode_parity() {
    const CUSTOM: &AsciiSet = &AsciiSet::EMPTY.add(b'x').add(b'0').add(b'~');
    const LOWER: &[u8; 16] = b"0123456789abcdef";
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    for b in 0u8..=255 {
        let (hu, lu) = (UPPER[(b >> 4) as usize], UPPER[(b & 0x0F) as usize]);
        let (hl, ll) = (LOWER[(b >> 4) as usize], LOWER[(b & 0x0F) as usize]);
        let upper = [b'%', hu, lu];
        let upper_str = str::from_utf8(&upper).expect("ascii hex");
        assert_eq!(percent_encode_byte(b), upper_str);
        for enc in [upper, [b'%', hl, ll], [b'%', hu, ll], [b'%', hl, lu]] {
            assert_eq!(percent_decode(&enc).if_any(), Some(vec![b]));
            assert_eq!(percent_decode(&enc).decode_strict().as_deref(), Some(&[b][..]));
            let iter_bytes: Vec<u8> = percent_decode(&enc).collect();
            assert_eq!(iter_bytes, vec![b]);
            let cow: Cow<'_, [u8]> = percent_decode(&enc).into();
            assert_eq!(cow.as_ref(), &[b][..]);
        }
        let single = [b];
        for set in ALL_SETS.iter().copied().chain([CUSTOM]) {
            let cow: Cow<'_, str> = percent_encode(&single, set).into();
            assert!(matches!(cow, Cow::Borrowed(_)));
            assert_eq!(cow.as_ref(), ref_percent_encode(&single, set));
        }
        let form_actual: String = form::byte_serialize(&single).collect();
        assert_eq!(form_actual, ref_form_encode_bytes(&single), "byte={b}");
    }
}

#[test]
fn swar_encode_scanners_cross_lane_and_lengths() {
    const CUSTOM_ADD: &AsciiSet = &AsciiSet::EMPTY.add(b'a').add(b' ');
    const CUSTOM_REM: &AsciiSet = &NON_ALPHANUMERIC.remove(b' ').remove(b'-');
    for set in ALL_SETS.iter().copied().chain([CUSTOM_ADD, CUSTOM_REM]) {
        let mut word = [b'a'; 8];
        for lane in 0..8 {
            for neighbor in [b'A', 0x00, 0x01, 0x7E, 0x7F, 0x80, 0xFE, 0xFF] {
                word.fill(neighbor);
                for b in 0u8..=255 {
                    word[lane] = b;
                    let expected = word
                        .iter()
                        .position(|&x| set.should_percent_encode(x))
                        .unwrap_or(8);
                    assert_eq!(set.find_encoded(&word), expected);
                }
            }
        }
    }
    for len in 0..=65usize {
        let mut buf = vec![b'z'; len];
        assert_eq!(PATH.find_encoded(&buf), len);
        assert_eq!(COMPONENT.find_encoded(&buf), len);
        assert_eq!(find_form_encoded(&buf), len);
        for pos in 0..len {
            buf[pos] = b' ';
            assert_eq!(PATH.find_encoded(&buf), pos);
            assert_eq!(COMPONENT.find_encoded(&buf), pos);
            assert_eq!(find_form_encoded(&buf), pos);
            buf[pos] = b'z';
        }
    }
}

#[test]
fn percent_encode_cow_and_append_parity() {
    let clean = "alphaNumeric_0123456789-segment.txt";
    let cow: Cow<'_, str> = utf8_percent_encode(clean, COMPONENT).into();
    assert!(matches!(cow, Cow::Borrowed(s) if ptr::eq(s.as_ptr(), clean.as_ptr())));
    let empty: Cow<'_, str> = percent_encode(b"", COMPONENT).into();
    assert!(matches!(empty, Cow::Borrowed("")));

    let samples: &[&[u8]] = &[
        b"", b" ", b"  ", b" a", b"a ", b"hello world",
        b"01234567 89abcdef?x=1&y=2#frag",
        b"caf\xC3\xA9 \xE2\x82\xAC \xF0\x9F\x98\x80",
        &[0x00, 0x1F, 0x20, 0x25, 0x7E, 0x7F, 0x80, 0xC0, 0xFF],
    ];
    for &sample in samples {
        for &set in ALL_SETS {
            let expected = ref_percent_encode(sample, set);
            let got: Cow<'_, str> = percent_encode(sample, set).into();
            assert_eq!(got.as_ref(), expected);
            let mut appended = String::from("pfx:");
            append_percent_encoded(&mut appended, sample, set);
            assert_eq!(appended, format!("pfx:{expected}"));
        }
    }
}

#[test]
fn percent_decode_invalid_escapes_utf8_and_borrow_identity() {
    for clean in [
        &b""[..], b"plain_ascii_0123456789abcdef", b"%", b"%2", b"%ZZ", b"%2g", b"%G2",
        b"%%", b"%%%", b"01234567%ZZ89abcdef%2", b"caf\xC3\xA9%GG",
    ] {
        assert_eq!(percent_decode(clean).if_any(), None, "clean={clean:?}");
        let lossy = percent_decode(clean).decode_utf8_lossy();
        assert!(matches!(lossy, Cow::Borrowed(s) if clean.is_empty() || ptr::eq(s.as_ptr(), clean.as_ptr())));
        assert!(matches!(percent_decode(clean).decode_utf8().expect("valid"), Cow::Borrowed(_)));
        let raw: Cow<'_, [u8]> = percent_decode(clean).into();
        assert!(matches!(raw, Cow::Borrowed(_)));
    }
    let cases: &[&[u8]] = &[
        b"%00", b"%2b%2B%2520", b"%%20", b"%20%", b"%20%2",
        b"a%C3%A9b%E2%82%ACc%F0%9F%98%80d",
        b"01234567%C0%AF89abcdef%E0%80%AF",
        b"%ED%A0%80%ED%BF%BF%F4%90%80%80",
        b"%C3%E2%82%F0%9F%98%80", b"%80%BF%FF", b"\xFF", b"\xFF%20", b"%20\xFF",
        b"0123456789abcdef%ZZ01234567%20tail",
    ];
    for &input in cases {
        let expected = ref_decode(input);
        let iter_out: Vec<u8> = percent_decode(input).collect();
        assert_eq!(iter_out, expected, "iter={input:?}");
        assert_eq!(
            percent_decode(input).decode_strict().as_deref(),
            ref_decode_strict(input).as_deref()
        );
        assert_eq!(
            percent_decode(input).decode_utf8().map(Cow::into_owned),
            str::from_utf8(&expected).map(ToOwned::to_owned)
        );
        assert_eq!(
            percent_decode(input).decode_utf8_lossy().as_ref(),
            String::from_utf8_lossy(&expected).as_ref()
        );
    }
    let clean_bytes = b"no_percent_across_many_swar_words_123456";
    assert!(matches!(
        percent_decode(clean_bytes).decode_strict(),
        Some(Cow::Borrowed(s)) if ptr::eq(s.as_ptr(), clean_bytes.as_ptr())
    ));
}

#[test]
fn form_decode_parse_and_serialize_edge_cases() {
    let inputs: &[&[u8]] = &[
        b"", b"&", b"&&&", b"=", b"=v", b"k", b"k=", b"k=&", b"a=1&&b=2", b"a=b=c",
        b"&=1&k&&=2&", b"a+b=c+d", b"%2B=+&+=%2b", b"k=%+", b"%+=%a+%+a", b"%ZZ+x=%2+",
        b"plain%ZZ=clean%2", b"%00=+&x=%C3%A9+%F0%9F%98%80", b"\xFF=\xFF+&+\xFF=%FF+a",
        b"%C0%AF+%ED%A0%80=%C3+%A9",
        b"very_long_key_0123456789abcdef=very_long_val_0123456789abcdef+end",
        b"very_long_key_0123456789abcdef+1=very_long_val_0123456789abcdef%21end",
    ];
    for &input in inputs {
        let got: Vec<(String, String)> = form::parse(input).into_owned().collect();
        assert_eq!(got, ref_form_parse(input), "input={input:?}");
    }
    let raw = b"clean_long_key_1234567890=plain%ZZvalue%2&plus=a+b&pct=a%2Bb&bare_key";
    let pairs: Vec<(Cow<'_, str>, Cow<'_, str>)> = form::parse(raw).collect();
    assert_eq!(pairs.len(), 4);
    assert!(matches!(&pairs[0].0, Cow::Borrowed(s) if ptr::eq(s.as_ptr(), raw.as_ptr())));
    assert!(matches!(&pairs[0].1, Cow::Borrowed(s) if ptr::eq(s.as_ptr(), raw[26..].as_ptr())));
    assert!(matches!(&pairs[1].0, Cow::Borrowed(_)));
    assert!(matches!(&pairs[1].1, Cow::Owned(s) if s == "a b"));
    assert!(matches!(&pairs[2].1, Cow::Owned(s) if s == "a+b"));
    assert!(matches!(&pairs[3].0, Cow::Borrowed(s) if ptr::eq(s.as_ptr(), raw[61..].as_ptr())));
    assert!(matches!(&pairs[3].1, Cow::Borrowed("")));

    let clean_form = b"unencoded_0123456789_*-._";
    let chunks: Vec<&str> = form::byte_serialize(clean_form).collect();
    assert_eq!(chunks.len(), 1);
    assert!(ptr::eq(chunks[0].as_ptr(), clean_form.as_ptr()));

    assert_eq!(Serializer::new(String::from("?")).clear().finish(), "");
    let vals = ["", "plain", "hello world", "a+b&c=d~!", "caf\u{00e9} \u{1F600}", "01234567 89abcdef"];
    let mut expected_parts = Vec::new();
    let mut prefixed = String::from("https://example.com/search?");
    let start = prefixed.len();
    let mut ser = Serializer::for_suffix(&mut prefixed, start);
    for (i, &k) in vals.iter().enumerate() {
        let v = vals[(i + 2) % vals.len()];
        ser.append_pair(k, v);
        expected_parts.push(format!(
            "{}={}",
            ref_form_encode_bytes(k.as_bytes()),
            ref_form_encode_bytes(v.as_bytes())
        ));
    }
    ser.append_key_only("bare key!");
    ser.extend_keys_only(["clean_k", "x+y"]);
    let done = ser.finish();
    expected_parts.extend(["bare+key%21".to_owned(), "clean_k".to_owned(), "x%2By".to_owned()]);
    assert_eq!(done.as_str(), format!("https://example.com/search?{}", expected_parts.join("&")));
    assert_eq!(form::encode_pairs([("a b", "c/d"), ("e", "f*g")]), "a+b=c%2Fd&e=f*g");
    assert_eq!(utf8_percent_encode("a b", QUERY).to_string(), "a%20b");
    assert_eq!(percent_decode_str("a%20b").decode_utf8().expect("ok"), "a b");
}

#[test]
fn deterministic_fuzz_parity_percent_and_form() {
    let alphabet: &[u8] = &[
        b'a', b'Z', b'0', b'9', b'f', b'F', b'g', b'G', b'%', b'+', b'&', b'=', b' ', b'/',
        b'-', b'.', b'_', b'*', b'~', 0x00, 0x1F, 0x7F, 0x80, 0xC3, 0xA9, 0xED, 0xA0, 0xFF,
    ];
    let mut state = 0xD1B5_4A32_D192_ED03u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut buf = Vec::with_capacity(48);
    for case in 0..400usize {
        buf.clear();
        let len = (next() as usize) % 48;
        for _ in 0..len {
            buf.push(alphabet[(next() as usize) % alphabet.len()]);
        }
        let expected_dec = ref_decode(&buf);
        let got_cow: Cow<'_, [u8]> = percent_decode(&buf).into();
        assert_eq!(got_cow.as_ref(), expected_dec.as_slice(), "case={case}");
        assert_eq!(
            percent_decode(&buf).decode_strict().as_deref(),
            ref_decode_strict(&buf).as_deref()
        );
        assert_eq!(
            percent_decode(&buf).decode_utf8_lossy().as_ref(),
            String::from_utf8_lossy(&expected_dec).as_ref()
        );
        let set = ALL_SETS[(next() as usize) % ALL_SETS.len()];
        let enc_cow: Cow<'_, str> = percent_encode(&buf, set).into();
        assert_eq!(enc_cow.as_ref(), ref_percent_encode(&buf, set));
        let mut out = String::new();
        append_percent_encoded(&mut out, &buf, set);
        assert_eq!(out, enc_cow.as_ref());
        let parsed: Vec<(String, String)> = form::parse(&buf).into_owned().collect();
        assert_eq!(parsed, ref_form_parse(&buf), "form case={case}");
        let encoded: String = form::byte_serialize(&buf).collect();
        assert_eq!(encoded, ref_form_encode_bytes(&buf));
    }
}
