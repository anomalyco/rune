use super::{infer_image_ext, sanitize_file_name};

#[test]
fn infer_image_ext_handles_multibyte_utf8_prefixes_and_1024_byte_codepoint_splits() {
    // Byte offsets 4 and 5 fall inside multibyte UTF-8 sequences; neither may panic.
    for sample in [
        "<🦀>",
        "<?🦀>",
        "ééé",
        "aéé",
        "\u{feff}  <🦀>",
        "\u{feff}\u{2003}<?🦀>",
    ] {
        assert_eq!(infer_image_ext(sample.as_bytes()), "png", "sample={sample:?}");
    }

    assert_eq!(infer_image_ext(b"<svg"), "svg");
    assert_eq!(infer_image_ext("\u{feff}\u{2003}<SVG/>".as_bytes()), "svg");
    assert_eq!(
        infer_image_ext("\u{feff}\u{2003}<?XML version=\"1.0\"?><sVg/>".as_bytes()),
        "svg"
    );

    // Splitting a 2-, 3-, or 4-byte UTF-8 codepoint across the 1,024-byte sniff cap recovers
    // the valid UTF-8 prefix and still recognizes SVG payloads.
    for header in [b"<svg>" as &[u8], b"<?xml version=\"1.0\"?><svg>"] {
        for ch in ['é', '—', '🦀'] {
            let width = ch.len_utf8();
            let mut enc = [0u8; 4];
            let encoded = ch.encode_utf8(&mut enc).as_bytes();
            for start in (1024 - (width - 1))..1024 {
                let mut buf = header.to_vec();
                buf.resize(start, b' ');
                buf.extend_from_slice(encoded);
                assert!(buf.len() > 1024);
                assert_eq!(infer_image_ext(&buf), "svg", "ch={ch:?} start={start}");
            }
        }
    }

    // Truncated UTF-8 at actual EOF (not split by the 1,024-byte cap) and invalid UTF-8 bytes
    // before the cap still fall back to `"png"`.
    assert_eq!(infer_image_ext(b"<?xml version=\"1.0\"?><svg>\xC3"), "png");
    let mut invalid = b"<?xml version=\"1.0\"?><svg>\xFF".to_vec();
    invalid.resize(1100, b' ');
    assert_eq!(infer_image_ext(&invalid), "png");

    // XML without an `<svg` tag inside the sniff window falls back to `"png"`.
    let mut xml_only = b"<?xml version=\"1.0\"?><root>".to_vec();
    xml_only.resize(1030, b' ');
    xml_only.extend_from_slice(b"<svg/>");
    assert_eq!(infer_image_ext(&xml_only), "png");
}

#[test]
fn sanitize_file_name_strips_interleaved_dots_and_whitespace() {
    for empty in [". . .", " . . \t . ", "\u{00a0} . \u{2003} . ", " . a..b.png . "] {
        assert_eq!(sanitize_file_name(empty), None, "input={empty:?}");
    }

    for (raw, expected) in [
        (" . photo.png . ", "photo.png"),
        (". .photo.png. .", "photo.png"),
        (".\t .chart.svg. \t.", "chart.svg"),
        ("dir/ . sub. . / . .pic.webp. .", "pic.webp"),
        ("C:\\dir\\ . .pic.png . ", "pic.png"),
        ("\u{00a0}. .café.png. .\u{2003}", "café.png"),
        (" . café\x00.png . ", "café.png"),
        ("plain.jpg", "plain.jpg"),
    ] {
        assert_eq!(
            sanitize_file_name(raw).as_deref(),
            Some(expected),
            "input={raw:?}"
        );
    }
}
