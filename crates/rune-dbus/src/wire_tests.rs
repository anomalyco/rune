//! Cross-platform D-Bus v1 wire codec, alignment, nesting depth, message framing, and match rule tests.

use std::collections::{BTreeMap, HashMap};

use crate::{
    DbusDecode, DbusEncode, Decoder, EncodeBody, EncodedBody, Encoder, Error, MatchRule, Message,
    MessageFlags, MessageType, ObjectPath, Signature, Value, VarDict, is_unavailable_error_name,
};

#[test]
fn empty_array_pads_to_element_alignment_for_8byte_elements() {
    // At offset 0, write an empty `a{sv}` (length=0 at bytes 0..4, then 4 zero pad bytes to align 8),
    // followed by a trailing `u8` marker at offset 8.
    let mut enc = Encoder::new();
    let empty: VarDict = HashMap::new();
    empty.encode(&mut enc).unwrap();
    enc.write_u8(0xAA);
    let bytes = enc.into_bytes();
    assert_eq!(bytes, &[0, 0, 0, 0, 0, 0, 0, 0, 0xAA]);

    let mut dec = new_decoder(&bytes, false);
    let decoded = VarDict::decode(&mut dec).unwrap();
    assert!(decoded.is_empty());
    assert_eq!(dec.read_u8().unwrap(), 0xAA);
}

#[test]
fn struct_always_aligns_to_8_bytes_with_no_trailing_padding() {
    let mut enc = Encoder::new();
    enc.write_u8(1); // offset 0 -> 1
    (2u8, 3u16).encode(&mut enc).unwrap(); // struct aligns to 8: y at 8, pad 9, q at 10..12
    enc.write_u8(4); // offset 12 (no trailing struct pad!)
    let bytes = enc.into_bytes();
    assert_eq!(bytes.len(), 13);
    assert_eq!(bytes[0], 1);
    assert_eq!(&bytes[1..8], &[0; 7]);
    assert_eq!(bytes[8], 2);
    assert_eq!(bytes[9], 0);
    assert_eq!(&bytes[10..12], &3u16.to_le_bytes());
    assert_eq!(bytes[12], 4);

    let mut dec = new_decoder(&bytes, false);
    assert_eq!(dec.read_u8().unwrap(), 1);
    assert_eq!(<(u8, u16)>::decode(&mut dec).unwrap(), (2, 3));
    assert_eq!(dec.read_u8().unwrap(), 4);
}

#[test]
fn big_endian_decoder_matches_little_endian_values() {
    // Hand-craft a big-endian buffer: u16(0x1234), u32(0xdeadbeef), i64(-42), str("hi").
    let mut be = Vec::new();
    be.extend_from_slice(&0x1234u16.to_be_bytes());
    be.extend_from_slice(&[0, 0]); // pad to 4
    be.extend_from_slice(&0xdead_beefu32.to_be_bytes());
    be.extend_from_slice(&(-42i64).to_be_bytes());
    be.extend_from_slice(&2u32.to_be_bytes());
    be.extend_from_slice(b"hi\0");

    let mut dec = new_decoder(&be, true);
    assert_eq!(dec.read_u16().unwrap(), 0x1234);
    assert_eq!(dec.read_u32().unwrap(), 0xdead_beef);
    assert_eq!(dec.read_i64().unwrap(), -42);
    assert_eq!(dec.read_str().unwrap(), "hi");
}

#[test]
fn nested_variants_and_dynamic_containers_round_trip() {
    let double_wrapped = Value::Variant(Box::new(Value::Struct(vec![
        Value::F64(0.25),
        Value::F64(0.5),
        Value::F64(0.75),
    ])));
    let variant_array = Value::Array(
        Signature::from_static("v"),
        vec![Value::Str("alpha".into()), Value::U32(99), double_wrapped.clone()],
    );
    let mut dict = VarDict::new();
    dict.insert("nested".into(), double_wrapped.clone());
    dict.insert("items".into(), variant_array.clone());
    dict.insert("raw".into(), Value::Bytes(vec![1, 2, 3, 4]));

    let body = EncodedBody::encode(&("org.freedesktop.appearance", dict.clone())).unwrap();
    assert_eq!(body.signature.as_str(), "sa{sv}");

    let mut dec = new_decoder(&body.bytes, false);
    let ns = String::decode(&mut dec).unwrap();
    let decoded_dict = VarDict::decode(&mut dec).unwrap();
    assert_eq!(ns, "org.freedesktop.appearance");
    assert_eq!(decoded_dict.get("nested"), Some(&double_wrapped));
    assert_eq!(decoded_dict.get("items"), Some(&variant_array));
    assert_eq!(decoded_dict.get("raw"), Some(&Value::Bytes(vec![1, 2, 3, 4])));

    // `unwrap_variants()` peels nested variant wrappers cleanly.
    let unwrapped = decoded_dict.get("nested").unwrap().unwrap_variants();
    assert_eq!(
        unwrapped.as_struct(),
        Some([Value::F64(0.25), Value::F64(0.5), Value::F64(0.75)].as_slice())
    );
}

#[test]
fn depth_limit_rejects_deeply_nested_variants_without_overflow() {
    // 66 nested variants exceed MAX_DEPTH (64).
    let mut wire = Vec::new();
    for _ in 0..66 {
        wire.extend_from_slice(&[1, b'v', 0]);
    }
    wire.extend_from_slice(&[1, b'y', 0, 42]);

    let mut dec = new_decoder(&wire, false);
    let err = dec.read_value().unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "expected Protocol error, got {err:?}");
}

#[test]
fn signature_and_object_path_validation() {
    assert!(ObjectPath::new("/").is_ok());
    assert!(ObjectPath::new("/org/a11y/atspi/accessible/root").is_ok());
    assert!(ObjectPath::new("").is_err());
    assert!(ObjectPath::new("org/a11y").is_err());
    assert!(ObjectPath::new("/org/a11y/").is_err());
    assert!(ObjectPath::new("/org//a11y").is_err());
    assert!(ObjectPath::new("/org/bad-dash").is_err());

    assert!(Signature::new("").is_ok());
    assert!(Signature::new("sa{sv}as").is_ok());
    assert!(Signature::new_single("((so)(so)(so)iiassusau)").is_ok());
    assert!(Signature::new_single("sa{sv}").is_err());
    assert!(Signature::new("()").is_err());
    assert!(Signature::new("{sv}").is_err());
    assert!(Signature::new("a{vs}").is_err()); // variant cannot be dict key
    assert!(Signature::new("a{sv").is_err());
    assert!(Signature::new(&"(".repeat(70)).is_err());
}

#[test]
fn message_wire_framing_round_trips_and_pads_header_to_8_bytes() {
    let msg = Message::method_call(
        7,
        Some("org.a11y.atspi.Registry"),
        "/org/a11y/atspi/accessible/root",
        Some("org.a11y.atspi.Socket"),
        "Embed",
        MessageFlags::NONE,
        &((":1.42", ObjectPath::from_static("/org/a11y/atspi/accessible/root")),),
    )
    .unwrap();
    let wire = msg.to_wire_bytes().unwrap();
    let prefix: [u8; 16] = wire[..16].try_into().unwrap();
    let (header_len, total_len) = Message::parse_frame_lengths(&prefix).unwrap();
    assert_eq!(header_len % 8, 0);
    assert_eq!(total_len, wire.len());

    #[cfg(unix)]
    let parsed = Message::from_wire(&wire, Vec::new(), false).unwrap();
    #[cfg(not(unix))]
    let parsed = Message::from_wire(&wire, false).unwrap();

    assert_eq!(parsed.header.msg_type, MessageType::MethodCall);
    assert_eq!(parsed.header.serial, 7);
    assert_eq!(parsed.header.destination.as_deref(), Some("org.a11y.atspi.Registry"));
    assert_eq!(parsed.header.path.as_deref(), Some("/org/a11y/atspi/accessible/root"));
    assert_eq!(parsed.header.interface.as_deref(), Some("org.a11y.atspi.Socket"));
    assert_eq!(parsed.header.member.as_deref(), Some("Embed"));
    assert_eq!(parsed.header.signature.as_str(), "(so)");
    let ((bus_name, path),): ((String, ObjectPath),) = parsed.decode_body().unwrap();
    assert_eq!(bus_name, ":1.42");
    assert_eq!(path.as_str(), "/org/a11y/atspi/accessible/root");
}

#[test]
fn error_reply_maps_to_unified_method_error() {
    let err_msg = Message::error_reply(
        9,
        7,
        Some(":1.42"),
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "The name org.a11y.Bus was not provided",
    )
    .unwrap();
    let err = err_msg.into_method_error();
    assert_eq!(err.error_name(), Some("org.freedesktop.DBus.Error.ServiceUnknown"));
    assert!(err.is_service_unavailable());
    assert!(is_unavailable_error_name("org.freedesktop.portal.Error.NotFound"));
    assert!(!is_unavailable_error_name("org.freedesktop.DBus.Error.Failed"));
}

#[test]
fn match_rule_formatting_and_client_side_matching() {
    let rule = MatchRule::signal()
        .sender("org.a11y.Bus")
        .path("/org/a11y/bus")
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .arg(0, "org.a11y.Status");
    assert_eq!(
        rule.to_rule_string(),
        "type='signal',sender='org.a11y.Bus',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',path='/org/a11y/bus',arg0='org.a11y.Status'"
    );

    let mut sig = Message::signal(
        1,
        None,
        "/org/a11y/bus",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        &("org.a11y.Status", VarDict::new(), Vec::<String>::new()),
    )
    .unwrap();
    // Bus daemon delivers well-known sender signals stamped with the owner's unique name;
    // client-side matching requires the resolved owner instead of accepting any `:...` peer.
    sig.header.sender = Some(":1.15".to_owned());
    assert!(!rule.matches(&sig));
    assert!(!rule.matches_with_owner(&sig, Some(":1.99")));
    assert!(rule.matches_with_owner(&sig, Some(":1.15")));

    // Unique-name sender rules enforce exact match.
    let unique_rule = MatchRule::signal().sender(":1.99");
    assert!(!unique_rule.matches(&sig));

    // arg0namespace + arg2 matching (used for NameOwnerChanged).
    let ns_rule = MatchRule::signal()
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .arg0namespace("dev.rune.App")
        .arg(2, "");
    let noc = Message::signal(
        2,
        None,
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameOwnerChanged",
        &("dev.rune.App.child", ":1.5", ""),
    )
    .unwrap();
    assert!(ns_rule.matches(&noc));
    let other_noc = Message::signal(
        3,
        None,
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameOwnerChanged",
        &("dev.rune.AppOther", ":1.5", ""),
    )
    .unwrap();
    assert!(!ns_rule.matches(&other_noc));
}

#[test]
fn big_endian_message_reserialization_preserves_endianness_and_body() {
    // Build a valid big-endian D-Bus SIGNAL frame with body `(u32(0x12345678), str("be"))`.
    let mut enc = Encoder::with_options(64, true, false);
    enc.write_u32(0x1234_5678);
    enc.write_str("be").unwrap();
    let body = enc.into_bytes();

    let mut hdr = Encoder::with_options(128, true, false);
    hdr.write_u8(b'B');
    hdr.write_u8(MessageType::Signal as u8);
    hdr.write_u8(MessageFlags::NO_REPLY_EXPECTED.0);
    hdr.write_u8(1);
    hdr.write_u32(body.len() as u32);
    hdr.write_u32(11);
    hdr.write_array(8, |e| {
        e.write_struct(|e| {
            e.write_u8(1); // Path
            e.write_variant(&Signature::from_static("o"), |e| {
                e.write_object_path(&ObjectPath::from_static("/be"))
            })
        })?;
        e.write_struct(|e| {
            e.write_u8(8); // Signature
            e.write_variant(&Signature::from_static("g"), |e| {
                e.write_signature(&Signature::from_static("us"))
            })
        })
    })
    .unwrap();
    hdr.align(8);
    let mut raw = hdr.into_bytes();
    raw.extend_from_slice(&body);

    #[cfg(unix)]
    let parsed = Message::from_wire(&raw, Vec::new(), false).unwrap();
    #[cfg(not(unix))]
    let parsed = Message::from_wire(&raw, false).unwrap();

    assert_eq!(parsed.decode_body::<(u32, String)>().unwrap(), (0x1234_5678, "be".into()));

    // Reserializing must keep big-endian header byte `'B'` so the raw body remains valid.
    let reserialized = parsed.to_wire_bytes().unwrap();
    assert_eq!(reserialized[0], b'B');
    #[cfg(unix)]
    let reparsed = Message::from_wire(&reserialized, Vec::new(), false).unwrap();
    #[cfg(not(unix))]
    let reparsed = Message::from_wire(&reserialized, false).unwrap();
    assert_eq!(reparsed.decode_body::<(u32, String)>().unwrap(), (0x1234_5678, "be".into()));
}

#[test]
fn decode_body_rejects_mismatched_signature_and_trailing_bytes() {
    let msg = Message::signal(1, None, "/p", "dev.rune.T", "Sig", &(42u32, "extra")).unwrap();
    // Signature mismatch: message is "us", caller tries to decode as u32 ("u").
    let err = msg.decode_body::<u32>().unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "expected Protocol error, got {err:?}");

    // Signature matches "u" but frame carries extra trailing bytes -> rejected.
    let mut wire = Message::signal(2, None, "/p", "dev.rune.T", "Sig", &(7u32,))
        .unwrap()
        .to_wire_bytes()
        .unwrap();
    // Increase body_len in header (bytes 4..8 LE) from 4 to 8 and append 4 garbage bytes.
    wire[4..8].copy_from_slice(&8u32.to_le_bytes());
    wire.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    #[cfg(unix)]
    let bad = Message::from_wire(&wire, Vec::new(), false).unwrap();
    #[cfg(not(unix))]
    let bad = Message::from_wire(&wire, false).unwrap();
    let err = bad.decode_body::<u32>().unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "expected trailing-byte error, got {err:?}");
}

#[test]
fn encode_body_tuples_have_no_outer_struct_parens() {
    assert_eq!(<() as EncodeBody>::body_signature().as_str(), "");
    assert_eq!(<(u32,) as EncodeBody>::body_signature().as_str(), "u");
    assert_eq!(<((&str, ObjectPath),) as EncodeBody>::body_signature().as_str(), "(so)");
    assert_eq!(<(&str, u32, &str, &str) as EncodeBody>::body_signature().as_str(), "suss");
}

fn new_decoder(bytes: &[u8], big_endian: bool) -> Decoder<'_> {
    #[cfg(unix)]
    {
        Decoder::new(bytes, big_endian, &[])
    }
    #[cfg(not(unix))]
    {
        Decoder::new(bytes, big_endian)
    }
}

fn parse_wire(bytes: &[u8]) -> crate::Result<Message> {
    #[cfg(unix)]
    {
        Message::from_wire(bytes, Vec::new(), false)
    }
    #[cfg(not(unix))]
    {
        Message::from_wire(bytes, false)
    }
}

#[test]
fn frame_header_rejects_oversized_fields_nonzero_padding_overrun_trailing_and_fd_mismatch() {
    for bad_fields_len in [64u32 * 1024 * 1024 + 1, u32::MAX] {
        let mut prefix = [0u8; 16];
        prefix[0] = b'l';
        prefix[1] = MessageType::Signal as u8;
        prefix[3] = 1;
        prefix[8..12].copy_from_slice(&1u32.to_le_bytes());
        prefix[12..16].copy_from_slice(&bad_fields_len.to_le_bytes());
        assert!(matches!(Message::parse_frame_lengths(&prefix), Err(Error::Protocol(_))));
    }

    // Minimal 32-byte little-endian frame with one PATH="/p" field (11 bytes, 5 NUL pad bytes).
    let build_frame = |fields_len: u32, pad_byte: u8| -> Vec<u8> {
        let mut hdr = Encoder::new();
        hdr.write_u8(b'l');
        hdr.write_u8(MessageType::Signal as u8);
        hdr.write_u8(0);
        hdr.write_u8(1);
        hdr.write_u32(0);
        hdr.write_u32(1);
        hdr.write_u32(fields_len);
        hdr.write_struct(|e| {
            e.write_u8(1);
            e.write_variant(&Signature::from_static("o"), |e| {
                e.write_object_path(&ObjectPath::from_static("/p"))
            })
        })
        .unwrap();
        let fields_end = hdr.len();
        assert_eq!(fields_end, 27);
        hdr.align(8);
        let mut raw = hdr.into_bytes();
        raw[fields_end] = pad_byte;
        raw
    };

    let valid = build_frame(11, 0);
    assert!(parse_wire(&valid).is_ok());
    assert!(matches!(parse_wire(&build_frame(11, 0x01)), Err(Error::Protocol(_))));
    assert!(matches!(parse_wire(&build_frame(10, 0)), Err(Error::Protocol(_))));

    let mut trailing = valid.clone();
    trailing.push(0);
    assert!(matches!(parse_wire(&trailing), Err(Error::Protocol(_))));

    let mut fd_hdr = Encoder::new();
    fd_hdr.write_u8(b'l');
    fd_hdr.write_u8(MessageType::Signal as u8);
    fd_hdr.write_u8(0);
    fd_hdr.write_u8(1);
    fd_hdr.write_u32(0);
    fd_hdr.write_u32(2);
    fd_hdr
        .write_array(8, |e| {
            e.write_struct(|e| {
                e.write_u8(9);
                e.write_variant(&Signature::from_static("u"), |e| {
                    e.write_u32(1);
                    Ok(())
                })
            })
        })
        .unwrap();
    fd_hdr.align(8);
    assert!(matches!(parse_wire(&fd_hdr.into_bytes()), Err(Error::Protocol(_))));

    #[cfg(unix)]
    {
        let (_r, w) = std::os::unix::net::UnixStream::pair().unwrap();
        let extra = std::os::fd::OwnedFd::from(w);
        assert!(matches!(Message::from_wire(&valid, vec![extra], false), Err(Error::Protocol(_))));
    }
}

#[test]
fn encoder_enforces_depth_limit_and_variant_single_complete_type() {
    let mut enc = Encoder::new();
    assert!(matches!(enc.write_variant(&Signature::empty(), |_| Ok(())), Err(Error::Protocol(_))));
    assert!(matches!(
        enc.write_variant(&Signature::from_static("us"), |_| Ok(())),
        Err(Error::Protocol(_))
    ));

    fn nest_structs(enc: &mut Encoder, depth: usize) -> crate::Result<()> {
        if depth == 0 {
            enc.write_u8(1);
            Ok(())
        } else {
            enc.write_struct(|e| nest_structs(e, depth - 1))
        }
    }
    fn nest_arrays(enc: &mut Encoder, depth: usize) -> crate::Result<()> {
        if depth == 0 {
            enc.write_u8(1);
            Ok(())
        } else {
            enc.write_array(1, |e| nest_arrays(e, depth - 1))
        }
    }

    assert!(nest_structs(&mut Encoder::new(), 64).is_ok());
    assert!(matches!(nest_structs(&mut Encoder::new(), 65), Err(Error::Protocol(_))));
    assert!(nest_arrays(&mut Encoder::new(), 64).is_ok());
    assert!(matches!(nest_arrays(&mut Encoder::new(), 65), Err(Error::Protocol(_))));

    let mut deep_variant = Value::U8(1);
    for _ in 0..64 {
        deep_variant = Value::Variant(Box::new(deep_variant));
    }
    assert!(matches!(deep_variant.encode(&mut Encoder::new()), Err(Error::Protocol(_))));
}

#[test]
fn value_signature_and_encode_reject_invalid_containers_and_mismatched_elements() {
    let invalid_values = [
        Value::Array(Signature::empty(), Vec::new()),
        Value::Array(Signature::from_static("us"), Vec::new()),
        Value::Array(Signature::from_static("u"), vec![Value::Str("bad".into())]),
        Value::Array(Signature::from_static("u"), vec![Value::Variant(Box::new(Value::U32(1)))]),
        Value::Dict(Signature::empty(), Signature::from_static("s"), Vec::new()),
        Value::Dict(Signature::from_static("ss"), Signature::from_static("s"), Vec::new()),
        Value::Dict(Signature::from_static("v"), Signature::from_static("s"), Vec::new()),
        Value::Dict(Signature::from_static("as"), Signature::from_static("s"), Vec::new()),
        Value::Dict(Signature::from_static("(s)"), Signature::from_static("s"), Vec::new()),
        Value::Dict(Signature::from_static("s"), Signature::empty(), Vec::new()),
        Value::Dict(Signature::from_static("s"), Signature::from_static("us"), Vec::new()),
        Value::Dict(
            Signature::from_static("s"),
            Signature::from_static("u"),
            vec![(Value::U32(1), Value::U32(2))],
        ),
        Value::Dict(
            Signature::from_static("s"),
            Signature::from_static("u"),
            vec![(Value::Str("k".into()), Value::Str("v".into()))],
        ),
    ];
    for bad in &invalid_values {
        assert!(matches!(bad.value_signature(), Err(Error::Protocol(_))), "bad={bad:?}");
        assert!(matches!(bad.encode(&mut Encoder::new()), Err(Error::Protocol(_))), "bad={bad:?}");
        assert!(
            matches!(Encoder::new().write_value_raw(bad), Err(Error::Protocol(_))),
            "bad={bad:?}"
        );
    }

    let mut deep_struct = Value::U8(1);
    for _ in 0..65 {
        deep_struct = Value::Struct(vec![deep_struct]);
    }
    assert!(matches!(deep_struct.value_signature(), Err(Error::Protocol(_))));

    let valid_var_dict = Value::Dict(
        Signature::from_static("s"),
        Signature::from_static("v"),
        vec![
            (Value::Str("a".into()), Value::U32(1)),
            (Value::Str("b".into()), Value::Variant(Box::new(Value::Bool(true)))),
        ],
    );
    assert_eq!(valid_var_dict.value_signature().unwrap().as_str(), "a{sv}");
    assert!(valid_var_dict.encode(&mut Encoder::new()).is_ok());
}

#[test]
fn bytes_and_nested_dict_match_max_depth_across_encoder_and_signature() {
    fn wrap_structs(mut val: Value, count: usize) -> Value {
        for _ in 0..count {
            val = Value::Struct(vec![val]);
        }
        val
    }
    fn nest_byte_vec(enc: &mut Encoder, count: usize) -> crate::Result<()> {
        if count == 0 {
            Vec::from([7u8]).encode(enc)
        } else {
            enc.write_struct(|e| nest_byte_vec(e, count - 1))
        }
    }
    fn decode_byte_vec(dec: &mut Decoder<'_>, count: usize) -> crate::Result<Vec<u8>> {
        if count == 0 {
            Vec::<u8>::decode(dec)
        } else {
            dec.read_struct(|d| decode_byte_vec(d, count - 1))
        }
    }
    fn variant_bytes_wire(variants: usize) -> Vec<u8> {
        let mut wire = [1u8, b'v', 0].repeat(variants - 1);
        wire.extend_from_slice(&[2, b'a', b'y', 0]);
        wire.resize(wire.len().next_multiple_of(4), 0);
        wire.extend_from_slice(&1u32.to_le_bytes());
        wire.push(7);
        wire
    }
    fn nest_typed_dicts(mut val: Value, count: usize) -> Value {
        for _ in 0..count {
            let v_sig = val.value_signature().unwrap();
            val = Value::Dict(
                Signature::from_static("s"),
                v_sig,
                vec![(Value::Str("k".into()), val)],
            );
        }
        val
    }
    fn nest_var_dicts(mut val: Value, count: usize) -> Value {
        for _ in 0..count {
            val = Value::Dict(
                Signature::from_static("s"),
                Signature::from_static("v"),
                vec![(Value::Str("k".into()), val)],
            );
        }
        val
    }

    // `Value::Bytes`, `Vec<u8>`, and `Array("ay", [Bytes])` count 1 container per array.
    let bytes_64 = wrap_structs(Value::Bytes(vec![7]), 63);
    let bytes_65 = wrap_structs(Value::Bytes(vec![7]), 64);
    let bytes_64_sig = bytes_64.value_signature().unwrap();
    let bytes_65_sig = format!("{}ay{}", "(".repeat(64), ")".repeat(64));
    let mut bytes_64_raw = Encoder::new();
    assert!(bytes_64_raw.write_value_raw(&bytes_64).is_ok());
    assert_eq!(
        new_decoder(bytes_64_raw.as_bytes(), false)
            .decode_value_with_sig(bytes_64_sig.as_str())
            .unwrap(),
        bytes_64
    );
    assert!(matches!(bytes_65.value_signature(), Err(Error::Protocol(_))));
    assert!(matches!(Encoder::new().write_value_raw(&bytes_65), Err(Error::Protocol(_))));
    assert!(matches!(
        new_decoder(bytes_64_raw.as_bytes(), false).decode_value_with_sig(&bytes_65_sig),
        Err(Error::Protocol(msg)) if msg.contains("signature exceeds maximum nesting depth")
    ));
    let mut vec_64_raw = Encoder::new();
    assert!(nest_byte_vec(&mut vec_64_raw, 63).is_ok());
    assert_eq!(
        decode_byte_vec(&mut new_decoder(vec_64_raw.as_bytes(), false), 63).unwrap(),
        vec![7]
    );
    assert!(matches!(nest_byte_vec(&mut Encoder::new(), 64), Err(Error::Protocol(_))));
    assert!(matches!(
        decode_byte_vec(&mut new_decoder(vec_64_raw.as_bytes(), false), 64),
        Err(Error::Protocol(msg)) if msg.contains("wire nesting")
    ));
    assert_eq!(
        new_decoder(&variant_bytes_wire(63), false).read_value().unwrap().unwrap_variants(),
        &Value::Bytes(vec![7])
    );
    assert!(matches!(
        new_decoder(&variant_bytes_wire(64), false).read_value(),
        Err(Error::Protocol(msg)) if msg.contains("wire nesting")
    ));

    let bytes_arr = Value::Array(Signature::from_static("ay"), vec![Value::Bytes(vec![7])]);
    let bytes_arr_64 = wrap_structs(bytes_arr.clone(), 62);
    let bytes_arr_65 = wrap_structs(bytes_arr, 63);
    let bytes_arr_64_sig = bytes_arr_64.value_signature().unwrap();
    let bytes_arr_65_sig = format!("{}aay{}", "(".repeat(63), ")".repeat(63));
    let mut bytes_arr_64_raw = Encoder::new();
    assert!(bytes_arr_64_raw.write_value_raw(&bytes_arr_64).is_ok());
    assert_eq!(
        new_decoder(bytes_arr_64_raw.as_bytes(), false)
            .decode_value_with_sig(bytes_arr_64_sig.as_str())
            .unwrap(),
        bytes_arr_64
    );
    assert!(matches!(bytes_arr_65.value_signature(), Err(Error::Protocol(_))));
    assert!(matches!(Encoder::new().write_value_raw(&bytes_arr_65), Err(Error::Protocol(_))));
    assert!(matches!(
        new_decoder(bytes_arr_64_raw.as_bytes(), false).decode_value_with_sig(&bytes_arr_65_sig),
        Err(Error::Protocol(msg)) if msg.contains("signature exceeds maximum nesting depth")
    ));

    // Typed `Value::Dict` counts +2 (array + dict entry struct): 32 * 2 = 64.
    let dict_64 = nest_typed_dicts(Value::U8(1), 32);
    let dict_65 = Value::Struct(vec![dict_64.clone()]);
    let dict_sig = dict_64.value_signature().unwrap();
    let mut raw = Encoder::new();
    assert!(raw.write_value_raw(&dict_64).is_ok());
    assert!(new_decoder(raw.as_bytes(), false).decode_value_with_sig(dict_sig.as_str()).is_ok());
    assert!(matches!(dict_65.value_signature(), Err(Error::Protocol(_))));
    assert!(matches!(Encoder::new().write_value_raw(&dict_65), Err(Error::Protocol(_))));
    assert!(matches!(dict_64.encode(&mut Encoder::new()), Err(Error::Protocol(_))));

    // `a{sv}` counts +3 per entry (array + dict entry struct + implicit variant): 21 * 3 = 63.
    let empty_dict =
        Value::Dict(Signature::from_static("s"), Signature::from_static("y"), Vec::new());
    let one_dict = Value::Dict(
        Signature::from_static("s"),
        Signature::from_static("y"),
        vec![(Value::Str("k".into()), Value::U8(1))],
    );
    let empty_var_arr = Value::Array(Signature::from_static("v"), Vec::new());
    let one_var_arr = Value::Array(Signature::from_static("v"), vec![Value::U8(1)]);
    let empty_byte_arr = Value::Array(Signature::from_static("y"), Vec::new());

    for leaf in [Value::U8(1), empty_dict.clone(), empty_var_arr] {
        let ok = nest_var_dicts(leaf, 21);
        assert!(ok.value_signature().is_ok());
        assert!(Encoder::new().write_value_raw(&ok).is_ok());
    }
    assert!(nest_var_dicts(Value::U8(1), 21).encode(&mut Encoder::new()).is_ok());
    for leaf in [
        one_dict,
        one_var_arr,
        Value::Struct(vec![empty_dict]),
        Value::Struct(vec![empty_byte_arr]),
        Value::Struct(vec![Value::Bytes(Vec::new())]),
    ] {
        let err = nest_var_dicts(leaf, 21);
        assert!(matches!(err.value_signature(), Err(Error::Protocol(_))));
        assert!(matches!(Encoder::new().write_value_raw(&err), Err(Error::Protocol(_))));
    }
}

#[test]
fn decode_value_with_sig_rejects_malformed_and_utf8_signatures_without_panic() {
    let payload = [0u8; 32];
    for sig in [
        "",
        "(\u{00e9}",
        "a{",
        "a{}",
        "a{\u{00e9}}",
        "()",
        "(u",
        "uu",
        "a{vs}",
        "a",
        "{su}",
        "a{su",
        "\u{00e9}",
    ] {
        let mut dec = new_decoder(&payload, false);
        assert!(matches!(dec.decode_value_with_sig(sig), Err(Error::Protocol(_))), "sig={sig:?}");
        assert_eq!(dec.pos(), 0, "sig={sig:?}");
    }
    let valid_payload = [7u8, 0, 0, 0, 9, 0, 0, 0];
    let mut dec = new_decoder(&valid_payload, false);
    assert_eq!(
        dec.decode_value_with_sig("(uy)").unwrap(),
        Value::Struct(vec![Value::U32(7), Value::U8(9)])
    );
}

#[test]
fn align_and_array_helpers_reject_non_dbus_alignments() {
    for bad in [0, 3, 5, 6, 7, 16, usize::MAX] {
        let raw = [0u8; 16];
        let mut dec = new_decoder(&raw, false);
        assert_eq!(dec.read_u8().unwrap(), 0);
        assert!(matches!(dec.align(bad), Err(Error::Protocol(_))), "align={bad}");
        assert_eq!(dec.pos(), 1, "align={bad}");

        let mut arr_dec = new_decoder(&raw, false);
        assert!(matches!(arr_dec.read_array_end(bad), Err(Error::Protocol(_))), "align={bad}");
        assert_eq!(arr_dec.pos(), 0, "align={bad}");

        let mut enc = Encoder::new();
        enc.write_u8(0xAB);
        enc.align(bad);
        assert_eq!(enc.as_bytes(), &[0xAB], "align={bad}");
        assert!(matches!(enc.write_array(bad, |_| Ok(())), Err(Error::Protocol(_))), "align={bad}");
        assert_eq!(enc.as_bytes(), &[0xAB], "align={bad}");
    }
    for good in [1, 2, 4, 8] {
        let raw = [0u8; 16];
        let mut dec = new_decoder(&raw, false);
        dec.read_u8().unwrap();
        assert!(dec.align(good).is_ok(), "align={good}");
        assert_eq!(dec.pos(), good, "align={good}");

        let mut enc = Encoder::new();
        enc.write_u8(1);
        enc.align(good);
        assert_eq!(enc.len(), good, "align={good}");
        assert!(enc.write_array(good, |_| Ok(())).is_ok(), "align={good}");
    }
}

#[test]
fn encoded_body_rejects_non_basic_map_keys_and_overlong_body_signatures() {
    let mut enc = Encoder::new();
    let bad_hash: HashMap<Vec<u8>, u32> = HashMap::new();
    let bad_btree: BTreeMap<(u8, u8), u32> = BTreeMap::new();
    assert!(matches!(bad_hash.encode(&mut enc), Err(Error::Protocol(_))));
    assert!(matches!(bad_btree.encode(&mut enc), Err(Error::Protocol(_))));
    assert!(enc.is_empty());
    assert!(matches!(EncodedBody::encode(&(&bad_hash,)), Err(Error::Protocol(_))));
    assert!(matches!(EncodedBody::encode(&(&bad_btree,)), Err(Error::Protocol(_))));

    type T8 = (u8, u8, u8, u8, u8, u8, u8, u8);
    type T64 = (T8, T8, T8, T8, T8, T8, T8, T8);
    let overlong: (T64, T64, T64, T64) = Default::default();
    assert!(matches!(EncodedBody::encode(&overlong), Err(Error::Protocol(_))));
}

#[test]
fn frame_header_rejects_code_zero_duplicate_fields_zero_reply_serial_and_nested_variants() {
    fn write_field(e: &mut Encoder, code: u8, val: &Value) -> crate::Result<()> {
        e.write_struct(|e| {
            e.write_u8(code);
            val.encode(e)
        })
    }
    fn build_hdr(msg_type: MessageType, write_fields: fn(&mut Encoder) -> crate::Result<()>) -> Vec<u8> {
        let mut hdr = Encoder::new();
        hdr.write_u8(b'l');
        hdr.write_u8(msg_type as u8);
        hdr.write_u8(0);
        hdr.write_u8(1);
        hdr.write_u32(0);
        hdr.write_u32(1);
        hdr.write_array(8, write_fields).unwrap();
        hdr.align(8);
        hdr.into_bytes()
    }

    let cases = [
        build_hdr(MessageType::Signal, |e| write_field(e, 0, &Value::U32(1))),
        build_hdr(MessageType::Signal, |e| {
            let path = Value::ObjectPath(ObjectPath::from_static("/p"));
            write_field(e, 1, &path)?;
            write_field(e, 1, &path)
        }),
        build_hdr(MessageType::Signal, |e| {
            write_field(e, 200, &Value::U32(1))?;
            write_field(e, 200, &Value::U32(2))
        }),
        build_hdr(MessageType::MethodReturn, |e| write_field(e, 5, &Value::U32(0))),
        build_hdr(MessageType::Signal, |e| write_field(e, 1, &Value::Str("/p".into()))),
        build_hdr(MessageType::Signal, |e| {
            write_field(e, 1, &Value::Variant(Box::new(Value::ObjectPath(ObjectPath::from_static("/p")))))
        }),
        build_hdr(MessageType::Signal, |e| {
            write_field(e, 3, &Value::Variant(Box::new(Value::Str("Ping".into()))))
        }),
        build_hdr(MessageType::MethodReturn, |e| {
            write_field(e, 5, &Value::Variant(Box::new(Value::U32(7))))
        }),
        build_hdr(MessageType::Signal, |e| {
            write_field(e, 8, &Value::Variant(Box::new(Value::Signature(Signature::empty()))))
        }),
    ];
    for bad in cases {
        assert!(matches!(Message::parse_header(&bad), Err(Error::Protocol(_))));
        assert!(matches!(parse_wire(&bad), Err(Error::Protocol(_))));
    }

    let valid = build_hdr(MessageType::MethodReturn, |e| {
        write_field(e, 5, &Value::U32(7))?;
        write_field(e, 200, &Value::U32(1))
    });
    assert_eq!(parse_wire(&valid).unwrap().header.reply_serial, Some(7));
}

#[test]
fn deeply_nested_value_traits_are_iterative() {
    let mut deep = Value::U8(7);
    for _ in 0..20_000 {
        deep = Value::Variant(Box::new(deep));
    }
    let cloned = deep.clone();
    assert_eq!(deep, cloned);
    let dbg = format!("{deep:?}");
    assert!(dbg.starts_with("Variant(") && dbg.contains("U8(7)"));
    drop(cloned);
    drop(deep);

    let mut very_deep = Value::U8(0);
    for _ in 0..200_000 {
        very_deep = Value::Variant(Box::new(very_deep));
    }
    drop(very_deep);
}

#[test]
fn value_into_unwrapped_try_from_and_match_rule_object_path_work_with_drop() {
    let mut deep = Value::Str("leaf".into());
    for _ in 0..20_000 {
        deep = Value::Variant(Box::new(deep));
    }
    assert_eq!(String::try_from(deep).unwrap(), "leaf");

    let path = Value::Variant(Box::new(Value::ObjectPath(ObjectPath::from_static("/org/rune/Item"))));
    assert_eq!(ObjectPath::try_from(path).unwrap().as_str(), "/org/rune/Item");

    let sig = Value::Signature(Signature::from_static("a{sv}"));
    assert_eq!(Signature::try_from(sig).unwrap().as_str(), "a{sv}");

    let bytes = Value::Bytes(vec![1, 2, 3]);
    assert_eq!(Vec::<u8>::try_from(bytes).unwrap(), vec![1, 2, 3]);

    let strings = Value::from(vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(Vec::<String>::try_from(strings).unwrap(), vec!["a", "b"]);

    let mut dict = VarDict::new();
    dict.insert("k".to_owned(), Value::U32(42));
    let roundtrip = VarDict::try_from(Value::from(dict)).unwrap();
    assert_eq!(roundtrip.get("k"), Some(&Value::U32(42)));

    let mismatch = Vec::<String>::try_from(Value::U32(9)).unwrap_err();
    assert!(matches!(mismatch, Error::Protocol(ref msg) if msg.contains("U32(9)")));

    let path_rule = MatchRule::signal()
        .interface("dev.rune.T")
        .member("PathSig")
        .arg(0, "/org/rune/Item");
    let sig_msg = Message::signal(
        1,
        None,
        "/p",
        "dev.rune.T",
        "PathSig",
        &(ObjectPath::from_static("/org/rune/Item"),),
    )
    .unwrap();
    assert!(path_rule.matches(&sig_msg));
}
