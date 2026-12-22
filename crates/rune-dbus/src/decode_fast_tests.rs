//! Parity and edge-case tests for carry-free SWAR ASCII/NUL scanning, borrowed signature decoding,
//! single-pass D-Bus message header parsing, and `BTreeMap::range` child-node lookup.

use super::{Decoder, first_non_ascii_or_nul};
use crate::encode::{DbusEncode, Encoder};
use crate::error::{Error, Result};
use crate::message::{Message, MessageFlags, MessageType};
use crate::names::{ObjectPath, Signature};
use crate::value::Value;

fn make_decoder(bytes: &[u8], big_endian: bool) -> Decoder<'_> {
    #[cfg(unix)]
    { Decoder::new(bytes, big_endian, &[]) }
    #[cfg(not(unix))]
    { Decoder::new(bytes, big_endian) }
}

fn decode_wire(raw: &[u8]) -> Result<Message> {
    #[cfg(unix)]
    { Message::from_wire(raw, Vec::new(), false) }
    #[cfg(not(unix))]
    { Message::from_wire(raw, false) }
}

fn wire_string(bytes: &[u8], trailing_nul: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + bytes.len());
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
    out.push(trailing_nul);
    out
}

fn wire_signature(bytes: &[u8], trailing_nul: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + bytes.len());
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
    out.push(trailing_nul);
    out
}

fn write_raw_field(
    enc: &mut Encoder,
    code: u8,
    sig: &str,
    write_val: impl FnOnce(&mut Encoder) -> Result<()>,
) -> Result<()> {
    enc.write_struct(|e| {
        e.write_u8(code);
        e.write_variant_str(sig, write_val)
    })
}

fn build_frame(
    big_endian: bool,
    msg_type: MessageType,
    flags: MessageFlags,
    serial: u32,
    body: &[u8],
    write_fields: impl FnOnce(&mut Encoder) -> Result<()>,
) -> Vec<u8> {
    let mut enc = Encoder::with_options(0, big_endian, false);
    enc.write_u8(if big_endian { b'B' } else { b'l' });
    enc.write_u8(msg_type as u8);
    enc.write_u8(flags.0);
    enc.write_u8(1);
    enc.write_u32(body.len() as u32);
    enc.write_u32(serial);
    enc.write_array(8, write_fields).unwrap();
    enc.align(8);
    let mut out = enc.into_bytes();
    out.extend_from_slice(body);
    out
}

fn raw_single_field_frame(fields: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    raw.extend_from_slice(&[b'l', MessageType::Signal as u8, 0, 1]);
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&1u32.to_le_bytes());
    raw.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    raw.extend_from_slice(fields);
    while raw.len() % 8 != 0 {
        raw.push(0);
    }
    raw
}

#[test]
fn swar_first_non_ascii_or_nul_matches_scalar_all_bytes_and_alignments() {
    let scalar = |buf: &[u8]| buf.iter().position(|&b| b == 0 || b >= 0x80).unwrap_or(buf.len());
    assert_eq!(first_non_ascii_or_nul(&[]), 0);

    for len in [1usize, 7, 8, 9, 15, 16, 17, 24, 31, 32, 33, 40, 48, 63, 64] {
        let mut buf = vec![b'a'; len];
        assert_eq!(first_non_ascii_or_nul(&buf), len);
        for pos in 0..len.min(16) {
            for byte in 0u8..=255u8 {
                buf[pos] = byte;
                assert_eq!(first_non_ascii_or_nul(&buf), scalar(&buf));
            }
            buf[pos] = b'a';
        }
    }

    let edge_bytes = [0x00u8, 0x01, 0x7e, 0x7f, 0x80, 0x81, 0xfe, 0xff];
    for len in 1usize..=64 {
        let mut buf = vec![0x7fu8; len];
        assert_eq!(first_non_ascii_or_nul(&buf), len);
        for pos in 0..len {
            for &byte in &edge_bytes {
                buf[pos] = byte;
                assert_eq!(first_non_ascii_or_nul(&buf), scalar(&buf));
            }
            buf[pos] = 0x01;
        }
    }

    let neighbors = [0x00u8, 0x01, 0x7f, 0x80, 0xff];
    for lane in 0usize..7 {
        for &lo in &neighbors {
            for &hi in &neighbors {
                let mut word = [b'Z'; 8];
                word[lane] = lo;
                word[lane + 1] = hi;
                assert_eq!(first_non_ascii_or_nul(&word), scalar(&word));
            }
        }
    }
}

#[test]
fn read_str_and_object_path_preserve_nul_utf8_and_terminator_checks() {
    for expected in [
        "", "short", "12345678", "0123456789abcdef",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdefX",
        "caf\u{00e9}", "\u{65e5}\u{672c}\u{8a9e}", "ascii_prefix_past_first_word_\u{1f980}_end",
    ] {
        let raw = wire_string(expected.as_bytes(), 0);
        let mut dec = make_decoder(&raw, false);
        assert_eq!(dec.read_str().unwrap(), expected);
        assert_eq!(dec.remaining(), 0);
    }

    let nul_cases: &[&[u8]] = &[
        b"\x00", b"abc\x00def", b"01234567\x00tail", b"0123456789abcdef\x00",
        b"caf\xc3\xa9\x00after_utf8", b"0123456789\x00\xff",
    ];
    for bytes in nul_cases {
        match make_decoder(&wire_string(bytes, 0), false).read_str() {
            Err(Error::Protocol(msg)) => assert_eq!(msg, "D-Bus string contains interior NUL byte"),
            other => panic!("expected interior NUL error for {bytes:?}, got {other:?}"),
        }
    }

    for bytes in [b"\xff".as_slice(), b"\xc3\x28".as_slice(), b"0123456789abcdef\xff".as_slice()] {
        let want = format!("invalid UTF-8 in D-Bus string: {}", core::str::from_utf8(bytes).unwrap_err());
        match make_decoder(&wire_string(bytes, 0), false).read_str() {
            Err(Error::Protocol(msg)) => assert_eq!(msg, want),
            other => panic!("expected UTF-8 error for {bytes:?}, got {other:?}"),
        }
    }

    match make_decoder(&wire_string(b"01234567", 1), false).read_str() {
        Err(Error::Protocol(msg)) => assert_eq!(msg, "D-Bus string missing trailing NUL byte"),
        other => panic!("expected missing NUL error, got {other:?}"),
    }

    let valid_path = wire_string(b"/org/a11y/atspi/accessible/root", 0);
    assert_eq!(make_decoder(&valid_path, false).read_object_path().unwrap().as_str(), "/org/a11y/atspi/accessible/root");
    assert!(matches!(make_decoder(&wire_string(b"/org/bad/", 0), false).read_object_path(), Err(Error::Protocol(_))));
}

#[test]
fn read_signature_str_validates_single_compound_and_malformed_inputs() {
    for expected in [
        "", "y", "b", "n", "q", "i", "u", "x", "t", "d", "s", "o", "g", "h", "v", "as", "a{sv}",
        "(ssua{sv})", "yyyyyyyyy",
    ] {
        let raw = wire_signature(expected.as_bytes(), 0);
        let mut dec = make_decoder(&raw, false);
        assert_eq!(dec.read_signature_str().unwrap(), expected);
        assert_eq!(dec.remaining(), 0);
        assert_eq!(make_decoder(&raw, false).read_signature().unwrap().as_str(), expected);
    }

    let invalid: &[&[u8]] = &[
        b"a", b"(", b")", b"{", b"}", b"z", b"\x00", b"\x80", b"\xff", b"s\x00u", b"()", b"a{vs}",
    ];
    for bytes in invalid {
        assert!(matches!(make_decoder(&wire_signature(bytes, 0), false).read_signature_str(), Err(Error::Protocol(_))));
    }

    match make_decoder(&wire_signature(b"\x00\xff", 0), false).read_signature_str() {
        Err(Error::Protocol(msg)) => assert!(msg.starts_with("invalid UTF-8 in D-Bus signature:")),
        other => panic!("expected UTF-8 error for [0x00, 0xff], got {other:?}"),
    }
    match make_decoder(&wire_signature(b"s", b'!'), false).read_signature_str() {
        Err(Error::Protocol(msg)) => assert_eq!(msg, "D-Bus signature missing trailing NUL byte"),
        other => panic!("expected missing NUL error, got {other:?}"),
    }
    assert!(matches!(make_decoder(&[1u8, b's'], false).read_signature_str(), Err(Error::Protocol(_))));
    assert!(matches!(make_decoder(&[2u8, b's'], false).read_signature_str(), Err(Error::Protocol(_))));

    for non_single in [b"".as_slice(), b"us".as_slice()] {
        let raw = wire_signature(non_single, 0);
        assert!(matches!(make_decoder(&raw, false).read_variant(|_, s| Ok(s)), Err(Error::Protocol(_))));
    }

    let mut enc = Encoder::new();
    for bad in ["", "us", "z"] {
        assert!(matches!(enc.write_variant_str(bad, |_| Ok(())), Err(Error::Protocol(_))));
    }
}

#[test]
fn single_pass_header_decodes_all_nine_fields_and_round_trips_both_endians() {
    for big_endian in [false, true] {
        let body = if big_endian { 0x1122_3344u32.to_be_bytes() } else { 0x1122_3344u32.to_le_bytes() };
        let build = |unix_fds: u32| {
            let flags = MessageFlags(MessageFlags::NO_AUTO_START.0 | MessageFlags::NO_REPLY_EXPECTED.0);
            build_frame(big_endian, MessageType::MethodCall, flags, 42, &body, |e| {
                write_raw_field(e, 1, "o", |e| e.write_object_path(&ObjectPath::from_static("/org/example/Obj")))?;
                write_raw_field(e, 2, "s", |e| e.write_str("org.example.Iface"))?;
                write_raw_field(e, 3, "s", |e| e.write_str("DoWork"))?;
                write_raw_field(e, 4, "s", |e| e.write_str("org.example.Error.None"))?;
                write_raw_field(e, 5, "u", |e| { e.write_u32(7); Ok(()) })?;
                write_raw_field(e, 6, "s", |e| e.write_str("org.example.Dest"))?;
                write_raw_field(e, 7, "s", |e| e.write_str(":1.99"))?;
                write_raw_field(e, 8, "g", |e| e.write_signature(&Signature::from_static("u")))?;
                write_raw_field(e, 9, "u", |e| { e.write_u32(unix_fds); Ok(()) })
            })
        };

        let raw_fds = build(3);
        let (hdr3, hdr_len, is_be) = Message::parse_header(&raw_fds).unwrap();
        assert_eq!((is_be, hdr_len + 4, hdr3.unix_fds), (big_endian, raw_fds.len(), 3));
        assert!(matches!(decode_wire(&raw_fds), Err(Error::Protocol(_))));

        let raw = build(0);
        let msg = decode_wire(&raw).unwrap();
        let fixed = Message::parse_fixed_header(raw.first_chunk::<16>().unwrap()).unwrap();
        assert_eq!(fixed.total_len, raw.len());
        assert_eq!(Message::parse_header_with_fixed(&raw, fixed).unwrap().header, msg.header);
        assert!(matches!(Message::parse_header_with_fixed(&raw[..15], fixed), Err(Error::Protocol(_))));
        assert_eq!(msg.header, Message::parse_header(&raw).unwrap().0);
        assert_eq!((msg.header.msg_type, msg.header.serial), (MessageType::MethodCall, 42));
        assert_eq!(msg.header.path.as_deref(), Some("/org/example/Obj"));
        assert_eq!(msg.header.interface.as_deref(), Some("org.example.Iface"));
        assert_eq!(msg.header.member.as_deref(), Some("DoWork"));
        assert_eq!(msg.header.error_name.as_deref(), Some("org.example.Error.None"));
        assert_eq!(msg.header.reply_serial, Some(7));
        assert_eq!(msg.header.destination.as_deref(), Some("org.example.Dest"));
        assert_eq!(msg.header.sender.as_deref(), Some(":1.99"));
        assert_eq!(msg.header.signature.as_str(), "u");
        assert_eq!(msg.header.unix_fds, 0);
        assert_eq!(msg.decode_body::<u32>().unwrap(), 0x1122_3344);

        let reparsed = decode_wire(&msg.to_wire_bytes().unwrap()).unwrap();
        assert_eq!(reparsed.header, msg.header);
        assert_eq!(reparsed.body_bytes(), body.as_slice());

        #[cfg(unix)]
        {
            let parsed = Message::parse_header_checked(&raw).unwrap();
            let direct = Message::from_parsed_header(parsed, &raw, Vec::new(), false).unwrap();
            assert_eq!(direct.header, msg.header);
            let mut extended = raw.clone();
            extended.push(0);
            let p_ext = Message::parse_header_checked(&raw).unwrap();
            assert!(matches!(Message::from_parsed_header(p_ext, &extended, Vec::new(), false), Err(Error::Protocol(_))));
            #[cfg(all(not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            {
                let cloned = direct.clone_with_fds(Vec::new());
                assert_eq!(cloned.header, direct.header);
                assert_eq!(cloned.body_bytes(), direct.body_bytes());
            }
        }
    }
}

#[test]
fn header_decode_validates_unknown_fields_nesting_and_mismatches() {
    let valid_unknown = build_frame(false, MessageType::Signal, MessageFlags::NONE, 1, &[], |e| {
        write_raw_field(e, 1, "o", |e| e.write_object_path(&ObjectPath::from_static("/ok")))?;
        e.write_struct(|e| { e.write_u8(10); Value::U64(99).encode(e) })?;
        e.write_struct(|e| { e.write_u8(42); Value::Str("extra".into()).encode(e) })?;
        e.write_struct(|e| { e.write_u8(255); Value::Bytes(vec![1, 2, 3]).encode(e) })
    });
    assert_eq!(decode_wire(&valid_unknown).unwrap().header.path.as_deref(), Some("/ok"));

    let nested = |extra: usize| -> Vec<u8> {
        let mut fields = vec![200u8];
        for _ in 0..extra { fields.extend_from_slice(&[1, b'v', 0]); }
        fields.extend_from_slice(&[1, b'y', 0, 0x5a]);
        raw_single_field_frame(&fields)
    };
    assert!(decode_wire(&nested(62)).is_ok());
    assert!(matches!(decode_wire(&nested(63)), Err(Error::Protocol(_))));

    let mismatched: &[(u8, Value)] = &[
        (1, Value::Str("/p".into())), (2, Value::U32(1)),
        (3, Value::ObjectPath(ObjectPath::from_static("/m"))),
        (4, Value::Signature(Signature::from_static("s"))),
        (5, Value::Str("7".into())), (6, Value::U8(1)),
        (7, Value::Bool(true)), (8, Value::Str("u".into())), (9, Value::I32(1)),
    ];
    for (code, val) in mismatched {
        let raw = build_frame(false, MessageType::Signal, MessageFlags::NONE, 1, &[], |e| {
            e.write_struct(|e| { e.write_u8(*code); val.encode(e) })
        });
        let prefix = format!("unexpected variant value for D-Bus header field {code}: ");
        match Message::parse_header(&raw) {
            Err(Error::Protocol(msg)) => assert!(msg.starts_with(&prefix), "got {msg:?}"),
            other => panic!("expected mismatch for field {code}, got {other:?}"),
        }
    }

    assert!(matches!(Message::parse_header(&[b'l', 4, 0, 1]), Err(Error::Protocol(_))));
    let short_body = build_frame(false, MessageType::Signal, MessageFlags::NONE, 1, &[1, 2, 3, 4], |_| Ok(()));
    assert!(matches!(Message::parse_header(&short_body[..short_body.len() - 1]), Err(Error::Protocol(_))));
    assert!(matches!(decode_wire(&raw_single_field_frame(&[0, 1, b'y', 0, 1])), Err(Error::Protocol(_))));
    assert!(matches!(decode_wire(&raw_single_field_frame(&[1, 1, b't', 0, 0, 0])), Err(Error::Protocol(_))));
    assert!(matches!(decode_wire(&raw_single_field_frame(&[200, 1, b'u', 0, 0, 0])), Err(Error::Protocol(_))));
    assert!(matches!(decode_wire(&raw_single_field_frame(&[200, 1, b's', 1, 0, 0, 0, 0])), Err(Error::Protocol(_))));
    assert!(matches!(decode_wire(&raw_single_field_frame(&[2, 1, b's', 0, 3, 0, 0, 0, b'a', 0, b'b', 0])), Err(Error::Protocol(_))));
    let dup = build_frame(false, MessageType::Signal, MessageFlags::NONE, 1, &[], |e| {
        write_raw_field(e, 2, "s", |e| e.write_str("a.b"))?;
        write_raw_field(e, 2, "s", |e| e.write_str("c.d"))
    });
    assert!(matches!(decode_wire(&dup), Err(Error::Protocol(_))));
    let zero_rs = build_frame(false, MessageType::MethodReturn, MessageFlags::NONE, 1, &[], |e| {
        write_raw_field(e, 5, "u", |e| { e.write_u32(0); Ok(()) })
    });
    assert!(matches!(decode_wire(&zero_rs), Err(Error::Protocol(_))));
    let mut bad_pad = build_frame(false, MessageType::Signal, MessageFlags::NONE, 1, &[], |e| {
        write_raw_field(e, 1, "o", |e| e.write_object_path(&ObjectPath::from_static("/p")))
    });
    bad_pad[27] = 0x7f;
    assert!(matches!(decode_wire(&bad_pad), Err(Error::Protocol(_))));
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn collect_child_nodes_matches_full_scan_and_boundary_paths() {
    use std::collections::{BTreeMap, BTreeSet};
    use crate::server::collect_child_nodes;

    let reference = |map: &BTreeMap<String, ()>, path: &str| -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for key in map.keys() {
            let rest = if path == "/" {
                key.strip_prefix('/')
            } else {
                key.strip_prefix(path).and_then(|s| s.strip_prefix('/'))
            };
            if let Some(rest) = rest && !rest.is_empty() {
                let first = rest.split('/').next().unwrap_or("");
                if !first.is_empty() { out.insert(first.to_owned()); }
            }
        }
        out
    };

    let empty: BTreeMap<String, ()> = BTreeMap::new();
    assert!(collect_child_nodes(&empty, "/").is_empty());
    assert!(collect_child_nodes(&empty, "/a/b").is_empty());

    let mut map = BTreeMap::new();
    for key in [
        "", ".", "/", "//", "///x", "/a", "/a-1", "/a/b", "/a/b-1", "/a/b.", "/a/b/", "/a/b//q",
        "/a/b/c", "/a/b/c/d", "/a/b/e", "/a/b0", "/a/b_1", "/a/bc", "/a/bc/x", "/z", "0",
    ] {
        map.insert(key.to_owned(), ());
    }
    assert_eq!(collect_child_nodes(&map, "/a/b").into_iter().collect::<Vec<_>>(), ["c", "e"]);
    assert_eq!(collect_child_nodes(&map, "/").into_iter().collect::<Vec<_>>(), ["a", "a-1", "z"]);
    for path in ["", "/", "//", "/a", "/a/", "/a/b", "/a/b/", "/a/bc", "/missing", "/z"] {
        assert_eq!(collect_child_nodes(&map, path), reference(&map, path), "path={path:?}");
    }

    for len in [254usize, 255, 256, 257, 320] {
        let base = format!("/{}", "p".repeat(len - 1));
        let mut long_map = BTreeMap::new();
        for suffix in ["", "x", "-1", "/beta", "/alpha/leaf", "/alpha/other"] {
            long_map.insert(format!("{base}{suffix}"), ());
        }
        assert_eq!(collect_child_nodes(&long_map, &base).into_iter().collect::<Vec<_>>(), ["alpha", "beta"]);
        assert_eq!(collect_child_nodes(&long_map, &base), reference(&long_map, &base));
    }

    let segs = ["a", "b", "b0", "bc", "node_1", "node_10", "x", "a-1"];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_usize = |bound: usize| -> usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state as usize) % bound
    };
    for _ in 0..100 {
        let mut tree = BTreeMap::new();
        let mut queries = vec!["/".to_owned()];
        for _ in 0..24 {
            let depth = next_usize(5);
            let mut p = String::from("/");
            for d in 0..depth {
                if d > 0 { p.push('/'); }
                p.push_str(segs[next_usize(segs.len())]);
            }
            tree.insert(p.clone(), ());
            queries.push(p);
        }
        for q in &queries {
            assert_eq!(collect_child_nodes(&tree, q), reference(&tree, q), "q={q:?}");
        }
    }
}
