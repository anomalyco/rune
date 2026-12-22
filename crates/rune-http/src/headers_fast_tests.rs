//! Parity and edge-case tests for RFC 9110 `BYTE_CLASS`, SWAR scanners, and `TeState`.

use super::{
    BYTE_CLASS, CLS_FIELD_ASCII, CLS_FIELD_VALUE, CLS_OWS, CLS_TCHAR, SWAR_HI, eq_byte,
    find_header_end, invalid_field_value_mask, is_field_value_byte, is_ows, is_tchar,
    is_valid_field_value, read_head, validate_header_name, validate_header_value,
};
use crate::error::{Error, Result};
use crate::parse::{BodyFraming, ParsedHead, find_crlf, parse_response_head};

fn ref_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn ref_field_value(b: u8) -> bool {
    b == b'\t' || (b >= 0x20 && b != 0x7F)
}

fn ref_field_ascii(b: u8) -> bool {
    b == b'\t' || b == b' ' || b.is_ascii_graphic()
}

fn invalid_header_msg(res: Result<()>) -> String {
    match res {
        Err(Error::InvalidHeader(msg)) => msg,
        other => panic!("expected InvalidHeader, got {other:?}"),
    }
}

fn invalid_response_msg(res: Result<ParsedHead>) -> String {
    match res {
        Err(Error::InvalidResponse(msg)) => msg,
        other => panic!("expected InvalidResponse, got {other:?}"),
    }
}

#[test]
fn byte_class_matches_rfc9110_across_all_bytes() {
    let (mut tchar, mut ows, mut ascii, mut value) = (0usize, 0usize, 0usize, 0usize);
    for b in 0u8..=255 {
        let flags = BYTE_CLASS[b as usize];
        let want_tchar = ref_tchar(b);
        let want_ows = b == b' ' || b == b'\t';
        let want_ascii = ref_field_ascii(b);
        let want_value = ref_field_value(b);

        assert_eq!(is_tchar(b), want_tchar, "is_tchar(0x{b:02X})");
        assert_eq!((flags & CLS_TCHAR) != 0, want_tchar, "CLS_TCHAR(0x{b:02X})");
        assert_eq!(is_ows(b), want_ows, "is_ows(0x{b:02X})");
        assert_eq!((flags & CLS_OWS) != 0, want_ows, "CLS_OWS(0x{b:02X})");
        assert_eq!((flags & CLS_FIELD_ASCII) != 0, want_ascii, "CLS_FIELD_ASCII(0x{b:02X})");
        assert_eq!(is_field_value_byte(b), want_value, "is_field_value_byte(0x{b:02X})");
        assert_eq!((flags & CLS_FIELD_VALUE) != 0, want_value, "CLS_FIELD_VALUE(0x{b:02X})");

        tchar += usize::from(want_tchar);
        ows += usize::from(want_ows);
        ascii += usize::from(want_ascii);
        value += usize::from(want_value);
    }
    assert_eq!((tchar, ows, ascii, value), (77, 2, 96, 224));
}

#[test]
fn swar_masks_are_carry_free_across_bytes_and_pairs() {
    for target in 0u8..=255 {
        for fill in [0x00u8, 0x01, 0x7F, 0x80, 0xFF, target ^ 1, target.wrapping_sub(1)] {
            if fill == target {
                continue;
            }
            assert_eq!(eq_byte(u64::from_le_bytes([fill; 8]), target), 0);
            for lane in 0usize..8 {
                let mut buf = [fill; 8];
                buf[lane] = target;
                assert_eq!(eq_byte(u64::from_le_bytes(buf), target), 0x80u64 << (lane * 8));
            }
        }
        assert_eq!(eq_byte(u64::from_le_bytes([target; 8]), target), SWAR_HI);
    }

    for a in 0u8..=255 {
        for b in 0u8..=255 {
            let lanes = [a, b, a, b, 0xFF, 0x00, b, a];
            let w = u64::from_le_bytes(lanes);
            let mut want_fv = 0u64;
            let mut want_ascii = 0u64;
            for (lane, &byte) in lanes.iter().enumerate() {
                if !ref_field_value(byte) {
                    want_fv |= 0x80u64 << (lane * 8);
                }
                if !ref_field_ascii(byte) {
                    want_ascii |= 0x80u64 << (lane * 8);
                }
            }
            assert_eq!(invalid_field_value_mask(w), want_fv, "fv ({a:#04x}, {b:#04x})");
            assert_eq!(
                (w & SWAR_HI) | invalid_field_value_mask(w),
                want_ascii,
                "ascii ({a:#04x}, {b:#04x})"
            );
        }
    }
}

#[test]
fn find_header_end_and_crlf_match_windows_across_alignments() {
    let samples: &[&[u8]] = &[
        b"",
        b"\r",
        b"\n",
        b"\r\n",
        b"\r\n\r",
        b"\n\r\n\r\n",
        b"\n\r\n\r\nxxx",
        b"\r\n\r\r\n\r\n",
        b"\r\n\r\n\r\n",
        b"\r\r\n",
        b"\n\r\r\n",
        b"0123456\r\n",
        b"0123456\r",
        b"\n\n\n\n\n\n\n\n",
        b"\r\r\r\r\r\r\r\r",
    ];
    for &sample in samples {
        assert_eq!(find_header_end(sample), sample.windows(4).position(|w| w == b"\r\n\r\n"));
        assert_eq!(find_crlf(sample), sample.windows(2).position(|w| w == b"\r\n"));
    }
    assert_eq!(find_header_end(b"\n\r\n\r\n"), Some(1));

    let needles: &[&[u8]] = &[
        b"\r\n\r\n",
        b"\n\r\n\r\n",
        b"\r\n\r\r\n\r\n",
        b"\r\n",
        b"\r\r\n",
        b"\r",
        b"\n",
    ];
    for pad in 0usize..32 {
        for &fill in b"x\r\n" {
            for &needle in needles {
                for trail in 0usize..9 {
                    let mut buf = vec![fill; pad];
                    buf.extend_from_slice(needle);
                    buf.resize(buf.len() + trail, b'y');
                    assert_eq!(
                        find_header_end(&buf),
                        buf.windows(4).position(|w| w == b"\r\n\r\n"),
                        "end pad={pad} fill={fill:#04x}"
                    );
                    assert_eq!(
                        find_crlf(&buf),
                        buf.windows(2).position(|w| w == b"\r\n"),
                        "crlf pad={pad} fill={fill:#04x}"
                    );
                }
            }
        }
    }

    let mut reader: &[u8] = b"HTTP/1.1 200 OK\r\nX-Pad: 0123456\r\n\r\nbody";
    let mut seed = Vec::new();
    let head = read_head(&mut reader, &mut seed, 128).expect("read_head");
    assert_eq!(head, b"HTTP/1.1 200 OK\r\nX-Pad: 0123456\r\n\r\n");
    assert_eq!(seed, b"body");
}

#[test]
fn validate_header_name_and_value_preserve_exact_errors() {
    assert_eq!(invalid_header_msg(validate_header_name("")), "header name must not be empty");
    assert!(validate_header_value("").is_ok());
    assert!(validate_header_value("text/plain;\tcharset=utf-8").is_ok());

    for prefix in ["", "X", "ABCD", "ABCDEFG", "ABCDEFGH", "ABCDEFGHIJ"] {
        for b in 0u8..=127 {
            let mut s = String::from(prefix);
            s.push(b as char);
            if ref_tchar(b) {
                assert!(validate_header_name(&s).is_ok());
            } else {
                let want = if b == b'\r' || b == b'\n' {
                    "header name contains CR or LF".to_owned()
                } else {
                    format!("header name contains disallowed byte 0x{b:02X}")
                };
                assert_eq!(invalid_header_msg(validate_header_name(&s)), want);
            }
            if ref_field_ascii(b) {
                assert!(validate_header_value(&s).is_ok());
            } else {
                let want = if b == b'\r' || b == b'\n' {
                    "header value contains CR or LF".to_owned()
                } else {
                    format!("header value contains disallowed byte 0x{b:02X}")
                };
                assert_eq!(invalid_header_msg(validate_header_value(&s)), want);
            }
        }
        let non_ascii = format!("{prefix}caf\u{00e9}");
        assert_eq!(
            invalid_header_msg(validate_header_name(&non_ascii)),
            "header name contains disallowed byte 0xC3"
        );
        assert_eq!(
            invalid_header_msg(validate_header_value(&non_ascii)),
            "header value contains disallowed byte 0xC3"
        );
    }

    for (val, want) in [
        ("0123\r\x0067", "header value contains CR or LF"),
        ("0123\x00\r67", "header value contains disallowed byte 0x00"),
        ("01234\u{00e9}\r9", "header value contains disallowed byte 0xC3"),
        ("01234567\r\x00", "header value contains CR or LF"),
        ("01234567\x00\r", "header value contains disallowed byte 0x00"),
        ("01234567\u{00e9}\r", "header value contains disallowed byte 0xC3"),
    ] {
        assert_eq!(invalid_header_msg(validate_header_value(val)), want);
    }
}

#[test]
fn parse_response_head_transfer_encoding_obs_text_and_limits() {
    let chunked_cases: &[&[u8]] = &[
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: CHUNKED\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , , ChUnKeD , \r\n\r\n",
    ];
    for &raw in chunked_cases {
        let head = parse_response_head(raw, 16).expect("chunked");
        assert_eq!(head.framing, BodyFraming::Chunked);
    }

    let te_errors: &[(&[u8], &str)] = &[
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, chunked\r\n\r\n"[..],
            "unsupported Transfer-Encoding: chunked, chunked",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: CHUNKED\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
            "unsupported Transfer-Encoding: chunked, chunked",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: GZIP, CHUNKED\r\n\r\n"[..],
            "unsupported Transfer-Encoding: gzip, chunked",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, deflate\r\n\r\n"[..],
            "unsupported Transfer-Encoding: chunked, deflate",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: , \r\n\r\n"[..],
            "malformed Transfer-Encoding header",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: \r\n\r\n"[..],
            "malformed Transfer-Encoding header",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, bad token\r\n\r\n"[..],
            "malformed Transfer-Encoding header",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nContent-Length: 5\r\n\r\n"[..],
            "response contains both Transfer-Encoding and Content-Length",
        ),
        (
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n"[..],
            "response contains both Transfer-Encoding and Content-Length",
        ),
        (
            &b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
            "Transfer-Encoding is not permitted in HTTP/1.0 responses",
        ),
    ];
    for &(raw, want) in te_errors {
        assert_eq!(invalid_response_msg(parse_response_head(raw, 16)), want);
    }

    let ok_obs = parse_response_head(
        b"HTTP/1.1 200 Caf\xe9\t01234567\r\nX-Lat: \t01234567\t\x80\xe9\xff\t \r\nX-Utf: caf\xc3\xa9\t01234567\r\n\r\n",
        16,
    )
    .expect("obs-text");
    assert_eq!(ok_obs.reason, "Caf\u{00e9}\t01234567");
    assert_eq!(ok_obs.headers.get("x-lat"), Some("01234567\t\u{0080}\u{00e9}\u{00ff}"));
    assert_eq!(ok_obs.headers.get("x-utf"), Some("caf\u{00e9}\t01234567"));

    let bad_vals: &[&[u8]] = &[
        b"HTTP/1.1 200 OK\r\nX-Lat: \xff\x00\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Lat: 0123\xff\x0067\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Lat: 0123\x7f\xff67\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Lat: 01234567\xff\x00\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Lat: 01234567\x7f\xff\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nX-Lat: 01234567\x1f\r\n\r\n",
    ];
    for &bad in bad_vals {
        assert!(!is_valid_field_value(&bad[24..bad.len() - 4]));
        assert_eq!(
            invalid_response_msg(parse_response_head(bad, 16)),
            "response header value contains disallowed control byte"
        );
    }
    assert_eq!(
        invalid_response_msg(parse_response_head(b"HTTP/1.1 200 01234567\xff\x7f\r\n\r\n", 16)),
        "HTTP reason phrase contains disallowed control byte"
    );

    let bare = b"HTTP/1.1 200 OK\r\n\r\n";
    let one = b"HTTP/1.1 200 OK\r\nX-A: 1\r\n\r\n";
    let two = b"HTTP/1.1 200 OK\r\nX-A: 1\r\nX-B: 2\r\n\r\n";
    assert!(parse_response_head(bare, 0).expect("0 headers").headers.is_empty());
    assert!(matches!(parse_response_head(one, 0), Err(Error::TooManyHeaders { count: 1, max: 0 })));
    assert_eq!(parse_response_head(one, 1).expect("1 header").headers.len(), 1);
    assert!(matches!(parse_response_head(two, 1), Err(Error::TooManyHeaders { count: 2, max: 1 })));
    assert_eq!(parse_response_head(two, usize::MAX).expect("max headers").headers.len(), 2);
}
